//! A release of a pipeline of someone's own code: its steps run on a copy of production, and what comes out goes there.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::BufRead,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use ::postgres::Client;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::{
    After, Cargo, Cast, Change, DETAILS, Line, NO_TARGETS, Pad, Release, Room, Stage, State, Wish, commit_of, files, files::Bench,
    findings, new_id, now, shell_word, some,
};
use crate::{
    attack::{self, postgres::digest},
    blueprint::{self, Blueprint, Count, Guarded, HASHES, Item, Leaning, Link, Print, Right, Routine, Table, View, make_all, plainly},
    files::{Library, is_code},
    floor::{RaidRequest, Shift, Status},
    jinja::quote_ident,
    pipeline::{self, Pipeline, Settings, Traces, table_id},
    postgres::{self, Address, Habits, Name, Own, refused},
    production::{
        self, Entry, UNTOUCHED, What,
        postgres::{Goal, Load, Seen, Source, Swap, change, journal, place, record, trusted, undo, undo_in},
        standing,
    },
    project::{Kind, Node, Output, Project},
    runner::{Memory, Runner, Stage as Floor, base_name},
    warehouse::{Column, Rows, lock},
};

/// What Gremlin remembers about a release in the project's own folder.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Local {
    entry: Entry,
    /// The server and the database that it went to.
    place: String,
    /// The files that the steps write themselves.
    written: BTreeSet<String>,
    memory: Memory,
}

const LOCAL: &str = "release.json";

impl Local {
    fn read(folder: &Path) -> Result<Self> {
        Ok(serde_json::from_slice(&fs::read(folder.join(LOCAL))?)?)
    }
}

/// The databases of one rehearsal. They're gone when this is.
struct Places {
    word: String,
    all: Vec<Arc<Own>>,
}

impl Drop for Places {
    fn drop(&mut self) {
        for own in &self.all {
            // The next rehearsal tries it again.
            let _ = own.discard(&self.word);
        }
    }
}

/// What a release of someone's own code needs, besides what every release has.
pub(super) struct Rehearsal {
    pub runner: Arc<Runner>,
    pipeline: Pipeline,
    own: Arc<Own>,
    target: Address,
    bench: Mutex<Bench>,
    /// The files of this version, and what stands for them.
    code: OnceLock<(BTreeSet<PathBuf>, String)>,
    plan: OnceLock<Plan>,
    // The last one, because everything else has to let go first.
    _places: Places,
}

/// What has to happen in production.
struct Plan {
    load: Load,
    was: BTreeMap<Name, Option<Seen>>,
    calls: BTreeMap<String, Option<Routine>>,
    exact: bool,
    makes: Vec<String>,
}

/// Why a rehearsal has to start over: the steps need these as well.
#[derive(Default)]
struct Extra {
    /// Tables with their rows.
    filled: BTreeSet<Name>,
    /// Views that looked like someone else's.
    views: BTreeSet<Name>,
}

/// The version of the project that's being released, and where it goes.
struct Order {
    target: Address,
    /// The folder with the code of this version.
    from: PathBuf,
    code: BTreeSet<PathBuf>,
    /// Code that the project has now, but that this version doesn't have.
    unreleased: BTreeSet<PathBuf>,
    /// The deploy that this version is from.
    earlier: Option<Entry>,
    memory: Memory,
    git_commit: Option<String>,
}

/// Everything there is in production, as it was at one moment.
struct There {
    all: Blueprint,
    prints: BTreeMap<Name, Print>,
    shows: BTreeMap<Name, BTreeSet<Name>>,
    needs: BTreeMap<String, BTreeSet<String>>,
    entries: Vec<Entry>,
    habits: Habits,
    version: i32,
    login: String,
}

fn version_of(client: &mut Client) -> Result<i32> {
    Ok(client.query_one("SELECT current_setting('server_version_num')::int", &[]).map_err(refused)?.get(0))
}

/// Finds a target by its name, and says which ones there are when that doesn't work.
fn pick(pipeline: &Pipeline, settings: &Settings, target: &str) -> Result<Address> {
    if let Some((_, slot)) = pipeline.targets.iter().find(|(name, _)| name == target) {
        return slot.address(settings);
    }
    if pipeline.targets.is_empty() {
        bail!(NO_TARGETS);
    }
    let names: Vec<&str> = pipeline.targets.iter().map(|(name, _)| name.as_str()).collect();
    bail!("gremlin.yml has no target called '{target}'. It has: {}.", names.join(", "))
}

fn read_pipeline(folder: &Path, settings: &Settings) -> Result<Pipeline> {
    if !folder.join(pipeline::FILE).is_file() {
        bail!("Gremlin can't deploy a dbt project on Postgres yet. \"gremlin run\" and the world do work.");
    }
    Pipeline::load(folder, settings, &mut Library::new(folder))
}

pub(super) fn targets(root: &Path) -> Result<Vec<Output>> {
    if !root.join(pipeline::FILE).is_file() {
        return Project::outputs(root);
    }
    let settings = Settings::read(root);
    let pipeline = read_pipeline(root, &settings)?;
    let outputs = pipeline.targets.iter().map(|(name, slot)| {
        let (file, problem) = match slot.address(&settings) {
            Ok(address) => (Some(place(&address)), None),
            Err(why) => (None, Some(format!("{why:#}"))),
        };
        // Nobody releases something by accident, so none of them is the usual one.
        Output { name: name.clone(), usual: false, file, problem }
    });
    Ok(outputs.collect())
}

/// A project that has releases, and all of those in the same database.
struct Known {
    project: String,
    target: Address,
    entries: Vec<Entry>,
}

/// The project that was last released to this target from here, and everything production knows about that. The files on
/// disk may be in the middle of an edit, so those only count when there's no release yet.
fn known(root: &Path, target: &str) -> Result<Known> {
    let (settings, releases) = (Settings::read(root), root.join(".gremlin/releases"));
    let folders = fs::read_dir(&releases).into_iter().flatten().flatten().map(|entry| entry.path());
    let mut locals: Vec<(Local, PathBuf)> = folders.filter_map(|folder| Some((Local::read(&folder).ok()?, folder))).collect();
    locals.retain(|(local, folder)| local.entry.target == target && folder.join("project").is_dir());
    locals.sort_by_key(|(local, _)| std::cmp::Reverse((local.entry.released_at, local.entry.number)));
    let mut trouble = None;
    let mut seen: BTreeMap<String, Vec<Entry>> = BTreeMap::new();
    for (local, folder) in &locals {
        let found =
            read_pipeline(&folder.join("project"), &settings).and_then(|pipeline| pick(&pipeline, &settings, target)).and_then(|address| {
                let key = place(&address);
                if !seen.contains_key(&key) {
                    seen.insert(key.clone(), journal(&mut address.connect(None)?)?);
                }
                Ok((address, seen[&key].clone()))
            });
        match found {
            Ok((target, entries)) if entries.iter().any(|entry| entry.id == local.entry.id) => {
                return Ok(Known { project: local.entry.project.clone(), target, entries });
            }
            Ok(_) => {}
            Err(why) => drop(trouble.get_or_insert(why)),
        }
    }
    // Someone who never released anything from here can still look at what's live.
    let here = read_pipeline(root, &settings).and_then(|pipeline| {
        let address = pick(&pipeline, &settings, target)?;
        let entries = journal(&mut address.connect(None)?)?;
        Ok(Known { project: pipeline.name, target: address, entries })
    });
    here.map_err(|why| trouble.unwrap_or(why))
}

impl Order {
    /// The files as they are now.
    fn new(root: &Path, wish: &Wish) -> Result<Self> {
        let settings = Settings::read(root);
        let target = pick(&read_pipeline(root, &settings)?, &settings, &wish.target)?;
        let memory = Runner::remembered(root);
        let mut written = memory.files.written();
        // Another computer can have learned more about that than this one.
        written.extend(last_local(root, &wish.target, |_| true).map(|local| local.written).unwrap_or_default());
        let code = files::code(root, &written)?;
        let git_commit = commit_of(root, root, &code.iter().cloned().collect::<Vec<_>>(), &|path| code.contains(Path::new(path)));
        Ok(Self { target, from: root.into(), code, unreleased: BTreeSet::new(), earlier: None, memory, git_commit })
    }

    /// The version with this number again. Without a number, it's the one that's live.
    fn again(root: &Path, wish: &Wish) -> Result<Self> {
        let Known { project, target, entries } = known(root, &wish.target)?;
        let live = standing(&entries, &project, &wish.target).last().copied();
        let entry = match wish.from {
            None => live.with_context(|| {
                format!(
                    "Nothing was released to {} from here yet. Start with \"gremlin deploy --target {}\".",
                    wish.target,
                    shell_word(&wish.target)
                )
            })?,
            Some(number) => entries
                .iter()
                .find(|e| e.number == number && e.project == project && e.target == wish.target && e.what != What::Undo)
                .with_context(|| format!("There is no release {number} of {project} in {}.", wish.target))?,
        };
        let deploy = entries.iter().find(|other| other.number == entry.version).unwrap_or(entry).clone();
        let folder = production::folder_of(&root.join(".gremlin/releases"), &deploy)?;
        let from = folder.join("project");
        if !from.is_dir() {
            bail!("{}", production::made_elsewhere(&deploy));
        }
        let code = files::kept(&from);
        if deploy.files_hash != Some(files::hash(&from, &code)?) {
            // Someone confirmed that version, and not what became of it.
            bail!(
                "Something changed the files in {} after release {}, so that's not the version that went out then. Deploy the project again.",
                folder.display(),
                deploy.number
            );
        }
        let local = Local::read(&folder)?;
        // Nobody looks at a refresh before it goes out, so it can only do the same again.
        if wish.from.is_none() && local.place != place(&target) {
            bail!(
                "This would now go to {} instead of {}, because a setting is different than in release {}. \
                 Deploy the project again, so you can see what that does.",
                place(&target),
                local.place,
                deploy.number
            );
        }
        let mut memory = last_local(root, &wish.target, |_| true).map_or_else(|| local.memory.clone(), |last| last.memory);
        // What the steps make once is written down with the version that did it.
        for (step, trace) in local.memory.traces {
            memory.traces.entry(step).or_insert(trace);
        }
        let mut unreleased = files::code(root, &local.written)?;
        unreleased.retain(|file| !code.contains(file));
        let git_commit = deploy.git_commit.clone();
        Ok(Self { target, from, code, unreleased, earlier: Some(deploy), memory, git_commit })
    }
}

