//! Runs a pipeline of someone's own code in a database that Gremlin can throw away, and finds out what every
//! step did there.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs::{self, File, TryLockError},
    io::Write,
    ops::Deref,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use ::postgres::Client;
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::{
    attack::{self, Alarm, Attack},
    engine::stops,
    files::{Ledger, Library, Mark, Moments, News},
    floor::{
        CheckState, CheckStatus, Code, Events, Factory, Floor, Halt, Job, NodeState, RaidRequest, RunRequest, RunState, Shift, Shifts,
        Status, guarded, now,
    },
    lineage::Said,
    pipeline::{NOWHERE, Pipeline, Secrets, Settings, Step, Trace, Traces},
    postgres::{self, Address, Catalog, Name, Own},
    process::{self, Output},
    project::{Check, Kind, Node, Project, hash},
    release::new_id,
    warehouse::{Rows, lock, own_folder},
};

mod advice;
mod raid;

const WORKERS: usize = 4;
/// A server needs a moment to notice that a program is gone.
const SETTLE: Duration = Duration::from_secs(5);
/// The same when someone stopped it, and waits for that.
const HURRY: Duration = Duration::from_millis(200);
/// This many of the last lines of a command are shown when it fails.
const LAST_LINES: usize = 30;

/// The pipeline as it was described the last time that we looked, and where it's built.
#[derive(Clone)]
struct Setup {
    pipeline: Pipeline,
    settings: Settings,
    secrets: Secrets,
    own: Arc<Own>,
}

/// What Gremlin remembers about the database that it made.
#[derive(Default, Serialize, Deserialize)]
struct Notebook {
    /// The same word is in the database. Otherwise this is about another one.
    word: String,
    traces: Traces,
    states: BTreeMap<String, NodeState>,
    /// Which step wrote in which file. That stays true when the database is gone.
    #[serde(default)]
    files: Ledger,
}

impl Notebook {
    /// For a new database, or for none at all. Returns what was known about the last one.
    fn start_over(&mut self, word: String) -> Traces {
        let files = std::mem::take(&mut self.files);
        std::mem::replace(self, Self { word, files, ..Self::default() }).traces
    }
}

/// What was there before everything started from scratch. It's still shown until something new takes its place.
#[derive(Default)]
struct Old {
    traces: Traces,
    catalog: Arc<Catalog>,
}

pub struct Plan {
    setup: Arc<Setup>,
    steps: Vec<usize>,
    /// Whether it starts with a new database.
    fresh: bool,
    /// Whether it's about everything, and not about one machine.
    whole: bool,
    before: BTreeMap<String, NodeState>,
    /// The checks that looked at something that this run changed.
    doubted: Mutex<HashSet<(String, String)>>,
    shift: Arc<Shift>,
}

impl Plan {
    fn steps(&self) -> Vec<&Step> {
        self.steps.iter().map(|i| &self.setup.pipeline.steps[*i]).collect()
    }

    /// The names of the steps that this run goes through.
    pub fn names(&self) -> HashSet<String> {
        self.steps().iter().map(|step| step.name.clone()).collect()
    }

    /// Whether this step can still get a turn, although nobody planned that. One that only runs in a new database can't.
    fn can_wake(&self, at: usize, todo: &[usize]) -> bool {
        let step = &self.setup.pipeline.steps[at];
        self.whole && step.from.is_some() && !step.once && !step.only_release && !todo.contains(&at)
    }
}

pub struct Runner {
    floor: Floor,
    folder: PathBuf,
    setup: Mutex<Arc<Setup>>,
    notebook: Mutex<Notebook>,
    library: Mutex<Library>,
    /// What's in the database, as far as we know.
    catalog: Mutex<Arc<Catalog>>,
    /// What every step said, and the passwords that could be in there.
    outputs: Mutex<BTreeMap<String, (Output, Secrets)>>,
    /// How often the gremlin was let loose.
    raids: AtomicU64,
    /// What an earlier run did, for as long as this one hasn't done it yet.
    earlier: Mutex<Traces>,
    /// Keeps a second Gremlin out for as long as this exists. A release has a folder of its own.
    _door: Option<File>,
}

impl Deref for Runner {
    type Target = Floor;

    fn deref(&self) -> &Floor {
        &self.floor
    }
}

impl Setup {
    /// Goes on with the same connections if they still lead to the same place.
    fn read(root: &Path, library: &mut Library, last: Option<&Setup>) -> Result<Self> {
        let settings = Settings::read(root);
        let pipeline = Pipeline::load(root, &settings, library)?;
        let server = pipeline.server(&settings)?;
        let name = database_name(root, &pipeline.name);
        let same = last.map(|last| &last.own).filter(|own| own.name == name && own.server().is_same(&server));
        let own = same.cloned().unwrap_or_else(|| Arc::new(Own::new(server, &name)));
        Ok(Self { secrets: settings.secrets(&pipeline), pipeline, settings, own })
    }
}

/// What the steps did before, for a runner that wasn't there.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Memory {
    pub traces: Traces,
    pub files: Ledger,
    /// The steps that don't have to run any more, with what they made.
    #[serde(default)]
    pub done: BTreeMap<String, BTreeSet<Name>>,
}

/// Where a release is built.
pub struct Stage {
    /// A copy of the project.
    pub root: PathBuf,
    /// For what Gremlin writes itself.
    pub folder: PathBuf,
    pub own: Arc<Own>,
    /// The word in that database.
    pub word: String,
    pub memory: Memory,
}

/// A step that's about to run.
struct Turn<'a> {
    setup: &'a Setup,
    /// The place of the step in the pipeline.
    at: usize,
    output: &'a Output,
    shift: &'a Shift,
    limit: Option<Duration>,
}

/// What came of running a step.
struct Act {
    /// The version of it that ran.
    step: Step,
    secrets: Secrets,
    /// What went wrong, if anything did.
    failed: Option<String>,
    /// Whether that's because Gremlin stopped it.
    late: bool,
    ms: u64,
    /// How often Postgres took something back.
    undone: i64,
    after: Arc<Catalog>,
    change: Change,
    /// Everything that looks different now, also by way of a view.
    touched: BTreeSet<Name>,
    /// The files that it wrote in.
    marks: BTreeMap<String, Mark>,
    /// What was in the files that it used.
    files: BTreeMap<String, String>,
}

impl Runner {
    /// The pipeline with the files and the settings as they are at this moment. What the steps are told to do stays the same.
    fn now(&self, setup: &Setup) -> Setup {
        let (mut pipeline, settings) = (setup.pipeline.clone(), setup.settings.again(&self.root));
        pipeline.look(&mut lock(&self.library));
        let notebook = lock(&self.notebook);
        pipeline.compare(&self.root, &notebook.traces, &notebook.files);
        Setup { secrets: setup.secrets.and(&settings.secrets(&pipeline)), pipeline, settings, own: setup.own.clone() }
    }

