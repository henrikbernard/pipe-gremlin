//! Runs a project and keeps track of the state of every machine.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow, bail};
use duckdb::{Connection, InterruptHandle};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::broadcast;

use crate::{
    attack::{self, Alarm, Attack, Details, Look, Outcome, Report, Restless, Round, Verdict},
    jinja::Relation,
    production,
    project::{CONTROL, Check, Kind, NOTEBOOK, Node, Project, RELEASE, Site, Swap, TRIAL},
    warehouse::{self, Rows, Warehouse, lock},
};

const WORKERS: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Never built.
    #[default]
    New,
    Queued,
    Running,
    Built,
    /// Built, but its SQL or settings have changed since.
    Changed,
    Error,
    /// Something it depends on didn't work.
    Skipped,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    #[default]
    Waiting,
    Running,
    Passed,
    Failed,
    /// The check itself couldn't run.
    Error,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CheckState {
    pub status: CheckStatus,
    pub failures: Option<u64>,
    pub message: Option<String>,
    /// Whether this result keeps everything after the machine from being built.
    #[serde(default)]
    pub stops: bool,
    /// Which version of the check this result belongs to.
    #[serde(default)]
    pub fingerprint: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct NodeState {
    pub status: Status,
    pub rows: Option<u64>,
    pub ms: Option<u64>,
    pub finished_at: Option<u64>,
    pub message: Option<String>,
    pub checks: BTreeMap<String, CheckState>,
    /// The version of the node that was last built.
    #[serde(default)]
    pub fingerprint: String,
    /// The version of the last attempt, whether or not it worked.
    #[serde(default)]
    pub tried: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct RunState {
    pub running: bool,
    pub total: usize,
    pub done: usize,
    pub stopped: bool,
    pub ms: u64,
    /// The raw table that the gremlin is attacking. None for a normal run.
    pub raid: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RunRequest {
    /// Only this node, plus whatever it needs that hasn't been built. Everything if absent.
    pub node: Option<String>,
    /// Also rebuild what depends on it.
    pub downstream: bool,
    /// Rebuild incremental models from scratch.
    pub full_refresh: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RaidRequest {
    /// The raw table to break a copy of.
    pub node: String,
    /// The ids of the attacks. All of them if there are none.
    #[serde(default)]
    pub attacks: Vec<String>,
}

struct Job {
    cancel: Arc<AtomicBool>,
    handles: Vec<Arc<InterruptHandle>>,
    /// Whether it's about a release. The workshop stands still then.
    release: bool,
}

/// One thing at a time: a run, a raid or a release.
#[derive(Clone, Default)]
pub struct Shifts(Arc<Mutex<Roster>>);

#[derive(Default)]
struct Roster {
    job: Option<Job>,
    /// This Gremlin is on its way out.
    closed: bool,
}

impl Shifts {
    pub fn start(&self, release: bool) -> Result<Arc<Shift>> {
        let mut roster = lock(&self.0);
        match &roster.job {
            _ if roster.closed => bail!("Gremlin is closing"),
            Some(Job { release: true, .. }) => bail!("Gremlin is busy with a release"),
            Some(_) => bail!("The factory is already running"),
            None => {}
        }
        let cancel = Arc::new(AtomicBool::new(false));
        roster.job = Some(Job { cancel: cancel.clone(), handles: Vec::new(), release });
        Ok(Arc::new(Shift { shifts: self.clone(), cancel }))
    }

    /// Stops what's going on and returns once it has really stopped. Returns false when nothing was going on.
    pub fn stop(&self) -> bool {
        let Some(current) = lock(&self.0).job.as_ref().map(|j| j.cancel.clone()) else { return false };
        loop {
            {
                let roster = lock(&self.0);
                // Whatever started in the meantime is none of our business.
                let Some(job) = roster.job.as_ref().filter(|j| Arc::ptr_eq(&j.cancel, &current)) else { return true };
                job.cancel.store(true, Ordering::SeqCst);
                // Repeated, because a query that is only just starting misses an interrupt.
                job.handles.iter().for_each(|h| h.interrupt());
            }
            thread::sleep(Duration::from_millis(30));
        }
    }

    /// Stops what's going on, and lets nothing new start.
    pub fn close(&self) {
        lock(&self.0).closed = true;
        self.stop();
    }
}

/// Someone asked for this, so nothing went wrong.
#[derive(Debug)]
pub struct Stopped;

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Stopped")
    }
}

impl std::error::Error for Stopped {}

/// The right to use the factory, for as long as this exists.
pub struct Shift {
    shifts: Shifts,
    cancel: Arc<AtomicBool>,
}

impl Shift {
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// Once someone stopped it, whatever went wrong isn't news any more.
    pub fn unless_stopped<T>(&self, result: Result<T>) -> Result<T> {
        if self.cancelled() { Err(Stopped.into()) } else { result }
    }

    /// From here on, stopping also interrupts what these are doing.
    pub fn watch(&self, conns: &[Connection]) {
        if let Some(job) = &mut lock(&self.shifts.0).job {
            job.handles = conns.iter().map(Connection::interrupt_handle).collect();
        }
    }
}

impl Drop for Shift {
    fn drop(&mut self) {
        lock(&self.shifts.0).job = None;
    }
}

pub struct Plan {
    project: Arc<Project>,
    nodes: Vec<usize>,
    full_refresh: bool,
    before: BTreeMap<String, NodeState>,
    shift: Arc<Shift>,
    trial: bool,
}

impl Plan {
    /// The ids of everything this run builds.
    pub fn ids(&self) -> HashSet<String> {
        self.nodes.iter().map(|i| self.project.nodes[*i].id.clone()).collect()
    }
}

/// A series of attacks on one raw table.
pub struct Raid {
    /// The project as it is in the trial, and everything there that uses the raw table.
    plan: Plan,
    /// Where the raw table is in the plan.
    target: usize,
    /// The raw table itself.
    base: Relation,
    attacks: Vec<Attack>,
    basis: String,
    number: u64,
    /// When there's no time left for more attacks.
    until: Option<Instant>,
}

/// What the attacks on one raw table showed.
#[derive(Default)]
struct Trials {
    /// In the order in which they are listed.
    found: Vec<(Report, Details)>,
    notes: Vec<String>,
}

/// Everyone who follows along, in the browser or in the terminal.
pub type Events = broadcast::Sender<Arc<str>>;

pub struct Engine {
    pub root: PathBuf,
    site: Site,
    warehouse: Arc<Warehouse>,
    /// The folder for throwaway databases.
    folder: PathBuf,
    /// The database that this release is for. None in the workshop.
    production: Option<String>,
    project: RwLock<Arc<Project>>,
    states: Mutex<BTreeMap<String, NodeState>>,
    trials: Mutex<BTreeMap<String, Trials>>,
    raids: AtomicU64,
    run: Mutex<RunState>,
    shifts: Shifts,
    events: Events,
}

#[derive(Clone, Copy)]
enum Unit {
    Node(usize),
    Check(usize, usize),
}

struct Board {
    ready: VecDeque<usize>,
    waiting: Vec<usize>,
    /// The name of the node or check that stopped this unit from running.
    blocked: Vec<Option<String>>,
    left: usize,
}

impl Engine {
    pub fn open(root: &Path) -> Result<Self> {
        let root = root.canonicalize().with_context(|| format!("There is no folder {}", root.display()))?;
        let site = Site::workshop(&root);
        let project = Project::load(&site)?;
        let warehouse = Arc::new(Warehouse::open(&root)?);
        let saved = warehouse.load_state().and_then(|json| serde_json::from_str(&json).ok()).unwrap_or_default();
        let folder = root.join(".gremlin");
        Ok(Self::new(site, project, warehouse, folder, None, saved, Shifts::default(), broadcast::channel(4096).0))
    }

    /// Builds and checks a version of the project next to production. Its tables go to the release
    /// database, which has to be open already.
    pub fn for_release(site: Site, warehouse: Arc<Warehouse>, folder: &Path, shifts: Shifts, events: Events) -> Result<Self> {
        let project = Project::load(&site)?;
        project.profile.place()?;
        let production = project.profile.main.clone();
        Ok(Self::new(site, project, warehouse, folder.into(), production, BTreeMap::new(), shifts, events))
    }

    #[allow(clippy::too_many_arguments)]
    fn new(
        site: Site,
        project: Project,
        warehouse: Arc<Warehouse>,
        folder: PathBuf,
        production: Option<String>,
        saved: BTreeMap<String, NodeState>,
        shifts: Shifts,
        events: Events,
    ) -> Self {
        Self {
            root: site.root.clone(),
            site,
            warehouse,
            folder,
            production,
            states: Mutex::new(carry_over(&project, saved)),
            project: RwLock::new(Arc::new(project)),
            trials: Mutex::default(),
            raids: AtomicU64::default(),
            run: Mutex::default(),
            shifts,
            events,
        }
    }

    /// What a release next to this workshop uses as well.
    pub fn shared(&self) -> (Arc<Warehouse>, Shifts, Events) {
        (self.warehouse.clone(), self.shifts.clone(), self.events.clone())
    }

    pub fn project(&self) -> Arc<Project> {
        self.project.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<str>> {
        self.events.subscribe()
    }

    pub fn publish(&self, mut event: serde_json::Value) {
        event["release"] = self.production.is_some().into();
        let _ = self.events.send(event.to_string().into());
    }

    pub fn snapshot(&self) -> serde_json::Value {
        let project = self.project();
        json!({
            "type": "snapshot",
            "release": self.production.is_some(),
            "project": *project,
            "states": *lock(&self.states),
            "run": *lock(&self.run),
            "trials": self.trials(&project),
        })
    }

    fn trials(&self, project: &Project) -> serde_json::Value {
        let trials = lock(&self.trials);
        let all = trials.iter().filter(|(id, _)| project.node(id).is_some()).map(|(id, trials)| {
            let basis = attack::basis(project, id);
            let reports: Vec<Report> =
                trials.found.iter().map(|(report, _)| Report { outdated: report.basis != basis, ..report.clone() }).collect();
            (id.clone(), json!({"reports": reports, "notes": trials.notes}))
        });
        serde_json::Value::Object(all.collect())
    }

    /// Picks up edits made on disk. Does nothing while a run is using the old version. A release has its
    /// own copy of the project, so that doesn't matter.
    pub fn reload(&self) -> Result<bool> {
        let roster = lock(&self.shifts.0);
        if roster.job.as_ref().is_some_and(|job| !job.release) {
            return Ok(false);
        }
        let project = Arc::new(Project::load(&self.site)?);
        let mut states = lock(&self.states);
        *states = carry_over(&project, std::mem::take(&mut states));
        *self.project.write().unwrap_or_else(|e| e.into_inner()) = project;
        drop(states);
        drop(roster);
        self.publish(self.snapshot());
        Ok(true)
    }

    pub fn plan(&self, request: &RunRequest) -> Result<Plan> {
        self.plan_in(self.shifts.start(false)?, request)
    }

    pub fn plan_in(&self, shift: Arc<Shift>, request: &RunRequest) -> Result<Plan> {
        let project = self.project();
        let states = lock(&self.states).clone();
        let nodes = select(&project, &states, request)?;
        Ok(Plan { project, nodes, full_refresh: request.full_refresh, before: states, shift, trial: false })
    }

    /// Stops the run and returns once it has really stopped.
    pub fn stop(&self) {
        self.shifts.stop();
    }

    /// Runs the plan and returns when it's finished.
    pub fn execute(&self, plan: Plan) -> Result<RunState> {
        let started = Instant::now();
        let result = self.execute_units(&plan);
        let saved = {
            let mut states = lock(&self.states);
            for index in &plan.nodes {
                let id = &plan.project.nodes[*index].id;
                let unfinished = states.get(id).is_none_or(|s| matches!(s.status, Status::Queued | Status::Running));
                if unfinished {
                    states.insert(id.clone(), plan.before.get(id).cloned().unwrap_or_default());
                }
                for check in states.get_mut(id).into_iter().flat_map(|s| s.checks.values_mut()) {
                    if check.status == CheckStatus::Running {
                        *check = CheckState::default();
                    }
                }
            }
            let json = serde_json::to_string(&*states);
            drop(states);
            // A release is only for now. Nobody goes on with it later.
            if self.production.is_some() { Ok(()) } else { json.map_err(Into::into).and_then(|json| self.warehouse.save_state(&json)) }
        };
        let run = self.finish(plan.shift, started);
        // Only now, so a failed save can't leave the factory stuck in "running".
        result.and(saved).map(|()| run)
    }

    fn finish(&self, shift: Arc<Shift>, started: Instant) -> RunState {
        let run = {
            let mut run = lock(&self.run);
            run.running = false;
            run.stopped = shift.cancelled();
            run.ms = started.elapsed().as_millis() as u64;
            run.clone()
        };
        // First, because whoever hears that it's over may want to start something else.
        drop(shift);
        self.publish(self.snapshot());
        run
    }

    fn step_done(&self) {
        let run = {
            let mut run = lock(&self.run);
            run.done += 1;
            run.clone()
        };
        self.publish(json!({"type": "run", "run": run}));
    }

    fn execute_units(&self, plan: &Plan) -> Result<()> {
        let project = &plan.project;
        let (units, needs) = units(project, plan);
        *lock(&self.run) = RunState { running: true, total: units.len(), ..RunState::default() };
        {
            let mut states = lock(&self.states);
            for index in &plan.nodes {
                let node = &project.nodes[*index];
                let state = states.entry(node.id.clone()).or_default();
                state.status = Status::Queued;
                state.message = None;
                state.checks = node.checks.iter().map(|c| (c.id.clone(), CheckState::default())).collect();
            }
        }
        self.publish(self.snapshot());

        let lease = self.warehouse.lease(&project.profile.databases);
        let mut conns = self.workers(&plan.shift)?;
        create_schemas(&conns[0], plan)?;
        schedule(&mut conns, &units, &needs, &plan.shift.cancel, |conn, unit, blocked| {
            let bad = match unit {
                Unit::Node(n) => self.run_node(conn, &project.nodes[n], plan, blocked, &lease.errors),
                Unit::Check(n, c) => self.run_check(conn, &project.nodes[n], c, plan, blocked),
            };
            self.step_done();
            bad
        });
        Ok(())
    }

    /// Connections to work with, which stop() can interrupt.
    fn workers(&self, shift: &Shift) -> Result<Vec<Connection>> {
        let conns = (0..WORKERS).map(|_| self.connect()).collect::<Result<Vec<_>>>()?;
        shift.watch(&conns);
        Ok(conns)
    }

    /// A name without a database means something in this factory. In a release, that must never be a
    /// table from the workshop that happens to have the same name.
    pub fn connect(&self) -> Result<Connection> {
        let conn = self.warehouse.connect()?;
        if self.production.is_some() {
            warehouse::stand_in(&conn, RELEASE)?;
        }
        Ok(conn)
    }

    /// In a release, an incremental table goes on from the one in production, with the same keys and
    /// other rules, so whatever would go wrong there goes wrong here.
    fn bring_history(&self, conn: &Connection, node: &Node, full_refresh: bool) -> Result<()> {
        let (Some(production), Some(relation)) = (&self.production, &node.relation) else { return Ok(()) };
        if node.kind != Kind::Incremental || warehouse::from_scratch(node, full_refresh) {
            return Ok(());
        }
        let place = production::place(&relation.schema, &relation.name);
        match production::catalog(conn, production)?.remove(&place) {
            Some((there, shape)) if !shape.view => production::copy(conn, &shape, &there, relation),
            _ => Ok(()),
        }
    }

    /// Returns the name to blame when whatever comes next can't run.
    fn run_node(
        &self,
        conn: &Connection,
        node: &Node,
        plan: &Plan,
        blocked: Option<String>,
        source_errors: &HashMap<String, String>,
    ) -> Option<String> {
        if let Some(culprit) = blocked {
            self.update(&node.id, |s| {
                s.status = Status::Skipped;
                s.tried = node.fingerprint.clone();
                s.message = Some(format!("Waiting for {culprit}"));
            });
            return Some(culprit);
        }
        self.update(&node.id, |s| s.status = Status::Running);
        let started = Instant::now();
        let unreachable = node.relation.as_ref().filter(|_| node.kind == Kind::Source).and_then(|r| source_errors.get(&r.database));
        let result = match (&node.error, unreachable) {
            (Some(why), _) | (None, Some(why)) => Err(anyhow!(why.clone())),
            (None, None) if node.kind == Kind::Exposure => Ok(None),
            (None, None) => guarded(|| {
                self.bring_history(conn, node, plan.full_refresh)?;
                warehouse::build(conn, node, plan.full_refresh)
            })
            .map(Some),
        };
        if plan.shift.cancelled() && result.is_err() {
            return Some(node.name.clone());
        }
        let bad = result.is_err();
        self.update(&node.id, |s| {
            s.ms = Some(started.elapsed().as_millis() as u64);
            s.finished_at = Some(now());
            s.tried = node.fingerprint.clone();
            match result {
                Ok(rows) => {
                    s.status = Status::Built;
                    s.rows = rows;
                    s.fingerprint = node.fingerprint.clone();
                }
                Err(why) => {
                    s.status = Status::Error;
                    s.message = Some(format!("{why:#}"));
                }
            }
        });
        bad.then(|| node.name.clone())
    }

    fn run_check(&self, conn: &Connection, node: &Node, index: usize, plan: &Plan, blocked: Option<String>) -> Option<String> {
        if blocked.is_some() {
            return blocked;
        }
        let check = &node.checks[index];
        let set = |state: CheckState| {
            let state = CheckState { fingerprint: check.fingerprint(), ..state };
            self.update(&node.id, |s| drop(s.checks.insert(check.id.clone(), state)));
        };
        set(CheckState { status: CheckStatus::Running, ..CheckState::default() });
        let result = match &check.sql {
            Ok(sql) => guarded(|| warehouse::failures(conn, sql)).map_err(|e| e.to_string()),
            Err(why) => Err(why.clone()),
        };
        if plan.shift.cancelled() && result.is_err() {
            return None;
        }
        let stops = stops(check, &result);
        set(match result {
            Ok(n) => CheckState {
                status: if n == 0 { CheckStatus::Passed } else { CheckStatus::Failed },
                failures: Some(n),
                stops,
                ..CheckState::default()
            },
            Err(why) => CheckState { status: CheckStatus::Error, message: Some(why), stops, ..CheckState::default() },
        });
        stops.then(|| node.name.clone())
    }

    fn update(&self, id: &str, change: impl FnOnce(&mut NodeState)) {
        let mut states = lock(&self.states);
        let state = states.entry(id.into()).or_default();
        change(state);
        let event = json!({"type": "node", "id": id, "state": state});
        // Sent while locked, so events arrive in the order things happened.
        self.publish(event);
    }

    pub fn states(&self) -> BTreeMap<String, NodeState> {
        lock(&self.states).clone()
    }

    pub fn rows(&self, id: &str, limit: usize) -> Result<Rows> {
        self.with_table(id, |conn, from| warehouse::look(conn, from, limit))
    }

    pub fn columns(&self, id: &str) -> Result<Vec<Vec<Option<String>>>> {
        self.with_table(id, warehouse::profile)
    }

    /// Everything the gremlin can do to a raw table.
    pub fn attacks(&self, id: &str) -> Result<Vec<Attack>> {
        let project = self.project();
        let node = project.node(id).context("That machine isn't in the project")?;
        if !matches!(node.kind, Kind::Source | Kind::Seed) {
            bail!("The gremlin only breaks raw data. {} is made from it.", node.name);
        }
        if let Some(why) = &node.error {
            bail!(why.clone());
        }
        let columns = self.with_table(id, warehouse::columns);
        let columns = if node.kind == Kind::Seed {
            columns.map_err(|_| anyhow!("Run the factory first. The gremlin only breaks a copy of something that works."))?
        } else {
            columns?
        };
        Ok(attack::attacks(&columns))
    }

    pub fn plan_raid(&self, request: &RaidRequest) -> Result<Raid> {
        self.plan_raid_in(self.shifts.start(false)?, request, None)
    }

    pub fn plan_raid_in(&self, shift: Arc<Shift>, request: &RaidRequest, until: Option<Instant>) -> Result<Raid> {
        let mut attacks = self.attacks(&request.node)?;
        if let Some(unknown) = request.attacks.iter().find(|id| !attacks.iter().any(|a| a.id == **id)) {
            bail!("There is no attack called '{unknown}' on this table");
        }
        attacks.retain(|a| request.attacks.is_empty() || request.attacks.contains(&a.id));

        let project = self.project();
        let node = project.node(&request.node).context("That machine isn't in the project")?;
        let after = project.after(&node.id);
        if after.is_empty() {
            bail!("Nothing uses {}, so breaking it changes nothing.", node.name);
        }
        let before = lock(&self.states).clone();
        // The trial reads these the way they are now. Sources always come straight from the database.
        let outside = attack::inputs(&project, &node.id);
        for input in outside.into_iter().chain([node]).filter(|n| n.kind != Kind::Source) {
            if before.get(&input.id).is_some_and(|state| state.status == Status::Changed) {
                bail!("{} has changed since it was built. Run the factory first, so the gremlin works with the new version.", input.name);
            }
        }
        let base = node.relation.clone().context("There is no table here")?;
        let swap = Swap { target: node.id.clone(), after: after.iter().map(|i| project.nodes[*i].id.clone()).collect() };
        let trial = Project::load_trial(&self.site, swap)?;
        let same = |(a, b): (&Node, &Node)| a.id == b.id && a.raw == b.raw && a.checks.len() == b.checks.len();
        if trial.nodes.len() != project.nodes.len() || !trial.nodes.iter().zip(&project.nodes).all(same) {
            bail!("The project changed just now. Try again.");
        }
        let target = project.nodes.iter().position(|n| n.id == node.id).context("That machine isn't in the project")?;
        let mut nodes = vec![target];
        nodes.extend(after);
        nodes.sort_unstable();
        let plan = Plan { project: Arc::new(trial), nodes, full_refresh: true, before, shift, trial: true };
        let number = self.raids.fetch_add(1, Ordering::Relaxed);
        Ok(Raid { plan, target, base, attacks, basis: attack::basis(&project, &node.id), number, until })
    }

    /// Carries out every attack of a raid. The factory itself isn't touched.
    pub fn execute_raid(&self, raid: Raid) -> Result<RunState> {
        let started = Instant::now();
        let target = &raid.plan.project.nodes[raid.target].id;
        // Two runs on good data come first, and one may follow at the end.
        let total = raid.attacks.len() + 2;
        *lock(&self.run) = RunState { running: true, total, raid: Some(target.clone()), ..RunState::default() };
        {
            let mut trials = lock(&self.trials);
            let trials = trials.entry(target.clone()).or_default();
            trials.found.retain(|(report, _)| !raid.attacks.iter().any(|a| a.id == report.attack.id));
        }
        self.publish(self.snapshot());
        let result = guarded(|| self.attack_all(&raid));
        let run = self.finish(raid.plan.shift, started);
        // Whatever an interrupted query says isn't news.
        if run.stopped { Ok(run) } else { result.map(|()| run) }
    }

    fn attack_all(&self, raid: &Raid) -> Result<()> {
        let (plan, project) = (&raid.plan, &raid.plan.project);
        let target = &project.nodes[raid.target];
        let copy = &target.relation.as_ref().context("There is no table here")?.sql;
        let work = units(project, plan);
        let _lease = self.warehouse.lease(&project.profile.databases);
        let arena = self.warehouse.arena(&self.folder)?;
        let mut conns = self.workers(&plan.shift)?;
        let notebook = format!("CREATE SCHEMA IF NOT EXISTS {TRIAL}.{NOTEBOOK}");
        let play = |conns: &mut [Connection], sql: &str, restless: &Restless| -> Result<Option<Round>> {
            create_schemas(&conns[0], plan)?;
            conns[0].execute_batch(&format!("{notebook}; CREATE OR REPLACE VIEW {copy} AS {sql}"))?;
            let round = self.play(conns, &work, raid, restless);
            Ok((!plan.shift.cancelled()).then_some(round))
        };
        let good = |base: &str| format!("SELECT * FROM {base}");

        // A view can give other rows every time it's read. Then everyone gets to work with the same copy.
        let kept = |database: &str| Relation::table(database, NOTEBOOK, &format!("{} as it was", target.name)).sql;
        let is_table = warehouse::table_type(&conns[0], &raid.base)?.as_deref() == Some("BASE TABLE");
        let (first_base, base) = if is_table { (raid.base.sql.clone(), raid.base.sql.clone()) } else { (kept(TRIAL), kept(CONTROL)) };
        if !is_table {
            conns[0].execute_batch(&format!("{notebook}; CREATE TABLE {first_base} AS {}", good(&raid.base.sql)))?;
        }

        let Some(first) = play(&mut conns, &good(&first_base), &Restless::default())? else { return Ok(()) };
        self.step_done();
        let after: Vec<usize> = plan.nodes.iter().copied().filter(|i| *i != raid.target).collect();
        let machines = after.iter().filter(|i| project.nodes[**i].kind != Kind::Exposure).count();
        if machines > 0 && first.broken(project, &after).len() == machines {
            bail!("Nothing after {} works yet, so there's nothing to break. Run the factory and fix it first.", target.name);
        }
        arena.keep_as_control()?;
        let Some(mut control) = play(&mut conns, &good(&base), &Restless::default())? else { return Ok(()) };
        let mut restless = Restless::default();
        let moving = restless.learn(&first, &control);
        restless.settle();
        // Both runs are still there. Now that it's clear what changes by itself, look again without that,
        // also at whether the rest of the rows stays the same.
        let mut again = Round::default();
        for node in project.nodes.iter().filter(|n| moving.contains(&n.id)) {
            // A view has no rows of its own, so the first version of it is gone.
            if let (Kind::Table | Kind::Incremental, Some(relation)) = (node.kind, &node.relation) {
                let look = Look { digest: fingerprint(&conns[0], node, &good_version(relation), &restless), ..Look::default() };
                again.looks.insert(node.id.clone(), look);
            }
            control.looks.entry(node.id.clone()).or_default().digest = read(&conns[0], node, &restless);
        }
        restless.learn(&again, &control);
        control.also(first);
        self.step_done();
        let notes = |control: &Round, restless: &Restless, left: usize| {
            let (broken, red) = (control.broken(project, &after), control.always_red(project));
            let grows = |i: &&usize| project.nodes[**i].kind == Kind::Incremental;
            let names: Vec<&str> = after.iter().filter(grows).map(|i| project.nodes[*i].name.as_str()).collect();
            let from_scratch = (!names.is_empty()).then(|| {
                format!(
                    "The gremlin builds incremental tables from scratch every time. In real life {} keeps the rows it already has, so an attack can do less there, or stay longer.",
                    names.join(", ")
                )
            });
            let left_out = (!broken.is_empty())
                .then(|| format!("Left out, because it doesn't work without the gremlin either: {}.", broken.join(", ")));
            let red = (!red.is_empty())
                .then(|| format!("Already failing on the good data, so these can't notice anything new: {}.", red.join(", ")));
            let late = (left > 0).then(|| format!("There was no time for {left} more attacks."));
            from_scratch.into_iter().chain(left_out).chain(red).chain(restless.notes(project)).chain(late).collect::<Vec<_>>()
        };
        let judge = |control: &Round, restless: &Restless, round: &Round| {
            let verdict = attack::judge(project, &target.id, control, restless, round);
            // Everything is checked before a release goes out, so one red light is enough to keep it in.
            let caught = self.production.is_some() && verdict.alarms.iter().any(|alarm| alarm.stops);
            if caught { Verdict { outcome: Outcome::Caught, ..verdict } } else { verdict }
        };
        let (mut rounds, mut left) = (Vec::new(), 0);
        for (index, attack) in raid.attacks.iter().enumerate() {
            if raid.until.is_some_and(|until| Instant::now() > until) {
                left = raid.attacks.len() - index;
                lock(&self.trials).entry(target.id.clone()).or_default().notes = notes(&control, &restless, left);
                break;
            }
            let damage = attack.plan(&conns[0], &base)?;
            let round = match &damage.sql {
                Some(sql) => play(&mut conns, sql, &restless)?,
                None => None,
            };
            if plan.shift.cancelled() {
                return Ok(());
            }
            let verdict = match &round {
                Some(round) => judge(&control, &restless, round),
                None => Verdict { outcome: Outcome::Harmless, alarms: Vec::new(), nodes: BTreeMap::new(), reached: Vec::new() },
            };
            let report = Report {
                node: target.id.clone(),
                attack: attack.clone(),
                broken: damage.broken,
                total: damage.total,
                verdict,
                outdated: false,
                raid: raid.number,
                basis: raid.basis.clone(),
            };
            let details = attack::details(&conns[0], project, target, &base, &report, &damage, &restless);
            if plan.shift.cancelled() {
                return Ok(());
            }
            self.report(report, details, notes(&control, &restless, 0));
            rounds.extend(round.map(|round| (attack, round)));
            self.step_done();
        }

        // Something that only changes once a minute may have stayed the same at first. Before anyone
        // gets the blame for it, look at the good data once more.
        let suspects = |r: &Report| r.raid == raid.number && r.verdict.outcome != Outcome::Harmless;
        if !lock(&self.trials)[&target.id].found.iter().any(|(r, _)| suspects(r)) {
            return Ok(());
        }
        let Some(last) = play(&mut conns, &good(&base), &restless)? else { return Ok(()) };
        let surprises = restless.learn(&control, &last);
        if control.also(last) || !surprises.is_empty() {
            let mut trials = lock(&self.trials);
            let trials = trials.entry(target.id.clone()).or_default();
            trials.notes = notes(&control, &restless, left);
            for (attack, round) in rounds {
                if let Some((report, details)) = trials.found.iter_mut().find(|(r, _)| r.attack.id == attack.id) {
                    let verdict = judge(&control, &restless, &round);
                    details.revise(&report.verdict, &verdict, &surprises);
                    report.verdict = verdict;
                }
            }
        }
        Ok(())
    }

    /// Keeps a report and tells everyone about it.
    fn report(&self, report: Report, details: Details, notes: Vec<String>) {
        let mut trials = lock(&self.trials);
        let trials = trials.entry(report.node.clone()).or_default();
        let event = json!({"type": "attack", "report": report, "notes": notes});
        trials.notes = notes;
        trials.found.retain(|(old, _)| old.attack.id != report.attack.id);
        trials.found.push((report, details));
        self.publish(event);
    }

    pub fn reports(&self, id: &str) -> (Vec<Report>, Vec<String>) {
        let trials = lock(&self.trials);
        trials.get(id).map(|t| (t.found.iter().map(|(r, _)| r.clone()).collect(), t.notes.clone())).unwrap_or_default()
    }

    /// The evidence for one report.
    pub fn details(&self, id: &str, attack: &str) -> Result<Details> {
        let trials = lock(&self.trials);
        let found = trials.get(id).and_then(|t| t.found.iter().find(|(r, _)| r.attack.id == attack));
        found.map(|(_, details)| details.clone()).context("The gremlin hasn't tried that yet")
    }

    /// Runs everything after the raw table once, in the trial.
    fn play(&self, conns: &mut [Connection], (units, needs): &(Vec<Unit>, Vec<Vec<usize>>), raid: &Raid, restless: &Restless) -> Round {
        let (project, round) = (&raid.plan.project, Mutex::new(Round::default()));
        schedule(conns, units, needs, &raid.plan.shift.cancel, |conn, unit, blocked| match unit {
            Unit::Node(n) if project.nodes[n].kind == Kind::Exposure => blocked,
            Unit::Node(n) => {
                let node = &project.nodes[n];
                let built = match (&blocked, &node.error) {
                    (Some(_), _) => None,
                    (None, Some(why)) => Some(Err(anyhow!(why.clone()))),
                    (None, None) if n == raid.target => Some(Ok(0)),
                    (None, None) => Some(guarded(|| warehouse::build(conn, node, true))),
                };
                let (look, bad) = match built {
                    Some(Ok(_)) => (Look { built: true, digest: read(conn, node, restless), ..Look::default() }, None),
                    Some(Err(why)) => {
                        let alarm =
                            Alarm { node: node.id.clone(), check: None, stops: true, failures: None, message: Some(why.to_string()) };
                        lock(&round).alarms.push(alarm);
                        (leave(conn, node, restless), Some(node.name.clone()))
                    }
                    None => (leave(conn, node, restless), blocked),
                };
                lock(&round).looks.insert(node.id.clone(), look);
                bad
            }
            Unit::Check(n, c) => {
                if blocked.is_some() {
                    return blocked;
                }
                let (node, check) = (&project.nodes[n], &project.nodes[n].checks[c]);
                let result = match &check.sql {
                    Ok(sql) => guarded(|| warehouse::failures(conn, sql)).map_err(|e| e.to_string()),
                    Err(why) => Err(why.clone()),
                };
                let stops = stops(check, &result);
                let (failures, message) = match result {
                    Ok(0) => return None,
                    Ok(n) => (Some(n), None),
                    Err(why) => (None, Some(why)),
                };
                lock(&round).alarms.push(Alarm { node: node.id.clone(), check: Some(check.id.clone()), stops, failures, message });
                stops.then(|| node.name.clone())
            }
        });
        round.into_inner().unwrap_or_else(|e| e.into_inner())
    }

    /// The rows that made a check fail.
    pub fn failing_rows(&self, node: &str, check: &str, limit: usize) -> Result<Rows> {
        let project = self.project();
        let node = project.node(node).context("That machine isn't in the project")?;
        let check = node.checks.iter().find(|c| c.id == check).context("That check isn't in the project")?;
        let sql = check.sql.as_ref().map_err(|e| anyhow!(e.clone()))?;
        let _lease = self.warehouse.glance(&project.profile.databases)?;
        warehouse::look(&self.connect()?, &format!("({sql}\n)"), limit)
    }

    fn with_table<T>(&self, id: &str, work: impl FnOnce(&Connection, &str) -> Result<T>) -> Result<T> {
        let project = self.project();
        let node = project.node(id).context("That machine isn't in the project")?;
        let from = match (node.kind, &node.relation) {
            (Kind::Exposure, _) | (_, None) => bail!("There is no table here"),
            (Kind::Ephemeral, _) => format!("({}\n)", node.compiled),
            (_, Some(relation)) => relation.sql.clone(),
        };
        let lease = self.warehouse.glance(&project.profile.databases)?;
        if let Some(why) = node.relation.as_ref().and_then(|r| lease.errors.get(&r.database)) {
            bail!(why.clone());
        }
        work(&self.connect()?, &from)
    }
}

/// As in dbt, a check that breaks stops what follows, even if it would only warn. A check that only
/// Gremlin can't do says nothing about the project, so it doesn't.
fn stops(check: &Check, result: &Result<u64, String>) -> bool {
    match result {
        Ok(n) => *n > 0 && check.blocking,
        Err(_) => !check.unsupported(),
    }
}

/// Does every unit once whatever it needs is done, several at the same time. `work` returns the name
/// to blame when whatever depends on this unit can't go on.
fn schedule(
    conns: &mut [Connection],
    units: &[Unit],
    needs: &[Vec<usize>],
    cancel: &AtomicBool,
    work: impl Fn(&Connection, Unit, Option<String>) -> Option<String> + Sync,
) {
    let mut users = vec![Vec::new(); units.len()];
    for (unit, needs) in needs.iter().enumerate() {
        for need in needs {
            users[*need].push(unit);
        }
    }
    let board = Mutex::new(Board {
        ready: (0..units.len()).filter(|u| needs[*u].is_empty()).collect(),
        waiting: needs.iter().map(Vec::len).collect(),
        blocked: vec![None; units.len()],
        left: units.len(),
    });
    let changed = Condvar::new();

    thread::scope(|scope| {
        for conn in conns {
            let (board, changed, users, work) = (&board, &changed, &users, &work);
            scope.spawn(move || {
                loop {
                    let (unit, blocked) = {
                        let mut b = lock(board);
                        loop {
                            if b.left == 0 || cancel.load(Ordering::SeqCst) {
                                changed.notify_all();
                                return;
                            }
                            if let Some(unit) = b.ready.pop_front() {
                                break (unit, b.blocked[unit].clone());
                            }
                            b = changed.wait(b).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let bad = work(conn, units[unit], blocked);
                    let mut b = lock(board);
                    b.left -= 1;
                    for user in &users[unit] {
                        if let Some(name) = &bad {
                            b.blocked[*user].get_or_insert(name.clone());
                        }
                        b.waiting[*user] -= 1;
                        if b.waiting[*user] == 0 {
                            b.ready.push_back(*user);
                        }
                    }
                    drop(b);
                    changed.notify_all();
                }
            });
        }
    });
}

/// A bug while building one machine must not leave the others waiting for it forever.
pub fn guarded<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| Err(anyhow!("Gremlin hit a bug here. The terminal has the details.")))
}

/// Keeps the results that still hold after the project changed on disk.
fn carry_over(project: &Project, mut old: BTreeMap<String, NodeState>) -> BTreeMap<String, NodeState> {
    let keep = |node: &Node, mut state: NodeState| {
        let retried = state.tried == node.fingerprint;
        if state.status == Status::Built && state.fingerprint != node.fingerprint {
            state.status = Status::Changed;
        } else if matches!(state.status, Status::Changed) && state.fingerprint == node.fingerprint {
            state.status = Status::Built;
        } else if matches!(state.status, Status::Error | Status::Skipped) && !retried {
            // It was edited since it failed. A table from an earlier run may still be there.
            state.message = None;
            state.status = if state.fingerprint.is_empty() { Status::New } else { Status::Changed };
        }
        state.checks = node
            .checks
            .iter()
            .map(|c| {
                let result = state.checks.remove(&c.id).filter(|s| s.fingerprint == c.fingerprint());
                (c.id.clone(), result.unwrap_or_default())
            })
            .collect();
        state
    };
    project.nodes.iter().map(|n| (n.id.clone(), keep(n, old.remove(&n.id).unwrap_or_default()))).collect()
}

fn select(project: &Project, states: &BTreeMap<String, NodeState>, request: &RunRequest) -> Result<Vec<usize>> {
    let Some(wanted) = &request.node else { return Ok((0..project.nodes.len()).collect()) };
    let index: HashMap<&str, usize> = project.nodes.iter().enumerate().map(|(i, n)| (n.id.as_str(), i)).collect();
    let start = *index.get(wanted.as_str()).context("That machine isn't in the project")?;
    let mut chosen = BTreeSet::from([start]);
    if request.downstream {
        // Nodes are sorted, so one pass finds every descendant.
        for (i, node) in project.nodes.iter().enumerate() {
            if node.parents.iter().any(|p| chosen.contains(&index[p.as_str()])) {
                chosen.insert(i);
            }
        }
    }
    // A machine with a red light, or one that was never checked, isn't good enough to build on.
    // Building it again checks it again.
    let usable = |index: usize| {
        let node = &project.nodes[index];
        let Some(state) = states.get(&node.id) else { return false };
        let fine = |result: &CheckState| !result.stops && !matches!(result.status, CheckStatus::Waiting | CheckStatus::Running);
        state.status == Status::Built && node.checks.iter().all(|c| state.checks.get(&c.id).is_some_and(fine))
    };
    let parents = |i: usize| project.nodes[i].parents.iter().map(|p| index[p.as_str()]);
    let mut above = BTreeSet::new();
    for i in (0..project.nodes.len()).rev() {
        if chosen.contains(&i) || above.contains(&i) {
            above.extend(parents(i));
        }
    }
    // From the top down, because whatever stands on something that's rebuilt is out of date too.
    for i in above {
        if !usable(i) || parents(i).any(|p| chosen.contains(&p)) {
            chosen.insert(i);
        }
    }
    Ok(chosen.into_iter().collect())
}

/// Splits a plan into nodes and checks. As in "dbt build", a node waits for the checks on what it
/// reads from, so bad data stops before it spreads.
fn units(project: &Project, plan: &Plan) -> (Vec<Unit>, Vec<Vec<usize>>) {
    let chosen: HashSet<&str> = plan.nodes.iter().map(|i| project.nodes[*i].id.as_str()).collect();
    let mut units: Vec<Unit> = Vec::new();
    let mut unit_of: HashMap<&str, usize> = HashMap::new();
    for index in &plan.nodes {
        unit_of.insert(&project.nodes[*index].id, units.len());
        units.push(Unit::Node(*index));
    }
    let mut needs: Vec<Vec<usize>> = Vec::new();
    for index in &plan.nodes {
        needs.push(project.nodes[*index].parents.iter().filter_map(|p| unit_of.get(p.as_str()).copied()).collect());
    }

    let mut ancestors: HashMap<&str, HashSet<&str>> = HashMap::new();
    for node in &project.nodes {
        let mut all = HashSet::new();
        for parent in &node.parents {
            all.insert(parent.as_str());
            all.extend(&ancestors[parent.as_str()]);
        }
        ancestors.insert(&node.id, all);
    }

    for (index, node) in project.nodes.iter().enumerate() {
        // A check belongs to one node, but can also read what another one made. In a trial, only what
        // follows the raw table is built, and every check that reads any of it counts.
        let wanted =
            |check: &Check| chosen.contains(node.id.as_str()) || (plan.trial && check.needs.iter().any(|n| chosen.contains(n.as_str())));
        for (c, check) in node.checks.iter().enumerate().filter(|(_, check)| wanted(check)) {
            // A trial finds out by itself: a check that can't run doesn't run on the good data either.
            let built = |id: &String| plan.before.get(id).is_some_and(|s| s.status == Status::Built);
            let ready = |id: &String| plan.trial || chosen.contains(id.as_str()) || built(id);
            if !check.needs.iter().all(ready) {
                continue;
            }
            let unit = units.len();
            units.push(Unit::Check(index, c));
            needs.push(check.needs.iter().filter_map(|n| unit_of.get(n.as_str()).copied()).collect());
            for other in &plan.nodes {
                let id = project.nodes[*other].id.as_str();
                if check.needs.iter().all(|n| ancestors[id].contains(n.as_str())) {
                    needs[unit_of[id]].push(unit);
                }
            }
        }
    }
    (units, needs)
}

/// What's in a node right now, if it can be read.
fn read(conn: &Connection, node: &Node, restless: &Restless) -> Option<attack::Digest> {
    let from = match node.kind {
        Kind::Ephemeral => format!("({}\n)", node.compiled),
        _ => node.relation.as_ref()?.sql.clone(),
    };
    fingerprint(conn, node, &from, restless)
}

fn fingerprint(conn: &Connection, node: &Node, from: &str, restless: &Restless) -> Option<attack::Digest> {
    guarded(|| attack::digest(conn, from, &restless.columns(&node.id))).ok()
}

/// Where the first run on the good data left this table.
fn good_version(relation: &Relation) -> String {
    Relation::table(CONTROL, &relation.schema, &relation.name).sql
}

/// A node that isn't rebuilt keeps its last good version. For a table, that's the good data. A view
/// has no data of its own, so it shows whatever is in the tables it reads. DuckDB looks up a view's
/// columns every time it's read, so making the same view again gives what the old one would.
fn leave(conn: &Connection, node: &Node, restless: &Restless) -> Look {
    let Some(relation) = &node.relation else { return Look::default() };
    match node.kind {
        Kind::View => {
            let same = guarded(|| warehouse::build(conn, node, true));
            Look { digest: same.ok().and_then(|_| read(conn, node, restless)), ..Look::default() }
        }
        Kind::Ephemeral => Look { digest: read(conn, node, restless), ..Look::default() },
        _ => {
            let good = good_version(relation);
            // Without a good version, nothing after it works either, so nobody will look for it.
            let _ = guarded(|| {
                warehouse::replace(conn, relation, "VIEW", &format!("CREATE OR REPLACE VIEW {} AS SELECT * FROM {good}", relation.sql))
            });
            Look { held: true, ..Look::default() }
        }
    }
}

fn create_schemas(conn: &Connection, plan: &Plan) -> Result<()> {
    let schemas: BTreeSet<_> = plan
        .nodes
        .iter()
        .map(|i| &plan.project.nodes[*i])
        .filter(|n| !matches!(n.kind, Kind::Source | Kind::Ephemeral | Kind::Exposure))
        .filter_map(|n| n.relation.as_ref())
        .map(|r| format!("{}.{}", crate::jinja::quote_ident(&r.database), crate::jinja::quote_ident(&r.schema)))
        .collect();
    for schema in schemas {
        conn.execute_batch(&format!("CREATE SCHEMA IF NOT EXISTS {schema}"))?;
    }
    Ok(())
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}
