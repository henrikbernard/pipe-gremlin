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
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use ::postgres::Client;
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::{
    attack::Attack,
    engine::stops,
    floor::{
        CheckState, CheckStatus, Code, Factory, Floor, Job, NodeState, RaidRequest, RunRequest, RunState, Shift, Shifts, Status, guarded,
        now,
    },
    pipeline::{NOWHERE, Pipeline, Secrets, Settings, Step, Trace, Traces},
    postgres::{self, Catalog, Name, Own},
    process::{self, Output},
    project::{Check, Kind, Node, Project, hash},
    release::new_id,
    warehouse::{Rows, lock, own_folder},
};

const WORKERS: usize = 4;
/// A server needs a moment to notice that a program is gone.
const SETTLE: Duration = Duration::from_secs(5);
/// This many of the last lines of a command are shown when it fails.
const LAST_LINES: usize = 30;

/// The pipeline as it was described the last time that we looked, and where it's built.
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
}

pub struct Runner {
    floor: Floor,
    folder: PathBuf,
    setup: Mutex<Arc<Setup>>,
    notebook: Mutex<Notebook>,
    /// What's in the database, as far as we know.
    catalog: Mutex<Arc<Catalog>>,
    /// What every step said, and the passwords that could be in there.
    outputs: Mutex<BTreeMap<String, (Output, Secrets)>>,
    /// Keeps a second Gremlin out for as long as this exists.
    _door: File,
}

impl Deref for Runner {
    type Target = Floor;

    fn deref(&self) -> &Floor {
        &self.floor
    }
}

impl Setup {
    /// Goes on with the same connections if they still lead to the same place.
    fn read(root: &Path, last: Option<&Setup>) -> Result<Self> {
        let settings = Settings::read(root);
        let pipeline = Pipeline::load(root, &settings)?;
        let server = pipeline.server(&settings)?;
        let name = database_name(root, &pipeline.name);
        let same = last.map(|last| &last.own).filter(|own| own.name == name && own.server().is_same(&server));
        let own = same.cloned().unwrap_or_else(|| Arc::new(Own::new(server, &name)));
        Ok(Self { secrets: settings.secrets(&pipeline), pipeline, settings, own })
    }
}

