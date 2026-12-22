//! Runs a project and keeps track of the state of every machine.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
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
    project::{Kind, Node, Project},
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

struct Job {
    cancel: Arc<AtomicBool>,
    handles: Vec<Arc<InterruptHandle>>,
}

pub struct Plan {
    project: Arc<Project>,
    nodes: Vec<usize>,
    full_refresh: bool,
    before: BTreeMap<String, NodeState>,
    cancel: Arc<AtomicBool>,
}

impl Plan {
    /// The ids of everything this run builds.
    pub fn ids(&self) -> HashSet<String> {
        self.nodes.iter().map(|i| self.project.nodes[*i].id.clone()).collect()
    }
}

pub struct Engine {
    pub root: PathBuf,
    warehouse: Warehouse,
    project: RwLock<Arc<Project>>,
    states: Mutex<BTreeMap<String, NodeState>>,
    run: Mutex<RunState>,
    job: Mutex<Option<Job>>,
    events: broadcast::Sender<Arc<str>>,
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
        let project = Arc::new(Project::load(&root)?);
        let warehouse = Warehouse::open(&root)?;
        let saved = warehouse.load_state().and_then(|json| serde_json::from_str(&json).ok()).unwrap_or_default();
        let states = carry_over(&project, saved);
        Ok(Self {
            root,
            warehouse,
            project: RwLock::new(project),
            states: Mutex::new(states),
            run: Mutex::default(),
            job: Mutex::default(),
            events: broadcast::channel(4096).0,
        })
    }

    pub fn project(&self) -> Arc<Project> {
        self.project.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<str>> {
        self.events.subscribe()
    }

    pub fn publish(&self, event: serde_json::Value) {
        let _ = self.events.send(event.to_string().into());
    }

    pub fn snapshot(&self) -> serde_json::Value {
        let project = self.project();
        json!({"type": "snapshot", "project": *project, "states": *lock(&self.states), "run": *lock(&self.run)})
    }

    /// Picks up edits made on disk. Does nothing while a run is using the old version.
    pub fn reload(&self) -> Result<bool> {
        let job = lock(&self.job);
        if job.is_some() {
            return Ok(false);
        }
        let project = Arc::new(Project::load(&self.root)?);
        let mut states = lock(&self.states);
        *states = carry_over(&project, std::mem::take(&mut states));
        *self.project.write().unwrap_or_else(|e| e.into_inner()) = project;
        drop(states);
        drop(job);
        self.publish(self.snapshot());
        Ok(true)
    }

    pub fn plan(&self, request: &RunRequest) -> Result<Plan> {
        let mut job = lock(&self.job);
        if job.is_some() {
            bail!("The factory is already running");
        }
        let project = self.project();
        let states = lock(&self.states).clone();
        let nodes = select(&project, &states, request)?;
        let cancel = Arc::new(AtomicBool::new(false));
        *job = Some(Job { cancel: cancel.clone(), handles: Vec::new() });
        Ok(Plan { project, nodes, full_refresh: request.full_refresh, before: states, cancel })
    }

    /// Stops the run and returns once it has really stopped.
    pub fn stop(&self) {
        let Some(run) = lock(&self.job).as_ref().map(|j| j.cancel.clone()) else { return };
        loop {
            {
                let job = lock(&self.job);
                // A run that started in the meantime is none of our business.
                let Some(job) = job.as_ref().filter(|j| Arc::ptr_eq(&j.cancel, &run)) else { return };
                job.cancel.store(true, Ordering::SeqCst);
                // Repeated, because a query that is only just starting misses an interrupt.
                job.handles.iter().for_each(|h| h.interrupt());
            }
            thread::sleep(Duration::from_millis(30));
        }
    }

    /// Runs the plan and returns when it's finished.
    pub fn execute(&self, plan: Plan) -> Result<RunState> {
        let started = Instant::now();
        let result = self.execute_units(&plan);
        let stopped = plan.cancel.load(Ordering::SeqCst);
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
            json.map_err(Into::into).and_then(|json| self.warehouse.save_state(&json))
        };
        let run = {
            let mut run = lock(&self.run);
            run.running = false;
            run.stopped = stopped;
            run.ms = started.elapsed().as_millis() as u64;
            run.clone()
        };
        *lock(&self.job) = None;
        self.publish(self.snapshot());
        // Only now, so a failed save can't leave the factory stuck in "running".
        result.and(saved).map(|()| run)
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

        let lease = self.warehouse.lease(&project.databases);
        let conns = (0..WORKERS).map(|_| self.warehouse.connect()).collect::<Result<Vec<_>>>()?;
        create_schemas(&conns[0], plan)?;
        if let Some(job) = lock(&self.job).as_mut() {
            job.handles = conns.iter().map(Connection::interrupt_handle).collect();
        }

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
                let (board, changed, users, units, lease) = (&board, &changed, &users, &units, &lease);
                scope.spawn(move || {
                    loop {
                        let (unit, blocked) = {
                            let mut b = lock(board);
                            loop {
                                if b.left == 0 || plan.cancel.load(Ordering::SeqCst) {
                                    changed.notify_all();
                                    return;
                                }
                                if let Some(unit) = b.ready.pop_front() {
                                    break (unit, b.blocked[unit].clone());
                                }
                                b = changed.wait(b).unwrap_or_else(|e| e.into_inner());
                            }
                        };
                        let bad = match units[unit] {
                            Unit::Node(n) => self.run_node(&conn, &project.nodes[n], plan, blocked, &lease.errors),
                            Unit::Check(n, c) => self.run_check(&conn, &project.nodes[n], c, plan, blocked),
                        };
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
                        let run = {
                            let mut run = lock(&self.run);
                            run.done += 1;
                            run.clone()
                        };
                        self.publish(json!({"type": "run", "run": run}));
                    }
                });
            }
        });
        Ok(())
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
            (None, None) => guarded(|| warehouse::build(conn, node, plan.full_refresh)).map(Some),
        };
        if plan.cancel.load(Ordering::SeqCst) && result.is_err() {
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
                    s.message = Some(why.to_string());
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
        if plan.cancel.load(Ordering::SeqCst) && result.is_err() {
            return None;
        }
        // As in dbt, a check that breaks stops what follows, even if it would only warn. A check that
        // only Gremlin can't do says nothing about the project, so it doesn't.
        let stops = match result {
            Ok(n) => n > 0 && check.blocking,
            Err(_) => !check.unsupported(),
        };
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

    /// The rows that made a check fail.
    pub fn failing_rows(&self, node: &str, check: &str, limit: usize) -> Result<Rows> {
        let project = self.project();
        let node = project.node(node).context("That machine isn't in the project")?;
        let check = node.checks.iter().find(|c| c.id == check).context("That check isn't in the project")?;
        let sql = check.sql.as_ref().map_err(|e| anyhow!(e.clone()))?;
        let _lease = self.warehouse.lease(&project.databases);
        warehouse::look(&self.warehouse.connect()?, &format!("({sql}\n)"), limit)
    }

    fn with_table<T>(&self, id: &str, work: impl FnOnce(&Connection, &str) -> Result<T>) -> Result<T> {
        let project = self.project();
        let node = project.node(id).context("That machine isn't in the project")?;
        let from = match (node.kind, &node.relation) {
            (Kind::Exposure, _) | (_, None) => bail!("There is no table here"),
            (Kind::Ephemeral, _) => format!("({}\n)", node.compiled),
            (_, Some(relation)) => relation.sql.clone(),
        };
        let lease = self.warehouse.lease(&project.databases);
        if let Some(why) = node.relation.as_ref().and_then(|r| lease.errors.get(&r.database)) {
            bail!(why.clone());
        }
        work(&self.warehouse.connect()?, &from)
    }
}

/// A bug while building one machine must not leave the others waiting for it forever.
fn guarded<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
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

    for index in &plan.nodes {
        for (c, check) in project.nodes[*index].checks.iter().enumerate() {
            let ready = |id: &String| chosen.contains(id.as_str()) || plan.before.get(id).is_some_and(|s| s.status == Status::Built);
            if !check.needs.iter().all(ready) {
                continue;
            }
            let unit = units.len();
            units.push(Unit::Check(*index, c));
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
