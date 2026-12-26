//! The same for Postgres. Here the gremlin breaks raw data by delivering it again, the way a load does. Changing
//! rows where they are would move them to the end of the table, and then whatever depends on the order of the rows
//! changes too.

use std::{
    collections::{BTreeSet, HashMap},
    io::{BufRead, Write},
    time::Duration,
};

use ::postgres::{Client, Transaction};
use anyhow::{Context, Result, anyhow, bail};

use super::{Attack, Change, Digest, EVIDENCE, Link, MANY, Print, ROW, TIE, Trick, is_float, is_moment, is_number, tolerance};
use crate::{
    jinja::{quote_ident, quote_text},
    lineage::Said,
    postgres::{Name, Reader, Reads, count, describe, is_empty, is_objection, look, look_for, numbered, reading, refused, try_all},
    warehouse::{Column, Rows},
};

/// Both sides have to write a value down in the same way, and the rows have to come in the order in which they are.
const PLAIN: &str = "SET LOCAL datestyle = 'ISO, YMD'; SET LOCAL intervalstyle = 'postgres'; SET LOCAL extra_float_digits = 1;
                     SET LOCAL statement_timeout = 0; SET LOCAL synchronize_seqscans = off; SET LOCAL max_parallel_workers_per_gather = 0";

/// A column that arrives with the raw data.
struct Field {
    name: String,
    /// The type without its limits, as everywhere else: character varying.
    kind: String,
    /// The type with them: character varying(20).
    full: String,
    /// Every new row gets the next number from Postgres.
    counts: bool,
}

/// A raw table, and what it takes to fill it.
pub struct Raw {
    pub name: Name,
    fields: Vec<Field>,
    /// Without the tables that inherit from it. The pieces of a partitioned table do belong to it.
    from: String,
    /// Postgres can fill these by itself, and nothing says whether it does.
    pub unsure: Vec<String>,
    /// The tables that point at it.
    pub children: Vec<Name>,
    /// What a load also empties, so that a step after it can fill it again.
    pub emptied: Vec<Name>,
    /// Whether a load switches off the rules between tables.
    lawless: bool,
    /// The tables that Gremlin copied, this one too. Then every value comes along, and whatever needs a column goes when that
    /// does. None for someone's own code.
    pub copied: Vec<Name>,
}

/// What arrives in a raw table, and how much of that is broken.
pub struct Damage {
    /// The columns that are filled and a query for their rows, one after another.
    parts: Vec<(String, String)>,
    /// The table loses this column.
    gone: Option<String>,
    /// A query for the rows that were touched.
    sample: Option<String>,
    pub broken: u64,
    pub total: u64,
}

