//! What's different about a raid when dbt has a part in it: dbt builds everything after the raw table that's in its project, and says
//! itself what came of that.

use super::*;
use crate::{
    dbt::{is_hook, is_in},
    runner::advice::InDbt,
};

/// Why the gremlin can't break this one, which is a raw table or something that dbt makes. `alone` is for a dbt project by itself.
pub(super) fn unbreakable(node: &Node, alone: bool) -> String {
    let name = &node.name;
    match node.kind {
        Kind::Source if alone && node.makers.is_empty() => format!("Nothing uses {name}, so Gremlin doesn't copy it."),
        Kind::Source => format!("{name} isn't there yet. Run the factory first."),
        Kind::Seed => format!("The gremlin only breaks raw data that comes in from somewhere else, and {name} is a file in your project."),
        _ => format!("The gremlin only breaks raw data. {name} is made from it."),
    }
}

fn names<'n>(nodes: impl IntoIterator<Item = &'n Node>) -> Option<String> {
    let names: Vec<&str> = nodes.into_iter().map(|node| node.name.as_str()).collect();
    (!names.is_empty()).then(|| names.join(", "))
}

fn is_set(node: &Node, key: &str, value: impl Into<serde_json::Value>) -> bool {
    node.config.get(key) == Some(&value.into())
}

impl Raid {
    /// Whether people can see what's in this machine, or could if it made a table. dbt also has a few that are only about others.
    pub(super) fn shows(&self, node: &Node) -> bool {
        node.relation.is_some() || !(node.kind == Kind::Exposure || self.is_in_dbt(node))
    }

    /// Whether dbt does something with the raw table that it doesn't tell. That's what a hook makes of it, or a number that a model looks up.
    pub(super) fn is_vague(&self, catalog: &Catalog) -> bool {
        let (project, pipeline) = (&self.project, &self.setup.pipeline);
        let after: HashSet<usize> = project.after(&self.node().id).into_iter().collect();
        if after.iter().any(|i| is_hook(&project.nodes[*i])) {
            return true;
        }
        let trace = pipeline.dbt_step().and_then(|step| self.traces.get(&step.name));
        let Some(dbt) = pipeline.dbt.as_ref().filter(|_| trace.is_some_and(|trace| trace.reads.contains(&self.raw.name))) else {
            return false;
        };
        // Whoever reads a view on it reads this one as well. So does whoever uses a model that's only SQL inside other ones.
        let views = with_views(&BTreeSet::from([self.raw.name.clone()]), catalog);
        let mut same: BTreeSet<String> = views.iter().map(crate::pipeline::table_id).collect();
        for node in project.nodes.iter().filter(|node| node.kind == Kind::Ephemeral) {
            if node.parents.iter().any(|id| same.contains(id)) {
                same.insert(node.id.clone());
            }
        }
        let made = |node: &Node| self.is_in_dbt(node) && node.relation.is_some() && node.parents.iter().any(|id| same.contains(id));
        let tested = |node: &Node| {
            let mut tests = node.checks.iter().filter(|check| check.dbt.is_some());
            tests.any(|test| same.contains(&node.id) || test.needs.iter().any(|id| same.contains(id)))
        };
        // One that uses it the normal way says nothing about another one that only looks something up in it.
        let names = |node: &Node| dbt.manifest.names.get(&node.id).is_some_and(|names| views.iter().any(|view| is_in(names, view)));
        let mut others = project.nodes.iter().enumerate().filter(|(i, _)| !after.contains(i)).map(|(_, node)| node);
        others.any(names) || !project.nodes.iter().any(|node| made(node) || tested(node))
    }

    /// Why nobody can tell what an attack does when only dbt uses the raw table, and doesn't say for what.
    pub(super) fn too_vague(&self) -> String {
        format!("dbt reads {}, but it doesn't say what comes of that. So I can't tell what an attack does.", self.node().name)
    }

    /// What people should know when it does use the raw table for something else as well.
    pub(super) fn also_vague(&self) -> String {
        format!("dbt doesn't say everything that it uses {} for, so an attack can do more than I see.", self.node().name)
    }

    pub(in crate::runner) fn is_in_dbt(&self, node: &Node) -> bool {
        self.setup.pipeline.is_in_dbt(node)
    }

