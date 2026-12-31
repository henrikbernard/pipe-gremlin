//! Trying a change: what the next run would do with the files as they are now, without doing it. Whatever the change touches is
//! built next to the workshop, once with the new files and once with those of the last run. Both start from the same data, so
//! what's different between them is because of the change.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashSet},
    fs, iter,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use duckdb::Connection;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::broadcast;

use crate::{
    attack::{self, Look, Restless, Round},
    engine::{Engine, LAST_RUN, Plan, settled},
    floor::{CheckState, CheckStatus, Events, NodeState, Purpose, Shift, Shifts, Status, Stopped, carry_over, now},
    idea::keep::{Patch, others},
    jinja::{Relation, quote_ident, quote_text},
    production::{Place, place, reads_past_ref},
    project::{Check, Kind, Node, Project, RIG_AGAIN, RIGS, Rule, Site, Swap, WORKSHOP, leads_to, profile_file},
    release::{Cargo, Change, HOLD, Room, freeze, made, unchanged, with_room},
    warehouse::{Annex, Warehouse, columns, count, failures, from_scratch, lock, table_type, within_limit},
};

pub const NOT_YET: &str = "Trying a change only works for dbt on DuckDB so far.";
/// How long finding out which rows are different may take, for all tables together. After that, it's only clear that they are.
const DETAILS: Duration = Duration::from_secs(60);

/// What to try.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Wish {
    /// Build incremental tables from scratch.
    pub full_refresh: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Nobody tried anything.
    #[default]
    Empty,
    Building,
    /// Doing the same with the files of the last run, and looking for differences.
    Comparing,
    Done,
}

/// What it comes down to.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Nothing is wrong, and nothing changes.
    Same,
    /// Something was wrong, and now nothing is any more.
    Fixed,
    /// Nothing was wrong, and nothing is.
    Fine,
    /// Nothing is wrong any more, but a check is gone, or it notices less than before. That's no way to fix anything.
    Weaker,
    /// Something is wrong, but it isn't something that worked before.
    Red,
    /// Something that worked doesn't any more.
    Broken,
}

/// A file that isn't what it was in the last run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edit {
    pub path: String,
    pub change: Change,
}

/// What becomes of a table or view.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    #[serde(flatten)]
    pub cargo: Cargo,
    /// It isn't new, but the last run didn't get as far as building it.
    pub back: bool,
    /// Why it isn't built any more, although the last run did that.
    pub stuck: Option<String>,
}

/// What becomes of a check.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Turn {
    /// It didn't like what it saw in the last run, and now it does.
    Fixed,
    /// The other way around.
    Broken,
    /// It still doesn't like what it sees, or it couldn't look before.
    Still,
    /// It couldn't look in the last run, and now it's fine.
    Back,
    New,
    Gone,
    /// It finds less than its old version would, or it doesn't stop anything any more.
    Weaker,
    /// It isn't the same check any more, but it's fine, just like before.
    Changed,
}

/// A check that has something new to say, or that says it's still wrong.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Light {
    /// The id of the machine, and of the check.
    pub node: String,
    pub check: String,
    /// What people call it, such as "unique on orders.order_id".
    pub name: String,
    pub turn: Turn,
    /// What it said before and what it says now. Nothing when it isn't there.
    pub was: Option<CheckState>,
    pub now: Option<CheckState>,
    /// How many bad rows the old version of this check finds in the new tables, if that one isn't used any more.
    pub missed: Option<u64>,
    /// The values that are in its list now, and weren't before.
    pub allows: Vec<String>,
    /// Whether it was fine in the last run, but not with the same files now. So that's because of new raw data, for example.
    pub elsewhere: bool,
    /// Whether it's another check now, and nobody can tell if it finds as much as the old one.
    pub unsure: bool,
}

/// A machine that can't be built.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Fault {
    pub node: String,
    pub name: String,
    pub message: String,
    /// Whether it worked before, or wasn't there.
    pub new: bool,
    /// Whether nobody could tell before, because something in front of it was wrong.
    pub waited: bool,
    /// Whether it worked in the last run, but not with the same files now.
    pub elsewhere: bool,
}

/// Something outside the project that uses the data, such as a dashboard.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Outlet {
    pub node: String,
    pub name: String,
    pub news: News,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum News {
    /// It gets other data.
    Other,
    /// It gets new data again.
    Back,
    /// It doesn't get any new data now.
    Stuck,
}

/// How many checks say what, in the whole project.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct Tally {
    pub passed: u64,
    pub failed: u64,
    pub warned: u64,
    /// These didn't get to look.
    pub open: u64,
}

/// Everything there is to know about the last try.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    pub stage: Stage,
    pub id: String,
    pub full_refresh: bool,
    pub edits: Vec<Edit>,
    pub verdict: Option<Verdict>,
    /// The same in words, and what to look out for.
    pub said: Vec<String>,
    pub faults: Vec<Fault>,
    pub lights: Vec<Light>,
    /// The tables and views that are different. The number says how many aren't.
    pub items: Vec<Item>,
    pub same: u64,
    pub outlets: Vec<Outlet>,
    pub tally: Tally,
    pub notes: Vec<String>,
    /// The incremental tables that keep the rows they have, so that only new ones are different.
    #[serde(default)]
    pub lasting: Vec<String>,
    /// The idea that it's about, for as long as that isn't in the files yet.
    #[serde(default)]
    pub idea: Option<String>,
    /// Whether someone edited the project since then.
    pub outdated: bool,
    /// Until when people can look at it, in seconds since 1970. After that, it's thrown away.
    pub until: Option<u64>,
}

impl State {
    /// Whether the next run ends well, with checks that are at least as good as before.
    pub fn good(&self) -> bool {
        matches!(self.verdict, Some(Verdict::Same | Verdict::Fixed | Verdict::Fine))
    }
}

/// A change that someone tried. Everything that was made for it is gone when this is.
pub struct Attempt {
    pub id: String,
    /// Shows how the factory looks after the next run.
    pub engine: Arc<Engine>,
    /// The files that it was made of.
    files: PathBuf,
    /// The lines in there that weren't in the project, for an idea.
    draft: Option<Draft>,
    /// Both versions of every table that's different.
    pairs: OnceLock<BTreeMap<String, Pair>>,
    // In this order: a database has to be closed before its folder goes, and before another one gets its name.
    _made: Annex,
    before: OnceLock<Annex>,
    _room: Room,
    _berth: Berth,
}

/// What's different between an idea and the project.
pub(crate) struct Draft {
    pub idea: String,
    pub patch: Patch,
    /// Stands for all the other files.
    pub others: String,
}

impl Draft {
    /// Puts the lines of an idea in a copy of the project. What comes of it says nothing about other files than the ones that it's for.
    fn put(&self, copy: &Path) -> Result<()> {
        ensure!(others(copy, &self.patch.file)? == self.others, "Some files changed in the meantime.");
        self.patch.put(copy)
    }
}