impl Raw {
    /// `said` is what the code says that brings it in. None when Gremlin copies it.
    pub fn read(client: &mut Client, name: &Name, said: Option<&Said>) -> Result<Self> {
        // What Postgres works out by itself never arrives, and nobody can fill it either. A type of someone's own can be
        // an existing one with a rule. Then the attacks are about that one, and the rule counts when the rows arrive.
        let sql = "WITH RECURSIVE kinds AS (
                       SELECT a.attnum, a.atttypmod AS size, t.oid, t.typtype, t.typbasetype, t.typtypmod, t.typname, t.typnamespace
                       FROM pg_attribute a JOIN pg_type t ON t.oid = a.atttypid WHERE a.attrelid = to_regclass($1)
                       UNION ALL
                       SELECT k.attnum, k.typtypmod, t.oid, t.typtype, t.typbasetype, t.typtypmod, t.typname, t.typnamespace
                       FROM kinds k JOIN pg_type t ON t.oid = k.typbasetype WHERE k.typtype = 'd'
                   )
                   SELECT a.attname::text, format_type(k.oid, k.size), c.relkind = 'r', a.attidentity <> '' OR d.oid IS NOT NULL,
                          CASE WHEN k.typnamespace = 'pg_catalog'::regnamespace THEN format_type(k.oid, NULL) ELSE k.typname::text END,
                          s.counter::regclass::text, pg_sequence_last_value(s.counter::regclass) IS NOT NULL
                   FROM pg_class c JOIN pg_attribute a ON a.attrelid = c.oid
                   JOIN kinds k ON k.attnum = a.attnum AND k.typtype <> 'd'
                   LEFT JOIN pg_attrdef d ON d.adrelid = c.oid AND d.adnum = a.attnum
                   CROSS JOIN LATERAL (
                       SELECT CASE WHEN a.attidentity <> '' THEN pg_get_serial_sequence($1, a.attname::text)::regclass::oid
                              ELSE (SELECT min(q.oid) FROM pg_depend p JOIN pg_class q ON q.oid = p.refobjid AND q.relkind = 'S'
                                    WHERE p.classid = 'pg_attrdef'::regclass AND p.objid = d.oid AND p.refclassid = 'pg_class'::regclass)
                              END AS counter
                   ) s
                   WHERE c.oid = to_regclass($1) AND a.attnum > 0 AND NOT a.attisdropped AND a.attgenerated = ''
                   ORDER BY a.attnum";
        let rows = client.query(sql, &[&name.sql()]).map_err(refused)?;
        let first = rows.first().with_context(|| format!("There is no table {name}, or it has no columns"))?;
        let from = if first.get(2) { format!("ONLY {}", name.sql()) } else { name.sql() };
        // Whether Postgres fills a column by itself: the code that brings the rows in often names the columns that it
        // fills. Otherwise a counter that was never used says that the numbers arrive as well, and so does one that was
        // set to where it is now. Postgres keeps some numbers ready when it gives them out itself.
        let (listed, mut unsure, mut fields) = (said.and_then(|said| said.columns(name)), Vec::new(), Vec::new());
        for row in &rows {
            let (column, counter): (String, Option<String>) = (row.get(0), row.get(5));
            let counts = match (said.is_some() && row.get(3), &listed, counter) {
                (false, ..) => false,
                (true, Some(listed), _) => !listed.contains(&column),
                (true, None, Some(counter)) => {
                    let set = |client: &mut Client| -> Result<bool> {
                        Ok(client.query_one(&format!("SELECT log_cnt = 0 FROM {counter}"), &[]).map_err(refused)?.get(0))
                    };
                    row.get(6) && !(said.is_some_and(|said| said.sets_counters) && set(client)?)
                }
                (true, None, None) => {
                    unsure.push(column.clone());
                    false
                }
            };
            fields.push(Field { name: column, full: row.get(1), kind: row.get(4), counts });
        }
        let sql = "SELECT DISTINCT n.nspname::text, c.relname::text FROM pg_constraint k
                   JOIN pg_class c ON c.oid = k.conrelid JOIN pg_namespace n ON n.oid = c.relnamespace
                   WHERE k.contype = 'f' AND k.confrelid = to_regclass($1) AND k.conrelid <> k.confrelid";
        let children = client.query(sql, &[&name.sql()]).map_err(refused)?;
        let children = children.iter().map(|row| Name::new(row.get(0), row.get(1))).collect();
        let lawless = said.is_some_and(|said| said.breaks_rules(name));
        let raw = Self { name: name.clone(), fields, from, unsure, children, emptied: Vec::new(), lawless, copied: Vec::new() };
        if raw.columns().is_empty() {
            bail!("Postgres fills every column of {name} itself, so there's nothing to break.");
        }
        Ok(raw)
    }

    /// The columns that really come from somewhere else.
    pub fn columns(&self) -> Vec<Column> {
        let own = self.fields.iter().filter(|field| !field.counts);
        own.map(|field| Column { name: field.name.clone(), kind: field.kind.clone() }).collect()
    }

    pub fn is_empty(&self, client: &mut Client, own: &Reads) -> Result<bool> {
        reading(client, own, None, |t| is_empty(t, &self.from))
    }

    /// The names of these columns, and a query for their rows. One column can get another value.
    fn part(&self, wanted: impl Fn(&Field) -> bool, other: Option<(&str, &str)>, rest: &str) -> (String, String) {
        let names: Vec<String> = self.fields.iter().filter(|field| wanted(field)).map(|field| quote_ident(&field.name)).collect();
        let value = |name: &String| match other.filter(|(column, _)| column == name) {
            Some((_, value)) => format!("{value} AS {name}"),
            None => name.clone(),
        };
        let values: Vec<String> = names.iter().map(value).collect();
        (names.join(", "), format!("SELECT {} FROM {} AS {ROW} {rest}", values.join(", "), self.from))
    }

    /// Everything the way it is.
    pub fn good(&self) -> Damage {
        Damage { parts: vec![self.part(|_| true, None, "")], gone: None, sample: None, broken: 0, total: 0 }
    }

    /// Works out what this attack does to the table, in a database where it's still whole. Which rows it hits doesn't
    /// depend on chance.
    pub fn plan(&self, client: &mut Client, own: &Reads, attack: &Attack) -> Result<Damage> {
        let field = match &attack.column {
            Some(column) => Some(self.fields.iter().find(|field| field.name == *column).context("That column isn't there")?),
            None => None,
        };
        reading(client, own, None, |t| {
            let total = count(t, &self.from)?;
            let all = |parts, gone| Damage { parts, gone, sample: None, broken: total, total };
            match (attack.trick, field) {
                (Trick::Nothing, _) => return Ok(all(Vec::new(), None)),
                (Trick::Gone, Some(gone)) => {
                    return Ok(all(vec![self.part(|field| field.name != gone.name, None, "")], Some(gone.name.clone())));
                }
                _ => {}
            }
            // The same rows in every new database, so nothing that Postgres gives another number there. In a table with
            // pieces, each of those starts counting again.
            let piece = format!("hashtextextended({ROW}.tableoid::regclass::text, 0)");
            let row = format!("hashtextextended({ROW}.ctid::text, {})", if self.from.starts_with("ONLY ") { "0" } else { &piece });
            let value = field.and_then(|field| value(attack.trick, field));
            // A row that would stay the same isn't broken.
            let fits = value.as_ref().map_or("true", |(_, fits)| fits.as_str());
            let rows = format!("{} AS {ROW}", self.from);
            let possible = count(t, &format!("{rows} WHERE {fits}"))?;
            let share = if attack.trick == Trick::Lost { 10 } else { 50 };
            let limit = if possible >= MANY {
                i64::MIN.wrapping_add_unsigned(u64::MAX / share)
            } else {
                let hashes = format!("SELECT {row} AS h FROM {rows} WHERE {fits} ORDER BY h LIMIT {}", possible.div_ceil(share));
                let highest = t.query_one(&format!("SELECT max(h) FROM ({hashes}) AS first"), &[]).map_err(refused)?;
                highest.get::<_, Option<i64>>(0).unwrap_or(i64::MIN)
            };
            let mut hit = format!("({row} <= '{limit}'::bigint AND {fits})");
            if let (Trick::Strange, Some((value, _)), Some(field)) = (attack.trick, &value, field) {
                // In a short column, several values can end up as the same one. A check that nothing is repeated would then
                // notice that, and not that it's strange.
                let old = format!("{}::text", quote_ident(&field.name));
                let sql = format!("SELECT count(DISTINCT ({value})::text) < count(DISTINCT {old}), min({old}) FROM {rows} WHERE {hit}");
                let found = t.query_one(&sql, &[]).map_err(refused)?;
                if let (true, Some(one)) = (found.get(0), found.get::<_, Option<String>>(1)) {
                    hit = format!("({hit} AND {old} = {})", quote_text(&one));
                }
                // Neither is it strange when it's in use already.
                // With IN, Postgres may go through the whole table again for every row.
                let sql = format!(
                    "SELECT EXISTS (SELECT {old} FROM {rows} WHERE {old} IS NOT NULL
                     INTERSECT SELECT ({value})::text FROM {rows} WHERE {hit})"
                );
                if t.query_one(&sql, &[]).map_err(refused)?.get(0) {
                    hit = "false".into();
                }
            }
            let names = self.fields.iter().map(|field| quote_ident(&field.name));
            let (parts, sample) = match (&value, field) {
                (Some((value, _)), Some(field)) => {
                    let (column, before) = (quote_ident(&field.name), quote_ident(&format!("{}, before", field.name)));
                    let mixed = format!("CASE WHEN {hit} THEN {value} ELSE {column} END");
                    let rest: Vec<String> = names.filter(|name| *name != column).collect();
                    let shown = [format!("{column} AS {before}"), format!("{mixed} AS {column}")].into_iter().chain(rest);
                    (
                        vec![self.part(|_| true, Some((&column, &mixed)), "")],
                        format!("SELECT {} FROM {rows} WHERE {hit}", shown.collect::<Vec<_>>().join(", ")),
                    )
                }
                _ => {
                    let parts = if attack.trick == Trick::Lost {
                        vec![self.part(|_| true, None, &format!("WHERE NOT {hit}"))]
                    } else {
                        // The second one gets a number of its own, if it's Postgres that gives those out.
                        vec![self.part(|_| true, None, ""), self.part(|field| !field.counts, None, &format!("WHERE {hit}"))]
                    };
                    (parts, format!("SELECT {} FROM {rows} WHERE {hit}", names.collect::<Vec<_>>().join(", ")))
                }
            };
            let broken = if possible == 0 { 0 } else { count(t, &format!("{rows} WHERE {hit}"))? };
            Ok(Damage { parts, gone: None, sample: Some(format!("({sample}) AS broken")), broken, total })
        })
    }

    /// Fills the table again with rows from another database, all at once or not at all. When Postgres turns that
    /// down, the answer is why.
    pub fn deliver(&self, from: &mut Client, to: &mut Client, damage: &Damage) -> Result<Option<String>> {
        match self.fill(from, to, damage) {
            Ok(()) => Ok(None),
            Err(error) if is_objection(&error) => Ok(Some(error.to_string())),
            Err(error) => Err(error.context(format!("Can't fill {} again", self.name))),
        }
    }

    fn fill(&self, from: &mut Client, client: &mut Client, damage: &Damage) -> Result<()> {
        let table = self.name.sql();
        let mut from = from.build_transaction().read_only(true).start().map_err(unreadable)?;
        from.batch_execute(PLAIN).map_err(unreadable)?;
        // Also when the database says that everything in it only reads.
        let mut to = client.build_transaction().read_only(false).start().map_err(refused)?;
        to.batch_execute(PLAIN).map_err(refused)?;
        // What the load doesn't have to follow doesn't stop these rows either. Not every login may do that.
        let lawless = self.lawless && {
            let sql = "SELECT has_parameter_privilege('session_replication_role', 'SET')";
            to.query_one(sql, &[]).map_err(refused)?.get(0)
        };
        if lawless {
            to.batch_execute("SET LOCAL session_replication_role = replica").map_err(refused)?;
        }
        let gone = damage.gone.as_ref().map(|column| format!("ALTER TABLE {table} DROP COLUMN {}", quote_ident(column)));
        let is_copy = !self.copied.is_empty();
        if let (Some(sql), true) = (&gone, is_copy) {
            to.batch_execute(&format!("{sql} CASCADE")).map_err(refused)?;
        }
        // A table that others point at can't be emptied. The rules come back at the end, and then the rows have to
        // follow them. For many rows that's also a lot faster than one by one, and what Gremlin copied has no other rules
        // than the ones that all of its rows follow.
        let tables: Vec<String> = [table.clone()].into_iter().chain(self.emptied.iter().map(Name::sql)).collect();
        let copied: Vec<String> = self.copied.iter().map(Name::sql).collect();
        let sql = "WITH mine AS (SELECT to_regclass(name) AS id FROM unnest($1::text[]) AS name),
                   copied AS (SELECT to_regclass(name) AS id FROM unnest($2::text[]) AS name)
                   SELECT k.conrelid::regclass::text, quote_ident(k.conname), pg_get_constraintdef(k.oid), k.convalidated, c.id IS NOT NULL
                   FROM pg_constraint k LEFT JOIN copied c ON c.id = k.conrelid
                   WHERE k.contype = 'f' AND k.conrelid <> k.confrelid AND k.conparentid = 0
                   AND CASE WHEN k.conrelid IN (SELECT id FROM mine) THEN c.id IS NOT NULL ELSE k.confrelid IN (SELECT id FROM mine) END
                   ORDER BY k.oid";
        let mut links: Vec<([String; 3], bool)> = Vec::new();
        for row in to.query(sql, &[&tables, &copied]).map_err(refused)? {
            let unchecked = if lawless && row.get(3) { " NOT VALID" } else { "" };
            links.push(([row.get(0), row.get(1), row.get::<_, String>(2) + unchecked], is_copy && !row.get::<_, bool>(4)));
        }
        for ([child, name, _], _) in &links {
            to.batch_execute(&format!("ALTER TABLE {child} DROP CONSTRAINT {name}")).map_err(refused)?;
        }
        // Without ONLY, this also goes for what inherits from it. That can be a foreign table, with its rows in another system.
        let sql = "SELECT string_agg(CASE relkind WHEN 'r' THEN 'ONLY ' ELSE '' END || oid::regclass, ', ') FROM pg_class
                   WHERE oid = ANY(SELECT to_regclass(name) FROM unnest($1::text[]) AS name)";
        let emptied: String = to.query_one(sql, &[&tables]).map_err(refused)?.get(0);
        to.batch_execute(&format!("TRUNCATE {emptied}")).map_err(refused)?;
        if let (Some(sql), false) = (&gone, is_copy) {
            to.batch_execute(sql).map_err(refused)?;
        }
        for (names, query) in &damage.parts {
            if names.is_empty() {
                continue;
            }
            let mut source = from.copy_out(&format!("COPY ({query}) TO STDOUT")).map_err(unreadable)?;
            let mut sink = to.copy_in(&format!("COPY {table} ({names}) FROM STDIN")).map_err(refused)?;
            loop {
                let part = source.fill_buf().map_err(|error| anyhow!("Can't read the good data: {error}"))?;
                // When it doesn't want any more, it says why at the end.
                if part.is_empty() || sink.write_all(part).is_err() {
                    break;
                }
                let read = part.len();
                source.consume(read);
            }
            sink.finish().map_err(refused)?;
        }
        to.batch_execute("SET CONSTRAINTS ALL IMMEDIATE").map_err(refused)?;
        for ([child, name, rule], made_again) in &links {
            let back = format!("ALTER TABLE {child} ADD CONSTRAINT {name} {rule}");
            if *made_again {
                // What dbt made is about the rows from before. It keeps no new ones out, because dbt makes it again after this.
                let _ = try_all(&mut to, &[back])?;
            } else {
                to.batch_execute(&back).map_err(refused)?;
            }
        }
        to.commit().map_err(refused)?;
        // Otherwise it can look as if the next step wrote all this.
        client.batch_execute("SELECT pg_stat_force_next_flush()").map_err(refused)
    }
}