    /// Runs a step in the database of this crew, and finds out what it did there. Someone can have saved a file since this
    /// began, and what's in there now is what runs. So that's what has to be safe, and `ready` can still say no to it.
    fn act(&self, turn: &Turn, crew: &mut Crew, ready: impl FnOnce(&Setup, &Step) -> Result<()>) -> Result<Act> {
        let (own, shift) = (crew.own, turn.shift);
        let before = own.catalog(&mut crew.clients[0])?;
        let undone = postgres::undone(&mut crew.clients[0])?;
        // Nothing that takes time comes between this and the command.
        let mut now = self.now(turn.setup);
        now.pipeline.guard(turn.at, &now.settings);
        let step = &now.pipeline.steps[turn.at];
        ready(&now, step)?;
        let started = Instant::now();
        let failed = now.launch(&self.root, step, (own.server(), &own.name), turn);
        let time = started.elapsed();
        let (ms, late) = (time.as_millis() as u64, failed.is_some() && turn.limit.is_some_and(|limit| time >= limit));
        let (marks, files) = self.learn(&now.pipeline, turn.at, failed.is_none() && !shift.cancelled());
        // Its last connections can take a moment to go. Anything that stays doesn't belong to the step any more.
        if !own.settle(&mut crew.clients[0], if shift.cancelled() { HURRY } else { SETTLE })? {
            own.evict(&mut crew.clients[0])?;
            own.settle(&mut crew.clients[0], SETTLE)?;
        }
        // Nobody interrupts this part, because otherwise nobody would know what the step did.
        let undone = postgres::undone(&mut crew.clients[0])? - undone;
        let after = Arc::new(own.catalog(&mut crew.clients[0])?);
        let change = compare(&before, &after);
        if !change.gone.is_empty() || change.written.iter().any(|name| after[name].definition.is_some()) {
            crew.used.clear();
        }
        let touched = with_views(&change.written, &after);
        Ok(Act { step: step.clone(), secrets: now.secrets, failed, late, ms, undone, after, change, touched, marks, files })
    }

    /// Writes down which files a step wrote in. From now on, those are no reason to think that someone changed something. The
    /// other answer is what it had to work with.
    fn learn(&self, before: &Pipeline, at: usize, done: bool) -> (BTreeMap<String, Mark>, BTreeMap<String, String>) {
        let after = lock(&self.library).find(before.steps.iter().map(|step| step.run.as_str()));
        let moments = Moments {
            before: before.steps.iter().map(|step| step.files.as_slice()).collect(),
            after: after.iter().map(Vec::as_slice).collect(),
            at,
        };
        let notebook = &mut *lock(&self.notebook);
        let marks = notebook.files.add(&self.root, &before.steps[at].name, done, &moments);
        let tries = notebook.traces.values().flat_map(|trace| [Some(trace), trace.half.as_deref()]).flatten();
        let used: HashSet<&String> = tries.flat_map(|trace| trace.files.keys()).collect();
        let there: HashSet<String> = after.iter().flatten().map(|file| file.name()).collect();
        notebook.files.keep(|name| there.contains(name) || used.contains(&name.to_string()));
        let files = notebook.files.basis(&moments);
        (marks, files)
    }
}

impl Setup {
    /// Runs the command. The answer says what went wrong, if anything did.
    fn launch(&self, root: &Path, step: &Step, (server, database): (&Address, &str), turn: &Turn) -> Option<String> {
        if let Some(why) = &step.danger {
            return Some(why.clone());
        }
        let Self { pipeline, settings, .. } = self;
        let around = pipeline.surroundings(step, settings, server, database);
        let ending = match process::run(&step.run, root, &around, turn.output, turn.shift, turn.limit) {
            Ok(ending) => ending?,
            Err(error) => format!("{error:#}"),
        };
        let last = turn.output.end(LAST_LINES);
        let hint = if last.contains(NOWHERE) {
            let closed = pipeline.closed(step, settings);
            match closed.first() {
                Some(name) => format!(
                    "\nIt wanted to go to a Postgres that Gremlin keeps out of reach ({}). If it only gets data there, add \"uses: {name}\" to this step in gremlin.yml.",
                    closed.join(", ")
                ),
                None => "\nIt wanted to go to a target, and Gremlin keeps those out of reach.".into(),
            }
        } else {
            String::new()
        };
        Some(if last.is_empty() { ending } else { format!("{last}\n{ending}{hint}") })
    }
}

/// Every copy of a project on every computer gets a database of its own, also on a server that people share.
fn database_name(root: &Path, project: &str) -> String {
    named(root, project, 30)
}

/// How the names of the databases of a rehearsal start. There's less room for the project, because more comes after it.
pub fn base_name(root: &Path, project: &str) -> String {
    named(root, project, 16)
}

fn named(root: &Path, project: &str, room: usize) -> String {
    #[cfg(unix)]
    let host = rustix::system::uname().nodename().to_string_lossy().into_owned();
    #[cfg(not(unix))]
    let host = std::env::var("COMPUTERNAME").unwrap_or_default();
    let plain = |c: char| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' };
    let short: String = project.chars().map(plain).take(room).collect();
    format!("gremlin_{short}_{}", &hash(&[&host, &root.to_string_lossy()])[..8])
}

/// What happened between two moments.
struct Change {
    written: BTreeSet<Name>,
    read: BTreeSet<Name>,
    /// These aren't there any more.
    gone: BTreeSet<Name>,
}

fn compare(before: &Catalog, after: &Catalog) -> Change {
    let written = after.iter().filter(|(name, thing)| before.get(*name).is_none_or(|old| old.version != thing.version));
    // The first word of a version is its number. A table that was made again starts counting from zero.
    let number = |version: &str| version.split(' ').next().unwrap_or_default().to_string();
    let read = after.iter().filter(|(name, thing)| {
        let old = before.get(*name).filter(|old| number(&old.version) == number(&thing.version));
        thing.scans > old.map_or(0, |old| old.scans)
    });
    Change {
        written: written.map(|(name, _)| name.clone()).collect(),
        read: read.map(|(name, _)| name.clone()).collect(),
        gone: before.keys().filter(|name| !after.contains_key(*name)).cloned().collect(),
    }
}