/// What's known here about the last release to a target, among those that count.
fn last_local(root: &Path, target: &str, counts: impl Fn(&Entry) -> bool) -> Option<Local> {
    let folders = fs::read_dir(root.join(".gremlin/releases")).ok()?.flatten().map(|entry| entry.path());
    let locals =
        folders.filter_map(|folder| Local::read(&folder).ok()).filter(|local| local.entry.target == target && counts(&local.entry));
    locals.max_by_key(|local| (local.entry.released_at, local.entry.number))
}

/// Builds the release and finds out what it would change.
pub(super) fn prepare(pad: &Pad, shift: &Arc<Shift>, wish: &Wish, what: What) -> Result<Stage> {
    let order = if what == What::Deploy && wish.from.is_none() { Order::new(&pad.root, wish)? } else { Order::again(&pad.root, wish)? };
    let mut extra = Extra::default();
    for _ in 0..8 {
        match attempt(pad, shift, wish, what, &order, &extra)? {
            Ok(stage) => return Ok(stage),
            Err(more) => {
                let had = (extra.filled.len(), extra.views.len());
                extra.filled.extend(more.filled);
                extra.views.extend(more.views);
                if had == (extra.filled.len(), extra.views.len()) {
                    break;
                }
                pad.clear();
            }
        }
    }
    bail!("The steps look at something else in production every time, so Gremlin can't tell what they need")
}

/// Names that a pipeline has something to do with, going by its own words.
struct Words<'a> {
    pipeline: &'a Pipeline,
    checks: Vec<String>,
    known: BTreeSet<Name>,
}

impl Words<'_> {
    fn has(&self, name: &Name) -> bool {
        self.known.contains(name)
            || self.pipeline.steps.iter().any(|step| step.mentions(name))
            || self.checks.iter().any(|sql| sql.contains(&name.name))
    }
}