/// Every copy of a project on every computer gets a database of its own, also on a server that people share.
fn database_name(root: &Path, project: &str) -> String {
    #[cfg(unix)]
    let host = rustix::system::uname().nodename().to_string_lossy().into_owned();
    #[cfg(not(unix))]
    let host = std::env::var("COMPUTERNAME").unwrap_or_default();
    let plain = |c: char| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' };
    let short: String = project.chars().map(plain).take(30).collect();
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
        let more = catalog.iter().filter(|(_, thing)| thing.definition.is_some() && !thing.stored);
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
        let setup = Setup::read(&root, None)?;
        let (notebook, catalog) = recall(&folder, &setup.own)?;
        let project = setup.pipeline.draw(&catalog, &notebook.traces);
        let floor = Floor::new(root, false, project, notebook.states.clone(), Shifts::default(), broadcast::channel(4096).0);
        let runner = Self {
            floor,
            folder,
            setup: Mutex::new(Arc::new(setup)),
            notebook: Mutex::new(notebook),
            catalog: Mutex::new(Arc::new(catalog)),
            outputs: Mutex::default(),
            _door: door,
        };
        runner.flag_errors();
        Ok(runner)
    }

    fn setup(&self) -> Arc<Setup> {
        lock(&self.setup).clone()
    }

    /// Looks at the files again. Only while nothing is running.
    fn refresh(&self) -> Result<()> {
        let last = self.setup();
        let setup = Setup::read(&self.root, Some(&last))?;
        if !Arc::ptr_eq(&setup.own, &last.own) {
            let (notebook, catalog) = recall(&self.folder, &setup.own)?;
            *lock(&self.states) = notebook.states.clone();
            *lock(&self.notebook) = notebook;
            *lock(&self.catalog) = Arc::new(catalog);
        }
        let project = setup.pipeline.draw(&lock(&self.catalog).clone(), &lock(&self.notebook).traces);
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
            // Someone threw it away, so nothing that we remember is still true.
            *lock(&self.notebook) = Notebook::default();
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
        let mut old = Old::default();
        let result = guarded(|| self.work(&plan, &mut old));
        // What's left from before a fresh start isn't there any more.
        self.redraw(&plan.setup, &Old::default(), &[]);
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
    fn redraw(&self, setup: &Setup, old: &Old, later: &[&Step]) {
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
        self.show(setup.pipeline.draw(&catalog, &traces));
    }

    fn work(&self, plan: &Plan, old: &mut Old) -> Result<()> {
        let (setup, steps) = (&plan.setup, plan.steps());
        let own = &setup.own;
        *lock(&self.run) = RunState { running: true, total: steps.len(), ..RunState::default() };
        if plan.fresh {
            let word = new_id()?;
            let last = lock(&self.notebook).word.clone();
            own.make(&word, &last)?;
            let notebook = std::mem::replace(&mut *lock(&self.notebook), Notebook { word, ..Notebook::default() });
            *old = Old { traces: notebook.traces, catalog: std::mem::take(&mut *lock(&self.catalog)) };
            self.save()?;
        }
        {
            let (project, mut states) = (self.project(), lock(&self.states));
            for node in project.nodes.iter().filter(|node| steps.iter().any(|step| made_by(node, &step.name))) {
                let state = states.entry(node.id.clone()).or_default();
                state.status = Status::Queued;
                state.message = None;
                state.checks = node.checks.iter().map(|check| (check.id.clone(), CheckState::default())).collect();
            }
        }
        self.publish(self.snapshot());

        let mut crew =
            Crew { clients: (0..WORKERS).map(|_| own.connect()).collect::<Result<_>>()?, due: BTreeSet::new(), used: HashMap::new() };
        // From a Gremlin that was cut short.
        own.evict(&mut crew.clients[0])?;
        let mut blocked: Option<String> = None;
        if plan.whole {
            // What the resting steps made is still there, and so is what's wrong with it. This also goes for a
            // check that's new.
            let (project, states) = (self.project(), self.states());
            for node in project.nodes.iter().filter(|node| node.error.is_none() && !steps.iter().any(|step| made_by(node, &step.name))) {
                let passed = |check: &Check| {
                    let last = states.get(&node.id).and_then(|state| state.checks.get(&check.id));
                    last.is_some_and(|last| last.status == CheckStatus::Passed && last.fingerprint == check.fingerprint())
                };
                crew.due.extend(node.checks.iter().filter(|check| !passed(check)).map(|check| (node.id.clone(), check.id.clone())));
            }
            plan.shift.on_stop(vec![postgres::halt(own.server(), &crew.clients)]);
            blocked = self.check(plan, &mut crew, &steps, old, false);
        }
        for (i, step) in steps.iter().enumerate() {
            if plan.shift.cancelled() {
                // An earlier step did a part of these, and the rest won't come.
                for id in steps[i..].iter().flat_map(|step| self.mine(step)) {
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
                    blocked = self.step(plan, step, &steps[i + 1..], old, &mut crew)?;
                    self.save()?;
                }
            }
            self.step_done();
        }
        if blocked.is_none() && !plan.shift.cancelled() {
            // Nothing else is coming. Whatever these were waiting for isn't there.
            self.check(plan, &mut crew, &[], old, true);
        }
        Ok(())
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
    fn step(&self, plan: &Plan, step: &Step, later: &[&Step], old: &Old, crew: &mut Crew) -> Result<Option<String>> {
        let setup = &plan.setup;
        let own = &setup.own;
        self.publish(serde_json::json!({"type": "run", "run": *lock(&self.run)}));
        for id in self.mine(step) {
            self.update(&id, |s| s.status = Status::Running);
        }
        let before = own.catalog(&mut crew.clients[0])?;
        if step.danger.is_none() {
            // Written down first, for when Gremlin itself is stopped.
            lock(&self.notebook).traces.entry(step.name.clone()).or_default().begin(step);
            self.save()?;
        }
        let started = Instant::now();
        let failed = self.launch(plan, step);
        let ms = started.elapsed().as_millis() as u64;
        // Its last connections can take a moment to go. Anything that stays doesn't belong to the step any more.
        if !own.settle(&mut crew.clients[0], SETTLE)? {
            own.evict(&mut crew.clients[0])?;
            own.settle(&mut crew.clients[0], SETTLE)?;
        }
        let stopped = plan.shift.cancelled();
        // Nobody interrupts this part, because otherwise nobody would know what the step did.
        let after = Arc::new(own.catalog(&mut crew.clients[0])?);
        *lock(&self.catalog) = after.clone();
        let change = compare(&before, &after);
        if !change.gone.is_empty() || change.written.iter().any(|name| after[name].definition.is_some()) {
            crew.used.clear();
        }
        let touched = with_views(&change.written, &after);
        if failed.is_some() || stopped {
            // What it did is still there, and the next time it may skip that part.
            if let Some(half) = lock(&self.notebook).traces.get_mut(&step.name).and_then(|trace| trace.half.as_mut()) {
                half.writes.extend(change.written.iter().cloned());
                half.reads.extend(change.read.iter().cloned());
            }
            self.doubt(plan, step, &touched, &change.gone, crew);
        }
        if stopped {
            return Ok(None);
        }
        if let Some(why) = failed {
            let why = setup.secrets.hide(&why);
            self.redraw(setup, old, &[&[step], later].concat());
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

        {
            let traces = &mut lock(&self.notebook).traces;
            let last = traces.remove(&step.name).unwrap_or_default();
            // It doesn't do everything every time. What it did before still counts, unless its code is different now.
            let still = |name: &&Name| last.fingerprint == step.fingerprint || step.mentions(name);
            let half = last.half.as_deref().cloned().unwrap_or_default();
            let writes = last.writes.iter().filter(still).chain(&half.writes).filter(|name| after.contains_key(*name));
            let writes: BTreeSet<Name> = writes.chain(&change.written).cloned().collect();
            let reads = last.reads.iter().filter(still).chain(&half.reads).chain(&change.read).cloned().collect();
            traces.insert(step.name.clone(), Trace { writes, reads, fingerprint: step.fingerprint.clone(), half: None });
        }
        self.redraw(setup, old, later);
        let due = self.doubt(plan, step, &touched, &change.gone, crew);
        crew.due.extend(due);
        plan.shift.on_stop(vec![postgres::halt(own.server(), &crew.clients)]);
        self.count(plan, step, &touched, ms, crew);

        Ok(self.check(plan, crew, later, old, false))
    }

    /// Takes back the result of every check that looks at something that this step changed, and says which ones.
    /// Otherwise a run that ends before they get their turn would leave an answer about something else.
    fn doubt(&self, plan: &Plan, step: &Step, touched: &BTreeSet<Name>, gone: &BTreeSet<Name>, crew: &mut Crew) -> Vec<(String, String)> {
        let project = self.project();
        let mut all = Vec::new();
        for (node, check) in project.nodes.iter().flat_map(|node| node.checks.iter().map(move |check| (node, check))) {
            let hit = match crew.uses(node, check) {
                Some(names) => names.iter().any(|name| touched.contains(name) || gone.contains(name)),
                None => !gone.is_empty(),
            };
            if hit || made_by(node, &step.name) {
                all.push((node.id.clone(), check.id.clone()));
            }
        }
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

    /// Runs the command. The answer says what went wrong, if anything did.
    fn launch(&self, plan: &Plan, step: &Step) -> Option<String> {
        if let Some(why) = &step.danger {
            return Some(why.clone());
        }
        let Setup { pipeline, settings, secrets, own } = &*plan.setup;
        let output = Output::default();
        lock(&self.outputs).insert(step.name.clone(), (output.clone(), secrets.clone()));
        let around = pipeline.surroundings(step, settings, own.server(), &own.name);
        let ending = match process::run(&step.run, &self.root, &around, &output, &plan.shift) {
            Ok(ending) => ending?,
            Err(error) => format!("{error:#}"),
        };
        let last = output.end(LAST_LINES);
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

    /// Finds out how many rows there are now in everything that the step changed.
    fn count(&self, plan: &Plan, step: &Step, touched: &BTreeSet<Name>, ms: u64, crew: &mut Crew) {
        let setup = &plan.setup;
        let own = &setup.own;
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
        let own = &plan.setup.own;
        let project = self.project();
        let comes = |name: &Name| {
            let traces = &lock(&self.notebook).traces;
            later.iter().any(|step| match traces.get(&step.name).filter(|trace| trace.ever()).or(old.traces.get(&step.name)) {
                Some(trace) if trace.fingerprint == step.fingerprint => trace.writes.contains(name),
                trace => trace.is_some_and(|trace| trace.writes.contains(name)) || step.may_write(name),
            })
        };
        let mut ready: Vec<(&Node, &Check)> = Vec::new();
        for (id, check) in std::mem::take(&mut crew.due) {
            // It can be gone, if a step made something else this time.
            let Some(node) = project.node(&id) else { continue };
            let Some(found) = node.checks.iter().find(|own| own.id == check) else { continue };
            let waits = !last && crew.uses(node, found).is_none_or(|names| names.iter().any(comes));
            if waits {
                crew.due.insert((id, check));
            } else {
                ready.push((node, found));
            }
        }
        let bad = spread(&mut crew.clients, &ready, |client, (node, check)| {
            let set = |state: CheckState| {
                let state = CheckState { fingerprint: check.fingerprint(), ..state };
                self.update(&node.id, |s| drop(s.checks.insert(check.id.clone(), state)));
            };
            set(CheckState { status: CheckStatus::Running, ..CheckState::default() });
            let sql = check.sql.as_deref().map_err(|why| anyhow!(why.clone()));
            let result = sql.and_then(|sql| postgres::reading(client, &own.reads, None, |t| postgres::count(t, &as_query(sql))));
            let result = result.map_err(|why| plan.setup.secrets.hide(&format!("{why:#}")));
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
struct Crew {
    clients: Vec<Client>,
    /// The checks that still have to look at something: the machine and the check.
    due: BTreeSet<(String, String)>,
    /// The tables that a check reads, by its SQL.
    used: HashMap<String, BTreeSet<Name>>,
}

impl Crew {
    /// The tables that a check looks at. None if one of them isn't there.
    fn uses(&mut self, node: &Node, check: &Check) -> Option<BTreeSet<Name>> {
        let mut names: BTreeSet<Name> = name_of(node).into_iter().collect();
        let Ok(sql) = &check.sql else { return Some(names) };
        if !self.used.contains_key(sql) {
            match postgres::tables(&mut self.clients[0], &as_query(sql)) {
                Ok(found) => drop(self.used.insert(sql.clone(), found)),
                Err(error) if postgres::is_missing(&error) => return None,
                // Something else is wrong with it. It says so when it runs.
                Err(_) => {}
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
    match saved.filter(|saved| !saved.word.is_empty() && word.as_ref() == Some(&saved.word)) {
        Some(mut notebook) => {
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
        None => Ok(Default::default()),
    }
}

impl Factory for Runner {
    fn reload(&self) -> Result<bool> {
        self.shifts.between(|| self.refresh()).transpose().map(|done| done.is_some())
    }

    fn plan_run(self: Arc<Self>, request: &RunRequest) -> Result<Job> {
        let plan = self.plan(request)?;
        Ok(Box::new(move || self.execute(plan)))
    }

    fn plan_attack(self: Arc<Self>, _: &RaidRequest) -> Result<Job> {
        bail!("The gremlin can't attack a pipeline of your own code yet. That's the next thing it learns.")
    }

    fn code(&self, id: &str) -> Result<Vec<Code>> {
        let project = self.project();
        let node = project.node(id).context("That machine isn't in the project")?;
        let setup = self.setup();
        let commands: Vec<String> = node.makers.iter().map(|maker| maker.run.clone()).collect();
        let files = setup.pipeline.files_of(node);
        let files = files.iter().filter_map(|file| Some((file.path.display().to_string(), file.text.clone()?)));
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

    fn attacks(&self, _: &str) -> Result<Vec<Attack>> {
        bail!("The gremlin can't attack a pipeline of your own code yet. That's the next thing it learns.")
    }

    fn sources(&self) -> Vec<PathBuf> {
        let setup = self.setup();
        let files = setup.pipeline.steps.iter().flat_map(|step| &step.files).map(|file| self.root.join(&file.path));
        files.chain([self.root.join(".env")]).collect()
    }
}
