//! The same for a Postgres that someone fills with code of their own. This is the only code that writes there.
//!
//! Everything happens in one transaction: the new rows, the new tables, the views that show them, what it takes to undo all
//! that, and the line in the list of releases. So whoever reads meanwhile sees either all of it or nothing.

use std::{
    collections::{BTreeMap, BTreeSet},
    thread,
    time::{Duration, Instant},
};

use ::postgres::{Client, Transaction, error::SqlState};
use anyhow::{Context, Result, anyhow, bail};
use duckdb::Connection;
use serde::{Deserialize, Serialize};

use super::{Entry, KEPT, LIVE, Outdated, UNTOUCHED, What, is_id, standing};
use crate::{
    blueprint::{
        self, Blueprint, Count, Counter, HASHES, Hands, Item, KEPT_BY, Leaning, Link, PLAIN, Print, Routine, Table, View, ask, make_all,
        plainly,
    },
    floor::Shift,
    jinja::{quote_ident, quote_text},
    postgres::{self, Address, Name, Own, is, refused},
    project::JOURNAL,
    warehouse::Patience,
};

/// How many milliseconds one try waits for whoever has a table open. Everyone who comes after it has to wait as well. And
/// when two wait for each other, Postgres ends one of them after a second. That should never be the other one.
const TRY: i32 = 500;
/// How long it keeps trying. Meanwhile, nobody else can write in these tables.
const LONGEST: Duration = Duration::from_secs(10 * 60);
const REST: Duration = Duration::from_millis(400);

/// A table or view as it was at some moment.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<Table>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<View>,
    pub hands: Hands,
    /// Stands for its rows. A view that keeps none of its own has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub print: Option<Print>,
}

impl Seen {
    pub fn of(all: &Blueprint, name: &Name) -> Option<Self> {
        let (table, view) = (all.tables.get(name).cloned(), all.views.get(name).cloned());
        let hands = all.hands.get(name).cloned().unwrap_or_default();
        (table.is_some() || view.is_some()).then_some(Self { table, view, hands, print: None })
    }

    /// What it says about itself, for as far as another version says something else.
    pub fn comments(&self, at: &Name, last: &Self) -> Vec<String> {
        match (&self.table, &last.table, &self.view, &last.view) {
            (Some(one), Some(last), ..) => one.comments(at, last),
            (None, None, Some(one), Some(last)) => one.comments(at, last),
            _ => Vec::new(),
        }
    }

    /// Whether it's still made in the same way. Its rows are another matter.
    fn is_like(&self, other: &Self) -> bool {
        match (&self.table, &other.table, &self.view, &other.view) {
            (Some(one), Some(other), ..) => one.is_like(other),
            (None, None, Some(one), Some(other)) => one.is_like(other),
            _ => false,
        }
    }
}

/// Where the rows of a table come from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// The database of the rehearsal.
    Rehearsal,
    /// The table itself was put aside here.
    Aside(Name),
    /// Only some rows were different: the ones that went, and what stands for the ones that came.
    Turnover { went: Name, came: Name },
}

/// What has to become of a table or view.
#[derive(Clone, Debug)]
pub enum Goal {
    /// It stays where it is, and gets other rows.
    Rows(Table, Print, Source),
    /// Another table takes its place.
    Table(Table, Print, Source),
    /// A view. One that keeps its own rows should have these afterwards.
    View(View, Option<Print>),
    Nothing,
}

/// Everything that has to be different.
#[derive(Clone, Debug, Default)]
pub struct Load {
    pub schemas: BTreeMap<String, Option<String>>,
    pub extensions: BTreeMap<String, String>,
    pub types: BTreeMap<Name, String>,
    /// Sequences that belong to no table: new ones.
    pub counters: BTreeMap<Name, Counter>,
    /// Nothing for the ones that go.
    pub routines: BTreeMap<String, Option<Routine>>,
    pub things: BTreeMap<Name, Goal>,
    /// Views that nobody asked to change, but that come back after what they show does: how they are, and how they were
    /// before an earlier release. Postgres can write the same view in another way after that.
    pub around: Vec<(Name, View, View)>,
    /// Sequences that were there already, and go on somewhere else.
    pub counts: Vec<Count>,
    /// Whose something was that comes back, and who else could do what with it.
    pub hands: BTreeMap<Name, Hands>,
    pub callers: BTreeMap<String, Hands>,
    /// Sequences that let go of their table before it makes way, because they don't go along. `words` ties them to one again.
    pub free: BTreeSet<Name>,
    /// Small things to say to Postgres when everything is in its place, and what takes them back.
    pub words: Vec<String>,
    pub back: Vec<String>,
    /// What removes the schemas, types and sequences that are new. An undo does that at the very end, as long as nothing else
    /// uses them by then.
    pub new: Vec<String>,
    pub gone: Vec<String>,
    /// How Postgres called what goes away with these, when it was made.
    pub marks: BTreeMap<String, u32>,
    /// The rights that the code gave to someone or took away, and what undoes that.
    pub rights: Vec<String>,
    pub rights_back: Vec<String>,
}

impl Load {
    pub fn is_empty(&self) -> bool {
        let Self { schemas, extensions, types, counters, routines, things, counts, words, gone, rights, .. } = self;
        let none = schemas.is_empty() && extensions.is_empty() && types.is_empty() && counters.is_empty() && routines.is_empty();
        none && things.is_empty() && counts.is_empty() && words.is_empty() && gone.is_empty() && rights.is_empty()
    }
}

/// Changes in production that belong together.
pub struct Swap<'a> {
    pub target: &'a Address,
    /// The database there, if it's another one than in the address.
    pub database: Option<&'a str>,
    pub shift: &'a Shift,
    /// The id of the release that was live when someone decided on this.
    pub live: Option<&'a str>,
    /// How everything was that this changes, for whoever decided on it.
    pub was: &'a BTreeMap<Name, Option<Seen>>,
    /// The same for functions.
    pub calls: &'a BTreeMap<String, Option<Routine>>,
    pub load: &'a Load,
    /// Where the new rows are, if any come from a rehearsal.
    pub from: Option<&'a Own>,
    /// Only try whether everything fits, in a copy without any rows.
    pub dry: bool,
    /// Whether both sides are the same version of Postgres, so they write everything down in the same way.
    pub exact: bool,
    /// Everything that the pipeline makes, also what stays the same.
    pub makes: &'a [String],
    pub enough: &'a Patience<'a>,
}

/// What it takes to undo a release. Production keeps this itself.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Record {
    /// The server and the database.
    pub place: String,
    pub makes: Vec<String>,
    pub changed: Vec<Changed>,
    /// Other views that had to be made again: before and after.
    #[serde(default)]
    pub around: Vec<(Name, View, View)>,
    /// Every function that's different: what it was and what it became.
    #[serde(default)]
    pub routines: Vec<(String, Option<Routine>, Option<Routine>)>,
    /// Whose the ones were that went, and who could call them.
    #[serde(default)]
    pub callers: BTreeMap<String, Hands>,
    /// Where every sequence has to go on again.
    #[serde(default)]
    pub counts: Vec<Count>,
    #[serde(default)]
    pub free: BTreeSet<Name>,
    pub back: Vec<String>,
    #[serde(default)]
    pub rights: Vec<String>,
    #[serde(default)]
    pub new: Vec<String>,
    /// How Postgres calls each of those. Someone can have made something else with the same name since then.
    #[serde(default)]
    pub marks: BTreeMap<String, u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Changed {
    pub name: Name,
    pub before: Option<Seen>,
    pub after: Option<Seen>,
    /// Where the rows from before are.
    pub kept: Option<Source>,
}

/// The server and the database that a target leads to, without the login.
pub fn place(address: &Address) -> String {
    format!("{}/{}", address.place(), address.setting("dbname").or(address.setting("user")).unwrap_or("postgres"))
}

fn has_journal(t: &mut impl ::postgres::GenericClient) -> Result<bool> {
    let sql = format!("SELECT to_regclass('{JOURNAL}.releases') IS NOT NULL");
    Ok(t.query_one(&sql, &[]).map_err(refused)?.get(0))
}

/// Every release that production knows about, the oldest first.
pub fn journal(t: &mut impl ::postgres::GenericClient) -> Result<Vec<Entry>> {
    if !has_journal(t)? {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT number, id, project, target, what, extract(epoch FROM released_at)::int8 AS released_at, '' AS moment, git_commit, version,
                tables::json AS tables, attacks, got_through::json AS got_through, undoes, files_hash, NULL AS undo_hash
         FROM {JOURNAL}.releases ORDER BY number"
    );
    let mut entries: Vec<Entry> = ask(t, &sql).context("Production has a list of releases that Gremlin can't read")?;
    if !entries.is_empty() {
        // The way people write it here. Postgres may be somewhere else.
        let clock = Connection::open_in_memory()?;
        for entry in &mut entries {
            let sql = "SELECT strftime(to_timestamp(?)::TIMESTAMPTZ, '%Y-%m-%d %H:%M')";
            entry.moment = clock.query_row(sql, [entry.released_at], |row| row.get(0))?;
        }
    }
    Ok(entries)
}