fn attempt(pad: &Pad, shift: &Arc<Shift>, wish: &Wish, what: What, order: &Order, extra: &Extra) -> Result<Result<Stage, Extra>> {
    let room = Room::new(&pad.root)?;
    let settings = Settings::read(&pad.root);
    let bench = Bench::new(&pad.root, &order.from, &order.code, &order.unreleased, &room.path)?;
    let mut pipeline = read_pipeline(&bench.folder, &settings)?;
    pipeline.compare(&bench.folder, &order.memory.traces, &order.memory.files);
    let server = pipeline.server(&settings)?;
    let base = base_name(&pad.root, &pipeline.name);
    let rooms = pad.root.join(".gremlin/rehearsals");
    let living = |rest: &str| {
        fs::read_dir(&rooms)
            .into_iter()
            .flatten()
            .flatten()
            .any(|room| rest.starts_with(&room.file_name().to_string_lossy()[..8.min(room.file_name().len())]))
    };
    // From a rehearsal that ended badly.
    Own::tidy(&server, &format!("{base}_r"), living)?;
    let database = |kind: &str| Arc::new(Own::new(server.clone(), &format!("{base}_r{}{kind}", &room.id[..8])));
    let (own, draft, blank) = (database(""), database("_draft"), database("_blank"));
    let places = Places { word: room.id.clone(), all: vec![own.clone(), draft.clone(), blank.clone()] };

    // Everything that's read from production is from the same moment.
    let target = &order.target;
    let mut real = target.connect(None).with_context(|| format!("Can't get into {}, where {} is", place(target), wish.target))?;
    shift.on_stop(vec![postgres::halt(target, std::slice::from_ref(&real))]);
    let mut out =
        real.build_transaction().read_only(true).isolation_level(::postgres::IsolationLevel::RepeatableRead).start().map_err(refused)?;
    let habits = Habits::of(&mut out)?;
    out.batch_execute(blueprint::PLAIN).map_err(refused)?;
    let row = "SELECT current_setting('server_version_num')::int, current_user::text, pg_is_in_recovery()";
    let row = out.query_one(row, &[]).map_err(refused)?;
    let (version, login, replica): (i32, String, bool) = (row.get(0), row.get(1), row.get(2));
    if version < postgres::OLDEST {
        bail!("The Postgres at {} is version {}. Gremlin needs 15 or newer.", place(target), version / 10_000);
    }
    if replica {
        bail!("{} is a replica that follows another server, so nobody can write there. Name the server that it follows.", place(target));
    }
    let entries = journal(&mut out)?;
    let live = standing(&entries, &pipeline.name, &wish.target).last().map(|entry| (*entry).clone());
    if what == What::Refresh && live.as_ref().map(|live| live.version) != order.earlier.as_ref().map(|deploy| deploy.number) {
        bail!("Something else was released or undone just now, so this isn't about the version that's live any more. Try again.");
    }
    let mut there = There {
        all: Blueprint::read(&mut out)?,
        prints: BTreeMap::new(),
        shows: blueprint::shows(&mut out)?,
        needs: blueprint::needs(&mut out)?,
        entries,
        habits,
        version,
        login,
    };
    let was_made: BTreeSet<Name> = match &live {
        Some(live) => record(&mut out, live)?.into_iter().flat_map(|record| record.makes).map(|name| Name::read(&name)).collect(),
        None => BTreeSet::new(),
    };

    // Which of it belongs to this pipeline, or is something that it looks at.
    let traces = || order.memory.traces.values();
    let made: BTreeSet<Name> = traces().flat_map(|trace| &trace.writes).cloned().chain(was_made).collect();
    let known: BTreeSet<Name> = traces().flat_map(|trace| &trace.reads).chain(&made).cloned().collect();
    let words = Words { pipeline: &pipeline, checks: pipeline.queries(), known };
    let mut views: BTreeSet<Name> = there.all.views.keys().filter(|name| words.has(name) || extra.views.contains(name)).cloned().collect();
    loop {
        let more = views.iter().filter_map(|view| there.shows.get(view)).flatten();
        let more: Vec<Name> = more.filter(|name| there.all.views.contains_key(*name) && !views.contains(*name)).cloned().collect();
        if more.is_empty() {
            break;
        }
        views.extend(more);
    }
    let shown: BTreeSet<&Name> = views.iter().filter_map(|view| there.shows.get(view)).flatten().collect();
    let wanted = |name: &&Name| words.has(name) || shown.contains(name) || extra.filled.contains(*name);
    let mut filled: BTreeSet<Name> = there.all.tables.keys().filter(wanted).cloned().collect();
    // Rows only fit when what they link to is there.
    let mut ahead: Vec<Name> = if wish.full_refresh { Vec::new() } else { filled.iter().cloned().collect() };
    while let Some(name) = ahead.pop() {
        for link in there.all.tables.get(&name).iter().flat_map(|table| &table.links) {
            if there.all.tables.contains_key(&link.to) && filled.insert(link.to.clone()) {
                ahead.push(link.to.clone());
            }
        }
    }

    let mut notes = Vec::new();
    if !draft.make_like(&room.id, &there.habits)? {
        notes.push(format!(
            "The server in {} can't sort and compare text the way {} does, so an order can be different there.",
            pipeline.build_on, wish.target
        ));
    }
    // One with everything that production has, but without any rows. It shows how this server writes it all down, and it's
    // where the release is tried out later.
    let mut trial = draft.connect()?;
    let in_words = |left: Vec<(Item, anyhow::Error)>| left.into_iter().map(|(item, why)| (item.about, format!("{why:#}")));
    let mut missing: Vec<(String, String)> = in_words(plainly(&mut trial, false, |t| there.all.make(t, |_| Ok(())))?).collect();
    let before = plainly(&mut trial, true, |t| Blueprint::read(t))?;

    let once: Vec<&pipeline::Step> = pipeline.steps.iter().filter(|step| step.once).collect();
    // What the steps did in the last release from here that nobody took back.
    let stands = standing(&there.entries, &pipeline.name, &wish.target);
    let sent = last_local(&pad.root, &wish.target, |entry| stands.iter().any(|other| other.id == entry.id));
    let sent = sent.map(|local| local.memory.traces).unwrap_or_default();
    let is_known = |step: &&&pipeline::Step| {
        let done = |traces: &Traces| traces.get(&step.name).is_some_and(|trace| trace.is_done(step));
        // When it made no tables, nothing here says whether production has what it did make. Only a release can tell.
        let shows = order.memory.traces.get(&step.name).is_some_and(|trace| !trace.writes.is_empty());
        done(&order.memory.traces) && (shows || done(&sent))
    };
    let mut done: BTreeMap<String, BTreeSet<Name>> =
        once.iter().filter(is_known).map(|step| (step.name.clone(), order.memory.traces[&step.name].writes.clone())).collect();
    let unknown = done.len() < once.len();
    let absent = |done: &BTreeMap<String, BTreeSet<Name>>| done.values().flatten().any(|name| !there.all.has(name));
    let stage = |own: &Arc<Own>, done: BTreeMap<String, BTreeSet<Name>>| Floor {
        root: bench.folder.clone(),
        folder: room.path.clone(),
        own: own.clone(),
        word: room.id.clone(),
        memory: Memory { done, ..order.memory.clone() },
    };
    let mut made_once = None;
    if !once.is_empty() && !wish.full_refresh && (unknown || absent(&done)) {
        // Production has to have what these make, and nobody runs them there. So they run in an empty database.
        blank.make_like(&room.id, &there.habits)?;
        let runner = Runner::for_release(stage(&blank, BTreeMap::new()), pad.shifts.clone(), quiet())?;
        shift.unless_stopped(runner.execute(runner.plan_in(shift.clone(), true)?))?;
        if let Some(why) = runner.states().values().find(|state| state.status == Status::Error).and_then(|state| state.message.clone()) {
            pad.tell(|state| state.problems = vec![format!("A step that only runs once didn't get to the end. {why}")]);
            return Ok(Ok(Stage::Blocked));
        }
        let traces = runner.memory().traces;
        done = once.iter().map(|step| (step.name.clone(), traces.get(&step.name).map(|t| t.writes.clone()).unwrap_or_default())).collect();
        made_once = Some(blank.with(|client| plainly(client, true, |t| Blueprint::read(t)))?);
    }
    let nothing = live.is_none() && !done.is_empty() && done.values().flatten().all(|name| !there.all.has(name));
    let all_new = nothing && done.values().any(|writes| !writes.is_empty());
    if all_new {
        // They run again with everything else, so they shouldn't find their own files.
        bench.restore()?;
    }

    own.make_like(&room.id, &there.habits)?;
    let mut copy = own.connect()?;
    // Materialized views that have other rows in production than their query gives now.
    let mut stale: BTreeSet<Name> = BTreeSet::new();
    shift.on_stop(vec![postgres::halt(target, &[]), postgres::halt(&server, std::slice::from_ref(&copy))]);
    if !wish.full_refresh {
        let mut part = there.all.clone();
        // Other people's things only get in the way of the steps. They come back into it when the release is tried out.
        part.views.retain(|name, _| views.contains(name));
        for table in part.tables.iter_mut().filter(|(name, _)| !filled.contains(*name)).map(|(_, table)| table) {
            table.links.clear();
            table.triggers.clear();
        }
        plainly(&mut copy, false, |t| {
            let left = part.make(t, |t| {
                for name in &filled {
                    there.prints.insert(name.clone(), blueprint::print(&mut out, name)?);
                    let table = &there.all.tables[name];
                    shift.unless_stopped(Ok(()))?;
                    // Whoever only reads a table that's cut into parts finds the same rows in a plain one.
                    let columns = if there.all.odd.contains_key(name) { table.every() } else { table.filled("") };
                    if before.tables.contains_key(name) {
                        blueprint::pour(&mut out, name, t, name, &columns).with_context(|| format!("Can't copy {name}"))?;
                    }
                }
                Ok(())
            })?;
            let known: BTreeSet<String> = missing.iter().map(|(about, _)| about.clone()).collect();
            missing.extend(in_words(left).filter(|(about, _)| !known.contains(about)));
            share(t, &part)?;
            let made = Blueprint::read(t)?;
            for name in views.iter().filter(|name| there.all.keeps_rows(name)) {
                let real = blueprint::print(&mut out, name)?;
                if made.keeps_rows(name) && blueprint::print(t, name)? != real {
                    stale.insert(name.clone());
                }
                there.prints.insert(name.clone(), real);
            }
            // Without this, Postgres knows nothing about these rows, and then the steps can take far longer than in production.
            t.batch_execute("ANALYZE").map_err(refused)
        })?;
        // Otherwise it can look as if the steps read what Gremlin just read here.
        copy.batch_execute("SELECT pg_stat_force_next_flush()").map_err(refused)?;
        if let Some(all) = made_once.filter(|_| !all_new) {
            notes.extend(add_missing(&there.all, all, &done, &blank, &mut copy)?);
        }
    } else {
        for name in &filled {
            there.prints.insert(name.clone(), blueprint::print(&mut out, name)?);
        }
    }
    drop(out);
    drop(copy);
    shift.unless_stopped(Ok(()))?;

    let done = if all_new || wish.full_refresh { BTreeMap::new() } else { done };
    let begin = own.with(|client| plainly(client, true, |t| Blueprint::read(t)))?;
    let start = own.with(|client| own.catalog(client))?;
    let runner = Arc::new(Runner::for_release(stage(&own, done), pad.shifts.clone(), pad.events.clone())?);
    let id = room.id.clone();
    let release = Arc::new(Release {
        id: id.clone(),
        what,
        engine: runner.clone(),
        files: bench.folder.clone(),
        earlier: order.earlier.clone(),
        git_commit: order.git_commit.clone(),
        until: OnceLock::new(),
        cast: Cast::Own(Box::new(Rehearsal {
            runner: runner.clone(),
            pipeline: pipeline.clone(),
            own: own.clone(),
            target: target.clone(),
            bench: Mutex::new(bench),
            code: OnceLock::new(),
            plan: OnceLock::new(),
            _places: places,
        })),
        room,
    });
    let Cast::Own(cast) = &release.cast else { unreachable!("It was made right here") };
    lock(&pad.stand).release = Some(release.clone());
    pad.tell(|state| {
        state.id = id;
        state.from = order.earlier.as_ref().map(|entry| entry.number);
        state.file = place(target);
        state.live = live.clone();
    });
    runner.publish(runner.snapshot());

    shift.unless_stopped(runner.execute(runner.plan_in(shift.clone(), false)?))?;
    let after = own.with(|client| own.catalog(client))?;
    let end = own.with(|client| plainly(client, true, |t| Blueprint::read(t)))?;
    let later: Vec<&str> = pipeline.steps.iter().filter(|step| step.only_release).map(|step| step.name.as_str()).collect();
    let project = runner.project();
    // Those have nothing to show yet, and that's how it should be.
    let is_later = |node: &&Node| !node.makers.is_empty() && node.makers.iter().all(|maker| later.contains(&maker.step.as_str()));
    let (problems, mut more) = findings(project.nodes.iter().filter(|node| !is_later(node)), &runner.states());
    if !later.is_empty() && what == What::Deploy {
        more.push(format!(
            "Once this is in production, {} will run there: {}.",
            if later.len() == 1 { "this step" } else { "these steps" },
            later.join(", ")
        ));
    }
    // What a step looked at without anything in it, or missed, has to be there after all.
    let touched = |name: &&Name| match (start.get(*name), after.get(*name)) {
        (Some(before), Some(now)) => {
            now.scans > before.scans || now.version != before.version || reshaped(&begin, &end, name, made.contains(*name))
        }
        (before, _) => before.is_some(),
    };
    let empty: BTreeSet<Name> =
        there.all.tables.keys().filter(|name| !wish.full_refresh && !filled.contains(*name)).filter(touched).cloned().collect();
    let says = |name: &&Name| problems.iter().any(|problem| problem.contains(&name.name));
    let left_out = there.all.views.keys().filter(|name| !wish.full_refresh && !views.contains(*name));
    // Also when a step made one without noticing that production has it already.
    let left_out: BTreeSet<Name> = left_out.filter(|name| after.contains_key(*name) || says(name)).cloned().collect();
    if !empty.is_empty() || !left_out.is_empty() {
        return Ok(Err(Extra { filled: empty, views: left_out }));
    }
    if wish.full_refresh {
        // The steps can have made something that Gremlin didn't expect. Nobody else may change that before the release goes out.
        for name in after.keys().filter(|name| there.all.keeps_rows(name)) {
            if !there.prints.contains_key(name) {
                there.prints.insert(name.clone(), plainly(&mut real, true, |t| blueprint::print(t, name))?);
            }
        }
    }
    let as_it_was = |name: &&Name| start.get(*name).zip(after.get(*name)).is_some_and(|(a, b)| a.version == b.version && a.scans < b.scans);
    let old: Vec<String> = stale.iter().filter(as_it_was).map(Name::to_string).collect();
    if !old.is_empty() {
        let old: Vec<&str> = old.iter().map(String::as_str).collect();
        more.push(format!(
            "The steps read {}, which has other rows in production than its query gives now. The rehearsal made that again, so it used the new ones.",
            some(&old)
        ));
    }
    let blocked = !problems.is_empty();
    notes.extend(more);
    if blocked {
        let named = |(about, _): &&(String, String)| {
            problems.iter().any(|problem| problem.contains(about.rsplit(['.', ' ']).next().unwrap_or(about)))
        };
        notes.extend(missing.iter().filter(named).map(|(about, why)| format!("Gremlin couldn't copy {about} from production. {why}")));
    }
    pad.tell(|state| (state.problems, state.notes) = (problems, notes));
    if blocked {
        return Ok(Ok(Stage::Blocked));
    }

    pad.tell(|state| state.stage = Stage::Comparing);
    {
        let mut bench = lock(&cast.bench);
        bench.settle()?;
        let written = bench.written();
        let is_written = |file: &&PathBuf| written.contains(file.to_string_lossy().as_ref());
        let own_code: Vec<String> =
            order.code.iter().filter(is_written).filter(|file| is_code(file)).map(|file| file.display().to_string()).collect();
        let (spoiled, open) = (bench.spoiled(), bench.open.clone());
        let listed = |all: &[String]| some(&all.iter().map(String::as_str).collect::<Vec<_>>());
        pad.tell(|state| {
            if !own_code.is_empty() && what == What::Deploy {
                state.notes.push(format!(
                    "The steps write in {} themselves, so that's no part of this version. A refresh uses what's in the project then.",
                    listed(&own_code)
                ));
            }
            if !open.is_empty() {
                state.notes.push(format!(
                    "There are too many files in {} to copy, so the steps work in the real folder, whatever happens with this release.",
                    listed(&open)
                ));
            }
            if !spoiled.is_empty() {
                state.notes.push(format!(
                    "The steps wrote in {}. That's too large to copy, so it's the real one, whatever happens with this release.",
                    listed(&spoiled)
                ));
            }
        });
        let (code, print) = match &order.earlier {
            Some(deploy) => {
                (order.code.iter().filter(|file| !is_written(file)).cloned().collect(), deploy.files_hash.clone().unwrap_or_default())
            }
            None => {
                // What the steps could have written, but didn't, belongs to this version after all.
                let mut code = files::code(&pad.root, &written)?;
                code.retain(|file| bench.folder.join(file).is_file());
                let print = files::hash(&bench.folder, &code)?;
                (code, print)
            }
        };
        let _ = cast.code.set((code, print));
    }
    let scope = |name: &Name| !wish.full_refresh && (there.all.tables.contains_key(name) || views.contains(name));
    let diff = Comparison {
        there: &there,
        before: &before,
        scope: &scope,
        begin: &begin,
        start: &start,
        after: &after,
        made: &made,
        missing: &missing,
        empty: wish.full_refresh,
    }
    .make(cast, &runner, end)?;
    let project = runner.project();
    // Nobody reads this before a refresh goes out, so that shouldn't wait long for it.
    let limit = if what == What::Refresh { DETAILS / 6 } else { DETAILS };
    let cargo = shift.unless_stopped(diff.cargo(cast, &project.nodes, &there, &before, limit))?;
    pad.tell(|state| {
        state.cargo = cargo;
        state.also = diff.others.clone();
        if !state.changes() && !diff.load.words.is_empty() {
            state.also.push("Only something small changes, like a comment.".into());
        }
        state.problems.extend(diff.problems.clone());
        state.notes.extend(diff.notes.clone());
        if !diff.stay.is_empty() && what == What::Deploy {
            let stay: Vec<&str> = diff.stay.iter().map(String::as_str).collect();
            let (needs, it, stays) = if stay.len() == 1 { ("needs", "it", "It stays") } else { ("need", "them", "They stay") };
            state.notes.push(format!(
                "The steps make again what {} {needs}, and that throws {it} away. {stays} in production, because this can be someone else's.",
                some(&stay)
            ));
        }
    });
    if !diff.problems.is_empty() {
        return Ok(Ok(Stage::Blocked));
    }
    let same_version = version_of(&mut trial)? / 10_000 == there.version / 10_000;
    let calls = diff.load.routines.keys().map(|call| (call.clone(), there.all.routines.get(call).cloned())).collect();
    let plan = Plan { load: diff.load, was: diff.was, calls, exact: same_version, makes: diff.makes };
    match plan.try_out(&server, &draft, &before, shift) {
        Ok((stay, anew)) => pad.tell(|state| {
            for name in anew {
                state.notes.push(format!(
                    "{name} keeps rows of its own, and something that it shows gets another shape. So it's made again, with the rows that its query gives then."
                ));
            }
            for call in stay {
                state.also.retain(|line| *line != goes_away(&call));
                state.notes.push(format!("The steps throw away the function {call}, but it stays: something else in production needs it."));
            }
        }),
        Err(why) => {
            shift.unless_stopped(Ok(()))?;
            pad.tell(|state| state.problems.push(sentence(&format!("{why:#}"))));
            return Ok(Ok(Stage::Blocked));
        }
    }
    let problems = may_change(&mut real, &plan, &there)?;
    let mut news = who_misses(&mut real, &plan, &there)?;
    news.extend(whose_index(&mut real, &plan, &there)?);
    let _ = cast.plan.set(plan);
    drop((trial, real));
    pad.tell(|state| {
        state.problems.extend(problems.clone());
        state.notes.extend(news);
    });
    if !problems.is_empty() {
        return Ok(Ok(Stage::Blocked));
    }
    // From here on, stopping only means that there are no more attacks.
    shift.unless_stopped(Ok(()))?;
    if !pad.state().changes() && (what == What::Refresh || is_live(cast, &there, live.as_ref(), order)) {
        return Ok(Ok(Stage::Settled));
    }
    if !wish.no_attacks && what == What::Deploy {
        pad.tell(|state| state.stage = Stage::Attacking);
        let raw = project.nodes.iter().filter(|node| node.breakable && !project.after(&node.id).is_empty()).collect();
        pad.attack(shift, &*runner, raw, &|node, until| {
            let raid = runner.plan_raid_in(shift.clone(), &RaidRequest { node: node.into(), attacks: Vec::new() }, Some(until))?;
            runner.execute_raid(raid).map(drop)
        });
        lock(&cast.bench).restore()?;
    }
    Ok(Ok(Stage::Ready))
}