/// A pair of names for the databases of a try. Someone else can have them when this is gone.
struct Berth {
    names: [&'static str; 2],
    taken: Arc<Mutex<BTreeSet<[&'static str; 2]>>>,
}

impl Drop for Berth {
    fn drop(&mut self) {
        lock(&self.taken).remove(&self.names);
    }
}

struct Pair {
    old: Relation,
    new: Relation,
    /// The columns that change by themselves.
    restless: BTreeSet<String>,
}

/// One version of the project, and what came of building it.
struct Version {
    project: Arc<Project>,
    states: BTreeMap<String, NodeState>,
}

impl Version {
    fn state(&self, id: &str) -> Option<&NodeState> {
        self.states.get(id)
    }

    /// Where the table or view of a machine is, if it was built.
    fn table(&self, id: &str) -> Option<&Relation> {
        let there = self.state(id).is_some_and(|state| matches!(state.status, Status::Built | Status::Changed));
        made(&self.project).find(|(node, _)| there && node.id == id).map(|(_, relation)| relation)
    }

    fn light(&self, node: &str, check: &str) -> Option<&CheckState> {
        self.state(node)?.checks.get(check)
    }

    /// Whether anything in here is wrong.
    fn is_red(&self) -> bool {
        self.states.values().any(|state| state.status == Status::Error || state.checks.values().any(|check| check.stops))
    }
}

/// Where changes are tried, one after another. People look at one of them at a time.
pub struct Rig {
    root: PathBuf,
    workshop: Arc<Engine>,
    warehouse: Arc<Warehouse>,
    shifts: Shifts,
    events: Events,
    stand: Mutex<Stand>,
    berths: Arc<Mutex<BTreeSet<[&'static str; 2]>>>,
}

#[derive(Default)]
struct Stand {
    /// The one that people look at.
    state: State,
    /// Someone's own change, and the ideas of the gremlin.
    attempts: Vec<Arc<Attempt>>,
}

impl Stand {
    fn shown(&self) -> Option<&Arc<Attempt>> {
        self.attempts.iter().find(|attempt| attempt.id == self.state.id)
    }
}

impl Rig {
    /// Next to a workshop. Only one of the two works at a time.
    pub fn beside(workshop: &Arc<Engine>) -> Self {
        let (warehouse, shifts, events) = workshop.shared();
        let (root, workshop) = (workshop.root.clone(), workshop.clone());
        Self { root, workshop, warehouse, shifts, events, stand: Mutex::default(), berths: Arc::default() }
    }

    pub fn start(&self) -> Result<Arc<Shift>> {
        self.shifts.start(Purpose::Try)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<str>> {
        self.events.subscribe()
    }

    pub fn state(&self) -> State {
        lock(&self.stand).state.clone()
    }

    pub fn attempt(&self) -> Option<Arc<Attempt>> {
        lock(&self.stand).shown().cloned()
    }

    /// The try that someone is looking at, as long as it's there.
    pub fn this_attempt(&self, id: &str) -> Result<Arc<Attempt>> {
        let attempt = lock(&self.stand).attempts.iter().find(|attempt| attempt.id == id).cloned();
        attempt.context("That try isn't there any more. Try it again.")
    }

    fn tell<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let mut stand = lock(&self.stand);
        let result = change(&mut stand.state);
        // Sent while locked, so events arrive in the order things happened.
        let _ = self.events.send(json!({"type": "rig", "rig": stand.state}).to_string().into());
        result
    }

    /// Says once more how things are.
    pub fn announce(&self) {
        self.tell(|_| ());
    }

    pub fn event(&self) -> serde_json::Value {
        json!({"type": "rig", "rig": lock(&self.stand).state})
    }

    /// Throws away some of the tries, and waits for whoever is still looking at them.
    fn throw_away(&self, which: impl Fn(&Attempt) -> bool) {
        let gone: Vec<Arc<Attempt>> = lock(&self.stand).attempts.extract_if(.., |attempt| which(attempt)).collect();
        while gone.iter().any(|attempt| Arc::strong_count(attempt) > 1) {
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Throws away the last try of someone's own change. The ideas have their own time.
    fn clear(&self) {
        self.throw_away(|attempt| attempt.draft.is_none());
    }

    /// Throws away the tries of the gremlin's ideas, apart from these.
    pub(crate) fn forget_ideas(&self, but: &[&str]) {
        self.throw_away(|attempt| attempt.draft.is_some() && !but.contains(&attempt.id.as_str()));
        let is_gone = {
            let stand = lock(&self.stand);
            stand.state.stage == Stage::Done && stand.shown().is_none()
        };
        if is_gone {
            self.tell(|state| *state = State::default());
        }
    }

    pub fn discard(&self) {
        self.clear();
        if self.state().stage != Stage::Empty {
            self.tell(|state| *state = State::default());
        }
    }

    /// Whether a run does what this try did, because nobody edited anything since then.
    pub fn still_fits(&self, id: &str) -> Result<()> {
        let attempt = self.this_attempt(id)?;
        let (outdated, idea) = self.standing(&attempt);
        if outdated {
            self.project_changed();
            bail!("The files have changed since that try. Try it again.");
        }
        if idea.is_some() {
            bail!("That's only an idea so far. Put it in the file first.");
        }
        Ok(())
    }

    /// Someone edited the project, so a try may not be about the files on disk any more.
    pub fn project_changed(&self) {
        let Some(attempt) = self.attempt() else { return };
        // Reading all those files takes a moment, and there can be another try by then.
        let standing = self.standing(&attempt);
        let is_news = |state: &State| state.id == attempt.id && (state.outdated, &state.idea) != (standing.0, &standing.1);
        let state = self.state();
        if state.stage == Stage::Done && is_news(&state) {
            self.tell(|state| {
                if is_news(state) {
                    (state.outdated, state.idea) = standing.clone();
                }
            });
        }
    }

    /// Whether this try is about other files than the ones on disk. And which idea it is, for as long as its lines aren't in there.
    fn standing(&self, attempt: &Attempt) -> (bool, Option<String>) {
        let is_same = unchanged(&self.root, &attempt.files).unwrap_or(false);
        let Some(Draft { idea, patch, others: rest }) = attempt.draft.as_ref().filter(|_| !is_same) else { return (!is_same, None) };
        // Without them, everything still has to be the way it was. When they're in there, it's something else that changed.
        let waits = others(&self.root, &patch.file).is_ok_and(|others| others == *rest) && patch.fits(&self.root);
        let is_in = !waits && patch.is_in(&self.root);
        (!waits, (!is_in).then(|| idea.clone()))
    }

    /// The same for one of the ideas.
    pub(crate) fn standing_of(&self, id: &str) -> Option<(bool, Option<String>)> {
        self.this_attempt(id).ok().map(|attempt| self.standing(&attempt))
    }

    /// Lets people look at the try of an idea, the way they look at one of their own.
    pub(crate) fn show(&self, state: State) -> Result<()> {
        let attempt = self.this_attempt(&state.id)?;
        // Nobody looks at the last one any more.
        self.clear();
        self.tell(|shown| *shown = state);
        // It was tried without telling anyone, so this has to go to whoever watches the tries.
        let _ = self.events.send(attempt.engine.snapshot().to_string().into());
        drop(attempt);
        self.project_changed();
        Ok(())
    }

    /// Throws away a try that nobody looks at any more. It has copies of real data.
    pub fn tidy(&self) {
        let old = || {
            let stand = lock(&self.stand);
            stand.shown().is_some_and(|attempt| attempt.draft.is_none()) && stand.state.until.is_some_and(|until| now() > until)
        };
        if old()
            && let Ok(_shift) = self.start()
            && old()
        {
            self.discard();
        }
    }

    /// A few of the rows that are different in one table.
    pub fn examples(&self, id: &str, node: &str) -> Result<attack::Change> {
        let attempt = self.this_attempt(id)?;
        let pair = attempt.pairs.get().and_then(|pairs| pairs.get(node)).context("This try doesn't change anything there")?;
        let _lease = self.warehouse.glance(&attempt.engine.project().profile.databases)?;
        let conn = attempt.engine.connect()?;
        let [all, _] = common(&conn, &pair.old, &pair.new)?;
        let [old, new] = all.context("These two have no column in common")?;
        within_limit(&conn, || attack::examples(&conn, node, &old, &new, &pair.restless))
    }

    /// Tries the files as they are now. Returns when it's clear what they'd do.
    pub fn work(&self, shift: Arc<Shift>, wish: &Wish) -> Result<State> {
        self.clear();
        let full_refresh = wish.full_refresh;
        self.tell(|state| *state = State { stage: Stage::Building, full_refresh, ..State::default() });
        let result = with_room(|| self.compare(&shift, wish, None));
        // Whatever went wrong after that, went wrong because of it.
        let result = if shift.cancelled() && result.is_err() { Err(Stopped.into()) } else { result };
        if result.is_err() {
            self.clear();
        }
        self.tell(|state| {
            *state = result.as_ref().cloned().unwrap_or_default();
            // Whoever hears that it's done may want to go on right away, but not before this is over.
            drop(shift);
        });
        // Until just now, nobody looked whether someone edited anything.
        self.project_changed();
        let latest = |state: State| Some(self.state()).filter(|now| now.id == state.id).unwrap_or(state);
        result.map(latest)
    }

    /// Tries an idea, without anyone looking at it yet. The files on disk stay the way they are.
    pub(crate) fn try_idea(&self, shift: &Arc<Shift>, wish: &Wish, draft: Draft) -> Result<State> {
        let result = with_room(|| self.compare(shift, wish, Some(draft)));
        if shift.cancelled() && result.is_err() { Err(Stopped.into()) } else { result }
    }

    fn site(&self, files: &Path) -> Site {
        Site { root: self.root.clone(), files: files.into(), target: None, home: Some(WORKSHOP) }
    }

    /// A pair of names for the databases of a try that nobody else has.
    fn berth(&self) -> Result<Berth> {
        let mut taken = lock(&self.berths);
        let names = RIGS.into_iter().find(|names| !taken.contains(names)).context("Someone still looks at too many tries. Try again.")?;
        taken.insert(names);
        Ok(Berth { names, taken: self.berths.clone() })
    }

    /// Without an idea, it's about the files the way they are.
    fn compare(&self, shift: &Arc<Shift>, wish: &Wish, draft: Option<Draft>) -> Result<State> {
        let saved = self.workshop.last_run();
        if saved.values().all(|state| state.tried.is_empty()) {
            bail!("There's no run to compare with yet. Run the factory first.");
        }
        let room = Room::new(&self.root)?;
        let files = room.path.join("project");
        freeze(&self.root, &files)?;
        draft.as_ref().map_or(Ok(()), |draft| draft.put(&files))?;
        let is_own = draft.is_none();
        let last = self.root.join(".gremlin").join(LAST_RUN);
        let new = Project::load(&self.site(&files))?;
        // Without those files there are still the tables of the last run.
        let old = last.is_dir().then(|| Project::load(&self.site(&last)).ok()).flatten().map(Arc::new);
        let bench = Bench { rig: self, shift, room: room.path.clone(), saved, databases: new.profile.databases.clone() };
        let saved = &bench.saved;
        let edits = edits(&new, old.as_deref().map(|old| (old, last.as_path())), saved, &files)?;
        if edits.is_empty() {
            bail!(
                "Nothing in the project changed since the last run, so there's nothing to try. If there's new raw data, just run the factory."
            );
        }
        let built = self.touched(&new, old.as_deref(), saved);

        let quiet: Events = broadcast::channel(1).0;
        let berth = self.berth()?;
        let [name, name_before] = berth.names;
        let made_here = bench.database(name)?;
        // Nobody looks at an idea before it's clear what comes of it.
        let engine = bench.engine(&files, name, &built, if is_own { &self.events } else { &quiet })?;
        let attempt = Arc::new(Attempt {
            id: room.id.clone(),
            engine: engine.clone(),
            files: files.clone(),
            draft,
            pairs: OnceLock::new(),
            _made: made_here,
            before: OnceLock::new(),
            _room: room,
            _berth: berth,
        });
        if is_own {
            lock(&self.stand).attempts.push(attempt.clone());
            self.tell(|state| (state.id, state.edits) = (attempt.id.clone(), edits.clone()));
            engine.publish(engine.snapshot());
        }

        // Nobody can write in the raw data for as long as this is open, so both versions get the same.
        let _lease = self.warehouse.lease(&new.profile.databases);
        let conn = engine.connect()?;
        let mut raw = RawFiles::default();
        let plan = engine.plan_aside(shift.clone(), &built, &BTreeSet::new(), wish.full_refresh);
        raw.watch(&conn, &plan);
        let looks = plan.looks();
        let after = bench.build(&engine, plan)?;
        if is_own {
            self.tell(|state| state.stage = Stage::Comparing);
        }

        shift.watch(std::slice::from_ref(&conn));
        let new = Arc::new(new);
        let mut before = Version { project: old.clone().unwrap_or_else(|| new.clone()), states: saved.clone() };
        let (mut restless, mut notes, mut is_mixed) = (Restless::default(), Vec::new(), false);
        let has_news = !drift(&conn, &before, &after, &restless).is_empty();
        // When there's new raw data, everything can also be the way it was because of the change.
        let is_fresh = new.nodes.iter().any(|node| node.kind == Kind::Source && built.contains(&node.id));
        if has_news || is_fresh {
            let learn = |restless: &mut Restless| {
                let _open = bench.database(RIG_AGAIN)?;
                let engine = bench.engine(&files, RIG_AGAIN, &built, &quiet)?;
                let again = bench.build(&engine, engine.plan_again(shift.clone(), &built, wish.full_refresh))?;
                shift.watch(std::slice::from_ref(&conn));
                let moving = restless.learn(&round(&conn, &after, &built, restless), &round(&conn, &again, &built, restless));
                restless.settle();
                // Now that it's clear what changes by itself, look at the rest of those rows.
                let moving = moving.into_iter().collect();
                restless.learn(&round(&conn, &after, &moving, restless), &round(&conn, &again, &moving, restless));
                shift.unless_stopped(Ok(()))
            };
            let is_touched = |id: &String| built.contains(id) || new.node(id).is_none();
            // Two files with the same name can't be open at once.
            let is_elsewhere = old.as_ref().is_some_and(|old| old.profile.databases != new.profile.databases);
            // What's in the workshop is only what the old files make when nothing else changed. Building those again shows that.
            let again = old.as_ref().filter(|_| !is_elsewhere).and_then(|old| {
                let built = self.spread(old, saved, saved.keys().filter(|id| is_touched(id)).cloned().collect(), &looks);
                let whole = built.iter().all(|id| saved.get(id).is_none_or(|state| is_version(old, id, state)));
                whole.then_some(built)
            });
            if let Some(old_built) = again {
                let _ = attempt.before.set(bench.database(name_before)?);
                let engine = bench.engine(&last, name_before, &old_built, &quiet)?;
                let plan = engine.plan_aside(shift.clone(), &old_built, &looks, false);
                raw.watch(&conn, &plan);
                let mut rebuilt = bench.build(&engine, plan)?;
                shift.watch(std::slice::from_ref(&conn));
                // If the last run never got to something, that doesn't count here.
                let moved = |restless: &Restless| {
                    let moved = drift(&conn, &before, &rebuilt, restless);
                    moved.iter().any(|id| was_tried(saved, id))
                };
                if moved(&restless) {
                    learn(&mut restless)?;
                    if moved(&restless) {
                        notes.push(
                            "Something else changed since the last run too, such as the raw data. So the old files were also built again, from what's there now."
                                .into(),
                        );
                    }
                }
                // These are only there because the old version of something else is made from them. This change leaves them alone.
                for (id, was) in saved.iter().filter(|(id, _)| old_built.contains(*id) && !is_touched(id)) {
                    rebuilt.states.insert(id.clone(), was.clone());
                }
                before = rebuilt;
            } else if has_news {
                learn(&mut restless)?;
                is_mixed = true;
                notes.push(if is_elsewhere {
                    "The project reads other databases than in the last run, so this compares with its tables. Other raw data also makes a difference."
                        .into()
                } else {
                    "Gremlin doesn't have all the files of the last run, so this compares with its tables. New raw data can also make a difference."
                        .into()
                });
            }
        }
        shift.unless_stopped(Ok(()))?;

        let there = old.is_some().then(|| bench.load(&last, name, &built).ok()).flatten();
        let sides = Sides { conn: &conn, new: &new, old: old.as_deref(), before: &before, after: &after, saved, restless: &restless };
        let Goods { items, same, pairs, unclear } = sides.items(&built);
        let _ = attempt.pairs.set(pairs);
        let lights = sides.lights(there.as_ref());
        let faults = sides.faults();
        let outlets = sides.outlets(&items);
        let moves = sides.moves();
        let is_same = items.is_empty() && outlets.is_empty() && unclear.is_empty() && moves.is_empty();
        notes.extend(unclear.into_iter().chain(moves));
        notes.extend(restless.notes(&new, "this change"));
        let lasting = sides.lasting(&built, wish, &items);
        notes.extend(sides.remarks(&built, &lasting));
        notes.extend(self.other_profile(&new, saved, &built));
        shift.unless_stopped(Ok(()))?;
        if raw.changed(&conn) {
            bail!("The raw data changed while I was trying this, so I can't tell what your change does. Try it again.");
        }
        let until = Some(now() + HOLD.as_secs());
        let (outdated, idea) = self.standing(&attempt);
        let mut state = State {
            stage: Stage::Done,
            id: attempt.id.clone(),
            full_refresh: wish.full_refresh,
            edits,
            verdict: Some(verdict(before.is_red(), is_same, &faults, &lights)),
            said: Vec::new(),
            faults,
            lights,
            items,
            same,
            outlets,
            tally: sides.tally(),
            notes,
            lasting,
            idea,
            outdated,
            until,
        };
        state.said = in_words(&state, is_mixed);
        if !is_own {
            lock(&self.stand).attempts.push(attempt);
        }
        Ok(state)
    }

    /// Everything that comes out differently in the next run because of the change: what changed or didn't work, and whatever is
    /// made from that.
    fn touched(&self, new: &Project, old: Option<&Project>, saved: &BTreeMap<String, NodeState>) -> HashSet<String> {
        let states = carry_over(new, saved.clone());
        let is_stale = |node: &Node| states.get(&node.id).is_none_or(|state| state.status != Status::Built);
        // The same name can lead to another database now.
        let is_elsewhere = |node: &Node| {
            let leads = |project: &Project| node.relation.as_ref().and_then(|relation| database(project, &relation.database));
            node.kind == Kind::Source && old.is_some_and(|old| leads(old) != leads(new))
        };
        let start = new.nodes.iter().filter(|node| is_stale(node) || is_elsewhere(node)).map(|node| node.id.clone()).collect();
        self.spread(new, saved, start, &BTreeSet::new())
    }

    /// These, whatever is made from them, and what has to be built again to go with that. `looks` has checks that look at something in
    /// any case: the machine and the check.
    fn spread(
        &self,
        project: &Project,
        saved: &BTreeMap<String, NodeState>,
        start: HashSet<String>,
        looks: &BTreeSet<(String, String)>,
    ) -> HashSet<String> {
        let (nodes, mut built) = (&project.nodes, start);
        let states = carry_over(project, saved.clone());
        let looks =
            |node: &Node, check: &Check| !settled(states.get(&node.id), check) || looks.contains(&(node.id.clone(), check.id.clone()));
        let looks = nodes.iter().flat_map(|node| node.checks.iter().filter(move |check| looks(node, check)));
        let looks: HashSet<&String> = looks.flat_map(|check| &check.needs).collect();
        // A table that's older than its raw data doesn't fit with one that's built now. So whatever these are made from, and what
        // they're checked against, is built again as well. And then so is everything else that's made from that.
        let moved = nodes.iter().enumerate();
        let moved = moved.filter(|(_, node)| node.kind == Kind::Source && self.may_have_moved(project, node, saved));
        let fresh: HashSet<usize> = moved.flat_map(|(i, node)| iter::once(i).chain(project.after(&node.id))).collect();
        loop {
            let size = built.len();
            // Parents always come first, so one pass finds everything that follows.
            for node in nodes {
                if node.parents.iter().any(|id| built.contains(id)) {
                    built.insert(node.id.clone());
                }
            }
            let checks = nodes.iter().flat_map(|node| &node.checks).filter(|check| check.needs.iter().any(|id| built.contains(id)));
            let wanted: HashSet<&String> = checks.flat_map(|check| &check.needs).chain(&built).chain(looks.iter().copied()).collect();
            let wanted: Vec<usize> = (0..nodes.len()).filter(|i| wanted.contains(&nodes[*i].id)).collect();
            let older = project.before(&wanted).into_iter().chain(wanted).filter(|i| fresh.contains(i));
            let older: Vec<String> = older.map(|i| nodes[i].id.clone()).collect();
            built.extend(older);
            if built.len() == size {
                return built;
            }
        }
    }

    /// Why the next run can do more than this: profiles.yml says where the raw data is, and someone edited that.
    fn other_profile(&self, project: &Project, saved: &BTreeMap<String, NodeState>, built: &HashSet<String>) -> Option<String> {
        let edited = changed_at(&profile_file(&self.root)?)?;
        let is_older = |id: &String| {
            let state = saved.get(id).filter(|state| state.status == Status::Built && !built.contains(id));
            state.and_then(|state| state.finished_at).is_some_and(|at| at < edited)
        };
        let is_named = |node: &&Node| node.kind == Kind::Source && node.relation.as_ref().is_some_and(|r| !r.database.is_empty());
        let mut after = project.nodes.iter().filter(is_named).flat_map(|node| project.after(&node.id));
        after.any(|i| is_older(&project.nodes[i].id)).then(|| {
            "Someone edited profiles.yml since the last run. If its databases lead to other files now, the next run changes more than this.".into()
        })
    }

    /// Whether there can be something else in a raw table than when something was last made from it.
    fn may_have_moved(&self, project: &Project, source: &Node, saved: &BTreeMap<String, NodeState>) -> bool {
        let after = project.after(&source.id);
        let users =
            after.iter().map(|i| &project.nodes[*i].id).filter_map(|id| saved.get(id)).filter(|state| state.status == Status::Built);
        let Some(oldest) = users.filter_map(|state| state.finished_at).min() else { return true };
        let Some(relation) = &source.relation else { return true };
        let file = if relation.database.is_empty() {
            // Any other place is too hard to keep an eye on.
            let path = plain_file(relation).map(|file| file.trim_matches('\''));
            path.filter(|path| !path.contains(['*', '?', '['])).map(|path| self.root.join(path))
        } else {
            // Before someone edited this, the name of a database can have led somewhere else.
            let is_new = |file: PathBuf| changed_at(&file).is_none_or(|at| at >= oldest);
            if profile_file(&self.root).is_some_and(is_new) {
                return true;
            }
            database(project, &relation.database)
        };
        let Some(file) = file else { return true };
        let mut wal = file.clone().into_os_string();
        wal.push(".wal");
        // A second is as precise as it gets here.
        let same = changed_at(&file).is_some_and(|at| at < oldest) && changed_at(Path::new(&wal)).is_none_or(|at| at < oldest);
        !same
    }
}

/// The file of a database, by the name that profiles.yml gives it.
fn database(project: &Project, name: &str) -> Option<PathBuf> {
    project.profile.databases.iter().find(|(other, _)| other.eq_ignore_ascii_case(name)).map(|(_, path)| leads_to(path))
}

/// The path of raw data that's in a plain file, the way SQL writes it: 'raw/trips.csv'. It can also stand for several files.
fn plain_file(relation: &Relation) -> Option<&str> {
    let path = relation.sql.strip_prefix('\'')?.strip_suffix('\'')?;
    (relation.database.is_empty() && !path.contains('\'') && !path.contains("://")).then_some(relation.sql.as_str())
}

/// Plain files with raw data, and what they looked like. Unlike a database, someone can replace those at any time.
#[derive(Default)]
struct RawFiles(BTreeMap<String, Option<String>>);

impl RawFiles {
    fn watch(&mut self, conn: &Connection, plan: &Plan) {
        for file in plan.sources().filter_map(|node| plain_file(node.relation.as_ref()?)) {
            self.0.entry(file.into()).or_insert_with(|| Self::look(conn, file));
        }
    }

    fn changed(&self, conn: &Connection) -> bool {
        self.0.iter().any(|(file, was)| Self::look(conn, file) != *was)
    }

    /// Which files there are, how big they are and when someone last wrote in them. DuckDB doesn't read them for that.
    fn look(conn: &Connection, file: &str) -> Option<String> {
        let about = "concat_ws(' ', filename, size, last_modified)";
        conn.query_row(&format!("SELECT string_agg({about}, ' ' ORDER BY filename) FROM read_blob({file})"), [], |row| row.get(0)).ok()?
    }
}

/// When a file last changed, in seconds since 1970. This only looks at what the folder says about it: opening a database here would
/// get in the way of DuckDB.
fn changed_at(file: &Path) -> Option<u64> {
    let about = fs::metadata(file).ok()?;
    let written = about.modified().ok()?.duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs());
    // Someone can put back an older file, and then only this shows when.
    #[cfg(unix)]
    let written = written.max(std::os::unix::fs::MetadataExt::ctime(&about).max(0).cast_unsigned());
    Some(written)
}

/// Whether this project has the version of a machine that was last built, or that didn't work.
fn is_version(project: &Project, id: &str, state: &NodeState) -> bool {
    state.tried.is_empty() || project.node(id).is_some_and(|node| node.fingerprint == state.tried)
}

/// Whether the last run got to a machine, or an earlier one did.
fn was_tried(saved: &BTreeMap<String, NodeState>, id: &str) -> bool {
    saved.get(id).is_some_and(|state| !state.tried.is_empty())
}

/// What isn't the way it was in the last run. When it's not clear which file did that, it's the name of the machine. `old` is the
/// project of the last run, with its folder.
fn edits(new: &Project, old: Option<(&Project, &Path)>, saved: &BTreeMap<String, NodeState>, files: &Path) -> Result<Vec<Edit>> {
    let mut edits = Vec::new();
    let mut edit = |path: &str, change| edits.push(Edit { path: path.into(), change });
    if let Some((_, last)) = old {
        let [then, now] = [last, files].map(|folder| Project::files(folder).map(BTreeSet::from_iter));
        let (then, now): (BTreeSet<PathBuf>, BTreeSet<PathBuf>) = (then?, now?);
        for file in then.union(&now) {
            let path = file.to_string_lossy();
            match (then.contains(file), now.contains(file)) {
                (true, true) if fs::read(last.join(file))? != fs::read(files.join(file))? => edit(&path, Change::Changed),
                (false, _) => edit(&path, Change::New),
                (_, false) => edit(&path, Change::Gone),
                _ => {}
            }
        }
    }
    // With --select, a run doesn't build everything. So something can also be older than those files, or never built at all.
    let old = old.map(|(old, _)| old);
    let is_built = |id: &String| saved.get(id).is_some_and(|state| state.status == Status::Built);
    let checks_changed = |node: &Node, state: &NodeState| {
        let same = |check: &Check| {
            state.checks.get(&check.id).is_some_and(|was| match was.fingerprint.as_str() {
                // It never looked. If nothing was in its way, that's because someone edited it before a run that left it out.
                "" if was.status == CheckStatus::Waiting => !check.needs.iter().all(is_built),
                // Gremlin 0.1.0 didn't say which version it was.
                "" => true,
                known => known == check.fingerprint(),
            })
        };
        node.checks.len() != state.checks.len() || !node.checks.iter().all(same)
    };
    for node in &new.nodes {
        let before = old.map(|old| old.node(&node.id));
        let clear = before.is_some_and(|before| before.is_none_or(|old| old.fingerprint != node.fingerprint));
        match saved.get(&node.id) {
            _ if clear => {}
            Some(state) if !state.tried.is_empty() => {
                // What someone edited after that run is clear from the files.
                if state.tried != node.fingerprint || checks_changed(before.flatten().unwrap_or(node), state) {
                    edit(&node.name, Change::Changed);
                }
            }
            _ => edit(&node.name, Change::New),
        }
    }
    for (id, state) in saved.iter().filter(|(id, state)| new.node(id).is_none() && !state.tried.is_empty()) {
        if old.is_none_or(|old| old.node(id).is_none()) && state.status != Status::New {
            edit(name_of(id), Change::Gone);
        }
    }
    Ok(edits)
}

/// What people call a machine that isn't in the project any more.
fn name_of(id: &str) -> &str {
    id.split_once('.').map_or(id, |(_, name)| name)
}

/// What it takes to build versions of the project next to the workshop.
struct Bench<'a> {
    rig: &'a Rig,
    shift: &'a Arc<Shift>,
    /// The folder for their databases.
    room: PathBuf,
    /// The results of the last run.
    saved: BTreeMap<String, NodeState>,
    /// The databases with the raw data. They stay open until this is over.
    databases: Vec<(String, PathBuf)>,
}

impl Bench<'_> {
    fn database(&self, name: &'static str) -> Result<Annex> {
        self.rig.warehouse.annex(name, &self.room.join(format!("{name}.duckdb")), "")
    }

    /// A version of the project that has these machines in another database.
    fn load(&self, files: &Path, to: &'static str, built: &HashSet<String>) -> Result<Project> {
        Project::load_aside(&self.rig.site(files), Swap { to, target: None, built: built.clone() })
    }

    fn engine(&self, files: &Path, to: &'static str, built: &HashSet<String>, events: &Events) -> Result<Arc<Engine>> {
        let (site, project, warehouse) = (self.rig.site(files), self.load(files, to, built)?, self.rig.warehouse.clone());
        // It would wait for another file with the same name, and that one stays open until this is over.
        if project.profile.databases != self.databases {
            bail!("profiles.yml changed while I was trying this. Try it again.");
        }
        Ok(Arc::new(Engine::aside(site, project, warehouse, &self.room, self.saved.clone(), self.rig.shifts.clone(), events.clone())))
    }

    fn build(&self, engine: &Engine, plan: Plan) -> Result<Version> {
        self.shift.unless_stopped(engine.execute(plan))?;
        self.shift.unless_stopped(Ok(Version { project: engine.project(), states: engine.states() }))
    }
}

/// The machines that aren't the same in two versions, apart from what changes by itself. One that's only in one of them doesn't count.
fn drift(conn: &Connection, one: &Version, other: &Version, restless: &Restless) -> Vec<String> {
    let differs = |id: &String, was: &NodeState, now: &NodeState| {
        let tables = match (one.table(id), other.table(id)) {
            // Both are what's in the workshop.
            (Some(old), Some(new)) if old.sql == new.sql => false,
            (Some(old), Some(new)) => {
                let look = |table: &Relation| attack::digest(conn, &table.sql, &restless.columns(id));
                look(old).ok().zip(look(new).ok()).is_none_or(|(old, new)| restless.news(id, &old, &new).is_some())
            }
            (old, new) => old.is_some() != new.is_some(),
        };
        let mut checks = was.checks.iter().filter_map(|(id, was)| Some((was, now.checks.get(id)?)));
        tables
            || (was.status == Status::Error) != (now.status == Status::Error)
            || checks.any(|(was, now)| (was.status, was.failures) != (now.status, now.failures))
    };
    let both = one.states.iter().filter_map(|(id, was)| Some((id, was, other.state(id)?)));
    let known = |id: &str| one.project.node(id).is_some() && other.project.node(id).is_some();
    both.filter(|(id, was, now)| known(id) && differs(id, was, now)).map(|(id, ..)| id.clone()).collect()
}

/// What stands for each of these tables, without what changes by itself.
fn round(conn: &Connection, version: &Version, ids: &HashSet<String>, restless: &Restless) -> Round {
    let mut round = Round::default();
    for (id, table) in ids.iter().filter_map(|id| Some((id, version.table(id)?))) {
        let digest = attack::digest(conn, &table.sql, &restless.columns(id)).ok();
        round.looks.insert(id.clone(), Look { built: true, digest, ..Look::default() });
    }
    round
}

/// Queries for the columns that two versions of a table have in common. The second pair leaves out those that have another type now.
/// Nothing when there are none.
fn common(conn: &Connection, old: &Relation, new: &Relation) -> Result<[Option<[String; 2]>; 2]> {
    let (then, now) = (columns(conn, &old.sql)?, columns(conn, &new.sql)?);
    let query = |same_type: bool| {
        let pairs = now.iter().filter_map(|c| Some((c, then.iter().find(|old| old.name.eq_ignore_ascii_case(&c.name))?)));
        let names: Vec<[&str; 2]> =
            pairs.filter(|(new, old)| !same_type || new.kind == old.kind).map(|(new, old)| [&*old.name, &*new.name]).collect();
        let list = |which: usize| {
            let name = |names: &[&str; 2]| format!("{} AS {}", quote_ident(names[which]), quote_ident(names[1]));
            names.iter().map(name).collect::<Vec<_>>().join(", ")
        };
        (!names.is_empty()).then(|| [format!("(SELECT {} FROM {})", list(0), old.sql), format!("(SELECT {} FROM {})", list(1), new.sql)])
    };
    Ok([query(false), query(true)])
}

/// The SQL of a check in one version of the project, with the names that everything has in another one. Whatever is different after
/// that is because of the check itself.
fn renamed(sql: &str, from: &Project, to: &Project) -> String {
    let used_as = |node: &Node| match node.kind {
        // This is pasted into whatever reads it.
        Kind::Ephemeral => Some(format!("(\n{}\n)", node.compiled)),
        _ => node.relation.as_ref().map(|relation| relation.sql.clone()),
    };
    let names = from.nodes.iter().filter_map(|node| Some((used_as(node)?, used_as(to.node(&node.id)?)?)));
    let names: Vec<(String, String)> = names.filter(|(then, now)| then != now && sql.contains(then)).collect();
    let (mut rest, mut result) = (sql, String::new());
    // One that has another one in it starts first, or it's longer.
    let next = |rest: &str| {
        names.iter().filter_map(|name| Some((rest.find(&name.0)?, name))).min_by_key(|(at, name)| (*at, Reverse(name.0.len())))
    };
    while let Some((at, (then, now))) = next(rest) {
        result += &rest[..at];
        result += now;
        rest = &rest[at + then.len()..];
    }
    result + rest
}

/// What's different about the tables and views.
struct Goods {
    items: Vec<Item>,
    /// How many aren't different.
    same: u64,
    /// Where to find both versions.
    pairs: BTreeMap<String, Pair>,
    /// Why it's not clear whether some of them are different.
    unclear: Vec<String>,
}

/// Everything that says what's different between the two versions.
struct Sides<'a> {
    conn: &'a Connection,
    /// The files as they are now and those of the last run, with the names that everything has in the workshop.
    new: &'a Project,
    old: Option<&'a Project>,
    before: &'a Version,
    after: &'a Version,
    saved: &'a BTreeMap<String, NodeState>,
    restless: &'a Restless,
}

impl Sides<'_> {
    fn items(&self, built: &HashSet<String>) -> Goods {
        let start = Instant::now();
        let (mut items, mut same, mut pairs, mut unclear) = (Vec::new(), 0, BTreeMap::new(), Vec::new());
        for (node, _) in made(self.new) {
            let id = &node.id;
            let plain = |change| Cargo::new(id.clone(), node.name.clone(), node.kind, change);
            let rows = |version: &Version| version.state(id).and_then(|state| state.rows);
            let back = was_tried(self.saved, id);
            // What the last run never got to is new, also when the old files would have made it by now.
            let item = match (self.before.table(id).filter(|_| back), self.after.table(id)) {
                // Also something that only waits for a check that's new.
                (Some(_), None) => {
                    let why = self.after.state(id).and_then(|state| state.message.clone()).unwrap_or_default();
                    Some(Item { cargo: Cargo { before: rows(self.before), ..plain(Change::Changed) }, back: false, stuck: Some(why) })
                }
                _ if !built.contains(id) => None,
                (None, None) => continue,
                (None, Some(_)) => Some(Item { cargo: Cargo { after: rows(self.after), ..plain(Change::New) }, back, stuck: None }),
                (Some(old), Some(new)) => match self.compare(plain(Change::Changed), old, new, start.elapsed() < DETAILS) {
                    Ok(Some(cargo)) => {
                        let restless = self.restless.columns(id);
                        pairs.insert(id.clone(), Pair { old: old.clone(), new: new.clone(), restless });
                        Some(Item { cargo, back: false, stuck: None })
                    }
                    Ok(None) => None,
                    Err(why) => {
                        unclear.push(format!("{} can't be compared. {why:#}", node.name));
                        continue;
                    }
                },
            };
            match item {
                Some(item) => items.push(item),
                None => same += 1,
            }
        }
        for (id, state) in self.saved {
            let kind = self.old.and_then(|old| old.node(id)).map(|node| node.kind);
            // One that has no table of its own any more is gone as well. It may never have had one, if nobody knows what it was.
            let gone = self.new.node(id).is_none_or(|node| node.kind == Kind::Ephemeral && kind.is_some());
            let there =
                matches!(state.status, Status::Built | Status::Changed) && ["seed.", "model."].iter().any(|kind| id.starts_with(kind));
            if gone && there && kind != Some(Kind::Ephemeral) {
                let cargo = Cargo::new(id.clone(), name_of(id).into(), kind.unwrap_or(Kind::Table), Change::Gone);
                items.push(Item { cargo: Cargo { before: state.rows, ..cargo }, back: false, stuck: None });
            }
        }
        Goods { items, same, pairs, unclear }
    }