    /// What it takes to write a test for the raw table, once dbt has worked in this database. None when there are steps of someone's
    /// own as well, because then a check in gremlin.yml looks before anything else can happen.
    pub(super) fn in_dbt(&self, database: &str) -> Option<InDbt<'_>> {
        let (dbt, node) = (self.setup.pipeline.dbt.as_ref().filter(|_| self.setup.pipeline.only_dbt())?, self.node());
        let (source, table) = dbt.manifest.sources.get(&node.id)?;
        Some(InDbt {
            project: &self.project,
            manifest: &dbt.manifest,
            file: node.listed.as_deref(),
            source: (source, table),
            arguments: dbt.takes_arguments(database),
        })
    }

    /// Whether there are checks on the raw table that dbt says nothing about, and none that anyone does.
    fn is_silent(&self, report: &crate::dbt::Report) -> bool {
        let target = &self.node().id;
        let all = self.project.nodes.iter().flat_map(|node| node.checks.iter().map(move |check| (node, check)));
        let mut about = all.filter(|(node, check)| node.id == *target || check.needs.contains(target)).peekable();
        let had_a_turn = |(node, check): (&Node, &Check)| {
            let state = report.checks.get(&(node.id.clone(), check.id.clone()));
            check.dbt.is_none() || state.is_some_and(|state| state.status != CheckStatus::Waiting)
        };
        about.peek().is_some() && !about.any(had_a_turn)
    }
}

impl Runner {
    /// Finds out what dbt has to build again every time when it does everything by itself.
    pub(super) fn with_dbt(&self, raid: &mut Raid) -> Result<()> {
        let (project, setup) = (raid.project.clone(), raid.setup.clone());
        let node = &project.nodes[raid.target];
        let after = project.after(&node.id);
        let hidden = |node: &Node| node.kind == Kind::Ephemeral || node.error.is_some() || is_hook(node);
        let vague = raid.is_vague(&lock(&self.catalog));
        if after.iter().all(|i| hidden(&project.nodes[*i])) {
            if vague {
                bail!(raid.too_vague());
            }
            bail!("Nothing shows what's in {}, so breaking it changes nothing.", node.name);
        }
        let steps = &setup.pipeline.steps;
        raid.steps = (0..steps.len()).filter(|i| steps[*i].work == Work::Dbt).collect();
        raid.order = self.order_after(raid, &raid.steps)?;
        raid.raw.copied = setup.pipeline.dbt.iter().flat_map(|dbt| dbt.manifest.raw()).map(|(_, name)| name).collect();
        raid.line = after.iter().copied().filter(|i| is_stored(&project.nodes[*i])).collect();
        // A materialized view has rows of its own.
        let live = |node: &&Node| node.kind == Kind::View && is_set(node, "materialized", "view");
        raid.live = after.iter().map(|i| &project.nodes[*i]).filter(live).map(|node| node.id.clone()).collect();
        raid.remarks = remarks(&setup.pipeline, &project, &after);
        raid.remarks.extend(vague.then(|| raid.also_vague()));
        Ok(())
    }

    /// What dbt has to build when it gets its turn among these steps. None when there's nothing for it to do.
    pub(super) fn order_after(&self, raid: &Raid, steps: &[usize]) -> Result<Option<Order>> {
        let (pipeline, project, node) = (&raid.setup.pipeline, &raid.project, raid.node());
        let Some(at) = steps.iter().position(|i| pipeline.steps[*i].work == Work::Dbt) else { return Ok(None) };
        let Some(dbt) = &pipeline.dbt else { return Ok(None) };
        let after = project.after(&node.id);
        // When dbt doesn't get to something, people keep seeing what was there before. Here that has to be what this version of the
        // project makes: a table that's going to be a view would still keep broken data out.
        let states = lock(&self.states).clone();
        let all = [node].into_iter().chain(attack::inputs(project, &node.id)).chain(after.iter().map(|i| &project.nodes[*i]));
        for node in all.filter(|node| pipeline.only_dbt() || pipeline.is_in_dbt(node)) {
            match states.get(&node.id).map(|state| state.status) {
                Some(Status::Changed) => {
                    bail!("{} has changed. Run the factory first, so the gremlin works with the new version.", node.name)
                }
                Some(Status::New) if is_stored(node) => bail!("{} isn't there yet. Run the factory first.", node.name),
                _ => {}
            }
        }
        // A step that makes a table again can take the views on it away, so dbt has to make those again too.
        let before = steps[..at].iter().filter_map(|i| raid.traces.get(&pipeline.steps[*i].name)).flat_map(|trace| &trace.writes);
        let mut chosen: BTreeSet<String> = after.iter().map(|i| project.nodes[*i].id.clone()).chain([node.id.clone()]).collect();
        for id in before.map(crate::pipeline::table_id).collect::<BTreeSet<_>>() {
            chosen.extend(project.after(&id).into_iter().map(|i| project.nodes[i].id.clone()));
        }
        if !chosen.iter().any(|id| dbt.manifest.can_choose(id)) {
            return Ok(None);
        }
        // Otherwise an incremental table keeps the rows that it has, and hardly gets to see the broken ones.
        Ok(Some(with_needs(pipeline, project, &states, chosen, true)))
    }
}

