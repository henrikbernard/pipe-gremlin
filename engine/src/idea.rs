//! What the gremlin would do about a problem itself, when a few lines in one file are enough: a row that's missing in a seed, a new
//! value in a list, rows that stay out, or a check that would have noticed something. It only ever adds lines. Every idea is tried in a
//! copy first, and nothing goes in a file before someone says so. What it can't know, such as the name of a new station, people
//! fill in themselves.

pub mod csv;
pub mod keep;
pub mod sql;
pub mod yml;

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use duckdb::Connection;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    attack::{is_number, is_template, plain, yml_lines},
    engine::{Engine, LAST_RUN},
    floor::{CheckStatus, Events, Factory, Shift, Stopped, now},
    idea::{
        keep::{Kept, Patch, Wanted, stamp},
        sql::Slot,
    },
    jinja::{quote_ident, quote_text},
    project::{Kind as Machine, Node, Project, Rule, Site, hash, is_call},
    release::{Room, with_room},
    rig::{self, Draft, Rig, Turn, Verdict, Wish},
    trail::{Lead, Trail, tame},
    warehouse::{self, lock, table},
};

/// How long a try may have taken for another one with a full refresh, without anyone asking for it.
const QUICK: Duration = Duration::from_secs(30);
/// How long the gremlin remembers what it found when it followed a problem back.
const FRESH: Duration = Duration::from_secs(60);
/// How many lines around the new ones people get to see.
const AROUND: usize = 2;

/// What an idea does. In a terminal, people also choose one by this name.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Adds a row to a seed.
    Row,
    /// Adds a value to the list of a check.
    Value,
    /// Leaves rows out of a model.
    Skip,
    /// Takes rows that are there more than once only once.
    Once,
    /// Adds a check.
    Check,
}

impl Kind {
    pub const ALL: [Self; 5] = [Self::Row, Self::Value, Self::Skip, Self::Once, Self::Check];

    pub fn name(self) -> &'static str {
        match self {
            Self::Row => "row",
            Self::Value => "value",
            Self::Skip => "skip",
            Self::Once => "once",
            Self::Check => "check",
        }
    }
}

/// Something that the gremlin would add to one file.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Idea {
    pub id: String,
    pub kind: Kind,
    /// The machine that it changes.
    pub node: String,
    pub name: String,
    /// What it does, such as "Add ST-25 to stations".
    pub what: String,
    /// What people had better know before they say yes.
    pub said: Vec<String>,
    /// With nothing in the blanks yet.
    pub patch: Patch,
    /// Stands for all the other files of the project.
    others: String,
    /// The part of the file where it goes, with the new lines in it.
    pub lines: Vec<Line>,
    /// The new rows, for a seed. What's empty in there is a blank.
    pub form: Option<Form>,
    pub blanks: Vec<Blank>,
    /// What came of it in a copy. Nothing when it wasn't tried yet.
    pub result: Option<rig::State>,
    /// The same with incremental tables from scratch, if that makes a difference.
    pub later: Option<rig::State>,
    /// What it's supposed to do.
    #[serde(skip)]
    aim: Aim,
}

/// How to tell whether an idea does what it's meant for.
#[derive(Clone, Debug, Default)]
struct Aim {
    /// The machine and the check that shouldn't complain any more.
    check: Option<(String, String)>,
    /// How many rows it adds to the machine that it changes, or takes away there.
    adds: Option<u64>,
    takes: Option<u64>,
    /// The checks that are in the files already. Some of them can be new since the last run, just like the one that it adds.
    known: Vec<String>,
    /// The same idea written in another way, for when it doesn't do that.
    or: Option<Box<Idea>>,
}

/// A line of a file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    /// Where it is. One that goes has the number that it had.
    pub number: usize,
    pub text: String,
    pub mark: Mark,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mark {
    Same,
    New,
    /// This is what a line was before something was added to it.
    Old,
}

/// New rows for a seed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Form {
    #[serde(flatten)]
    pub row: csv::Row,
    pub cells: Vec<Vec<Option<String>>>,
    newline: String,
}

/// Something that only people know.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blank {
    /// Which of the new rows it's in, and which of its cells it is.
    pub row: usize,
    pub cell: usize,
    pub column: String,
    /// What someone wrote about that column.
    pub about: String,
    /// What belongs in there: "a whole number".
    pub kind: String,
    /// What the last row has there.
    pub like: String,
    /// Whether a check doesn't want it to be empty.
    pub needed: bool,
    /// Something that would do for a try.
    #[serde(skip)]
    stand_in: String,
}

/// What people want ideas about.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum About {
    /// What's wrong with a machine or a check. Without a name, it's the first thing that's wrong.
    Trail(Option<String>),
    /// An attack that no check noticed.
    Attack { node: String, attack: String },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Nobody asked for any.
    #[default]
    Empty,
    /// Trying them, one after another.
    Trying,
    Done,
}

/// What the gremlin has in mind right now.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    pub stage: Stage,
    pub about: Option<About>,
    /// The id of the machine or check that has the problem, and what people call it.
    pub problem: String,
    pub what: String,
    pub ideas: Vec<Idea>,
    /// What it also thought of, and why that's no good.
    pub notes: Vec<String>,
}

/// What it would do, before it tried any of it.
struct Proposal {
    problem: String,
    what: String,
    ideas: Vec<Idea>,
    notes: Vec<String>,
}

impl Form {
    /// The new lines, with this in the blanks.
    fn text(&self, blanks: &[Blank], typed: &[String]) -> String {
        let mut cells = self.cells.clone();
        for (blank, text) in blanks.iter().zip(typed) {
            cells[blank.row][blank.cell] = Some(text.clone());
        }
        let line = |cells: &Vec<Option<String>>| {
            let cells: Vec<String> = cells.iter().map(|cell| self.row.cell(cell.as_deref().unwrap_or_default())).collect();
            cells.join(&self.row.delimiter)
        };
        let lines: Vec<String> = cells.iter().map(line).collect();
        format!("{}{}{}", self.row.before, lines.join(&self.newline), self.row.after)
    }
}