    /// What's different about tables and views apart from what's in them.
    fn moves(&self) -> Vec<String> {
        let (mut names, mut kinds) = (Vec::new(), Vec::new());
        for (node, now) in made(self.new).filter(|(node, _)| was_tried(self.saved, &node.id)) {
            let Some((old, then)) = self.old.and_then(|old| made(old).find(|(old, _)| old.id == node.id)) else { continue };
            if place(&then.schema, &then.name) != place(&now.schema, &now.name) {
                names.push(format!("{} ({}.{}, was {}.{})", node.name, now.schema, now.name, then.schema, then.name));
            }
            if old.kind != node.kind {
                kinds.push(format!("{} ({}, was {})", node.name, stored_as(node.kind), stored_as(old.kind)));
            }
        }
        let names = (!names.is_empty()).then(|| format!("These get another name in the database: {}.", some(&names)));
        let kinds = (!kinds.is_empty()).then(|| format!("These are stored in another way: {}.", some(&kinds)));
        names.into_iter().chain(kinds).collect()
    }

    /// Whether these are two versions of a check that look for the same, although a table or a model that's pasted in can be different.
    fn is_same(&self, old: &Check, new: &Check) -> bool {
        let sql = match (&old.sql, &new.sql) {
            (Ok(then), Ok(now)) => then == now || self.old.is_some_and(|old| renamed(then, old, self.new) == *now),
            (Err(then), Err(now)) => then == now,
            _ => false,
        };
        sql && old.blocking == new.blocking
    }