fn is_stored(node: &Node) -> bool {
    node.relation.is_some() && node.error.is_none()
}

/// What people should know about dbt's part when they read the results.
pub(super) fn remarks(pipeline: &Pipeline, project: &Project, after: &[usize]) -> Vec<String> {
    let line = || after.iter().map(|i| &project.nodes[*i]);
    let anew = names(line().filter(|node| node.kind == Kind::Incremental && !is_set(node, "full_refresh", false))).map(|names| {
        format!(
            "I let dbt build incremental tables from scratch every time. In real life {names} keeps the rows it already has, so an attack can do less there, or stay longer."
        )
    });
    let hidden = line().filter(|node| node.kind == Kind::Exposure).filter_map(|node| {
        let parts = node.parents.iter().filter_map(|id| project.node(id)).filter(|parent| parent.kind == Kind::Ephemeral);
        let parts = names(parts.filter(|parent| line().any(|node| node.id == parent.id)))?;
        Some(format!("{} uses {parts}. That's only SQL inside other models, so there's no table that shows what gets there.", node.name))
    });
    let known: HashSet<&String> = pipeline.dbt.iter().flat_map(|dbt| &dbt.manifest.nodes).map(|node| &node.id).collect();
    let in_dbt = || project.nodes.iter().filter(|node| pipeline.is_in_dbt(node));
    let filled = names(in_dbt().filter(|node| !known.contains(&node.id)))
        .map(|names| format!("dbt doesn't say what goes into {names}, so I can't tell what an attack does there."));
    let loose = names(in_dbt().filter(|node| node.kind == Kind::Step && !is_hook(node)))
        .map(|names| format!("dbt doesn't say which table {names} is about, so I leave that test out."));
    anew.into_iter().chain(hidden).chain(filled).chain(loose).collect()
}

impl Stage<'_> {
    /// Writes down what came of everything that dbt went through. The answer is whether that keeps the steps after it from going on.
    pub(super) fn hear(&self, act: &Act, crew: &mut Crew, played: &mut Played) -> bool {
        played.mute = self.raid.is_silent(&act.report);
        let round = &mut played.round;
        let hide = |message: &Option<String>| message.as_ref().map(|message| act.secrets.hide(message));
        for (id, fate) in act.report.machines.iter().filter(|(_, fate)| fate.status == Status::Error) {
            round.alarms.push(Alarm { node: id.clone(), stops: true, message: hide(&fate.message), ..Alarm::default() });
        }
        for ((id, check), state) in &act.report.checks {
            match state.status {
                CheckStatus::Failed | CheckStatus::Error => round.alarms.push(Alarm {
                    node: id.clone(),
                    check: Some(check.clone()),
                    stops: state.stops,
                    failures: state.failures,
                    message: hide(&state.message),
                    ..Alarm::default()
                }),
                CheckStatus::Waiting => drop(round.waiting.insert((id.clone(), check.clone()))),
                _ => {}
            }
        }
        // dbt's own checks have had their turn now. Any other one has nothing new to look at where dbt made nothing.
        let own = |(id, check): &(String, String)| {
            let node = self.raid.project.node(id);
            node.is_some_and(|node| node.checks.iter().any(|own| own.id == *check && own.dbt.is_none()))
        };
        crew.due.retain(own);
        let (due, held): (BTreeSet<_>, BTreeSet<_>) = std::mem::take(&mut crew.due).into_iter().partition(|(id, _)| act.report.is_fine(id));
        crew.due = due;
        round.waiting.extend(held);
        act.dbt.as_ref().is_some_and(|dbt| act.report.blame(&dbt.manifest).is_some())
    }
}
