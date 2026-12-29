//! Lets the gremlin loose on a pipeline of someone's own code, or on a dbt project on Postgres. It works in copies of the
//! database that Gremlin made, and those are gone when it's done.

mod dbt;

use super::*;
use crate::{
    attack::{
        self, Attack, COMPARABLE, Details, Digest, Look, Outcome, Report, Restless, Round, State, Trick, Verdict, Way, When,
        postgres::{Damage, Raw, digest, examples},
        reason, shown,
    },
    floor::Trials,
    project::Maker,
};

/// A table or view that takes longer than this to read through is left out.
const PATIENCE: Duration = Duration::from_secs(120);
/// With broken data, a step or a check gets ten times as long as with good data, and this on top.
const EXTRA: Duration = Duration::from_secs(60);

const EDITED: &str = "The project changed while the gremlin was busy, so it stopped. Let it loose again.";
/// How often a round begins again because someone saves a file while dbt works.
const TRIES: usize = 5;

/// By machine.
type Ways = BTreeMap<String, Vec<(usize, Way)>>;

/// A series of attacks on one raw table.
pub struct Raid {
    setup: Arc<Setup>,
    pub(super) project: Arc<Project>,
    /// Where the raw table is in the project.
    target: usize,
    pub(super) raw: Raw,
    /// What runs again every time: everything after the load.
    steps: Vec<usize>,
    /// What dbt builds again every time. None when it doesn't get a turn.
    order: Option<Order>,
    /// The machines that broken data can get to that way.
    line: Vec<usize>,
    /// How it gets to machines in real life, although a trial doesn't show it. With the place of the step that does it.
    ways: Ways,
    /// The steps that make no table and have their turn before the broken data gets to what they work with.
    early: BTreeSet<String>,
    /// The views that always show what's in their tables, whoever makes them.
    live: BTreeSet<String>,
    /// What those steps read and write.
    traces: Traces,
    attacks: Vec<Attack>,
    /// What people should know about this pipeline when they read the results.
    remarks: Vec<String>,
    basis: String,
    number: u64,
    /// When there's no time left for more attacks.
    until: Option<Instant>,
    /// The word in the database that the copies are made from. They get the same one.
    word: String,
    /// The project the way someone saved it since. dbt only reads it again when a file changes.
    seen: Mutex<Option<Pipeline>>,
    shift: Arc<Shift>,
}

impl Raid {
    pub(super) fn node(&self) -> &Node {
        &self.project.nodes[self.target]
    }

    pub(super) fn steps(&self) -> Vec<&Step> {
        self.steps.iter().map(|i| &self.setup.pipeline.steps[*i]).collect()
    }

    /// Whether this step makes this machine again in a trial. A step does everything that it can, except for dbt.
    fn makes(&self, step: &Step, node: &Node) -> bool {
        let only = self.order.as_ref().and_then(|order| order.only.as_ref()).filter(|_| step.work == Work::Dbt);
        made_by(node, &step.name) && only.is_none_or(|only| only.contains(&node.id))
    }

    /// The machines that show what became of the broken data: whatever these steps make, and whatever shows something
    /// of the raw table. Not only what the belts lead to, because Postgres knows better than any drawing. dbt knows that itself.
    fn watched(&self) -> Vec<&Node> {
        let steps: Vec<&Step> = self.steps().into_iter().filter(|step| step.work == Work::Command).collect();
        let wanted = |i: usize, node: &Node| {
            i == self.target || self.line.contains(&i) || steps.iter().any(|step| made_by(node, &step.name)) && node.kind != Kind::Origin
        };
        let all = self.project.nodes.iter().enumerate().filter(|(i, node)| node.error.is_none() && wanted(*i, node));
        all.map(|(_, node)| node).collect()
    }

    /// Whether this always shows what's in the tables behind it. An ephemeral model only passes that on.
    pub(super) fn is_live(&self, node: &Node) -> bool {
        node.kind == Kind::Ephemeral || self.live.contains(&node.id)
    }

    /// Every machine that's made from the raw table, for as far as it works.
    fn after(&self) -> impl Iterator<Item = &Node> {
        let after = self.project.after(&self.node().id).into_iter().map(|i| &self.project.nodes[i]);
        after.filter(|node| node.error.is_none())
    }

    /// The steps that make no table, so nobody can see what they do.
    fn silent(&self) -> Vec<&str> {
        self.watched().into_iter().filter(|node| node.kind == Kind::Step).map(|node| node.name.as_str()).collect()
    }

    /// Why nobody can tell what broken data does to these machines, when it gets there like this.
    fn blind_spots(&self, blind: &BTreeSet<(Way, String)>) -> Vec<String> {
        let name = |id: &str| self.project.node(id).map_or_else(String::new, |node| node.name.clone());
        let mut spots: BTreeMap<(When, &str, bool), [BTreeSet<String>; 2]> = BTreeMap::new();
        for (way, id) in blind {
            let partly = self.line.iter().any(|i| self.project.nodes[*i].id == *id);
            let [machines, inputs] = spots.entry((way.when, &way.step, partly)).or_default();
            machines.insert(name(id));
            inputs.insert(name(&way.from));
        }
        let steps = &self.setup.pipeline.steps;
        let spots = spots.into_iter().map(|((when, step, partly), names)| {
            let [machines, inputs] = names.map(|names| names.into_iter().collect::<Vec<_>>().join(", "));
            let what = match when {
                When::Load => {
                    format!("{machines} is filled before anything can notice the broken data, and I can't tell what it does there.")
                }
                _ if partly => format!("Not all broken data gets to {machines} here, so I can't tell what it does there."),
                _ => format!("Broken data doesn't get to {machines} here, so I can't tell what it does there."),
            };
            let at = steps.iter().position(|other| other.name == step).unwrap_or_default();
            format!("{what} {}", out_of_reach(&steps[at], when, &machines, &inputs))
        });
        spots.collect()
    }

    /// Fails when this isn't what the raid began with. What the steps write in files themselves is another matter.
    fn unless_edited(&self, settings: &Settings, now: &Pipeline) -> Result<()> {
        if *settings != self.setup.settings {
            bail!("Someone changed .env while the gremlin was busy, so it stopped. Let it loose again.");
        }
        if let Some(order) = &self.order {
            let print = |pipeline: &Pipeline| pipeline.dbt.as_ref().map(|dbt| dbt.manifest.print(order));
            if print(now) != print(&self.setup.pipeline) {
                bail!(EDITED);
            }
        }
        let same = |step: &Step| {
            now.step(&step.name).is_some_and(|now| match step.work {
                Work::Command => now.news != News::Changed,
                // The rest of what dbt does is in its order.
                _ => (now.work, &now.folder, &now.target, &now.uses) == (step.work, &step.folder, &step.target, &step.uses),
            })
        };
        match self.steps().into_iter().find(|step| !same(step)) {
            None => Ok(()),
            Some(step) => {
                bail!("The step {} changed while the gremlin was busy, so it stopped. Run the factory and let it loose again.", step.name)
            }
        }
    }
}