    /// What's different between two versions of a table. Nothing when nothing is.
    fn compare(&self, mut cargo: Cargo, old: &Relation, new: &Relation, in_time: bool) -> Result<Option<Cargo>> {
        let conn = self.conn;
        cargo.compare_columns(&columns(conn, &old.sql)?, &columns(conn, &new.sql)?, str::eq_ignore_ascii_case);
        let skip = self.restless.columns(&cargo.node);
        let [all, same_type] = common(conn, old, new)?;
        let news = if let Some([old, new]) = same_type {
            let (old, new) = (attack::digest(conn, &old, &skip)?, attack::digest(conn, &new, &skip)?);
            (cargo.before, cargo.after) = (Some(old.rows()), Some(new.rows()));
            self.restless.news(&cargo.node, &old, &new)
        } else {
            (cargo.before, cargo.after) = (Some(count(conn, &old.sql)?), Some(count(conn, &new.sql)?));
            None
        };
        if news.is_none() && cargo.added.is_empty() && cargo.gone.is_empty() && cargo.retyped.is_empty() {
            return Ok(None);
        }
        if cargo.before == cargo.after {
            cargo.values = news.into_iter().flatten().collect();
        }
        if let Some([old, new]) = all.filter(|_| in_time)
            && let Ok(Some((leaving, arriving))) = within_limit(conn, || attack::turnover(conn, &old, &new, &skip))
        {
            (cargo.leaving, cargo.arriving) = (Some(leaving), Some(arriving));
        }
        Ok(Some(cargo))
    }