fn goes_away(call: &str) -> String {
    format!("The function {call} goes away.")
}

/// Everything in the copy belongs to whoever builds there. Others get the rights that they have in production, as long as this
/// server knows them. So when a step takes those away, that shows.
fn share(t: &mut ::postgres::Transaction, part: &Blueprint) -> Result<()> {
    let roles: BTreeSet<String> =
        t.query("SELECT rolname::text FROM pg_roles", &[]).map_err(refused)?.iter().map(|row| row.get(0)).collect();
    let now = Blueprint::read(t)?;
    let there = now.guarded();
    let items = part.guarded().into_iter().filter(|(on, _)| there.contains_key(on)).map(|(on, real)| {
        // Everyone can call something new, unless someone says otherwise.
        let mut sql: Vec<String> =
            there[&on].hands.others().filter(|right| !real.hands.rights.contains(right)).map(|r| r.revoke(&on)).collect();
        let known = real.hands.others().filter(|right| right.who.as_ref().is_none_or(|who| roles.contains(who)));
        sql.extend(known.map(|right| right.grant(&on)));
        Item::new(real.about, None, sql)
    });
    // It's no problem when this server doesn't have some kind of right.
    make_all(t, items.filter(|item| !item.sql.is_empty()).collect()).map(drop)
}

fn sentence(text: &str) -> String {
    if text.ends_with('.') { text.into() } else { format!("{text}.") }
}

/// For a run that nobody has to see.
fn quiet() -> crate::floor::Events {
    tokio::sync::broadcast::channel(16).0
}

/// What the steps that run once make, for as far as production doesn't have it yet. Returns what's good to know.
fn add_missing(
    there: &Blueprint,
    all: Blueprint,
    done: &BTreeMap<String, BTreeSet<Name>>,
    blank: &Own,
    copy: &mut Client,
) -> Result<Vec<String>> {
    let mut notes = Vec::new();
    for (step, writes) in done {
        for name in writes {
            let (Some(new), Some(old)) = (all.tables.get(name), there.tables.get(name)) else { continue };
            let more: Vec<String> = new
                .columns()
                .into_iter()
                .filter(|c| old.columns().iter().all(|o| o.name != c.name))
                .map(|c| format!("{} {}", quote_ident(&c.name), c.kind))
                .collect();
            if !more.is_empty() {
                notes.push(format!(
                    "The step {step} makes {name} with more columns than production has, and it doesn't run there again. To add them: ALTER TABLE {} ADD {}.",
                    name.sql(),
                    more.join(", ADD ")
                ));
            }
        }
    }
    let mut part = all;
    part.schemas.retain(|name, _| !there.schemas.contains_key(name));
    part.extensions.retain(|name, _| !there.extensions.contains_key(name));
    part.types.retain(|name, _| !there.types.contains_key(name));
    part.routines.retain(|call, _| !there.routines.contains_key(call));
    part.counters.retain(|name, _| !there.counters.contains_key(name));
    part.owned.retain(|name, _| !there.counters.contains_key(name));
    part.tables.retain(|name, _| !there.has(name));
    part.views.retain(|name, _| !there.has(name));
    let mut from = blank.connect()?;
    plainly(copy, false, |t| {
        let stop = |left: Vec<(Item, anyhow::Error)>| match left.into_iter().next() {
            Some((item, why)) => Err(why.context(format!("Can't add {}, which production doesn't have yet", item.about))),
            None => Ok(()),
        };
        stop(part.make(t, |t| {
            plainly(&mut from, true, |out| {
                part.tables.iter().try_for_each(|(name, table)| blueprint::pour(out, name, t, name, &table.filled("")).map(drop))
            })
        })?)?;
        share(t, &part)
    })?;
    Ok(notes)
}

/// A table the way the steps left it. When it's someone else's, it keeps the links that only went away together with the table
/// at the other end.
fn afterwards(begin: &Blueprint, end: &Blueprint, name: &Name, ours: bool) -> Option<Table> {
    let mut now = end.tables.get(name)?.clone();
    if let Some(then) = begin.tables.get(name).filter(|_| !ours) {
        let went = |link: &&Link| begin.marks.get(&link.to.sql()) != end.marks.get(&link.to.sql());
        let lost: Vec<Link> = then.links_beyond(&now).filter(went).cloned().collect();
        now.links.extend(lost);
    }
    Some(now)
}