/// The tables that can show something of this one once these steps have run again, and the steps that get to see it.
fn reach(raw: &Name, steps: &[&Step], traces: &Traces, catalog: &Catalog, project: &Project) -> (BTreeSet<Name>, BTreeSet<String>) {
    let (mut tables, mut busy) = (with_views(&BTreeSet::from([raw.clone()]), catalog), BTreeSet::new());
    for step in steps {
        if step.work == Work::Dbt {
            // It says for every machine what that's made from. Parents come first.
            let of_table = |node: &Node, tables: &BTreeSet<Name>| name_of(node).is_some_and(|name| tables.contains(&name));
            let mut fed: HashSet<&str> = project.nodes.iter().filter(|node| of_table(node, &tables)).map(|node| node.id.as_str()).collect();
            for node in &project.nodes {
                let mut takes = node.makers.iter().filter(|maker| maker.step == step.name).flat_map(|maker| &maker.takes);
                if takes.any(|id| fed.contains(id.as_str())) {
                    fed.insert(&node.id);
                    tables.extend(name_of(node));
                }
            }
            tables = with_views(&tables, catalog);
            continue;
        }
        if let Some(trace) = traces.get(&step.name).filter(|trace| !trace.reads.is_disjoint(&tables)) {
            tables.extend(trace.writes.iter().cloned());
            tables = with_views(&tables, catalog);
            busy.insert(step.name.clone());
        }
    }
    (tables, busy)
}

/// Why a trial doesn't bring broken data to these machines, although this step makes them from the others.
fn out_of_reach(step: &Step, when: When, machines: &str, inputs: &str) -> String {
    let name = &step.name;
    if when == When::Next {
        format!("The step {name} works with {inputs} before the new data is in there. That only gets to {machines} in the next run.")
    } else if step.from.is_some() {
        format!(
            "The step {name} makes {machines}, but it also brings data in, and the gremlin doesn't run that again. Give the rest of its work a step of its own, without \"from\"."
        )
    } else {
        format!("{machines} is only made in a new database, by the step {name}.")
    }
}

/// Everything that's made from this, also when no belt shows that because it would go around in a circle.
fn made_from<'p>(project: &'p Project, id: &str) -> Vec<&'p Node> {
    let mut found: HashSet<&str> = HashSet::from([id]);
    loop {
        let takes = |node: &&Node| {
            let mut from = node.parents.iter().chain(node.makers.iter().flat_map(|maker| &maker.takes));
            !found.contains(node.id.as_str()) && from.any(|id| found.contains(id.as_str()))
        };
        let new: Vec<&str> = project.nodes.iter().filter(takes).map(|node| node.id.as_str()).collect();
        if new.is_empty() {
            break;
        }
        found.extend(new);
    }
    project.nodes.iter().filter(|node| node.id != id && found.contains(node.id.as_str())).collect()
}

/// Follows broken data through all the steps, the way it goes in real life. Finds out how it gets to machines without a trial
/// showing it, and which steps without a table only get to see it in the next run. `after` are the machines that are made
/// from the raw table, and `trial` are the steps that run there.
fn in_real_life(
    raw: &str,
    after: &[&Node],
    live: &BTreeSet<String>,
    all: &[Step],
    loads: &[usize],
    trial: &[usize],
) -> (Ways, BTreeSet<String>) {
    let first = loads[0];
    // What's only made in a new database stays the way it is, unless the raw table is one of those as well.
    let real = |i: &usize| !all[*i].only_release && (!all[*i].once || (all[first].once && *i >= first));
    let real: Vec<usize> = (0..all.len()).filter(real).collect();
    // What these steps make of something in here, and the views that show it.
    let reached = |steps: &[usize], has: &dyn Fn(&str) -> bool| -> Vec<String> {
        let made = |maker: &Maker| steps.iter().any(|i| all[*i].name == maker.step) && maker.takes.iter().any(|id| has(id));
        let new = |node: &&&Node| {
            let shown = live.contains(&node.id) && node.parents.iter().any(|id| has(id));
            !has(&node.id) && (shown || node.makers.iter().any(made))
        };
        after.iter().filter(new).map(|node| node.id.clone()).collect()
    };
    // The step that first brings it there.
    let mut since: HashMap<String, usize> = HashMap::from([(raw.to_string(), first)]);
    for step in real.iter().copied().filter(|step| *step >= first) {
        loop {
            let new = reached(&[step], &|id| since.contains_key(id));
            if new.is_empty() {
                break;
            }
            since.extend(new.into_iter().map(|id| (id, step)));
        }
    }
    // It never gets there in the same run.
    let mut later: HashSet<String> = HashSet::new();
    loop {
        let new = reached(&real, &|id| since.contains_key(id) || later.contains(id));
        if new.is_empty() {
            break;
        }
        later.extend(new);
    }

    let (mut ways, mut early) = (Ways::new(), BTreeSet::new());
    for node in after.iter().filter(|node| !live.contains(&node.id)) {
        for maker in &node.makers {
            let Some(step) = real.iter().copied().find(|i| all[*i].name == maker.step) else { continue };
            let here = trial.contains(&step);
            let in_time = |id: &String| !maker.old.contains(id) && since.get(id).is_some_and(|at| *at <= step);
            if here && node.kind == Kind::Step && !maker.takes.iter().any(in_time) {
                early.insert(node.id.clone());
            }
            for from in maker.takes.iter().filter(|from| **from != node.id) {
                let when = if in_time(from) && !here {
                    if loads.contains(&step) { When::Load } else { When::Run }
                } else if !in_time(from) && (since.contains_key(from) || (later.contains(from) && !here)) {
                    When::Next
                } else {
                    continue;
                };
                let way = Way { when, step: maker.step.clone(), from: from.clone() };
                ways.entry(node.id.clone()).or_default().push((step, way));
            }
        }
    }
    (ways, early)
}

/// What the steps leave behind outside the database when they work with broken data.
#[derive(Default)]
struct Dirt {
    /// The steps that did that the last time they ran.
    steps: BTreeSet<String>,
    /// The files that can have something of it in them, and the step that wrote it there.
    files: BTreeMap<String, String>,
    /// What was in every file while it was only about good data.
    good: HashMap<String, HashSet<String>>,
}

impl Dirt {
    fn add(&mut self, step: &str, bad: bool, marks: &BTreeMap<String, Mark>, ledger: &Ledger) {
        for (file, mark) in marks {
            let print = ledger.left(file).unwrap_or_default();
            let good = self.good.entry(file.clone()).or_default();
            let clean = good.contains(print) || *mark == Mark::Gone || (!bad && *mark == Mark::Anew);
            if clean {
                self.files.remove(file);
            } else if bad {
                self.files.insert(file.clone(), step.into());
            }
            if !bad && !self.files.contains_key(file) {
                good.insert(print.into());
            }
        }
    }

    /// In words, for whoever cleans it up. `silent` are the steps that make no table.
    fn notes(&self, silent: &[&str], ledger: &Ledger) -> Vec<String> {
        // The next run doesn't take it out of these: a step only adds something there, or doesn't write there when nothing
        // is wrong.
        let (stay, go): (Vec<_>, Vec<_>) =
            self.files.iter().partition(|(file, step)| !self.steps.contains(*step) || ledger.only_adds(step, file));
        let list = |names: BTreeSet<&str>| (!names.is_empty()).then(|| names.into_iter().collect::<Vec<_>>().join(", "));
        let files = list(stay.into_iter().map(|(file, _)| file.as_str()).collect());
        let unseen = silent.iter().copied().filter(|step| self.steps.contains(*step));
        let steps = list(go.into_iter().map(|(_, step)| step.as_str()).chain(unseen).collect());
        let files = files.map(|files| {
            format!("Something about broken data can still be in {files}. I stay out of your files, and the next run doesn't take it out either.")
        });
        let steps =
            steps.map(|steps| format!("What {steps} left behind outside the database can still be about broken data, until the next run."));
        files.into_iter().chain(steps).collect()
    }
}