    /// The checks that have something new to say, or that still say it's wrong. `there` is the old version of the project, looking
    /// at the new tables.
    fn lights(&self, there: Option<&Project>) -> Vec<Light> {
        let find = |project: Option<&'_ Project>, node: &str, check: &str| -> Option<Check> {
            project?.node(node)?.checks.iter().find(|c| c.id == check).cloned()
        };
        // How many bad rows a check from the last run would find now, apart from these values.
        let finds = |node: &str, check: &str, but: &[String]| {
            let mut sql = renamed(&find(there, node, check)?.sql.ok()?, there?, &self.after.project);
            if !but.is_empty() {
                let list = but.iter().map(|value| quote_text(value)).collect::<Vec<_>>().join(", ");
                let first = quote_ident(&columns(self.conn, &format!("({sql}\n)")).ok()?.first()?.name);
                sql = format!("SELECT * FROM ({sql}\n) AS b WHERE coalesce(CAST(b.{first} AS VARCHAR) NOT IN ({list}), TRUE)");
            }
            within_limit(self.conn, || failures(self.conn, &sql)).ok()
        };
        let is_bad = |state: &CheckState| state.stops || state.status == CheckStatus::Failed;
        let mut lights = Vec::new();
        for node in &self.new.nodes {
            let saved = self.saved.get(&node.id).map(|state| &state.checks);
            for check in &node.checks {
                let was = self.before.light(&node.id, &check.id).cloned();
                let now = self.after.light(&node.id, &check.id).cloned().unwrap_or_default();
                let last = saved.and_then(|checks| checks.get(&check.id));
                // With --select, the last run can also have left alone what someone had edited by then.
                let is_last =
                    |check: &Check| last.is_none_or(|last| last.fingerprint.is_empty() || last.fingerprint == check.fingerprint());
                let old = find(self.old, &node.id, &check.id).filter(is_last);
                let other = old.as_ref().map_or_else(|| !is_last(check), |old| !self.is_same(old, check));
                let allows = old.as_ref().map(|old| allows(old, check)).unwrap_or_default();
                // Without that version, only what it did shows whether it stopped anything.
                let stopped = last.is_some_and(|last| last.status == CheckStatus::Failed && last.stops);
                let softer = !check.blocking && old.as_ref().map_or(stopped, |old| old.blocking);
                let passes = now.status == CheckStatus::Passed;
                // dbt can still do this one, but Gremlin can't.
                let blind = now.status == CheckStatus::Error && !now.stops;
                let looked = passes || now.status == CheckStatus::Failed;
                let found = if other && looked && old.is_some() { finds(&node.id, &check.id, &allows) } else { None };
                let missed = found.filter(|found| softer || *found > now.failures.unwrap_or(0));
                let turn = match &was {
                    None => Turn::New,
                    Some(was) if now.stops && was.status == CheckStatus::Passed => Turn::Broken,
                    Some(was) if softer || missed.is_some() || (blind && is_bad(was)) => Turn::Weaker,
                    Some(was) if is_bad(&now) && was.status == CheckStatus::Passed => Turn::Broken,
                    Some(_) if is_bad(&now) => Turn::Still,
                    Some(was) if passes && is_bad(was) => Turn::Fixed,
                    Some(was) if passes && was.status != CheckStatus::Passed => Turn::Back,
                    Some(was) if other && (passes || (blind && was.status != CheckStatus::Error)) => Turn::Changed,
                    Some(_) => continue,
                };
                let looked_before = was.as_ref().is_some_and(|was| was.status != CheckStatus::Error);
                // Gremlin 0.1.0 didn't write down which version of a check it was. So then it can be another one that found something.
                let unknown = old.is_none() && last.is_some_and(|last| last.fingerprint.is_empty()) && turn == Turn::Fixed;
                let differs = other && turn != Turn::Weaker && looked_before;
                // One that still finds something can also have found more before.
                let unsure = (differs || unknown) && (blind || (found.is_none() && (passes || turn == Turn::Still)));
                let passed = last.is_some_and(|state| state.status == CheckStatus::Passed);
                let elsewhere = passed && is_bad(&now) && matches!(turn, Turn::Still | Turn::Weaker) && was.as_ref().is_some_and(is_bad);
                let (name, node, check) = (check.title(&node.name), node.id.clone(), check.id.clone());
                lights.push(Light { node, check, name, turn, was, now: Some(now), missed, allows, elsewhere, unsure });
            }
            let columns = self.after.table(&node.id).and_then(|table| columns(self.conn, &table.sql).ok());
            let gone = saved.into_iter().flat_map(|checks| checks.keys()).filter(|id| !node.checks.iter().any(|check| check.id == **id));
            for id in gone {
                let was = self.before.light(&node.id, id).cloned();
                let old = find(self.old, &node.id, id);
                // It went with the column that it's about.
                let column = old.as_ref().and_then(|old| old.column.as_ref()).zip(columns.as_ref());
                let moot = column.is_some_and(|(column, columns)| !columns.iter().any(|c| c.name.eq_ignore_ascii_case(column)));
                if !moot || was.as_ref().is_some_and(is_bad) {
                    let name = old.map_or_else(|| name_of(id).into(), |old| old.title(&node.name));
                    let missed = finds(&node.id, id, &[]);
                    lights.push(Light { missed, ..Light::gone(&node.id, id, name, was) });
                }
            }
        }
        // Without its table there's nothing left to check. Only a check that found something is missed then.
        for (node, state) in self.saved.iter().filter(|(id, _)| self.new.node(id).is_none()) {
            for id in state.checks.keys() {
                let was = self.before.light(node, id).filter(|state| is_bad(state)).cloned();
                if was.is_some() {
                    let name = find(self.old, node, id).map_or_else(|| name_of(id).into(), |old| old.title(name_of(node)));
                    lights.push(Light::gone(node, id, name, was));
                }
            }
        }
        lights
    }

    fn faults(&self) -> Vec<Fault> {
        let faults = self.new.nodes.iter().filter_map(|node| {
            let state = self.after.state(&node.id).filter(|state| state.status == Status::Error)?;
            let worked = |state: &NodeState| matches!(state.status, Status::Built | Status::Changed);
            let was = self.before.state(&node.id);
            let failed = was.is_some_and(|was| was.status == Status::Error);
            Some(Fault {
                node: node.id.clone(),
                name: node.name.clone(),
                message: state.message.clone().unwrap_or_default(),
                new: was.is_none_or(worked),
                waited: was.is_some_and(|was| !worked(was)) && !failed,
                elsewhere: failed && self.saved.get(&node.id).is_some_and(worked),
            })
        });
        faults.collect()
    }

    fn outlets(&self, items: &[Item]) -> Vec<Outlet> {
        let status = |version: &Version, id: &str| version.state(id).map(|state| state.status);
        let outlets = self.new.nodes.iter().filter(|node| node.kind == Kind::Exposure).filter_map(|node| {
            let other = |id: &String| items.iter().any(|item| item.cargo.node == *id);
            let news = match (status(self.before, &node.id), status(self.after, &node.id)) {
                (Some(Status::Built), Some(Status::Skipped)) => News::Stuck,
                (_, Some(Status::Skipped)) => return None,
                (Some(Status::Skipped), Some(Status::Built)) => News::Back,
                _ if node.parents.iter().any(other) => News::Other,
                _ => return None,
            };
            Some(Outlet { node: node.id.clone(), name: node.name.clone(), news })
        });
        outlets.collect()
    }

    /// Every check in the project, also those that have nothing to do with the change.
    fn tally(&self) -> Tally {
        let mut tally = Tally::default();
        for check in self.new.nodes.iter().flat_map(|node| node.checks.iter().map(|check| self.after.light(&node.id, &check.id))) {
            match check {
                Some(CheckState { status: CheckStatus::Passed, .. }) => tally.passed += 1,
                Some(CheckState { stops: true, .. }) => tally.failed += 1,
                Some(CheckState { status: CheckStatus::Failed, .. }) => tally.warned += 1,
                _ => tally.open += 1,
            }
        }
        tally
    }

    /// The tables with a history. Those don't show everything that the change does to them, whether they were edited themselves or
    /// something before them.
    fn lasting(&self, built: &HashSet<String>, wish: &Wish, items: &[Item]) -> Vec<String> {
        let is_other = |node: &Node| {
            let edited = self.saved.get(&node.id).is_none_or(|state| state.fingerprint != node.fingerprint);
            edited || items.iter().any(|item| item.cargo.node == node.id)
        };
        let lasting = self.new.nodes.iter().enumerate().filter(|(i, node)| {
            let goes_on = node.kind == Kind::Incremental && built.contains(&node.id) && !from_scratch(node, wish.full_refresh);
            let old = || node.relation.as_ref().and_then(|relation| table_type(self.conn, relation).ok()?);
            let kept = goes_on && self.after.table(&node.id).is_some() && old().as_deref() == Some("BASE TABLE");
            kept && (is_other(node) || self.new.before(&[*i]).into_iter().any(|i| is_other(&self.new.nodes[i])))
        });
        lasting.map(|(_, node)| node.name.clone()).collect()
    }

    /// Why the next run may still do something else.
    fn remarks(&self, built: &HashSet<String>, lasting: &[String]) -> Vec<String> {
        let mut remarks = Vec::new();
        let there = |node: &Node| built.contains(&node.id);
        // Without ref(), a query still gets what the last run made, and nobody knows that it has to be built again. Only a view looks
        // in its own database first.
        let own: BTreeMap<Place, &str> =
            made(&self.after.project).filter(|(node, _)| there(node)).map(|(node, r)| (place(&r.schema, &r.name), &*node.name)).collect();
        let places: BTreeSet<Place> = own.keys().cloned().collect();
        let mut blind = |name: &str, sql: &[&String]| {
            let read: BTreeSet<Place> = sql.iter().flat_map(|sql| reads_past_ref(self.conn, sql, WORKSHOP, &places)).collect();
            let names: Vec<&str> = read.iter().map(|place| own[place]).filter(|other| *other != name).collect();
            if !names.is_empty() {
                let what = names.join(", ");
                remarks.push(format!("{name} reads {what} without ref(), so I can't tell what this change does to it."));
            }
        };
        for node in &self.after.project.nodes {
            if node.kind != Kind::View || !there(node) {
                let later = node.compiled_next.iter().filter_map(|sql| sql.as_ref().ok());
                blind(&node.name, &iter::once(&node.compiled).chain(later).collect::<Vec<_>>());
            }
            for (check, sql) in node.checks.iter().filter_map(|check| Some((check, check.sql.as_ref().ok()?))) {
                blind(&check.title(&node.name), &[sql]);
            }
        }
        if !lasting.is_empty() {
            let (keep, they) =
                if lasting.len() == 1 { ("keeps the rows it has", "it starts") } else { ("keep the rows they have", "they start") };
            remarks.push(format!("{} {keep}, so only new rows are different. With a full refresh, {they} over.", lasting.join(", ")));
        }
        let known = |notice: &&String| self.old.is_some_and(|old| old.notices.contains(notice));
        remarks.extend(self.new.notices.iter().filter(|notice| self.old.is_some() && !known(notice)).cloned());
        remarks
    }
}