/// These, and every view that shows something of them. One with rows of its own only changes when it's written.
fn with_views(names: &BTreeSet<Name>, catalog: &Catalog) -> BTreeSet<Name> {
    let mut all = names.clone();
    loop {
        let more = catalog.iter().filter(|(_, thing)| !thing.has_rows());
        let more = more.filter(|(name, thing)| !all.contains(*name) && !thing.reads.is_disjoint(&all));
        let more: Vec<Name> = more.map(|(name, _)| name.clone()).collect();
        if more.is_empty() {
            return all;
        }
        all.extend(more);
    }
}

fn name_of(node: &Node) -> Option<Name> {
    node.relation.as_ref().map(|relation| Name::new(&relation.schema, &relation.name))
}

fn made_by(node: &Node, step: &str) -> bool {
    node.makers.iter().any(|maker| maker.step == step)
}

/// Shares work out over these connections. The answers come back in the order of the questions.
fn spread<T: Sync, R: Send>(clients: &mut [Client], all: &[T], work: impl Fn(&mut Client, &T) -> R + Sync) -> Vec<R> {
    let (next, found) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
    thread::scope(|scope| {
        for client in clients.iter_mut().take(all.len()) {
            scope.spawn(|| {
                while let Some((i, item)) = Some(next.fetch_add(1, Ordering::Relaxed)).and_then(|i| Some((i, all.get(i)?))) {
                    let answer = work(client, item);
                    lock(&found).push((i, answer));
                }
            });
        }
    });
    let mut found = found.into_inner().unwrap_or_else(|e| e.into_inner());
    found.sort_by_key(|(i, _)| *i);
    found.into_iter().map(|(_, answer)| answer).collect()
}

fn as_query(sql: &str) -> String {
    format!("({sql}\n) AS failures")
}

/// How many rows a check finds, or why it can't look.
fn ask(client: &mut Client, own: &Own, check: &Check, secrets: &Secrets, limit: Option<Duration>) -> Result<u64, String> {
    let sql = check.sql.as_deref().map_err(|why| anyhow!(why.clone()));
    let result = sql.and_then(|sql| postgres::reading(client, &own.reads, limit, |t| postgres::count(t, &as_query(sql))));
    result.map_err(|why| secrets.hide(&format!("{why:#}")))
}

/// Whether one of the steps that are still to come writes in this table, as far as we know.
fn comes<'a>(later: &[&Step], trace: impl Fn(&str) -> Option<&'a Trace>, name: &Name) -> bool {
    later.iter().any(|step| match trace(&step.name) {
        Some(trace) if trace.fingerprint == step.fingerprint => trace.writes.contains(name),
        trace => trace.is_some_and(|trace| trace.writes.contains(name)) || step.may_write(name),
    })
}

/// Which steps a request is about, and whether it takes a new database.
fn select(pipeline: &Pipeline, project: &Project, traces: &Traces, request: &RunRequest, there: bool) -> Result<(Vec<usize>, bool)> {
    let all = || pipeline.steps.iter().enumerate().filter(|(_, step)| !step.only_release);
    let done = |step: &Step| traces.get(&step.name).is_some_and(|trace| trace.is_done(step));
    let ever = |step: &Step| traces.get(&step.name).is_some_and(Trace::ever);
    // Its tables are there already, or some of them. So running it again would fail or, worse, change nothing.
    let outdated = all().find(|(_, step)| step.once && traces.contains_key(&step.name) && !done(step)).map(|(_, step)| step);
    let Some(id) = &request.node else {
        let fresh = request.full_refresh || !there || outdated.is_some();
        let wanted = |step: &Step| fresh || !step.rests() || !done(step) || (request.load && step.from.is_some());
        return Ok((all().filter(|(_, step)| wanted(step)).map(|(i, _)| i).collect(), fresh));
    };
    if request.full_refresh {
        bail!("Only the whole pipeline can start from scratch, because that takes a new database.");
    }
    if let Some(step) = outdated {
        let why = if traces[&step.name].half.is_some() { "didn't get to the end" } else { "has changed" };
        bail!("The step {} {why}, and it only runs in a new database. Run everything, so Gremlin can make one.", step.name);
    }
    let node = project.node(id).context("That machine isn't in the project")?;
    if let Some(why) = &node.error {
        bail!(why.clone());
    }
    let mine: Vec<usize> = all().filter(|(_, step)| made_by(node, &step.name) && !(step.once && done(step))).map(|(i, _)| i).collect();
    let (Some(first), Some(last)) = (mine.first().copied(), mine.last().copied()) else {
        bail!("{} is only made in a new database. Run everything from scratch to make it again.", node.name);
    };
    let after: HashSet<&str> = if request.downstream {
        project.after(id).into_iter().flat_map(|i| &project.nodes[i].makers).map(|maker| maker.step.as_str()).collect()
    } else {
        HashSet::new()
    };
    let wanted = |i: usize, step: &Step| {
        let follows =
            request.downstream && i > first && (after.contains(step.name.as_str()) || !ever(step)) && !(step.rests() && done(step));
        mine.contains(&i) || (i < last && !ever(step)) || follows
    };
    Ok((all().filter(|(i, step)| wanted(*i, step)).map(|(i, _)| i).collect(), !there))
}