/// Something is wrong with the good data, and that says nothing about what the gremlin did.
fn unreadable(error: ::postgres::Error) -> anyhow::Error {
    anyhow!("Can't read the good data: {}", refused(error))
}

impl Damage {
    /// Whether it does anything at all.
    pub fn is_any(&self) -> bool {
        self.broken > 0 || self.gone.is_some()
    }

    /// Whether any rows come in.
    pub fn arrives(&self) -> bool {
        !self.parts.is_empty()
    }

    /// A few of the rows that were touched, in the database where they are still whole.
    pub fn sample(&self, client: &mut Client, own: &Reads) -> Option<Rows> {
        self.sample.as_ref().filter(|_| self.broken > 0).and_then(|sql| look(client, own, sql, EVIDENCE).ok())
    }
}

/// What a broken row has in this column, and which rows that makes a difference to. Where a value wouldn't fit, it
/// stays what it was.
fn value(trick: Trick, field: &Field) -> Option<(String, String)> {
    let (column, full) = (quote_ident(&field.name), &field.full);
    let value = match trick {
        // Not every type can be compared, but every one can be empty. IS NOT NULL would look inside a value with parts.
        Trick::Empty => return Some(("NULL".into(), format!("{column} IS DISTINCT FROM NULL"))),
        // Written like this, Postgres cuts it to the length that fits.
        Trick::Strange => format!("('gremlin ' || {column}::text)::{full}"),
        Trick::Wild => {
            let most = |limit: &str| format!("{column} BETWEEN -{limit} AND {limit}");
            let room = match field.kind.as_str() {
                "smallint" => most("327"),
                "integer" => most("21474836"),
                "bigint" => most("92233720368547758"),
                "real" => most("1e36"),
                "double precision" => most("1e306"),
                _ => {
                    // numeric(10,2) has eight digits before the point.
                    let digits = full.strip_prefix("numeric(").and_then(|rest| rest.strip_suffix(')')).and_then(|rest| {
                        let (all, behind) = rest.split_once(',')?;
                        Some(all.trim().parse::<i32>().ok()? - behind.trim().parse::<i32>().ok()?)
                    });
                    digits.map_or("true".into(), |digits| format!("abs({column}) * 100 < 1e{digits}"))
                }
            };
            format!("CASE WHEN {room} THEN ({column} * 100)::{full} ELSE {column} END")
        }
        Trick::Ahead => format!("CASE WHEN {column} < '290000-01-01' THEN ({column} + INTERVAL '10 years')::{full} ELSE {column} END"),
        _ => return None,
    };
    let fits = format!("({value}) IS DISTINCT FROM {column}");
    Some((value, fits))
}

