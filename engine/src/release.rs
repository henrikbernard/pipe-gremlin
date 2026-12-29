//! A release: the project built next to production, so that it's clear what would change before anything
//! does.

mod dbt;
mod files;
mod own;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{ErrorKind, Write},
    ops::Deref,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex, OnceLock},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow, bail};
use duckdb::Connection;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::sync::broadcast;

use crate::{
    attack::{self, Outcome},
    engine::Engine,
    floor::{CheckStatus, Events, Factory, NodeState, Purpose, RaidRequest, RunRequest, Shift, Shifts, Status, Stopped, guarded},
    jinja::{Relation, quote_ident},
    pipeline,
    production::{self, BEFORE, Entry, Goal, Outdated, Past, Place, Record, Shape, Step, Swap, UNTOUCHED, What, place, title},
    project::{JOURNAL, Kind, Node, Output, Profile, Project, RELEASE, Site, leads_to},
    runner::Runner,
    warehouse::{Annex, Column, Lease, Patience, Warehouse, count, lock, own_folder, refuse_link, within_limit},
};

/// How long the gremlin gets to attack a release.
const RAID_TIME: Duration = Duration::from_secs(5 * 60);
/// How long someone can wait before confirming a release.
pub const HOLD: Duration = Duration::from_secs(60 * 60);
/// How long finding out what's different may take, for all tables together. After that, only the number of
/// rows is shown.
const DETAILS: Duration = Duration::from_secs(60);

/// What helps when a project with gremlin.yml has nowhere to go.
pub const NO_TARGETS: &str =
    "gremlin.yml has no targets yet. Add \"targets: {prod: PROD_DB}\", with the name of the setting that leads to production.";

/// What someone wants to release.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Wish {
    /// The name of an output in profiles.yml, or of a target in gremlin.yml.
    pub target: String,
    /// The number of an earlier release, to use that version of the project again.
    pub from: Option<u64>,
    /// Build incremental tables from scratch. With someone's own code, that's every table.
    pub full_refresh: bool,
    /// Whether the gremlin stays away from it.
    pub no_attacks: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// There is no release.
    #[default]
    Empty,
    Building,
    Comparing,
    Attacking,
    /// It can go out as soon as someone confirms it.
    Ready,
    /// Production already has this version and everything in it, so there's nothing to send.
    Settled,
    /// It's only there to look at.
    Blocked,
    /// On its way to production. Nobody can stop it now.
    Leaving,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    New,
    Changed,
    /// The same rows in another order.
    Shuffled,
    Same,
    /// The code throws it away.
    Gone,
}

/// What a release or a try does to one table or view.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Cargo {
    /// The id of the machine that makes it.
    pub node: String,
    pub name: String,
    pub kind: Kind,
    pub change: Change,
    /// How many rows there are now, and how many there will be.
    pub before: Option<u64>,
    pub after: Option<u64>,
    /// Rows that are only in the new version, and only in the old one. A row that changed counts as both.
    pub arriving: Option<u64>,
    pub leaving: Option<u64>,
    pub added: Vec<Column>,
    pub gone: Vec<Column>,
    /// The name of a column, the type it had and the type it gets.
    pub retyped: Vec<[String; 3]>,
    /// The columns that have other values, when there are as many rows as before.
    pub values: Vec<String>,
    /// Whether nothing differs by more than a millionth. Adding up fractions in another order does that.
    pub tiny: bool,
    /// Indexes, comments and rules that the new version doesn't have.
    pub lost: Vec<String>,
}

/// An attack that nothing stopped.
#[derive(Clone, Debug, Serialize)]
pub struct Hole {
    pub node: String,
    pub attack: String,
    pub text: String,
}

/// Everything there is to know about the release that's on the pad.
#[derive(Clone, Debug, Default, Serialize)]
pub struct State {
    pub stage: Stage,
    /// Stands for this one rehearsal. A confirmation is only good for this one.
    pub id: String,
    pub target: String,
    pub what: What,
    /// The number of the release that this version of the project comes from. None for the files on disk.
    pub from: Option<u64>,
    /// What else someone asked for, to do the same again.
    pub full_refresh: bool,
    pub no_attacks: bool,
    /// The file of the production database, and whether it doesn't exist yet. For a Postgres, it's the server and the database.
    pub file: String,
    pub fresh: bool,
    /// The release that's in production now.
    pub live: Option<Entry>,
    /// Why this can't go out.
    pub problems: Vec<String>,
    /// What's good to know before it does.
    pub notes: Vec<String>,
    pub cargo: Vec<Cargo>,
    /// What changes besides tables and views, in words: functions, for example.
    pub also: Vec<String>,
    /// What else is in the same schemas. The project doesn't make or read it, and it stays the way it is.
    pub others: Vec<String>,
    /// How many attacks the gremlin tried, and which ones got through.
    pub attacks: u64,
    pub holes: Vec<Hole>,
    /// Until when it can be confirmed, in seconds since 1970. After that, it's thrown away.
    pub until: Option<u64>,
    /// The program that Gremlin is waiting for, and what that's doing with the database.
    pub waiting: Option<String>,
    /// What Gremlin last did to production, until there's something new here.
    pub last: Option<Entry>,
}

impl State {
    /// Whether production will be any different.
    pub fn changes(&self) -> bool {
        self.cargo.iter().any(|item| item.change != Change::Same) || !self.also.is_empty()
    }

    /// Whether it says something about the project and production that's only true as long as nothing there changes.
    fn stands(&self) -> bool {
        matches!(self.stage, Stage::Ready | Stage::Settled)
    }

    fn block(&mut self, why: &Outdated) {
        // Whoever is on its way to production finds out by themselves.
        if self.stage != Stage::Leaving {
            self.stage = Stage::Blocked;
            self.problems.push(why.to_string());
        }
    }
}

/// A rehearsal. Everything it made is gone when this is.
pub struct Release {
    id: String,
    what: What,
    /// Builds the project next to production.
    pub engine: Arc<dyn Factory>,
    /// The files it was made of.
    files: PathBuf,
    /// The deploy that these files are from. None for a copy of the files on disk.
    earlier: Option<Entry>,
    git_commit: Option<String>,
    /// When it's too old to go to production.
    until: OnceLock<(Instant, u64)>,
    // In this order: a database has to be closed before its folder goes.
    cast: Cast,
    room: Room,
}

/// What's different for every kind of project.
enum Cast {
    /// dbt on DuckDB.
    Dbt(Box<Model>),
    /// Someone's own code on Postgres, or their dbt.
    Own(Box<own::Rehearsal>),
}

/// A rehearsal of a dbt project on DuckDB.
struct Model {
    engine: Arc<Engine>,
    /// The same project, with the names that everything has in production.
    real: Project,
    files_hash: String,
    /// What has to happen in production, and the format of its file if there isn't one yet.
    plan: OnceLock<(Vec<Step>, String)>,
    _database: Annex,
}

/// A private folder for one rehearsal, or for one try. It stays locked for as long as it's in use, so another Gremlin can
/// tell when it was left behind by one that ended badly.
pub(crate) struct Room {
    pub id: String,
    pub path: PathBuf,
    _lock: fs::File,
}