impl Runner {
    pub fn open(root: &Path) -> Result<Self> {
        let root = root.canonicalize().with_context(|| format!("There is no folder {}", root.display()))?;
        let folder = own_folder(&root)?;
        let door = File::options().create(true).truncate(false).write(true).open(folder.join("pipeline.lock"))?;
        match door.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => bail!("Another Gremlin already has this project open. Close it first."),
            Err(TryLockError::Error(error)) => return Err(error).context("Can't lock this project"),
        }
        let mut library = Library::new(&root);
        let mut setup = Setup::read(&root, &mut library, None)?;
        let (notebook, catalog) = recall(&folder, &setup.own)?;
        setup.pipeline.compare(&root, &notebook.traces, &notebook.files);
        if !notebook.word.is_empty() {
            // From a raid that was cut short. If this doesn't work now, the next raid tries it again.
            let _ = setup.own.sweep(&notebook.word);
        }
        let project = setup.pipeline.draw(&catalog, &notebook.traces);
        let floor = Floor::new(root, false, project, notebook.states.clone(), Shifts::default(), broadcast::channel(4096).0);
        let runner = Self {
            floor,
            folder,
            setup: Mutex::new(Arc::new(setup)),
            notebook: Mutex::new(notebook),
            library: Mutex::new(library),
            catalog: Mutex::new(Arc::new(catalog)),
            outputs: Mutex::default(),
            raids: AtomicU64::default(),
            earlier: Mutex::default(),
            _door: Some(door),
        };
        runner.flag_errors();
        Ok(runner)
    }

    /// Builds a pipeline next to production. The project is a copy, and so is what's in the database already.
    pub fn for_release(stage: Stage, shifts: Shifts, events: Events) -> Result<Self> {
        let Stage { root, folder, own, word, memory } = stage;
        let mut library = Library::new(&root);
        let settings = Settings::read(&root);
        let mut pipeline = Pipeline::load(&root, &settings, &mut library)?;
        pipeline.compare(&root, &memory.traces, &memory.files);
        let mut notebook = Notebook { word, files: memory.files, ..Notebook::default() };
        // What's done already doesn't run again. What the others did the last time says what they usually make.
        let mut earlier = memory.traces;
        for (step, writes) in memory.done {
            let Some(step) = pipeline.step(&step) else { continue };
            let files = step.files.iter().map(|file| (file.name(), file.print().to_string())).collect();
            let trace = Trace { writes, fingerprint: step.fingerprint.clone(), order: step.order(), files, ..Trace::default() };
            earlier.remove(&step.name);
            notebook.traces.insert(step.name.clone(), trace);
        }
        pipeline.compare(&root, &notebook.traces, &notebook.files);
        let catalog = own.with(|client| own.catalog(client))?;
        let shown = notebook.traces.clone().into_iter().chain(earlier.clone()).collect();
        let project = pipeline.draw(&catalog, &shown);
        let setup = Setup { secrets: settings.secrets(&pipeline), pipeline, settings, own };
        Ok(Self {
            floor: Floor::new(root, true, project, BTreeMap::new(), shifts, events),
            folder,
            setup: Mutex::new(Arc::new(setup)),
            notebook: Mutex::new(notebook),
            library: Mutex::new(library),
            catalog: Mutex::new(Arc::new(catalog)),
            outputs: Mutex::default(),
            raids: AtomicU64::default(),
            earlier: Mutex::new(earlier),
            _door: None,
        })
    }

    /// What this knows about the steps by now.
    pub fn memory(&self) -> Memory {
        let notebook = lock(&self.notebook);
        Memory { traces: notebook.traces.clone(), files: notebook.files.clone(), done: BTreeMap::new() }
    }

    /// The same for a project, also when it's open somewhere else. Nothing if nobody ever ran it.
    pub fn remembered(root: &Path) -> Memory {
        let saved = fs::read(root.join(".gremlin/pipeline.json")).ok();
        let notebook = saved.and_then(|json| serde_json::from_slice::<Notebook>(&json).ok()).unwrap_or_default();
        Memory { traces: notebook.traces, files: notebook.files, done: BTreeMap::new() }
    }

    /// Every step of a release: also what brings data in, because that's what the next run does. With `only_once`, just the
    /// ones that a new database starts with.
    pub fn plan_in(&self, shift: Arc<Shift>, only_once: bool) -> Result<Plan> {
        let setup = self.setup();
        let (steps, _) = {
            let notebook = lock(&self.notebook);
            select(&setup.pipeline, &self.project(), &notebook.traces, &RunRequest { load: true, ..RunRequest::default() }, true)?
        };
        let steps = steps.into_iter().filter(|i| !only_once || setup.pipeline.steps[*i].once).collect();
        Ok(Plan { setup, steps, fresh: false, whole: !only_once, before: self.states(), doubted: Mutex::default(), shift })
    }

    /// Runs a step that only runs in a release, with the login of production. There, it's the real thing.
    pub fn for_real(&self, name: &str, target: &Address, database: &str, shift: &Shift) -> Result<Option<String>> {
        let setup = self.setup();
        let mut now = self.now(&setup);
        let at = now.pipeline.steps.iter().position(|step| step.name == name).context("That step isn't in the project")?;
        now.pipeline.guard(at, &now.settings);
        let output = Output::default();
        let turn = Turn { setup: &setup, at, output: &output, shift, limit: None };
        lock(&self.outputs).insert(name.into(), (output.clone(), now.secrets.clone()));
        let failed = now.launch(&self.root, &now.pipeline.steps[at], (target, database), &turn);
        Ok(failed.map(|why| now.secrets.hide(&why)))
    }

    fn setup(&self) -> Arc<Setup> {
        lock(&self.setup).clone()
    }

    /// Looks at the files again. Only while nothing is running.
    fn refresh(&self) -> Result<()> {
        let last = self.setup();
        let mut setup = Setup::read(&self.root, &mut lock(&self.library), Some(&last))?;
        if !Arc::ptr_eq(&setup.own, &last.own) {
            let (notebook, catalog) = recall(&self.folder, &setup.own)?;
            *lock(&self.states) = notebook.states.clone();
            *lock(&self.notebook) = notebook;
            *lock(&self.catalog) = Arc::new(catalog);
        }
        let project = {
            let notebook = lock(&self.notebook);
            setup.pipeline.compare(&self.root, &notebook.traces, &notebook.files);
            setup.pipeline.draw(&lock(&self.catalog).clone(), &notebook.traces)
        };
        *lock(&self.setup) = Arc::new(setup);
        self.show(project);
        Ok(())
    }

    /// Shows another version of the project, unless it's the same.
    fn show(&self, project: Project) {
        // Not as JSON, because that leaves out what only the engine needs, such as whether a check only warns.
        if format!("{:?}", self.project()) != format!("{project:?}") {
            self.renew(project);
            self.flag_errors();
        }
    }

    /// A machine that can't exist never gets a turn, so nothing else would say so.
    fn flag_errors(&self) {
        let project = self.project();
        for node in project.nodes.iter().filter(|node| node.error.is_some()) {
            self.update(&node.id, |s| {
                s.status = Status::Error;
                s.message = node.error.clone();
                s.tried = node.fingerprint.clone();
            });
        }
    }

    pub fn plan(&self, request: &RunRequest) -> Result<Plan> {
        let shift = self.shifts.start(false)?;
        // A file can have changed a moment ago.
        self.refresh()?;
        let setup = self.setup();
        let word = setup.own.find()?;
        let there = word.is_some_and(|word| !word.is_empty() && word == lock(&self.notebook).word);
        if !there {
            // Someone threw it away, so nothing that we remember about it is still true.
            lock(&self.notebook).start_over(String::new());
            *lock(&self.catalog) = Arc::default();
            lock(&self.states).clear();
            self.renew(setup.pipeline.draw(&Catalog::new(), &Traces::new()));
            self.flag_errors();
        }
        let (steps, fresh) = select(&setup.pipeline, &self.project(), &lock(&self.notebook).traces, request, there)?;
        Ok(Plan { setup, steps, fresh, whole: request.node.is_none(), before: self.states(), doubted: Mutex::default(), shift })
    }

    /// Runs the plan and returns when it's finished.
    pub fn execute(&self, plan: Plan) -> Result<RunState> {
        let started = Instant::now();
        let mut old = Old { traces: std::mem::take(&mut *lock(&self.earlier)), catalog: lock(&self.catalog).clone() };
        let result = guarded(|| self.work(&plan, &mut old));
        // What's left from before a fresh start isn't there any more.
        self.redraw(&Old::default(), &[]);
        {
            let mut states = lock(&self.states);
            for (id, state) in states.iter_mut() {
                if state.status == Status::Running {
                    // Something was cut short here, so what was true before may not be any more.
                    *state = NodeState::default();
                }
                if state.status == Status::Queued {
                    *state = plan.before.get(id).filter(|_| !plan.fresh).cloned().unwrap_or_default();
                    // What it looks at can have changed, although its own turn never came.
                    let doubted = lock(&plan.doubted);
                    for (check, result) in &mut state.checks {
                        if doubted.contains(&(id.clone(), check.clone())) {
                            *result = CheckState::default();
                        }
                    }
                }
                for check in state.checks.values_mut().filter(|check| check.status == CheckStatus::Running) {
                    *check = CheckState::default();
                }
            }
        }
        let saved = self.save();
        let run = self.finish(plan.shift, started);
        // Whatever an interrupted query says isn't news.
        if run.stopped { saved.map(|()| run) } else { result.and(saved).map(|()| run) }
    }

    fn save(&self) -> Result<()> {
        let json = {
            let mut notebook = lock(&self.notebook);
            notebook.states = self.states();
            serde_json::to_vec(&*notebook)?
        };
        let fresh = self.folder.join("pipeline.json.new");
        let _ = fs::remove_file(&fresh);
        let mut file = File::options().write(true).create_new(true).open(&fresh)?;
        file.write_all(&json)?;
        Ok(fs::rename(&fresh, self.folder.join("pipeline.json"))?)
    }

    /// Draws what's in the database, and what was in the last one for the steps that are still to come.
    fn redraw(&self, old: &Old, later: &[&Step]) {
        let (mut catalog, mut traces) = ((**lock(&self.catalog)).clone(), lock(&self.notebook).traces.clone());
        for step in later {
            let Some(trace) = old.traces.get(&step.name).filter(|_| !traces.get(&step.name).is_some_and(Trace::ever)) else { continue };
            for name in &trace.writes {
                if let (false, Some(thing)) = (catalog.contains_key(name), old.catalog.get(name)) {
                    catalog.insert(name.clone(), thing.clone());
                }
            }
            traces.insert(step.name.clone(), trace.clone());
        }
        self.show(self.setup().pipeline.draw(&catalog, &traces));
    }

    fn work(&self, plan: &Plan, old: &mut Old) -> Result<()> {
        let setup = &plan.setup;
        let own = &setup.own;
        *lock(&self.run) = RunState { running: true, total: plan.steps.len(), ..RunState::default() };
        if plan.fresh {
            let word = new_id()?;
            let last = lock(&self.notebook).word.clone();
            own.make(&word, &last)?;
            let traces = lock(&self.notebook).start_over(word);
            *old = Old { traces, catalog: std::mem::take(&mut *lock(&self.catalog)) };
            self.save()?;
        }
        plan.steps().into_iter().for_each(|step| self.queue(step));
        self.publish(self.snapshot());

        let mut crew = Crew::new(own)?;
        // From a Gremlin that was cut short.
        own.evict(&mut crew.clients[0])?;
        let mut blocked: Option<String> = None;
        let mut todo = plan.steps.clone();
        if plan.whole {
            // What the resting steps made is still there, and so is what's wrong with it. This also goes for a
            // check that's new.
            let (project, states, steps) = (self.project(), self.states(), plan.steps());
            for node in project.nodes.iter().filter(|node| node.error.is_none() && !steps.iter().any(|step| made_by(node, &step.name))) {
                let passed = |check: &Check| {
                    let last = states.get(&node.id).and_then(|state| state.checks.get(&check.id));
                    last.is_some_and(|last| last.status == CheckStatus::Passed && last.fingerprint == check.fingerprint())
                };
                crew.due.extend(node.checks.iter().filter(|check| !passed(check)).map(|check| (node.id.clone(), check.id.clone())));
            }
            plan.shift.on_stop(vec![crew.halt()]);
            blocked = self.check(plan, &mut crew, &self.coming(plan, &todo), old, false);
        }
        let mut turn = 0;
        while let Some(step) = todo.get(turn).map(|at| &setup.pipeline.steps[*at]) {
            if plan.shift.cancelled() {
                // An earlier step did a part of these, and the rest won't come.
                for id in todo[turn..].iter().flat_map(|at| self.mine(&setup.pipeline.steps[*at])) {
                    self.update(&id, |s| {
                        if s.status == Status::Built {
                            *s = NodeState::default();
                        }
                    });
                }
                return Ok(());
            }
            match &blocked {
                Some(culprit) => self.skip(step, culprit),
                None => {
                    lock(&self.run).now = Some(step.name.clone());
                    blocked = self.step(plan, &mut todo, turn, old, &mut crew)?;
                    self.save()?;
                }
            }
            self.step_done();
            turn += 1;
        }
        if blocked.is_none() && !plan.shift.cancelled() {
            if self.release && plan.whole {
                self.settle(plan, &mut crew);
            }
            // Nothing else is coming. Whatever these were waiting for isn't there.
            self.check(plan, &mut crew, &[], old, true);
        }
        Ok(())
    }

    /// What no step touched is there as well, and it goes out with the rest. So it's checked like everything else.
    fn settle(&self, plan: &Plan, crew: &mut Crew) {
        let (project, states, catalog) = (self.project(), self.states(), lock(&self.catalog).clone());
        for node in project.nodes.iter().filter(|node| node.error.is_none()) {
            let Some(state) = states.get(&node.id) else { continue };
            let waiting = |check: &&Check| state.checks.get(&check.id).is_none_or(|state| state.status == CheckStatus::Waiting);
            crew.due.extend(node.checks.iter().filter(waiting).map(|check| (node.id.clone(), check.id.clone())));
            if let (Status::New, Some(name)) = (state.status, name_of(node).filter(|name| catalog.contains_key(name))) {
                let rows = match postgres::quick_count(&mut crew.clients[0], &crew.own.reads, &name.sql()) {
                    Err(_) if plan.shift.cancelled() => return,
                    rows => rows.ok(),
                };
                self.update(&node.id, |s| (s.status, s.rows, s.fingerprint) = (Status::Built, rows, node.fingerprint.clone()));
            }
        }
    }

    /// Shows that everything that a step makes is waiting for its turn.
    fn queue(&self, step: &Step) {
        let (project, mut states) = (self.project(), lock(&self.states));
        for node in project.nodes.iter().filter(|node| made_by(node, &step.name)) {
            let state = states.entry(node.id.clone()).or_default();
            state.status = Status::Queued;
            state.message = None;
            state.checks = node.checks.iter().map(|check| (check.id.clone(), CheckState::default())).collect();
        }
    }

    /// The steps that can still change something: the ones in this list, those that one of them can wake up, and so on.
    fn coming<'p>(&self, plan: &'p Plan, todo: &[usize]) -> Vec<&'p Step> {
        let notebook = lock(&self.notebook);
        let mut coming: Vec<&Step> = Vec::new();
        for (at, step) in plan.setup.pipeline.steps.iter().enumerate() {
            let before: Vec<&str> = coming.iter().map(|step| step.name.as_str()).collect();
            if todo.contains(&at) || (plan.can_wake(at, todo) && notebook.files.feeds(&step.files, &before)) {
                coming.push(step);
            }
        }
        coming
    }

    /// Adds the resting steps that turn out to have something to do, now that this one is done. It can have downloaded a file
    /// that another one brings in.
    fn wake(&self, plan: &Plan, todo: &mut Vec<usize>, turn: usize) {
        let after = todo[turn] + 1..plan.setup.pipeline.steps.len();
        if !after.clone().any(|at| plan.can_wake(at, todo)) {
            return;
        }
        let now = self.now(&plan.setup).pipeline;
        for at in after {
            if now.steps[at].news != News::Nothing && plan.can_wake(at, todo) {
                let place = todo.partition_point(|other| *other < at);
                todo.insert(place, at);
                lock(&self.run).total += 1;
                self.queue(&now.steps[at]);
                self.publish(self.snapshot());
            }
        }
    }

    fn mine(&self, step: &Step) -> Vec<String> {
        self.project().nodes.iter().filter(|node| made_by(node, &step.name)).map(|node| node.id.clone()).collect()
    }

    fn skip(&self, step: &Step, culprit: &str) {
        let project = self.project();
        for node in project.nodes.iter().filter(|node| made_by(node, &step.name)) {
            self.update(&node.id, |s| {
                // Also when another step has done its part already, because then it's only half of what it should be.
                if matches!(s.status, Status::Queued | Status::Built) {
                    s.status = Status::Skipped;
                    s.tried = node.fingerprint.clone();
                    s.message = Some(format!("Waiting for {culprit}"));
                }
            });
        }
    }

    /// Runs one step and looks at what it did. Returns the name to blame when nothing after it can go on.
    fn step(&self, plan: &Plan, todo: &mut Vec<usize>, turn: usize, old: &Old, crew: &mut Crew) -> Result<Option<String>> {
        let setup = &plan.setup;
        self.publish(serde_json::json!({"type": "run", "run": *lock(&self.run)}));
        for id in self.mine(&setup.pipeline.steps[todo[turn]]) {
            self.update(&id, |s| s.status = Status::Running);
        }
        let output = Output::default();
        let this = Turn { setup, at: todo[turn], output: &output, shift: &plan.shift, limit: None };
        let act = self.act(&this, crew, |now, step| {
            if step.danger.is_none() {
                lock(&self.outputs).insert(step.name.clone(), (output.clone(), now.secrets.clone()));
                // Written down first, for when Gremlin itself is stopped.
                lock(&self.notebook).traces.entry(step.name.clone()).or_default().begin(step);
                self.save()?;
            }
            Ok(())
        })?;
        let Act { step, secrets, failed, ms, after, change, touched, files, .. } = act;
        let step = &step;
        {
            let last = self.setup();
            *lock(&self.setup) = Arc::new(Setup { pipeline: last.pipeline.with(step), ..(*last).clone() });
        }
        let stopped = plan.shift.cancelled();
        *lock(&self.catalog) = after.clone();
        let begun = step.danger.is_none();
        if let Some(half) = lock(&self.notebook).traces.get_mut(&step.name).filter(|_| begun).and_then(|trace| trace.half.as_mut()) {
            half.files.clone_from(&files);
            if failed.is_some() || stopped {
                // What it did is still there, and the next time it may skip that part.
                half.writes.extend(change.written.iter().cloned());
                half.reads.extend(change.read.iter().cloned());
            }
        }
        if failed.is_some() || stopped {
            self.doubt(plan, step, &touched, &change.gone, crew);
        }
        if stopped {
            return Ok(None);
        }
        if let Some(why) = failed {
            let why = secrets.hide(&why);
            let later = todo[turn..].iter().map(|at| &setup.pipeline.steps[*at]);
            self.redraw(old, &later.collect::<Vec<_>>());
            let project = self.project();
            for node in project.nodes.iter().filter(|node| made_by(node, &step.name)) {
                self.update(&node.id, |s| {
                    s.status = Status::Error;
                    s.ms = Some(ms);
                    s.finished_at = Some(now());
                    s.tried = node.fingerprint.clone();
                    s.message = Some(why.clone());
                });
            }
            return Ok(Some(step.name.clone()));
        }

        // Only what brings data in can leave something for the others to fill.
        let mut empties = BTreeSet::new();
        for name in change.written.iter().filter(|name| step.rests() && after[*name].definition.is_none() && !after[*name].foreign) {
            if postgres::reading(&mut crew.clients[0], &crew.own.reads, None, |t| postgres::is_empty(t, &name.sql())).unwrap_or(false) {
                empties.insert(name.clone());
            }
        }
        {
            let traces = &mut lock(&self.notebook).traces;
            // A release starts with what's in production, so it goes on where the last one was.
            let mut last = traces.remove(&step.name).unwrap_or_default();
            if let Some(earlier) = old.traces.get(&step.name).filter(|_| self.release && !last.ever()) {
                last = Trace { half: last.half, ..earlier.clone() };
            }
            // It doesn't do everything every time. What it did before still counts, unless its code is different now.
            let still = |name: &&Name| last.fingerprint == step.fingerprint || step.mentions(name);
            let half = last.half.as_deref().cloned().unwrap_or_default();
            let writes = last.writes.iter().filter(still).chain(&half.writes).filter(|name| after.contains_key(*name));
            let writes: BTreeSet<Name> = writes.chain(&change.written).cloned().collect();
            let reads = last.reads.iter().filter(still).chain(&half.reads).chain(&change.read).cloned().collect();
            let trace = Trace { writes, reads, empties, fingerprint: step.fingerprint.clone(), half: None, order: step.order(), files };
            traces.insert(step.name.clone(), trace);
        }
        self.wake(plan, todo, turn);
        let later = self.coming(plan, &todo[turn + 1..]);
        self.redraw(old, &later);
        let due = self.doubt(plan, step, &touched, &change.gone, crew);
        crew.due.extend(due);
        plan.shift.on_stop(vec![crew.halt()]);
        self.count(plan, step, &touched, ms, crew);

        Ok(self.check(plan, crew, &later, old, false))
    }

    /// Takes back the result of every check that looks at something that this step changed, and says which ones.
    /// Otherwise a run that ends before they get their turn would leave an answer about something else.
    fn doubt(&self, plan: &Plan, step: &Step, touched: &BTreeSet<Name>, gone: &BTreeSet<Name>, crew: &mut Crew) -> Vec<(String, String)> {
        let all = crew.hit(&self.project(), Some(step), touched, gone);
        lock(&plan.doubted).extend(all.iter().cloned());
        let states = self.states();
        let known = |(node, check): &&(String, String)| {
            states.get(node).and_then(|state| state.checks.get(check)).is_some_and(|check| check.status != CheckStatus::Waiting)
        };
        for (node, check) in all.iter().filter(known) {
            self.update(node, |s| drop(s.checks.insert(check.clone(), CheckState::default())));
        }
        all
    }

    /// Finds out how many rows there are now in everything that the step changed.
    fn count(&self, plan: &Plan, step: &Step, touched: &BTreeSet<Name>, ms: u64, crew: &mut Crew) {
        let (setup, own) = (&plan.setup, crew.own);
        let project = self.project();
        let mine = |node: &Node| made_by(node, &step.name);
        let nodes: Vec<&Node> =
            project.nodes.iter().filter(|node| mine(node) || name_of(node).is_some_and(|name| touched.contains(&name))).collect();
        spread(&mut crew.clients, &nodes, |client, node| {
            let rows = match &node.relation {
                None => Ok(None),
                Some(relation) if node.kind == Kind::View => match postgres::quick_count(client, &own.reads, &relation.sql) {
                    // Too slow to know. That's not the same as broken.
                    Err(error) if !postgres::is_refusal(&error) => Ok(None),
                    rows => rows.map(Some),
                },
                Some(relation) => match postgres::reading(client, &own.reads, None, |t| postgres::count(t, &relation.sql)) {
                    // Someone stopped it. That says nothing about the table.
                    Err(_) if plan.shift.cancelled() => Ok(None),
                    rows => rows.map(Some),
                },
            };
            self.update(&node.id, |s| {
                if mine(node) {
                    s.ms = Some(ms);
                    s.finished_at = Some(now());
                    s.fingerprint = node.fingerprint.clone();
                    s.tried = node.fingerprint.clone();
                }
                match rows {
                    Ok(rows) => {
                        if mine(node) || s.status == Status::Error {
                            (s.status, s.message) = (Status::Built, None);
                        }
                        s.rows = rows;
                    }
                    Err(why) => {
                        let why = setup.secrets.hide(&format!("It's there, but nobody can read it: {why:#}"));
                        (s.status, s.message, s.rows) = (Status::Error, Some(why), None)
                    }
                }
            });
        });
    }

    /// Runs every check that has something new to look at, once nothing that's still to come changes that
    /// again. Returns the name to blame when nothing else can go on.
    fn check(&self, plan: &Plan, crew: &mut Crew, later: &[&Step], old: &Old, last: bool) -> Option<String> {
        let own = crew.own;
        let project = self.project();
        let ready = {
            let traces = &lock(&self.notebook).traces;
            let trace = |step: &str| traces.get(step).filter(|trace| trace.ever()).or(old.traces.get(step));
            crew.ready(&project, |name| comes(later, trace, name), last)
        };
        let bad = spread(&mut crew.clients, &ready, |client, (node, check)| {
            let set = |state: CheckState| {
                let state = CheckState { fingerprint: check.fingerprint(), ..state };
                self.update(&node.id, |s| drop(s.checks.insert(check.id.clone(), state)));
            };
            set(CheckState { status: CheckStatus::Running, ..CheckState::default() });
            let result = ask(client, own, check, &plan.setup.secrets, None);
            if plan.shift.cancelled() && result.is_err() {
                return false;
            }
            let stops = stops(check, &result);
            set(match result {
                Ok(n) => {
                    let status = if n == 0 { CheckStatus::Passed } else { CheckStatus::Failed };
                    CheckState { status, failures: Some(n), stops, ..CheckState::default() }
                }
                Err(why) => CheckState { status: CheckStatus::Error, message: Some(why), stops, ..CheckState::default() },
            });
            stops
        });
        ready.iter().zip(bad).find(|(_, bad)| *bad).map(|((node, _), _)| node.name.clone())
    }

    /// Does something with the table behind a machine.
    fn with_table<T>(&self, id: &str, work: impl FnOnce(&mut Client, &Own, &Name, Option<u64>) -> Result<T>) -> Result<T> {
        let project = self.project();
        let node = project.node(id).context("That machine isn't in the project")?;
        let name = name_of(node).with_context(|| format!("There's no table to look into at {}", node.name))?;
        let rows = lock(&self.states).get(id).and_then(|state| state.rows);
        let setup = self.setup();
        let own = &setup.own;
        own.with(|client| work(client, own, &name, rows)).map_err(|error| {
            if postgres::is_missing(&error) {
                anyhow!("{} isn't there yet.", node.name)
            } else {
                anyhow!(setup.secrets.hide(&format!("{error:#}")))
            }
        })
    }

    fn makers(&self, id: &str) -> Result<Vec<String>> {
        let project = self.project();
        let node = project.node(id).context("That machine isn't in the project")?;
        Ok(node.makers.iter().map(|maker| maker.step.clone()).collect())
    }
}

