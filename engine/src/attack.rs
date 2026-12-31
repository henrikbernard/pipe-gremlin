//! What the gremlin does to raw data, and how to tell whether anyone noticed. It only breaks copies,
//! in a database that's thrown away afterwards.
//!
//! What it takes to do that in DuckDB is in here as well. The same for Postgres is in postgres.rs.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    path::Path,
};

use anyhow::{Result, bail};
use duckdb::Connection;
use serde::Serialize;
use serde_json::Value as Json;

use crate::{
    jinja::{quote_ident, quote_text},
    project::{CONTROL, Check, Kind, Node, Project, TRIAL, hash, is_call, jinja_literal},
    warehouse::{Column, Rows, columns, count, failures, look, table, within_limit},
    yaml,
};

pub mod postgres;

/// What a row is called in the SQL below. The names of the columns aren't known beforehand.
const ROW: &str = "gremlin_row";
/// From this many rows on, picking about the right share of them is close enough.
const MANY: u64 = 100_000;
/// How many rows are kept to show what happened.
const EVIDENCE: usize = 5;
/// What the tests of a column are called since dbt 1.8. It has a line of its own.
const NEW_WORD: &str = "data_tests:";
/// Comparing larger tables row by row only to show an example takes too long.
pub(crate) const COMPARABLE: u64 = 1_000_000;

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
            kind if is_text(kind) => add(Trick::Strange, "strange", format!("{name} has values nobody has seen before")),
            kind if is_number(kind) => add(Trick::Wild, "wild", format!("{name} is sometimes 100 times too big")),
            kind if is_moment(kind) => add(Trick::Ahead, "ahead", format!("{name} is sometimes 10 years too late")),
            _ => {}
        }
    }
    all
}

// DuckDB writes its types in capitals, and Postgres doesn't.

fn is_text(kind: &str) -> bool {
    ["VARCHAR", "text", "character varying", "character", "citext"].contains(&kind)
}

pub(crate) fn is_number(kind: &str) -> bool {
    let whole = kind.strip_prefix('U').unwrap_or(kind);
    ["TINYINT", "SMALLINT", "INTEGER", "BIGINT", "HUGEINT", "smallint", "integer", "bigint", "numeric"].contains(&whole)
        || is_float(kind)
        || (kind.starts_with("DECIMAL(") && kind.ends_with(')'))
}

fn is_float(kind: &str) -> bool {
    ["DOUBLE", "FLOAT", "double precision", "real"].contains(&kind)
}