/// What a step does when nothing is wrong with the data.
struct Habit {
    time: Duration,
    /// How often Postgres takes something back.
    undone: i64,
    /// Where it writes every time.
    writes: BTreeSet<Name>,
}

/// One round, and what keeps it from telling everything.
#[derive(Default)]
struct Played {
    round: Round,
    /// Something took so long that Gremlin stopped it.
    late: Option<String>,
    /// These took too long to read through.
    unread: BTreeSet<String>,
    /// What was strange about it, although nothing ended with an error.
    odd: Option<String>,
    /// The step that got its turn, although it never gets to the end with good data.
    new: Option<String>,
    /// Someone saved a file while dbt worked, so nobody can tell which version of it this is about.
    torn: bool,
    /// dbt never got to the checks on the raw table.
    mute: bool,
}

/// The copies that a raid works in, and what it found out about them.
struct Stage<'a> {
    raid: &'a Raid,
    runner: &'a Runner,
    /// The way everything was when the raid began. Nothing changes here.
    good: Own,
    /// What the pipeline makes of good data.
    control: Own,
    /// Another one for every attempt.
    trial: Own,
    /// What the steps do with good data.
    habits: Mutex<BTreeMap<String, Habit>>,
    /// How long the checks take with good data: the machine and the check.
    waits: Mutex<HashMap<(String, String), Duration>>,
    /// These take too long to read through, also with good data.
    slow: Mutex<BTreeSet<String>>,
    /// What's in the good copy, for as far as anyone had to know.
    still: Mutex<HashMap<String, Option<Digest>>>,
    dirt: &'a Mutex<Dirt>,
}

impl Runner {
    pub(super) fn raw(&self, node: &Node) -> Result<Raw> {
        if let Some(why) = &node.error {
            bail!(why.clone());
        }
        let name = name_of(node).with_context(|| format!("There's no table to break at {}", node.name))?;
        let setup = self.setup();
        if !node.breakable {
            if node.kind == Kind::Source || setup.pipeline.is_in_dbt(node) {
                bail!(dbt::unbreakable(node, setup.pipeline.only_dbt()));
            }
            if lock(&self.catalog).get(&name).is_some_and(|thing| thing.foreign) {
                bail!("The rows of {} are in another system, so the gremlin stays away from them.", node.name);
            }
            if let ([], [maker, ..], Kind::Table) = (&node.parents[..], &node.makers[..], node.kind) {
                bail!(
                    "The gremlin only breaks raw data. If the step {} brings {} in from another system, say so in gremlin.yml with \"from\". That's only for steps that bring data in, and what's made from it needs a step of its own.",
                    maker.step,
                    node.name
                );
            }
            bail!("The gremlin only breaks raw data. {} is made from it.", node.name);
        }
        // Gremlin copies the raw data itself when there's only dbt.
        let said = (!setup.pipeline.only_dbt()).then(|| setup.pipeline.said_by_loads(node));
        setup.own.with(|client| Raw::read(client, &name, said.as_ref()))
    }

    pub fn plan_raid(&self, request: &RaidRequest, until: Option<Instant>) -> Result<Raid> {
        let shift = self.shifts.start(Purpose::Workshop)?;
        // A file can have changed a moment ago.
        self.refresh()?;
        self.plan_raid_in(shift, request, until)
    }

    /// The same as a part of something larger.
    pub fn plan_raid_in(&self, shift: Arc<Shift>, request: &RaidRequest, until: Option<Instant>) -> Result<Raid> {
        let (setup, project) = (self.setup(), self.project());
        let target = project.nodes.iter().position(|node| node.id == request.node).context("That machine isn't in the project")?;
        let node = &project.nodes[target];
        let (word, traces) = {
            let notebook = lock(&self.notebook);
            (notebook.word.clone(), notebook.traces.clone())
        };
        if word.is_empty() || setup.own.find()?.as_ref() != Some(&word) {
            bail!("Run the factory first. The gremlin only breaks a copy of something that works.");
        }
        let raw = self.raw(node)?;
        let mut attacks = attack::attacks(&raw.columns());
        if let Some(unknown) = request.attacks.iter().find(|id| !attacks.iter().any(|a| a.id == **id)) {
            bail!("There is no attack called '{unknown}' on this table");
        }
        attacks.retain(|a| request.attacks.is_empty() || request.attacks.contains(&a.id));
        let mut raid = Raid {
            basis: attack::basis(&project, &node.id),
            setup: setup.clone(),
            project: project.clone(),
            target,
            raw,
            steps: Vec::new(),
            order: None,
            line: Vec::new(),
            ways: Ways::new(),
            early: BTreeSet::new(),
            live: BTreeSet::new(),
            traces,
            attacks,
            remarks: Vec::new(),
            number: self.raids.fetch_add(1, Ordering::Relaxed),
            until,
            word,
            seen: Mutex::default(),
            shift,
        };
        if setup.pipeline.only_dbt() {
            self.with_dbt(&mut raid)?
        } else {
            self.with_steps(&mut raid)?
        }
        Ok(raid)
    }