/// What it takes to undo this release, if production still knows.
pub fn record(t: &mut impl ::postgres::GenericClient, entry: &Entry) -> Result<Option<Record>> {
    let row = t.query_opt(&format!("SELECT undo FROM {JOURNAL}.releases WHERE id = $1"), &[&entry.id]).map_err(refused)?;
    let Some(text) = row.and_then(|row| row.get::<_, Option<String>>(0)) else { return Ok(None) };
    serde_json::from_str(&text).map(Some).with_context(|| format!("Another version of Gremlin made release {}", entry.number))
}

fn write_down(t: &mut Transaction, entry: &mut Entry, record: Option<&Record>) -> Result<()> {
    let numbers = |number: u64| i64::try_from(number).context("That's a strange number");
    if entry.version == 0 {
        entry.version = entry.number;
    }
    let what = serde_json::to_value(entry.what)?;
    let undo = record.map(serde_json::to_string).transpose()?;
    t.execute(
        &format!(
            "INSERT INTO {JOURNAL}.releases (number, id, project, target, what, released_at, git_commit, version, tables, attacks, got_through,
                undoes, files_hash, undo)
             VALUES ($1, $2, $3, $4, $5, clock_timestamp(), $6, $7, $8, $9, $10, $11, $12, $13)"
        ),
        &[
            &numbers(entry.number)?,
            &entry.id,
            &entry.project,
            &entry.target,
            &what.as_str(),
            &entry.git_commit,
            &numbers(entry.version)?,
            &serde_json::to_string(&entry.tables)?,
            &numbers(entry.attacks)?,
            &serde_json::to_string(&entry.got_through)?,
            &entry.undoes.map(numbers).transpose()?,
            &entry.files_hash,
            &undo,
        ],
    )
    .map_err(refused)?;
    Ok(())
}

fn run(t: &mut Transaction, all: impl IntoIterator<Item = impl AsRef<str>>) -> Result<()> {
    all.into_iter().try_for_each(|sql| t.batch_execute(sql.as_ref()).map_err(refused))
}

/// A schema that Gremlin has in production, for a while or only for a moment. Postgres cuts off what's longer than this.
fn aside(number: u64, part: &str, brief: bool) -> String {
    let start = format!("{JOURNAL}_{}{number}", if brief { "new_" } else { "" });
    let name = format!("{start}{}{part}", if part.is_empty() { "" } else { "_" });
    if name.len() <= 63 { name } else { format!("{start}_{}", crate::project::hash(&[part])) }
}

/// Who has any of these open, in words.
fn holders(t: &mut Transaction, names: &[Name]) -> Result<Vec<String>> {
    let names: Vec<String> = names.iter().map(Name::sql).collect();
    let sql = "SELECT DISTINCT coalesce(nullif(a.application_name, ''), 'a program without a name') || format(' (process %s of %s)', a.pid, a.usename)
               FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid
               WHERE l.granted AND l.pid <> pg_backend_pid() AND l.locktype = 'relation'
               AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database())
               AND l.relation IN (SELECT to_regclass(name) FROM unnest($1::text[]) AS name) ORDER BY 1";
    Ok(t.query(sql, &[&names]).map_err(refused)?.iter().map(|row| row.get(0)).collect())
}

/// Tries this until nobody is in the way. What a try did is taken back when someone is, so nobody waits for it. The limit
/// stays after that: by then this has locks that others wait for, so it would rather give up than wait as well.
fn patiently<T>(t: &mut Transaction, swap: &Swap, names: &[Name], mut work: impl FnMut(&mut Transaction) -> Result<T>) -> Result<T> {
    let start = Instant::now();
    loop {
        let mut part = t.transaction().map_err(refused)?;
        run(&mut part, [format!("SET LOCAL lock_timeout = {TRY}")])?;
        match work(&mut part) {
            Ok(result) => {
                part.commit().map_err(refused)?;
                (swap.enough)(None);
                return Ok(result);
            }
            Err(error) if error.downcast_ref::<Busy>().is_some() || BUSY.iter().any(|state| is(&error, state)) => {
                part.rollback().map_err(refused)?;
                // Whoever stops this ends the query in the same way.
                swap.shift.unless_stopped(Ok(()))?;
                let who = holders(t, names)?.join(", ");
                let who = if who.is_empty() { "another program".into() } else { who };
                if (swap.enough)(Some(&who)) {
                    return swap.shift.unless_stopped(Err(error));
                }
                if start.elapsed() > LONGEST {
                    bail!("{who} had these tables open for {} minutes, so Gremlin gave up", LONGEST.as_secs() / 60);
                }
                thread::sleep(REST);
            }
            Err(error) => {
                part.rollback().map_err(refused)?;
                return Err(error);
            }
        }
    }
}

/// What Postgres says when others are in the way for too long.
const BUSY: [SqlState; 2] = [SqlState::LOCK_NOT_AVAILABLE, SqlState::T_R_DEADLOCK_DETECTED];

/// It took too long to get everything that's needed at once.
#[derive(Debug)]
struct Busy;

impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Others have these open")
    }
}

/// Carries out something that waits for others, but not for long, however many of them there are.
fn briefly(t: &mut Transaction, sql: &str) -> Result<()> {
    let patience = "SELECT least($1, setting::int / 2) FROM pg_settings WHERE name = 'deadlock_timeout'";
    let patience: i32 = t.query_one(patience, &[&TRY]).map_err(refused)?.get(0);
    run(t, [format!("SET LOCAL statement_timeout = {}", patience.max(1))])?;
    run(t, [sql]).map_err(|why| if is(&why, &SqlState::QUERY_CANCELED) { why.context(Busy) } else { why })?;
    run(t, ["SET LOCAL statement_timeout = 0"])
}

/// Makes sure that nobody looks at any of these until the end, and that nobody writes in the ones that are `near`. It gets
/// them all at once or not at all, and starts with the views that are on top, just like whoever reads those.
fn alone(
    t: &mut Transaction,
    now: &Blueprint,
    shows: &BTreeMap<Name, BTreeSet<Name>>,
    all: &BTreeSet<Name>,
    near: &BTreeSet<Name>,
) -> Result<()> {
    let names: Vec<String> = all.iter().chain(near).map(Name::sql).collect();
    // For anything else, what comes next says who it belongs to.
    let sql = "SELECT name FROM unnest($1::text[]) AS name JOIN pg_class c ON c.oid = to_regclass(name)
               WHERE pg_has_role(c.relowner, 'USAGE') OR c.relkind IN ('r', 'p') AND has_table_privilege(c.oid, 'UPDATE, DELETE, TRUNCATE')";
    let ours: BTreeSet<String> = t.query(sql, &[&names]).map_err(refused)?.iter().map(|row| row.get(0)).collect();
    let near: Vec<String> = near.iter().filter(|name| !all.contains(*name)).map(Name::sql).filter(|name| ours.contains(name)).collect();
    let ours = |name: &&Name| all.contains(*name) && ours.contains(&name.sql());
    // LOCK TABLE would also lock everything that a view shows, and it can't lock a stored one. This changes nothing.
    let order = in_order(shows);
    let views = order.iter().rev().chain(now.views.keys().filter(|name| !shows.contains_key(*name)));
    let views = views.filter(|name| now.views.contains_key(*name)).filter(ours);
    let near = (!near.is_empty()).then(|| format!("LOCK TABLE ONLY {} IN SHARE ROW EXCLUSIVE MODE", near.join(", ONLY ")));
    let mut sql: Vec<String> = near.into_iter().collect();
    sql.extend(views.map(|name| format!("ALTER TABLE {} OWNER TO {}", name.sql(), quote_ident(&now.hands[name].owner))));
    let tables: Vec<String> = now.tables.keys().filter(ours).map(Name::sql).collect();
    if !tables.is_empty() {
        sql.push(format!("LOCK TABLE ONLY {} IN ACCESS EXCLUSIVE MODE", tables.join(", ONLY ")));
    }
    if sql.is_empty() { Ok(()) } else { briefly(t, &format!("DO {}", quote_text(&format!("BEGIN {}; END", sql.join("; "))))) }
}