impl Idea {
    /// What goes in the file, with this in the blanks.
    pub fn filled_in(&self, typed: &[String]) -> Patch {
        match &self.form {
            Some(form) => Patch { text: form.text(&self.blanks, typed), ..self.patch.clone() },
            None => self.patch.clone(),
        }
    }

    /// The names of the blanks, in the same order.
    pub fn names(&self) -> Vec<String> {
        self.form.iter().flat_map(|form| self.blanks.iter().map(|blank| blank.name(form))).collect()
    }

    /// Puts it in the file, with this in the blanks. Not when anything in the project is different from when it was tried.
    pub fn keep(&self, root: &Path, typed: &[String]) -> Result<Kept> {
        ensure!(typed.len() == self.blanks.len(), "Something is missing: {}", list(&self.names()));
        for (name, (blank, text)) in self.names().iter().zip(self.blanks.iter().zip(typed)) {
            ensure!(!text.contains(['\n', '\r', '\0']), "{name} has to fit on one line");
            ensure!(!blank.needed || !text.trim().is_empty(), "{name} can't stay empty, because a check wants something there.");
        }
        let is_same = keep::others(root, &self.patch.file)? == self.others && self.patch.fits(root);
        ensure!(is_same, "The files have changed since I tried this. Let me look again.");
        let patch = self.filled_in(typed);
        if self.form.is_some() {
            self.read_back(root, typed)?;
        }
        let Self { id, kind, node, name, what, .. } = self;
        keep::put(root, &Wanted { id, kind: *kind, node, name, what }, &patch)
    }

    /// Whether the seed is still what it was, with only these rows in it. A word between numbers would turn all of them into text.
    fn read_back(&self, root: &Path, typed: &[String]) -> Result<()> {
        let project = Project::load(&Site::workshop(root))?;
        let node = project.node(&self.node).with_context(|| format!("{} isn't in the project any more", self.name))?;
        let (conn, room) = (warehouse::scratch()?, Room::new(root)?);
        let file = fs::read(&node.path)?;
        let read = |path: &Path| -> Result<_> {
            let from = warehouse::seed(&conn, node, path)?;
            Ok((warehouse::columns(&conn, &from)?, from))
        };
        let read_with = |typed: &[String], name: &str| {
            let copy = room.path.join(name);
            fs::write(&copy, self.filled_in(typed).with(Some(&file))?)?;
            read(&copy)
        };
        let ((before, old), (after, new)) = (read(&node.path)?, read_with(typed, "seed.csv")?);
        if let Some(at) = before.iter().zip(&after).position(|(was, now)| was.kind != now.kind) {
            let (was, now) = (&before[at], &after[at]);
            // With only this one filled in, so that nobody has to change what's fine.
            let is_odd = |i: usize| -> Result<bool> {
                let only: Vec<String> = (0..typed.len()).map(|n| if n == i { typed[n].clone() } else { String::new() }).collect();
                Ok(read_with(&only, "one.csv")?.0[at].kind != was.kind)
            };
            let mut odd = Vec::new();
            for (i, blank) in self.blanks.iter().enumerate() {
                if blank.column == was.name && is_odd(i)? {
                    odd.push(format!("\"{}\"", typed[i]));
                }
            }
            bail!("{} needs {}, and {} would turn it into {}.", was.name, in_words(&was.kind), list(&odd), in_words(&now.kind));
        }
        let lost = warehouse::count(&conn, &format!("(FROM {old} EXCEPT ALL FROM {new})"))?;
        let more = warehouse::count(&conn, &new)?.checked_sub(warehouse::count(&conn, &old)?);
        let rows = self.form.as_ref().map_or(0, |form| form.cells.len() as u64);
        ensure!(before == after && lost == 0 && more == Some(rows), "I can't add that to {} without changing something else.", self.name);
        Ok(())
    }

    /// What goes in the blanks for a try. Only what a check wants to see, or everything.
    fn stand_ins(&self, all: bool) -> Vec<String> {
        self.blanks.iter().map(|blank| if all || blank.needed { blank.stand_in.clone() } else { String::new() }).collect()
    }

    /// Why this isn't an idea after all, now that it was tried. Nothing when it does what it should.
    fn flaw(&self, state: &rig::State) -> Option<String> {
        if let Some(fault) = state.faults.iter().find(|fault| fault.new) {
            return Some(format!("{} can't be built any more", fault.name));
        }
        if let Some(light) = state.lights.iter().find(|light| light.fails() && light.turn == Turn::Broken) {
            return Some(format!("{} fails", light.name));
        }
        if let Some(light) = state.lights.iter().find(|light| matches!(light.turn, Turn::Weaker | Turn::Gone)) {
            return Some(format!("{} finds less than before", light.name));
        }
        if let Some((node, check)) = &self.aim.check {
            let light = state.lights.iter().find(|light| light.node == *node && light.check == *check);
            if light.is_none_or(|light| light.turn != Turn::Fixed) {
                return Some("that isn't enough".into());
            }
        }
        let item = state.items.iter().find(|item| item.cargo.node == self.node).map(|item| &item.cargo);
        let is_other = |cargo: &crate::release::Cargo| {
            let (adds, takes) = (self.aim.adds.unwrap_or(0), self.aim.takes.unwrap_or(0));
            let is_same = cargo.added.is_empty() && cargo.gone.is_empty() && cargo.retyped.is_empty();
            let moves = cargo.arriving.zip(cargo.leaving).map(|there| there == (adds, takes));
            // Some tables are too big to compare row by row. Then at least as many are there as there should be.
            let total = || cargo.before.zip(cargo.after).is_some_and(|(before, after)| before + adds == after + takes);
            !is_same || !moves.unwrap_or_else(total)
        };
        if self.aim.adds.or(self.aim.takes).is_some() && item.is_none_or(is_other) {
            return Some(format!("it changes something else in {} as well", self.name));
        }
        if self.kind == Kind::Check {
            let is_new = |light: &&rig::Light| light.turn == Turn::New && !self.aim.known.contains(&light.check);
            let passes = |light: &rig::Light| light.now.as_ref().is_some_and(|now| now.status == CheckStatus::Passed);
            let new: Vec<_> = state.lights.iter().filter(is_new).collect();
            if !matches!(new[..], [light] if passes(light)) {
                return Some("the check doesn't pass now".into());
            }
        }
        (state.verdict == Some(Verdict::Broken)).then(|| "something else breaks".into())
    }
}