/// Everything that goes along from one step to the next.
struct Crew<'a> {
    own: &'a Own,
    clients: Vec<Client>,
    /// The checks that still have to look at something: the machine and the check.
    due: BTreeSet<(String, String)>,
    /// The tables that a check reads, by its SQL.
    used: HashMap<String, BTreeSet<Name>>,
}

impl<'a> Crew<'a> {
    fn new(own: &'a Own) -> Result<Self> {
        let clients = (0..WORKERS).map(|_| own.connect()).collect::<Result<_>>()?;
        Ok(Self { own, clients, due: BTreeSet::new(), used: HashMap::new() })
    }

    fn halt(&self) -> Halt {
        postgres::halt(self.own.server(), &self.clients)
    }

    /// The checks that look at something that's different or gone now, or that belong to what this step makes.
    fn hit(&mut self, project: &Project, step: Option<&Step>, touched: &BTreeSet<Name>, gone: &BTreeSet<Name>) -> Vec<(String, String)> {
        let mut all = Vec::new();
        for (node, check) in project.nodes.iter().flat_map(|node| node.checks.iter().map(move |check| (node, check))) {
            let hit = match self.uses(project, node, check) {
                Some(names) => names.iter().any(|name| touched.contains(name) || gone.contains(name)),
                None => !gone.is_empty(),
            };
            if hit || step.is_some_and(|step| made_by(node, &step.name)) {
                all.push((node.id.clone(), check.id.clone()));
            }
        }
        all
    }