/// What a check allows now and didn't before, if that's all that's different about its list.
fn allows(old: &Check, new: &Check) -> Vec<String> {
    match (&old.rule, &new.rule) {
        (Some(Rule::Known(old)), Some(Rule::Known(new))) if old.iter().all(|value| new.contains(value)) => {
            new.iter().filter(|value| !old.contains(value)).cloned().collect()
        }
        _ => Vec::new(),
    }
}

/// `is_same` says whether nothing at all is different about the tables and whatever uses them.
fn verdict(was_red: bool, is_same: bool, faults: &[Fault], lights: &[Light]) -> Verdict {
    let red = !faults.is_empty() || lights.iter().any(Light::fails);
    let broken = faults.iter().any(|fault| fault.new) || lights.iter().any(|light| light.turn == Turn::Broken && light.fails());
    let weaker = lights.iter().any(|light| matches!(light.turn, Turn::Weaker | Turn::Gone));
    match () {
        () if broken => Verdict::Broken,
        () if red => Verdict::Red,
        () if weaker => Verdict::Weaker,
        () if was_red => Verdict::Fixed,
        () if is_same && lights.iter().all(|light| light.turn == Turn::Still) => Verdict::Same,
        () => Verdict::Fine,
    }
}

/// How a machine keeps what it makes.
fn stored_as(kind: Kind) -> &'static str {
    match kind {
        Kind::View => "a view",
        Kind::Incremental => "an incremental table",
        _ => "a table",
    }
}