impl Room {
    pub fn new(root: &Path) -> Result<Self> {
        let all = own_folder(root)?.join("rehearsals");
        fs::create_dir_all(&all)?;
        // Between making a folder and locking it, someone else could take it for an old one. A project from
        // someone else can come with anything in here, also with a link to a file that matters.
        let door = all.join("door");
        refuse_link(&door)?;
        let door = fs::OpenOptions::new().write(true).create(true).truncate(false).open(door)?;
        door.lock()?;
        for entry in fs::read_dir(&all)?.flatten().filter(|entry| entry.file_name().to_str().is_some_and(production::is_id)) {
            if left_behind(&entry.path()) {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
        let id = new_id()?;
        let path = all.join(&id);
        fs::create_dir(&path).with_context(|| format!("Can't create {}", path.display()))?;
        let lock = fs::File::create(path.join("lock"))?;
        lock.lock()?;
        Ok(Self { id, path, _lock: lock })
    }
}

/// Whether nobody uses the folder of a rehearsal any more.
fn left_behind(folder: &Path) -> bool {
    let lock = folder.join("lock");
    match fs::symlink_metadata(&lock) {
        Ok(about) => about.is_file() && fs::File::open(&lock).is_ok_and(|lock| lock.try_lock().is_ok()),
        // It ended before it had one.
        Err(error) => error.kind() == ErrorKind::NotFound,
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub fn new_id() -> Result<String> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("No secure random numbers: {e}"))?;
    Ok(production::hex(&bytes))
}

/// Copies every file of the project, so that nothing can change while it's being built and looked at. A copy is as old as the real
/// file, because that's how a large seed shows that it's still the same.
pub(crate) fn freeze(root: &Path, to: &Path) -> Result<()> {
    for file in Project::files(root)? {
        let (from, copy) = (root.join(&file), to.join(&file));
        fs::create_dir_all(copy.parent().unwrap_or(to))?;
        fs::copy(&from, &copy).with_context(|| format!("Can't copy {}", file.display()))?;
        // Windows only lets someone who can write in a file say how old it is.
        let copy = || fs::File::options().write(true).open(&copy).or_else(|_| fs::File::open(&copy));
        let age = || copy()?.set_modified(fs::metadata(&from)?.modified()?);
        // Without it, a seed only seems to have changed.
        let _ = age();
    }
    Ok(())
}

pub(crate) fn unchanged(root: &Path, copy: &Path) -> Result<bool> {
    let files = Project::files(root)?;
    let same = |file: &PathBuf| Ok(fs::read(root.join(file))? == fs::read(copy.join(file))?);
    Ok(files == Project::files(copy)? && files.iter().map(same).collect::<Result<Vec<bool>>>()?.into_iter().all(|same| same))
}

/// Stands for every file of a project, down to the last byte.
fn hash_files(root: &Path) -> Result<String> {
    let mut all = Sha256::new();
    for file in Project::files(root)? {
        let bytes = fs::read(root.join(&file))?;
        // With the size of both, so nothing can move from one to the next.
        for part in [file.to_string_lossy().as_bytes(), &bytes] {
            all.update((part.len() as u64).to_le_bytes());
            all.update(part);
        }
    }
    Ok(production::hex(&all.finalize()))
}

/// What git says about a project, if it's there and knows it.
fn git(root: &Path, args: &[&str], input: &str) -> Option<String> {
    let mut command = Command::new("git");
    command.arg("-C").arg(root).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    // Only this folder counts, and nothing is fetched. These commands also run no code from its settings.
    command.env("GIT_NO_LAZY_FETCH", "1").env("GIT_OPTIONAL_LOCKS", "0");
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        command.env_remove(name);
    }
    let mut child = command.spawn().ok()?;
    let mut stdin = child.stdin.take()?;
    let input = input.to_string();
    // At the same time, because git can start to answer before it has read everything.
    let writer = thread::spawn(move || stdin.write_all(input.as_bytes()));
    let output = child.wait_with_output().ok()?;
    let _ = writer.join();
    output.status.success().then(|| String::from_utf8(output.stdout).ok())?
}

/// The commit that a copy of the project is from. Ends in a plus when some of the files are different.
fn git_commit(root: &Path, copy: &Path) -> Option<String> {
    let counts = |path: &str| [".sql", ".yml", ".yaml", ".csv", ".py"].iter().any(|end| path.ends_with(end));
    commit_of(root, copy, &Project::files(copy).ok()?, &counts)
}

/// The same for these files. `counts` says which other ones would be missed if they're gone.
fn commit_of(root: &Path, copy: &Path, files: &[PathBuf], counts: &dyn Fn(&str) -> bool) -> Option<String> {
    let commit = git(root, &["rev-parse", "--short=12", "--verify", "HEAD"], "")?.trim().to_string();
    let tree = git(root, &["ls-tree", "-r", "-z", "HEAD"], "")?;
    let known: BTreeMap<&str, &str> = tree
        .split('\0')
        .filter_map(|line| line.split_once('\t'))
        .filter_map(|(about, path)| Some((path, about.split(' ').nth(2)?)))
        .collect();
    let paths: Vec<String> = files.iter().map(|file| copy.join(file).to_string_lossy().into_owned()).collect();
    if paths.iter().any(|path| path.contains('\n')) {
        return Some(commit + "+");
    }
    let hashes = git(root, &["hash-object", "--no-filters", "--stdin-paths"], &(paths.join("\n") + "\n"))?;
    let same = |(file, hash): (&PathBuf, &str)| known.get(file.to_string_lossy().as_ref()) == Some(&hash);
    let clean = hashes.lines().count() == files.len() && files.iter().zip(hashes.lines()).all(same);
    // A model that was thrown away isn't in the copy, so nothing above misses it.
    let gone = |path: &&str| counts(path) && !root.join(path).exists();
    Some(if clean && !known.keys().any(gone) { commit } else { commit + "+" })
}

/// Where releases are made. There is room for one at a time.
pub struct Pad {
    root: PathBuf,
    shifts: Shifts,
    events: Events,
    stand: Mutex<Stand>,
    yard: Yard,
    pub hold: Duration,
}

/// What it takes to make a release of every kind of project.
enum Yard {
    Dbt {
        warehouse: Arc<Warehouse>,
        /// For whatever doesn't fit in memory, when there is no workshop.
        spill: Mutex<Option<Room>>,
    },
    /// Someone's own code, or their dbt. Everything else is in Postgres.
    Own,
}

/// Releases of a dbt project on DuckDB.
struct Dbt<'a> {
    pad: &'a Pad,
    warehouse: &'a Arc<Warehouse>,
}

#[derive(Default)]
struct Stand {
    state: State,
    release: Option<Arc<Release>>,
}

impl Pad {
    /// Next to a workshop. Only one of the two works at a time.
    pub fn beside(engine: &Engine) -> Self {
        let (warehouse, shifts, events) = engine.shared();
        let yard = Yard::Dbt { warehouse, spill: Mutex::default() };
        Self { root: engine.root.clone(), shifts, events, stand: Mutex::default(), yard, hold: HOLD }
    }

    /// The same for someone's own code, or their dbt.
    pub fn beside_own(runner: &Runner) -> Self {
        let (shifts, events) = (runner.shifts.clone(), runner.events.clone());
        Self { root: runner.root.clone(), shifts, events, stand: Mutex::default(), yard: Yard::Own, hold: HOLD }
    }

    /// Without a workshop, which may be open somewhere else.
    pub fn alone(root: &Path) -> Result<Self> {
        let root = root.canonicalize().with_context(|| format!("There is no folder {}", root.display()))?;
        let yard = if pipeline::exists(&root) {
            Yard::Own
        } else {
            Project::expect(&root)?;
            let room = Room::new(&root)?;
            let warehouse = Arc::new(Warehouse::without_workshop(&root, &room.path)?);
            Yard::Dbt { warehouse, spill: Mutex::new(Some(room)) }
        };
        let (shifts, events) = (Shifts::default(), broadcast::channel(4096).0);
        Ok(Self { root, shifts, events, stand: Mutex::default(), yard, hold: HOLD })
    }