/// The number of a row among all that are the same, so that each of them has one of its own.
fn told_apart(from: &str, place: &str) -> String {
    format!(
        "(SELECT *, row_number() OVER (PARTITION BY h1, h2 ORDER BY place) AS n FROM (SELECT {place} AS place, {HASHES} FROM {from} AS row_of_gremlin) AS hashed)"
    )
}

/// Throws away the rows of a table that are in a list of places. When there are many, it's a lot faster to go through the table
/// from start to end.
fn leave(here: &str, pairs: &str, place: &str) -> String {
    let many = format!("(SELECT count({place}) > 100000 FROM pg_temp.{pairs})");
    format!(
        "SELECT set_config('enable_hashjoin', 'off', true) WHERE {many};
         DELETE FROM {here} AS row USING pg_temp.{pairs} AS pair WHERE row.ctid = pair.{place};
         SET LOCAL enable_hashjoin TO DEFAULT"
    )
}

/// Everything that one release goes through.
struct Work<'a> {
    swap: &'a Swap<'a>,
    number: u64,
    /// Whether this puts something back. Then nothing has to be kept.
    undo: bool,
    /// The functions that were there already and become another one.
    replaces: BTreeSet<String>,
    /// The functions that can only be made after the tables are in their place.
    waiting: BTreeSet<String>,
    /// The new tables that are in their place already.
    fresh: BTreeSet<Name>,
    /// Schemas that are only there for a moment.
    brief: BTreeSet<String>,
    /// Schemas that keep what was there before.
    kept: BTreeSet<String>,
    now: Blueprint,
    changed: BTreeMap<Name, Changed>,
    /// Views that had to be made again, although nobody asked for that.
    around: BTreeSet<Name>,
}