fn hashed(value: &str) -> String {
    format!("hashtextextended(({value})::text COLLATE \"C\", 0)")
}

/// The same as in DuckDB. `restless` has the columns that change by themselves: the rows are compared without them.
pub fn digest(client: &mut Client, own: &Reads, from: &str, restless: &BTreeSet<String>, limit: Option<Duration>) -> Result<Digest> {
    let there = |cell: &str| format!("({cell} > '-Infinity' AND {cell} < 'Infinity')");
    let finite = |cell: &str| format!("CASE WHEN {} THEN {cell}::float8 END", there(cell));
    // Postgres gives up on a sum that's too large, and on a product that's too small.
    let tame = |cell: &str| format!("CASE WHEN abs({cell}) < 1e-280 THEN 0 WHEN abs({cell}) < 1e280 THEN {cell}::float8 END");
    let sums = |value: &str| format!("coalesce(sum({value}), 0), coalesce(sum(abs({value})), 0)");
    reading(client, own, limit, |t| {
        let columns: Vec<Column> = describe(t, from)?.into_iter().map(|(column, _)| column).collect();
        let all: Vec<(String, &Column)> = columns.iter().enumerate().map(|(i, column)| (format!("c{i}"), column)).collect();
        let steady = || all.iter().filter(|(_, column)| !restless.contains(&column.name));
        // Of a fraction, only whether it's there. The links look at how big it is.
        let whole = steady().map(|(cell, column)| match is_float(&column.kind) {
            true => format!("CASE WHEN {} THEN '0' ELSE {cell}::text END", there(cell)),
            false => cell.clone(),
        });
        let whole = hashed(&format!("ROW({})", whole.collect::<Vec<_>>().join(", ")));

        // What stands for a row: a number for everything that has to be exactly the same, and the fractions themselves.
        let fractions: Vec<&(String, &Column)> = steady().filter(|(_, column)| is_float(&column.kind)).collect();
        let sizes = fractions.iter().enumerate();
        let sizes = sizes.map(|(i, (cell, _))| format!("coalesce({} * asinh({}), 0)", (i as f64 + 2.0).sqrt(), tame(cell)));
        let tie: Vec<String> = [format!("{ROW}::float8 / 18446744073709551616")].into_iter().chain(sizes).collect();
        let loosest = fractions.iter().map(|(_, column)| tolerance(&column.kind)).fold(super::CLOSE, f64::max);

        let mut parts = vec!["count(*)::text".to_string(), format!("sum({ROW})::text")];
        parts.extend(fractions.iter().map(|(cell, _)| format!("concat_ws(' ', {})", sums(&format!("asinh({}) * {TIE}", tame(cell))))));
        parts.extend(all.iter().map(|(cell, column)| {
            if !is_float(&column.kind) {
                return format!("sum({})::text", hashed(cell));
            }
            let finite = finite(cell);
            format!(
                "concat_ws(' ', count({cell}), count({finite}), {}, coalesce(min({finite}), 0), coalesce(max({finite}), 0))",
                sums(&tame(cell))
            )
        }));
        // Worked out once for every row, not again for every column.
        let rows = if columns.is_empty() { format!("(SELECT FROM {from}) AS numbered") } else { numbered(from, columns.len()) };
        let rows = format!("(SELECT *, {whole} AS {ROW} FROM {rows} OFFSET 0) AS hashed");
        let rows = format!("(SELECT *, {} AS {TIE} FROM {rows} OFFSET 0) AS tied", tie.join(" + "));
        // One list, because a table can have more columns than a query may.
        let found = t.query_one(&format!("SELECT ARRAY[{}] FROM {rows}", parts.join(", ")), &[]).map_err(refused)?;
        let mut found = found.get::<_, Vec<Option<String>>>(0).into_iter().map(Option::unwrap_or_default);

        let read = |cell: String| -> Vec<f64> { cell.split(' ').filter_map(|n| n.parse().ok()).collect() };
        let rows = found.next().and_then(|n| n.parse().ok()).unwrap_or(0);
        let whole = found.next().unwrap_or_default();
        let mut links = Vec::new();
        for cell in found.by_ref().take(fractions.len()) {
            let [sum, size] = read(cell)[..] else { bail!("Postgres gave no sums for {from}") };
            links.push(Link { sum, size, tolerance: loosest });
        }
        let prints = columns.iter().zip(found).map(|(column, cell)| {
            let print = if is_float(&column.kind) { Print::Near(read(cell), tolerance(&column.kind)) } else { Print::Exact(cell) };
            (column.name.clone(), print)
        });
        Ok(Digest { rows, whole, links, columns: prints.collect() })
    })
}