impl Blank {
    /// What people type to say which one they mean: the column, and in front of it the new value when there are several rows.
    fn name(&self, form: &Form) -> String {
        match &form.cells[..] {
            [_] => self.column.clone(),
            rows => {
                let key = rows.get(self.row).and_then(|row| row.iter().flatten().next()).cloned().unwrap_or_default();
                format!("{key}.{}", self.column)
            }
        }
    }
}

/// The lines around a place in a file, with the new text in there.
fn lines(file: &str, slot: &Slot) -> Vec<Line> {
    let new = format!("{}{}{}", &file[..slot.at], slot.text, &file[slot.at..]);
    let (old, new): (Vec<&str>, Vec<&str>) = (file.lines().collect(), new.lines().collect());
    let start = old.iter().zip(&new).take_while(|(old, new)| old == new).count();
    let rest = old.len().min(new.len()) - start;
    let end = old.iter().rev().zip(new.iter().rev()).take(rest).take_while(|(old, new)| old == new).count();
    let line = |number: usize, text: &&str, mark: Mark| Line { number: number + 1, text: text.to_string(), mark };
    let part = |all: &[&str], from: usize, to: usize, mark: Mark| -> Vec<Line> {
        (from..to.min(all.len())).map(|i| line(i, &all[i], mark)).collect()
    };
    [
        part(&new, start.saturating_sub(AROUND), start, Mark::Same),
        part(&old, start, old.len() - end, Mark::Old),
        part(&new, start, new.len() - end, Mark::New),
        part(&new, new.len() - end, new.len() - end + AROUND, Mark::Same),
    ]
    .concat()
}

/// A few of these in a row: "ST-25 and ST-26".
fn list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [most @ .., last] => format!("{} and {last}", most.join(", ")),
    }
}

fn count(n: u64, one: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") }
}

/// What a column takes, for people.
fn in_words(kind: &str) -> &'static str {
    match kind {
        "DATE" => "a date, such as 2026-12-31",
        "BOOLEAN" => "true or false",
        kind if kind.starts_with("TIMESTAMP") => "a date and a time, such as 2026-12-31 18:30:00",
        kind if kind.ends_with("INT") || kind.ends_with("INTEGER") => "a whole number",
        kind if is_number(kind) => "a number",
        _ => "text",
    }
}

/// Finds out what to do, from the files as they are now and those of the last run.
struct Scout<'a> {
    root: &'a Path,
    last: PathBuf,
    project: &'a Project,
    conn: &'a Connection,
}

/// An idea without anything that follows from the rest.
struct Sketch<'a> {
    kind: Kind,
    node: &'a Node,
    what: String,
    said: Vec<String>,
    aim: Aim,
}

/// Either an idea, or why there is none for people. Nothing when there's nothing to say about it.
type Found = Result<Idea, Option<String>>;