impl Work<'_> {
    /// Makes a schema of Gremlin's own, unless it's there already.
    fn schema(&mut self, t: &mut Transaction, part: &str, brief: bool) -> Result<String> {
        let name = aside(self.number, part, brief);
        if self.brief.contains(&name) || self.kept.contains(&name) {
            return Ok(name);
        }
        let about = format!("{KEPT_BY}, to undo release {}. It goes by itself after {KEPT} more releases.", self.number);
        run(
            t,
            [
                format!("CREATE SCHEMA {}", quote_ident(&name)),
                format!("COMMENT ON SCHEMA {} IS {}", quote_ident(&name), quote_text(&about)),
            ],
        )?;
        // Someone can have said who gets into every new schema. Not into this one: it has rows that others may never have seen.
        let sql = "SELECT DISTINCT CASE a.grantee WHEN 0 THEN 'PUBLIC' ELSE quote_ident(pg_get_userbyid(a.grantee)) END
                   FROM pg_namespace n CROSS JOIN LATERAL aclexplode(n.nspacl) a WHERE n.nspname = $1 AND a.grantee <> n.nspowner";
        let others: Vec<String> = t.query(sql, &[&name]).map_err(refused)?.iter().map(|row| row.get(0)).collect();
        run(t, others.iter().map(|who| format!("REVOKE ALL ON SCHEMA {} FROM {who} CASCADE", quote_ident(&name))))?;
        if brief {
            self.brief.insert(name.clone())
        } else {
            self.kept.insert(name.clone())
        };
        Ok(name)
    }

    fn goals(&self) -> impl Iterator<Item = (usize, &Name, &Goal)> {
        self.swap.load.things.iter().enumerate().map(|(i, (name, goal))| (i, name, goal))
    }

    /// Everything that takes long and that nobody notices: the new rows come in next to the old ones.
    fn prepare(&mut self, t: &mut Transaction) -> Result<Vec<Item>> {
        let load = self.swap.load;
        let first = Blueprint {
            extensions: load.extensions.clone(),
            schemas: load.schemas.clone(),
            types: load.types.clone(),
            counters: load.counters.clone(),
            // Also the ones that are there already, before anything is made that uses them.
            routines: load.routines.iter().filter_map(|(c, r)| Some((c.clone(), r.clone()?))).collect(),
            ..Blueprint::default()
        };
        let mut items = first.frame();
        let goals: Vec<(usize, Name, Goal)> = self.goals().map(|(i, name, goal)| (i, name.clone(), goal.clone())).collect();
        let mut tables = Vec::new();
        for (_, name, goal) in &goals {
            if let Goal::Table(table, print, Source::Rehearsal) = goal {
                // What's new is made where it belongs, so it gets the rights that Postgres gives to everything new there.
                let at = if self.now.has(name) { Name::new(&self.schema(t, &name.schema, true)?, &name.name) } else { name.clone() };
                items.push(Item::new(name.to_string(), Some(name), table.create(&at)));
                tables.push((name, table, print, at));
            }
        }
        let left = make_all(t, items)?;
        if let Some(at) = left.iter().position(|(item, _)| tables.iter().any(|(name, ..)| item.name.as_ref() == Some(*name))) {
            let (item, why) = left.into_iter().nth(at).context("It was there a moment ago")?;
            return Err(why.context(format!("Can't make {}", item.about)));
        }
        self.fresh = tables.iter().filter(|(name, _, _, at)| *name == at).map(|(name, ..)| (*name).clone()).collect();
        let mut left: Vec<Item> = left.into_iter().map(|(item, _)| item).collect();
        let about = |call: &str| format!("the function {call}");
        self.waiting = first.routines.keys().filter(|call| left.iter().any(|item| item.about == about(call))).cloned().collect();
        // One that has something to do with a table that makes way would hold on to the old table. So it's made again after that.
        let way: BTreeSet<String> = goals
            .iter()
            .filter(|(_, name, goal)| self.now.has(name) && !matches!(goal, Goal::Rows(..)))
            .map(|(_, name, _)| name.sql())
            .collect();
        let needs = if way.is_empty() || first.routines.is_empty() { BTreeMap::new() } else { blueprint::needs(t)? };
        for (call, routine) in &first.routines {
            if !needs.get(&format!("ROUTINE {call}")).is_some_and(|of| !of.is_disjoint(&way)) {
                continue;
            }
            // One that was there already can have others that need it, and then it stays until it's another one.
            let new = !self.now.routines.contains_key(call);
            if new && !make_all(t, vec![Item::new(about(call), None, vec![routine.drop()])])?.is_empty() {
                continue;
            }
            self.waiting.extend(new.then(|| call.clone()));
            left.push(Item::new(about(call), None, routine.create()));
        }
        for (_, name, goal) in goals.iter().filter(|_| !self.swap.dry) {
            if let Goal::Table(_, print, Source::Aside(from)) = goal
                && blueprint::print(t, from)? != *print
            {
                bail!("Something else changed {from}, which kept the rows of {name} for an undo");
            }
        }
        let mut other = match self.swap.from {
            Some(from) if !self.swap.dry => from.connect()?,
            _ => {
                tables.iter().try_for_each(|(_, table, _, at)| run(t, table.finish(at)))?;
                return Ok(left);
            }
        };
        for (name, table, print, at) in tables {
            let filled = table.filled("");
            plainly(&mut other, true, |out| blueprint::pour(out, name, t, &at, &filled)).with_context(|| format!("Can't fill {name}"))?;
            run(t, table.finish(&at)).with_context(|| format!("Can't finish {name}"))?;
            run(t, [format!("ANALYZE {}", at.sql())])?;
            arrived(t, name, &at, print)?;
        }
        for (i, name, goal) in &goals {
            if let Goal::Rows(table, print, Source::Rehearsal) = goal {
                let fresh = fresh(*i);
                run(
                    t,
                    [format!("CREATE TEMP TABLE {} ON COMMIT DROP AS SELECT * FROM {} WITH NO DATA", quote_ident(&fresh.name), name.sql())],
                )?;
                plainly(&mut other, true, |out| blueprint::pour(out, name, t, &fresh, &table.every()))
                    .with_context(|| format!("Can't fill {name}"))?;
                arrived(t, name, &fresh, print)?;
            }
        }
        Ok(left)
    }

    /// From here on, nobody else can write in the tables that change. And they have to be what they were, just like the
    /// functions. `calls` are those from before the new ones came in.
    fn hold(&mut self, t: &mut Transaction, calls: &BTreeMap<String, Routine>) -> Result<()> {
        let swap = self.swap;
        let there: Vec<Name> = swap.load.things.keys().filter(|name| self.now.tables.contains_key(*name)).cloned().collect();
        if !there.is_empty() {
            let list: Vec<String> = there.iter().map(Name::sql).collect();
            let sql = format!("LOCK TABLE ONLY {} IN SHARE ROW EXCLUSIVE MODE", list.join(", ONLY "));
            patiently(t, swap, &there, |t| briefly(t, &sql))?;
        }
        self.now = Blueprint::read(t)?;
        for name in &self.fresh {
            self.now.tables.remove(name);
            self.now.hands.remove(name);
            self.now.numbers.remove(name);
        }
        let mut moved = Vec::new();
        for (name, was) in swap.was {
            let mut now = Seen::of(&self.now, name);
            if let Some(now) = &mut now
                && !swap.dry
                && was.as_ref().is_some_and(|was| was.print.is_some())
            {
                now.print = Some(blueprint::print(t, name)?);
            }
            let same = match (was, &now) {
                (None, None) => true,
                (Some(was), Some(now)) => was.is_like(now) && (swap.dry || was.print == now.print),
                _ => false,
            };
            // Rules for who sees which rows, for example. Those would go away with the old table.
            let odd = self.now.odd.contains_key(name);
            // A new table goes on with the numbers from the rehearsal, so nobody can have taken any since then.
            let counted = matches!(swap.load.things.get(name), Some(Goal::Table(..))) && !self.undo;
            let tables = was.as_ref().and_then(|was| was.table.as_ref()).zip(now.as_ref().and_then(|now| now.table.as_ref()));
            let taken = counted && tables.is_some_and(|(was, now)| !now.moved_on(was).is_empty());
            if !same || odd || taken {
                moved.push(name.to_string());
            }
            self.changed.insert(name.clone(), Changed { name: name.clone(), before: now, after: None, kept: None });
        }
        for (call, was) in swap.calls {
            // Most of the ones that change have changed already, right after this looked at them.
            let still = self.waiting.contains(call) || swap.load.routines.get(call).is_some_and(Option::is_none);
            if calls.get(call) != was.as_ref() || still && self.now.routines.get(call) != was.as_ref() {
                moved.push(call.clone());
            }
        }
        if moved.is_empty() { Ok(()) } else { Err(Outdated(moved).into()) }
    }

    /// Lets the rows of a table be those of the goal, one by one. Whoever reads it doesn't have to wait.
    fn refill(&mut self, t: &mut Transaction, i: usize, name: &Name, goal: &Goal) -> Result<()> {
        let (Goal::Rows(table, print, source), false) = (goal, self.swap.dry) else { return Ok(()) };
        let (here, filled) = (name.sql(), table.filled(""));
        let triggers: Vec<String> =
            self.now.tables.get(name).into_iter().flat_map(|now| &now.triggers).map(|trigger| trigger.enable(name)).collect();
        if !triggers.is_empty() {
            // These rows went past them already, in the rehearsal.
            run(t, [format!("ALTER TABLE {here} DISABLE TRIGGER USER")])?;
        }
        let pairs = quote_ident(&format!("gremlin_pairs_{i}"));
        let old = told_apart(&here, "row_of_gremlin.ctid");
        let into = if filled.is_empty() {
            format!("INSERT INTO {here} SELECT FROM")
        } else {
            format!("INSERT INTO {here} ({filled}) OVERRIDING SYSTEM VALUE SELECT {} FROM", table.filled("row."))
        };
        match source {
            Source::Rehearsal => {
                let (fresh, side) = (fresh(i).sql(), self.schema(t, "", false)?);
                let (went, came) = (Name::new(&side, &format!("went_{i}")), Name::new(&side, &format!("came_{i}")));
                let new = told_apart(&fresh, "row_of_gremlin.ctid");
                run(
                    t,
                    [
                        format!(
                            "CREATE TEMP TABLE {pairs} ON COMMIT DROP AS SELECT old.place AS old, new.place AS new, h1, h2
                         FROM {old} AS old FULL JOIN {new} AS new USING (h1, h2, n) WHERE old.place IS NULL OR new.place IS NULL"
                        ),
                        format!("ANALYZE pg_temp.{pairs}"),
                        format!(
                            "CREATE TABLE {} AS SELECT row.* FROM {here} AS row JOIN pg_temp.{pairs} AS pair ON row.ctid = pair.old",
                            went.sql()
                        ),
                        format!("CREATE TABLE {} AS SELECT h1, h2 FROM pg_temp.{pairs} WHERE new IS NOT NULL", came.sql()),
                        leave(&here, &pairs, "old"),
                        format!("{into} {fresh} AS row JOIN pg_temp.{pairs} AS pair ON row.ctid = pair.new ORDER BY pair.new"),
                    ],
                )?;
                self.keep(name, Source::Turnover { went, came });
            }
            Source::Turnover { went, came } => {
                let came = format!("(SELECT h1, h2, row_number() OVER (PARTITION BY h1, h2) AS n FROM {})", came.sql());
                run(
                    t,
                    [
                        format!(
                            "CREATE TEMP TABLE {pairs} ON COMMIT DROP AS SELECT old.place FROM {old} AS old JOIN {came} AS came USING (h1, h2, n)"
                        ),
                        format!("ANALYZE pg_temp.{pairs}"),
                        leave(&here, &pairs, "place"),
                        format!("{into} {} AS row", went.sql()),
                    ],
                )?;
            }
            Source::Aside(_) => bail!("The rows of {name} are in another place than this version of Gremlin expects"),
        }
        run(t, triggers)?;
        run(t, [format!("ANALYZE {here}")])?;
        if blueprint::print(t, name)? != *print {
            bail!("{name} didn't become what it should be");
        }
        Ok(())
    }

    fn keep(&mut self, name: &Name, source: Source) {
        if let Some(changed) = self.changed.get_mut(name) {
            changed.kept = Some(source);
        }
    }

    /// The links between tables that would be in the way: from or to one of these. With the table that has them.
    fn links<'b>(tables: &'b BTreeMap<Name, Table>, touched: &'b BTreeSet<Name>) -> impl Iterator<Item = (&'b Name, &'b Link)> {
        let all = tables.iter().flat_map(|(name, table)| table.links.iter().map(move |link| (name, link)));
        all.filter(|(name, link)| touched.contains(*name) || touched.contains(&link.to))
    }

    /// The part that nobody can look at while it happens, so it only does what can't be done before. With others in the way, it
    /// starts over. The answer is a view that turned out to have other columns, if there is one. Then it has to be made again.
    fn turn(&mut self, t: &mut Transaction, later: &[Item], anew: &BTreeSet<Name>) -> Result<Result<(), BTreeSet<Name>>> {
        let (load, now) = (self.swap.load, self.now.clone());
        let shows = blueprint::shows(t)?;
        let of_table = |name: &Name, goal: &Goal| !matches!(goal, Goal::View(..)) || now.tables.contains_key(name);
        let touched: BTreeSet<Name> =
            load.things.iter().filter(|(name, goal)| of_table(name, goal)).map(|(name, _)| name.clone()).collect();
        // What goes away takes along whatever shows it. A view that keeps its columns can just show something else.
        let view = |name: &Name| match load.things.get(name) {
            Some(Goal::View(view, _)) => Some(view),
            Some(_) => None,
            None => {
                let now = now.views.get(name)?;
                let known = load.around.iter().find(|(other, after, _)| other == name && now.is_like(after));
                Some(known.map_or(now, |(_, _, before)| before))
            }
        };
        let leaves = |name: &Name, goal: &Goal| match goal {
            Goal::Rows(..) => false,
            Goal::Table(..) | Goal::Nothing => now.has(name),
            Goal::View(new, _) => {
                let stays = |old: &View| new.fits(old) || (new.stored && new.is_like(old));
                now.has(name) && !now.views.get(name).is_some_and(stays)
            }
        };
        let mut gone: BTreeSet<Name> = load.things.iter().filter(|(name, goal)| leaves(name, goal)).map(|(name, _)| name.clone()).collect();
        gone.extend(anew.iter().cloned());
        let mut renewed: BTreeSet<Name> = BTreeSet::new();
        loop {
            // Whatever shows a view that's made again has to go before it can.
            let on_view = |name: &Name, gone: &BTreeSet<Name>| shows[name].iter().any(|of| gone.contains(of) && now.views.contains_key(of));
            let near = shows.iter().filter(|(name, of)| !gone.contains(*name) && !of.is_disjoint(&gone));
            let near: Vec<&Name> = near.map(|(name, _)| name).filter(|name| !renewed.contains(*name) || on_view(name, &gone)).collect();
            if near.is_empty() {
                break;
            }
            for name in near {
                let keeps = now.views.get(name).zip(view(name)).is_some_and(|(old, new)| new.fits(old));
                if keeps && !on_view(name, &gone) {
                    renewed.insert(name.clone())
                } else {
                    gone.insert(name.clone())
                };
            }
            renewed.retain(|name| !gone.contains(name));
        }
        let plain = |goal: &Goal| matches!(goal, Goal::View(view, _) if !view.stored);
        let changed = load.things.iter().filter(|(name, goal)| plain(goal) && now.has(name) && !gone.contains(*name));
        renewed.extend(changed.map(|(name, _)| name.clone()));

        self.around =
            gone.iter().chain(&renewed).filter(|name| now.views.contains_key(*name) && !load.things.contains_key(*name)).cloned().collect();

        // From here on, nobody looks at whatever has to make way. Whoever comes now waits until all of it is done.
        let mut all: BTreeSet<Name> =
            gone.iter().chain(&renewed).chain(load.things.keys().filter(|name| now.views.contains_key(*name))).cloned().collect();
        all.extend(Self::links(&now.tables, &touched).flat_map(|(name, link)| [name.clone(), link.to.clone()]));
        let again = blueprint::leaning(t, &now.routines, &self.replaces)?;
        all.extend(again.into_iter().filter(|index| index.ours && now.has(&index.table)).map(|index| index.table));
        // How the tables are linked in the new version.
        let mut last = now.tables.clone();
        for (name, goal) in &load.things {
            match goal {
                Goal::Table(table, ..) => drop(last.insert(name.clone(), table.clone())),
                Goal::Nothing | Goal::View(..) => drop(last.remove(name)),
                Goal::Rows(..) => {}
            }
        }
        let near = Self::links(&last, &touched).flat_map(|(name, link)| [name, &link.to]).filter(|name| now.tables.contains_key(*name));
        let near = near.cloned().collect();
        alone(t, &now, &shows, &all, &near)?;

        for (name, link) in Self::links(&now.tables, &touched) {
            run(t, [format!("ALTER TABLE {} DROP CONSTRAINT {}", name.sql(), quote_ident(&link.name))])?;
        }
        let linked = |name: &Name| Self::links(&now.tables, &touched).any(|(from, link)| from == name || link.to == *name);
        let slow: Vec<(usize, Name, Goal)> =
            self.goals().filter(|(_, name, _)| linked(name)).map(|(i, n, g)| (i, n.clone(), g.clone())).collect();
        for (i, name, goal) in slow {
            self.refill(t, i, &name, &goal)?;
        }

        let drops = gone.iter().filter_map(|name| {
            let what = if now.views.get(name)?.stored { "MATERIALIZED VIEW" } else { "VIEW" };
            Some(Item::new(name.to_string(), Some(name), vec![format!("DROP {what} {}", name.sql())]))
        });
        if let Some((item, why)) = make_all(t, drops.collect())?.into_iter().next() {
            return Err(why.context(self.owned(&item)));
        }

        run(t, load.free.iter().map(|name| format!("ALTER SEQUENCE {} OWNED BY NONE", name.sql())))?;
        // The old tables go out, and the new ones come in.
        let out: Vec<Name> = gone.iter().filter(|name| now.tables.contains_key(*name)).cloned().collect();
        let mut numbers = Vec::new();
        for name in &out {
            let side = self.schema(t, &name.schema, self.undo)?;
            for statistic in now.tables[name].statistics.iter() {
                run(t, [format!("DROP STATISTICS {}", statistic.name.sql())])?;
            }
            run(t, [format!("ALTER TABLE {} SET SCHEMA {}", name.sql(), quote_ident(&side))])
                .with_context(|| self.owned(&Item::new(name.to_string(), Some(name), Vec::new())))?;
            numbers.extend(now.numbers.get(name).copied());
            // Its sequences went along, so from here on nobody gets a number from those.
            for counter in now.tables[name].counters() {
                if !counter.stands(t, &Name::new(&side, &counter.name.name))? {
                    return Err(Outdated(vec![name.to_string()]).into());
                }
            }
            if !self.undo {
                self.keep(name, Source::Aside(Name::new(&side, &name.name)));
            }
        }
        for (name, goal) in &load.things {
            let from = match goal {
                Goal::Table(_, _, Source::Rehearsal) if now.has(name) => Name::new(&self.schema(t, &name.schema, true)?, &name.name),
                Goal::Table(_, _, Source::Aside(from)) => from.clone(),
                _ => continue,
            };
            run(t, [format!("ALTER TABLE {} SET SCHEMA {}", from.sql(), quote_ident(&name.schema))])?;
            // Whoever got a number since the release never gets it again, also when they did nothing with it yet.
            let then = self.swap.was.get(name).and_then(|was| was.as_ref()?.table.as_ref()).filter(|_| self.undo);
            if let (Goal::Table(old, ..), Some(then), Some(here)) = (goal, then, now.tables.get(name)) {
                here.given_out(then, old).iter().try_for_each(|count| count.go(t).map(drop))?;
            }
        }

        // Everything that has the name of something else in it.
        let mut items: Vec<Item> = later.iter().map(|item| Item::new(item.about.clone(), item.name.as_ref(), item.sql.clone())).collect();
        for name in &renewed {
            let Some(new) = view(name) else { continue };
            let old = &now.views[name];
            let sql = [new.renew(name)].into_iter().chain(new.comments(name, old));
            items.push(Item::new(format!("the view {name}"), Some(name), sql.collect()));
        }
        let made: BTreeSet<Name> =
            load.things.iter().filter(|(_, goal)| matches!(goal, Goal::View(..))).map(|(name, _)| name.clone()).collect();
        for name in gone.iter().chain(made.iter().filter(|name| !now.has(name) && !gone.contains(*name))) {
            // One that keeps rows gets them later, when it belongs to whoever had it. It can be someone else's query.
            items.extend(view(name).cloned().map(|mut new| {
                new.empty = new.stored;
                Item::new(format!("the view {name}"), Some(name), new.create(name))
            }));
        }
        let mut left = make_all(t, items)?;
        let other: BTreeSet<Name> = left.iter().filter_map(|(item, _)| item.name.clone()).filter(|name| renewed.contains(name)).collect();
        if !other.is_empty() {
            return Ok(Err(other));
        }
        if !left.is_empty() {
            let (item, why) = left.remove(0);
            return Err(why.context(format!("Production can't have {} any more", item.about)));
        }
        for (name, goal) in &load.things {
            if let Goal::Table(table, _, source) = goal {
                let extras = match source {
                    Source::Rehearsal => table.extras(name),
                    _ => table.statistics.iter().map(|statistic| statistic.definition.clone()).collect(),
                };
                run(t, extras).with_context(|| format!("Can't finish {name}"))?;
            }
        }
        // The old tables can still need some of these. Those go later, if they can.
        self.drop(t, self.leaving())?;
        if let Some((what, number)) = strays(t, &numbers)? {
            let table = now.numbers.iter().find(|(_, other)| **other == number).map(|(name, _)| name.to_string()).unwrap_or_default();
            bail!(
                "{what} needs {table} the way it was, and Gremlin can't make that lead to the new version. \
                 Throw that away before the release, and make it again after that"
            );
        }

        // The links come back, as they are in the new version.
        for (name, link) in Self::links(&last, &touched) {
            run(t, [link.add(name, &link.to)]).with_context(|| format!("The link from {name} to {} doesn't work any more", link.to))?;
        }
        // An index keeps what a function said about every row. When that's another function now, it has to ask again.
        let new = |name: &Name| matches!(load.things.get(name), Some(Goal::Table(_, _, Source::Rehearsal)));
        for Leaning { table, index, .. } in
            blueprint::leaning(t, &now.routines, &self.replaces)?.into_iter().filter(|index| index.ours && !new(&index.table))
        {
            let at = |index: &str| Name::new(&table.schema, index).sql();
            let (real, other) = (at(&index), format!("gremlin_{}_index", self.number));
            // Postgres keeps the old function in mind until something about the index itself is different.
            let sql = [
                format!("ALTER INDEX {real} RENAME TO {other}"),
                format!("ALTER INDEX {} RENAME TO {}", at(&other), quote_ident(&index)),
                format!("REINDEX INDEX {real}"),
            ];
            run(t, sql).with_context(|| format!("Can't make the index {index} again, and it uses a function that changes"))?;
        }
        run(t, &load.words)?;
        for count in &load.counts {
            // When something else used it since the release, an undo leaves it where it is. Going back would give out the same
            // numbers again.
            if !count.go(t)? && !self.undo {
                return Err(Outdated(vec![count.name.to_string()]).into());
            }
        }
        if !self.swap.dry {
            // Whoever could read something still can.
            let new = Blueprint::read(t)?;
            for name in gone.iter().chain(load.hands.keys()).filter(|name| new.has(name)) {
                let old = now.hands.get(name).or(load.hands.get(name));
                let Some((old, hands)) = old.zip(new.hands.get(name)) else { continue };
                run(t, old.restore("TABLE", &name.sql(), hands)).with_context(|| format!("Can't give {name} the rights that it had"))?;
            }
            for (call, old) in &load.callers {
                let Some(hands) = new.callers.get(call) else { continue };
                run(t, old.restore("ROUTINE", call, hands)).with_context(|| format!("Can't give {call} the rights that it had"))?;
            }
            // A sequence belongs to its table, but it has rights of its own.
            for name in gone.iter().filter_map(|name| now.tables.get(name)).flat_map(Table::counters).map(|counter| &counter.name) {
                let (Some(old), Some(hands)) = (now.hands.get(name), new.hands.get(name)) else { continue };
                run(t, old.share(&format!("SEQUENCE {}", name.sql()), hands))
                    .with_context(|| format!("Can't give {name} the rights that it had"))?;
            }
            run(t, &load.rights)?;
        }
        // Postgres does this with the rights of whoever the view belongs to.
        let full = gone.iter().chain(&made).filter(|name| view(name).is_some_and(View::keeps_rows));
        let full: BTreeSet<Name> = full.cloned().collect();
        if !full.is_empty() {
            let order = in_order(&blueprint::shows(t)?);
            let alone = full.iter().filter(|name| !order.contains(*name));
            for name in alone.chain(order.iter().filter(|name| full.contains(*name))) {
                run(t, [format!("REFRESH MATERIALIZED VIEW {}", name.sql())]).with_context(|| format!("Can't fill the view {name}"))?;
            }
        }
        Ok(Ok(()))
    }

    /// The functions that go.
    fn leaving(&self) -> Vec<Item> {
        let gone = self.swap.load.routines.iter().filter(|(_, routine)| routine.is_none());
        let known = gone.filter_map(|(call, _)| Some((call, self.now.routines.get(call)?)));
        known.map(|(call, old)| Item::new(format!("the function {call}"), None, vec![old.drop()])).collect()
    }

    /// Throws these away, as long as nothing needs them.
    fn drop(&self, t: &mut Transaction, all: Vec<Item>) -> Result<()> {
        for (item, why) in make_all(t, all)? {
            if !postgres::is(&why, &SqlState::DEPENDENT_OBJECTS_STILL_EXIST) {
                return Err(why.context(format!("Can't throw away {}", item.about)));
            }
        }
        Ok(())
    }

    /// Why Postgres may not have let go of something.
    fn owned(&self, item: &Item) -> String {
        let owner = item.name.as_ref().and_then(|name| self.now.hands.get(name)).map(|hands| hands.owner.as_str()).unwrap_or_default();
        format!("Can't replace {}, which belongs to {owner}", item.about)
    }

    /// Looks at everything once more, now that it's in its place.
    /// Returns the views that had to be made again, before and after.
    fn verify(&mut self, t: &mut Transaction) -> Result<Vec<(Name, View, View)>> {
        let now = Blueprint::read(t)?;
        let exact = self.swap.exact || self.undo;
        for (name, goal) in &self.swap.load.things {
            let mut seen = Seen::of(&now, name);
            let right = match (goal, seen.as_mut()) {
                (Goal::Nothing, None) => true,
                (Goal::Rows(table, print, _) | Goal::Table(table, print, _), Some(seen)) => {
                    seen.print = Some(print.clone());
                    seen.table.as_ref().is_some_and(|now| if exact { now.is_like(table) } else { now.columns() == table.columns() })
                }
                (Goal::View(view, print), Some(seen)) => {
                    if view.keeps_rows() && !self.swap.dry {
                        let real = blueprint::print(t, name)?;
                        if print.as_ref().is_some_and(|print| *print != real) {
                            bail!(
                                "The view {name} keeps its own rows, and it has other ones in production than in the rehearsal. \
                                 It may depend on the time, or on something that isn't part of this release"
                            );
                        }
                        seen.print = Some(real);
                    }
                    seen.view.as_ref().is_some_and(|now| if exact { now.is_like(view) } else { now.columns() == view.columns() })
                }
                _ => false,
            };
            if !right {
                bail!("{name} didn't become what it should be");
            }
            if let Some(changed) = self.changed.get_mut(name) {
                changed.after = seen;
            }
        }
        let pair = |name: &Name| Some((name.clone(), self.now.views.get(name)?.clone(), now.views.get(name)?.clone()));
        Ok(self.around.iter().filter_map(pair).filter(|(_, before, after)| !before.is_like(after)).collect())
    }
}