fn is_moment(kind: &str) -> bool {
    ["DATE", "date"].contains(&kind) || (["TIMESTAMP", "timestamp"].iter().any(|start| kind.starts_with(start)) && !kind.ends_with(']'))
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
#[derive(Clone, Debug, Default)]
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

fn tolerance(kind: &str) -> f64 {
    if ["FLOAT", "real"].contains(&kind) { CLOSE_FLOAT } else { CLOSE }
}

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
    pub(crate) fn rows(&self) -> u64 {
        self.rows
    }

    /// Whether nothing at all is different.
    pub fn is_same(&self, other: &Self) -> bool {
        Difference::between(self, other) == Difference::default()
    }

    /// The columns that have other values in a later version.
    pub fn other_values(&self, now: &Self) -> BTreeSet<String> {
        Difference::between(self, now).columns
    }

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

    /// Whether it has another number of rows after every run. Then nothing can be said about it.
    pub(crate) fn counts(&self, id: &str) -> bool {
        self.0.get(id).is_some_and(|what| what.rows)
    }

    /// Which columns have other values in the later one of two versions of this table, apart from what changes by itself. They're
    /// empty when other rows are there, and there's nothing when it's all the same.
    pub(crate) fn news(&self, id: &str, before: &Digest, now: &Digest) -> Option<BTreeSet<String>> {
        Difference::between(before, now).without(self.0.get(id)).map(|difference| difference.columns)
    }

    /// In words, for people who wonder why something isn't mentioned. `cause` is what we'd like to know the effect of.
    pub fn notes(&self, project: &Project, cause: &str) -> Vec<String> {
        let name = |id: &str| project.node(id).map_or(id.to_string(), |n| n.name.clone());
        let notes = self.0.iter().filter_map(|(id, what)| {
            if what.rows {
                return Some(format!("{} has another number of rows after every run, so I can't tell what {cause} does to it.", name(id)));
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
#[derive(Clone, Default)]
pub struct Look {
    /// False when building it failed, or when something before it did.
    pub built: bool,
    /// It wasn't rebuilt, so the table from the last good run is still there.
    pub held: bool,
    /// Nothing when it can't be read any more. Empty for a step that makes no table.
    pub digest: Option<Digest>,
    /// What was there before, when nothing got as far as making it again. If that's still the same, it's held as well.
    pub was: Option<Digest>,
    /// How many rows there still are when it's held, if that isn't what the good data gives.
    pub rows: Option<u64>,
}

/// How broken data gets to a machine in real life, although a trial doesn't show it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Way {
    pub when: When,
    /// The step that brings it there.
    pub step: String,
    /// The machine that it comes from.
    pub from: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum When {
    /// The load does it itself, so before anything can notice.
    Load,
    /// Another step does it that isn't in the trial.
    Run,
    /// It takes another run.
    Next,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Alarm {
    pub node: String,
    /// The check that noticed. None when the node couldn't be built at all.
    pub check: Option<String>,
    /// The step that ended with an error, in a pipeline of someone's own code.
    pub step: Option<String>,
    /// Whether it keeps everything that follows from being built.
    pub stops: bool,
    pub failures: Option<u64>,
    pub message: Option<String>,
    /// The tables that the step had already changed by then.
    pub changed: Vec<String>,
}

impl Alarm {
    fn is_like(&self, other: &Self) -> bool {
        self.node == other.node && self.check == other.check && self.step == other.step
    }
}

/// One time through everything that uses the raw table.
#[derive(Default)]
pub struct Round {
    pub looks: BTreeMap<String, Look>,
    pub alarms: Vec<Alarm>,
    /// The checks that had something to look at, but never got their turn: the machine and the check.
    pub waiting: BTreeSet<(String, String)>,
    /// The steps that got to the end, in a pipeline of someone's own code.
    pub done: BTreeSet<String>,
    /// How broken data would get to these machines as well. So they aren't as broken as they'd be in real life, and neither is
    /// what's made from them.
    pub ways: BTreeMap<String, Vec<Way>>,
    /// The views that always show what's in their tables, whatever stops.
    pub live: BTreeSet<String>,
    /// What stopped a run on the same data, but not every one of them.
    flukes: Vec<Alarm>,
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
    pub(crate) fn expects(&self, alarm: &Alarm) -> bool {
        self.alarms.iter().any(|a| a.is_like(alarm) && (a.stops || !alarm.stops))
    }

    /// What stopped this round and didn't stop the other one. On the same data, that's bad luck.
    pub fn bad_luck(&self, other: &Self) -> Option<&Alarm> {
        let stopped = |alarm: &Alarm| other.alarms.iter().any(|a| a.stops && a.is_like(alarm));
        self.alarms.iter().find(|alarm| alarm.stops && !stopped(alarm))
    }

    /// What didn't get its turn in this run is no reason to doubt what another one on the same data found there.
    pub fn fill_in(&mut self, other: &Self) {
        for (id, look) in &other.looks {
            if self.looks.get(id).is_none_or(|own| !own.built) {
                self.looks.insert(id.clone(), look.clone());
            }
        }
        let failed = |step: &String| self.alarms.iter().any(|alarm| alarm.step.as_ref() == Some(step));
        self.done.extend(other.done.iter().filter(|step| !failed(step)).cloned());
    }

    /// What stopped this run, when all of that also goes wrong now and then on good data.
    fn fluke(&self, control: &Self) -> Option<&Alarm> {
        let known = |alarm: &Alarm| control.flukes.iter().any(|fluke| fluke.is_like(alarm));
        let mut stops = self.alarms.iter().filter(|alarm| alarm.stops && (known(alarm) || !control.expects(alarm)));
        let first = stops.next().filter(|alarm| known(alarm))?;
        stops.all(known).then_some(first)
    }

    /// Takes over what else went wrong in another run on the same data. Returns whether that was
    /// anything new.
    pub fn also(&mut self, other: Self) -> bool {
        // What only works now and then says nothing about the gremlin.
        let failed: Vec<String> = self.looks.keys().filter(|id| self.works(id) && !other.works(id)).cloned().collect();
        for id in &failed {
            self.looks.entry(id.clone()).or_default().built = false;
        }
        self.done.retain(|step| other.done.contains(step));
        let new: Vec<Alarm> = other.alarms.into_iter().filter(|a| !self.expects(a)).collect();
        let found = !new.is_empty() || !failed.is_empty();
        self.flukes.extend(new.iter().filter(|alarm| alarm.stops).cloned());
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

/// The step, the check or the machine that this is about.
fn culprit(project: &Project, alarm: &Alarm) -> String {
    let node = project.node(&alarm.node);
    let name = node.map_or("", |node| node.name.as_str());
    match (&alarm.step, &alarm.check) {
        (Some(step), _) => format!("The step {step}"),
        (None, Some(check)) => {
            let check = node.and_then(|node| node.checks.iter().find(|c| c.id == *check)).map_or("a check", |c| c.name.as_str());
            format!("{check} on {name}")
        }
        (None, None) => name.into(),
    }
}

/// What went wrong there, for someone who wants to do something about it. It comes after another sentence.
pub fn reason(project: &Project, alarm: &Alarm) -> String {
    let message = alarm.message.as_deref().map(|message| format!(" {message}")).unwrap_or_default();
    let what = match (&alarm.step, &alarm.check) {
        (Some(_), _) => " stops with an error:",
        (None, Some(_)) => " stops everything.",
        (None, None) => ":",
    };
    format!(" {}{what}{message}", culprit(project, alarm))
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
    /// Nothing noticed, but nothing that people look at has changed either. Only when it's clear that nothing has.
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

impl Fate {
    /// For what nobody can look into, although it's clear what became of it.
    fn unseen(state: State) -> Self {
        Self { state, before: None, rows: None, columns: Vec::new(), readable: true }
    }
}

/// What came of an attack.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Verdict {
    pub outcome: Outcome,
    pub alarms: Vec<Alarm>,
    pub nodes: BTreeMap<String, Fate>,
    /// The ends of the line that got broken data.
    pub reached: Vec<String>,
    /// How far it got when that's none of them, because people may look at something in between as well. After an alarm, only
    /// what comes after it.
    pub far: Vec<String>,
    /// The checks that didn't get to look at what's new, on machines that aren't held: the machine and the check.
    pub waiting: Vec<(String, String)>,
    /// Why nobody can tell what came of it after all.
    #[serde(skip)]
    pub doubt: Option<String>,
    /// What people have to know to make sense of this: the machines that would get broken data in another way as well.
    #[serde(skip)]
    pub blind: Vec<(String, Way)>,
}

impl Verdict {
    /// For an attack that had nothing to break.
    pub fn nothing() -> Self {
        Self {
            outcome: Outcome::Harmless,
            alarms: Vec::new(),
            nodes: BTreeMap::new(),
            reached: Vec::new(),
            far: Vec::new(),
            waiting: Vec::new(),
            doubt: None,
            blind: Vec::new(),
        }
    }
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
    // A step that normally gets to the end says something when it doesn't, whatever its tables are like.
    let counts = |a: &&Alarm| control.counts(&a.node) || a.step.as_ref().is_some_and(|step| control.done.contains(step));
    let mut alarms: Vec<Alarm> = round.alarms.iter().filter(|a| !control.expects(a)).filter(counts).cloned().collect();
    let place = |id: &str| project.nodes.iter().position(|n| n.id == id);
    alarms.sort_by_key(|a| (place(&a.node), a.check.clone()));
    let alarmed = !alarms.is_empty();
    let mut all = fates(project, target, control, restless, round, None);
    // Whoever was warned can do something before the next run. Otherwise it goes on from there, run after run.
    while !alarmed && round.ways.values().flatten().any(|way| way.when == When::Next) {
        let next = fates(project, target, control, restless, round, Some(&all));
        let further = next.dark.len() > all.dark.len();
        all = next;
        if !further {
            break;
        }
    }
    let Fates { nodes, dark, spared, loaded, ways } = all;

    let broken = |node: &&Node| node.id != target && nodes.get(&node.id).is_some_and(|fate| fate.state == State::Broken);
    let reached: Vec<String> = ends(project, &dark).into_iter().filter(broken).map(|node| node.id.clone()).collect();
    let far = if reached.is_empty() { furthest(project, target, &nodes, &alarms) } else { Vec::new() };
    let outcome = match (alarms.is_empty(), reached.is_empty()) {
        (false, true) => Outcome::Caught,
        (false, false) => Outcome::TooLate,
        (true, false) => Outcome::Missed,
        (true, true) => Outcome::Harmless,
    };

    let doubt = if let Some(fluke) = round.fluke(control) {
        // Nobody knows how far it would have got without that.
        Some(format!("{} stopped this one, but it also goes wrong now and then with good data.", culprit(project, fluke)))
    } else {
        // It doesn't matter what's in a table when it's clear what became of everything that's made from it. What a step does
        // that makes no table is always an end. And no alarm can keep the load from what it does itself.
        let last: HashSet<&str> = ends(project, &HashSet::new()).into_iter().map(|node| node.id.as_str()).collect();
        let shows = |node: &&Node| {
            let id = node.id.as_str();
            dark.contains(id) && (node.kind == Kind::Step || last.contains(id)) && !(alarmed && loaded.contains(id))
        };
        let hidden = project.nodes.iter().filter(shows).map(|node| node.name.as_str()).collect::<Vec<_>>().join(", ");
        let there = format!("get to {hidden}, where nobody can tell what it did. The notes say why.");
        // What stopped it, or else whatever warned.
        let stops = alarms.iter().any(|alarm| alarm.stops);
        let loud: Vec<&Alarm> = alarms.iter().filter(|alarm| alarm.stops == stops).collect();
        let other = |alarm: &Alarm| behind(project, alarm).into_iter().filter(|id| spared.contains(id)).collect::<HashSet<_>>();
        // With what's really in there, it might not have gone off. Then what it left behind says nothing either, and neither
        // does a view of that.
        let shaky = loud.iter().all(|alarm| !other(alarm).is_empty());
        let mut vague: HashSet<&str> = spared.iter().copied().chain(loud.iter().flat_map(|a| &a.changed).map(String::as_str)).collect();
        for node in project.nodes.iter().filter(|node| round.live.contains(&node.id)) {
            if node.parents.iter().any(|id| vague.contains(id.as_str())) {
                vague.insert(&node.id);
            }
        }
        match loud.first() {
            Some(alarm) if shaky && reached.iter().all(|id| vague.contains(id.as_str())) => {
                let names = project.nodes.iter().filter(|node| other(alarm).contains(node.id.as_str())).map(|node| node.name.as_str());
                let names = names.collect::<Vec<_>>().join(", ");
                Some(format!("{} noticed this, but {names} would be different in real life. The notes say why.", culprit(project, alarm)))
            }
            _ if hidden.is_empty() || !reached.is_empty() => None,
            // Nobody knows whether that was in time.
            Some(alarm) => Some(format!("{} noticed this, but it can also {there}", culprit(project, alarm))),
            None => Some(format!("This can {there}")),
        }
    };
    let held = |id: &String| nodes.get(id).is_some_and(|fate| fate.state == State::Held);
    let waiting = round.waiting.iter().filter(|(node, _)| !held(node)).cloned().collect();
    let tells = |id: &str| doubt.is_some() || (alarmed && loaded.contains(id));
    let blind = ways.into_iter().filter(|(id, _)| tells(id)).map(|(id, way)| (id.to_string(), way)).collect();
    Verdict { outcome, alarms, nodes, reached, far, waiting, doubt, blind }
}

/// The last tables with broken data in them. After an alarm, those are the ones made from where it went off, and what a failing
/// step left behind.
fn furthest(project: &Project, target: &str, nodes: &BTreeMap<String, Fate>, alarms: &[Alarm]) -> Vec<String> {
    let broken = |node: &&Node| {
        let there = node.id != target && !matches!(node.kind, Kind::Step | Kind::Exposure);
        there && nodes.get(&node.id).is_some_and(|fate| fate.state == State::Broken)
    };
    let after = |id: &str| project.after(id).into_iter().map(|i| &project.nodes[i]);
    let past = |alarm: &Alarm, id: &String| {
        alarm.changed.contains(id) || alarm.changed.iter().chain([&alarm.node]).any(|from| after(from).any(|node| node.id == *id))
    };
    let noticed = |id: &String| alarms.iter().any(|alarm| alarm.check.is_some() && alarm.node == *id);
    let late = |id: &String| alarms.is_empty() || (!noticed(id) && alarms.iter().any(|alarm| past(alarm, id)));
    let all = project.nodes.iter().filter(broken).filter(|node| late(&node.id) && !after(&node.id).any(|node| broken(&node)));
    all.map(|node| node.id.clone()).collect()
}

/// The machines that something works with, by what it did in the end.
fn behind<'p>(project: &'p Project, alarm: &Alarm) -> Vec<&'p str> {
    if let Some(step) = &alarm.step {
        let makers = project.nodes.iter().flat_map(|node| &node.makers).filter(|maker| maker.step == *step);
        return makers.flat_map(|maker| &maker.takes).map(String::as_str).collect();
    }
    let Some(node) = project.node(&alarm.node) else { return Vec::new() };
    let needs = node.checks.iter().filter(|check| Some(&check.id) == alarm.check.as_ref()).flat_map(|check| &check.needs);
    needs.map(String::as_str).chain([node.id.as_str()]).collect()
}

#[derive(Default)]
struct Fates<'p> {
    /// What became of every machine, for as far as anyone can tell.
    nodes: BTreeMap<String, Fate>,
    /// Where broken data can be without anyone seeing it.
    dark: HashSet<&'p str>,
    /// What gets less broken data here than it would in real life.
    spared: HashSet<&'p str>,
    /// The dark ones that would be fine without what the load does itself.
    loaded: HashSet<&'p str>,
    /// How broken data would get to these machines as well.
    ways: Vec<(&'p str, Way)>,
}

impl Fates<'_> {
    /// Whether there's broken data in this machine, or there can be.
    fn is_spoiled(&self, id: &str) -> bool {
        self.dark.contains(id) || self.nodes.get(id).is_some_and(|fate| fate.state == State::Broken)
    }
}

/// `now` is what this run left everywhere, for whoever wants to know what the next one does with that.
fn fates<'p>(project: &'p Project, target: &str, control: &Round, restless: &Restless, round: &Round, now: Option<&Fates>) -> Fates<'p> {
    let mut all = Fates::default();
    for (at, node) in project.nodes.iter().enumerate() {
        let look = round.looks.get(&node.id);
        let known = control.looks.contains_key(&node.id);
        let among = |some: &HashSet<&str>| node.parents.iter().any(|id| some.contains(id.as_str()));
        let any = |state| node.parents.iter().any(|id| all.nodes.get(id).is_some_and(|fate| fate.state == state));
        let (blind, less) = (among(&all.dark), among(&all.spared));
        // What it looks like here.
        let shown = match (node.kind, look) {
            // A failed check doesn't bring back the old table, so whoever reads it sees the new one.
            (Kind::Exposure, _) if any(State::Broken) => Some(Fate::unseen(State::Broken)),
            (Kind::Exposure, _) if blind => None,
            (Kind::Exposure, _) => [State::Held, State::Clean].into_iter().find(|state| any(*state)).map(Fate::unseen),
            // Nobody can look into this one, but it's clear that it didn't get its turn, or who broke it.
            (_, Some(look)) if look.held && !known => Some(Fate { before: look.rows, rows: look.rows, ..Fate::unseen(State::Held) }),
            _ if node.id == target && (look.is_none() || !control.works(target)) => Some(Fate::unseen(State::Broken)),
            (_, Some(look)) if control.works(&node.id) => match node.kind {
                Kind::Step if !look.built => Some(Fate::unseen(State::Held)),
                // Nobody can see what it did with that, only that it had to work with it.
                Kind::Step if any(State::Broken) => Some(Fate::unseen(State::Broken)),
                Kind::Step if blind => None,
                Kind::Step => Some(Fate::unseen(State::Clean)),
                _ => compare(node, target, control, restless, look),
            },
            _ => None,
        };
        // Nothing comes from a machine that's fine. Of one that's still to come, nobody can say that it is.
        let brings = |way: &&Way| match (way.when, now) {
            (When::Next, now) => now.is_some_and(|now| now.is_spoiled(&way.from)),
            _ => all.is_spoiled(&way.from) || !project.nodes[..at].iter().any(|before| before.id == way.from),
        };
        let ways: Vec<&Way> = round.ways.get(&node.id).into_iter().flatten().filter(brings).collect();
        let live = round.live.contains(&node.id);
        // That something looks fine proves nothing when it would get more broken data in real life. What's already wrong is wrong.
        let certain = |fate: &Fate| match fate.state {
            State::Broken => fate.readable || ways.is_empty(),
            State::Held => ways.is_empty() && !(live && less),
            State::Clean => ways.is_empty() && !less,
        };
        let fate = shown.clone().filter(certain);
        let held = fate.as_ref().is_some_and(|fate| fate.state == State::Held);
        if !held && (less || !ways.is_empty()) {
            all.spared.insert(&node.id);
        }
        let fed = blind || any(State::Broken) || !ways.is_empty();
        // Of a step without a table, it's only clear that it had to work with broken data. One that stopped with an error
        // did notice. That's how people write checks of their own.
        let clear = fate.as_ref().is_some_and(|fate| fate.state != State::Broken || node.kind != Kind::Step);
        // Something that never works has nothing to hide, unless it does work with broken data.
        let works = if known {
            control.works(&node.id) || round.works(&node.id)
        } else {
            look.is_some() || matches!(node.kind, Kind::Exposure | Kind::Ephemeral)
        };
        if fed && works && !clear {
            let only_load = if live {
                let fine = |id: &str| all.loaded.contains(id) || !(all.dark.contains(id) || all.spared.contains(id));
                shown.is_some() && node.parents.iter().all(|id| fine(id))
            } else {
                let other = shown.is_none_or(|fate| fate.state == State::Broken || (fate.state == State::Clean && (less || blind)));
                !ways.is_empty() && ways.iter().all(|way| way.when == When::Load) && !other
            };
            all.dark.insert(&node.id);
            if only_load {
                all.loaded.insert(&node.id);
            }
        }
        all.ways.extend(ways.into_iter().map(|way| (node.id.as_str(), way.clone())));
        all.nodes.extend(fate.map(|fate| (node.id.clone(), fate)));
    }
    all
}

/// What became of a table that people can read when the data is good. None when nobody can tell.
fn compare(node: &Node, target: &str, control: &Round, restless: &Restless, look: &Look) -> Option<Fate> {
    let known = restless.0.get(&node.id);
    let before = control.looks[&node.id].digest.as_ref();
    let rows = before.map(|d| d.rows);
    let difference = before.zip(look.digest.as_ref()).and_then(|(one, now)| Difference::between(one, now).without(known));
    // What nobody wrote in is exactly what it was, also when every run gives it another number of rows.
    let same = |(was, now): (&Digest, &Digest)| {
        was.is_same(now) || (!restless.counts(&node.id) && Difference::between(was, now).without(known).is_none())
    };
    let held = look.held || look.was.as_ref().zip(look.digest.as_ref()).is_some_and(same);
    let (state, now, readable) = match (&look.digest, held) {
        (digest, true) => (State::Held, digest.as_ref().map(|digest| digest.rows).or(look.rows).or(rows), true),
        (None, _) => (State::Broken, None, false),
        (Some(digest), _) if difference.is_some() || node.id == target => (State::Broken, Some(digest.rows), true),
        // Nobody can say that this is the way it should be.
        _ if restless.counts(&node.id) => return None,
        (Some(digest), _) => (State::Clean, Some(digest.rows), true),
    };
    let columns = difference.filter(|d| !d.rows).map(|d| d.columns.into_iter().collect()).unwrap_or_default();
    Some(Fate { state, before: if state == State::Held { now } else { rows }, rows: now, columns, readable })
}

/// The nodes at the end of the line. An ephemeral model is only a piece of SQL inside other models, so
/// it's never an end itself, and nothing is used by it alone. The same goes for a step that makes no table: people
/// still look at what it reads. And when nobody can tell what became of the last machine, the line ends before it.
/// A log of how many rows a table has isn't made from what's in it, so people look at that table as well.
fn ends<'p>(project: &'p Project, vague: &HashSet<&str>) -> Vec<&'p Node> {
    let passes = |node: &Node| matches!(node.kind, Kind::Ephemeral | Kind::Step);
    let mut used: HashSet<&str> = HashSet::new();
    // Parents come first, so going back, whoever uses a node has always been seen before it.
    for node in project.nodes.iter().rev() {
        if !(passes(node) || vague.contains(node.id.as_str())) || used.contains(node.id.as_str()) {
            used.extend(node.parents.iter().filter(|id| !node.counts.contains(id)).map(String::as_str));
        }
    }
    project.nodes.iter().filter(|node| !passes(node) && !used.contains(node.id.as_str())).collect()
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
    /// The lines for gremlin.yml that say what that file is for.
    pub listing: Option<String>,
    /// The same as in the code, when that's a check for one column in a .yml file.
    #[serde(skip)]
    pub check: Option<NewCheck>,
}

/// A check for a column that doesn't have it yet.
#[derive(Clone, Debug)]
pub struct NewCheck {
    pub column: String,
    /// Whether the name only works in quotes.
    pub quoted: bool,
    /// What it looks for, the way a .yml file says that.
    pub test: String,
}

impl Advice {
    /// dbt refuses a column that has both "tests" and "data_tests". So this takes the old word when that's already there.
    pub fn in_their_words(mut self, root: &Path) -> Self {
        let there = self.file.as_ref().and_then(|file| fs::read_to_string(root.join(file)).ok()).unwrap_or_default();
        let read = |text: &str| yaml::parse(text).unwrap_or_default();
        if let Some(code) = self.code.as_mut().filter(|code| has_old_word(&read(code), &read(&there))) {
            let line = |line: &str| if line.trim() == NEW_WORD { line.replace(NEW_WORD, "tests:") } else { line.into() };
            *code = code.lines().map(|text| line(text) + "\n").collect();
        }
        self
    }
}

/// Whether a column in the first one already has tests under the old word in the second one.
fn has_old_word(mine: &Json, theirs: &Json) -> bool {
    ["sources", "seeds", "tables", "columns"].iter().any(|key| {
        let [mine, theirs] = [mine, theirs].map(|all| all[key].as_array().map(Vec::as_slice).unwrap_or_default());
        mine.iter().any(|one| {
            let named = |other: &&Json| other["name"] == one["name"];
            // Only dbt knows what a template comes down to. When nothing else has this name, it can be that one.
            let hidden = |other: &&Json| !theirs.iter().any(|other| named(&other)) && other["name"].as_str().is_some_and(is_template);
            let mut same = theirs.iter().filter(|other| named(other) || hidden(other));
            same.any(|other| (*key == "columns" && !other["tests"].is_null()) || has_old_word(one, other))
        })
    })
}

/// The tables where people get to see what came of it. An end outside the project shows whatever is in the ones that it reads.
pub fn shown<'p>(project: &'p Project, target: &Node, reached: &[String]) -> Vec<&'p Node> {
    let mut shown: Vec<&Node> = Vec::new();
    for end in reached.iter().filter_map(|id| project.node(id)) {
        let tables = if end.kind == Kind::Exposure { end.parents.iter().filter_map(|id| project.node(id)).collect() } else { vec![end] };
        shown.extend(tables.into_iter().filter(|node| node.id != target.id));
    }
    let mut once = HashSet::new();
    shown.retain(|node| once.insert(&node.id));
    shown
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
    let changes = shown(project, target, &verdict.reached).into_iter().filter_map(|node| {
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
pub fn turnover(conn: &Connection, before: &str, now: &str, skip: &BTreeSet<String>) -> Result<Option<(u64, u64)>> {
    if count(conn, before)?.max(count(conn, now)?) > COMPARABLE {
        return Ok(None);
    }
    let [gone, new] = only(conn, before, now, skip)?;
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
    let source = target.id.strip_prefix("source.").and_then(|id| id.split_once('.'));
    let own = |what: &str, text: String, sql: &dyn Fn(&str) -> String| {
        let file = file_name(&format!("{short}_{what}"));
        let code = (!is_template(&sql("")) && notices(sql)).then(|| format!("{}\n", sql(&reference(source, &target.name))))?;
        Some(Advice { text, file: Some(format!("{}/{file}.sql", project.tests)), code: Some(code), ..Advice::default() })
    };
    let listed = |column: &str, test: &str, text: String, sql: &dyn Fn(&str) -> String| {
        let quoted = !plain(column) || is_keyword(conn, column);
        let code = yml_lines(source, &target.name, column, quoted, test).filter(|_| notices(sql))?;
        let check = Some(NewCheck { column: column.into(), quoted, test: test.into() });
        Some(Advice { text, file: target.listed.clone(), code: Some(code), check, ..Advice::default() })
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
        Trick::Empty => {
            let (text, sql) = (format!("Check that {column} is never empty."), |from: &str| format!("SELECT * FROM {from} WHERE {name} IS NULL"));
            let red = || {
                format!("{column} is already empty in some rows, so a plain not_null would always fail. A test of your own can say how many are normal.")
            };
            listed(&column, "not_null", text.clone(), &sql).unwrap_or_else(|| words(if notices(&sql) { text } else { red() }))
        }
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
            let highest = highest.and_then(|rows| rows.rows.first()?.first()?.as_ref()?.parse::<f64>().ok());
            let found = highest.and_then(|highest| Some((highest, safe_limit(highest)?))).and_then(|(highest, limit)| {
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
        .unwrap_or_else(|| words(format!("Pick the last date that makes sense for {column}, and write a test that looks for later ones."))),
    }
}

/// Well above the highest value of today. One digit is enough: 40 becomes 80, and 1,234 becomes 2,000.
pub(crate) fn safe_limit(highest: f64) -> Option<f64> {
    let size = 10f64.powf((highest * 2.0).log10().floor());
    Some((highest * 2.0 / size).floor() * size).filter(|limit| highest > 0.0 && limit.is_finite())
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

/// How a dbt project refers to a raw table: a source and a table in it, or a seed with this name.
pub(crate) fn reference(source: Option<(&str, &str)>, seed: &str) -> String {
    match source {
        Some((group, name)) => format!("{{{{ source({}, {}) }}}}", jinja_literal(&group.into()), jinja_literal(&name.into())),
        None => format!("{{{{ ref({}) }}}}", jinja_literal(&seed.into())),
    }
}

/// dbt runs whatever is between these, also when it's in the middle of a value. What's in the data must
/// never become part of the project that way.
pub(crate) fn is_template(code: &str) -> bool {
    ["{{", "{%", "{#"].iter().any(|start| code.contains(start))
}

pub(crate) fn file_name(text: &str) -> String {
    text.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect()
}

pub(crate) fn plain(name: &str) -> bool {
    let odd = ["y", "n", "yes", "no", "on", "off", "true", "false", "null"].contains(&name.to_lowercase().as_str());
    !odd && !name.starts_with(|c: char| c.is_ascii_digit())
        && !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// A column can be called "order", but in SQL that only works in quotes.
pub(crate) fn is_keyword(conn: &Connection, name: &str) -> bool {
    let sql = "SELECT count(*) FROM duckdb_keywords() WHERE keyword_name = lower(?) AND keyword_category <> 'unreserved'";
    conn.query_row(sql, [name], |r| r.get::<_, u64>(0)).map_or(true, |found| found > 0)
}

pub(crate) fn yaml_text(value: &str) -> String {
    if plain(value) { value.into() } else { serde_json::Value::from(value).to_string() }
}

/// The lines for a .yml file that add one check to one column of a raw table: a source and a table in it, or a seed with this name.
/// None when dbt would run a part of it.
pub(crate) fn yml_lines(source: Option<(&str, &str)>, seed: &str, column: &str, quoted: bool, test: &str) -> Option<String> {
    let mut lines = match source {
        Some((group, name)) => {
            vec![
                "sources:".into(),
                format!("  - name: {}", yaml_text(group)),
                "    tables:".into(),
                format!("      - name: {}", yaml_text(name)),
            ]
        }
        None => vec!["seeds:".into(), format!("  - name: {}", yaml_text(seed))],
    };
    let indent = " ".repeat(if lines.len() > 2 { 8 } else { 4 });
    lines.push(format!("{indent}columns:"));
    lines.push(format!("{indent}  - name: {}", yaml_text(column)));
    if quoted {
        lines.push(format!("{indent}    quote: true"));
    }
    lines.push(format!("{indent}    {NEW_WORD}"));
    lines.push(format!("{indent}      - {test}"));
    let code = lines.join("\n") + "\n";
    // Older versions of dbt put a name between quotes without looking for one inside.
    (!is_template(&code) && !column.contains('"')).then_some(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{Maker, Profile, blank};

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

    #[test]
    fn bad_luck_only_says_something_about_who_had_it() {
        let round = |failed: &[&str]| {
            let steps = ["silver", "marts"];
            let turns = steps.iter().take_while(|step| !failed.contains(step)).count();
            let digest = || digest(&Connection::open_in_memory().unwrap(), "(SELECT 1 AS id)", &BTreeSet::new()).ok();
            let look = |i: usize| Look { built: i < turns, digest: digest(), ..Look::default() };
            let alarm = |step: &&str| Alarm { node: step.to_string(), step: Some(step.to_string()), stops: true, ..Alarm::default() };
            Round {
                looks: steps.iter().enumerate().map(|(i, step)| (step.to_string(), look(i))).collect(),
                alarms: failed.iter().map(alarm).collect(),
                done: steps[..turns].iter().map(|step| step.to_string()).collect(),
                ..Round::default()
            }
        };
        let (mut control, mut last) = (round(&[]), round(&["silver"]));
        assert_eq!(last.bad_luck(&control).unwrap().node, "silver");
        last.fill_in(&control);
        assert!(control.also(last));
        assert!(control.counts("silver") && control.counts("marts") && control.done == ["marts".to_string()].into());
        let fluke = |failed: &[&str]| round(failed).fluke(&control).map(|alarm| alarm.node.clone());
        assert_eq!(
            [fluke(&["silver"]), fluke(&["marts"]), fluke(&["silver", "marts"]), fluke(&[])],
            [Some("silver".into()), None, None, None]
        );
    }

    /// What comes of an attack when these machines did this: the name, what it's made from, and what it did. What's before a dot in
    /// the name is the step that makes it. After what it did comes how it would get broken data as well: from the load, from
    /// another step, or in the next run. That's from everything that it's made from, unless it says from what. `stopped` has
    /// whatever went off.
    fn verdict(stopped: &str, machines: &[(&str, &str, &str)]) -> Verdict {
        let step_of = |name: &str| name.split('.').next().unwrap_or_default().to_string();
        let nodes = machines.iter().map(|(name, parents, _)| {
            let parents: Vec<String> = parents.split_whitespace().map(str::to_string).collect();
            let maker = Maker { step: step_of(name), run: String::new(), takes: parents.clone(), old: Vec::new() };
            let kind = match *name {
                "export" => Kind::Step,
                "view" => Kind::View,
                _ => Kind::Table,
            };
            Node { parents, makers: vec![maker], ..blank(name.to_string(), name.to_string(), kind) }
        });
        let project = Project {
            dbt: None,
            name: String::new(),
            target: String::new(),
            way: crate::project::Way::Own,
            nodes: nodes.collect(),
            notices: Vec::new(),
            obstacles: Vec::new(),
            tests: String::new(),
            profile: Profile::default(),
        };
        let print = |rows: &str| digest(&Connection::open_in_memory().unwrap(), &format!("(FROM (VALUES {rows}) t(id))"), &BTreeSet::new());
        let look = |rows: &str| Look { built: true, digest: print(rows).ok(), ..Look::default() };
        let (mut control, mut round, mut restless) = (Round::default(), Round::default(), Restless::default());
        round.live.insert("view".into());
        for (name, parents, did) in machines {
            let has = |word: &str| did.split(", ").any(|part| part == word);
            let now = match did.split(", ").next().unwrap() {
                _ if has("held") || has("elsewhere") => Look { held: true, ..Look::default() },
                "fine" => look("(1)"),
                "broken" => look("(2)"),
                "varies" => look("(1), (1)"),
                "slow" | "unread" => Look { digest: None, ..look("(1)") },
                "never" => Look::default(),
                other => panic!("{other}?"),
            };
            if has("varies") {
                restless.0.insert(name.to_string(), Difference { rows: true, ..Difference::default() });
            }
            // Nobody can say what's in these when the data is good.
            if !has("slow") && !has("elsewhere") {
                control.looks.insert(name.to_string(), if has("never") { Look::default() } else { look("(1)") });
            }
            // This one only took too long this time.
            if !has("unread") {
                round.looks.insert(name.to_string(), now);
            }
            for part in did.split(", ") {
                let (word, from) = part.split_once(" from ").unwrap_or((part, parents));
                let Some((_, when)) =
                    [("load", When::Load), ("other", When::Run), ("next", When::Next)].into_iter().find(|(w, _)| *w == word)
                else {
                    continue;
                };
                let ways = from.split_whitespace().map(|from| Way { when, step: word.into(), from: from.into() });
                round.ways.insert(name.to_string(), ways.collect());
            }
        }
        for name in stopped.split(", ").filter(|name| !name.is_empty()) {
            let (name, stops) = name.strip_suffix(" warns").map_or((name, true), |name| (name, false));
            let step = name.strip_prefix("step ").map(str::to_string);
            let mine = |id: &str| step.as_ref().is_some_and(|step| step_of(id) == *step);
            let node = machines.iter().map(|(id, ..)| *id).find(|id| mine(id)).unwrap_or(name).to_string();
            let changed = machines.iter().filter(|(id, _, did)| mine(id) && *did == "broken").map(|(id, ..)| id.to_string()).collect();
            control.done.extend(step.clone());
            let check = step.is_none().then(|| "check".to_string());
            round.alarms.push(Alarm { node, check, step, stops, changed, ..Alarm::default() });
        }
        judge(&project, "raw", &control, &restless, &round)
    }

    fn judged(stopped: &str, machines: &[(&str, &str, &str)]) -> String {
        let verdict = verdict(stopped, machines);
        let doubt = verdict
            .doubt
            .unwrap_or_default()
            .replace(", where nobody can tell what it did. The notes say why.", "")
            .replace("a check on ", "");
        let said = [format!("{:?}", verdict.outcome), verdict.reached.join(" "), doubt];
        said.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(": ")
    }

    #[test]
    fn people_can_look_at_something_in_between_as_well() {
        let far = |stopped: &str, machines: &[(&str, &str, &str)]| verdict(stopped, machines).far.join(" ");
        let (raw, clean) = (("raw", "", "broken"), ("clean", "raw", "broken"));
        // Such as a table that a log is made from.
        let log = |sales, view, log| [raw, clean, ("sales", "clean", sales), ("view", "clean", view), ("log", "sales view", log)];
        assert_eq!(far("", &log("broken", "broken", "fine")), "sales view");
        assert_eq!(far("", &log("fine", "fine", "fine")), "clean");
        assert_eq!(far("", &log("broken", "broken", "broken")), "", "it's at the end of the line");
        // Whoever noticed something has seen that one.
        assert_eq!(far("clean", &log("held", "broken", "held")), "view");
        for stopped in ["view warns", "clean warns, view warns"] {
            assert_eq!(far(stopped, &log("fine", "broken", "fine")), "", "{stopped}");
        }
        assert_eq!(far("clean", &log("held", "held", "held")), "");
        // But a step can stop halfway.
        let half = |two| [raw, ("silver.one", "raw", "broken"), ("silver.two", "raw", two), ("total", "silver.one silver.two", "held")];
        assert_eq!([far("step silver", &half("held")), far("silver.two", &half("broken"))], ["silver.one", ""]);
        let shown = [raw, ("silver.one", "raw", "broken"), ("silver.two", "raw", "broken"), ("view", "silver.two", "broken")];
        let shown = [&shown[..], &[("total", "silver.one view", "held")]].concat();
        assert_eq!(far("step silver", &shown), "silver.one view");
    }

    #[test]
    fn a_result_is_only_clear_when_the_end_of_the_line_is() {
        let (raw, clean) = (("raw", "", "broken"), ("clean", "raw", "broken"));
        // Nobody knows what's in a table that takes too long to read, only whether a step got to it.
        let huge = |did, sales| [raw, ("huge", "raw", did), ("sales", "raw", sales)];
        assert_eq!(judged("", &huge("slow", "fine")), "Harmless: This can get to huge");
        assert_eq!(judged("sales", &huge("slow", "held")), "Caught: sales noticed this, but it can also get to huge");
        assert_eq!(judged("sales", &huge("slow, held", "held")), "Caught");
        assert_eq!(judged("", &huge("unread", "fine")), "Harmless: This can get to huge");
        // It can also be the raw table that takes too long. When Postgres refuses the rows, nothing changes.
        let export = |raw, rest| [("raw", "", raw), ("export", "raw", rest), ("sales", "raw", rest)];
        for raw in ["slow", "unread"] {
            assert_eq!(judged("", &export(raw, "fine")), "Harmless: This can get to export", "{raw}");
        }
        assert_eq!(judged("raw", &export("slow, held", "held")), "Caught");
        // A step that stops with an error is how people write checks of their own.
        assert_eq!(judged("export", &[raw, ("export", "raw", "held"), ("sales", "raw", "fine")]), "Caught");

        // In the middle, it doesn't matter.
        let line = |total| [raw, clean, ("some", "clean", "varies"), ("huge", "some", "slow"), ("total", "huge", total)];
        assert_eq!([judged("", &line("fine")), judged("", &line("broken"))], ["Harmless", "Missed: total"]);
        assert_eq!(judged("total", &line("held")), "Caught");
        // But the line can also end there.
        assert_eq!(judged("", &line("fine")[..4]), "Missed: clean");
        assert_eq!(judged("", &[raw, ("some", "raw", "varies"), ("huge", "some", "slow")]), "Harmless: This can get to huge");
        // What never works stays the way it is.
        assert_eq!(
            [judged("", &[raw, clean, ("dead", "clean", "never")]), judged("clean", &[raw, clean, ("dead", "clean", "never")])],
            ["Harmless", "Caught"]
        );
        // Whatever it is, it's fine when it didn't get its turn.
        for last in ["held", "slow, held", "varies, held", "elsewhere"] {
            assert_eq!(judged("clean", &[raw, clean, ("last", "clean", last)]), "Caught", "{last}");
        }
    }

    /// Not every step runs in a trial. What the others make would get broken data in real life.
    #[test]
    fn what_is_not_in_the_trial_proves_nothing() {
        let (raw, clean, forecast) = (("raw", "", "broken"), ("clean", "raw", "broken"), ("forecast", "clean", "elsewhere, other"));
        assert_eq!(judged("", &[raw, clean, forecast]), "Missed: clean");
        let direct = |sales| [raw, ("forecast", "raw", "elsewhere, other"), ("sales", "raw", sales)];
        assert_eq!(judged("", &direct("fine")), "Harmless: This can get to forecast");
        assert_eq!(judged("sales", &direct("held")), "Caught: sales noticed this, but it can also get to forecast");
        // The attack doesn't get as far as the forecast.
        assert_eq!(judged("", &[raw, ("clean", "raw", "fine"), forecast]), "Harmless");

        // The same goes for what's made from it, also when that gets broken data in another way.
        for parents in ["forecast", "clean forecast"] {
            let total = |did| [raw, clean, ("sales", "clean", "fine"), forecast, ("total", parents, did), ("last", "total", did)];
            assert_eq!(judged("", &total("fine")), "Harmless: This can get to last", "{parents}");
            assert_eq!(judged("", &total("broken")), "Missed: last", "{parents}");
            assert_eq!(judged("clean", &total("held")), "Caught", "{parents}");
        }

        // A view shows what's in its tables, also when nothing about it changes here.
        for did in ["fine", "held"] {
            let view = [raw, ("forecast", "raw", "elsewhere, other"), ("view", "forecast", did)];
            assert_eq!(judged("", &view), "Harmless: This can get to view", "{did}");
        }

        // Two steps can work on one table, and only one of them is in the trial.
        for did in ["fine", "held", "varies", "slow", "unread"] {
            for way in ["load", "other", "next"] {
                let both = &*format!("{did}, {way}");
                assert_eq!(judged("", &[raw, clean, ("both", "raw", both)]), "Missed: clean", "{both}");
                assert_eq!(judged("", &[raw, ("both", "raw", both)]), "Harmless: This can get to both", "{both}");
                // Nobody can keep the load from what it does itself, and there's still time before the next run.
                let sure = ["fine", "held"].contains(&did) && way != "other";
                let wanted = if sure { "Caught" } else { "Caught: clean noticed this, but it can also get to both" };
                assert_eq!(judged("clean", &[raw, clean, ("sales", "clean", "held"), ("both", "raw", both)]), wanted, "{both}");
            }
        }
        assert_eq!(judged("", &[raw, ("both", "raw", "broken, other")]), "Missed: both");
        // Nothing gets there from what stayed the same.
        let same = ("same", "raw", "fine");
        assert_eq!(judged("", &[raw, same, ("both", "same", "fine, other"), ("last", "both", "fine")]), "Harmless");
        for (way, wanted) in [("other from same", "Harmless"), ("other from raw", "Harmless: This can get to both")] {
            assert_eq!(judged("", &[raw, same, ("both", "raw same", &format!("fine, {way}"))]), wanted, "{way}");
        }
        // A step can also look up how far it got the last time, in a table that comes after it. That only matters in the next
        // run, and only when this one left broken data there.
        let far = |newest| [raw, ("sales", "raw", "fine, next from newest"), ("newest", "sales", newest), ("total", "sales", "fine")];
        for (newest, wanted) in [("fine", "Harmless"), ("varies", "Harmless"), ("broken", "Missed: newest")] {
            assert_eq!(judged("", &far(newest)), wanted, "{newest}");
        }
        let far = [raw, ("sales", "raw", "fine, next from newest"), ("newest", "raw", "broken"), ("total", "newest", "fine")];
        assert_eq!(judged("", &far), "Harmless: This can get to sales");
        // It takes one run more to get to what's older than that.
        let older = [raw, ("oldest", "", "fine, next from older"), ("older", "", "fine, next from raw"), ("total", "raw", "fine")];
        assert_eq!(judged("", &older), "Harmless: This can get to oldest, older");
        assert_eq!(judged("total", &older), "Caught");
        // Nobody can say what's in a table that comes after it.
        let around = [raw, ("sales", "raw", "fine, other from newest"), ("newest", "sales", "fine")];
        assert_eq!(judged("", &around), "Harmless: This can get to newest");
    }

    /// What the load makes itself is there before anything can notice. That's no reason to doubt who did.
    #[test]
    fn nobody_is_in_time_for_what_the_load_does_itself() {
        let (raw, clean, log) = (("raw", "", "broken"), ("clean", "raw", "broken"), ("log", "raw", "elsewhere, load"));
        // A view always shows what's in its tables, also when a step doesn't get its turn.
        for (name, parents, quiet, stopped) in [
            ("total", "log", "elsewhere, load", "elsewhere, load"),
            ("total", "log", "fine", "held"),
            ("view", "log", "elsewhere", "elsewhere"),
            ("view", "log sales", "fine", "held"),
        ] {
            assert_eq!(judged("clean", &[raw, clean, ("sales", "clean", "held"), log, (name, parents, stopped)]), "Caught", "{parents}");
            let found = judged("", &[raw, ("sales", "raw", "fine"), log, (name, parents, quiet)]);
            assert_eq!(found, format!("Harmless: This can get to {name}"));
        }
        // But whatever works with that later could have waited.
        let (sales, total) = (("sales", "raw", "fine"), ("total", "log", "fine"));
        for more in [vec![total], vec![("export", "log", "fine")], vec![total, ("view", "log total", "fine")]] {
            let last = more.last().unwrap().0;
            let found = judged("sales warns", &[vec![raw, sales, log], more].concat());
            assert_eq!(found, format!("Caught: sales noticed this, but it can also get to {last}"));
        }
        // So can another step that brings something in.
        let forecast = ("forecast", "raw", "elsewhere, other");
        let found = judged("sales", &[raw, sales, log, forecast, ("view", "log forecast", "elsewhere")]);
        assert_eq!(found, "Caught: sales noticed this, but it can also get to view");
    }

    /// The load can also count its rows, for example. When less comes in, that count is lower too.
    #[test]
    fn an_alarm_about_something_else_than_real_life_proves_nothing() {
        let (raw, count) = (("raw", "", "broken"), ("count", "raw", "elsewhere, load"));
        let report = |did| [raw, count, ("clean", "raw", "broken"), ("report", "clean count", did)];
        let doubt = "would be different in real life. The notes say why.";
        assert_eq!(judged("step report", &report("held")), format!("Caught: The step report noticed this, but count {doubt}"));
        // Then what it left behind proves nothing either, but it's no secret when it got through somewhere else.
        assert_eq!(judged("step report", &report("broken")), format!("TooLate: report: The step report noticed this, but count {doubt}"));
        let sales = [report("broken").to_vec(), vec![("sales", "clean", "broken")]].concat();
        assert_eq!(judged("step report", &sales), "TooLate: report sales");
        // A view shows what it had already changed by then.
        let half = [raw, count, ("report.total", "raw", "broken"), ("report.ratio", "count", "held"), ("view", "report.total", "broken")];
        assert_eq!(judged("step report", &half), format!("TooLate: view: The step report noticed this, but count {doubt}"));
        // Someone else noticed it as well, or the step doesn't work with that.
        assert_eq!(judged("clean, step report", &report("held")), "Caught");
        assert_eq!(judged("step sales", &[raw, count, ("total", "count", "held"), ("sales", "raw", "held")]), "Caught");
        // A check on something that's made from it.
        let total = [raw, count, ("total", "raw count", "broken"), ("last", "total", "held")];
        assert_eq!(judged("total", &total), format!("Caught: total noticed this, but total {doubt}"));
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

    /// Older projects say "tests", and dbt refuses a column with both.
    #[test]
    fn the_advice_takes_the_word_that_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let written =
            "seeds: [{name: users, tests: [mine], columns: [{name: id, tests: [unique]}, {name: 'data_tests:', data_tests: [unique]}]}]
sources:
  - {name: old, tables: [{name: users, columns: [{name: id, data_tests: [unique]}, {name: 'data_tests:', tests: [unique]}]}]}
  - {name: users, tables: [{name: users}]}
  - {name: \"{{ var('raw') }}\", tables: [{name: users, columns: [{name: id, tests: [unique]}]}]}";
        fs::write(dir.path().join("all.yml"), written).unwrap();
        let word = |source: Option<&str>, column: &str, file: &str| {
            let code =
                yml_lines(source.map(|source| (source, "users")), "users", column, false, "accepted_values: ['data_tests:']").unwrap();
            let advice = Advice { file: Some(file.into()), code: Some(code.clone()), ..Advice::default() }.in_their_words(dir.path());
            let now = advice.code.unwrap();
            let changed: Vec<&str> =
                now.lines().zip(code.lines()).filter(|(now, before)| now != before).map(|(now, _)| now.trim()).collect();
            assert_eq!((now.lines().count(), now.ends_with('\n')), (code.lines().count(), true));
            changed.join(" ")
        };
        assert_eq!(
            (word(None, "id", "all.yml"), word(None, "data_tests:", "all.yml"), word(None, "name", "all.yml")),
            ("tests:".into(), "".into(), "".into())
        );
        assert_eq!((word(Some("old"), "id", "all.yml"), word(Some("old"), "data_tests:", "all.yml")), ("".into(), "tests:".into()));
        assert_eq!((word(Some("new"), "id", "all.yml"), word(Some("new"), "name", "all.yml")), ("tests:".into(), "".into()));
        assert_eq!((word(Some("users"), "id", "all.yml"), word(None, "id", "no.yml")), Default::default());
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
        let verdict = |outcome, a, b| Verdict { outcome, nodes: [("a".to_string(), a), ("b".to_string(), b)].into(), ..Verdict::nothing() };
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