impl Scout<'_> {
    /// The text of an idea that has something from the data in it. dbt would run a template, wherever that is.
    fn from_data(slot: Slot) -> Result<Slot, Option<String>> {
        if is_template(&slot.text) { Err(None) } else { Ok(slot) }
    }

    /// A file that's still what it was in the last run. Otherwise, whatever is wrong can already be different.
    fn file(&self, file: Option<&str>) -> Result<(String, String), Option<String>> {
        let name = file.ok_or(None)?;
        let there = fs::read_to_string(self.root.join(name)).map_err(|why| Some(format!("I can't read {name}. {why}")))?;
        if fs::read_to_string(self.last.join(name)).ok().as_ref() != Some(&there) {
            return Err(Some(format!("{name} isn't what it was in the last run. Run the factory, and I may have an idea for it.")));
        }
        Ok((name.into(), there))
    }

    fn idea(&self, sketch: Sketch, file: String, there: Option<&str>, slot: Slot) -> Found {
        let Sketch { kind, node, what, said, aim } = sketch;
        // Nobody should say yes to something that they can't see, such as a character in the name of a column.
        if slot.text.lines().map(|line| line.replace('\t', " ")).any(|line| tame(&line) != line) {
            return Err(None);
        }
        let others = keep::others(self.root, &file).map_err(|why| Some(format!("{why:#}")))?;
        let lines = lines(there.unwrap_or_default(), &slot);
        let was = there.map(|there| stamp(there.as_bytes()));
        let id = hash(&[&file, was.as_deref().unwrap_or_default(), &slot.at.to_string(), &slot.text]);
        let patch = Patch { file, at: slot.at, text: slot.text, was };
        let (node, name) = (node.id.clone(), node.name.clone());
        let (form, blanks) = (None, Vec::new());
        Ok(Idea { id, kind, node, name, what, said, patch, others, lines, form, blanks, result: None, later: None, aim })
    }

    fn node(&self, id: &str) -> Result<&Node, Option<String>> {
        self.project.node(id).ok_or(None)
    }

    /// Rows for a seed that doesn't have these values yet. They can be written in another way where they come from.
    fn row(&self, trail: &Trail, seed: &str, column: &str, values: &[String], written: Option<&[String]>) -> Found {
        let node = self.node(seed)?;
        let (file, there) = self.file(node.file.as_deref())?;
        let delimiter = node.config.get("delimiter").and_then(|d| d.as_str()).unwrap_or(",");
        let row = csv::place(&there, delimiter);
        let row =
            row.ok_or_else(|| Some(format!("I'd add a row to {file}, but I can't tell for sure where a row in there starts and ends.")))?;
        let is_it = |name: &String| name.eq_ignore_ascii_case(column);
        let key = row.names.iter().position(|name| name == column).or_else(|| row.names.iter().position(is_it)).ok_or(None)?;
        // Between NL and DK, it's BE and not be. Unless that doesn't do it.
        let capitals = |text: &String| (*text == text.to_uppercase(), *text == text.to_lowercase());
        let fits = |values: &[String]| row.last.get(key).is_none_or(|last| values.iter().all(|value| capitals(value) == capitals(last)));
        if let Some(written) = written.filter(|written| fits(written) && !fits(values)) {
            let or = self.row(trail, seed, column, values, None).ok().map(Box::new);
            let idea = self.row(trail, seed, column, written, None)?;
            return Ok(Idea { aim: Aim { or, ..idea.aim }, ..idea });
        }
        let from = node.relation.as_ref().map(|relation| relation.sql.clone()).ok_or(None)?;
        let kinds = warehouse::columns(self.conn, &from).map_err(|_| None)?;
        let cells = values.iter().map(|value| (0..row.names.len()).map(|i| (i == key).then(|| value.clone())).collect()).collect();
        let mut blanks = Vec::new();
        for (at, value) in values.iter().enumerate() {
            for (cell, name) in row.names.iter().enumerate().filter(|(cell, _)| *cell != key) {
                let column = kinds.iter().find(|c| c.name.eq_ignore_ascii_case(name)).ok_or(None)?;
                let has = |rule: &Rule| {
                    let checks = node.checks.iter().filter(|check| check.blocking && check.rule.as_ref() == Some(rule));
                    let mut names = checks.filter_map(|check| check.column.as_ref());
                    names.any(|other| other.eq_ignore_ascii_case(name))
                };
                blanks.push(Blank {
                    row: at,
                    cell,
                    column: name.clone(),
                    about: node
                        .columns
                        .iter()
                        .find(|(other, _)| other.eq_ignore_ascii_case(name))
                        .map(|(_, text)| text.clone())
                        .unwrap_or_default(),
                    kind: in_words(&column.kind).into(),
                    like: row.last.get(cell).cloned().unwrap_or_default(),
                    needed: has(&Rule::NotNull),
                    stand_in: self.stand_in(&from, &column.name, &column.kind, has(&Rule::Unique), at, value),
                });
            }
        }
        let form = Form { row, cells, newline: newline(&there).into() };
        let text = form.text(&[], &[]);
        let what = format!("Add {} to {}", list(values), node.name);
        let said =
            if blanks.is_empty() { Vec::new() } else { vec!["I can't know what else belongs in there, so you fill that in.".into()] };
        let check = trail.check.clone().map(|check| (trail.node.clone(), check));
        let aim = Aim { check, adds: Some(values.len() as u64), ..Aim::default() };
        let slot = Self::from_data(Slot { at: form.row.at, text })?;
        let idea = self.idea(Sketch { kind: Kind::Row, node, what, said, aim }, file, Some(&there), slot)?;
        Ok(Idea { form: Some(form), blanks, ..idea })
    }

    /// A value for a try, when a cell can't stay empty: one that another row has, or a new one when every row needs another.
    fn stand_in(&self, from: &str, column: &str, kind: &str, is_unique: bool, at: usize, key: &str) -> String {
        let highest = format!("max({})", quote_ident(column));
        let next = match kind {
            _ if !is_unique => highest,
            "DATE" => format!("{highest} + {}", at + 1),
            kind if is_number(kind) => format!("{highest} + {}", at + 1),
            kind if kind.starts_with("TIMESTAMP") => format!("{highest} + INTERVAL {} DAY", at + 1),
            _ => return key.into(),
        };
        let found = table(self.conn, &format!("SELECT CAST({next} AS VARCHAR) FROM {from}"), 1);
        found.ok().and_then(|mut rows| rows.pop()?.pop()?).unwrap_or_default()
    }

    /// These values in the list of the check that didn't know them.
    fn value(&self, trail: &Trail, values: &[String]) -> Found {
        let node = self.node(&trail.node)?;
        let check = node.checks.iter().find(|check| Some(&check.id) == trail.check.as_ref()).ok_or(None)?;
        let (Some(Rule::Known(known)), Some(column)) = (&check.rule, &check.column) else { return Err(None) };
        // dbt runs a value like var('x'), and puts the others between quotes without looking inside.
        if values.iter().any(|value| is_call(value) || value.contains('\'')) {
            return Err(None);
        }
        let (file, there) = self.file(node.listed.as_deref())?;
        let Some(slot) = yml::add_values(&there, &node.id, column, known, values) else {
            return Err(Some(format!("{} can go in the list of {column} in {file}, but I can't tell where that is.", list(values))));
        };
        let (it, belongs) = if values.len() == 1 { ("it", "belongs") } else { ("they", "belong") };
        let slot = Self::from_data(slot)?;
        let what = format!("Allow {} in {}.{column}", list(values), node.name);
        let said = vec![format!("Only when {it} really {belongs} there. If not, this hides a mistake.")];
        let aim = Aim { check: Some((node.id.clone(), check.id.clone())), ..Aim::default() };
        self.idea(Sketch { kind: Kind::Value, node, what, said, aim }, file, Some(&there), slot)
    }

    /// What a model calls a table that it's made from.
    fn call(base: &str) -> Option<Vec<&str>> {
        let (kind, name) = base.split_once('.')?;
        Some(if kind == "source" {
            [vec!["source"], name.split_once('.').map(|(group, name)| vec![group, name])?].concat()
        } else {
            vec!["ref", name]
        })
    }

    /// Whether the name of a column works in SQL without quotes.
    fn is_plain(&self, name: &str) -> bool {
        plain(name) && !crate::attack::is_keyword(self.conn, name)
    }

    /// Rows with these values stay out of the model that takes them from raw data. Without any, it's the ones where that's empty.
    fn skip(&self, trail: &Trail, base: &str, model: &str, column: &warehouse::Column, values: &[String], rows: u64) -> Found {
        let node = self.node(model)?;
        let base_name = self.node(base)?.name.clone();
        if trail.warns || !matches!(node.kind, Machine::View | Machine::Table | Machine::Incremental) {
            return Err(None);
        }
        let (file, there) = self.file(node.file.as_deref())?;
        let is_simple = |kind: &str| is_number(kind) || ["VARCHAR", "DATE", "BOOLEAN"].contains(&kind) || kind.starts_with("TIMESTAMP");
        if !is_simple(&column.kind) {
            return Err(None);
        }
        let literal = |value: &String| {
            if is_number(&column.kind) && value.parse::<f64>().is_ok_and(f64::is_finite) { value.clone() } else { quote_text(value) }
        };
        let name = if self.is_plain(&column.name) { column.name.clone() } else { quote_ident(&column.name) };
        let unwanted = sql::Unwanted { column: name, values: values.iter().map(literal).collect() };
        let Some(slot) = Self::call(base).and_then(|call| sql::leave_out(&there, &call, &unwanted)) else {
            return Err(Some(format!("Those rows can also stay out of {}, but its SQL isn't simple enough for me to do that.", node.name)));
        };
        let slot = Self::from_data(slot)?;
        let what = format!("Leave {} out of {}", count(rows, "row"), node.name);
        let which =
            if values.is_empty() { format!("have no {}", column.name) } else { format!("have {} as {}", list(values), column.name) };
        let mut said = vec![format!("Rows of {base_name} that {which} don't come in any more.")];
        said.push(if values.is_empty() {
            "That's also so for later ones, and nobody hears about those. Better when someone can fix it where the data comes from.".into()
        } else {
            "When another wrong value arrives, the check still says so. Better when someone can fix it where the data comes from.".into()
        });
        let check = trail.check.clone().map(|check| (trail.node.clone(), check));
        let aim = Aim { check, takes: Some(rows), ..Aim::default() };
        self.idea(Sketch { kind: Kind::Skip, node, what, said, aim }, file, Some(&there), slot)
    }

    /// A model takes rows that are exactly the same only once.
    fn once(&self, trail: &Trail, base: &str, model: &str, rows: u64) -> Found {
        let (node, base_node) = (self.node(model)?, self.node(base)?);
        if trail.warns || !matches!(node.kind, Machine::View | Machine::Table | Machine::Incremental) {
            return Err(None);
        }
        let (file, there) = self.file(node.file.as_deref())?;
        let seed = base_node.file.as_deref().filter(|_| base_node.kind == Machine::Seed);
        let better = seed.map(|seed| format!("Take the double ones out of {seed} if you can. I only add lines, so that's up to you."));
        let Some(slot) = Self::call(base).and_then(|call| sql::only_once(&there, &call)) else {
            return Err(Some(better.unwrap_or_else(|| {
                format!("{} can also take those rows only once, but its SQL isn't simple enough for me to do that.", node.name)
            })));
        };
        let what = format!("Take the same row only once in {}", node.name);
        let (from, by) = (&base_node.name, &node.name);
        let later = format!("Later rows of {from} also come in once when they're the same in everything that {by} takes from there.");
        let said = [Some(later), better].into_iter().flatten().collect();
        let check = trail.check.clone().map(|check| (trail.node.clone(), check));
        let aim = Aim { check, takes: Some(rows), ..Aim::default() };
        self.idea(Sketch { kind: Kind::Once, node, what, said, aim }, file, Some(&there), slot)
    }

    /// The check that would have noticed an attack.
    fn check(&self, workshop: &Engine, node: &str, attack: &str) -> Result<(String, Found)> {
        let advice = workshop.details(node, attack)?.advice.context("Something already notices that, or it does no harm.")?;
        let machine = self.project.node(node).context("That machine isn't in the project")?;
        let what = advice.text.trim_end_matches('.').to_string();
        let about = format!("{}: {}", machine.name, workshop.attacked(node, attack).unwrap_or_default());
        let said = "It would have noticed this attack, and it has nothing against the data that you have now.".to_string();
        let known: Vec<String> = self.project.nodes.iter().flat_map(|node| &node.checks).map(|check| check.id.clone()).collect();
        let aim = Aim { known, ..Aim::default() };
        let sketch = |what| Sketch { kind: Kind::Check, node: machine, what, said: vec![said.clone()], aim: aim.clone() };
        let found = match (&advice.code, &advice.check, &advice.file) {
            // In words only, because it takes something that Gremlin doesn't know.
            (None, ..) => Err(Some(advice.text.clone())),
            (Some(_), Some(new), Some(file)) => {
                let there = fs::read_to_string(self.root.join(file)).with_context(|| format!("Can't read {file}"))?;
                match yml::add_check(&there, node, &new.column, new.quoted, &new.test) {
                    Some(slot) => self.idea(sketch(what), file.clone(), Some(&there), slot),
                    None => Err(Some(format!("{} I can't tell where that goes in {file}, so put it in yourself.", advice.text))),
                }
            }
            (Some(_), Some(new), None) => {
                // Nobody said anything about this seed so far.
                let seed = machine.file.as_deref().filter(|_| machine.kind == Machine::Seed);
                let lines = yml_lines(None, &machine.name, &new.column, new.quoted, &new.test);
                match seed.zip(lines) {
                    Some((seed, lines)) => {
                        let names = ["", "_checks"].map(|end| Path::new(seed).with_file_name(format!("{}{end}.yml", machine.name)));
                        let free = names.iter().find(|name| !self.root.join(name).exists()).context("There's already a file for that")?;
                        let slot = Slot { at: 0, text: format!("version: 2\n\n{lines}") };
                        self.idea(sketch(what), free.to_string_lossy().replace('\\', "/"), None, slot)
                    }
                    None => Err(Some(advice.text.clone())),
                }
            }
            (Some(code), None, Some(file)) if !self.root.join(file).exists() => {
                self.idea(sketch(what), file.clone(), None, Slot { at: 0, text: code.clone() })
            }
            (Some(_), None, file) => Err(Some(format!("There's already a {}.", file.clone().unwrap_or_default()))),
        };
        Ok((about, found))
    }
}