/// Every view, after the ones that it shows something of.
fn in_order(shows: &BTreeMap<Name, BTreeSet<Name>>) -> Vec<Name> {
    fn visit(name: &Name, shows: &BTreeMap<Name, BTreeSet<Name>>, seen: &mut BTreeSet<Name>, all: &mut Vec<Name>) {
        let Some(of) = shows.get(name).filter(|_| seen.insert(name.clone())) else { return };
        of.iter().for_each(|of| visit(of, shows, seen, all));
        all.push(name.clone());
    }
    let (mut seen, mut all) = (BTreeSet::new(), Vec::new());
    shows.keys().for_each(|name| visit(name, shows, &mut seen, &mut all));
    all
}

/// What something is called among the marks of a blueprint, going by what removes it.
fn mark(sql: &str) -> String {
    sql.trim_start_matches("DROP ").replacen("IF EXISTS ", "", 1)
}

fn fresh(i: usize) -> Name {
    Name::new("pg_temp", &format!("gremlin_fresh_{i}"))
}

/// Checks whether all rows of a table got here the way they were.
fn arrived(t: &mut Transaction, name: &Name, at: &Name, print: &Print) -> Result<()> {
    if blueprint::print(t, at)? == *print { Ok(()) } else { bail!("The rows of {name} didn't arrive the way they were in the rehearsal") }
}