    /// Takes out the checks that can have a look, because nothing that's still to come changes that again.
    fn ready<'p>(&mut self, project: &'p Project, comes: impl Fn(&Name) -> bool, last: bool) -> Vec<(&'p Node, &'p Check)> {
        let mut ready = Vec::new();
        for (id, check) in std::mem::take(&mut self.due) {
            // It can be gone, if a step made something else this time.
            let Some(node) = project.node(&id) else { continue };
            let Some(found) = node.checks.iter().find(|own| own.id == check) else { continue };
            let waits = !last && self.uses(project, node, found).is_none_or(|names| names.iter().any(&comes));
            if waits {
                self.due.insert((id, check));
            } else {
                ready.push((node, found));
            }
        }
        ready
    }

    /// The tables that a check looks at. None if one of them isn't there.
    fn uses(&mut self, project: &Project, node: &Node, check: &Check) -> Option<BTreeSet<Name>> {
        let mut names: BTreeSet<Name> = name_of(node).into_iter().collect();
        let Ok(sql) = &check.sql else { return Some(names) };
        if !self.used.contains_key(sql) {
            match postgres::tables(&mut self.clients[0], &self.own.reads, &as_query(sql)) {
                Ok(found) => drop(self.used.insert(sql.clone(), found)),
                Err(error) if postgres::is_missing(&error) => return None,
                // Something else is wrong with it, such as a column that's gone. It says so when it runs. Until then, its
                // own words have to do.
                Err(_) => {
                    let said = Said::of(sql);
                    let named = |name: &Name| said.looks.iter().any(|(mention, _)| mention.is(name));
                    names.extend(project.nodes.iter().filter_map(name_of).filter(named));
                }
            }
        }
        names.extend(self.used.get(sql).into_iter().flatten().cloned());
        Some(names)
    }
}