    /// Everywhere that a release can go.
    pub fn targets(&self) -> Result<Vec<Output>> {
        match self.yard {
            Yard::Dbt { .. } => Project::databases(&self.root),
            Yard::Own => own::targets(&self.root),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<str>> {
        self.events.subscribe()
    }

    pub fn start(&self) -> Result<Arc<Shift>> {
        self.shifts.start(Purpose::Release)
    }

    /// Returns whether there was anything to stop.
    pub fn stop(&self) -> bool {
        self.shifts.stop()
    }

    pub fn state(&self) -> State {
        lock(&self.stand).state.clone()
    }

    pub fn event(&self) -> serde_json::Value {
        json!({"type": "pad", "pad": lock(&self.stand).state})
    }

    /// The release that's being made or that's ready.
    pub fn release(&self) -> Option<Arc<Release>> {
        lock(&self.stand).release.clone()
    }

    fn tell<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let mut stand = lock(&self.stand);
        let result = change(&mut stand.state);
        // Sent while locked, so events arrive in the order things happened.
        let _ = self.events.send(json!({"type": "pad", "pad": stand.state}).to_string().into());
        result
    }

    /// Says once more how things are.
    pub fn announce(&self) {
        self.tell(|_| ());
    }

    /// The release that someone is looking at, as long as it's there.
    pub fn this_release(&self, id: &str) -> Result<Arc<Release>> {
        self.release().filter(|release| release.id == id).context("That release isn't on the launch pad any more")
    }

    /// A few of the rows that a release would change in one table.
    pub fn examples(&self, id: &str, node: &str) -> Result<attack::Change> {
        let release = self.this_release(id)?;
        match (&release.cast, &self.yard) {
            (Cast::Own(rehearsal), _) => rehearsal.examples(node),
            (Cast::Dbt(model), Yard::Dbt { warehouse, .. }) => model.examples(warehouse, node),
            (Cast::Dbt(_), Yard::Own) => bail!("That release isn't from this project"),
        }
    }

    /// Takes the release off the pad, and waits for whoever is still looking at it.
    fn clear(&self) {
        let release = lock(&self.stand).release.take();
        while release.as_ref().is_some_and(|release| Arc::strong_count(release) > 1) {
            thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn discard(&self) {
        self.clear();
        self.tell(|state| *state = State::default());
    }

    /// Cleans up before the program ends. What's left would be a copy of real data.
    pub fn close(&self) {
        self.shifts.close();
        self.discard();
        if let Yard::Dbt { spill, .. } = &self.yard {
            drop(lock(spill).take());
        }
    }

    /// Someone edited the project. A release that was made from the old files can't go out any more,
    /// and production doesn't have everything any more.
    pub fn project_changed(&self) {
        let stands = |state: &State, release: &Release| state.id == release.id && state.stands();
        let release = self.release().filter(|release| release.earlier.is_none() && stands(&self.state(), release));
        if let Some(release) = release.filter(|release| !release.is_current(&self.root)) {
            // Reading all those files takes a moment, and there can be another release by then.
            self.tell(|state| {
                if stands(state, &release) {
                    state.block(&Outdated(vec!["The project".into()]));
                }
            });
        }
    }

    /// Throws away a release that nobody confirmed in time. It takes up as much room as the real thing.
    pub fn tidy(&self) {
        let old = || {
            matches!(self.state().stage, Stage::Ready | Stage::Settled | Stage::Blocked)
                && self.release().is_some_and(|release| release.expired())
        };
        // Only while nothing else goes on, it's still the same one when it's thrown away.
        if old()
            && let Ok(_shift) = self.start()
            && old()
        {
            self.discard();
        }
    }

    /// Builds a release and finds out what it would change. Returns when that's clear.
    pub fn rehearse(&self, shift: Arc<Shift>, wish: &Wish, what: What) -> Result<State> {
        self.clear();
        let Wish { target, full_refresh, no_attacks, .. } = wish.clone();
        self.tell(|state| *state = State { stage: Stage::Building, target, what, full_refresh, no_attacks, ..State::default() });
        let result = with_room(|| match &self.yard {
            Yard::Dbt { warehouse, .. } => Dbt { pad: self, warehouse }.prepare(&shift, wish, what),
            Yard::Own => own::prepare(self, &shift, wish, what),
        });
        // Whatever went wrong after that, went wrong because of it.
        let result = if shift.cancelled() && result.is_err() { Err(Stopped.into()) } else { result };
        let until = now() + self.hold.as_secs();
        match self.release().filter(|_| result.is_ok()) {
            Some(release) => drop(release.until.set((Instant::now() + self.hold, until))),
            None => self.clear(),
        }
        let state = self.tell(|state| {
            match &result {
                Ok(stage) => (state.stage, state.until) = (*stage, (*stage == Stage::Ready).then_some(until)),
                Err(_) => *state = State::default(),
            }
            // Whoever hears that it's done may want to go on right away, but not before this is over.
            drop(shift);
            state.clone()
        });
        result.map(|_| state)
    }

    /// Tells everyone which program is in the way. Says whether someone got tired of waiting for it.
    fn waits(&self, shift: &Shift, program: Option<&str>) -> bool {
        let doing = match self.yard {
            Yard::Dbt { .. } => "has the database open",
            Yard::Own => "is using the same tables",
        };
        let waiting = program.map(|program| format!("{program}, which {doing}"));
        if self.state().waiting != waiting {
            self.tell(|state| state.waiting = waiting);
        }
        shift.cancelled()
    }

    fn releases(&self) -> PathBuf {
        self.root.join(".gremlin/releases")
    }

    /// Puts the release in production, once someone typed the name of the target.
    pub fn launch(&self, shift: Arc<Shift>, id: &str, name: &str) -> Result<Entry> {
        let release = self.release().filter(|release| release.id == id && self.state().stage == Stage::Ready);
        let release = release.context("That release isn't there any more. Rehearse it again.")?;
        typed(name, &self.state().target)?;
        if release.expired() {
            drop(release);
            self.discard();
            bail!("This rehearsal is more than an hour old, and production may have moved on. Rehearse it again.");
        }
        self.send(shift, release)
    }

    /// Does the same work every day: the version that's live, with today's raw data. Nothing to confirm,
    /// because that already happened when this version was deployed. Returns nothing when production
    /// already has all of it.
    pub fn refresh(&self, shift: Arc<Shift>, target: &str) -> Result<(State, Option<Entry>)> {
        let wish = Wish { target: target.into(), ..Wish::default() };
        // It's one thing from start to finish, so whoever stops it always stops all of it.
        let state = self.rehearse(shift.clone(), &wish, What::Refresh)?;
        // Nobody confirmed any other release.
        let release = self.release().filter(|release| release.id == state.id && state.stage == Stage::Ready);
        let entry = release.map(|release| self.send(shift, release)).transpose()?;
        Ok((state, entry))
    }

    fn send(&self, shift: Arc<Shift>, release: Arc<Release>) -> Result<Entry> {
        self.tell(|state| state.stage = Stage::Leaving);
        let state = self.state();
        let result = with_room(|| match (&release.cast, &self.yard) {
            (Cast::Own(rehearsal), _) => rehearsal.send(&release, self, &shift, &state),
            (Cast::Dbt(model), Yard::Dbt { warehouse, .. }) => {
                model.send(&release, &Dbt { pad: self, warehouse }, &shift, &state).map(|entry| (entry, After::default()))
            }
            (Cast::Dbt(_), Yard::Own) => bail!("That release isn't from this project"),
        });
        drop(release);
        if result.is_ok() {
            self.clear();
        }
        self.tell(|state| {
            match &result {
                Ok((entry, after)) => {
                    let After { problems, notes } = after.clone();
                    *state = State { last: Some(entry.clone()), problems, notes, ..State::default() };
                }
                Err(error) => {
                    // Nothing happened, so it can still go.
                    (state.stage, state.waiting) = (Stage::Ready, None);
                    if let Some(why) = error.downcast_ref::<Outdated>() {
                        state.block(why);
                    }
                }
            }
            drop(shift);
        });
        result.map(|(entry, _)| entry)
    }

    /// Every release of this project to a target, the newest first.
    pub fn history(&self, target: &str) -> Result<Vec<Line>> {
        match &self.yard {
            Yard::Dbt { warehouse, .. } => Dbt { pad: self, warehouse }.history(target),
            Yard::Own => own::history(&self.root, target),
        }
    }

    /// The release that an undo would take back, or why nothing can be.
    pub fn undoable(&self, shift: &Shift, target: &str) -> Result<Line> {
        match &self.yard {
            Yard::Dbt { warehouse, .. } => Dbt { pad: self, warehouse }.undoable(shift, target),
            Yard::Own => own::undoable(&self.root, target),
        }
    }

    /// Puts back what was in production before the last release. `id` is the release that whoever confirmed
    /// this was looking at.
    pub fn undo(&self, shift: Arc<Shift>, target: &str, id: &str, name: &str) -> Result<Entry> {
        typed(name, target)?;
        let entry = with_room(|| match &self.yard {
            Yard::Dbt { warehouse, .. } => Dbt { pad: self, warehouse }.undo(&shift, target, id),
            Yard::Own => own::take_back(self, &shift, target, id),
        })?;
        self.tell(|state| {
            state.last = Some(entry.clone());
            if state.stage == Stage::default() {
                // Those were about the release that's gone now.
                (state.problems, state.notes) = Default::default();
            }
            if state.target == target && state.stands() {
                state.block(&Outdated(entry.tables.clone()));
            }
            drop(shift);
        });
        Ok(entry)
    }

    /// Lets the gremlin loose on every raw table of a release. `raid` attacks one of them, until some moment.
    fn attack(&self, shift: &Shift, engine: &dyn Factory, raw: Vec<&Node>, raid: &dyn Fn(&str, Instant) -> Result<()>) {
        let until = Instant::now() + RAID_TIME;
        let mut left = Vec::new();
        for node in raw {
            if shift.cancelled() || Instant::now() > until {
                left.push(node.name.as_str());
                continue;
            }
            let raid = raid(&node.id, until);
            let (reports, unclear) = (engine.reports(&node.id).0, engine.unclear(&node.id));
            let through = reports.iter().filter(|r| matches!(r.verdict.outcome, Outcome::Missed | Outcome::TooLate));
            let holes: Vec<Hole> = through
                .map(|r| Hole { node: node.id.clone(), attack: r.attack.id.clone(), text: format!("{}: {}", node.name, r.attack.text) })
                .collect();
            self.tell(|state| {
                state.attacks += reports.len() as u64;
                state.holes.extend(holes);
                if !unclear.is_empty() {
                    let list: Vec<&str> = unclear.iter().map(|unclear| unclear.attack.text.as_str()).collect();
                    state.notes.push(format!(
                        "The gremlin can't tell what these attacks on {} would do: {}. \"gremlin attack\" says why.",
                        node.name,
                        some(&list)
                    ));
                }
                if let Err(why) = raid {
                    state.notes.push(format!("The gremlin couldn't attack {}. {why:#}", node.name));
                }
            });
        }
        if !left.is_empty() {
            let why = if shift.cancelled() { "The gremlin was stopped" } else { "The gremlin ran out of time" };
            self.tell(|state| state.notes.push(format!("{why}, so it didn't attack {}.", left.join(", "))));
        }
    }
}

impl Deref for Dbt<'_> {
    type Target = Pad;

    fn deref(&self) -> &Pad {
        self.pad
    }
}

impl Dbt<'_> {
    fn prepare(&self, shift: &Arc<Shift>, wish: &Wish, what: What) -> Result<Stage> {
        let room = Room::new(&self.root)?;
        let site = |files: PathBuf| Site { root: self.root.clone(), files, target: Some(wish.target.clone()), home: Some(RELEASE) };
        let files = room.path.join("project");
        let earlier = if what == What::Deploy && wish.from.is_none() {
            pick(&Project::databases(&self.root)?, &wish.target)?;
            freeze(&self.root, &files)?;
            None
        } else {
            let (saved, deploy, live) = self.earlier(shift, wish)?;
            freeze(&saved, &files)?;
            Some((deploy, live))
        };
        let files_hash = hash_files(&files)?;
        let git_commit = match &earlier {
            // Someone confirmed that version, and not what became of it.
            Some((deploy, _)) if deploy.files_hash.as_ref() != Some(&files_hash) => bail!(
                "Something changed the files in {} after release {}, so that's not the version that went out then. Deploy the project again.",
                self.releases().join(&deploy.id).display(),
                deploy.number
            ),
            Some((deploy, _)) => deploy.git_commit.clone(),
            None => git_commit(&self.root, &files),
        };
        let database = self.warehouse.annex(RELEASE, &room.path.join("release.duckdb"), "")?;
        let engine = Arc::new(Engine::for_release(
            site(files.clone()),
            self.warehouse.clone(),
            &room.path,
            self.shifts.clone(),
            self.events.clone(),
        )?);
        let real = Project::load(&Site { home: None, ..site(files.clone()) })?;
        let release = Arc::new(Release {
            id: room.id.clone(),
            what,
            engine: engine.clone(),
            files,
            earlier: earlier.as_ref().map(|(deploy, _)| deploy.clone()),
            git_commit,
            until: OnceLock::new(),
            cast: Cast::Dbt(Box::new(Model { engine: engine.clone(), real, files_hash, plan: OnceLock::new(), _database: database })),
            room,
        });
        let Cast::Dbt(model) = &release.cast else { unreachable!("It was made right here") };
        let live = earlier.and_then(|(_, live)| live);
        let project = engine.project();
        let production = project.profile.place()?;
        let file = production.strip_prefix(&self.root).unwrap_or(production).to_string_lossy().into_owned();
        lock(&self.stand).release = Some(release.clone());
        self.tell(|state| {
            state.id = release.id.clone();
            state.from = release.earlier.as_ref().map(|entry| entry.number);
            state.file = file;
            state.fresh = !production.exists();
        });
        engine.publish(engine.snapshot());

        let conn = engine.connect()?;
        let mut problems = project.obstacles.clone();
        problems.extend(name_matters(&conn, &project, &model.real));
        problems.extend(live.as_ref().and_then(|live| goes_elsewhere(&project, &live.record)));
        if !production.parent().is_none_or(Path::is_dir) {
            problems.push(format!("The folder of {} doesn't exist.", production.display()));
        }
        if !problems.is_empty() {
            self.tell(|state| state.problems = problems);
            return Ok(Stage::Blocked);
        }

        // Nothing in production changes for as long as this is open, so what's compared below is what the
        // release was made from.
        let lease = self.read(shift, &project.profile)?;
        shift.watch(std::slice::from_ref(&conn));
        let mut there = There::look(&conn, &project)?;
        if live.is_some_and(|live| there.live.as_ref().is_none_or(|now| now.id != live.entry.id)) {
            bail!("Something else was released or undone just now, so this isn't about the version that's live any more. Try again.");
        }
        self.tell(|state| state.live.clone_from(&there.live));
        let by_name = by_full_name(&conn, &project, &there.database);
        let stale = |wrong: &dyn Fn(&Node) -> bool, why: &str| -> Vec<String> {
            let pairs = by_name.iter().filter(|(_, table)| wrong(table));
            let text = |(node, table): &(&Node, &Node)| {
                let table = table.relation.as_ref().map(title).unwrap_or_default();
                format!("{} reads {table} by its full name, {why}. Use ref() for what this project makes.", node.name)
            };
            pairs.map(text).collect()
        };
        let there_now = |table: &Node| table.relation.as_ref().is_some_and(|r| there.shapes.contains_key(&place(&r.schema, &r.name)));
        let problems = stale(&|table| !there_now(table), "and production doesn't have that yet");
        if !problems.is_empty() {
            self.tell(|state| state.problems = problems);
            return Ok(Stage::Blocked);
        }
        let request = RunRequest { full_refresh: wish.full_refresh, ..RunRequest::default() };
        shift.unless_stopped(engine.execute(engine.plan_in(shift.clone(), &request)?))?;
        let (problems, notes) = findings(project.nodes.iter(), &engine.states());
        let blocked = !problems.is_empty();
        self.tell(|state| (state.problems, state.notes) = (problems, notes));
        if blocked {
            return Ok(Stage::Blocked);
        }

        self.tell(|state| state.stage = Stage::Comparing);
        shift.watch(std::slice::from_ref(&conn));
        // Then DuckDB knows how large every table is. It's no problem if someone is just looking at one.
        let _ = conn.execute_batch(&format!("CHECKPOINT {RELEASE}"));
        // Something about production itself is in the way.
        let refuse = |why: anyhow::Error| {
            shift.unless_stopped(Ok(()))?;
            let why = format!("{why:#}");
            self.tell(|state| state.problems.push(if why.ends_with('.') { why } else { why + "." }));
            Ok(Stage::Blocked)
        };
        let views = || made(&project).filter(|(node, _)| node.kind == Kind::View);
        let functions = production::functions(&conn, &there.database)?;
        let misread = |node: &Node| production::misread(&conn, &node.compiled, &there.database, &functions);
        let problems: Vec<String> = views().filter_map(|(node, _)| Some(format!("{} {}", node.name, misread(node)?))).collect();
        shift.unless_stopped(Ok(()))?;
        if !problems.is_empty() {
            self.tell(|state| state.problems = problems);
            return Ok(Stage::Blocked);
        }
        let views: Vec<(&Relation, &str)> = views().map(|(node, relation)| (relation, node.compiled.as_str())).collect();
        let draft = match production::draft(self.warehouse, &conn, &there.database, &views, &release.room.path.join("draft.duckdb")) {
            Ok(draft) => draft,
            Err(why) => return refuse(why),
        };
        let (steps, cargo) = shift.unless_stopped(there.compare(&conn, model, draft.queries))?;
        let others = there.others(&project);
        self.tell(|state| (state.cargo, state.others) = (cargo, others));
        let new = renewed(&project, &steps);
        let problems = stale(&|table| new.contains(table.id.as_str()), "so this rehearsal used the one from before this release");
        if !problems.is_empty() {
            self.tell(|state| state.problems = problems);
            return Ok(Stage::Blocked);
        }
        let possible = production::check_space(&conn, &project.profile, &steps, &release.room.path.join(BEFORE));
        if let Err(why) = possible.and_then(|()| production::can_undo(self.warehouse, &there.database, &steps, shift)) {
            return refuse(why);
        }
        let _ = model.plan.set((steps, draft.format));
        drop((conn, lease));
        // From here on, stopping only means that there are no more attacks.
        shift.unless_stopped(Ok(()))?;
        if !self.state().changes() && (what == What::Refresh || self.is_live(&release, there.version.as_ref())) {
            return Ok(Stage::Settled);
        }

        if !wish.no_attacks && what == What::Deploy {
            self.tell(|state| state.stage = Stage::Attacking);
            let raw = project.nodes.iter().filter(|n| matches!(n.kind, Kind::Source | Kind::Seed) && !project.after(&n.id).is_empty());
            self.attack(shift, &*engine, raw.collect(), &|node, until| {
                let _lease = self.read(shift, &project.profile)?;
                let raid = engine.plan_raid_in(shift.clone(), &RaidRequest { node: node.into(), attacks: Vec::new() }, Some(until))?;
                engine.execute_raid(raid).map(drop)
            });
        }
        Ok(Stage::Ready)
    }

    /// Opens production to read it, and waits a while for another program that's writing in it.
    fn read(&self, shift: &Shift, profile: &Profile) -> Result<Lease<'_>> {
        let enough = |program: Option<&str>| self.waits(shift, program);
        production::opened(self.warehouse.lease_patiently(&profile.databases, &enough)?, profile)
    }

