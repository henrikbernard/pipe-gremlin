//! Runs a project and keeps track of the state of every machine.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    fs,
    ops::Deref,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::Instant,
};

use anyhow::{Context, Result, anyhow, bail};
use duckdb::Connection;
use tokio::sync::broadcast;

use crate::{
    attack::{self, Alarm, Attack, Look, Outcome, Report, Restless, Round, Verdict},
    floor::{
        CheckState, CheckStatus, Code, Events, Factory, Floor, Job, NodeState, Purpose, RaidRequest, RunRequest, RunState, Shift, Shifts,
        Status, guarded, now,
    },
    jinja::Relation,
    production,
    project::{CONTROL, Check, Kind, NOTEBOOK, Node, Project, RELEASE, Site, Swap, TRIAL, WORKSHOP},
    release::{freeze, unchanged, with_room},
    trail::{self, Trail},
    warehouse::{self, Lease, Rows, Warehouse, lock},
};

const WORKERS: usize = 4;
/// The folder with the files of the last run, so that a try can tell what changed since then.
pub(crate) const LAST_RUN: &str = "last-run";

pub struct Plan {
    project: Arc<Project>,
    nodes: Vec<usize>,
    /// The checks that count although their machine isn't built: the machine and the check.
    also: BTreeSet<(usize, usize)>,
    /// What stays the way it is, unless one of those checks holds it back.
    idle: BTreeSet<usize>,
    full_refresh: bool,
    before: BTreeMap<String, NodeState>,
    shift: Arc<Shift>,
    trial: bool,
    /// Whether this does without any checks.
    bare: bool,
}

impl Plan {
    /// The ids of everything this run builds.
    pub fn ids(&self) -> HashSet<String> {
        self.nodes.iter().map(|i| self.project.nodes[*i].id.clone()).collect()
    }

    /// The checks that have a look although their machine isn't built: the machine and the check.
    pub(crate) fn looks(&self) -> BTreeSet<(String, String)> {
        let nodes = &self.project.nodes;
        self.also.iter().map(|(n, c)| (nodes[*n].id.clone(), nodes[*n].checks[*c].id.clone())).collect()
    }

