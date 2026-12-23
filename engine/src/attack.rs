//! What the gremlin does to raw data, and how to tell whether anyone noticed. It only breaks copies,
//! in a database that's thrown away afterwards.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::{Result, bail};
use duckdb::Connection;
use serde::Serialize;

use crate::{
    jinja::{quote_ident, quote_text},
    project::{CONTROL, Check, Kind, Node, Project, TRIAL, hash, is_call, jinja_literal},
    warehouse::{Column, Rows, columns, count, failures, look, table, within_limit},
};

/// What a row is called in the SQL below. The names of the columns aren't known beforehand.
const ROW: &str = "gremlin_row";
/// From this many rows on, picking about the right share of them is close enough.
const MANY: u64 = 100_000;
/// How many rows are kept to show what happened.
const EVIDENCE: usize = 5;
/// Comparing larger tables row by row only to show an example takes too long.
const COMPARABLE: u64 = 1_000_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Trick {
    Twice,
    Lost,
    Nothing,
    Empty,
    Gone,
    Strange,
    Wild,
    Ahead,
}

#[derive(Clone, Debug, Serialize)]
pub struct Attack {
    pub id: String,
    pub trick: Trick,
    pub column: Option<String>,
    pub text: String,
    /// The type of the column.
    #[serde(skip)]
    kind: String,
}

/// Everything that could happen to a table with these columns.
pub fn attacks(columns: &[Column]) -> Vec<Attack> {
    let whole = |trick, id: &str, text: &str| Attack { id: id.into(), trick, column: None, text: text.into(), kind: String::new() };
    let mut all = vec![
        whole(Trick::Twice, "twice", "Some rows arrive twice"),
        whole(Trick::Lost, "lost", "One in ten rows never arrives"),
        whole(Trick::Nothing, "nothing", "Nothing arrives at all"),
    ];
    for column in columns {
        let name = &column.name;
        let mut add = |trick, id: &str, text: String| {
            all.push(Attack { id: format!("{id}:{name}"), trick, column: Some(name.clone()), text, kind: column.kind.clone() });
        };
        add(Trick::Empty, "empty", format!("{name} is sometimes empty"));
        if columns.len() > 1 {
            add(Trick::Gone, "gone", format!("The column {name} is gone"));
        }
        match column.kind.as_str() {
            "VARCHAR" => add(Trick::Strange, "strange", format!("{name} has values nobody has seen before")),
            kind if is_number(kind) => add(Trick::Wild, "wild", format!("{name} is sometimes 100 times too big")),
            kind if is_moment(kind) => add(Trick::Ahead, "ahead", format!("{name} is sometimes 10 years too late")),
            _ => {}
        }
    }
    all
}

fn is_number(kind: &str) -> bool {
    let whole = kind.strip_prefix('U').unwrap_or(kind);
    ["TINYINT", "SMALLINT", "INTEGER", "BIGINT", "HUGEINT"].contains(&whole)
        || is_float(kind)
        || (kind.starts_with("DECIMAL(") && kind.ends_with(')'))
}

fn is_float(kind: &str) -> bool {
    kind == "DOUBLE" || kind == "FLOAT"
}

fn is_moment(kind: &str) -> bool {
    kind == "DATE" || (kind.starts_with("TIMESTAMP") && !kind.ends_with(']'))
}

/// How to read the raw table once it's broken.
pub struct Damage {
    /// Nothing when the attack wouldn't change anything.
    pub sql: Option<String>,
    /// A query for the rows that were touched.
    sample: Option<String>,
    pub broken: u64,
    pub total: u64,
}

impl Attack {
    /// What a broken row has in this column. Where a value wouldn't fit, it stays what it was.
    fn value(&self) -> Option<String> {
        let (column, kind) = (quote_ident(self.column.as_ref()?), &self.kind);
        Some(match self.trick {
            Trick::Empty => "NULL".into(),
            Trick::Strange => format!("('gremlin ' || {column})"),
            Trick::Wild => format!("coalesce(TRY(CAST(CAST({column} AS DOUBLE) * 100 AS {kind})), {column})"),
            Trick::Ahead => format!("coalesce(TRY(CAST({column} + INTERVAL 10 YEAR AS {kind})), {column})"),
            _ => return None,
        })
    }

    /// Works out what this attack does to a table. Which rows it hits doesn't depend on chance, so
    /// everything that reads the table sees the same damage.
    pub fn plan(&self, conn: &Connection, base: &str) -> Result<Damage> {
        let total = count(conn, base)?;
        let column = self.column.as_deref().map(quote_ident).unwrap_or_default();
        let all = |sql: Option<String>| Ok(Damage { sql, sample: None, broken: total, total });
        match self.trick {
            Trick::Nothing => return all((total > 0).then(|| format!("SELECT * FROM {base} LIMIT 0"))),
            // This one also breaks a table without rows.
            Trick::Gone => return all(Some(format!("SELECT * EXCLUDE ({column}) FROM {base}"))),
            _ => {}
        }
        // Rows that are the same in every column still have a number of their own, unless the table
        // has a column with that name.
        let numbered = !columns(conn, base)?.iter().any(|c| c.name.eq_ignore_ascii_case("rowid"));
        let row = if numbered { format!("hash({ROW}.rowid)") } else { format!("hash({ROW})") };
        let value = self.value();
        // A row that would stay the same isn't broken.
        let fits = value.as_ref().map_or("TRUE".into(), |value| format!("({value}) IS DISTINCT FROM {column}"));
        let rows = format!("{base} AS {ROW}");
        let possible = count(conn, &format!("{rows} WHERE {fits}"))?;
        let share = if self.trick == Trick::Lost { 10 } else { 50 };
        let limit = if possible >= MANY {
            (u64::MAX / share).to_string()
        } else {
            let hashes = format!("SELECT {row} AS h FROM {rows} WHERE {fits} ORDER BY h LIMIT {}", possible.div_ceil(share));
            conn.query_row(&format!("SELECT coalesce(max(h), 0)::VARCHAR FROM ({hashes})"), [], |r| r.get(0))?
        };
        let hit = format!("({row} <= '{limit}'::UBIGINT AND {fits})");
        let sql = match (&value, self.trick) {
            (Some(value), _) => format!("SELECT * REPLACE (CASE WHEN {hit} THEN {value} ELSE {column} END AS {column}) FROM {rows}"),
            (None, Trick::Lost) => format!("SELECT * FROM {rows} WHERE NOT {hit}"),
            (None, _) => format!("SELECT * FROM {base} UNION ALL SELECT * FROM {rows} WHERE {hit}"),
        };
        let sample = match &value {
            Some(value) => {
                let before = quote_ident(&format!("{}, before", self.column.as_deref().unwrap_or_default()));
                // With the old value next to it, an empty one still knows its type.
                format!(
                    "(SELECT {column} AS {before}, CASE WHEN {hit} THEN {value} ELSE {column} END AS {column}, * EXCLUDE ({column}) FROM {rows} WHERE {hit})"
                )
            }
            None => format!("(SELECT * FROM {rows} WHERE {hit})"),
        };
        let broken = if possible == 0 { 0 } else { count(conn, &format!("{rows} WHERE {hit}"))? };
        Ok(Damage { sql: (broken > 0).then_some(sql), sample: Some(sample), broken, total })
    }
}