/// What Gremlin remembers, if that's about the database that's there now.
fn recall(folder: &Path, own: &Own) -> Result<(Notebook, Catalog)> {
    let word = own.find()?;
    let saved = fs::read(folder.join("pipeline.json")).ok().and_then(|json| serde_json::from_slice::<Notebook>(&json).ok());
    let mut notebook = saved.unwrap_or_default();
    if notebook.word.is_empty() || word.as_ref() != Some(&notebook.word) {
        notebook.start_over(String::new());
        return Ok((notebook, Catalog::default()));
    }
    // A Gremlin that was cut short left these behind.
    for state in notebook.states.values_mut() {
        if matches!(state.status, Status::Queued | Status::Running) {
            state.status = if state.fingerprint.is_empty() { Status::New } else { Status::Changed };
        }
        for check in state.checks.values_mut().filter(|check| check.status == CheckStatus::Running) {
            *check = CheckState::default();
        }
    }
    Ok((notebook, own.with(|client| own.catalog(client))?))
}

impl Factory for Runner {
    fn reload(&self) -> Result<bool> {
        if self.release {
            return Ok(false);
        }
        self.shifts.between(|| self.refresh()).transpose().map(|done| done.is_some())
    }

    fn plan_run(self: Arc<Self>, request: &RunRequest) -> Result<Job> {
        let plan = self.plan(request)?;
        Ok(Box::new(move || self.execute(plan)))
    }