    /// Finds out what runs again every time in a pipeline with steps of someone's own, and how broken data goes through that.
    fn with_steps(&self, raid: &mut Raid) -> Result<()> {
        let (setup, project) = (raid.setup.clone(), raid.project.clone());
        let (node, raw, traces) = (&project.nodes[raid.target], &raid.raw, &raid.traces);
        let all = &setup.pipeline.steps;
        // What dbt made can be fine while something else in its project has changed. So that's about every machine by itself.
        for step in all.iter().filter(|step| !step.only_release && step.work == Work::Command) {
            match traces.get(&step.name) {
                Some(trace) if trace.is_done(step) => {}
                // It hasn't seen the newest file yet that another step wrote for it. What it made is still what the rest works with.
                Some(trace) if trace.half.is_none() && step.news == News::Fed => {}
                Some(trace) if trace.half.is_none() => {
                    bail!("The step {} has changed. Run the factory first, so the gremlin works with the new version.", step.name)
                }
                _ => bail!(
                    "The step {} didn't get to the end. Run the factory first, because the gremlin only breaks a copy of something that works.",
                    step.name
                ),
            }
        }
        let after = project.after(&node.id);
        let shows = |node: &Node| node.error.is_none() && raid.shows(node);
        let reports = |i: &usize| project.nodes[*i].kind == Kind::Exposure;
        let vague = raid.is_vague(&lock(&self.catalog));
        if !after.iter().any(|i| reports(i) || shows(&project.nodes[*i])) {
            if vague {
                bail!(raid.too_vague());
            }
            if after.is_empty() {
                bail!("Nothing uses {}, so breaking it changes nothing.", node.name);
            }
            bail!("Nothing shows what's in {}, so breaking it changes nothing.", node.name);
        }
        let loads = setup.pipeline.loads(node);
        let first = *loads.first().context("No step brings this table in")?;
        let mut steps: Vec<usize> = (first + 1..all.len()).filter(|i| !all[*i].rests() && !all[*i].only_release).collect();
        let order = self.order_after(raid, &steps)?;
        if order.is_none() {
            steps.retain(|i| all[*i].work != Work::Dbt);
        }
        let runs: Vec<&Step> = steps.iter().map(|i| &all[*i]).collect();
        let writes = |step: &Step, name: &Name| traces.get(&step.name).is_some_and(|trace| trace.writes.contains(name));

        // What only gets there when the load itself runs would look as if nothing can happen to it.
        let (tables, busy) = reach(&raw.name, &runs, traces, &lock(&self.catalog).clone(), &project);
        let reached = |node: &Node| match name_of(node) {
            Some(name) => tables.contains(&name),
            None => node.makers.iter().any(|maker| busy.contains(&maker.step)),
        };
        let (line, missed): (Vec<usize>, Vec<usize>) =
            after.iter().copied().filter(|i| shows(&project.nodes[*i])).partition(|i| reached(&project.nodes[*i]));
        let (ways, early, live) = {
            let catalog = lock(&self.catalog);
            let plain = |node: &&Node| match name_of(node) {
                Some(name) => catalog.get(&name).is_some_and(|thing| !thing.has_rows()),
                None => matches!(node.kind, Kind::Ephemeral | Kind::Exposure),
            };
            let flows = |node: &&Node| node.error.is_none() && (raid.shows(node) || plain(node));
            let machines: Vec<&Node> = made_from(&project, &node.id).into_iter().filter(flows).collect();
            let live = machines.iter().copied().filter(plain).map(|node| node.id.clone()).collect();
            let (ways, early) = in_real_life(&node.id, &machines, &live, all, &loads, &steps);
            (ways, early, live)
        };
        if let (true, Some(i)) = (line.is_empty(), missed.first()) {
            let there = &project.nodes[*i];
            let why = match ways.get(&there.id).and_then(|ways| ways.first()) {
                Some((step, way)) => {
                    let from = project.node(&way.from).map_or("", |node| &node.name);
                    out_of_reach(&all[*step], way.when, &there.name, from)
                }
                None => match all.iter().find(|step| step.once && made_by(there, &step.name)) {
                    Some(step) => out_of_reach(step, When::Run, &there.name, ""),
                    None => format!("The last time, nothing got from there to {}.", there.name),
                },
            };
            bail!("Nothing that runs after {} came in does anything with it, so I can't tell what an attack does. {why}", node.name);
        }
        let mut remarks = if order.is_some() { dbt::remarks(&setup.pipeline, &project, &after) } else { Vec::new() };
        remarks.extend(vague.then(|| raid.also_vague()));
        if let Some(step) = runs.iter().find(|step| writes(step, &raw.name)) {
            if setup.own.with(|client| raw.is_empty(client, &setup.own.reads))? {
                bail!(
                    "{} is empty after every run, because the step {} also changes it. So there's nothing left to break. If it only has to be empty before new data comes in, let the step {} take care of that.",
                    node.name,
                    step.name,
                    all[first].name
                );
            }
            remarks
                .push(format!("The step {} also changes {}, so I break what that left there, and not what came in.", step.name, node.name));
        }
        if !raw.unsure.is_empty() {
            remarks.push(format!(
                "Postgres can fill {} by itself, and the code of the step {} doesn't name the columns that it brings in. I take it that this comes in with the rest. If not, an attack on it can't happen in real life.",
                raw.unsure.iter().map(|column| format!("{}.{column}", node.name)).collect::<Vec<_>>().join(", "),
                all[first].name
            ));
        }
        // What a load also empties is empty when the new rows come in. It can't fill that itself, so a later step does.
        let empties = |step: &Step, name: &Name| {
            let trace = traces.get(&step.name);
            trace.is_some_and(|trace| trace.empties.contains(name))
                || (!writes(step, name) && raw.children.contains(name) && step.may_write(name))
        };
        let filled: BTreeSet<&Name> = runs.iter().filter_map(|step| traces.get(&step.name)).flat_map(|trace| &trace.writes).collect();
        // Whoever empties a table with rows in another system empties those too.
        let here = |name: &Name| lock(&self.catalog).get(name).is_none_or(|thing| !thing.foreign);
        let emptied = filled.into_iter().filter(|name| **name != raw.name && here(name) && loads.iter().any(|i| empties(&all[*i], name)));
        raid.raw.emptied = emptied.cloned().collect();
        raid.order = order;
        (raid.steps, raid.line, raid.ways, raid.early, raid.live, raid.remarks) = (steps, line, ways, early, live, remarks);
        Ok(())
    }

    /// Carries out every attack of a raid. The factory itself isn't touched.
    pub fn execute_raid(&self, raid: Raid) -> Result<RunState> {
        let started = Instant::now();
        let target = &raid.node().id;
        // Two runs on good data come first, and one may follow at the end.
        let total = raid.attacks.len() + 2;
        *lock(&self.run) = RunState { running: true, total, raid: Some(target.clone()), raid_number: raid.number, ..RunState::default() };
        self.with_trials(&raid, |trials| trials.quiet = false);
        self.publish(self.snapshot());
        let note = |text: String| {
            self.with_trials(&raid, |trials| {
                if !trials.notes.contains(&text) {
                    trials.notes.push(text);
                }
            });
        };
        let files = raid.setup.pipeline.steps.iter().flat_map(|step| &step.files);
        let good = files.map(|file| (file.name(), HashSet::from([file.print().to_string()]))).collect();
        let dirt = Mutex::new(Dirt { good, ..Dirt::default() });
        let result = guarded(|| self.attack_all(&raid, &dirt));
        // Normally the last run on good data takes care of most of this.
        let left = lock(&dirt).notes(&raid.silent(), &lock(&self.notebook).files);
        left.into_iter().for_each(note);
        // However it ended, nothing of it stays.
        let swept = raid.setup.own.sweep(&raid.word).context("Can't throw away the copies of the database");
        if let (true, Err(error)) = (raid.shift.cancelled(), &swept) {
            // Whoever stops something doesn't get to see an error.
            note(format!("{error:#}. I'll try that again the next time."));
        }
        let run = self.finish(raid.shift, started);
        // Whatever an interrupted query says isn't news.
        if run.stopped { Ok(run) } else { result.and(swept).map(|()| run) }
    }

    fn with_trials(&self, raid: &Raid, change: impl FnOnce(&mut Trials)) {
        change(lock(&self.trials).entry(raid.node().id.clone()).or_default());
    }

    /// Fails when someone changed a step since the raid began, also in gremlin.yml. The answer is whether someone saved a file
    /// of a dbt project since the last time, even if nothing comes out in another way.
    fn unless_edited(&self, raid: &Raid) -> Result<bool> {
        let settings = self.settings(&raid.setup, raid.setup.pipeline.dbt.is_some());
        let mut seen = lock(&raid.seen);
        let last = seen.as_ref().unwrap_or(&raid.setup.pipeline);
        let loaded = self.reread(&settings, last);
        let now = match loaded {
            Ok(mut now) => {
                let notebook = lock(&self.notebook);
                now.compare(&self.root, &notebook.traces, &notebook.files);
                now
            }
            // Someone is in the middle of something in gremlin.yml. The steps still do what they did.
            Err(_) if raid.order.is_none() => self.now(&raid.setup, raid.steps.first().copied().unwrap_or_default()).pipeline,
            Err(_) => bail!(EDITED),
        };
        raid.unless_edited(&settings, &now)?;
        let saved = now.dbt.as_ref().zip(last.dbt.as_ref()).is_some_and(|(now, last)| now.is_saved_since(last));
        *seen = Some(now);
        Ok(saved)
    }