/// Enough about a table to see whether it's still the same, without keeping it.
#[derive(Clone, Debug)]
pub struct Digest {
    rows: u64,
    columns: Vec<(String, Print)>,
    /// Notices when values moved to another row.
    whole: String,
    links: Vec<Link>,
}

/// Adding up fractions in another order gives another last digit, so these only have to be close.
const CLOSE: f64 = 1e-11;
const CLOSE_FLOAT: f64 = 1e-6;

#[derive(Clone, Debug)]
enum Print {
    Exact(String),
    /// How many, how many that aren't infinite, sum, sum without signs, lowest and highest.
    Near(Vec<f64>, f64),
}

/// Very large fractions can add up to infinity, and infinity minus infinity isn't zero.
fn close(a: f64, b: f64, size: f64) -> bool {
    a.total_cmp(&b).is_eq() || (a - b).abs() <= size
}

impl Print {
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Exact(a), Self::Exact(b)) => a == b,
            (Self::Near(a, tolerance), Self::Near(b, _)) if a.len() == 6 && b.len() == 6 => {
                let near = |i: usize, size: f64| close(a[i], b[i], size * tolerance);
                let largest = a[4].abs().max(a[5].abs());
                a[..2] == b[..2] && near(2, a[3].abs()) && near(3, a[3].abs()) && near(4, largest) && near(5, largest)
            }
            _ => false,
        }
    }
}

/// Ties the fractions in a column to the rest of their rows: each one times something that stands for
/// its whole row, all added up. When two of them swap places, that gives another sum.
#[derive(Clone, Debug)]
struct Link {
    sum: f64,
    /// The same without signs, to know how close is close.
    size: f64,
    tolerance: f64,
}

impl Digest {
    fn same_rows(&self, other: &Self) -> bool {
        let near = |(a, b): (&Link, &Link)| close(a.sum, b.sum, a.size.max(b.size) * a.tolerance);
        self.whole == other.whole && self.links.len() == other.links.len() && self.links.iter().zip(&other.links).all(near)
    }
}

/// What stands for a whole row is called this in the SQL below.
const TIE: &str = "gremlin_tie";