    /// Whether production already has this version of the project. `version` is the deploy that brought the
    /// one that's live.
    fn is_live(&self, release: &Release, version: Option<&Entry>) -> bool {
        let Some(version) = version else { return false };
        if let Some(entry) = &release.earlier {
            return entry.id == version.id;
        }
        let folder = production::folder_of(&self.releases(), version);
        folder.is_ok_and(|folder| unchanged(&folder.join("project"), &release.files).unwrap_or(false))
    }

    /// The project files of an earlier release, and the deploy that brought them. That's the one with the number
    /// that was asked for. Without a number it's the one that's live now, and then this also says what became of
    /// that: nobody looks at a refresh before it goes out, so it can only do the same again.
    fn earlier(&self, shift: &Shift, wish: &Wish) -> Result<(PathBuf, Entry, Option<Past>)> {
        let (known, trouble) = self.known(&wish.target, |profile| self.read(shift, profile))?;
        let Some(Known { project, entries, .. }) = known else {
            trouble.map_or(Ok(()), Err)?;
            pick(&Project::databases(&self.root)?, &wish.target)?;
            bail!(
                "Nothing was released to {0} from here yet. Start with \"gremlin deploy --target {1}\".",
                wish.target,
                shell_word(&wish.target)
            );
        };
        let standing = production::standing(&entries, &project, &wish.target);
        let entry = match wish.from {
            None => standing.last().copied().with_context(|| format!("There is no release of {project} in {} to refresh.", wish.target))?,
            Some(number) => entries
                .iter()
                .find(|e| e.number == number && e.project == project && e.target == wish.target && e.what != What::Undo)
                .with_context(|| format!("There is no release {number} of {project} in {}.", wish.target))?,
        };
        let deploy = entries.iter().find(|e| e.number == entry.version).unwrap_or(entry);
        // The same files can have gone somewhere else the second time, so this is about the release itself.
        let live = wish.from.is_none().then(|| Past::of(&self.releases(), entry)).transpose()?;
        let files = production::folder_of(&self.releases(), deploy)?.join("project");
        if !files.is_dir() {
            bail!("{}", production::made_elsewhere(deploy));
        }
        Ok((files, deploy.clone(), live))
    }