    /// `dirt` ends up with what's still about broken data outside the database.
    fn attack_all(&self, raid: &Raid, dirt: &Mutex<Dirt>) -> Result<()> {
        let (project, target, shift) = (&*raid.project, raid.node(), &raid.shift);
        let [good, control, trial] = raid.setup.own.copies();
        good.copy(&raid.setup.own, &raid.word, |halt| shift.on_stop(vec![halt]))?;
        let stage = Stage {
            raid,
            runner: self,
            good,
            control,
            trial,
            habits: Mutex::default(),
            waits: Mutex::default(),
            slow: Mutex::default(),
            still: Mutex::default(),
            dirt,
        };
        let (whole, mut restless, mut remarks) = (raid.raw.good(), Restless::default(), raid.remarks.clone());
        let Some(mut first) = stage.play(&stage.control, &whole, &restless)? else { return Ok(()) };
        self.step_done();
        let Some(mut second) = stage.play(&stage.trial, &whole, &restless)? else { return Ok(()) };
        // After a stroke of bad luck in one of these, it would look as if nothing after it ever works.
        let unlucky = |one: &Played, other: &Played| one.round.bad_luck(&other.round).or(other.round.bad_luck(&one.round)).cloned();
        let mut lost = None;
        if let Some(alarm) = unlucky(&first, &second) {
            let at_first = first.round.bad_luck(&second.round).is_some();
            let (place, played, other) = if at_first { (&stage.control, &mut first, &second) } else { (&stage.trial, &mut second, &first) };
            lock(&stage.slow).extend(other.unread.iter().cloned());
            let Some(again) = stage.play(place, &whole, &restless)? else { return Ok(()) };
            lost = Some(std::mem::replace(played, again).round);
            if let Some(alarm) = unlucky(played, other) {
                bail!(
                    "Something goes wrong now and then, also without me, so I can't tell what an attack does.{}",
                    reason(project, &alarm)
                );
            }
            remarks.push(format!("Something went wrong once, also without me.{}", reason(project, &alarm)));
        }
        lock(&stage.slow).extend(first.unread.into_iter().chain(second.unread));
        let mute = first.mute && second.mute;
        let (mut control, mut second) = (first.round, second.round);
        let line: Vec<usize> = {
            let slow = lock(&stage.slow);
            raid.line.iter().copied().filter(|i| !slow.contains(&project.nodes[*i].id)).collect()
        };
        if line.is_empty() && !raid.line.is_empty() {
            bail!("Everything after {} takes too long to read through, so I can't tell what an attack does to it.", target.name);
        }
        let moving = restless.learn(&control, &second);
        restless.settle();
        // Both runs are still there. Now that it's clear what changes by itself, look again without that, also at
        // whether the rest of the rows stays the same.
        for (place, round) in [(&stage.control, &mut control), (&stage.trial, &mut second)] {
            for node in project.nodes.iter().filter(|node| moving.contains(&node.id)) {
                let Some(name) = name_of(node) else { continue };
                let again = place.with(|client| {
                    shift.on_stop(vec![postgres::halt(place.server(), std::slice::from_ref(client))]);
                    digest(client, &place.reads, &name.sql(), &restless.columns(&node.id), Some(PATIENCE * 3))
                });
                round.looks.entry(node.id.clone()).or_default().digest = again.ok();
            }
        }
        restless.learn(&control, &second);
        control.also(second);
        if let Some(mut lost) = lost {
            // It can happen again during an attack.
            lost.fill_in(&control);
            control.also(lost);
        }
        let why = || control.alarms.iter().find(|alarm| alarm.stops).map(|alarm| reason(project, alarm)).unwrap_or_default();
        if !line.is_empty() && control.broken(project, &line).len() == line.len() {
            bail!("Nothing after {} works when I run it again with the same data, so there's nothing to break.{}", target.name, why());
        }
        // Something outside the project can also read the raw table itself. Then there's nothing in between, apart from its checks.
        if line.is_empty() && mute {
            bail!("dbt never gets to the checks on {}, not even with good data, so I can't tell what they'd notice.{}", target.name, why());
        }
        lock(&stage.still).clear();
        self.step_done();

        let silent = raid.silent();
        let only_dbt = raid.setup.pipeline.only_dbt();
        let makers = match &raid.order {
            Some(_) if only_dbt => "models",
            Some(_) => "steps or models",
            None => "steps",
        };
        let kept = format!(
            "When nothing came in, everything after {} stayed the same. That's what happens when the {makers} there keep what they got in earlier runs. Then I only break rows that they've seen before, and new ones with the same mistakes can still get through.",
            target.name
        );
        let notes = |control: &Round, restless: &Restless, blind: &BTreeSet<(Way, String)>, remarks: &[String], left: usize| {
            let (broken, red) = (control.broken(project, &line), control.always_red(project));
            let list = |start: &str, names: &[String]| (!names.is_empty()).then(|| format!("{start}: {}.", names.join(", ")));
            let broken: Vec<String> = broken.into_iter().map(str::to_string).collect();
            let slow = names(project, &lock(&stage.slow));
            let out = (!silent.is_empty()).then(|| {
                format!(
                    "I can't see what {} does, because it didn't write in any table so far. It really ran every time, also with broken data. If it sends something out, add \"only: release\" to it in gremlin.yml.",
                    silent.join(", ")
                )
            });
            let late = (left > 0).then(|| format!("There was no time for {left} more attack{}.", if left == 1 { "" } else { "s" }));
            list("Left out, because it doesn't work without the gremlin either", &broken)
                .into_iter()
                .chain(list("Left out, because it takes too long to read through", &slow))
                .chain(list("Already failing on the good data, so these can't notice anything new", &red))
                .chain(restless.notes(project, "an attack"))
                .chain(raid.blind_spots(blind))
                .chain(remarks.iter().cloned())
                .chain(out)
                .chain(late)
                .collect::<Vec<_>>()
        };
        let judge = |control: &mut Round, restless: &Restless, round: &Round| {
            // Nobody knows what's in these, so nobody can say that they changed.
            control.looks.retain(|id, _| !lock(&stage.slow).contains(id));
            attack::judge(project, &target.id, control, restless, round)
        };

        // What people have to know when they read the results, unless something else was in the way.
        let blind_in = |why: &Option<String>, verdict: &Verdict| -> Vec<(Way, String)> {
            let ways = verdict.blind.iter().filter(|_| *why == verdict.doubt);
            ways.map(|(id, way)| (way.clone(), id.clone())).collect()
        };
        let (mut rounds, mut blind, mut left) = (Vec::new(), BTreeSet::new(), 0);
        for (index, attack) in raid.attacks.iter().enumerate() {
            if raid.until.is_some_and(|until| Instant::now() > until) {
                left = raid.attacks.len() - index;
                self.with_trials(raid, |trials| trials.notes = notes(&control, &restless, &blind, &remarks, left));
                break;
            }
            stage.watch(None)?;
            let damage = stage.good.with(|client| raid.raw.plan(client, &stage.good.reads, attack))?;
            let played = if damage.is_any() { stage.play(&stage.trial, &damage, &restless)? } else { None };
            if shift.cancelled() {
                break;
            }
            self.unless_edited(raid)?;
            let verdict = played.as_ref().map_or_else(Verdict::nothing, |played| judge(&mut control, &restless, &played.round));
            let why = played.as_ref().and_then(|played| stage.unclear(played, &verdict));
            blind.extend(blind_in(&why, &verdict));
            let same = why.is_none() && verdict.outcome == Outcome::Harmless && verdict.far.is_empty();
            // Without any rows there, nobody kept them.
            let rows = verdict.nodes.iter().any(|(id, fate)| *id != target.id && fate.rows > Some(0));
            if attack.trick == Trick::Nothing && damage.is_any() && same && rows {
                remarks.push(kept.clone());
            }
            // That's worth knowing, also when it's clear what came of it.
            let odd = played.as_ref().and_then(|played| played.odd.clone()).filter(|odd| why.is_none() && !remarks.contains(odd));
            remarks.extend(odd);
            let unread = played.as_ref().map(|played| &played.unread).filter(|unread| why.is_none() && !unread.is_empty());
            if let Some(unread) = unread {
                let names = names(project, unread).join(", ");
                remarks.push(format!(
                    "It took too long to read through {names} after \"{}\", so I can't tell what that did there.",
                    attack.text
                ));
            }
            let notes = notes(&control, &restless, &blind, &remarks, 0);
            if let Some(why) = why {
                self.unsure(&target.id, attack, why, raid.number, notes);
            } else {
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
                let details = stage.details(&report, &damage, &restless);
                if shift.cancelled() {
                    break;
                }
                self.report(report, details, notes);
            }
            rounds.extend(played.map(|played| (attack, played)));
            self.step_done();
        }
        if shift.cancelled() || rounds.is_empty() {
            return Ok(());
        }

        // Whatever the steps leave behind outside the database, such as a file, is about good data again after this.
        // And something that only changes once a minute may have stayed the same at first. Before anyone gets the
        // blame for that, look once more.
        let Some(last) = stage.play(&stage.trial, &whole, &restless)? else { return Ok(()) };
        self.unless_edited(raid)?;
        let mut last = last.round;
        for alarm in last.alarms.iter().filter(|alarm| alarm.check.is_none() && !control.expects(alarm)) {
            remarks.push(format!("Something goes wrong now and then, also without me.{}", reason(project, alarm)));
        }
        last.fill_in(&control);
        let surprises = restless.learn(&control, &last);
        if control.also(last) || !surprises.is_empty() {
            let again = rounds.iter().map(|(attack, played)| {
                let verdict = judge(&mut control, &restless, &played.round);
                (attack, stage.unclear(played, &verdict), verdict)
            });
            let again: Vec<_> = again.collect();
            blind = again.iter().flat_map(|(_, why, verdict)| blind_in(why, verdict)).collect();
            self.with_trials(raid, |trials| {
                for (attack, why, verdict) in again {
                    trials.revise(attack, raid.number, verdict, why, &surprises);
                }
                trials.notes = notes(&control, &restless, &blind, &remarks, left);
            });
        }
        let all = attack::attacks(&raid.raw.columns());
        self.with_trials(raid, |trials| {
            trials.quiet = trials.is_quiet(&all, &raid.basis);
            if trials.quiet {
                trials.notes.retain(|note| *note != kept);
                trials.notes.push(format!(
                    "Whatever I did, nothing after {} changed, so this says nothing about your checks. That's what happens when {makers} only take rows that they haven't seen before{}.",
                    target.name,
                    if only_dbt { "" } else { ", or when they fill that table again themselves" }
                ));
            }
        });
        Ok(())
    }
}