/// `restless` has the columns that change by themselves. The rows are compared without them.
pub fn digest(conn: &Connection, from: &str, restless: &BTreeSet<String>) -> Result<Digest> {
    let columns = columns(conn, from)?;
    let tolerance = |kind: &str| if kind == "FLOAT" { CLOSE_FLOAT } else { CLOSE };
    // Not with FILTER: DuckDB makes room for all columns again for every one of those.
    let finite = |name: &str| format!("CASE WHEN isfinite({name}) THEN {name} END");
    let steady: Vec<(String, &str)> =
        columns.iter().filter(|c| !restless.contains(&c.name)).map(|c| (quote_ident(&c.name), c.kind.as_str())).collect();
    // Of a fraction, only whether it's there. The links look at how big it is.
    let whole = steady
        .iter()
        .map(|(name, kind)| if is_float(kind) { format!("CASE WHEN isfinite({name}) THEN 0 ELSE {name} END") } else { name.clone() });
    let whole = if steady.is_empty() { "0".into() } else { format!("hash({})", whole.collect::<Vec<_>>().join(", ")) };

    // What stands for a row: a number between 0 and 1 for everything that has to be exactly the same, and
    // the fractions themselves. asinh keeps very large ones from running out of digits, and leaves small
    // ones as they are.
    let fractions: Vec<&(String, &str)> = steady.iter().filter(|(_, kind)| is_float(kind)).collect();
    let sizes =
        fractions.iter().enumerate().map(|(i, (name, _))| format!("coalesce({} * asinh({}), 0)", (i as f64 + 2.0).sqrt(), finite(name)));
    let tie: Vec<String> = [format!("{whole}::DOUBLE / 18446744073709551616")].into_iter().chain(sizes).collect();
    let loosest = fractions.iter().map(|(_, kind)| tolerance(kind)).fold(CLOSE, f64::max);

    let numbers = |list: &[String]| {
        let list: Vec<String> = list.iter().map(|n| format!("coalesce({n}, 0)::DOUBLE")).collect();
        format!("concat_ws(' ', {})", list.join(", "))
    };
    let mut parts = vec!["count(*)::VARCHAR".to_string(), format!("sum({whole})::VARCHAR")];
    parts.extend(fractions.iter().map(|(name, _)| {
        let value = format!("asinh({}) * {TIE}", finite(name));
        numbers(&[format!("fsum({value})"), format!("fsum(abs({value}))")])
    }));
    parts.extend(columns.iter().map(|column| {
        let name = quote_ident(&column.name);
        if !is_float(&column.kind) {
            return format!("sum(hash({name}))::VARCHAR");
        }
        let finite = finite(&name);
        numbers(&[
            format!("count({name})"),
            format!("count({finite})"),
            format!("fsum({finite})"),
            format!("fsum(abs({finite}))"),
            format!("min({finite})"),
            format!("max({finite})"),
        ])
    }));
    // Worked out once for every row, not again for every column.
    let from =
        if fractions.is_empty() { from.to_string() } else { format!("(SELECT *, list_sum([{}]) AS {TIE} FROM {from})", tie.join(", ")) };
    let row = table(conn, &format!("SELECT {} FROM {from}", parts.join(", ")), parts.len())?.pop().unwrap_or_default();
    let read = |cell: String| -> Vec<f64> { cell.split(' ').filter_map(|n| n.parse().ok()).collect() };
    let mut cells = row.into_iter().map(Option::unwrap_or_default);
    let rows = cells.next().and_then(|n| n.parse().ok()).unwrap_or(0);
    let whole = cells.next().unwrap_or_default();
    let mut tied = Vec::new();
    for cell in cells.by_ref().take(fractions.len()) {
        let [sum, size] = read(cell)[..] else { bail!("DuckDB gave no sums for {from}") };
        tied.push(Link { sum, size, tolerance: loosest });
    }
    let columns = columns.iter().zip(cells).map(|(column, cell)| {
        let print = if is_float(&column.kind) { Print::Near(read(cell), tolerance(&column.kind)) } else { Print::Exact(cell) };
        (column.name.clone(), print)
    });
    Ok(Digest { rows, whole, links: tied, columns: columns.collect() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changed(before: &str, now: &str, restless: &[&str]) -> Option<Vec<String>> {
        let conn = Connection::open_in_memory().unwrap();
        let restless = Difference { columns: restless.iter().map(|c| c.to_string()).collect(), ..Difference::default() };
        let look = |rows: &str| digest(&conn, &format!("(FROM (VALUES {rows}) t(id, amount, share, stamp))"), &restless.columns).unwrap();
        Difference::between(&look(before), &look(now)).without(Some(&restless)).map(|d| d.columns.into_iter().collect())
    }

    #[test]
    fn values_that_swap_places_are_noticed() {
        // The rows changed, and nobody can say which of the columns did it.
        let rows = Some(Vec::new());
        let good = "(1, 10, 0.25::DOUBLE, 1), (2, 20, 0.75::DOUBLE, 1)";
        assert_eq!(changed(good, good, &[]), None);
        assert_eq!(changed(good, "(2, 20, 0.75::DOUBLE, 1), (1, 10, 0.25::DOUBLE, 1)", &[]), None);
        // The last digit of a sum depends on the order in which it was added up.
        assert_eq!(changed(good, "(1, 10, 0.25000000000000006::DOUBLE, 1), (2, 20, 0.75::DOUBLE, 1)", &[]), None);
        assert_eq!(changed(good, "(1, 10, 0.75::DOUBLE, 1), (2, 20, 0.25::DOUBLE, 1)", &[]), rows);
        assert_eq!(changed(good, "(1, 20, 0.25::DOUBLE, 1), (2, 10, 0.75::DOUBLE, 1)", &[]), rows);
        assert_eq!(changed(good, "(1, 10, 0.25::DOUBLE, 1), (2, 20, 0.5::DOUBLE, 1)", &[]), Some(vec!["share".into()]));
        // Also next to a column that's different every time.
        let later = "(1, 10, 0.25::DOUBLE, 8), (2, 20, 0.75::DOUBLE, 9)";
        assert_eq!(changed(good, later, &["stamp"]), None);
        assert_eq!(changed(good, "(1, 20, 0.25::DOUBLE, 8), (2, 10, 0.75::DOUBLE, 9)", &["stamp"]), rows);
        assert_eq!(changed(good, "(1, 10, 0.75::DOUBLE, 8), (2, 20, 0.25::DOUBLE, 9)", &["stamp"]), rows);
        // Nothing and zero both add nothing to a sum.
        let zero = "(1, 1, 0::DOUBLE, 1), (2, 1, NULL::DOUBLE, 1)";
        assert_eq!(changed(zero, "(1, 1, NULL::DOUBLE, 1), (2, 1, 0::DOUBLE, 1)", &[]), rows);
        // Nothing but fractions, very small and very large.
        let small = "(1e-9::DOUBLE, 1e300::DOUBLE, 3::DOUBLE, 1::DOUBLE), (2e-9::DOUBLE, 2e300::DOUBLE, 3::DOUBLE, 1::DOUBLE)";
        let swapped = "(1e-9::DOUBLE, 2e300::DOUBLE, 3::DOUBLE, 1::DOUBLE), (2e-9::DOUBLE, 1e300::DOUBLE, 3::DOUBLE, 1::DOUBLE)";
        let close =
            "(1.0000000000000002e-9::DOUBLE, 1e300::DOUBLE, 3::DOUBLE, 1::DOUBLE), (2e-9::DOUBLE, 2e300::DOUBLE, 3::DOUBLE, 1::DOUBLE)";
        assert_eq!((changed(small, small, &[]), changed(small, close, &[]), changed(small, swapped, &[])), (None, None, rows.clone()));
        // With a column in between that's always the same.
        let apart = "(1::DOUBLE, 0::DOUBLE, 10::DOUBLE, 5::DOUBLE), (2::DOUBLE, 0::DOUBLE, 20::DOUBLE, 5::DOUBLE)";
        let swapped = "(1::DOUBLE, 0::DOUBLE, 20::DOUBLE, 5::DOUBLE), (2::DOUBLE, 0::DOUBLE, 10::DOUBLE, 5::DOUBLE)";
        assert_eq!(changed(apart, swapped, &[]), rows);
        // Adds up to infinity.
        let huge = "(1::DOUBLE, 1e308::DOUBLE, 1::DOUBLE, 'inf'::DOUBLE), (2::DOUBLE, 1.5e308::DOUBLE, 2::DOUBLE, NULL::DOUBLE)";
        assert_eq!(
            (changed(huge, huge, &[]), changed(huge, &huge.replace("1.5e308", "1.6e308"), &[])),
            (None, Some(vec!["amount".into()]))
        );
        // A zero that isn't quite zero.
        let zero = "(1::DOUBLE, 0::DOUBLE, 10::DOUBLE, 5::DOUBLE), (2::DOUBLE, 1::DOUBLE, 20::DOUBLE, 5::DOUBLE)";
        assert_eq!(changed(zero, &zero.replace("0::DOUBLE, 10", "1e-16::DOUBLE, 10"), &[]), None);
    }

    #[test]
    fn what_only_works_now_and_then_is_left_out() {
        let digest = || digest(&Connection::open_in_memory().unwrap(), "(SELECT 1 AS id)", &BTreeSet::new()).ok();
        let round = |built: bool| Round {
            looks: [("a".to_string(), Look { built, digest: digest().filter(|_| built), ..Look::default() })].into(),
            ..Round::default()
        };
        let mut control = round(true);
        assert!(!control.also(round(true)) && control.counts("a") && control.counts("elsewhere"));
        assert!(control.also(round(false)) && !control.counts("a"));
        assert!(!control.also(round(false)));
    }

    /// This once took all the memory there was.
    #[test]
    fn a_table_can_have_very_many_columns() {
        let conn = Connection::open_in_memory().unwrap();
        let list: Vec<String> = (0..150).map(|i| format!("(range * {i} / 7)::DOUBLE AS c{i}")).collect();
        let found = digest(&conn, &format!("(SELECT {} FROM range(10))", list.join(", ")), &BTreeSet::new()).unwrap();
        assert_eq!((found.rows, found.columns.len(), found.links.len()), (10, 150, 150));
    }

    /// The minute can turn just before the last look at the good data.
    #[test]
    fn a_late_surprise_blames_nobody_else() {
        let conn = Connection::open_in_memory().unwrap();
        let round = |stamp: i32| {
            let from = format!("(SELECT range AS id, range / 7 AS share, {stamp} AS stamp FROM range(50))");
            let look = Look { built: true, digest: Some(digest(&conn, &from, &BTreeSet::new()).unwrap()), ..Look::default() };
            Round { looks: [("a".to_string(), look)].into(), ..Round::default() }
        };
        let mut restless = Restless::default();
        assert!(restless.learn(&round(1), &round(1)).is_empty());
        assert_eq!(restless.learn(&round(1), &round(2)), ["a".to_string()].into());
        assert_eq!(restless.columns("a"), ["stamp".to_string()].into());
    }

    #[test]
    fn evidence_that_no_longer_holds_is_taken_back() {
        let fate = |columns: &[&str], state| Fate {
            state,
            before: Some(1),
            rows: Some(1),
            columns: columns.iter().map(|c| c.to_string()).collect(),
            readable: true,
        };
        let verdict = |outcome, a, b| Verdict {
            outcome,
            alarms: Vec::new(),
            nodes: [("a".to_string(), a), ("b".to_string(), b)].into(),
            reached: Vec::new(),
        };
        let empty = || Rows { columns: Vec::new(), rows: Vec::new(), more: false };
        let change = |node: &str| Change { node: node.into(), before: empty(), now: empty() };
        let mut details = Details { sample: None, changes: vec![change("a"), change("b")], advice: Some(Advice::default()) };
        let before = verdict(Outcome::Missed, fate(&["x"], State::Broken), fate(&["y"], State::Broken));
        details.revise(&before, &verdict(Outcome::Missed, fate(&["x"], State::Broken), fate(&[], State::Clean)), &BTreeSet::new());
        assert_eq!(details.changes.iter().map(|c| c.node.as_str()).collect::<Vec<_>>(), ["a"]);
        assert!(details.advice.is_some());
        details.revise(&before, &verdict(Outcome::Harmless, fate(&[], State::Clean), fate(&[], State::Clean)), &BTreeSet::new());
        assert!(details.changes.is_empty() && details.advice.is_none());
    }
}

/// What is different between two versions of a table.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Difference {
    rows: bool,
    whole: bool,
    columns: BTreeSet<String>,
}

impl Difference {
    fn between(before: &Digest, now: &Digest) -> Self {
        let same = |name: &String, print: &Print| now.columns.iter().any(|(other, p)| other == name && p.same(print));
        let changed = before.columns.iter().filter(|(name, print)| !same(name, print)).map(|(name, _)| name.clone());
        Self { rows: before.rows != now.rows, whole: !before.same_rows(now), columns: changed.collect() }
    }

    /// Leaves out what also changes when nobody touches the data.
    fn without(mut self, restless: Option<&Self>) -> Option<Self> {
        if let Some(restless) = restless {
            if restless.rows {
                return None;
            }
            self.whole &= !restless.whole;
            self.columns.retain(|name| !restless.columns.contains(name));
        }
        (self.rows || self.whole || !self.columns.is_empty()).then_some(self)
    }
}

/// What changes by itself, by node: a column with the time of the build, for example.
#[derive(Default, PartialEq)]
pub struct Restless(BTreeMap<String, Difference>);

impl Restless {
    /// Compares two runs on the same data. Returns the nodes that turned out to be restless in a new way.
    pub fn learn(&mut self, one: &Round, other: &Round) -> BTreeSet<String> {
        let mut new = BTreeSet::new();
        for (id, look) in &one.looks {
            let Some((a, b)) = look.digest.as_ref().zip(other.looks.get(id).and_then(|l| l.digest.as_ref())) else { continue };
            let found = Difference::between(a, b);
            if found != Difference::default() {
                let known = self.0.entry(id.clone()).or_default();
                let before = known.clone();
                known.rows |= found.rows;
                known.whole |= found.whole;
                known.columns.extend(found.columns);
                if *known != before {
                    new.insert(id.clone());
                }
            }
        }
        new
    }

    /// From here on, the columns that change by themselves are left out. The rest of the row should
    /// then stay the same.
    pub fn settle(&mut self) {
        for what in self.0.values_mut() {
            what.whole &= what.columns.is_empty();
        }
    }

    pub fn columns(&self, id: &str) -> BTreeSet<String> {
        self.0.get(id).map(|what| what.columns.clone()).unwrap_or_default()
    }

    /// In words, for people who wonder why something isn't mentioned.
    pub fn notes(&self, project: &Project) -> Vec<String> {
        let name = |id: &str| project.node(id).map_or(id.to_string(), |n| n.name.clone());
        let notes = self.0.iter().filter_map(|(id, what)| {
            if what.rows {
                return Some(format!(
                    "{} has another number of rows after every run, so I can't tell what an attack does to it.",
                    name(id)
                ));
            }
            let columns: Vec<_> = what.columns.iter().map(|c| format!("{}.{c}", name(id))).collect();
            match columns.as_slice() {
                [] => None,
                [one] => Some(format!("{one} changes on every run, so I don't compare it.")),
                many => Some(format!("{} change on every run, so I don't compare them.", many.join(", "))),
            }
        });
        notes.collect()
    }
}

/// What people see when they look at a node after a run.
#[derive(Default)]
pub struct Look {
    /// False when building it failed, or when something before it did.
    pub built: bool,
    /// It wasn't rebuilt, so the table from the last good run is still there.
    pub held: bool,
    /// Nothing when it can't be read any more.
    pub digest: Option<Digest>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Alarm {
    pub node: String,
    /// The check that noticed. None when the node couldn't be built at all.
    pub check: Option<String>,
    /// Whether it keeps everything that follows from being built.
    pub stops: bool,
    pub failures: Option<u64>,
    pub message: Option<String>,
}

/// One time through everything that uses the raw table.
#[derive(Default)]
pub struct Round {
    pub looks: BTreeMap<String, Look>,
    pub alarms: Vec<Alarm>,
}

impl Round {
    fn works(&self, id: &str) -> bool {
        self.looks.get(id).is_some_and(|look| look.built && look.digest.is_some())
    }

    /// Whether what happens here says anything about the gremlin. Tables outside the trial only have
    /// checks that look at it.
    fn counts(&self, id: &str) -> bool {
        self.works(id) || !self.looks.contains_key(id)
    }

    /// Nobody looks up from a light that's always red. One that turns from yellow to red is news.
    fn expects(&self, alarm: &Alarm) -> bool {
        self.alarms.iter().any(|a| a.node == alarm.node && a.check == alarm.check && (a.stops || !alarm.stops))
    }

    /// Takes over what else went wrong in another run on the same data. Returns whether that was
    /// anything new.
    pub fn also(&mut self, other: Self) -> bool {
        // What only works now and then says nothing about the gremlin.
        let failed: Vec<String> = self.looks.keys().filter(|id| self.works(id) && !other.works(id)).cloned().collect();
        for id in &failed {
            self.looks.entry(id.clone()).or_default().built = false;
        }
        let new: Vec<Alarm> = other.alarms.into_iter().filter(|a| !self.expects(a)).collect();
        let found = !new.is_empty() || !failed.is_empty();
        self.alarms.extend(new);
        found
    }

    /// The checks that say the same with or without the gremlin.
    pub fn always_red(&self, project: &Project) -> Vec<String> {
        let nodes = project.nodes.iter().filter(|n| self.counts(&n.id));
        let red = nodes.flat_map(|n| n.checks.iter().map(move |c| (n, c)));
        let red = red.filter(|(n, c)| self.alarms.iter().any(|a| a.node == n.id && a.check.as_ref() == Some(&c.id)));
        red.map(|(n, c)| format!("{} on {}", c.name, n.name)).collect()
    }

    /// The names of nodes that don't even work on good data.
    pub fn broken<'a>(&self, project: &'a Project, after: &[usize]) -> Vec<&'a str> {
        let nodes = after.iter().map(|i| &project.nodes[*i]);
        nodes.filter(|n| n.kind != Kind::Exposure && !self.works(&n.id)).map(|n| n.name.as_str()).collect()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Something noticed, and nobody got to see broken data.
    Caught,
    /// Something noticed, but the broken data was already where people look at it.
    TooLate,
    /// Broken data got through, and nothing noticed.
    Missed,
    /// Nothing noticed, but nothing that people look at has changed either.
    Harmless,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Clean,
    Broken,
    Held,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Fate {
    pub state: State,
    pub before: Option<u64>,
    pub rows: Option<u64>,
    /// The columns that aren't what they should be. Empty when the number of rows is wrong.
    pub columns: Vec<String>,
    /// False when looking at it only gives an error.
    pub readable: bool,
}

/// What came of an attack.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Verdict {
    pub outcome: Outcome,
    pub alarms: Vec<Alarm>,
    pub nodes: BTreeMap<String, Fate>,
    /// The ends of the line that got broken data.
    pub reached: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub node: String,
    #[serde(flatten)]
    pub attack: Attack,
    pub broken: u64,
    pub total: u64,
    #[serde(flatten)]
    pub verdict: Verdict,
    /// True when the project has changed since.
    pub outdated: bool,
    /// Another number for every time the gremlin was let loose.
    pub raid: u64,
    /// Which version of the project this is about.
    #[serde(skip)]
    pub basis: String,
}

/// Compares a round with what the same project makes of good data.
pub fn judge(project: &Project, target: &str, control: &Round, restless: &Restless, round: &Round) -> Verdict {
    let mut nodes: BTreeMap<String, Fate> = BTreeMap::new();
    for node in &project.nodes {
        let broken = |id: &String| nodes.get(id).is_some_and(|fate| fate.state == State::Broken);
        let fate = if node.kind == Kind::Exposure {
            let any = |state| node.parents.iter().any(|p| nodes.get(p).is_some_and(|fate| fate.state == state));
            // A failed check doesn't bring back the old table, so whoever reads it sees the new one.
            let state = if node.parents.iter().any(broken) {
                State::Broken
            } else if any(State::Held) {
                State::Held
            } else if any(State::Clean) {
                State::Clean
            } else {
                continue;
            };
            Fate { state, before: None, rows: None, columns: Vec::new(), readable: true }
        } else {
            let Some(look) = round.looks.get(&node.id).filter(|_| control.works(&node.id)) else { continue };
            let before = control.looks[&node.id].digest.as_ref();
            let rows = before.map(|d| d.rows);
            let difference =
                before.zip(look.digest.as_ref()).and_then(|(a, b)| Difference::between(a, b).without(restless.0.get(&node.id)));
            let (state, now, readable) = match (&look.digest, look.held) {
                (_, true) => (State::Held, rows, true),
                (None, _) => (State::Broken, None, false),
                (Some(digest), _) if difference.is_some() || node.id == target => (State::Broken, Some(digest.rows), true),
                (Some(digest), _) => (State::Clean, Some(digest.rows), true),
            };
            let columns = difference.filter(|d| !d.rows).map(|d| d.columns.into_iter().collect()).unwrap_or_default();
            Fate { state, before: rows, rows: now, columns, readable }
        };
        nodes.insert(node.id.clone(), fate);
    }

    let ends = ends(project).into_iter().filter(|n| n.id != target);
    let reached: Vec<String> = ends.filter(|n| nodes.get(&n.id).is_some_and(|f| f.state == State::Broken)).map(|n| n.id.clone()).collect();
    let mut alarms: Vec<Alarm> = round.alarms.iter().filter(|a| !control.expects(a) && control.counts(&a.node)).cloned().collect();
    let place = |id: &str| project.nodes.iter().position(|n| n.id == id);
    alarms.sort_by_key(|a| (place(&a.node), a.check.clone()));
    let outcome = match (alarms.is_empty(), reached.is_empty()) {
        (false, true) => Outcome::Caught,
        (false, false) => Outcome::TooLate,
        (true, false) => Outcome::Missed,
        (true, true) => Outcome::Harmless,
    };
    Verdict { outcome, alarms, nodes, reached }
}

/// The nodes at the end of the line. An ephemeral model is only a piece of SQL inside other models, so
/// it's never an end itself, and nothing is used by it alone.
fn ends(project: &Project) -> Vec<&Node> {
    let mut used: HashSet<&str> = HashSet::new();
    // Parents come first, so going back, whoever uses a node has always been seen before it.
    for node in project.nodes.iter().rev() {
        if node.kind != Kind::Ephemeral || used.contains(node.id.as_str()) {
            used.extend(node.parents.iter().map(String::as_str));
        }
    }
    project.nodes.iter().filter(|n| n.kind != Kind::Ephemeral && !used.contains(n.id.as_str())).collect()
}

/// Changes when the project handles this table differently, so what an attack showed may no longer hold.
pub fn basis(project: &Project, id: &str) -> String {
    let after = project.after(id);
    let inside = project.nodes.iter().enumerate().filter(|(i, n)| after.contains(i) || n.id == id).map(|(_, n)| n);
    let nodes = inside.chain(inputs(project, id)).flat_map(|n| [n.id.clone(), n.fingerprint.clone()]);
    let parts: Vec<String> = nodes.chain(checks(project, id).into_iter().flat_map(|c| [c.id.clone(), c.fingerprint()])).collect();
    hash(&parts.iter().map(String::as_str).collect::<Vec<_>>())
}

/// Every check that looks at this table or at anything made from it.
fn checks<'a>(project: &'a Project, id: &str) -> Vec<&'a Check> {
    let after = project.after(id);
    let line: HashSet<&str> = after.iter().map(|i| project.nodes[*i].id.as_str()).chain([id]).collect();
    let all = project.nodes.iter().flat_map(|n| n.checks.iter().map(move |c| (n, c)));
    all.filter(|(n, c)| line.contains(n.id.as_str()) || c.needs.iter().any(|id| line.contains(id.as_str()))).map(|(_, c)| c).collect()
}