    /// The project that was last released to this target from here, and everything production knows about
    /// that. The files on disk may be in the middle of an edit, so those don't count. Also says what was
    /// wrong, when profiles.yml doesn't fit a release any more.
    fn known<'a>(&self, target: &str, open: impl Fn(&Profile) -> Result<Lease<'a>>) -> Result<(Option<Known>, Option<anyhow::Error>)> {
        let folders = fs::read_dir(self.releases()).into_iter().flatten().flatten().map(|entry| entry.path());
        let records = folders.filter(|folder| folder.join("project").is_dir()).filter_map(|f| Some((Record::read(&f).ok()?, f)));
        let mut records: Vec<(Record, PathBuf)> = records.filter(|(record, _)| record.entry.target == target).collect();
        records.sort_by_key(|(record, _)| std::cmp::Reverse(record.entry.released_at));
        let (mut seen, mut trouble): (Vec<Known>, _) = (Vec::new(), None);
        for (Record { entry, .. }, folder) in records {
            let site = Site { root: self.root.clone(), files: folder.join("project"), target: Some(target.into()), home: None };
            let profile = match Project::profile(&site) {
                Ok(profile) => profile,
                Err(why) => {
                    trouble.get_or_insert(why);
                    continue;
                }
            };
            let same = |known: &Known| known.project == entry.project && known.profile == profile;
            if !seen.iter().any(same) {
                let entries = self.entries(open(&profile)?, &profile)?;
                seen.push(Known { project: entry.project.clone(), profile: profile.clone(), entries });
            }
            // A release that was cut short leaves a folder as well, but production doesn't know that one.
            let id = folder.file_name().and_then(|name| name.to_str()).unwrap_or_default();
            let listed = |known: &Known| known.entries.iter().any(|other| other.id == id);
            let found = seen.iter().position(|known| same(known) && listed(known));
            if let Some(index) = found {
                return Ok((Some(seen.swap_remove(index)), None));
            }
        }
        Ok((None, trouble))
    }

    fn entries(&self, _lease: Lease<'_>, profile: &Profile) -> Result<Vec<Entry>> {
        production::journal(&self.warehouse.connect()?, profile.main.as_deref().unwrap_or_default())
    }

    fn history(&self, target: &str) -> Result<Vec<Line>> {
        let open = |profile: &Profile| production::opened(self.warehouse.glance(&profile.databases)?, profile);
        let Known { project, profile, entries } = self.journal(target, open)?;
        let standing: Vec<u64> = production::standing(&entries, &project, target).iter().map(|entry| entry.number).collect();
        let past = production::last(&self.releases(), &entries, &project, &profile);
        let blind = past.as_ref().is_ok_and(|past| self.blind(past).unwrap_or(true));
        let lines = entries.into_iter().rev().filter(|entry| entry.project == project && entry.target == target).map(|entry| {
            let undo = past.as_ref().is_ok_and(|past| past.entry.number == entry.number);
            Line {
                live: standing.last() == Some(&entry.number),
                undone: entry.what != What::Undo && !standing.contains(&entry.number),
                undo,
                blind: undo && blind,
                entry,
            }
        });
        Ok(lines.collect())
    }

    /// Whether Gremlin can't tell any more if someone changed what's in the tables of a release.
    fn blind(&self, past: &Past) -> Result<bool> {
        Ok(past.record.duckdb != production::version(&self.warehouse.connect()?)?)
    }

    fn undoable(&self, shift: &Shift, target: &str) -> Result<Line> {
        let Known { project, profile, entries } = self.journal(target, |profile| self.read(shift, profile))?;
        let past = production::last(&self.releases(), &entries, &project, &profile)?;
        Ok(Line { blind: self.blind(&past)?, entry: past.entry, live: true, undone: false, undo: true })
    }

    fn journal<'a>(&self, target: &str, open: impl Fn(&Profile) -> Result<Lease<'a>>) -> Result<Known> {
        if let (Some(known), _) = self.known(target, &open)? {
            return Ok(known);
        }
        // Someone who never released anything from here can still look at what's live.
        pick(&Project::databases(&self.root)?, target)?;
        let profile = Project::profile(&Site { target: Some(target.into()), home: None, ..Site::workshop(&self.root) })?;
        profile.place()?;
        Ok(Known { project: Project::name(&self.root)?, entries: self.entries(open(&profile)?, &profile)?, profile })
    }

    fn undo(&self, shift: &Shift, target: &str, id: &str) -> Result<Entry> {
        let Known { project, profile, entries } = self.journal(target, |profile| self.read(shift, profile))?;
        let past = production::last(&self.releases(), &entries, &project, &profile)?;
        if past.entry.id != id {
            bail!("That release isn't the last one any more. Release {} of {} is.", past.entry.number, past.entry.moment);
        }
        let enough = |program: Option<&str>| self.waits(shift, program);
        let entries = production::undo(self.warehouse, &profile, &past, new_id()?, shift, &enough)?;
        production::forget(&self.releases(), &entries, &project, &profile);
        entries.last().cloned().context("The list of releases is empty")
    }
}