/// How the lines of a file end.
fn newline(file: &str) -> &'static str {
    if file.contains("\r\n") { "\r\n" } else { "\n" }
}

/// The ideas of the gremlin, and what became of them.
pub struct Ideas {
    root: PathBuf,
    workshop: Arc<Engine>,
    rig: Arc<Rig>,
    events: Events,
    stand: Mutex<Stand>,
    followed: Mutex<Option<Followed>>,
}

/// The last problem that it followed back, so that nobody has to wait for that twice.
struct Followed {
    trail: Trail,
    at: Instant,
    /// What came of the last run.
    run: String,
}

#[derive(Default)]
struct Stand {
    state: State,
    /// What's in the files of the project because of it.
    kept: Vec<Kept>,
}

/// What it would try for a trail, before it does that.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Prospects {
    pub ideas: Vec<Prospect>,
    /// What it would like to do, and why it can't.
    pub notes: Vec<String>,
    /// Roughly how long trying them takes.
    pub seconds: u64,
}

/// An idea that nobody tried yet.
#[derive(Clone, Debug, Serialize)]
pub struct Prospect {
    pub what: String,
    pub file: String,
}

impl Ideas {
    /// They're tried in here.
    pub fn beside(workshop: &Arc<Engine>, rig: &Arc<Rig>) -> Self {
        let (.., events) = workshop.shared();
        let (root, workshop, rig) = (workshop.root.clone(), workshop.clone(), rig.clone());
        let stand = Stand { kept: keep::kept(&root), ..Stand::default() };
        Self { root, workshop, rig, events, stand: Mutex::new(stand), followed: Mutex::default() }
    }