/// Something that still belongs to a table that was put aside, although it isn't a part of it. With the number of that table.
fn strays(t: &mut Transaction, tables: &[u32]) -> Result<Option<(String, u32)>> {
    let sql = "WITH old AS (SELECT c.oid, c.reltype, y.typarray FROM pg_class c JOIN pg_type y ON y.oid = c.reltype WHERE c.oid = ANY($1)),
        part AS (SELECT oid, oid AS root FROM old UNION SELECT indexrelid, indrelid FROM pg_index WHERE indrelid IN (SELECT oid FROM old)
                 UNION SELECT d.objid, d.refobjid FROM pg_depend d WHERE d.classid = 'pg_class'::regclass AND d.refclassid = 'pg_class'::regclass
                       AND d.refobjid IN (SELECT oid FROM old) AND d.deptype IN ('a', 'i'))
        SELECT pg_describe_object(d.classid, d.objid, d.objsubid), coalesce(
            (SELECT oid FROM old WHERE d.refclassid = 'pg_type'::regclass AND d.refobjid IN (reltype, typarray)),
            (SELECT root FROM part WHERE oid = d.refobjid LIMIT 1))
        FROM pg_depend d
        WHERE (d.refclassid = 'pg_class'::regclass AND d.refobjid IN (SELECT oid FROM part)
               OR d.refclassid = 'pg_type'::regclass AND d.refobjid IN (SELECT reltype FROM old UNION SELECT typarray FROM old))
        AND NOT (d.classid = 'pg_class'::regclass AND d.objid IN (SELECT oid FROM part))
        AND NOT (d.classid = 'pg_type'::regclass AND d.objid IN (SELECT reltype FROM old UNION SELECT typarray FROM old))
        AND NOT (d.classid = 'pg_constraint'::regclass AND EXISTS (SELECT FROM pg_constraint k WHERE k.oid = d.objid AND k.conrelid IN (SELECT oid FROM old)))
        AND NOT (d.classid = 'pg_attrdef'::regclass AND EXISTS (SELECT FROM pg_attrdef f WHERE f.oid = d.objid AND f.adrelid IN (SELECT oid FROM old)))
        AND NOT (d.classid = 'pg_trigger'::regclass AND EXISTS (SELECT FROM pg_trigger g WHERE g.oid = d.objid AND g.tgrelid IN (SELECT oid FROM old)))
        AND NOT (d.classid = 'pg_class'::regclass AND EXISTS (SELECT FROM pg_class c WHERE c.oid = d.objid AND c.relnamespace = 'pg_toast'::regnamespace))
        LIMIT 1";
    Ok(t.query_opt(sql, &[&tables]).map_err(refused)?.map(|row| (row.get(0), row.get(1))))
}