/// Whether a table got another shape: an index, for example. Postgres doesn't count that as a change to the table.
fn reshaped(begin: &Blueprint, end: &Blueprint, name: &Name, ours: bool) -> bool {
    begin.tables.get(name).zip(afterwards(begin, end, name, ours)).is_some_and(|(then, now)| !now.is_like(then))
}

/// Two versions of everything: how it was in production, and how it is after the steps.
struct Comparison<'a> {
    there: &'a There,
    /// Production's side, in the words of the server that the steps ran on.
    before: &'a Blueprint,
    scope: &'a dyn Fn(&Name) -> bool,
    /// The copy, right before the first step.
    begin: &'a Blueprint,
    start: &'a postgres::Catalog,
    after: &'a postgres::Catalog,
    /// What this pipeline made, now or before.
    made: &'a BTreeSet<Name>,
    /// What Gremlin couldn't make again for the steps, and why.
    missing: &'a [(String, String)],
    /// Whether the steps started with nothing. Then it says nothing when something isn't there.
    empty: bool,
}

#[derive(Default)]
struct Found {
    load: Load,
    was: BTreeMap<Name, Option<Seen>>,
    makes: Vec<String>,
    changes: BTreeMap<Name, (Change, Option<Print>, Vec<String>)>,
    now: Blueprint,
    /// What changes besides tables and views, in words.
    others: Vec<String>,
    problems: Vec<String>,
    notes: Vec<String>,
    /// Views and functions that went away in the rehearsal, but not in production.
    stay: Vec<String>,
}

impl Comparison<'_> {
    /// Whether something only went away because the steps made again what it needs or the schema that it's in, or threw that away.
    fn went_along(&self, now: &Blueprint, on: &str, schema: &str) -> bool {
        let schema = format!("SCHEMA {}", quote_ident(schema));
        if self.begin.marks.get(&schema).is_some_and(|then| now.marks.get(&schema) != Some(then)) {
            return true;
        }
        let (mut left, mut seen) = (vec![on], BTreeSet::new());
        while let Some(on) = left.pop() {
            for of in self.there.needs.get(on).into_iter().flatten().filter(|of| seen.insert(of.as_str())) {
                let then = self.begin.marks.get(of);
                if then.is_some() && then != now.marks.get(of) {
                    return true;
                }
                left.push(of);
            }
        }
        false
    }

    fn make(&self, cast: &Rehearsal, runner: &Runner, now: Blueprint) -> Result<Found> {
        let mut found = Found::default();
        let mut client = cast.own.connect()?;
        let (there, before) = (&self.there.all, self.before);
        let made: BTreeSet<Name> = runner.memory().traces.values().flat_map(|trace| trace.writes.clone()).collect();
        found.makes = made.iter().filter(|name| now.has(name)).map(Name::to_string).collect();

        let mut names: BTreeSet<Name> = now.numbers.keys().cloned().collect();
        names.extend(there.numbers.keys().filter(|name| (self.scope)(name)).cloned());
        for name in names {
            let known = (self.scope)(&name) || there.has(&name);
            let (old, mut new) = (Seen::of(before, &name).filter(|_| known), Seen::of(&now, &name));
            let ours = self.made.contains(&name);
            if let Some(new) = &mut new {
                new.table = afterwards(self.begin, &now, &name, ours);
            }
            let reshaped = reshaped(self.begin, &now, &name, ours);
            // What nobody touched is what it was, whatever this server makes of it.
            let moved = reshaped || self.start.get(&name).map(|thing| &thing.version) != self.after.get(&name).map(|thing| &thing.version);
            let of_view = new.as_ref().is_some_and(|new| new.view.as_ref().is_some_and(|view| !view.stored));
            if (self.scope)(&name) && !moved && !of_view {
                continue;
            }
            let print = if now.keeps_rows(&name) { Some(plainly(&mut client, true, |t| blueprint::print(t, &name))?) } else { None };
            let was = self.there.prints.get(&name);
            let same_rows = print.as_ref() == was;
            let mut lost = Vec::new();
            let goal = match (&old, &new) {
                (None, None) => continue,
                // Someone else's view can have a name that's somewhere in the code as well. And their table can be in the same schema.
                (Some(_), None) if !self.made.contains(&name) && self.went_along(&now, &name.sql(), &name.schema) => {
                    found.stay.push(name.to_string());
                    continue;
                }
                (Some(_), None) => Goal::Nothing,
                (old, Some(Seen { table: Some(table), .. })) => {
                    let print = print.clone().unwrap_or_default();
                    match old.as_ref().and_then(|old| old.table.as_ref()) {
                        Some(last) if table.is_like(last) => {
                            self.small_things(&mut found, &name, table, last);
                            if same_rows {
                                continue;
                            }
                            Goal::Rows(table.clone(), print, Source::Rehearsal)
                        }
                        last => {
                            lost = last.map(|last| last.beyond(table)).unwrap_or_default();
                            Goal::Table(table.clone(), print, Source::Rehearsal)
                        }
                    }
                }
                (old, Some(Seen { view: Some(view), .. })) => match old.as_ref().and_then(|old| old.view.as_ref()) {
                    Some(last) if view.is_like(last) && (!view.stored || same_rows) => {
                        found.load.words.extend(view.comments(&name, last));
                        found.load.back.extend(last.comments(&name, view));
                        continue;
                    }
                    last => {
                        lost = last.map(|last| last.beyond(view)).unwrap_or_default();
                        Goal::View(view.clone(), print.clone())
                    }
                },
                _ => continue,
            };
            if let Some(why) = there.odd.get(&name).or(now.odd.get(&name)) {
                found.problems.push(format!("{name} changes, and Gremlin can't release that because {why}."));
                continue;
            }
            // Otherwise what's missing in the copy would seem to be the work of a step.
            let about = |text: &str| {
                text == name.to_string()
                    || text == format!("the triggers of {name}")
                    || text.starts_with(&format!("the link from {name} to "))
            };
            let why = self.missing.iter().filter(|(text, _)| about(text));
            let why: Vec<String> = why.map(|(text, why)| format!(" It can't have {text}: {why}.")).collect();
            let whole = || {
                let Some(last) = before.tables.get(&name) else { return false };
                self.empty || self.begin.tables.get(&name).is_some_and(|then| then.is_like(last))
            };
            if there.tables.contains_key(&name) && (!why.is_empty() || was.is_none() || !whole()) {
                found.problems.push(format!("{name} changes, but Gremlin couldn't copy it from production the way it is.{}", why.concat()));
                continue;
            }
            let change = if old.is_none() {
                Change::New
            } else if matches!(goal, Goal::Nothing) {
                Change::Gone
            } else {
                Change::Changed
            };
            let mut seen = Seen::of(there, &name);
            if let Some(seen) = &mut seen {
                seen.print = was.cloned();
            }
            found.was.insert(name.clone(), seen);
            found.changes.insert(name.clone(), (change, print, lost));
            found.load.things.insert(name, goal);
        }
        self.the_rest(&mut found, &now);
        found.now = now;
        Ok(found)
    }

    /// The same table with the same or other rows can still say something else about itself.
    fn small_things(&self, found: &mut Found, name: &Name, table: &Table, last: &Table) {
        found.load.words.extend(table.comments(name, last));
        found.load.back.extend(last.comments(name, table));
        // In production, a sequence can be called something else.
        let real = self.there.all.tables.get(name).unwrap_or(last);
        for count in table.moved_on(real) {
            self.count(&mut found.load, &mut found.problems, count);
        }
    }

    /// Lets a sequence go on where the steps left it.
    fn count(&self, load: &mut Load, problems: &mut Vec<String>, count: Count) {
        if count.from.hidden {
            problems.push(format!(
                "The steps use the sequence {}, and the login {} isn't allowed to see how far that is in production. To allow it: GRANT SELECT ON SEQUENCE {} TO {}.",
                count.name,
                self.there.login,
                count.name.sql(),
                quote_ident(&self.there.login)
            ));
        } else {
            load.counts.push(count);
        }
    }

    /// Schemas, functions and everything else that isn't a table or a view.
    fn the_rest(&self, found: &mut Found, now: &Blueprint) {
        let (there, before) = (&self.there.all, self.before);
        let load = &mut found.load;
        let mut say = |text: String| found.others.push(text);
        for (name, comment) in now.schemas.iter().filter(|(name, _)| !there.schemas.contains_key(*name)) {
            load.schemas.insert(name.clone(), comment.clone());
            load.new.push(format!("DROP SCHEMA IF EXISTS {}", quote_ident(name)));
            say(format!("The schema {name} is new."));
        }
        for (name, schema) in now.extensions.iter().filter(|(name, _)| !there.extensions.contains_key(*name)) {
            load.extensions.insert(name.clone(), schema.clone());
            say(format!("The extension {name} is new."));
        }
        for (name, sql) in &now.types {
            match before.types.get(name) {
                Some(old) if old == sql => {}
                Some(_) => {
                    found.problems.push(format!("The type {name} is different now, and Gremlin can't change a type that production uses."))
                }
                None if there.types.contains_key(name) => {}
                None => {
                    load.types.insert(name.clone(), sql.clone());
                    load.new.push(format!("DROP TYPE IF EXISTS {}", name.sql()));
                    say(format!("The type {name} is new."));
                }
            }
        }
        let stays_in_a_table = |name: &Name, load: &Load| {
            let table = there.tables.iter().find(|(_, table)| table.counters().any(|counter| counter.name == *name));
            table.is_some_and(|(table, _)| !matches!(load.things.get(table), Some(Goal::Table(..) | Goal::Nothing)))
        };
        for (name, counter) in &now.counters {
            match (before.counters.get(name), there.counters.get(name)) {
                (Some(old), Some(real)) => {
                    if !counter.is_like(old) {
                        found.problems.push(format!("The sequence {name} counts in another way now, and Gremlin can't release that."));
                    }
                    if let Some(count) = Count::new(real, counter) {
                        self.count(load, &mut found.problems, count);
                    }
                    // One that belongs to a table that makes way would go along, and it's still needed.
                    let leaves = |(table, _): &(Name, String)| {
                        matches!(load.things.get(table), Some(Goal::Table(..) | Goal::View(..) | Goal::Nothing))
                    };
                    if now.owned.get(name) != before.owned.get(name) || there.owned.get(name).is_some_and(leaves) {
                        load.free.insert(name.clone());
                        let own = |all: &Blueprint| all.own(name).unwrap_or(format!("ALTER SEQUENCE {} OWNED BY NONE", name.sql()));
                        load.words.push(own(now));
                        load.back.push(own(before));
                    }
                }
                // Whatever it is here, that one isn't new.
                (_, Some(_)) => {}
                (_, None) if stays_in_a_table(name, load) => found.problems.push(format!(
                    "The sequence {name} doesn't belong to its column any more, and Gremlin can't release that. Do it in production yourself, and rehearse again."
                )),
                (_, None) => {
                    load.counters.insert(name.clone(), counter.clone());
                    load.words.extend(now.own(name));
                    load.new.push(format!("DROP SEQUENCE IF EXISTS {}", name.sql()));
                    say(format!("The sequence {name} is new."));
                }
            }
        }
        for (call, routine) in &now.routines {
            let old = before.routines.get(call);
            if old != Some(routine) {
                load.routines.insert(call.clone(), Some(routine.clone()));
                say(format!("The function {call} {}.", if old.is_some() { "changes" } else { "is new" }));
            }
        }
        if !self.empty {
            let (begin, gone) = (self.begin, |call: &&String| !now.routines.contains_key(*call));
            for call in before.routines.keys().filter(|call| begin.routines.contains_key(*call)).filter(gone) {
                let schema = begin
                    .schemas
                    .keys()
                    .find(|name| [format!("{name}."), format!("{}.", quote_ident(name))].iter().any(|s| call.starts_with(s)));
                if self.went_along(now, &format!("ROUTINE {call}"), schema.map(String::as_str).unwrap_or_default()) {
                    found.stay.push(call.clone());
                    continue;
                }
                load.routines.insert(call.clone(), None);
                say(goes_away(call));
            }
            let schemas = begin.schemas.keys().filter(|name| !now.schemas.contains_key(*name)).cloned();
            let types = begin.types.keys().filter(|name| !now.types.contains_key(*name)).map(Name::to_string);
            // The ones that belong to a table go with it.
            let counters = begin.counters.keys().filter(|name| !now.counters.contains_key(*name)).map(Name::to_string);
            let left: Vec<String> = schemas.chain(types).chain(counters).collect();
            if !left.is_empty() {
                let left: Vec<&str> = left.iter().map(String::as_str).collect();
                found.notes.push(format!(
                    "The steps throw away {}, but that stays in production. Gremlin only removes tables, views and functions.",
                    some(&left)
                ));
            }
        }
        let (begin, usual, real) = (self.begin.guarded(), before.guarded(), there.guarded());
        for (on, Guarded { about, number, hands }) in now.guarded() {
            let had = |all: &BTreeMap<String, Guarded>, right: &Right| all.get(&on).is_some_and(|it| it.hands.rights.contains(right));
            let who = |right: &Right| right.who.clone().unwrap_or("Everyone".into());
            let callable = on.starts_with("ROUTINE ");
            let is_new = !real.contains_key(&on);
            for right in hands.others().filter(|right| !had(&usual, right) && !had(&real, right)) {
                // Everyone can call a function that was made again, without anyone saying so.
                let is_said = begin.get(&on).is_some_and(|it| it.number == number && !it.hands.rights.contains(right));
                if callable && right.who.is_none() && !is_said {
                    continue;
                }
                load.rights.push(right.grant(&on));
                load.rights_back.extend((!is_new).then(|| right.revoke(&on)));
                say(format!("{} gets {} on {about}.", who(right), right.what));
            }
            // Something that was made again starts without any rights, and that doesn't mean that anyone should lose them. Only a
            // function starts with some, so there it does when a step says so.
            let same = begin.get(&on).filter(|it| it.number == number || callable && hands.said);
            let lost = same.into_iter().flat_map(|it| it.hands.others().filter(move |right| it.number == number || right.who.is_none()));
            for right in lost.filter(|right| !hands.rights.contains(right)) {
                load.rights.push(right.revoke(&on));
                load.rights_back.push(right.grant(&on));
                say(format!("{} loses {} on {about}.", who(right), right.what));
            }
            let closed = callable && hands.others().all(|right| right.who.is_some());
            if closed && is_new {
                load.rights.push(format!("REVOKE ALL ON {on} FROM PUBLIC"));
            } else if closed && self.empty {
                // The steps started with nothing, so there was nothing to lose here either.
                for right in real[&on].hands.others().filter(|right| right.who.is_none()) {
                    load.rights.push(right.revoke(&on));
                    load.rights_back.push(right.grant(&on));
                    say(format!("Everyone loses {} on {about}.", right.what));
                }
            }
        }
        if now.promises {
            found
                .notes
                .push("A step uses ALTER DEFAULT PRIVILEGES. That only counts in the rehearsal, so run it in production yourself.".into());
        }
    }
}