    /// The raw data that this run has a look at, also by way of something else.
    pub(crate) fn sources(&self) -> impl Iterator<Item = &Node> {
        let nodes = &self.project.nodes;
        let built = self.nodes.iter().map(|n| &nodes[*n]);
        let checks = built.clone().flat_map(|node| &node.checks).chain(self.also.iter().map(|(n, c)| &nodes[*n].checks[*c]));
        let ids: HashSet<&String> = checks.flat_map(|check| &check.needs).chain(built.map(|node| &node.id)).collect();
        let used: Vec<usize> = (0..nodes.len()).filter(|n| ids.contains(&nodes[*n].id)).collect();
        self.project.before(&used).into_iter().chain(used).map(|n| &nodes[n]).filter(|node| node.kind == Kind::Source)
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

pub struct Engine {
    floor: Floor,
    site: Site,
    warehouse: Arc<Warehouse>,
    /// The folder for throwaway databases.
    folder: PathBuf,
    /// The database that this release is for. None in the workshop.
    production: Option<String>,
    raids: AtomicU64,
    /// The results of the last run, also of what isn't in the project any more.
    last: Mutex<BTreeMap<String, NodeState>>,
}

impl Deref for Engine {
    type Target = Floor;

    fn deref(&self) -> &Floor {
        &self.floor
    }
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
        Project::expect(&root)?;
        let site = Site::workshop(&root);
        let project = Project::load(&site)?;
        let warehouse = Arc::new(Warehouse::open(&root)?);
        let saved = warehouse.load_state().and_then(|json| serde_json::from_str(&json).ok()).unwrap_or_default();
        let folder = root.join(".gremlin");
        let events = broadcast::channel(4096).0;
        Ok(Self::new(site, project, warehouse, folder, Purpose::Workshop, None, saved, Shifts::default(), events))
    }

    /// Builds and checks a version of the project next to production. Its tables go to the release
    /// database, which has to be open already.
    pub fn for_release(site: Site, warehouse: Arc<Warehouse>, folder: &Path, shifts: Shifts, events: Events) -> Result<Self> {
        let project = Project::load(&site)?;
        project.profile.place()?;
        let production = project.profile.main.clone();
        Ok(Self::new(site, project, warehouse, folder.into(), Purpose::Release, production, BTreeMap::new(), shifts, events))
    }

    /// Builds a part of a project next to the workshop, for a try. Its tables go to a database that has to be open already, and
    /// the rest comes from the last run.
    pub(crate) fn aside(
        site: Site,
        project: Project,
        warehouse: Arc<Warehouse>,
        folder: &Path,
        saved: BTreeMap<String, NodeState>,
        shifts: Shifts,
        events: Events,
    ) -> Self {
        Self::new(site, project, warehouse, folder.into(), Purpose::Try, None, saved, shifts, events)
    }

    #[allow(clippy::too_many_arguments)]
    fn new(
        site: Site,
        project: Project,
        warehouse: Arc<Warehouse>,
        folder: PathBuf,
        purpose: Purpose,
        production: Option<String>,
        saved: BTreeMap<String, NodeState>,
        shifts: Shifts,
        events: Events,
    ) -> Self {
        let last = Mutex::new(saved.clone());
        let floor = Floor::new(site.root.clone(), purpose, project, saved, shifts, events);
        Self { floor, site, warehouse, folder, production, raids: AtomicU64::default(), last }
    }

    /// Where a problem starts, as long as nothing runs in the meantime.
    fn follow(&self, name: Option<&str>) -> Result<Option<Trail>> {
        let last = self.folder.join(LAST_RUN);
        let (mut project, mut states, mut edited) = (self.project(), self.states(), false);
        // It's about what was built, and that isn't what's on disk any more when someone edited it.
        if self.purpose == Purpose::Workshop && last.is_dir() {
            edited = !unchanged(&self.site.files, &last).unwrap_or(false);
            if let Ok(built) = Project::load(&Site { files: last, ..self.site.clone() }) {
                (project, states) = (Arc::new(built), self.last_run());
            }
        }
        if states.values().all(|state| state.tried.is_empty()) {
            bail!("There's no run to look at yet. Run the factory first.");
        }
        let _lease = self.warehouse.glance(&project.profile.databases)?;
        let trail = with_room(|| trail::follow(&project, &states, &self.connect()?, name))?;
        Ok(trail.map(|trail| Trail { edited, ..trail }))
    }

    /// What a release or a try next to this workshop uses as well.
    pub fn shared(&self) -> (Arc<Warehouse>, Shifts, Events) {
        (self.warehouse.clone(), self.shifts.clone(), self.events.clone())
    }

    /// The results of the last run, also of what isn't in the project any more.
    pub(crate) fn last_run(&self) -> BTreeMap<String, NodeState> {
        lock(&self.last).clone()
    }

    pub fn plan(&self, request: &RunRequest) -> Result<Plan> {
        if request.load {
            bail!("dbt doesn't bring in raw data, so there's nothing to load here. That's only for a project with gremlin.yml.");
        }
        self.plan_in(self.shifts.start(Purpose::Workshop)?, request)
    }

    pub fn plan_in(&self, shift: Arc<Shift>, request: &RunRequest) -> Result<Plan> {
        let project = self.project();
        let states = lock(&self.states).clone();
        let nodes = select(&project, &states, request)?;
        let full_refresh = request.full_refresh;
        let (also, idle) = (BTreeSet::new(), BTreeSet::new());
        Ok(Plan { project, nodes, also, idle, full_refresh, before: states, shift, trial: false, bare: false })
    }

    /// Builds only these. Their checks count, and so does every other check that has something new to say about it, or that's in
    /// `looks`: the machine and the check.
    pub(crate) fn plan_aside(
        &self,
        shift: Arc<Shift>,
        built: &HashSet<String>,
        looks: &BTreeSet<(String, String)>,
        full_refresh: bool,
    ) -> Plan {
        let (project, before) = (self.project(), self.states());
        let (mut nodes, mut also) = (Vec::new(), BTreeSet::new());
        for (n, node) in project.nodes.iter().enumerate() {
            if built.contains(&node.id) {
                nodes.push(n);
                continue;
            }
            let is_settled = |check: &Check| settled(before.get(&node.id), check);
            let wanted = |check: &Check| !is_settled(check) || looks.contains(&(node.id.clone(), check.id.clone()));
            also.extend(node.checks.iter().enumerate().filter(|(_, check)| wanted(check)).map(|(c, _)| (n, c)));
        }
        let mut idle: BTreeSet<usize> = also.iter().flat_map(|(n, _)| project.after(&project.nodes[*n].id)).collect();
        idle.retain(|n| nodes.binary_search(n).is_err());
        Plan { project, nodes, also, idle, full_refresh, before, shift, trial: false, bare: false }
    }

    /// Opens the databases with the raw data. Someone who tries or releases something has them open already, so that both of its versions
    /// get the same. When a name leads to another file since then, this would wait for itself.
    fn raw_data(&self, project: &Project) -> Result<Lease<'_>> {
        let databases = &project.profile.databases;
        match self.purpose {
            Purpose::Workshop => Ok(self.warehouse.lease(databases)),
            Purpose::Release | Purpose::Try => {
                let moved = "One of the databases in profiles.yml leads to another file than a moment ago. Try it again.";
                self.warehouse.glance(databases).context(moved)
            }
        }
    }