    fn plan_attack(self: Arc<Self>, request: &RaidRequest, until: Option<Instant>) -> Result<Job> {
        let raid = self.plan_raid(request, until)?;
        Ok(Box::new(move || self.execute_raid(raid)))
    }

    fn code(&self, id: &str) -> Result<Vec<Code>> {
        let project = self.project();
        let node = project.node(id).context("That machine isn't in the project")?;
        let setup = self.setup();
        let commands: Vec<String> = node.makers.iter().map(|maker| maker.run.clone()).collect();
        let files = setup.pipeline.files_of(node);
        let files = files.iter().filter_map(|file| Some((file.path.display().to_string(), file.text()?.to_string())));
        let view = (!node.compiled.is_empty()).then(|| ("As Postgres reads it".to_string(), node.compiled.clone()));
        let command = (!commands.is_empty()).then(|| ("Command".to_string(), commands.join("\n")));
        let all = files.chain(view).chain(command);
        Ok(all.map(|(label, text)| Code { label, text: setup.secrets.hide(&text) }).collect())
    }

    fn output(&self, id: &str) -> Result<Vec<Code>> {
        let (makers, secrets) = (self.makers(id)?, self.setup().secrets.clone());
        let outputs = lock(&self.outputs);
        // Someone can have changed a password since.
        let said = makers.into_iter().filter_map(|step| outputs.get(&step).map(|(output, then)| (step, then.hide(&output.text()))));
        Ok(said.map(|(label, text)| Code { label, text: secrets.hide(&text) }).collect())
    }

    fn rows(&self, id: &str, limit: usize) -> Result<Rows> {
        self.with_table(id, |client, own, name, _| postgres::look(client, &own.reads, &name.sql(), limit))
    }

    fn columns(&self, id: &str) -> Result<Vec<Vec<Option<String>>>> {
        self.with_table(id, |client, own, name, rows| postgres::profile(client, &own.reads, name, rows))
    }

    fn failing_rows(&self, node: &str, check: &str, limit: usize) -> Result<Rows> {
        let project = self.project();
        let node = project.node(node).context("That machine isn't in the project")?;
        let check = node.checks.iter().find(|own| own.id == check).context("That check isn't in the project")?;
        let sql = check.sql.as_ref().map_err(|why| anyhow!(why.clone()))?;
        let setup = self.setup();
        let own = &setup.own;
        own.with(|client| postgres::look(client, &own.reads, &as_query(sql), limit))
            .map_err(|error| anyhow!(setup.secrets.hide(&format!("{error:#}"))))
    }

    fn attacks(&self, id: &str) -> Result<Vec<Attack>> {
        let project = self.project();
        let raw = self.raw(project.node(id).context("That machine isn't in the project")?)?;
        Ok(attack::attacks(&raw.columns()))
    }

    fn sources(&self) -> Vec<PathBuf> {
        let setup = self.setup();
        let files = setup.pipeline.steps.iter().flat_map(|step| &step.files).map(|file| self.root.join(&file.path));
        files.chain([self.root.join(".env")]).collect()
    }
}
