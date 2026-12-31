//! What there is to see in a factory, and what goes on in there, whatever makes its tables.

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Deref,
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow, bail};
use duckdb::Connection;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::broadcast;

use crate::{
    attack::{self, Attack, Details, Outcome, Report, Verdict},
    project::{Node, Project},
    trail::{self, Trail},
    warehouse::{Rows, lock},
};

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
    /// The number that everything has that it finds out this time.
    pub raid_number: u64,
    /// The step that's running, in a pipeline of someone's own code.
    pub now: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RunRequest {
    /// Only this node, plus whatever it needs that hasn't been built. Everything if absent.
    pub node: Option<String>,
    /// Also rebuild what depends on it.
    pub downstream: bool,
    /// Rebuild incremental models from scratch. For someone's own code: start with an empty database. For dbt on Postgres it's
    /// `dbt build --full-refresh`, so the raw data and snapshots stay.
    pub full_refresh: bool,
    /// Also bring in new raw data, for a pipeline on Postgres.
    pub load: bool,
    /// The try that this does for real, if someone looked at one. Then the files have to be the same as in there. Only the server looks
    /// at this.
    pub tried: Option<String>,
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

/// What a factory is for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    #[default]
    Workshop,
    /// Built next to production.
    Release,
    /// Only what changed since the last run, to see what that does.
    Try,
}

/// Interrupts something. It's called again and again until that has really stopped.
pub type Halt = Box<dyn Fn() + Send + Sync>;

struct Busy {
    cancel: Arc<AtomicBool>,
    halts: Vec<Halt>,
    /// Where it happens. When that's somewhere else, the workshop stands still.
    purpose: Purpose,
}

/// One thing at a time: a run, a raid, a release or a try.
#[derive(Clone, Default)]
pub struct Shifts(Arc<Mutex<Roster>>);

#[derive(Default)]
struct Roster {
    job: Option<Busy>,
    /// How many times something started in the workshop.
    runs: u64,
    /// This Gremlin is on its way out.
    closed: bool,
}

impl Shifts {
    pub fn start(&self, purpose: Purpose) -> Result<Arc<Shift>> {
        let mut roster = lock(&self.0);
        match roster.job.as_ref().map(|job| job.purpose) {
            _ if roster.closed => return Err(anyhow!(Stopped).context("Gremlin is closing")),
            Some(Purpose::Release) => bail!("Gremlin is busy with a release"),
            Some(Purpose::Try) => bail!("Gremlin is busy trying a change"),
            Some(Purpose::Workshop) => bail!("The factory is already running"),
            None => {}
        }
        let cancel = Arc::new(AtomicBool::new(false));
        roster.runs += u64::from(purpose == Purpose::Workshop);
        roster.job = Some(Busy { cancel: cancel.clone(), halts: Vec::new(), purpose });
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
                job.halts.iter().for_each(|halt| halt());
            }
            thread::sleep(Duration::from_millis(30));
        }
    }

    /// Does something while the workshop stands still, and nothing starts until it's done. Does nothing when
    /// there's a run. A release and a try have their own copy of the project, so those don't matter.
    pub fn between<T>(&self, work: impl FnOnce() -> T) -> Option<T> {
        let roster = lock(&self.0);
        let idle = roster.job.as_ref().is_none_or(|job| job.purpose != Purpose::Workshop);
        idle.then(work)
    }

    /// Does something that takes a while and only makes sense when the workshop stands still all that time. A run doesn't wait for
    /// it. Nothing comes of it when there was one.
    pub fn during<T>(&self, work: impl FnOnce() -> T) -> Option<T> {
        let runs = || {
            let roster = lock(&self.0);
            roster.job.as_ref().is_none_or(|job| job.purpose != Purpose::Workshop).then_some(roster.runs)
        };
        let before = runs()?;
        let done = work();
        (runs() == Some(before)).then_some(done)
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

/// Only one Gremlin at a time can work on a project.
#[derive(Debug)]
pub struct Occupied;

impl std::fmt::Display for Occupied {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Another Gremlin already has this project open. Close it first.")
    }
}

impl std::error::Error for Occupied {}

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
        let halt = |conn: &Connection| {
            let handle = conn.interrupt_handle();
            Box::new(move || handle.interrupt()) as Halt
        };
        self.on_stop(conns.iter().map(halt).collect());
    }

    /// From here on, this is what stopping interrupts.
    pub fn on_stop(&self, halts: Vec<Halt>) {
        if let Some(job) = &mut lock(&self.shifts.0).job {
            job.halts = halts;
        }
    }
}

impl Drop for Shift {
    fn drop(&mut self) {
        lock(&self.shifts.0).job = None;
    }
}

/// An attack that was carried out, although nobody can say what came of it.
#[derive(Clone, Debug, Serialize)]
pub struct Unclear {
    #[serde(flatten)]
    pub attack: Attack,
    pub why: String,
    /// Another number for every time the gremlin was let loose, as in a report.
    pub raid: u64,
}