impl Light {
    /// For a check that isn't there any more.
    fn gone(node: &str, check: &str, name: String, was: Option<CheckState>) -> Self {
        let (node, check, turn, allows) = (node.into(), check.into(), Turn::Gone, Vec::new());
        Self { node, check, name, turn, was, now: None, missed: None, allows, elsewhere: false, unsure: false }
    }

    /// Whether this keeps what follows from being built.
    pub fn fails(&self) -> bool {
        self.now.as_ref().is_some_and(|now| now.stops)
    }

    /// Whether it couldn't look before, because something in front of it was wrong or because only dbt could do it.
    pub fn waited(&self) -> bool {
        self.was.as_ref().is_some_and(|was| match was.status {
            CheckStatus::Waiting | CheckStatus::Running => true,
            CheckStatus::Error => !was.stops,
            _ => false,
        })
    }

    /// Whether the old version of this check finds more than what's left of it.
    pub fn overlooks(&self) -> bool {
        self.missed.unwrap_or(0) > self.now.as_ref().and_then(|now| now.failures).unwrap_or(0)
    }
}

/// The verdict for people, and what they'd better look at before they believe it. `is_mixed` says whether other raw data can also be why
/// something is different.
fn in_words(state: &State, is_mixed: bool) -> Vec<String> {
    let lights = |fits: &dyn Fn(&Light) -> bool, what: &dyn Fn(&Light) -> String| -> Vec<String> {
        state.lights.iter().filter(|light| fits(light)).map(what).collect()
    };
    let unbuilt = |new: bool| state.faults.iter().filter(move |fault| fault.new == new);
    let first = match state.verdict {
        None => return Vec::new(),
        Some(Verdict::Same) => "This changes nothing. Every table and every check stays the same.".into(),
        Some(Verdict::Fixed) if is_mixed => "Nothing fails any more.".into(),
        Some(Verdict::Fixed) => "This fixes it. Nothing fails any more.".into(),
        Some(Verdict::Fine) => "Nothing fails, just like before.".into(),
        Some(Verdict::Weaker) => {
            let is_weaker = |light: &Light| matches!(light.turn, Turn::Weaker | Turn::Gone);
            let what = lights(&is_weaker, &|light| match &light.now {
                None => format!("{} is gone", light.name),
                Some(now) if now.status == CheckStatus::Error => format!("I can't do {} any more", light.name),
                Some(_) if light.overlooks() => format!("{} looks for less than before", light.name),
                Some(now) if now.status == CheckStatus::Failed => format!("{} only warns now", light.name),
                Some(_) => format!("{} would only warn", light.name),
            });
            let warns = |light: &Light| is_weaker(light) && light.now.as_ref().is_some_and(|now| now.status == CheckStatus::Failed);
            let so = match () {
                () if state.lights.iter().any(Light::overlooks) => "What was wrong is still there, but nobody hears about it any more.",
                () if state.lights.iter().any(warns) => "What was wrong is still there, but it doesn't stop anything any more.",
                () => "So less is checked than before.",
            };
            format!("Nothing fails, but {}. {so}", some(&what))
        }
        Some(Verdict::Red) => {
            let still = |still: bool| if still { "still " } else { "" };
            let fault = |fault: &Fault| format!("{} {}can't be built", fault.name, still(!fault.elsewhere && !fault.waited));
            let mut what: Vec<String> = unbuilt(false).map(fault).collect();
            what.extend(lights(&Light::fails, &|light| match light.turn {
                Turn::New => format!("the new check {} fails", light.name),
                _ => format!("{} {}fails", light.name, still(!light.elsewhere && !light.waited())),
            }));
            let mut others = state.faults.iter().map(|fault| fault.elsewhere);
            let elsewhere =
                others.all(|elsewhere| elsewhere) && state.lights.iter().filter(|light| light.fails()).all(|light| light.elsewhere);
            let fixed = lights(&|light| light.turn == Turn::Fixed, &|light| light.name.clone());
            let (what, are) = (some(&what), if fixed.len() == 1 { "is" } else { "are" });
            match () {
                () if elsewhere => format!("This isn't because of your change, but something else is wrong now: {what}."),
                () if fixed.is_empty() => format!("This isn't it yet: {what}."),
                () if is_mixed => format!("{} {are} fixed, but {what}.", some(&fixed)),
                () => format!("This fixes {}, but {what}.", some(&fixed)),
            }
        }
        Some(Verdict::Broken) => {
            let mut what: Vec<String> = unbuilt(true).map(|fault| format!("{} can't be built", fault.name)).collect();
            what.extend(lights(&|light| light.turn == Turn::Broken && light.fails(), &|light| format!("{} fails", light.name)));
            let what = some(&what);
            if is_mixed {
                format!("Something is wrong that wasn't in the last run: {what}.")
            } else {
                format!("This breaks something: {what}.")
            }
        }
    };
    let fewer = state.items.iter().filter(|item| item.stuck.is_none()).filter_map(|item| {
        let less = item.cargo.before?.checked_sub(item.cargo.after?).filter(|less| *less > 0)?;
        Some(format!("{} ({less})", item.cargo.name))
    });
    let fewer: Vec<String> = fewer.collect();
    let warning =
        (!fewer.is_empty()).then(|| format!("These have fewer rows than before: {}. Make sure that nobody misses them.", some(&fewer)));
    let wider = state.lights.iter().filter(|light| !light.allows.is_empty());
    let wider = wider.map(|light| format!("{} also allows {} now. Make sure that's right.", light.name, some(&light.allows)));
    let unsure = lights(&|light| light.unsure, &|light| light.name.clone());
    let unsure = (!unsure.is_empty()).then(|| {
        let (finds, that) = if unsure.len() == 1 { ("finds", "it does") } else { ("find", "they do") };
        format!("I can't tell whether {} still {finds} as much as before. Make sure that {that}.", some(&unsure))
    });
    iter::once(first).chain(wider).chain(unsure).chain(warning).collect()
}