impl Found {
    /// What this means for whoever reads it: one line for everything that the pipeline makes, and for whatever else changes.
    fn cargo(&self, cast: &Rehearsal, nodes: &[Node], there: &There, before: &Blueprint, limit: Duration) -> Result<Vec<Cargo>> {
        let start = Instant::now();
        let left = || limit.checked_sub(start.elapsed()).filter(|left| !left.is_zero());
        let (mut real, mut own) = (cast.target.connect(None)?, cast.own.connect()?);
        let reads = postgres::Reads::default();
        let mut names: Vec<Name> = nodes.iter().filter_map(|node| node.relation.as_ref()).map(|r| Name::new(&r.schema, &r.name)).collect();
        names.extend(self.changes.keys().filter(|name| !names.contains(name)).cloned().collect::<Vec<_>>());
        let mut cargo = Vec::new();
        for name in names {
            let (old, new) = (Seen::of(before, &name).filter(|_| there.all.has(&name)), Seen::of(&self.now, &name));
            let any = new.as_ref().or(old.as_ref());
            let Some(is_view) = any.map(|seen| seen.view.is_some()) else { continue };
            let (change, print, lost) = self.changes.get(&name).cloned().unwrap_or((Change::Same, None, Vec::new()));
            let columns = |seen: &Option<Seen>| -> Vec<Column> {
                let seen = seen.as_ref();
                seen.and_then(|seen| seen.table.as_ref().map(Table::columns).or(seen.view.as_ref().map(View::columns))).unwrap_or_default()
            };
            let was = there.prints.get(&name).map(|print| print.rows);
            let mut item = Cargo {
                node: table_id(&name),
                name: name.to_string(),
                kind: if is_view { Kind::View } else { Kind::Table },
                change,
                before: was,
                after: print.as_ref().map(|print| print.rows).or(was.filter(|_| change == Change::Same)),
                arriving: None,
                leaving: None,
                added: Vec::new(),
                gone: Vec::new(),
                retyped: Vec::new(),
                values: Vec::new(),
                tiny: false,
                lost,
            };
            if is_view && item.before.is_none() && left().is_some() {
                item.before = old.as_ref().and_then(|_| postgres::quick_count(&mut real, &reads, &name.sql()).ok());
                item.after = new.as_ref().and_then(|_| postgres::quick_count(&mut own, &reads, &name.sql()).ok());
            }
            if let (Change::Changed, Some(old), Some(new)) = (change, &old, &new) {
                item.compare_columns(&columns(&Some(old.clone())), &columns(&Some(new.clone())), |one, other| one == other);
                let same_columns = columns(&Some(old.clone())) == columns(&Some(new.clone()));
                if let (true, true, Some(limit)) = (same_columns, new.print.is_none(), left()) {
                    let known = there.prints.get(&name).zip(print.as_ref());
                    if known.is_some_and(|(was, now)| was != now)
                        && let Ok((leaving, arriving)) = turnover(&mut real, &mut own, &name, limit)
                    {
                        (item.leaving, item.arriving) = (Some(leaving), Some(arriving));
                    }
                    if let (true, Some(limit)) = (item.before == item.after, left()) {
                        let look = |client: &mut Client| digest(client, &reads, &name.sql(), &BTreeSet::new(), Some(limit));
                        if let (Ok(was), Ok(now)) = (look(&mut real), look(&mut own)) {
                            item.values = was.other_values(&now).into_iter().collect();
                            item.tiny = item.values.is_empty() && item.lost.is_empty();
                        }
                    }
                }
            }
            cargo.push(item);
        }
        Ok(cargo)
    }
}