/// Everything else that a trial reads: what the rest is made from, and what the checks compare it with.
pub fn inputs<'a>(project: &'a Project, id: &str) -> Vec<&'a Node> {
    let checks = checks(project, id);
    let after = project.after(id);
    let compared = |node: &Node| checks.iter().any(|c| c.needs.contains(&node.id));
    let mut used: Vec<usize> = (0..project.nodes.len()).filter(|i| after.contains(i) || compared(&project.nodes[*i])).collect();
    used.extend(project.before(&used));
    used.into_iter().filter(|i| !after.contains(i)).map(|i| &project.nodes[i]).filter(|n| n.id != id).collect()
}

/// The evidence. Too much to send along with every report.
#[derive(Clone, Default, Serialize)]
pub struct Details {
    /// A few of the rows that were broken.
    pub sample: Option<Rows>,
    pub changes: Vec<Change>,
    pub advice: Option<Advice>,
}

impl Details {
    /// Takes back what turned out to change by itself.
    pub fn revise(&mut self, before: &Verdict, now: &Verdict, surprises: &BTreeSet<String>) {
        self.changes.retain(|c| !surprises.contains(&c.node) && before.nodes.get(&c.node) == now.nodes.get(&c.node));
        if !matches!(now.outcome, Outcome::Missed | Outcome::TooLate) {
            self.advice = None;
        }
    }
}

