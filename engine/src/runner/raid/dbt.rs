//! What's different about a raid on a dbt project: dbt builds everything after the raw table, and says itself what came of it.

use super::*;
use crate::{
    dbt::{BUILD, Manifest, is_hook},
    runner::advice::InDbt,
};

/// Why the gremlin can't break this one.
pub(super) fn unbreakable(node: &Node) -> String {
    let name = &node.name;
    match node.kind {
        Kind::Source if node.makers.is_empty() => format!("Nothing uses {name}, so Gremlin doesn't copy it."),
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
    /// What it takes to write a test for the raw table, once dbt has worked in this database. None for someone's own code.
    pub(super) fn in_dbt(&self, database: &str) -> Option<InDbt<'_>> {
        let (dbt, node) = (self.setup.pipeline.dbt.as_ref()?, self.node());
        let (source, table) = dbt.manifest.sources.get(&node.id)?;
        Some(InDbt {
            project: &self.project,
            manifest: &dbt.manifest,
            file: node.listed.as_deref(),
            source: (source, table),
            arguments: dbt.takes_arguments(database),
        })
    }

    /// Whether there are checks on the raw table that this says nothing about, and none that it does.
    fn is_silent(&self, report: &crate::dbt::Report) -> bool {
        let target = &self.node().id;
        let all = self.project.nodes.iter().flat_map(|node| node.checks.iter().map(move |check| (node, check)));
        let mut about = all.filter(|(node, check)| node.id == *target || check.needs.contains(target)).peekable();
        let had_a_turn = |(node, check): (&Node, &Check)| {
            let state = report.checks.get(&(node.id.clone(), check.id.clone()));
            state.is_some_and(|state| state.status != CheckStatus::Waiting)
        };
        about.peek().is_some() && !about.any(had_a_turn)
    }
}

impl Runner {
    /// Finds out what dbt has to build again every time.
    pub(super) fn with_dbt(&self, raid: &mut Raid, manifest: &Manifest) -> Result<()> {
        let project = raid.project.clone();
        let node = &project.nodes[raid.target];
        let after = project.after(&node.id);
        let hidden = |node: &Node| node.kind == Kind::Ephemeral || node.error.is_some();
        if after.iter().all(|i| hidden(&project.nodes[*i])) {
            bail!("Nothing shows what's in {}, so breaking it changes nothing.", node.name);
        }
        let stored = |node: &Node| node.relation.is_some() && node.error.is_none();
        // When dbt doesn't get to something, people keep seeing what was there before. Here that has to be what this version of the
        // project makes: a table that's going to be a view would still keep broken data out.
        let states = lock(&self.states).clone();
        for node in [node].into_iter().chain(attack::inputs(&project, &node.id)).chain(after.iter().map(|i| &project.nodes[*i])) {
            match states.get(&node.id).map(|state| state.status) {
                Some(Status::Changed) => {
                    bail!("{} has changed. Run the factory first, so the gremlin works with the new version.", node.name)
                }
                Some(Status::New) if stored(node) => bail!("{} isn't there yet. Run the factory first.", node.name),
                _ => {}
            }
        }
        raid.raw.copied = manifest.raw().into_iter().map(|(_, name)| name).collect();
        raid.line = after.iter().copied().filter(|i| stored(&project.nodes[*i])).collect();
        // A materialized view has rows of its own.
        let live = |node: &&Node| node.kind == Kind::View && is_set(node, "materialized", "view");
        raid.live = after.iter().map(|i| &project.nodes[*i]).filter(live).map(|node| node.id.clone()).collect();
        raid.remarks = remarks(&project, &after, manifest);
        // Otherwise an incremental table keeps the rows that it has, and hardly gets to see the broken ones.
        let request = RunRequest { node: Some(node.id.clone()), downstream: true, full_refresh: true, ..RunRequest::default() };
        raid.order = Some(choose(&project, &states, &request));
        Ok(())
    }
}

/// What people should know when they read the results.
fn remarks(project: &Project, after: &[usize], manifest: &Manifest) -> Vec<String> {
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
    let unknown = |node: &&Node| !manifest.nodes.iter().any(|known| known.id == node.id);
    let filled = names(project.nodes.iter().filter(unknown))
        .map(|names| format!("dbt doesn't say what goes into {names}, so I can't tell what an attack does there."));
    let loose = names(project.nodes.iter().filter(|node| node.kind == Kind::Step && !is_hook(node)))
        .map(|names| format!("dbt doesn't say which table {names} is about, so I leave that test out."));
    anew.into_iter().chain(hidden).chain(filled).chain(loose).collect()
}

impl Stage<'_> {
    /// Lets dbt build everything after the raw table, and writes down what came of it. None when someone stopped it.
    pub(super) fn build(
        &self,
        crew: &mut Crew,
        start: &Catalog,
        order: &Order,
        damage: &Damage,
        restless: &Restless,
    ) -> Result<Option<Played>> {
        let raid = self.raid;
        let (setup, project) = (&raid.setup, &raid.project);
        let at = setup.pipeline.steps.iter().position(|step| step.work == Work::Dbt).context("This isn't a dbt project")?;
        let limit = lock(&self.habits).get(BUILD).map(|usual| usual.time * 10 + EXTRA);
        let turn = Turn { setup, at, output: &Output::default(), shift: &raid.shift, limit, order, tell: &|_| {} };
        let act = self.runner.act(&turn, crew, |now, _| raid.unless_edited(&now.settings, &now.pipeline))?;
        self.watch(Some(crew))?;
        if raid.shift.cancelled() {
            return Ok(None);
        }
        if self.runner.unless_edited(raid)? {
            return Ok(Some(Played { mixed: true, ..Played::default() }));
        }

        let mut played = Played { mute: raid.is_silent(&act.report), ..Played::default() };
        let round = &mut played.round;
        let hide = |message: &Option<String>| message.as_ref().map(|message| act.secrets.hide(message));
        if act.failed.is_some() {
            let first = raid.line.first().unwrap_or(&raid.target);
            let alarm = Alarm { node: project.nodes[*first].id.clone(), step: Some(BUILD.into()), stops: true, ..Alarm::default() };
            round.alarms.push(Alarm { message: hide(&act.failed), ..alarm });
        } else {
            round.done.insert(BUILD.into());
            if !damage.is_any() {
                self.learn(&act.step, &act);
            }
        }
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
        if act.late {
            played.late = Some("dbt took far longer than with good data, so I stopped it.".into());
        }
        let built = |id: &str| act.report.machines.get(id).is_some_and(|fate| fate.status == Status::Built);
        let waiting: HashSet<&str> = raid.line.iter().map(|i| project.nodes[*i].id.as_str()).filter(|id| !built(id)).collect();
        (played.round.looks, played.unread) = self.look(crew, start, &waiting, restless)?;
        Ok((!raid.shift.cancelled()).then_some(played))
    }
}