/// Carries out everything at once, or nothing. This is the only function that writes in someone's production database.
///
/// `seal` runs right before the end, when it's clear what changed. If that fails, nothing changes. Returns the list of
/// releases, which ends with the new one.
pub fn change(swap: &Swap, mut entry: Entry, seal: impl FnOnce(&Entry) -> Result<()>) -> Result<Vec<Entry>> {
    let shift = swap.shift;
    let id = entry.id.clone();
    let mut client = swap.target.connect(swap.database).context(UNTOUCHED)?;
    shift.on_stop(vec![postgres::halt(swap.target, std::slice::from_ref(&client))]);
    let mut ready = false;
    let result = (|| {
        let mut t = client.transaction().map_err(refused)?;
        run(&mut t, [PLAIN])?;
        let alone: bool = t.query_one("SELECT pg_try_advisory_xact_lock(hashtext('gremlin.releases'))", &[]).map_err(refused)?.get(0);
        if !alone {
            bail!("Another Gremlin is changing it right now");
        }
        trusted(&mut t)?;
        let entries = journal(&mut t)?;
        // Another Gremlin may have been here in the meantime.
        if standing(&entries, &entry.project, &entry.target).last().map(|entry| entry.id.as_str()) != swap.live {
            return Err(Outdated(vec![LIVE.into()]).into());
        }
        entry.number = entries.last().map_or(0, |entry| entry.number) + 1;
        found_journal(&mut t)?;
        let now = Blueprint::read(&mut t)?;
        let mut work = Work {
            swap,
            replaces: swap
                .load
                .routines
                .iter()
                .filter(|(call, new)| new.is_some() && now.routines.contains_key(*call))
                .map(|(c, _)| c.clone())
                .collect(),
            waiting: BTreeSet::new(),
            number: entry.number,
            undo: entry.what == What::Undo,
            fresh: BTreeSet::new(),
            brief: BTreeSet::new(),
            kept: BTreeSet::new(),
            now,
            changed: BTreeMap::new(),
            around: BTreeSet::new(),
        };
        // Before the new ones are there as well.
        let (calls, callers) = (work.now.routines.clone(), work.now.callers.clone());
        let mut later = work.prepare(&mut t)?;
        work.hold(&mut t, &calls)?;
        let touched: BTreeSet<Name> = swap.load.things.keys().cloned().collect();
        let linked = |tables: &BTreeMap<Name, Table>, name: &Name| {
            Work::links(tables, &touched).any(|(from, link)| from == name || link.to == *name)
        };
        for (i, (name, goal)) in swap.load.things.iter().enumerate() {
            if !linked(&work.now.tables, name) {
                work.refill(&mut t, i, name, goal)?;
            }
        }
        let mut names: Vec<Name> = work.now.numbers.keys().cloned().collect();
        names.retain(|name| touched.contains(name) || work.now.views.contains_key(name) || linked(&work.now.tables, name));
        let mut anew = BTreeSet::new();
        // Whatever an attempt made is gone when it has to start over.
        let (kept, brief) = (work.kept.clone(), work.brief.clone());
        loop {
            // A view that turned out to have other columns has to be made again, and everything that shows it as well.
            let done = patiently(&mut t, swap, &names, |t| {
                (work.kept, work.brief) = (kept.clone(), brief.clone());
                match work.turn(t, &later, &anew)? {
                    Ok(()) => Ok(()),
                    Err(other) => Err(anyhow!(Again(other))),
                }
            });
            match done {
                Ok(()) => break,
                Err(error) => match error.downcast::<Again>() {
                    Ok(Again(other)) if !other.is_subset(&anew) => anew.extend(other),
                    Ok(_) => bail!("Some views don't fit any more"),
                    Err(error) => return Err(error),
                },
            }
        }
        later.clear();
        let around = work.verify(&mut t)?;
        for schema in &work.brief {
            run(&mut t, [format!("DROP SCHEMA {} CASCADE", quote_ident(schema))])?;
        }
        // Whatever something else uses by now stays.
        let same = |sql: &&String| swap.load.marks.get(*sql).is_none_or(|number| work.now.marks.get(&mark(sql)) == Some(number));
        let gone = swap.load.gone.iter().filter(same).map(|sql| Item::new(sql.clone(), None, vec![sql.clone()]));
        work.drop(&mut t, work.leaving().into_iter().chain(gone).collect())?;

        let changed: Vec<Changed> = std::mem::take(&mut work.changed).into_values().collect();
        entry.tables = changed.iter().map(|changed| changed.name.to_string()).collect();
        // The way this server writes them down.
        let Blueprint { routines: last, marks, .. } =
            if swap.load.routines.is_empty() && swap.load.new.is_empty() { Blueprint::default() } else { Blueprint::read(&mut t)? };
        let routines = swap.load.routines.keys().map(|call| (call.clone(), calls.get(call).cloned(), last.get(call).cloned()));
        let left = callers.into_iter().filter(|(call, _)| swap.load.routines.contains_key(call) && !last.contains_key(call));
        let record = Record {
            place: place(swap.target),
            makes: swap.makes.to_vec(),
            changed,
            around,
            routines: routines.collect(),
            callers: left.collect(),
            counts: swap.load.counts.iter().map(Count::back).collect(),
            free: swap.load.free.clone(),
            back: swap.load.back.clone(),
            rights: swap.load.rights_back.clone(),
            new: swap.load.new.clone(),
            marks: swap.load.new.iter().filter_map(|sql| Some((sql.clone(), *marks.get(&mark(sql))?))).collect(),
        };
        let undoable = entry.what != What::Undo;
        write_down(&mut t, &mut entry, undoable.then_some(&record))?;
        shift.unless_stopped(Ok(()))?;
        // From here on, nobody can stop it any more. Whoever tries waits until it's done.
        shift.on_stop(Vec::new());
        seal(&entry)?;
        ready = true;
        t.commit().map_err(refused)
    })();

    // When the connection breaks at the last moment, only the list of releases knows whether it went through.
    let find = |client: &mut Client| -> Result<Option<Vec<Entry>>> {
        let entries = journal(client)?;
        Ok(entries.iter().any(|other| other.id == id).then_some(entries))
    };
    match result {
        Ok(()) => {
            forget(&mut client, &entry);
            find(&mut client)?.context("The new release isn't in the list")
        }
        Err(error) if !ready => shift.unless_stopped(Err(error.context(UNTOUCHED))),
        Err(error) => {
            match swap.target.connect(swap.database).and_then(|mut client| find(&mut client)) {
                Ok(Some(entries)) => Ok(entries),
                Ok(None) => Err(error.context(UNTOUCHED)),
                Err(_) => Err(error
                    .context("Gremlin can't tell whether this release went through. The list in gremlin.releases, in production, knows")),
            }
        }
    }
}

/// These views turned out to have other columns.
#[derive(Debug)]
struct Again(BTreeSet<Name>);

impl std::fmt::Display for Again {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Some views have other columns now")
    }
}

impl std::error::Error for Again {}

/// An undo does what the list of releases says, with everything that this login may do. So the list can't be from just anyone.
pub fn trusted(t: &mut impl ::postgres::GenericClient) -> Result<()> {
    let sql = format!(
        "SELECT DISTINCT r.rolname::text FROM pg_namespace n LEFT JOIN pg_class c ON c.relnamespace = n.oid AND c.relname = 'releases'
         JOIN pg_roles r ON r.oid IN (n.nspowner, c.relowner)
         WHERE n.nspname = '{JOURNAL}' AND NOT r.rolsuper AND NOT pg_has_role(r.oid, current_user, 'USAGE')"
    );
    if let Some(row) = t.query(&sql, &[]).map_err(refused)?.first() {
        let login: String = t.query_one("SELECT quote_ident(current_user)", &[]).map_err(refused)?.get(0);
        bail!(
            "The schema {JOURNAL} in production, with the list of releases, belongs to {}, and an undo does what that list says. \
             If Gremlin made it with that login, give it to this one: ALTER SCHEMA {JOURNAL} OWNER TO {login}; \
             ALTER TABLE {JOURNAL}.releases OWNER TO {login}. Otherwise, give that schema another name",
            row.get::<_, String>(0)
        );
    }
    let sql = format!(
        "SELECT DISTINCT CASE a.grantee WHEN 0 THEN 'PUBLIC' ELSE quote_ident(r.rolname) END
         FROM pg_class c CROSS JOIN LATERAL (SELECT c.relacl UNION ALL SELECT attacl FROM pg_attribute WHERE attrelid = c.oid) AS x (acl)
         CROSS JOIN LATERAL aclexplode(x.acl) a LEFT JOIN pg_roles r ON r.oid = a.grantee
         WHERE c.oid = to_regclass('{JOURNAL}.releases') AND a.grantee <> c.relowner AND a.privilege_type IN ({})
         AND (a.grantee = 0 OR NOT r.rolsuper AND r.rolname <> current_user AND NOT pg_has_role(r.oid, current_user, 'USAGE'))",
        WRITES.map(quote_text).join(", ")
    );
    match t.query(&sql, &[]).map_err(refused)?.first().map(|row| row.get::<_, String>(0)) {
        None => Ok(()),
        Some(who) => bail!(
            "{who} may write in the list of releases in production, and an undo does what that says. \
             To take that back: REVOKE {} ON {JOURNAL}.releases FROM {who}",
            WRITES.join(", ")
        ),
    }
}