/// How many rows are only in the first of two versions of a table, and how many only in the second. They're on two servers,
/// so both send what stands for their rows, in order.
fn turnover(before: &mut Client, now: &mut Client, name: &Name, limit: Duration) -> Result<(u64, u64)> {
    let sql = format!(
        "COPY (SELECT h1, h2, count(*) FROM (SELECT {HASHES} FROM {} AS row_of_gremlin) AS hashed GROUP BY 1, 2 ORDER BY 1, 2) TO STDOUT",
        name.sql()
    );
    let limit = format!("SET LOCAL statement_timeout = {}", limit.as_millis().max(1));
    plainly(before, true, |before| {
        plainly(now, true, |now| {
            before.batch_execute(&limit).map_err(refused)?;
            now.batch_execute(&limit).map_err(refused)?;
            let read = |line: std::io::Result<String>| -> Result<((i64, i64), u64)> {
                let line = line?;
                let mut parts = line.split('\t');
                let mut next = || parts.next().context("Postgres left something out");
                Ok(((next()?.parse()?, next()?.parse()?), next()?.parse()?))
            };
            let mut old = before.copy_out(&sql).map_err(refused)?.lines().map(read).peekable();
            let mut new = now.copy_out(&sql).map_err(refused)?.lines().map(read).peekable();
            let (mut leaving, mut arriving) = (0, 0);
            loop {
                let key = |found: Option<&Result<((i64, i64), u64)>>| found.and_then(|found| found.as_ref().ok()).map(|(key, _)| *key);
                let order = match (old.peek().is_some(), new.peek().is_some()) {
                    (false, false) => return Ok((leaving, arriving)),
                    (true, false) => std::cmp::Ordering::Less,
                    (false, true) => std::cmp::Ordering::Greater,
                    (true, true) => key(old.peek()).cmp(&key(new.peek())),
                };
                let one = if order.is_le() { old.next().transpose()?.map_or(0, |(_, n)| n) } else { 0 };
                let other = if order.is_ge() { new.next().transpose()?.map_or(0, |(_, n)| n) } else { 0 };
                leaving += one.saturating_sub(other);
                arriving += other.saturating_sub(one);
            }
        })
    })
}

impl Plan {
    /// Carries it out in a copy of production without any rows, and undoes it again. What can't be done there can't be done in
    /// production either. Returns the functions that can't go, because something else needs them, and the views that keep their
    /// own rows and have to be made again, although nobody asked for that.
    fn try_out(&self, server: &Address, draft: &Own, before: &Blueprint, shift: &Shift) -> Result<(Vec<String>, Vec<Name>)> {
        if self.load.is_empty() {
            return Ok(Default::default());
        }
        let was = self.was.keys().map(|name| (name.clone(), Seen::of(before, name))).collect();
        let mut load = self.load.clone();
        // These are about names that only production has.
        load.words.clear();
        load.back.clear();
        load.counts.clear();
        let calls = load.routines.keys().map(|call| (call.clone(), before.routines.get(call).cloned())).collect();
        let swap = Swap {
            target: server,
            database: Some(&draft.name),
            shift,
            live: None,
            was: &was,
            calls: &calls,
            load: &load,
            from: None,
            dry: true,
            exact: true,
            makes: &self.makes,
            enough: &|_| false,
        };
        let plain = |error: anyhow::Error| {
            // It isn't about production yet.
            let text = format!("{error:#}");
            anyhow::anyhow!(text.strip_prefix(&format!("{UNTOUCHED}: ")).unwrap_or(&text).to_string())
        };
        let entry = Entry { id: new_id()?, project: "draft".into(), target: "draft".into(), ..Entry::default() };
        let entries = change(&swap, entry, |_| Ok(())).map_err(plain)?;
        let entry = entries.last().context("The list of releases is empty")?;
        let now = plainly(&mut draft.connect()?, true, |t| Blueprint::read(t))?;
        let gone = self.load.routines.iter().filter(|(_, routine)| routine.is_none()).map(|(call, _)| call);
        let stay = gone.filter(|call| now.routines.contains_key(*call)).cloned().collect();
        let anew = before.views.keys().filter(|name| before.keeps_rows(name) && !self.load.things.contains_key(*name));
        let anew = anew.filter(|name| before.numbers.get(*name) != now.numbers.get(*name)).cloned().collect();
        undo_in(server, Some(&draft.name), entry, new_id()?, shift, &|_| false)
            .map_err(plain)
            .context("This release couldn't be undone")
            .map(|_| (stay, anew))
    }
}

/// What this login isn't allowed to do in production, with what would help.
fn may_change(real: &mut Client, plan: &Plan, there: &There) -> Result<Vec<String>> {
    let mut problems = Vec::new();
    if plan.load.is_empty() {
        return Ok(problems);
    }
    let login = &there.login;
    let can: bool = real.query_one("SELECT has_database_privilege(current_database(), 'CREATE')", &[]).map_err(refused)?.get(0);
    if !can {
        problems.push(format!(
            "The login {login} isn't allowed to make a schema in production, and Gremlin needs one for the list of releases. \
             To allow it: GRANT CREATE ON DATABASE {} TO {}.",
            quote_ident(&real.query_one("SELECT current_database()::text", &[]).map_err(refused)?.get::<_, String>(0)),
            quote_ident(login)
        ));
    }
    let can: bool = real.query_one("SELECT has_database_privilege(current_database(), 'TEMP')", &[]).map_err(refused)?.get(0);
    if !can {
        problems.push(format!(
            "The login {login} isn't allowed to make temporary tables in production, and that's where the new rows come in. \
             To allow it: GRANT TEMPORARY ON DATABASE {} TO {}.",
            quote_ident(&real.query_one("SELECT current_database()::text", &[]).map_err(refused)?.get::<_, String>(0)),
            quote_ident(login)
        ));
    }
    if let Err(why) = trusted(real) {
        problems.push(sentence(&format!("{why:#}")));
    }
    let owns = |real: &mut Client, owner: &str| -> Result<bool> {
        Ok(real.query_one("SELECT pg_has_role(current_user, $1::text::name, 'USAGE')", &[&owner]).map_err(refused)?.get(0))
    };
    let mut others: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for name in plan.load.things.keys().filter(|name| there.all.has(name)) {
        let owner = &there.all.hands[name].owner;
        if !owns(real, owner)? {
            others.entry(owner.clone()).or_default().push(name.to_string());
        }
    }
    for (owner, names) in others {
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let sql = "SELECT rolsuper FROM pg_roles WHERE rolname = $1";
        if real.query_opt(sql, &[&owner]).map_err(refused)?.is_some_and(|row| row.get(0)) {
            // That one may do everything, so nobody else should become a part of it.
            let give: Vec<String> =
                names.iter().map(|name| format!("ALTER TABLE {} OWNER TO {}", Name::read(name).sql(), quote_ident(login))).collect();
            problems.push(format!(
                "The login {login} can't change {}, because {owner} owns that. To allow it: {}.",
                some(&names),
                give.join("; ")
            ));
            continue;
        }
        problems.push(format!(
            "The login {login} can't change {}, because {owner} owns that. To allow it: GRANT {} TO {}.",
            some(&names),
            quote_ident(&owner),
            quote_ident(login)
        ));
    }
    let schemas: BTreeSet<&str> =
        plan.load.things.keys().map(|name| name.schema.as_str()).filter(|name| there.all.schemas.contains_key(*name)).collect();
    for schema in schemas {
        let can: bool = real.query_one("SELECT has_schema_privilege($1, 'CREATE')", &[&schema]).map_err(refused)?.get(0);
        if !can {
            problems.push(format!(
                "The login {login} isn't allowed to make tables in {schema}. To allow it: GRANT CREATE ON SCHEMA {} TO {}.",
                quote_ident(schema),
                quote_ident(login)
            ));
        }
    }
    Ok(problems)
}

/// New tables start without readers. Says who can read everything else around them, but not these.
fn who_misses(real: &mut Client, plan: &Plan, there: &There) -> Result<Vec<String>> {
    let mut notes = Vec::new();
    let reads = |name: &Name| -> BTreeSet<Option<String>> {
        let rights = there
            .all
            .hands
            .get(name)
            .into_iter()
            .flat_map(|hands| hands.rights.iter().filter(move |right| right.who.as_ref() != Some(&hands.owner)));
        rights.filter(|right| right.what == "SELECT" && right.column.is_none()).map(|right| right.who.clone()).collect()
    };
    let made: BTreeSet<Name> = plan.makes.iter().map(|name| Name::read(name)).collect();
    let mut by_schema: BTreeMap<&str, Vec<&Name>> = BTreeMap::new();
    for name in plan.load.things.iter().filter(|(name, goal)| !matches!(goal, Goal::Nothing) && !there.all.has(name)).map(|(name, _)| name)
    {
        by_schema.entry(&name.schema).or_default().push(name);
    }
    for (schema, new) in by_schema {
        let near = made.iter().filter(|name| name.schema == schema && there.all.has(name));
        let Some(all) = near.map(reads).reduce(|one, other| one.intersection(&other).cloned().collect()) else { continue };
        let usual = "SELECT r.rolname::text FROM pg_default_acl d CROSS JOIN LATERAL aclexplode(d.defaclacl) a LEFT JOIN pg_roles r ON r.oid = a.grantee
                     WHERE d.defaclrole = current_user::regrole AND d.defaclobjtype = 'r' AND a.privilege_type = 'SELECT'
                     AND (d.defaclnamespace = 0 OR d.defaclnamespace = (SELECT oid FROM pg_namespace WHERE nspname = $1))";
        let usual: BTreeSet<Option<String>> = real.query(usual, &[&schema]).map_err(refused)?.iter().map(|row| row.get(0)).collect();
        let who: Vec<String> = all.difference(&usual).map(|who| who.as_deref().map_or("PUBLIC".into(), quote_ident)).collect();
        let mut missing: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for who in who {
            let given =
                |name: &Name| plan.load.rights.iter().any(|sql| sql.starts_with(&format!("GRANT SELECT ON {} TO {who}", name.sql())));
            let names: Vec<String> = new.iter().filter(|name| !given(name)).map(|name| name.to_string()).collect();
            missing.entry(names.join(", ")).or_default().push(who);
        }
        for (names, who) in missing.into_iter().filter(|(names, _)| !names.is_empty()) {
            let who = who.join(", ");
            notes.push(format!(
                "{who} can read everything else that this makes in {schema}, but not {names}. After the release: GRANT SELECT ON {names} TO {who}."
            ));
        }
    }
    Ok(notes)
}