/// A project that has releases, and all of those in the same production database.
struct Known {
    project: String,
    profile: Profile,
    entries: Vec<Entry>,
}

/// How it went after a release was in production.
#[derive(Clone, Debug, Default)]
struct After {
    /// The steps that only run then, and that didn't get to the end.
    problems: Vec<String>,
    notes: Vec<String>,
}

/// A release, and what can be done with it.
#[derive(Clone, Debug, Serialize)]
pub struct Line {
    #[serde(flatten)]
    pub entry: Entry,
    pub live: bool,
    pub undone: bool,
    /// Whether it can be undone right now.
    pub undo: bool,
    /// Whether that would also throw away what someone changed in its tables since then, without noticing.
    /// Another version of DuckDB counts up the values in a table in another way.
    pub blind: bool,
}

/// Finds a target by its name, and says which ones there are when that doesn't work.
fn pick(outputs: &[crate::project::Output], target: &str) -> Result<()> {
    match outputs.iter().find(|output| output.name == target) {
        Some(output) => output.problem.as_ref().map_or(Ok(()), |why| bail!(why.clone())),
        None if outputs.is_empty() => bail!("There is no profiles.yml with a target for this project."),
        None => {
            let names: Vec<&str> = outputs.iter().map(|output| output.name.as_str()).collect();
            bail!("profiles.yml has no target called '{target}'. It has: {}.", names.join(", "))
        }
    }
}

/// Whether someone confirmed something, by typing the name of the target. An empty name takes no typing.
fn typed(name: &str, target: &str) -> Result<()> {
    if target.trim().is_empty() || name.trim() != target.trim() {
        bail!("To confirm, type the name of the target: {target}");
    }
    Ok(())
}

/// A name as one word in a shell, whatever is in it.
pub fn shell_word(text: &str) -> String {
    let plain = |c: char| c.is_alphanumeric() || "_-.,:=@%+/".contains(c);
    if !text.is_empty() && text.chars().all(plain) { text.into() } else { format!("'{}'", text.replace('\'', r"'\''")) }
}

/// Does something on a thread of its own, because a query can be nested so deep that its tree doesn't fit on the
/// stack of a normal one. It only takes up memory once something uses all of this.
pub(crate) fn with_room<T: Send>(work: impl FnOnce() -> Result<T> + Send) -> Result<T> {
    const STACK: usize = 64 << 20;
    thread::scope(|scope| {
        let thread = thread::Builder::new().stack_size(STACK).spawn_scoped(scope, || guarded(work))?;
        thread.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// In a release, the database has another name than in production. That may only matter where a name is
/// used as a name. A project can also ask for it and then do something else.
fn name_matters(conn: &Connection, release: &Project, real: &Project) -> Vec<String> {
    let name = real.profile.main.clone().unwrap_or_default();
    let renamed = |text: &str| text.replace(&quote_ident(RELEASE), &quote_ident(&name)).replace(RELEASE, &name);
    let about = |node: &Node| {
        let sql = |sql: &Result<String, String>| sql.clone().unwrap_or_else(|why| why);
        let mut parts = vec![format!("{:?} {:?}", node.kind, node.parents), node.compiled.clone()];
        parts.extend(node.compiled_next.as_ref().map(sql));
        parts.extend(node.error.clone());
        parts.extend(node.config.iter().map(|(key, value)| format!("{key}: {value}")));
        parts.extend(node.checks.iter().flat_map(|c| [format!("{} {} {:?}", c.name, c.blocking, c.needs), sql(&c.sql)]));
        parts.join("\0")
    };
    const SO: &str = "That's different in a rehearsal, so Gremlin can't show what production would get.";
    let databases: Vec<&str> = release.profile.databases.iter().map(|(alias, _)| alias.as_str()).collect();
    let makes: BTreeSet<Place> = made(release).map(|(_, relation)| place(&relation.schema, &relation.name)).collect();
    if release.nodes.len() != real.nodes.len() {
        return vec![format!("Which tables this project makes depends on the name of its database. {SO}")];
    }
    // What's in a table can say something about its database, but the table itself goes to production as it's
    // called in the rehearsal.
    let called = |node: &Node| node.relation.as_ref().map(|r| (r.schema.clone(), r.name.clone()));
    let odd = release.nodes.iter().zip(&real.nodes).filter_map(|(node, other)| {
        if node.id != other.id || called(node) != called(other) || renamed(&about(node)) != about(other) {
            return Some(format!("{} does something else when its database has another name. {SO}", node.name));
        }
        let checks = node.checks.iter().map(|check| &check.sql);
        let queries = [&node.compiled].into_iter().chain(checks.chain(&node.compiled_next).filter_map(|sql| sql.as_ref().ok()));
        let lost = queries.filter(|sql| !sql.is_empty()).find_map(|sql| {
            if let Some(why) = production::needs_name(conn, sql, RELEASE) {
                return Some(format!("{} {why}. {SO}", node.name));
            }
            let table = renamed(&production::stranger(conn, sql, &databases, &makes)?);
            Some(format!(
                "{} reads {table}, and a rehearsal can't tell where that is. Use source() for raw data, and ref() for what this project makes.",
                node.name
            ))
        });
        // A table goes there with its rows, but a view is made again from this. There, DuckDB leaves out the name
        // of its own database.
        lost.or_else(|| {
            let why = match node.kind {
                Kind::View => production::unclear(conn, &node.compiled, &name, &databases)
                    .or_else(|| production::nameless(conn, &node.compiled, &name)),
                Kind::Table | Kind::Incremental => {
                    let next = node.compiled_next.as_ref().and_then(|sql| sql.as_ref().ok());
                    [&node.compiled].into_iter().chain(next).find_map(|sql| production::nameless(conn, sql, RELEASE))
                }
                _ => None,
            };
            Some(format!("{} {}", node.name, renamed(&why?)))
        })
    });
    odd.collect()
}

/// Every machine that reads something that this project makes by its full name, instead of with ref(), and
/// what that is. In a rehearsal, that's still the one from before the release.
fn by_full_name<'a>(conn: &Connection, project: &'a Project, database: &str) -> Vec<(&'a Node, &'a Node)> {
    let own: BTreeMap<Place, &Node> = made(project).map(|(node, r)| (place(&r.schema, &r.name), node)).collect();
    let places: BTreeSet<Place> = own.keys().cloned().collect();
    let read = |sql: &String| production::reads_by_name(conn, sql, database, &places);
    let found = project.nodes.iter().flat_map(|node| {
        let queries = [&node.compiled].into_iter().chain(node.compiled_next.iter().filter_map(|sql| sql.as_ref().ok()));
        let mut found: BTreeSet<Place> = queries.flat_map(read).collect();
        // While a table is being built, its own name still means the old one. In dbt as well.
        if let Some(relation) = &node.relation {
            found.remove(&place(&relation.schema, &relation.name));
        }
        found.extend(node.checks.iter().filter_map(|check| check.sql.as_ref().ok()).flat_map(read));
        found.into_iter().map(move |place| (node, place))
    });
    found.map(|(node, place)| (node, own[&place])).collect()
}

/// Everything that's different after these steps. That includes a view that stays the same, but reads
/// something that doesn't.
fn renewed<'a>(project: &'a Project, steps: &[Step]) -> BTreeSet<&'a str> {
    let new: BTreeSet<Place> = steps
        .iter()
        .filter(|step| !matches!(step.goal, Goal::Same))
        .map(|step| place(&step.relation.schema, &step.relation.name))
        .collect();
    let mut found = BTreeSet::new();
    for node in &project.nodes {
        let itself = node.relation.as_ref().is_some_and(|r| node.kind != Kind::Source && new.contains(&place(&r.schema, &r.name)));
        let through = matches!(node.kind, Kind::View | Kind::Ephemeral) && node.parents.iter().any(|id| found.contains(id.as_str()));
        if itself || through {
            found.insert(node.id.as_str());
        }
    }
    found
}