#[derive(Clone, Serialize)]
pub struct Change {
    pub node: String,
    pub before: Rows,
    pub now: Rows,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Advice {
    pub text: String,
    pub file: Option<String>,
    /// What to put in that file. It was tried on the good and on the broken data.
    pub code: Option<String>,
}

/// Collects the evidence while the broken tables are still there. What can't be shown is left out.
pub fn details(
    conn: &Connection,
    project: &Project,
    target: &Node,
    base: &str,
    report: &Report,
    damage: &Damage,
    restless: &Restless,
) -> Details {
    let verdict = &report.verdict;
    let sample = damage.sample.as_ref().filter(|_| report.broken > 0).and_then(|sql| look(conn, sql, EVIDENCE).ok());
    // An end outside the project shows whatever is in the tables it reads.
    let mut shown: Vec<&Node> = Vec::new();
    for end in verdict.reached.iter().filter_map(|id| project.node(id)) {
        let tables = if end.kind == Kind::Exposure { end.parents.iter().filter_map(|id| project.node(id)).collect() } else { vec![end] };
        shown.extend(tables.into_iter().filter(|n| n.id != target.id));
    }
    let mut once = HashSet::new();
    shown.retain(|n| once.insert(&n.id));
    let changes = shown.into_iter().filter_map(|node| {
        let fate = verdict.nodes.get(&node.id).filter(|f| f.state == State::Broken && f.readable)?;
        // The good version of a view would read the broken tables.
        let kept = matches!(node.kind, Kind::Table | Kind::Incremental) && fate.before.max(fate.rows)? <= COMPARABLE;
        kept.then(|| change(conn, node, restless.0.get(&node.id)).ok()).flatten()
    });
    let changes = changes.take(4).collect();
    let advice = matches!(verdict.outcome, Outcome::Missed | Outcome::TooLate).then(|| advice(conn, project, target, base, &report.attack));
    Details { sample, changes, advice }
}

fn change(conn: &Connection, node: &Node, restless: Option<&Difference>) -> Result<Change> {
    let relation = node.relation.as_ref().ok_or_else(|| anyhow::anyhow!("There is no table here"))?;
    let [now, before] = [TRIAL, CONTROL].map(|database| crate::jinja::Relation::table(database, &relation.schema, &relation.name).sql);
    let nothing = BTreeSet::new();
    examples(conn, &node.id, &before, &now, restless.map_or(&nothing, |r| &r.columns))
}

/// A few of the rows that are only in one of two versions of a table.
pub fn examples(conn: &Connection, node: &str, before: &str, now: &str, skip: &BTreeSet<String>) -> Result<Change> {
    let [gone, new] = only(conn, before, now, skip)?.map(|rows| look(conn, &format!("(FROM {rows} ORDER BY ALL)"), EVIDENCE));
    Ok(Change { node: node.into(), before: gone?, now: new? })
}

/// Queries for the rows that are only in the first table, and for those that are only in the second. They
/// are compared by the columns that both have, and fractions only have to be close.
fn only(conn: &Connection, one: &str, other: &str, skip: &BTreeSet<String>) -> Result<[String; 2]> {
    let there: HashMap<String, String> = columns(conn, other)?.into_iter().map(|c| (c.name, c.kind)).collect();
    let shared = columns(conn, one)?.into_iter().filter(|c| !skip.contains(&c.name));
    let list: Vec<String> = shared
        .filter_map(|c| {
            let (name, kinds) = (quote_ident(&c.name), [&c.kind, there.get(&c.name)?]);
            let numbers = kinds.iter().all(|kind| is_number(kind));
            Some(if numbers && kinds.iter().any(|kind| is_float(kind)) {
                format!("round({name}, 6) AS {name}")
            } else if numbers || kinds[0] == kinds[1] {
                name
            } else {
                // Everything can be written as text, but a date isn't a number.
                format!("{name}::VARCHAR AS {name}")
            })
        })
        .collect();
    if list.is_empty() {
        bail!("These two have no column in common");
    }
    let list = list.join(", ");
    let rest = |a: &str, b: &str| format!("(SELECT {list} FROM {a} EXCEPT ALL SELECT {list} FROM {b})");
    Ok([rest(one, other), rest(other, one)])
}

/// How many rows are only in the first table, and how many are only in the second. Nothing when that would
/// take too long.
pub fn turnover(conn: &Connection, before: &str, now: &str) -> Result<Option<(u64, u64)>> {
    if count(conn, before)?.max(count(conn, now)?) > COMPARABLE {
        return Ok(None);
    }
    let [gone, new] = only(conn, before, now, &BTreeSet::new())?;
    Ok(Some((count(conn, &gone)?, count(conn, &new)?)))
}

/// The columns that don't have the same values in both tables. Fractions only have to be close.
pub fn other_values(conn: &Connection, before: &str, now: &str) -> Result<BTreeSet<String>> {
    let nothing = BTreeSet::new();
    Ok(Difference::between(&digest(conn, before, &nothing)?, &digest(conn, now, &nothing)?).columns)
}

/// Which check would have noticed. It's only shown as code when it really does, and when it has
/// nothing to say about the good data.
fn advice(conn: &Connection, project: &Project, target: &Node, base: &str, attack: &Attack) -> Advice {
    let column = attack.column.clone().unwrap_or_default();
    let name = quote_ident(&column);
    let broken = target.relation.as_ref().map(|r| r.sql.clone()).unwrap_or_default();
    let notices = |sql: &dyn Fn(&str) -> String| {
        let bad = |from: &str| within_limit(conn, || failures(conn, &sql(from))).ok();
        bad(base) == Some(0) && bad(&broken).is_some_and(|n| n > 0)
    };
    let short = target.name.rsplit('.').next().unwrap_or(&target.name);
    let own = |what: &str, text: String, sql: &dyn Fn(&str) -> String| {
        let file = file_name(&format!("{short}_{what}"));
        let code = (!is_template(&sql("")) && notices(sql)).then(|| format!("{}\n", sql(&format!("{{{{ {} }}}}", reference(target)))))?;
        Some(Advice { text, file: Some(format!("{}/{file}.sql", project.tests)), code: Some(code) })
    };
    let listed = |column: &str, test: &str, text: String, sql: &dyn Fn(&str) -> String| {
        let quoted = !plain(column) || is_keyword(conn, column);
        let code = Some(yaml(target, column, quoted, test)).filter(|code| !is_template(code) && notices(sql))?;
        Some(Advice { text, file: target.listed.clone(), code: Some(code) })
    };
    let words = |text: String| Advice { text, ..Advice::default() };
    match attack.trick {
        Trick::Twice => {
            let found = key(conn, base).ok().flatten().and_then(|key| {
                let name = quote_ident(&key);
                listed(&key, "unique", format!("Check that {key} is never repeated."), &|from| {
                    format!("SELECT {name} FROM {from} WHERE {name} IS NOT NULL GROUP BY {name} HAVING count(*) > 1")
                })
            });
            found.unwrap_or_else(|| words("No single column tells these rows apart, so you need a check on a combination of columns.".into()))
        }
        Trick::Lost => words(
            "A row that isn't there looks like nothing at all. Compare the number of rows with the system they come from, or with the days before."
                .into(),
        ),
        Trick::Nothing => own("arrived", "Check that something arrived.".into(), &|from| {
            format!("select 'nothing arrived' as problem\nwhere not exists (select 1 from {from})")
        })
        .unwrap_or_else(|| words("Check that something arrived.".into())),
        Trick::Empty => listed(&column, "not_null", format!("Check that {column} is never empty."), &|from| {
            format!("SELECT * FROM {from} WHERE {name} IS NULL")
        })
        .unwrap_or_else(|| {
            words(format!("{column} is already empty in some rows, so a plain not_null would always fail. A test of your own can say how many are normal."))
        }),
        Trick::Gone => words(format!("Name {column} in the first model that reads this table, instead of using select *. Then the build stops when it's gone.")),
        Trick::Strange => {
            let known = look(conn, &format!("(SELECT DISTINCT {name} FROM {base} WHERE {name} IS NOT NULL ORDER BY 1)"), 12).ok();
            let known: Option<Vec<String>> =
                known.filter(|rows| !rows.more).map(|rows| rows.rows.into_iter().filter_map(|mut r| r.pop().flatten()).collect());
            let Some(values) = known else {
                return words(format!(
                    "{column} has too many different values to list. If they come from another table, a relationships check finds the strange ones."
                ));
            };
            // dbt runs a value like var('x'), and puts the others between quotes without looking inside.
            let found = values.iter().all(|v| !is_call(v) && !v.contains('\'')).then(|| {
                let list = values.iter().map(|v| yaml_text(v)).collect::<Vec<_>>().join(", ");
                let quoted = values.iter().map(|v| quote_text(v)).collect::<Vec<_>>().join(", ");
                listed(&column, &format!("accepted_values: {{arguments: {{values: [{list}]}}}}"), format!("Say which values {column} may have."), &|from| {
                    format!("SELECT * FROM {from} WHERE {name} NOT IN ({quoted})")
                })
            });
            found.flatten().unwrap_or_else(|| {
                words(format!("Say which values {column} may have. Some of them mean something else to dbt, so write a test of your own that lists them."))
            })
        }
        Trick::Wild => {
            let highest = look(conn, &format!("(SELECT max({name})::DOUBLE AS highest FROM {base})"), 1).ok();
            let highest = highest.and_then(|rows| rows.rows.first()?.first()?.as_ref()?.parse::<f64>().ok()).filter(|h| h.is_finite() && *h > 0.0);
            let found = highest.and_then(|highest| {
                // One digit is enough for a limit: 40 becomes 80, and 1,234 becomes 2,000.
                let size = 10f64.powf((highest * 2.0).log10().floor());
                let limit = (highest * 2.0 / size).floor() * size;
                let what = format!("{column}_too_big");
                own(&what, format!("Check that {column} stays below a limit. It's {highest} at most today."), &|from| {
                    format!("select * from {from}\nwhere {name} > {limit}")
                })
            });
            found.unwrap_or_else(|| words(format!("Pick a limit for {column} that makes sense, and write a test that looks for rows above it.")))
        }
        Trick::Ahead => own(&format!("{column}_in_the_future"), format!("Check that {column} is never in the future."), &|from| {
            format!("select * from {from}\nwhere {name} > current_date + 1")
        })
        .unwrap_or_else(|| words(format!("{column} already has dates in the future. Pick the last one that makes sense, and write a test that looks for later ones."))),
    }
}

/// A column with another value in every row.
fn key(conn: &Connection, base: &str) -> Result<Option<String>> {
    let columns: Vec<Column> = columns(conn, base)?.into_iter().filter(|c| !is_float(&c.kind) && !is_moment(&c.kind)).take(40).collect();
    if columns.is_empty() {
        return Ok(None);
    }
    let different = columns.iter().map(|c| format!("(count(DISTINCT {}) = count(*))::VARCHAR", quote_ident(&c.name)));
    let sql = format!("SELECT {} FROM {base}", different.collect::<Vec<_>>().join(", "));
    let row = within_limit(conn, || table(conn, &sql, columns.len()))?.pop().unwrap_or_default();
    let mut keys: Vec<String> =
        columns.into_iter().zip(row).filter(|(_, yes)| yes.as_deref() == Some("true")).map(|(c, _)| c.name).collect();
    // In a small table, more columns than the real key can happen to be different everywhere.
    keys.sort_by_key(|name| !name.to_lowercase().ends_with("id"));
    Ok(keys.into_iter().next())
}

/// How a project refers to a raw table.
fn reference(node: &Node) -> String {
    match node.id.strip_prefix("source.").and_then(|id| id.split_once('.')) {
        Some((group, name)) => format!("source({}, {})", jinja_literal(&group.into()), jinja_literal(&name.into())),
        None => format!("ref({})", jinja_literal(&node.name.as_str().into())),
    }
}

/// dbt runs whatever is between these, also when it's in the middle of a value. What's in the data must
/// never become part of the project that way.
fn is_template(code: &str) -> bool {
    ["{{", "{%", "{#"].iter().any(|start| code.contains(start))
}

fn file_name(text: &str) -> String {
    text.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect()
}

fn plain(name: &str) -> bool {
    let odd = ["y", "n", "yes", "no", "on", "off", "true", "false", "null"].contains(&name.to_lowercase().as_str());
    !odd && !name.starts_with(|c: char| c.is_ascii_digit())
        && !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// A column can be called "order", but in SQL that only works in quotes.
fn is_keyword(conn: &Connection, name: &str) -> bool {
    let sql = "SELECT count(*) FROM duckdb_keywords() WHERE keyword_name = lower(?) AND keyword_category <> 'unreserved'";
    conn.query_row(sql, [name], |r| r.get::<_, u64>(0)).map_or(true, |found| found > 0)
}

fn yaml_text(value: &str) -> String {
    if plain(value) { value.into() } else { serde_json::Value::from(value).to_string() }
}

/// The lines for a .yml file that add one check to one column of a raw table.
fn yaml(node: &Node, column: &str, quoted: bool, test: &str) -> String {
    let mut lines = match node.id.strip_prefix("source.").and_then(|id| id.split_once('.')) {
        Some((group, name)) => {
            vec![
                "sources:".into(),
                format!("  - name: {}", yaml_text(group)),
                "    tables:".into(),
                format!("      - name: {}", yaml_text(name)),
            ]
        }
        None => vec!["seeds:".into(), format!("  - name: {}", yaml_text(&node.name))],
    };
    let indent = " ".repeat(if lines.len() > 2 { 8 } else { 4 });
    lines.push(format!("{indent}columns:"));
    lines.push(format!("{indent}  - name: {}", yaml_text(column)));
    if quoted {
        lines.push(format!("{indent}    quote: true"));
    }
    lines.push(format!("{indent}    data_tests:"));
    lines.push(format!("{indent}      - {test}"));
    lines.join("\n") + "\n"
}