    /// Only builds these, to see what changes by itself.
    pub(crate) fn plan_again(&self, shift: Arc<Shift>, built: &HashSet<String>, full_refresh: bool) -> Plan {
        let plan = self.plan_aside(shift, built, &BTreeSet::new(), full_refresh);
        Plan { also: BTreeSet::new(), idle: BTreeSet::new(), bare: true, ..plan }
    }

    /// Runs the plan and returns when it's finished.
    pub fn execute(&self, plan: Plan) -> Result<RunState> {
        let started = Instant::now();
        let is_workshop = self.purpose == Purpose::Workshop;
        let files = is_workshop.then(|| self.copy_files());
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
            lock(&self.last).clone_from(&states);
            drop(states);
            // A release or a try is only for now. Nobody goes on with it later.
            if is_workshop { json.map_err(Into::into).and_then(|json| self.warehouse.save_state(&json)) } else { Ok(()) }
        };
        if let Some(files) = files {
            self.keep_files(files);
        }
        let run = self.finish(plan.shift, started);
        // Only now, so a failed save can't leave the factory stuck in "running".
        result.and(saved).map(|()| run)
    }

    fn copy_files(&self) -> Result<PathBuf> {
        let copy = self.folder.join(format!("{LAST_RUN}.new"));
        // From a run that was cut short.
        let _ = fs::remove_dir_all(&copy);
        fs::create_dir(&copy)?;
        let done = freeze(&self.site.files, &copy);
        if done.is_err() {
            let _ = fs::remove_dir_all(&copy);
        }
        done.map(|()| copy)
    }

    /// From here on, these are the files of the last run. Without a copy there are none: those of an earlier run would say the
    /// wrong thing.
    fn keep_files(&self, copy: Result<PathBuf>) {
        let place = self.folder.join(LAST_RUN);
        let _ = fs::remove_dir_all(&place);
        if let Ok(copy) = copy {
            let _ = fs::rename(copy, place);
        }
    }

    fn execute_units(&self, plan: &Plan) -> Result<()> {
        let project = &plan.project;
        let (units, needs) = units(project, plan);
        *lock(&self.run) = RunState { running: true, total: units.len() - plan.idle.len(), ..RunState::default() };
        {
            let mut states = lock(&self.states);
            for index in &plan.nodes {
                let node = &project.nodes[*index];
                let state = states.entry(node.id.clone()).or_default();
                state.status = Status::Queued;
                state.message = None;
                state.checks = node.checks.iter().map(|c| (c.id.clone(), CheckState::default())).collect();
            }
            for (n, c) in &plan.also {
                let node = &project.nodes[*n];
                states.entry(node.id.clone()).or_default().checks.insert(node.checks[*c].id.clone(), CheckState::default());
            }
        }
        self.publish(self.snapshot());

        let lease = self.raw_data(project)?;
        let mut conns = self.workers(&plan.shift)?;
        create_schemas(&conns[0], plan)?;
        schedule(&mut conns, &units, &needs, &plan.shift, |conn, unit, blocked| {
            let bad = match unit {
                Unit::Node(n) if plan.idle.contains(&n) => {
                    return blocked.inspect(|culprit| self.hold(project, &project.nodes[n], culprit));
                }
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
        if self.is_release() {
            warehouse::stand_in(&conn, RELEASE)?;
        }
        Ok(conn)
    }

    /// In a release, an incremental table goes on from the one in production, and in a try from the one of the last run. With the
    /// same keys and other rules, so whatever would go wrong there goes wrong here.
    fn bring_history(&self, conn: &Connection, node: &Node, full_refresh: bool) -> Result<()> {
        let older = if self.purpose == Purpose::Try { Some(WORKSHOP) } else { self.production.as_deref() };
        let (Some(older), Some(relation)) = (older, &node.relation) else { return Ok(()) };
        if node.kind != Kind::Incremental || warehouse::from_scratch(node, full_refresh) {
            return Ok(());
        }
        let place = production::place(&relation.schema, &relation.name);
        match production::catalog(conn, older)?.remove(&place) {
            Some((there, shape)) if !shape.view => production::copy(conn, &shape, &there, relation),
            _ => Ok(()),
        }
    }

    /// This would have stayed the way it is, but the next run doesn't get to it any more.
    fn hold(&self, project: &Project, node: &Node, culprit: &str) {
        self.wait_for(node, culprit);
        for other in &project.nodes {
            let checks: Vec<&Check> = other.checks.iter().filter(|check| check.needs.contains(&node.id)).collect();
            if !checks.is_empty() {
                self.update(&other.id, |s| s.checks.extend(checks.iter().map(|check| (check.id.clone(), CheckState::default()))));
            }
        }
    }

    fn wait_for(&self, node: &Node, culprit: &str) {
        self.update(&node.id, |s| {
            s.status = Status::Skipped;
            s.tried = node.fingerprint.clone();
            s.message = Some(format!("Waiting for {culprit}"));
        });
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
            self.wait_for(node, &culprit);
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

    pub fn plan_raid(&self, request: &RaidRequest) -> Result<Raid> {
        self.plan_raid_in(self.shifts.start(Purpose::Workshop)?, request, None)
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
        let built = after.iter().map(|i| project.nodes[*i].id.clone()).collect();
        let swap = Swap { to: TRIAL, target: Some(node.id.clone()), built };
        let trial = Project::load_trial(&self.site, swap)?;
        let same = |(a, b): (&Node, &Node)| a.id == b.id && a.raw == b.raw && a.checks.len() == b.checks.len();
        if trial.nodes.len() != project.nodes.len() || !trial.nodes.iter().zip(&project.nodes).all(same) {
            bail!("The project changed just now. Try again.");
        }
        let target = project.nodes.iter().position(|n| n.id == node.id).context("That machine isn't in the project")?;
        let mut nodes = vec![target];
        nodes.extend(after);
        nodes.sort_unstable();
        let project_there = Arc::new(trial);
        let (also, idle) = (BTreeSet::new(), BTreeSet::new());
        let plan = Plan { project: project_there, nodes, also, idle, full_refresh: true, before, shift, trial: true, bare: false };
        let number = self.raids.fetch_add(1, Ordering::Relaxed);
        Ok(Raid { plan, target, base, attacks, basis: attack::basis(&project, &node.id), number, until })
    }

    /// Carries out every attack of a raid. The factory itself isn't touched.
    pub fn execute_raid(&self, raid: Raid) -> Result<RunState> {
        let started = Instant::now();
        let target = &raid.plan.project.nodes[raid.target].id;
        // Two runs on good data come first, and one may follow at the end.
        let total = raid.attacks.len() + 2;
        *lock(&self.run) = RunState { running: true, total, raid: Some(target.clone()), raid_number: raid.number, ..RunState::default() };
        lock(&self.trials).entry(target.clone()).or_default();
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
        let _lease = self.raw_data(project)?;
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
        let something_works = |round: &Round| -> Result<()> {
            if machines > 0 && round.broken(project, &after).len() == machines {
                bail!("Nothing after {} works yet, so there's nothing to break. Run the factory and fix it first.", target.name);
            }
            Ok(())
        };
        something_works(&first)?;
        arena.keep_as_control()?;
        let Some(mut control) = play(&mut conns, &good(&base), &Restless::default())? else { return Ok(()) };
        // Otherwise it would look as if nothing after that ever works.
        if let Some(alarm) = control.bad_luck(&first).or(first.bad_luck(&control)) {
            bail!(
                "Something goes wrong now and then, also without the gremlin, so nobody can tell what an attack does.{}",
                attack::reason(project, alarm)
            );
        }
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
        something_works(&control)?;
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
            let late = (left > 0).then(|| format!("There was no time for {left} more attack{}.", if left == 1 { "" } else { "s" }));
            from_scratch.into_iter().chain(left_out).chain(red).chain(restless.notes(project, "an attack")).chain(late).collect::<Vec<_>>()
        };
        let judge = |control: &Round, restless: &Restless, round: &Round| {
            let verdict = attack::judge(project, &target.id, control, restless, round);
            // Everything is checked before a release goes out, so one red light is enough to keep it in, wherever it got to.
            let caught = self.is_release() && verdict.alarms.iter().any(|alarm| alarm.stops);
            if caught { Verdict { outcome: Outcome::Caught, doubt: None, ..verdict } } else { verdict }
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
            let mut verdict = round.as_ref().map_or_else(Verdict::nothing, |round| judge(&control, &restless, round));
            if let Some(why) = verdict.doubt.take() {
                self.unsure(&target.id, attack, why, raid.number, notes(&control, &restless, 0));
                self.step_done();
                continue;
            }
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
        let Some(mut last) = play(&mut conns, &good(&base), &restless)? else { return Ok(()) };
        let unlucky = last.bad_luck(&control).map(|alarm| attack::reason(project, alarm));
        last.fill_in(&control);
        let surprises = restless.learn(&control, &last);
        if control.also(last) || !surprises.is_empty() {
            let mut trials = lock(&self.trials);
            let trials = trials.entry(target.id.clone()).or_default();
            trials.notes = notes(&control, &restless, left);
            trials.notes.extend(unlucky.map(|why| format!("Something goes wrong now and then, also without the gremlin.{why}")));
            for (attack, round) in rounds {
                let mut verdict = judge(&control, &restless, &round);
                let why = verdict.doubt.take();
                trials.revise(attack, raid.number, verdict, why, &surprises);
            }
        }
        Ok(())
    }

    /// Runs everything after the raw table once, in the trial.
    fn play(&self, conns: &mut [Connection], (units, needs): &(Vec<Unit>, Vec<Vec<usize>>), raid: &Raid, restless: &Restless) -> Round {
        let (project, round) = (&raid.plan.project, Mutex::new(Round::default()));
        schedule(conns, units, needs, &raid.plan.shift, |conn, unit, blocked| match unit {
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
                        let alarm = Alarm { node: node.id.clone(), stops: true, message: Some(why.to_string()), ..Alarm::default() };
                        lock(&round).alarms.push(alarm);
                        (leave(conn, node, restless), Some(node.name.clone()))
                    }
                    None => (leave(conn, node, restless), blocked),
                };
                lock(&round).looks.insert(node.id.clone(), look);
                bad
            }
            Unit::Check(n, c) => {
                let (node, check) = (&project.nodes[n], &project.nodes[n].checks[c]);
                if blocked.is_some() {
                    lock(&round).waiting.insert((node.id.clone(), check.id.clone()));
                    return blocked;
                }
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
                let alarm = Alarm { node: node.id.clone(), check: Some(check.id.clone()), stops, failures, message, ..Alarm::default() };
                lock(&round).alarms.push(alarm);
                stops.then(|| node.name.clone())
            }
        });
        round.into_inner().unwrap_or_else(|e| e.into_inner())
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

impl Factory for Engine {
    fn reload(&self) -> Result<bool> {
        // Not from the last version of the files. What someone takes out and puts back is still what it was.
        let renewed = self.shifts.between(|| Project::load(&self.site).map(|project| self.renew(project, Some(self.last_run()))));
        renewed.transpose().map(|done| done.is_some())
    }

    fn plan_run(self: Arc<Self>, request: &RunRequest) -> Result<Job> {
        let plan = self.plan(request)?;
        Ok(Box::new(move || self.execute(plan)))
    }

    fn plan_attack(self: Arc<Self>, request: &RaidRequest, until: Option<Instant>) -> Result<Job> {
        let raid = self.plan_raid_in(self.shifts.start(Purpose::Workshop)?, request, until)?;
        Ok(Box::new(move || self.execute_raid(raid)))
    }

    fn code(&self, id: &str) -> Result<Vec<Code>> {
        let project = self.project();
        let node = project.node(id).context("That machine isn't in the project")?;
        let next = node.compiled_next.as_ref().and_then(|next| next.as_ref().ok());
        let written = if node.kind == Kind::Seed { "" } else { &node.raw };
        let versions = [("As written", Some(written)), ("As it runs", Some(&node.compiled)), ("On later runs", next.map(String::as_str))];
        Ok(versions.into_iter().filter_map(|(label, text)| Some(Code { label: label.into(), text: text?.into() })).collect())
    }

    fn rows(&self, id: &str, limit: usize) -> Result<Rows> {
        self.with_table(id, |conn, from| warehouse::look(conn, from, limit))
    }

    fn columns(&self, id: &str) -> Result<Vec<Vec<Option<String>>>> {
        self.with_table(id, warehouse::profile)
    }

    fn attacks(&self, id: &str) -> Result<Vec<Attack>> {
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

    fn trail(&self, name: Option<&str>) -> Result<Option<Trail>> {
        if self.purpose != Purpose::Workshop {
            return self.follow(name);
        }
        self.shifts.during(|| self.follow(name)).context("The factory is running. Ask again when it's done.")?
    }

    fn failing_rows(&self, node: &str, check: &str, limit: usize) -> Result<Rows> {
        let project = self.project();
        let node = project.node(node).context("That machine isn't in the project")?;
        let check = node.checks.iter().find(|c| c.id == check).context("That check isn't in the project")?;
        let sql = check.sql.as_ref().map_err(|e| anyhow!(e.clone()))?;
        let _lease = self.warehouse.glance(&project.profile.databases)?;
        warehouse::look(&self.connect()?, &format!("({sql}\n)"), limit)
    }
}

/// As in dbt, a check that breaks stops what follows, even if it would only warn. A check that only
/// Gremlin can't do says nothing about the project, so it doesn't.
pub fn stops(check: &Check, result: &Result<u64, String>) -> bool {
    match result {
        Ok(n) => *n > 0 && check.blocking,
        Err(_) => !check.unsupported(),
    }
}

/// Whether the last result of a check still counts. One that stops the line has to do that again. And one that reads something that's
/// built again has another place to look, so its last result is gone already.
pub(crate) fn settled(state: Option<&NodeState>, check: &Check) -> bool {
    let result = state.and_then(|state| state.checks.get(&check.id));
    result.is_some_and(|result| !result.stops && matches!(result.status, CheckStatus::Passed | CheckStatus::Failed))
}

/// Does every unit once whatever it needs is done, several at the same time. `work` returns the name
/// to blame when whatever depends on this unit can't go on.
fn schedule(
    conns: &mut [Connection],
    units: &[Unit],
    needs: &[Vec<usize>],
    shift: &Shift,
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
                            if b.left == 0 || shift.cancelled() {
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
    let nodes: BTreeSet<usize> = plan.nodes.iter().chain(&plan.idle).copied().collect();
    let mut units: Vec<Unit> = Vec::new();
    let mut unit_of: HashMap<&str, usize> = HashMap::new();
    for index in &nodes {
        unit_of.insert(&project.nodes[*index].id, units.len());
        units.push(Unit::Node(*index));
    }
    let mut needs: Vec<Vec<usize>> = Vec::new();
    for index in &nodes {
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
        let reads = |check: &Check| plan.trial && check.needs.iter().any(|n| chosen.contains(n.as_str()));
        let wanted = |c: usize, check: &Check| chosen.contains(node.id.as_str()) || plan.also.contains(&(index, c)) || reads(check);
        for (c, check) in node.checks.iter().enumerate().filter(|(c, check)| !plan.bare && wanted(*c, check)) {
            // A trial finds out by itself: a check that can't run doesn't run on the good data either.
            let built = |id: &String| plan.before.get(id).is_some_and(|s| s.status == Status::Built);
            let ready = |id: &String| plan.trial || chosen.contains(id.as_str()) || built(id);
            if !check.needs.iter().all(ready) {
                continue;
            }
            let unit = units.len();
            units.push(Unit::Check(index, c));
            needs.push(check.needs.iter().filter_map(|n| unit_of.get(n.as_str()).copied()).collect());
            for other in &nodes {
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