fn names(project: &Project, ids: &BTreeSet<String>) -> Vec<String> {
    ids.iter().filter_map(|id| project.node(id)).map(|node| node.name.clone()).collect()
}

impl Stage<'_> {
    /// From here on, stopping interrupts this crew, and whatever reads the good copy. That's only one thing at a time, so
    /// it's always the same connection.
    fn watch(&self, crew: Option<&Crew>) -> Result<()> {
        self.good.with(|client| {
            let good = postgres::halt(self.good.server(), std::slice::from_ref(client));
            self.raid.shift.on_stop(crew.map(Crew::halt).into_iter().chain([good]).collect());
            Ok(())
        })
    }

    /// One round, from the start. None when someone stopped it.
    fn play(&self, place: &Own, damage: &Damage, restless: &Restless) -> Result<Option<Played>> {
        for _ in 0..TRIES {
            let played = self.play_once(place, damage, restless)?;
            if !played.as_ref().is_some_and(|played| played.torn) {
                return Ok(played);
            }
        }
        bail!(EDITED)
    }

    /// Fills the raw table in a new copy, and runs everything after the load.
    fn play_once(&self, place: &Own, damage: &Damage, restless: &Restless) -> Result<Option<Played>> {
        let (raid, target) = (self.raid, self.raid.node());
        let (setup, shift) = (&raid.setup, &raid.shift);
        place.copy(&self.good, &raid.word, |halt| shift.on_stop(vec![halt]))?;
        let mut crew = Crew::new(place)?;
        self.watch(Some(&crew))?;
        place.lead_back(&mut crew.clients[0], &setup.own)?;
        let start = place.catalog(&mut crew.clients[0])?;
        let refused = self.good.with(|from| raid.raw.deliver(from, &mut crew.clients[0], damage))?;
        let mut played = Played::default();
        if let Some(why) = refused {
            // The whole load is taken back, so everything stays the way it was.
            let message = Some(setup.secrets.hide(&why));
            played.round.alarms.push(Alarm { node: target.id.clone(), stops: true, message, ..Alarm::default() });
            let all = raid.watched().into_iter().chain(raid.after());
            played.round.looks = all.map(|node| (node.id.clone(), self.untouched(node))).collect();
            return Ok(Some(played));
        }

        let steps = raid.steps();
        let filled = place.catalog(&mut crew.clients[0])?;
        // A trigger can write in more than one table.
        let mut written = compare(&start, &filled).written;
        written.insert(raid.raw.name.clone());
        let due = crew.hit(&raid.project, |_| false, (&with_views(&written, &filled), &BTreeSet::new()), false);
        crew.due.extend(due);
        let mut blocked = self.check(&mut crew, &steps, false, damage, &mut played)?;
        // The step that had its turn last.
        let mut last = setup.pipeline.loads(target).last().copied().unwrap_or_default();
        // These didn't get their turn, or didn't get to the end.
        let mut left: Vec<&Step> = Vec::new();
        // And neither did these, although dbt itself did.
        let mut waiting: HashSet<&str> = HashSet::new();
        for (i, step) in steps.iter().enumerate() {
            if shift.cancelled() {
                return Ok(None);
            }
            let usual = lock(&self.habits).get(&step.name).map(|usual| usual.time);
            if !blocked && damage.is_any() && usual.is_none() {
                // There's nothing to compare it with, and it could even go on forever.
                played.new = Some(step.name.clone());
                blocked = true;
            }
            if blocked {
                left.push(step);
                continue;
            }
            last = raid.steps[i];
            let limit = usual.map(|usual| usual * 10 + EXTRA);
            let (in_dbt, tested) = (step.work == Work::Dbt, setup.pipeline.follows_dbt(step));
            // dbt only leaves something behind in a folder of Gremlin's own.
            if damage.is_any() && !in_dbt {
                lock(self.dirt).steps.insert(step.name.clone());
            }
            let order = raid.order.clone().filter(|_| in_dbt).unwrap_or_default();
            let turn = Turn { setup, at: raid.steps[i], output: &Output::default(), shift, limit, order: &order, tell: &|_| {} };
            let act = self.runner.act(&turn, &mut crew, |now, _| raid.unless_edited(&now.settings, &now.pipeline))?;
            if !act.marks.is_empty() {
                lock(self.dirt).add(&step.name, damage.is_any(), &act.marks, &lock(&self.runner.notebook).files);
                self.runner.save()?;
            }
            self.watch(Some(&crew))?;
            if in_dbt {
                if shift.cancelled() {
                    return Ok(None);
                }
                if self.runner.unless_edited(raid)? {
                    return Ok(Some(Played { torn: true, ..Played::default() }));
                }
            }
            if act.late {
                let who = if setup.pipeline.only_dbt() { "dbt".into() } else { format!("The step {}", step.name) };
                played.late.get_or_insert(format!("{who} took far longer than with good data, so I stopped it."));
            }
            if let Some(why) = &act.failed {
                let mine = |node: &&Node| made_by(node, &step.name) && node.kind != Kind::Origin;
                let first = raid.line.iter().map(|i| &raid.project.nodes[*i]).find(mine);
                let node = first.or_else(|| raid.project.nodes.iter().find(mine)).unwrap_or(target).id.clone();
                // A view only shows what another step did.
                let filled = |name: &Name| act.after.get(name).is_none_or(postgres::Thing::has_rows);
                let changed = |node: &&Node| {
                    let name = name_of(node).filter(|name| act.change.written.contains(name) || act.change.gone.contains(name));
                    name.is_some_and(|name| filled(&name))
                };
                played.round.alarms.push(Alarm {
                    node,
                    step: Some(step.name.clone()),
                    stops: true,
                    message: Some(act.secrets.hide(why)),
                    changed: raid.project.nodes.iter().filter(changed).map(|node| node.id.clone()).collect(),
                    ..Alarm::default()
                });
                // Nobody looks any more at what it did until then.
                let due = crew.hit(&raid.project, |node| raid.makes(step, node), (&act.touched, &act.change.gone), tested);
                crew.due.extend(due);
                left.push(steps[i]);
                blocked = true;
                continue;
            }
            played.round.done.insert(step.name.clone());
            if !shift.cancelled() {
                if !damage.is_any() {
                    lock(self.dirt).steps.remove(&step.name);
                    self.learn(step, &act);
                } else if !in_dbt {
                    played.odd = played.odd.take().or_else(|| self.odd(step, &act, damage));
                }
            }
            let due = crew.hit(&raid.project, |node| raid.makes(step, node), (&act.touched, &act.change.gone), tested);
            crew.due.extend(due);
            let stopped = in_dbt && self.hear(&act, &mut crew, &mut played);
            let missing = raid.line.iter().map(|i| &raid.project.nodes[*i]).filter(|node| !act.report.is_fine(&node.id));
            waiting.extend(missing.map(|node| node.id.as_str()));
            blocked = self.check(&mut crew, &steps[i + 1..], false, damage, &mut played)? || stopped;
        }
        if !blocked && !shift.cancelled() {
            self.check(&mut crew, &[], true, damage, &mut played)?;
        }
        if shift.cancelled() {
            return Ok(None);
        }
        played.round.waiting.append(&mut crew.due);
        // Whatever still has to be made, and what's made from that. A step without a table knows best itself whether it had its turn.
        let project = &raid.project;
        for node in project.nodes.iter().filter(|node| left.iter().any(|step| made_by(node, &step.name))) {
            waiting.insert(&node.id);
            let after = project.after(&node.id).into_iter().map(|i| &project.nodes[i]);
            waiting.extend(after.filter(|node| node.kind != Kind::Step).map(|node| node.id.as_str()));
        }
        (played.round.looks, played.unread) = self.look(&mut crew, &start, &waiting, restless)?;
        // What the gremlin finds there with good data is no measure for anything.
        if damage.is_any() {
            self.elsewhere(blocked.then_some(last), &mut played.round);
        }
        Ok((!shift.cancelled()).then_some(played))
    }

    /// Nobody wrote in this one, so it's still what the last run of the factory made of it.
    fn untouched(&self, node: &Node) -> Look {
        let rows = lock(&self.runner.states).get(&node.id).and_then(|state| state.rows);
        Look { held: true, rows, ..Look::default() }
    }

    /// Adds what a trial doesn't show. `last` is the step after which everything stopped, if it did.
    fn elsewhere(&self, last: Option<usize>, round: &mut Round) {
        let raid = self.raid;
        let watched: HashSet<&str> = raid.watched().into_iter().map(|node| node.id.as_str()).collect();
        // Nothing here writes in these, or it had its turn before the broken data got there.
        let still = |node: &&Node| raid.shows(node) && (!watched.contains(node.id.as_str()) || raid.early.contains(&node.id));
        for node in raid.after().filter(still) {
            round.looks.insert(node.id.clone(), self.untouched(node));
        }
        // When nothing stops, the others get their turn as well, and so does the next run.
        let turn = |(step, way): &&(usize, Way)| last.is_none_or(|last| *step <= last && way.when != When::Next);
        let ways = raid.ways.iter().map(|(id, ways)| (id.clone(), ways.iter().filter(turn).map(|(_, way)| way.clone()).collect()));
        round.ways = ways.collect();
        round.live.clone_from(&raid.live);
    }

    /// Remembers what a step does with good data.
    fn learn(&self, step: &Step, act: &Act) {
        let (time, writes) = (Duration::from_millis(act.ms), &act.change.written);
        let mut habits = lock(&self.habits);
        let new = || Habit { time, undone: act.undone, writes: writes.clone() };
        let usual = habits.entry(step.name.clone()).or_insert_with(new);
        usual.time = usual.time.max(time);
        usual.undone = usual.undone.max(act.undone);
        usual.writes.retain(|name| writes.contains(name));
    }

    /// What a step did with broken data that it never does with good data, although it says that all is well. Many programs
    /// go on after an error, and then the old rows are still there.
    fn odd(&self, step: &Step, act: &Act, damage: &Damage) -> Option<String> {
        let habits = lock(&self.habits);
        let usual = habits.get(&step.name)?;
        let missed: Vec<String> = usual.writes.difference(&act.change.written).map(Name::to_string).collect();
        let what = if act.undone > usual.undone {
            "Postgres took back something that it did".into()
        } else if damage.arrives() && !missed.is_empty() {
            format!("it left {} alone, where it writes every other time", missed.join(", "))
        } else {
            return None;
        };
        Some(format!(
            "The step {} ended as if all was well, but {what}. If something went wrong there, nobody hears about it. Let the step end with an error then: psql does that with -v ON_ERROR_STOP=1.",
            step.name
        ))
    }

    /// Why nobody can tell what came of an attack, if that's so.
    fn unclear(&self, played: &Played, verdict: &Verdict) -> Option<String> {
        if played.late.is_some() {
            return played.late.clone();
        }
        // The broken data can be in what nobody could read.
        if !played.unread.is_empty() && verdict.reached.is_empty() {
            return Some(format!("It took too long to read through {} after this.", names(&self.raid.project, &played.unread).join(", ")));
        }
        let new = || {
            let step = played.new.as_ref()?;
            Some(format!(
                "The step {step} never gets to the end with good data, so I didn't try it with this. Nobody knows what it would do."
            ))
        };
        let odd = played.odd.clone().filter(|_| verdict.outcome == Outcome::Harmless);
        // When something is at the end of the line already, it doesn't matter what that step would do.
        odd.or_else(|| new().filter(|_| verdict.reached.is_empty())).or_else(|| verdict.doubt.clone())
    }

    /// Runs the checks that can have a look now. Returns whether one of them stops the rest.
    fn check(&self, crew: &mut Crew, later: &[&Step], last: bool, damage: &Damage, played: &mut Played) -> Result<bool> {
        let raid = self.raid;
        let ready = crew.ready(&raid.project, |name| comes(later, |step| raid.traces.get(step), name), last);
        let own = crew.own;
        let found = spread(&mut crew.clients, &ready, |client, (node, check)| {
            let key = (node.id.clone(), check.id.clone());
            let usual = lock(&self.waits).get(&key).copied().or(damage.is_any().then_some(Duration::ZERO));
            let limit = usual.map(|usual| usual * 10 + EXTRA);
            let started = Instant::now();
            let answer = ask(client, own, check, &raid.setup.secrets, limit);
            let time = started.elapsed();
            if !damage.is_any() && answer.is_ok() {
                let mut waits = lock(&self.waits);
                let usual = waits.entry(key).or_default();
                *usual = time.max(*usual);
            }
            let late = answer.is_err() && limit.is_some_and(|limit| time >= limit);
            (answer, late)
        });
        // Then their answers say nothing about the data.
        if crew.clients.iter().any(Client::is_closed) {
            bail!("Postgres broke off the connection while the checks were looking");
        }
        let mut stopped = false;
        for ((node, check), (result, late)) in ready.into_iter().zip(found) {
            // When it looks again, only the last answer counts.
            let alarms = &mut played.round.alarms;
            alarms.retain(|alarm| alarm.node != node.id || alarm.check.as_ref() != Some(&check.id));
            let stops = stops(check, &result);
            let (failures, message) = match result {
                Ok(0) => continue,
                Ok(n) => (Some(n), None),
                Err(why) => (None, Some(why)),
            };
            alarms.push(Alarm { node: node.id.clone(), check: Some(check.id.clone()), stops, failures, message, ..Alarm::default() });
            stopped |= stops;
            if late {
                let why = format!("The check {} on {} took far longer than with good data, so I stopped it.", check.name, node.name);
                played.late.get_or_insert(why);
            }
        }
        Ok(stopped)
    }

    /// What there is to see after a round, and what took too long to read. `start` is what was there when it began, and
    /// `waiting` are the machines that weren't made again.
    fn look(
        &self,
        crew: &mut Crew,
        start: &Catalog,
        waiting: &HashSet<&str>,
        restless: &Restless,
    ) -> Result<(BTreeMap<String, Look>, BTreeSet<String>)> {
        let (raid, own) = (self.raid, crew.own);
        let after = own.catalog(&mut crew.clients[0])?;
        // What just made it the first time shouldn't be blamed on the gremlin later.
        let limit = if own.name == self.control.name { PATIENCE } else { PATIENCE * 3 };
        let (nodes, slow) = (raid.watched(), lock(&self.slow).clone());
        let unread = Mutex::new(BTreeSet::new());
        let looks = spread(&mut crew.clients, &nodes, |client, node| -> Result<Option<Look>> {
            // The raw table itself is always the new one.
            let waits = waiting.contains(node.id.as_str()) && node.id != raid.node().id;
            let Some(name) = name_of(node) else {
                return Ok(Some(Look { built: !waits, held: waits, digest: Some(Digest::default()), ..Look::default() }));
            };
            let version = |catalog: &Catalog| catalog.get(&name).filter(|thing| thing.has_rows()).map(|thing| thing.version.clone());
            let never = !start.contains_key(&name) && !after.contains_key(&name);
            if waits && (never || version(start).is_some() && version(start) == version(&after)) {
                return Ok(Some(self.untouched(node)));
            }
            if slow.contains(&node.id) {
                // Nobody knows what's in there, only whether a step got to it.
                return Ok(Some(Look { built: !waits, ..Look::default() }));
            }
            let found = digest(client, &own.reads, &name.sql(), &restless.columns(&node.id), Some(limit)).and_then(|found| {
                let was = if waits { self.was(node, &name, restless)? } else { None };
                Ok(Look { built: !waits, digest: Some(found), was, ..Look::default() })
            });
            match found {
                Ok(look) => Ok(Some(look)),
                Err(_) if raid.shift.cancelled() => Ok(None),
                Err(error) if postgres::is_objection(&error) || postgres::is_forbidden(&error) => {
                    Ok(Some(Look { built: !waits, ..Look::default() }))
                }
                // Too slow to know. That's not the same as broken.
                Err(error) if !postgres::is_refusal(&error) => {
                    lock(&unread).insert(node.id.clone());
                    Ok(None)
                }
                Err(error) => Err(error.context(format!("Can't look into {}", node.name))),
            }
        });
        let looks: Vec<Option<Look>> = looks.into_iter().collect::<Result<_>>()?;
        let looks = nodes.iter().zip(looks).filter_map(|(node, look)| Some((node.id.clone(), look?))).collect();
        Ok((looks, unread.into_inner().unwrap_or_else(|e| e.into_inner())))
    }

    /// What was in a table when the raid began. People still see that when a step didn't get to it.
    fn was(&self, node: &Node, name: &Name, restless: &Restless) -> Result<Option<Digest>> {
        // Held until the end, so that only one of these reads at a time.
        let mut still = lock(&self.still);
        if let Some(known) = still.get(&node.id) {
            return Ok(known.clone());
        }
        let own = &self.good;
        let found = match own.with(|client| digest(client, &own.reads, &name.sql(), &restless.columns(&node.id), Some(PATIENCE * 3))) {
            Ok(found) => Some(found),
            // Nobody could read it then either.
            Err(error) if postgres::is_objection(&error) || postgres::is_forbidden(&error) => None,
            Err(error) => return Err(error),
        };
        still.insert(node.id.clone(), found.clone());
        Ok(found)
    }

    /// Collects the evidence while the broken tables are still there. What can't be shown is left out.
    fn details(&self, report: &Report, damage: &Damage, restless: &Restless) -> Details {
        let (raid, verdict) = (self.raid, &report.verdict);
        let (good, control, trial) = (&self.good, &self.control, &self.trial);
        let sample = self.watch(None).and_then(|()| good.with(|client| Ok(damage.sample(client, &good.reads)))).ok().flatten();
        let both = |work: &mut dyn FnMut(postgres::Reader, postgres::Reader) -> Result<()>| {
            control.with(|before| {
                trial.with(|now| {
                    let halt = |client: &Client| postgres::halt(control.server(), std::slice::from_ref(client));
                    raid.shift.on_stop(vec![halt(before), halt(now)]);
                    work((before, &control.reads), (now, &trial.reads))
                })
            })
        };
        let mut changes = Vec::new();
        for node in shown(&raid.project, raid.node(), &verdict.reached).into_iter().take(4) {
            let fate = verdict.nodes.get(&node.id).filter(|fate| fate.state == State::Broken && fate.readable);
            let Some((fate, name)) = fate.zip(name_of(node)) else { continue };
            if fate.before.max(fate.rows).is_none_or(|rows| rows > COMPARABLE) {
                continue;
            }
            let _ = both(&mut |before, now| {
                let change = examples(&node.id, &name.sql(), before, now, &restless.columns(&node.id))?;
                // A very small difference in a fraction doesn't show.
                if !(change.before.rows.is_empty() && change.now.rows.is_empty()) {
                    changes.push(change);
                }
                Ok(())
            });
        }
        let mut advice = None;
        if matches!(verdict.outcome, Outcome::Missed | Outcome::TooLate) {
            let _ = both(&mut |good, bad| {
                advice = Some(super::advice::advice(raid, &self.runner.root, raid.in_dbt(&trial.name), report, good, bad));
                Ok(())
            });
        }
        Details { sample, changes, advice }
    }
}