    /// Follows a problem in the workshop back to where it starts. Whoever wants ideas about it probably asks for them right after this.
    pub fn follow(&self, name: Option<&str>) -> Result<Option<Trail>> {
        let (at, run) = (Instant::now(), self.last_run());
        let trail = self.workshop.trail(name)?;
        *lock(&self.followed) = trail.clone().map(|trail| Followed { trail, at, run });
        Ok(trail)
    }

    fn last_run(&self) -> String {
        json!(self.workshop.last_run()).to_string()
    }

    /// What it found a moment ago. The data can be different after that, and certainly after a run.
    fn followed(&self, name: &str) -> Option<Trail> {
        let run = self.last_run();
        let is_it = |last: &&Followed| last.trail.check.as_ref().unwrap_or(&last.trail.node) == name;
        lock(&self.followed)
            .as_ref()
            .filter(is_it)
            .filter(|last| last.at.elapsed() < FRESH && last.run == run)
            .map(|last| last.trail.clone())
    }

    pub fn state(&self) -> State {
        lock(&self.stand).state.clone()
    }

    pub fn kept(&self) -> Vec<Kept> {
        lock(&self.stand).kept.clone()
    }

    fn tell<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let kept = keep::kept(&self.root);
        let mut stand = lock(&self.stand);
        stand.kept = kept;
        let result = change(&mut stand.state);
        // Sent while locked, so events arrive in the order things happened.
        let _ = self.events.send(json!({"type": "ideas", "ideas": stand.state, "kept": stand.kept}).to_string().into());
        result
    }

    /// Says once more how things are.
    pub fn announce(&self) {
        self.tell(|_| ());
    }

    fn propose(&self, about: &About) -> Result<Proposal> {
        match about {
            About::Trail(name) => {
                let trail = match name.as_deref().and_then(|name| self.followed(name)) {
                    Some(trail) => trail,
                    None => self.follow(name.as_deref())?.context("Nothing is wrong there.")?,
                };
                self.about_trail(&trail)
            }
            About::Attack { node, attack } => self.with_scout(|scout| {
                let (what, found) = scout.check(&self.workshop, node, attack)?;
                let mut proposal = Proposal { problem: node.clone(), what, ideas: Vec::new(), notes: Vec::new() };
                proposal.add(found);
                Ok(proposal)
            }),
        }
    }

    fn with_scout<T: Send>(&self, work: impl FnOnce(&Scout) -> Result<T> + Send) -> Result<T> {
        with_room(|| {
            let (project, conn) = (Project::load(&Site::workshop(&self.root))?, self.workshop.connect()?);
            let last = self.root.join(".gremlin").join(LAST_RUN);
            work(&Scout { root: &self.root, last, project: &project, conn: &conn })
        })
    }

    /// What can be done about the end of a trail. The most certain one comes first.
    fn about_trail(&self, trail: &Trail) -> Result<Proposal> {
        let problem = trail.check.clone().unwrap_or_else(|| trail.node.clone());
        let mut proposal = Proposal { problem, what: trail.what.clone(), ideas: Vec::new(), notes: Vec::new() };
        if trail.leads.is_empty() {
            return Ok(proposal);
        }
        self.with_scout(|scout| {
            for lead in &trail.leads {
                proposal.add(match lead {
                    Lead::Missing { seed, column, values, written } => scout.row(trail, seed, column, values, written.as_deref()),
                    Lead::Unlisted { values } => scout.value(trail, values),
                    Lead::Unwanted { base, model, column, values, rows } => scout.skip(trail, base, model, column, values, *rows),
                    Lead::Double { base, model, rows } => scout.once(trail, base, model, *rows),
                });
            }
            Ok(proposal)
        })
    }

    /// The ideas for a trail before anyone tried them. When this doesn't work, there are none.
    pub fn prospects(&self, trail: &Trail) -> Prospects {
        let Ok(Proposal { ideas, notes, .. }) = self.about_trail(trail) else { return Prospects::default() };
        let (project, states) = (self.workshop.project(), self.workshop.last_run());
        let took = |id: &String| states.get(id).and_then(|state| state.ms).unwrap_or(0);
        // Both versions of everything that follows.
        let all = ideas.iter().map(|idea| 2 * project.after(&idea.node).into_iter().map(|i| took(&project.nodes[i].id)).sum::<u64>());
        let seconds = all.sum::<u64>() / 1000;
        let ideas = ideas.into_iter().map(|idea| Prospect { what: idea.what, file: idea.patch.file }).collect();
        Prospects { ideas, notes, seconds }
    }

    /// Looks for ideas and tries them, or only the ones of this kind. Returns when it's clear what each of them does.
    pub fn think(&self, shift: Arc<Shift>, about: &About, only: Option<Kind>) -> Result<State> {
        self.rig.forget_ideas(&[]);
        self.tell(|state| *state = State { stage: Stage::Trying, about: Some(about.clone()), ..State::default() });
        let result = shift.unless_stopped(self.try_all(&shift, about, only));
        // Nobody could tell yet whether someone edited something since the last one was tried.
        self.project_changed();
        let mine = self.tell(|state| {
            // When someone stopped it, there can still be one that's done.
            state.ideas.retain(|idea| idea.result.is_some());
            state.stage = Stage::Done;
            if result.is_err() && state.ideas.is_empty() {
                *state = State::default();
            }
            // Whoever hears that it's done may want to go on right away, but not before this is over. After that, there can be other ones.
            drop(shift);
            state.clone()
        });
        result.map(|()| mine)
    }

    fn try_all(&self, shift: &Arc<Shift>, about: &About, only: Option<Kind>) -> Result<()> {
        let mut proposal = self.propose(about)?;
        proposal.ideas.retain(|idea| only.is_none_or(|only| idea.kind == only));
        shift.unless_stopped(Ok(()))?;
        self.tell(|state| {
            (state.problem, state.what) = (proposal.problem, proposal.what);
            (state.ideas, state.notes) = (proposal.ideas.clone(), proposal.notes);
        });
        let mut edits = BTreeSet::new();
        for idea in proposal.ideas {
            let (id, what, file) = (idea.id.clone(), idea.what.clone(), idea.patch.file.clone());
            let judged = shift.unless_stopped(self.judge(shift, idea));
            let judged = match judged {
                Err(why) if why.is::<Stopped>() => return Err(why),
                Err(why) => Err(format!("I couldn't try that. {why:#}")),
                Ok(Ok(idea)) => Ok(idea),
                Ok(Err(flaw)) => Err(format!("But then {flaw}.")),
            };
            if let Ok(idea) = &judged {
                let others = idea.result.iter().flat_map(|result| &result.edits).filter(|edit| edit.path != file);
                edits.extend(others.map(|edit| edit.path.clone()));
            }
            self.tell(|state| match judged {
                Ok(idea) => state.ideas.iter_mut().filter(|other| other.id == id).for_each(|other| *other = idea.clone()),
                Err(why) => {
                    state.ideas.retain(|other| other.id != id);
                    state.notes.push(format!("I also thought of this: {what}. {why}"));
                }
            });
            // The rest was only there to find that out.
            self.make_room(None);
        }
        if !edits.is_empty() {
            let edits: Vec<String> = edits.into_iter().collect();
            let note = format!("That's together with what else changed since the last run: {}.", list(&edits));
            self.tell(|state| state.notes.push(note));
        }
        Ok(())
    }

    /// Throws away every try of an idea, apart from this one and those of the ideas that are done. There's only room for a few at once.
    fn make_room(&self, but: Option<&rig::State>) {
        let state = self.state();
        let done = state.ideas.iter().filter_map(|idea| idea.result.as_ref());
        self.rig.forget_ideas(&done.chain(but).map(|result| result.id.as_str()).collect::<Vec<_>>());
    }

    /// Tries an idea in a copy. Either it does what it should, or this says why not.
    fn judge(&self, shift: &Arc<Shift>, mut idea: Idea) -> Result<Result<Idea, String>> {
        let start = Instant::now();
        // `held` is what came of it so far.
        let attempt = |idea: &Idea, typed: &[String], full_refresh: bool, held: Option<&rig::State>| {
            self.make_room(held);
            let draft = Draft { idea: idea.id.clone(), patch: idea.filled_in(typed), others: idea.others.clone() };
            let state = self.rig.try_idea(shift, &Wish { full_refresh }, draft)?;
            let flaw = idea.flaw(&state);
            Ok::<_, anyhow::Error>((state, flaw))
        };
        let (mut typed, full) = (idea.stand_ins(false), idea.stand_ins(true));
        // What goes wrong because the rest is still empty, and what comes of it when it isn't. `known` is what nobody can help here.
        let fuller = |idea: &Idea, state: &rig::State, flaw: &Option<String>, known: &[String], full_refresh: bool, held: &rig::State| {
            let hidden: Vec<String> = surprises(state).into_iter().filter(|one| !known.contains(one)).collect();
            if flaw.is_none() && hidden.is_empty() {
                return Ok(None);
            }
            let (other, still) = attempt(idea, &full, full_refresh, Some(held))?;
            let left = surprises(&other);
            let why = flaw.clone().or_else(|| hidden.into_iter().find(|one| !left.contains(one)));
            Ok::<_, anyhow::Error>(why.filter(|_| still.is_none()).map(|why| (why, other)))
        };
        let (mut state, mut flaw) = attempt(&idea, &typed, false, None)?;
        if typed != full
            && let Some((why, other)) = fuller(&idea, &state, &flaw, &[], false, &state)?
        {
            idea.said.push(format!("Fill in everything: with only what I know, {why}."));
            (state, flaw, typed) = (other, None, full.clone());
        }
        if !state.lasting.is_empty() && (flaw.is_some() || start.elapsed() < QUICK) {
            let names = list(&state.lasting);
            let (mut later, mut still) = attempt(&idea, &typed, true, Some(&state))?;
            // It can take both of these. Or what's empty is only in the way when a table starts over.
            let known = if flaw.is_some() { Vec::new() } else { surprises(&state) };
            if typed != full
                && let Some((why, other)) = fuller(&idea, &later, &still, &known, true, &state)?
            {
                let when = if flaw.is_some() { "" } else { " with a full refresh" };
                idea.said.push(format!("Fill in everything: with only what I know, {why}{when}."));
                if flaw.is_some() {
                    (later, still, typed) = (other, None, full.clone());
                }
            }
            if flaw.is_some() && still.is_none() {
                let keeps = if state.lasting.len() == 1 { "keeps the rows it has" } else { "keep the rows they have" };
                idea.said.push(format!("It takes a full refresh, because {names} {keeps}."));
                (state, flaw) = (later, None);
            } else if flaw.is_none() && is_other(&state, &later) {
                idea.later = Some(later);
            }
        }
        if typed.iter().any(|text| !text.is_empty()) {
            idea.said.push("To try it, I took the rest from other rows. So it can still turn out different with what you fill in.".into());
        }
        if flaw.is_some()
            && let Some(other) = idea.aim.or.take()
        {
            return self.judge(shift, *other);
        }
        idea.result = Some(state);
        Ok(flaw.map_or(Ok(idea), Err))
    }

    fn idea(&self, id: &str) -> Result<Idea> {
        let idea = lock(&self.stand).state.ideas.iter().find(|idea| idea.id == id && idea.result.is_some()).cloned();
        idea.context("I don't have that idea any more. Let me look again.")
    }

    /// Lets people walk through the factory as it is with this idea.
    pub fn show(&self, id: &str) -> Result<()> {
        self.rig.show(self.idea(id)?.result.unwrap_or_default())
    }

    /// Puts an idea in the file, with this in the blanks.
    pub fn keep(&self, id: &str, typed: &[String]) -> Result<Kept> {
        let kept = self.idea(id).and_then(|idea| idea.keep(&self.root, typed));
        self.project_changed();
        self.rig.project_changed();
        kept
    }

    /// Shows what the project does now that an idea is in there. With something in the blanks, that takes another try.
    pub fn follow_up(&self, shift: Arc<Shift>, id: &str) -> Result<()> {
        let idea = self.idea(id)?;
        let full_refresh = idea.result.as_ref().is_some_and(|result| result.full_refresh);
        if idea.blanks.is_empty() {
            drop(shift);
            return self.show(id);
        }
        self.rig.work(shift, &Wish { full_refresh }).map(drop)
    }

    /// Takes it out of the file again.
    pub fn take_out(&self, id: &str) -> Result<Kept> {
        let kept = keep::take_out(&self.root, id);
        self.project_changed();
        self.rig.project_changed();
        // What someone tried with these lines in there says nothing any more.
        if kept.is_ok() && self.rig.state().outdated {
            self.rig.discard();
        }
        kept
    }

    /// Throws away the ideas. What's in the files stays there.
    pub fn discard(&self) {
        *lock(&self.followed) = None;
        self.rig.forget_ideas(&[]);
        if self.state().stage != Stage::Empty {
            self.tell(|state| *state = State::default());
        }
    }

    /// Someone edited the project, so an idea may not go with the files on disk any more.
    pub fn project_changed(&self) {
        let state = self.state();
        let ids = state.ideas.iter().filter_map(|idea| idea.result.as_ref()).map(|result| result.id.clone());
        let standing: Vec<_> = ids.map(|id| (self.rig.standing_of(&id).unwrap_or((true, None)), id)).collect();
        let is_news = |state: &State| {
            let results = state.ideas.iter().filter_map(|idea| idea.result.as_ref());
            results.zip(&standing).any(|(result, (now, id))| result.id == *id && (result.outdated, &result.idea) != (now.0, &now.1))
        };
        if is_news(&state) || keep::kept(&self.root) != self.kept() {
            self.tell(|state| {
                for result in state.ideas.iter_mut().filter_map(|idea| idea.result.as_mut()) {
                    if let Some((now, _)) = standing.iter().find(|(_, id)| *id == result.id) {
                        (result.outdated, result.idea) = now.clone();
                    }
                }
            });
        }
    }

    /// Throws away ideas that nobody looks at any more. Their tries have copies of real data.
    pub fn tidy(&self) {
        let old = || {
            let state = self.state();
            let mut until = state.ideas.iter().filter_map(|idea| idea.result.as_ref()?.until);
            state.stage == Stage::Done && until.any(|until| now() > until)
        };
        if old()
            && let Ok(_shift) = self.rig.start()
            && old()
        {
            self.discard();
        }
    }
}