/// The first few of these.
fn some(list: &[String]) -> String {
    let more = if list.len() > 3 { format!(" and {} more", list.len() - 3) } else { String::new() };
    list[..list.len().min(3)].join(", ") + &more
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_idea_only_goes_with_the_files_that_it_was_made_for() {
        let dir = tempfile::tempdir().unwrap();
        let (root, model) = (dir.path().join("project"), dir.path().join("project/models/m.sql"));
        std::fs::create_dir_all(root.join("models")).unwrap();
        std::fs::write(root.join("dbt_project.yml"), "name: p\nprofile: p\n").unwrap();
        std::fs::write(&model, "select 1\n").unwrap();
        let patch = Patch { file: "models/more.sql".into(), at: 0, text: "select 2\n".into(), was: None };
        let draft = Draft { idea: "a1".into(), others: others(&root, &patch.file).unwrap(), patch };
        std::fs::write(&model, "select 3\n").unwrap();
        assert_eq!(draft.put(&root).unwrap_err().to_string(), "Some files changed in the meantime.");
        assert!(!root.join("models/more.sql").exists());
        std::fs::write(&model, "select 1\n").unwrap();
        draft.put(&root).unwrap();
        assert_eq!(std::fs::read_to_string(root.join("models/more.sql")).unwrap(), "select 2\n");
    }
}