/// Indexes that will give wrong answers, because they use a function that changes and only someone else can make them again.
fn whose_index(real: &mut Client, plan: &Plan, there: &There) -> Result<Vec<String>> {
    let changed = plan.load.routines.iter().filter(|(call, new)| new.is_some() && there.all.routines.contains_key(*call));
    let changed = changed.map(|(call, _)| call.clone()).collect();
    let others = blueprint::leaning(real, &there.all.routines, &changed)?.into_iter().filter(|index| !index.ours);
    let notes = others.map(|Leaning { table, index, .. }| {
        let owner = there.all.hands.get(&table).map(|hands| hands.owner.as_str()).unwrap_or("its owner");
        format!(
            "The index {index} of {table} uses a function that changes, and only {owner} can make it again. Until then, it finds the wrong rows. \
             After the release: REINDEX INDEX {}.",
            Name::new(&table.schema, &index).sql()
        )
    });
    Ok(notes.collect())
}

/// Whether production already has this version of the project.
fn is_live(cast: &Rehearsal, there: &There, live: Option<&Entry>, order: &Order) -> bool {
    let Some(version) = live.and_then(|live| there.entries.iter().find(|entry| entry.number == live.version)) else { return false };
    match &order.earlier {
        Some(deploy) => deploy.id == version.id,
        None => cast.code.get().is_some_and(|(_, hash)| version.files_hash.as_ref() == Some(hash)),
    }
}

impl Rehearsal {
    /// Whether the files of the project are still those of this version.
    pub fn unchanged(&self, root: &Path) -> Result<bool> {
        let Some((code, hash)) = self.code.get() else { return Ok(true) };
        let now = files::code(root, &lock(&self.bench).written())?;
        Ok(now == *code && files::hash(root, &now)? == *hash)
    }

    pub fn examples(&self, id: &str) -> Result<attack::Change> {
        let all = self.plan.get().context("This release isn't ready")?;
        let name = all.load.things.keys().find(|name| table_id(name) == id).context("This release doesn't change that")?;
        let (mut real, reads) = (self.target.connect(None)?, postgres::Reads::default());
        if let Some(Goal::Nothing) = all.load.things.get(name) {
            let before = postgres::look(&mut real, &reads, &name.sql(), 5)?;
            return Ok(attack::Change {
                node: id.into(),
                now: Rows { columns: before.columns.clone(), rows: Vec::new(), more: false },
                before,
            });
        }
        let mut own = self.own.connect()?;
        attack::postgres::examples(id, &name.sql(), (&mut real, &reads), (&mut own, &self.own.reads), &BTreeSet::new())
    }

    /// Puts it in production, and does what can only be done after that. Returns what's good to know as well.
    pub fn send(&self, release: &Release, pad: &Pad, shift: &Shift, state: &State) -> Result<(Entry, After)> {
        if release.earlier.is_none() && !self.unchanged(&pad.root)? {
            return Err(anyhow::Error::from(production::Outdated(vec!["The project".into()])).context(UNTOUCHED));
        }
        let plan = self.plan.get().context("This release isn't ready")?;
        let (code, hash) = self.code.get().context("This release isn't ready")?;
        let entry = Entry {
            id: release.id.clone(),
            project: self.pipeline.name.clone(),
            target: state.target.clone(),
            what: release.what,
            git_commit: release.git_commit.clone(),
            version: release.earlier.as_ref().map_or(0, |entry| entry.number),
            files_hash: Some(hash.clone()),
            attacks: state.attacks,
            got_through: state.holes.iter().map(|hole| hole.text.clone()).collect(),
            ..Entry::default()
        };
        let releases = pad.root.join(".gremlin/releases");
        let kept = release.room.path.join("kept");
        let _ = fs::remove_dir_all(&kept);
        fs::create_dir(&kept)?;
        let written = lock(&self.bench).written();
        if release.earlier.is_none() {
            files::copy(&release.files, code, &kept.join("project"))?;
        }
        let enough = |program: Option<&str>| pad.waits(shift, program);
        let swap = Swap {
            target: &self.target,
            database: None,
            shift,
            live: state.live.as_ref().map(|entry| entry.id.as_str()),
            was: &plan.was,
            calls: &plan.calls,
            load: &plan.load,
            from: Some(&self.own),
            dry: false,
            exact: plan.exact,
            makes: &plan.makes,
            enough: &enough,
        };
        let entries = change(&swap, entry, |entry| {
            let entry = Entry { released_at: now(), ..entry.clone() };
            let local = Local { entry, place: place(&self.target), written: written.clone(), memory: self.runner.memory() };
            fs::write(kept.join(LOCAL), serde_json::to_vec_pretty(&local)?)?;
            fs::create_dir_all(&releases)?;
            let place = releases.join(&release.id);
            // From an earlier try that didn't work.
            let _ = fs::remove_dir_all(&place);
            Ok(fs::rename(&kept, &place)?)
        })?;
        let entry = entries.iter().find(|entry| entry.id == release.id).cloned().context("The new release isn't in the list")?;
        forget(&releases, &entries, &entry);

        // It's out. Whatever goes wrong from here on doesn't change that.
        let mut after = After::default();
        let left = lock(&self.bench).bring_back();
        if !left.is_empty() {
            let left: Vec<&str> = left.iter().map(String::as_str).collect();
            after.notes.push(format!("The steps also wrote in {}, but that changed meanwhile. So it stayed the way it is.", some(&left)));
        }
        let last = self.pipeline.steps.iter().filter(|step| step.only_release).map(|step| step.name.as_str());
        let mut last = last.collect::<Vec<_>>().into_iter();
        let mut done = Vec::new();
        while let Some(step) = last.next() {
            let name = self.target.setting("dbname").or(self.target.setting("user")).unwrap_or("postgres").to_string();
            let failed = self.runner.for_real(step, &self.target, &name, shift).unwrap_or_else(|why| Some(format!("{why:#}")));
            if let Some(why) = failed {
                let rest: Vec<&str> = last.collect();
                let rest = if rest.is_empty() { String::new() } else { format!(" So {} didn't run.", rest.join(", ")) };
                after.problems.push(format!("The release is out, but the step {step} didn't get to the end. {}{rest}", sentence(&why)));
                break;
            }
            done.push(step);
        }
        if !done.is_empty() {
            after.notes.push(format!("After that, {} ran in production.", some(&done)));
        }
        Ok((entry, after))
    }
}

/// Throws away what's known here about releases that can't become the live one again. The code of every deploy stays.
fn forget(releases: &Path, entries: &[Entry], last: &Entry) {
    let known: Vec<&str> = standing(entries, &last.project, &last.target).iter().map(|entry| entry.id.as_str()).collect();
    for folder in fs::read_dir(releases).into_iter().flatten().flatten().filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir())) {
        let folder = folder.path();
        let Ok(local) = Local::read(&folder) else { continue };
        let ours = local.entry.project == last.project && local.entry.target == last.target && local.entry.number < last.number;
        let older = local.entry.number + 10 < last.number;
        if ours && older && !folder.join("project").is_dir() && !known.iter().rev().take(5).any(|id| folder.ends_with(id)) {
            let _ = fs::remove_dir_all(&folder);
        }
    }
}

pub(super) fn history(root: &Path, target: &str) -> Result<Vec<Line>> {
    let Known { project, target: address, entries } = known(root, target)?;
    let standing: Vec<u64> = standing(&entries, &project, target).iter().map(|entry| entry.number).collect();
    let mut client = address.connect(None)?;
    let last = entries.iter().find(|entry| Some(&entry.number) == standing.last());
    let undo = last.map(|entry| record(&mut client, entry)).transpose()?.flatten().is_some();
    let lines = entries.into_iter().rev().filter(|entry| entry.project == project && entry.target == target).map(|entry| {
        let live = standing.last() == Some(&entry.number);
        let undone = entry.what != What::Undo && !standing.contains(&entry.number);
        Line { live, undone, undo: live && undo, blind: false, entry }
    });
    Ok(lines.collect())
}

/// The last release, as long as it can be undone.
fn last(root: &Path, target: &str) -> Result<(Address, Entry)> {
    let Known { project, target: address, entries } = known(root, target)?;
    let entry = standing(&entries, &project, target).last().copied().cloned();
    let entry = entry.with_context(|| format!("There is no release of {project} in {target} to undo."))?;
    if record(&mut address.connect(None)?, &entry)?.is_none() {
        bail!(production::postgres::gone(&entry));
    }
    Ok((address, entry))
}

pub(super) fn undoable(root: &Path, target: &str) -> Result<Line> {
    let (_, entry) = last(root, target)?;
    Ok(Line { entry, live: true, undone: false, undo: true, blind: false })
}

pub(super) fn take_back(pad: &Pad, shift: &Shift, target: &str, id: &str) -> Result<Entry> {
    let (address, past) = last(&pad.root, target)?;
    if past.id != id {
        bail!("That release isn't the last one any more. Release {} of {} is.", past.number, past.moment);
    }
    let enough = |program: Option<&str>| pad.waits(shift, program);
    undo(&address, &past, new_id()?, shift, &enough)?.pop().context("The list of releases is empty")
}