/// What the attacks on one raw table showed. What an earlier raid found stays until there's something new about the same
/// attack.
#[derive(Default)]
pub(crate) struct Trials {
    /// In the order in which they are listed.
    pub found: Vec<(Report, Details)>,
    pub unclear: Vec<Unclear>,
    pub notes: Vec<String>,
    /// Whether nothing changed, whatever the gremlin did. That says nothing about the checks.
    pub quiet: bool,
}

impl Trials {
    fn forget(&mut self, attack: &str) {
        self.found.retain(|(old, _)| old.attack.id != attack);
        self.unclear.retain(|old| old.attack.id != attack);
    }

    /// Nobody knows what this attack does after all.
    pub fn doubt(&mut self, attack: &Attack, why: String, raid: u64) {
        self.forget(&attack.id);
        self.unclear.push(Unclear { attack: attack.clone(), why, raid });
    }

    /// Goes over an attack once more, now that it's clearer what also happens without the gremlin. `why` is there when
    /// nobody can judge it after all.
    pub fn revise(&mut self, attack: &Attack, raid: u64, verdict: Verdict, why: Option<String>, surprises: &BTreeSet<String>) {
        let mine = |(report, _): &(Report, Details)| report.raid == raid && report.attack.id == attack.id;
        let Some(i) = self.found.iter().position(mine) else { return };
        if let Some(why) = why {
            return self.doubt(attack, why, raid);
        }
        let (report, details) = &mut self.found[i];
        details.revise(&report.verdict, &verdict, surprises);
        report.verdict = verdict;
    }

    /// Whether each of these did nothing to this version of the project, although there was something to break.
    pub fn is_quiet(&self, attacks: &[Attack], basis: &str) -> bool {
        let report = |attack: &Attack| self.found.iter().map(|(report, _)| report).find(|r| r.attack.id == attack.id && r.basis == basis);
        let reports: Option<Vec<&Report>> = attacks.iter().map(report).collect();
        reports.is_some_and(|all| {
            all.iter().all(|report| report.verdict.outcome == Outcome::Harmless && report.verdict.far.is_empty())
                && all.iter().any(|report| !report.verdict.nodes.is_empty())
        })
    }
}

/// Everyone who follows along, in the browser or in the terminal.
pub type Events = broadcast::Sender<Arc<str>>;

/// Work that's planned. It holds on to its shift until it's done.
pub type Job = Box<dyn FnOnce() -> Result<RunState> + Send>;

/// Something that makes a machine, in one or more versions or files.
#[derive(Clone, Debug, Serialize)]
pub struct Code {
    pub label: String,
    pub text: String,
}

/// What the world needs from a factory.
pub trait Factory: Deref<Target = Floor> + Send + Sync {
    /// Picks up edits made on disk. Returns false when a run is still using the old version.
    fn reload(&self) -> Result<bool>;
    fn plan_run(self: Arc<Self>, request: &RunRequest) -> Result<Job>;
    /// After this moment, it doesn't start with another attack.
    fn plan_attack(self: Arc<Self>, request: &RaidRequest, until: Option<Instant>) -> Result<Job>;
    fn code(&self, id: &str) -> Result<Vec<Code>>;
    /// What the programs that make it said.
    fn output(&self, _: &str) -> Result<Vec<Code>> {
        Ok(Vec::new())
    }
    fn rows(&self, id: &str, limit: usize) -> Result<Rows>;
    /// Name, type, lowest, highest, about how many different values and the percentage without one.
    fn columns(&self, id: &str) -> Result<Vec<Vec<Option<String>>>>;
    /// The rows that made a check fail.
    fn failing_rows(&self, node: &str, check: &str, limit: usize) -> Result<Rows>;
    /// Everything the gremlin can do to a raw table.
    fn attacks(&self, id: &str) -> Result<Vec<Attack>>;
    /// Where a problem starts: the one of this machine or check, or else the first one in the project. Nothing when all is well there.
    fn trail(&self, _: Option<&str>) -> Result<Option<Trail>> {
        bail!("{}", trail::NOT_YET)
    }
    /// Files to keep an eye on, besides the usual ones.
    fn sources(&self) -> Vec<PathBuf> {
        Vec::new()
    }
}

pub struct Floor {
    pub root: PathBuf,
    pub purpose: Purpose,
    pub(crate) project: RwLock<Arc<Project>>,
    pub(crate) states: Mutex<BTreeMap<String, NodeState>>,
    pub(crate) trials: Mutex<BTreeMap<String, Trials>>,
    pub(crate) run: Mutex<RunState>,
    pub(crate) shifts: Shifts,
    pub(crate) events: Events,
}