/// The first few of these.
fn some(names: &[&str]) -> String {
    let more = if names.len() > 3 { format!(" and {} more", names.len() - 3) } else { String::new() };
    names[..names.len().min(3)].join(", ") + &more
}

/// Why a refresh would end up in other places than the release that someone confirmed. The files are the
/// same, but they can ask for the schema of the target or for a variable of the system. And that target can
/// be another database by now, even a copy that has the same list of releases.
fn goes_elsewhere(project: &Project, confirmed: &Record) -> Option<String> {
    let now: BTreeSet<String> = made(project).map(|(_, relation)| title(relation)).collect();
    let then: BTreeSet<String> = confirmed.makes.iter().cloned().collect();
    let only = |one: &BTreeSet<String>, other: &BTreeSet<String>| {
        let names: Vec<&str> = one.difference(other).map(String::as_str).collect();
        (!names.is_empty()).then(|| some(&names))
    };
    let file = project.profile.place().map(leads_to).unwrap_or_default();
    let moved = (file != confirmed.file).then(|| format!("go to {} instead of {}", file.display(), confirmed.file.display()));
    let other = match (only(&now, &then), only(&then, &now)) {
        (None, None) => None,
        (Some(new), None) => Some(format!("also make {new}")),
        (None, Some(old)) => Some(format!("no longer make {old}")),
        (Some(new), Some(old)) => Some(format!("make {new} instead of {old}")),
    };
    let what: Vec<String> = [moved, other].into_iter().flatten().collect();
    (!what.is_empty()).then(|| {
        format!(
            "This would now {}, because profiles.yml or an environment variable is different than in release {}. \
             Deploy the project again, so you can see what that does.",
            what.join(" and "),
            confirmed.entry.number
        )
    })
}

/// What keeps a release from going out, and what's only good to know.
fn findings<'a>(nodes: impl Iterator<Item = &'a Node>, states: &BTreeMap<String, NodeState>) -> (Vec<String>, Vec<String>) {
    let (mut problems, mut notes, mut waiting) = (Vec::new(), Vec::new(), 0);
    for node in nodes {
        let Some(state) = states.get(&node.id) else { continue };
        match state.status {
            Status::Built => {}
            // Nobody builds that. What it says is all there is to know.
            Status::Error if node.kind == Kind::Source && node.error.is_none() => problems.extend(state.message.clone()),
            Status::Error => problems.push(format!("{} can't be built. {}", node.name, state.message.as_deref().unwrap_or_default())),
            _ => waiting += 1,
        }
        for check in &node.checks {
            let column = check.column.as_ref().map(|c| format!(" on {c}")).unwrap_or_default();
            let what = format!("{}: {}{column}", node.name, check.name);
            let result = state.checks.get(&check.id).cloned().unwrap_or_default();
            match result.status {
                CheckStatus::Passed => {}
                CheckStatus::Failed => {
                    // How many bad rows are too many can be a matter of its own in dbt.
                    let list = if result.stops { &mut problems } else { &mut notes };
                    list.push(format!("{what} found {} bad rows.", result.failures.unwrap_or(0)));
                }
                CheckStatus::Error => problems.push(format!("{what} can't run. {}", result.message.unwrap_or_default())),
                CheckStatus::Waiting | CheckStatus::Running if state.status == Status::Built => {
                    problems.push(format!("{what} wasn't checked, because it needs something that isn't built."));
                }
                CheckStatus::Waiting | CheckStatus::Running => {}
            }
        }
    }
    if waiting > 0 {
        notes.push(format!("{waiting} more weren't built, because they need something above."));
    }
    (problems, notes)
}

/// Production as it was when the release was made.
struct There {
    database: String,
    /// What the project makes there.
    shapes: BTreeMap<Place, Shape>,
    all: Vec<Relation>,
    live: Option<Entry>,
    /// The deploy that brought the version of the project that's live.
    version: Option<Entry>,
}

/// Everything in a project that ends up in the database.
pub(crate) fn made(project: &Project) -> impl Iterator<Item = (&Node, &Relation)> {
    let kinds = [Kind::Seed, Kind::View, Kind::Table, Kind::Incremental];
    project.nodes.iter().filter(move |n| kinds.contains(&n.kind)).filter_map(|n| Some((n, n.relation.as_ref()?)))
}

impl There {
    fn look(conn: &Connection, project: &Project) -> Result<Self> {
        let database = project.profile.main.clone().unwrap_or_default();
        let places: Vec<Place> = made(project).map(|(_, r)| place(&r.schema, &r.name)).collect();
        let entries = production::journal(conn, &database)?;
        let live = production::standing(&entries, &project.name, &project.target).last().map(|entry| (*entry).clone());
        let version = live.as_ref().and_then(|live| entries.iter().find(|entry| entry.number == live.version)).cloned();
        let all = production::catalog(conn, &database)?.into_values().map(|(relation, _)| relation).collect();
        let shapes = production::shapes(conn, &database, &places)?;
        Ok(Self { shapes, all, live, version, database })
    }

    /// What has to happen in production, and what that means for whoever reads it. `queries` has what every view
    /// will ask for there.
    fn compare(&mut self, conn: &Connection, model: &Model, mut queries: BTreeMap<Place, String>) -> Result<(Vec<Step>, Vec<Cargo>)> {
        let (project, states, start) = (model.engine.project(), model.engine.states(), Instant::now());
        let in_time = || start.elapsed() < DETAILS;
        let rows = |relation: &Relation| in_time().then(|| within_limit(conn, || count(conn, &relation.sql)).ok()).flatten();
        let mut built = production::catalog(conn, RELEASE)?;
        let (mut steps, mut cargo) = (Vec::new(), Vec::new());
        for (node, relation) in made(&project) {
            let place = place(&relation.schema, &relation.name);
            let there = Relation::table(&self.database, &relation.schema, &relation.name);
            let before = self.shapes.remove(&place);
            let (from, mut shape) = built.remove(&place).with_context(|| format!("{} isn't in the release", title(relation)))?;
            let mut item = Cargo {
                before: before.as_ref().and_then(|b| if b.view { rows(&there) } else { Some(b.rows) }),
                after: states.get(&node.id).and_then(|state| state.rows),
                ..Cargo::new(node.id.clone(), title(relation), node.kind, if before.is_some() { Change::Changed } else { Change::New })
            };
            let goal = if node.kind == Kind::View {
                shape.query = queries.remove(&place).with_context(|| format!("{} isn't in the draft", title(relation)))?;
                let same = |b: &Shape| b.view && !b.broken && b.columns == shape.columns && b.query == shape.query;
                if before.as_ref().is_some_and(same) {
                    item.change = Change::Same;
                    Goal::Same
                } else {
                    let query = &model.real.node(&node.id).context("That machine isn't in the project")?.compiled;
                    let statements = vec![format!("CREATE VIEW {} AS ({query}\n)", there.sql)];
                    Goal::View { statements, shape: Some(Box::new(shape.clone())) }
                }
            } else {
                production::weigh(conn, &from, &mut shape)?;
                item.change = match &before {
                    None => Change::New,
                    Some(before) if before.same(&shape, true) => Change::Same,
                    Some(before) if !before.shuffled(&shape) => Change::Changed,
                    // Otherwise, every deploy would have something to do.
                    Some(_)
                        if node.kind != Kind::Seed
                            && production::same_order(conn, &node.compiled, &shape, &there, &from).unwrap_or(false) =>
                    {
                        Change::Same
                    }
                    Some(_) => Change::Shuffled,
                };
                if item.change == Change::Same { Goal::Same } else { Goal::Table(from.clone(), Box::new(shape.clone())) }
            };
            if let Some(before) = before.as_ref().filter(|_| item.change == Change::Changed) {
                item.compare(before, &shape);
                if !before.view && !shape.view && in_time() {
                    item.compare_rows(conn, before, &shape, &there, &from);
                }
            }
            steps.push(Step { relation: there, before, goal });
            cargo.push(item);
        }
        Ok((steps, cargo))
    }