/// A few of the rows that are only in one of two versions of a table. Those are in two databases, so Gremlin itself
/// has to compare them.
pub fn examples(node: &str, from: &str, mut before: Reader, mut now: Reader, skip: &BTreeSet<String>) -> Result<Change> {
    fn columns((client, own): &mut Reader, from: &str) -> Result<Vec<Column>> {
        reading(client, own, None, |t| Ok(describe(t, from)?.into_iter().map(|(column, _)| column).collect()))
    }
    let there: HashMap<String, String> = columns(&mut now, from)?.into_iter().map(|column| (column.name, column.kind)).collect();
    let shared: Vec<Column> =
        columns(&mut before, from)?.into_iter().filter(|c| !skip.contains(&c.name) && there.contains_key(&c.name)).collect();
    if shared.is_empty() {
        bail!("These two have no column in common");
    }
    // Only these, and with a number for a name: a column can be called anything.
    let list = shared.iter().map(|column| quote_ident(&column.name)).collect::<Vec<_>>().join(", ");
    let from = numbered(&format!("(SELECT {list} FROM {from}) AS shared"), shared.len());
    let cells = shared.iter().enumerate().map(|(i, column)| {
        let kinds = [&column.kind, &there[&column.name]];
        // Fractions only have to be close.
        let numbers = kinds.iter().all(|kind| is_number(kind)) && (kinds[0] != kinds[1] || is_float(kinds[0]));
        if numbers { format!("trim_scale(round(c{i}::numeric, 6))") } else { format!("c{i}") }
    });
    let hash = hashed(&format!("ROW({})", cells.collect::<Vec<_>>().join(", ")));

    let hashes = |(client, own): &mut Reader| -> Result<Vec<i64>> {
        reading(client, own, Some(Duration::from_secs(60)), |t| {
            let sql = format!("SELECT coalesce(array_agg({hash}), '{{}}') FROM {from}");
            Ok(t.query_one(&sql, &[]).map_err(refused)?.get(0))
        })
    };
    let mut left: HashMap<i64, i64> = HashMap::new();
    hashes(&mut before)?.into_iter().for_each(|hash| *left.entry(hash).or_default() += 1);
    hashes(&mut now)?.into_iter().for_each(|hash| *left.entry(hash).or_default() -= 1);

    let named = shared.iter().enumerate().map(|(i, column)| format!("c{i} AS {}", quote_ident(&column.name)));
    let named = named.collect::<Vec<_>>().join(", ");
    let sorted = |(i, column): (usize, &Column)| {
        // Not every type has an order, but every one can be written down.
        if is_number(&column.kind) || is_moment(&column.kind) { format!("c{i}") } else { format!("c{i}::text COLLATE \"C\"") }
    };
    let order = shared.iter().enumerate().map(sorted).collect::<Vec<_>>().join(", ");
    // A row can be there more than once, and only some of those are new.
    let sql = format!(
        "(SELECT {named} FROM (
              SELECT *, row_number() OVER (PARTITION BY {ROW}) AS {TIE}
              FROM (SELECT *, {hash} AS {ROW} FROM {from}) AS hashed WHERE {ROW} = ANY($1)
          ) AS counted
          JOIN unnest($1::bigint[], $2::bigint[]) AS wanted(gremlin_hash, gremlin_count) ON gremlin_hash = {ROW} AND {TIE} <= gremlin_count
          ORDER BY {order}) AS examples"
    );
    let look = |(client, own): Reader, sign: i64| {
        let (hashes, counts): (Vec<i64>, Vec<i64>) = left.iter().map(|(hash, n)| (*hash, n * sign)).filter(|(_, n)| *n > 0).unzip();
        look_for(client, own, &sql, &[&hashes, &counts], EVIDENCE)
    };
    Ok(Change { node: node.into(), before: look(before, 1)?, now: look(now, -1)? })
}

/// A column with another value in every row.
pub fn key(t: &mut Transaction, raw: &Raw) -> Result<Option<String>> {
    let columns: Vec<Column> = raw.columns().into_iter().filter(|c| !is_float(&c.kind) && !is_moment(&c.kind)).take(40).collect();
    if columns.is_empty() {
        return Ok(None);
    }
    let different = columns.iter().map(|c| format!("count(DISTINCT {}) = count(*)", hashed(&quote_ident(&c.name))));
    let sql = format!("SELECT ARRAY[{}] FROM {}", different.collect::<Vec<_>>().join(", "), raw.from);
    let found: Vec<bool> = t.query_one(&sql, &[]).map_err(refused)?.get(0);
    let mut keys: Vec<String> = columns.into_iter().zip(found).filter(|(_, yes)| *yes).map(|(column, _)| column.name).collect();
    // In a small table, more columns than the real key can happen to be different everywhere.
    keys.sort_by_key(|name| !name.to_lowercase().ends_with("id"));
    Ok(keys.into_iter().next())
}