impl Proposal {
    fn add(&mut self, found: Found) {
        match found {
            Ok(idea) => self.ideas.push(idea),
            Err(why) => self.notes.extend(why),
        }
    }
}

/// What goes wrong that nobody could get to before, because something in front of it was wrong as well.
fn surprises(state: &rig::State) -> Vec<String> {
    let faults = state.faults.iter().filter(|fault| fault.waited).map(|fault| format!("{} can't be built", fault.name));
    let lights = state.lights.iter().filter(|light| light.fails() && light.waited()).map(|light| format!("{} fails", light.name));
    faults.chain(lights).collect()
}

/// Whether a try with a full refresh has anything else to say.
fn is_other(state: &rig::State, later: &rig::State) -> bool {
    let items = |state: &rig::State| -> Vec<_> {
        let what = |item: &rig::Item| {
            let cargo = &item.cargo;
            (cargo.node.clone(), cargo.before, cargo.after, cargo.arriving, cargo.leaving, cargo.values.clone(), item.stuck.is_some())
        };
        state.items.iter().map(what).collect()
    };
    let lights = |state: &rig::State| -> Vec<_> { state.lights.iter().map(|light| (light.check.clone(), light.turn)).collect() };
    let faults = |state: &rig::State| -> Vec<_> { state.faults.iter().map(|fault| fault.node.clone()).collect() };
    items(state) != items(later) || lights(state) != lights(later) || faults(state) != faults(later) || state.verdict != later.verdict
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::release::{Cargo, Change};

    #[test]
    fn what_a_table_loses_has_to_add_up() {
        let patch = Patch { file: "models/m.sql".into(), at: 0, text: String::new(), was: None };
        let aim = Aim { takes: Some(2), ..Aim::default() };
        let (id, node, name, what, others) = ("a1".into(), "model.m".into(), "m".into(), String::new(), String::new());
        let (said, lines, blanks) = (Vec::new(), Vec::new(), Vec::new());
        let (form, result, later) = (None, None, None);
        let idea = Idea { id, kind: Kind::Skip, node, name, what, said, patch, others, lines, form, blanks, result, later, aim };
        let is_fine = |rows: Option<(u64, u64)>, moves: Option<(u64, u64)>| {
            let mut cargo = Cargo::new("model.m".into(), "m".into(), Machine::Table, Change::Changed);
            (cargo.before, cargo.after) = rows.unzip();
            (cargo.arriving, cargo.leaving) = moves.unzip();
            let state = rig::State { items: vec![rig::Item { cargo, back: false, stuck: None }], ..rig::State::default() };
            idea.flaw(&state).is_none()
        };
        assert!(is_fine(Some((10, 8)), Some((0, 2))));
        // Just as many, but not the same ones.
        assert!(!is_fine(Some((10, 8)), Some((1, 3))));
        // It's too big to look at every row, so it only knows how many there are. And without that, it knows nothing.
        assert!(is_fine(Some((10, 8)), None) && !is_fine(Some((10, 7)), None) && !is_fine(None, None));
    }
}