/// Everything that lets someone change what's in a table.
const WRITES: [&str; 6] = ["INSERT", "UPDATE", "DELETE", "TRUNCATE", "REFERENCES", "TRIGGER"];

/// Makes the list of releases, unless there is one.
fn found_journal(t: &mut Transaction) -> Result<()> {
    if has_journal(t)? {
        return Ok(());
    }
    let about = format!("{KEPT_BY}: the releases of this database, and what it takes to undo the last ones.");
    run(t, [
        format!("CREATE SCHEMA IF NOT EXISTS {JOURNAL}"),
        format!("COMMENT ON SCHEMA {JOURNAL} IS {}", quote_text(&about)),
        format!(
            "CREATE TABLE {JOURNAL}.releases (number bigint PRIMARY KEY, id text NOT NULL UNIQUE, project text NOT NULL, target text NOT NULL,
                what text NOT NULL, released_at timestamptz NOT NULL, git_commit text, version bigint NOT NULL, tables text NOT NULL,
                attacks bigint NOT NULL, got_through text NOT NULL, undoes bigint, files_hash text, undo text)"
        ),
    ])?;
    // Someone can have said who may write in every new table. That's not what they meant.
    let sql = format!(
        "SELECT DISTINCT 'REVOKE {} ON {JOURNAL}.releases FROM '
                || CASE a.grantee WHEN 0 THEN 'PUBLIC' ELSE quote_ident(pg_get_userbyid(a.grantee)) END
         FROM pg_class c CROSS JOIN LATERAL aclexplode(c.relacl) a WHERE c.oid = '{JOURNAL}.releases'::regclass AND a.grantee <> c.relowner",
        WRITES.join(", ")
    );
    let others: Vec<String> = t.query(&sql, &[]).map_err(refused)?.iter().map(|row| row.get(0)).collect();
    run(t, others)
}

/// Puts back what was there before a release, and removes what it had added.
pub fn undo(target: &Address, past: &Entry, id: String, shift: &Shift, enough: &Patience) -> Result<Vec<Entry>> {
    undo_in(target, None, past, id, shift, enough)
}

/// The same, in another database than the one that the address leads to. That's only ever a copy without any rows.
pub fn undo_in(target: &Address, database: Option<&str>, past: &Entry, id: String, shift: &Shift, enough: &Patience) -> Result<Vec<Entry>> {
    let mut client = target.connect(database)?;
    trusted(&mut client).context(UNTOUCHED)?;
    let record = record(&mut client, past)?.with_context(|| gone(past))?;
    drop(client);
    let mut load = Load { words: record.back.clone(), gone: record.new.clone(), ..Load::default() };
    (load.counts, load.callers, load.rights) = (record.counts.clone(), record.callers.clone(), record.rights.clone());
    (load.marks, load.free) = (record.marks.clone(), record.free.clone());
    load.routines = record.routines.iter().map(|(call, before, _)| (call.clone(), before.clone())).collect();
    let calls = record.routines.iter().map(|(call, _, after)| (call.clone(), after.clone())).collect();
    load.around = record.around.iter().map(|(name, before, after)| (name.clone(), after.clone(), before.clone())).collect();
    let mut was = BTreeMap::new();
    for Changed { name, before, after, kept } in &record.changed {
        load.hands.extend(before.as_ref().filter(|_| after.is_none()).map(|before| (name.clone(), before.hands.clone())));
        let goal = match (before.clone(), kept.clone()) {
            (None, _) => Goal::Nothing,
            (Some(Seen { view: Some(view), .. }), _) => Goal::View(view, None),
            (Some(Seen { table: Some(table), print, .. }), kept) => {
                let print = print.unwrap_or_default();
                match kept {
                    Some(source @ Source::Aside(_)) => Goal::Table(table, print, source),
                    Some(source @ Source::Turnover { .. }) => Goal::Rows(table, print, source),
                    // Without rows, there was nothing to keep.
                    _ if database.is_some() => Goal::Rows(table, print, Source::Rehearsal),
                    _ => bail!("Production doesn't know any more what was in {name} before release {}", past.number),
                }
            }
            _ => bail!("Production doesn't know any more what {name} was before release {}", past.number),
        };
        load.things.insert(name.clone(), goal);
        was.insert(name.clone(), after.clone());
    }
    let entry = Entry {
        id,
        project: past.project.clone(),
        target: past.target.clone(),
        what: What::Undo,
        undoes: Some(past.number),
        ..Entry::default()
    };
    let (live, dry, makes) = (Some(past.id.as_str()), database.is_some(), record.makes.as_slice());
    let swap = Swap { target, database, shift, live, was: &was, calls: &calls, load: &load, from: None, dry, exact: true, makes, enough };
    change(&swap, entry, |_| Ok(())).map_err(|error| match error.downcast_ref::<Outdated>() {
        Some(Outdated(names)) if names.iter().any(|name| name == LIVE) => {
            anyhow!("{UNTOUCHED}: Release {} isn't the last one any more", past.number)
        }
        Some(Outdated(names)) => anyhow!(
            "{UNTOUCHED}: Something else changed {} since release {}, and undoing it would throw that away",
            names.join(", "),
            past.number
        ),
        None => error,
    })
}

/// Why a release can't be undone any more.
pub fn gone(entry: &Entry) -> String {
    format!(
        "The tables from before release {} are gone. Gremlin keeps those of the last {KEPT}. You can deploy an older version again with --from.",
        entry.number
    )
}

/// Throws away what it takes to undo releases that nobody can undo any more. It's no problem if that doesn't work this time.
fn forget(client: &mut Client, last: &Entry) {
    let _ = plainly(client, false, |t| {
        // Someone can still be reading what was there before.
        run(t, [format!("SET LOCAL lock_timeout = {TRY}")])?;
        let entries = journal(t)?;
        let still: Vec<u64> = standing(&entries, &last.project, &last.target).iter().rev().take(KEPT).map(|entry| entry.number).collect();
        let ours = entries.iter().filter(|entry| entry.project == last.project && entry.target == last.target && is_id(&entry.id));
        for entry in ours.filter(|entry| !still.contains(&entry.number)) {
            let side = aside(entry.number, "", false);
            let about = format!("{KEPT_BY}, to undo release {}. %", entry.number);
            if let Some(old) = record(t, entry).ok().flatten() {
                let kept = old.changed.iter().filter_map(|changed| changed.kept.as_ref()).flat_map(|kept| match kept {
                    Source::Rehearsal => Vec::new(),
                    Source::Aside(at) => vec![at],
                    Source::Turnover { went, came } => vec![went, came],
                });
                let ours = |at: &&Name| at.schema == side || at.schema.starts_with(&format!("{side}_"));
                let kept: Vec<String> = kept.filter(ours).map(Name::sql).collect();
                // Only the ones that are still where Gremlin put them.
                let sql = format!(
                    "SELECT name FROM unnest($1::text[]) AS name JOIN pg_class c ON c.oid = to_regclass(name)
                     WHERE obj_description(c.relnamespace, 'pg_namespace') LIKE {}",
                    quote_text(&about)
                );
                let there: Vec<String> = t.query(&sql, &[&kept]).map_err(refused)?.iter().map(|row| row.get(0)).collect();
                // Without CASCADE: someone can have made something of their own with these.
                let sql = if there.is_empty() { Vec::new() } else { vec![format!("DROP TABLE {}", there.join(", "))] };
                if !make_all(t, vec![Item::new(side.clone(), None, sql)])?.is_empty() {
                    continue;
                }
                t.execute(&format!("UPDATE {JOURNAL}.releases SET undo = NULL WHERE id = $1"), &[&entry.id]).map_err(refused)?;
            }
            #[derive(Deserialize)]
            struct Side {
                name: String,
            }
            // Someone can have given one another name to keep it.
            let sql = format!(
                "SELECT nspname AS name FROM pg_namespace
                 WHERE obj_description(oid, 'pg_namespace') LIKE {} AND nspname ~ '^{JOURNAL}_{}(_|$)'",
                quote_text(&about),
                entry.number
            );
            // One with something of someone else in it stays.
            for Side { name } in ask::<Side>(t, &sql)? {
                make_all(t, vec![Item::new(name.clone(), None, vec![format!("DROP SCHEMA {}", quote_ident(&name))])])?;
            }
        }
        Ok(())
    });
}