    /// What else is in the schemas that the project writes in.
    fn others(&self, project: &Project) -> Vec<String> {
        let schemas: BTreeSet<String> = made(project).map(|(_, r)| r.schema.to_ascii_lowercase()).collect();
        let read = project.nodes.iter().filter(|n| n.kind == Kind::Source).filter_map(|n| n.relation.as_ref());
        let read = read.filter(|r| r.database.eq_ignore_ascii_case(&self.database));
        let known: BTreeSet<Place> = made(project).map(|(_, r)| r).chain(read).map(|r| place(&r.schema, &r.name)).collect();
        let other = |r: &&Relation| {
            let (schema, name) = place(&r.schema, &r.name);
            schemas.contains(&schema) && schema != JOURNAL && !known.contains(&(schema, name))
        };
        self.all.iter().filter(other).map(title).collect()
    }
}

impl Cargo {
    /// Nothing is known yet, only that it's there.
    pub(crate) fn new(node: String, name: String, kind: Kind, change: Change) -> Self {
        Self {
            node,
            name,
            kind,
            change,
            before: None,
            after: None,
            arriving: None,
            leaving: None,
            added: Vec::new(),
            gone: Vec::new(),
            retyped: Vec::new(),
            values: Vec::new(),
            tiny: false,
            lost: Vec::new(),
        }
    }

    /// Which columns come and go. `same` says when two names are the same one.
    pub(crate) fn compare_columns(&mut self, before: &[Column], after: &[Column], same: fn(&str, &str) -> bool) {
        let find = |list: &[Column], name: &str| list.iter().find(|c| same(&c.name, name)).cloned();
        self.added = after.iter().filter(|c| find(before, &c.name).is_none()).cloned().collect();
        self.gone = before.iter().filter(|c| find(after, &c.name).is_none()).cloned().collect();
        let retyped = before.iter().filter_map(|c| {
            let now = find(after, &c.name)?;
            (now.kind != c.kind).then(|| [c.name.clone(), c.kind.clone(), now.kind])
        });
        self.retyped = retyped.collect();
    }

    fn compare(&mut self, before: &Shape, after: &Shape) {
        self.compare_columns(&before.columns, &after.columns, str::eq_ignore_ascii_case);
        self.lost = before.extras.iter().filter(|extra| !after.extras.contains(extra)).filter_map(|extra| nickname(extra)).collect();
        if !before.view && !after.view && before.columns == after.columns && before.sql != after.sql {
            self.lost.push("the rules in its definition, such as keys and defaults".into());
        }
    }

    /// Whatever can't be found out in time is left out.
    fn compare_rows(&mut self, conn: &Connection, before: &Shape, after: &Shape, there: &Relation, from: &Relation) {
        if let Ok(Some((leaving, arriving))) = within_limit(conn, || attack::turnover(conn, &there.sql, &from.sql, &BTreeSet::new())) {
            (self.leaving, self.arriving) = (Some(leaving), Some(arriving));
        }
        if before.rows == after.rows
            && let Ok(values) = within_limit(conn, || attack::other_values(conn, &there.sql, &from.sql))
        {
            self.tiny = values.is_empty() && self.lost.is_empty() && before.columns == after.columns;
            // With another type, nobody can tell whether it's another value.
            let kept = |name: &String| after.columns.iter().any(|c| c.name == *name) && !self.retyped.iter().any(|[old, ..]| old == name);
            self.values = values.into_iter().filter(kept).collect();
        }
    }
}

/// What people call something that belongs to a table: "CREATE INDEX a ON …" is the index a. Nothing for
/// what goes with something else in the list.
fn nickname(statement: &str) -> Option<String> {
    let words = |start: &str, end: &str| Some(statement.strip_prefix(start)?.split(end).next()?.to_string());
    if let Some(name) = words("CREATE INDEX ", " ON ").or_else(|| words("CREATE UNIQUE INDEX ", " ON ")) {
        return Some(format!("the index {name}"));
    }
    if let Some(column) = words("COMMENT ON COLUMN ", " IS ") {
        return Some(format!("the comment on {}", column.rsplit('.').next().unwrap_or_default().trim_matches('"')));
    }
    (!statement.starts_with("COMMENT ON INDEX ")).then(|| "its comment".into())
}

impl Release {
    fn expired(&self) -> bool {
        // A computer that sleeps stops the first clock, and someone can put back the second one.
        self.until.get().is_none_or(|(instant, time)| Instant::now() >= *instant || now() > *time)
    }

    /// Whether the files of the project are still the ones that this was made from.
    fn is_current(&self, root: &Path) -> bool {
        match &self.cast {
            Cast::Dbt(_) => unchanged(root, &self.files).unwrap_or(false),
            Cast::Own(rehearsal) => rehearsal.unchanged(root).unwrap_or(false),
        }
    }
}

impl Model {
    fn examples(&self, warehouse: &Warehouse, node: &str) -> Result<attack::Change> {
        let project = self.engine.project();
        // Raw data can have the same name as something in production that it has nothing to do with.
        let (_, relation) = made(&project).find(|(made, _)| made.id == node).context("This release doesn't make that")?;
        let there = Relation::table(project.profile.main.as_deref().unwrap_or_default(), &relation.schema, &relation.name);
        let _lease = warehouse.glance(&project.profile.databases)?;
        let conn = self.engine.connect()?;
        within_limit(&conn, || attack::examples(&conn, node, &there.sql, &relation.sql, &BTreeSet::new()))
    }

    /// Saves everything that's needed to undo this release in a folder of its own. Also returns what stands
    /// for the tables in there.
    fn pack(&self, release: &Release, pad: &Dbt, shift: &Shift, enough: &Patience) -> Result<(PathBuf, Option<String>)> {
        let project = self.engine.project();
        let site = Site { root: pad.root.clone(), files: release.files.clone(), target: Some(project.target.clone()), home: None };
        let same_files = release.earlier.is_some() || unchanged(&pad.root, &release.files).unwrap_or(false);
        if !same_files || Project::profile(&site)? != project.profile {
            return Err(Outdated(vec!["The project".into()]).into());
        }
        let (steps, _) = self.plan.get().context("This release isn't ready")?;
        // Everything that's needed later comes together in one folder, which moves at the last moment.
        let kept = release.room.path.join("kept");
        match fs::remove_dir_all(&kept) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
            _ => fs::create_dir(&kept)?,
        }
        if release.earlier.is_none() {
            freeze(&release.files, &kept.join("project"))?;
        }
        let saved = production::save(pad.warehouse, &project.profile, steps, &kept.join(BEFORE), shift, enough)?;
        Ok((kept, saved))
    }

    fn send(&self, release: &Release, pad: &Dbt, shift: &Shift, state: &State) -> Result<Entry> {
        let enough = |program: Option<&str>| pad.waits(shift, program);
        let (kept, saved) = shift.unless_stopped(self.pack(release, pad, shift, &enough).context(UNTOUCHED))?;
        let (warehouse, releases) = (pad.warehouse, pad.releases());
        let project = self.engine.project();
        let entry = Entry {
            id: release.id.clone(),
            project: project.name.clone(),
            target: project.target.clone(),
            what: release.what,
            git_commit: release.git_commit.clone(),
            version: release.earlier.as_ref().map_or(0, |entry| entry.number),
            files_hash: Some(self.files_hash.clone()),
            attacks: state.attacks,
            got_through: state.holes.iter().map(|hole| hole.text.clone()).collect(),
            ..Entry::default()
        };
        let (steps, format) = self.plan.get().context("This release isn't ready")?;
        let live = state.live.as_ref().map(|entry| entry.id.as_str());
        let (profile, saved) = (&project.profile, saved.as_deref());
        let swap = Swap { warehouse, profile, shift, steps, live, leftovers: &[], exact: true, saved, format, enough: &enough };
        let entries = production::change(&swap, entry, |record| {
            record.write(&kept)?;
            fs::create_dir_all(&releases)?;
            let place = releases.join(&release.id);
            // From an earlier try that didn't work.
            let _ = fs::remove_dir_all(&place);
            Ok(fs::rename(&kept, &place)?)
        })?;
        production::forget(&releases, &entries, &project.name, &project.profile);
        entries.into_iter().find(|entry| entry.id == release.id).context("The new release isn't in the list")
    }
}