impl Floor {
    pub fn new(
        root: PathBuf,
        purpose: Purpose,
        project: Project,
        saved: BTreeMap<String, NodeState>,
        shifts: Shifts,
        events: Events,
    ) -> Self {
        Self {
            root,
            purpose,
            states: Mutex::new(carry_over(&project, saved)),
            project: RwLock::new(Arc::new(project)),
            trials: Mutex::default(),
            run: Mutex::default(),
            shifts,
            events,
        }
    }

    /// Goes on with another version of the project, and keeps what still holds of these results, or else of the ones that it has.
    pub fn renew(&self, project: Project, results: Option<BTreeMap<String, NodeState>>) {
        let mut states = lock(&self.states);
        let known = results.unwrap_or_else(|| std::mem::take(&mut states));
        *states = carry_over(&project, known);
        *self.project.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(project);
        drop(states);
        self.publish(self.snapshot());
    }

    pub fn is_release(&self) -> bool {
        self.purpose == Purpose::Release
    }

    pub fn project(&self) -> Arc<Project> {
        self.project.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<str>> {
        self.events.subscribe()
    }

    pub fn publish(&self, mut event: serde_json::Value) {
        event["floor"] = json!(self.purpose);
        let _ = self.events.send(event.to_string().into());
    }

    pub fn snapshot(&self) -> serde_json::Value {
        let project = self.project();
        json!({
            "type": "snapshot",
            "floor": self.purpose,
            "project": *project,
            "states": *lock(&self.states),
            "run": *lock(&self.run),
            "trials": self.trials(&project),
        })
    }

    pub fn trials(&self, project: &Project) -> serde_json::Value {
        let trials = lock(&self.trials);
        let all = trials.iter().filter(|(id, _)| project.node(id).is_some()).map(|(id, trials)| {
            let basis = attack::basis(project, id);
            let reports: Vec<Report> =
                trials.found.iter().map(|(report, _)| Report { outdated: report.basis != basis, ..report.clone() }).collect();
            (id.clone(), json!({"reports": reports, "unclear": trials.unclear, "notes": trials.notes}))
        });
        serde_json::Value::Object(all.collect())
    }

    /// Stops the run and returns once it has really stopped.
    pub fn stop(&self) {
        self.shifts.stop();
    }

    /// Stops the run, and lets nothing new start.
    pub fn close(&self) {
        self.shifts.close();
    }

    pub fn finish(&self, shift: Arc<Shift>, started: Instant) -> RunState {
        let run = {
            let mut run = lock(&self.run);
            run.running = false;
            run.now = None;
            run.stopped = shift.cancelled();
            run.ms = started.elapsed().as_millis() as u64;
            run.clone()
        };
        // First, because whoever hears that it's over may want to start something else.
        drop(shift);
        self.publish(self.snapshot());
        run
    }

    pub fn step_done(&self) {
        let run = {
            let mut run = lock(&self.run);
            run.done += 1;
            run.clone()
        };
        self.publish(json!({"type": "run", "run": run}));
    }

    pub fn update(&self, id: &str, change: impl FnOnce(&mut NodeState)) {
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

    /// Keeps a report and tells everyone about it.
    pub fn report(&self, report: Report, mut details: Details, notes: Vec<String>) {
        details.advice = details.advice.map(|advice| advice.in_their_words(&self.root));
        let mut trials = lock(&self.trials);
        let trials = trials.entry(report.node.clone()).or_default();
        let event = json!({"type": "attack", "report": report, "notes": notes});
        trials.notes = notes;
        trials.forget(&report.attack.id);
        trials.found.push((report, details));
        self.publish(event);
    }

    /// The same for an attack that nobody can judge.
    pub fn unsure(&self, node: &str, attack: &Attack, why: String, raid: u64, notes: Vec<String>) {
        {
            let mut trials = lock(&self.trials);
            let trials = trials.entry(node.into()).or_default();
            trials.doubt(attack, why, raid);
            trials.notes = notes;
        }
        self.publish(self.snapshot());
    }

    /// The attacks on this table that nobody can judge.
    pub fn unclear(&self, id: &str) -> Vec<Unclear> {
        lock(&self.trials).get(id).map(|trials| trials.unclear.clone()).unwrap_or_default()
    }

    /// Whether nothing changed after this table, whatever the gremlin did.
    pub fn is_quiet(&self, id: &str) -> bool {
        lock(&self.trials).get(id).is_some_and(|trials| trials.quiet)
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

    /// What an attack did, in words.
    pub fn attacked(&self, id: &str, attack: &str) -> Option<String> {
        let trials = lock(&self.trials);
        trials.get(id)?.found.iter().find(|(report, _)| report.attack.id == attack).map(|(report, _)| report.attack.text.clone())
    }
}

/// A bug while building one machine must not leave the others waiting for it forever.
pub fn guarded<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| Err(anyhow!("Gremlin hit a bug here. The terminal has the details.")))
}

/// Keeps the results that still hold after the project changed on disk.
pub(crate) fn carry_over(project: &Project, mut old: BTreeMap<String, NodeState>) -> BTreeMap<String, NodeState> {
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

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}
