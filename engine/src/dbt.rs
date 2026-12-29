//! A dbt project on Postgres. Gremlin doesn't imitate dbt here. It starts the dbt that someone has, in a database that it
//! made itself, and reads what dbt writes down about that.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs::{self, File},
    io::Read,
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, Sender},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail};
use postgres::{Client, IsolationLevel, Transaction};
use serde::Deserialize;
use serde_json::{Map, Value as Json};

use crate::{
    blueprint::{Blueprint, Link, PLAIN, make_all, pour},
    floor::{CheckState, CheckStatus, Purpose, Shift, Shifts, Status},
    jinja::{Relation, asked, quote_ident},
    lineage::{Said, has_name},
    pipeline::{Settings, Step, table_id},
    postgres::{self as pg, Address, Name, refused, try_all},
    process::{self, Output, Surroundings},
    project::{Check, Kind, Maker, Node, Profile, Project, Site, blank, hash, profile_file},
    runner::database_name,
    warehouse::{Column, own_folder},
};

pub mod stray;

/// The setting with a Postgres where Gremlin may make databases.
pub const BUILD_ON: &str = "GREMLIN_DB";
/// The setting that says how to start dbt, for when that isn't just "dbt".
pub const PROGRAM: &str = "GREMLIN_DBT";
/// The settings that Gremlin's own profile reads the connection from. dbt never shows what's in one that starts with
/// DBT_ENV_SECRET.
pub const HOST: &str = "GREMLIN_DBT_HOST";
pub const PORT: &str = "GREMLIN_DBT_PORT";
pub const DATABASE: &str = "GREMLIN_DBT_DATABASE";
pub const USER: &str = "GREMLIN_DBT_USER";
pub const PASSWORD: &str = "DBT_ENV_SECRET_GREMLIN_PASSWORD";

/// What the two steps of a dbt project by itself are called: the one that copies the raw data, and the one that builds.
pub const SOURCES: &str = "sources";
pub const BUILD: &str = "dbt";

/// Reading a project never takes this long, unless something is wrong.
const PATIENCE: Duration = Duration::from_secs(600);
/// This many of the last lines are shown when dbt can't read a project.
const LAST_LINES: usize = 30;
/// A command that's longer than this goes in a file. Linux takes 128 kB at most.
const LONGEST: usize = 100_000;
/// Nobody writes a model that's longer than this.
const LARGEST: u64 = 4 << 20;
/// What people see between two attempts.
const AGAIN: &str = "That isn't in there any more, so now dbt reads the whole project again.";

/// The last lines of what dbt said, without the ones where Python lists its own code. Those stay in the output.
fn last_words(said: String) -> String {
    let mut listing = false;
    let is_told = |line: &&str| {
        listing = line.starts_with("Traceback (most recent call last)") || listing && (line.is_empty() || line.starts_with(' '));
        !listing
    };
    let lines: Vec<&str> = said.lines().filter(is_told).collect();
    lines[lines.len().saturating_sub(LAST_LINES)..].join("\n")
}

/// Whether dbt complains about something that a file doesn't have any more. It remembers what it read before and only looks at what's new,
/// and it can get that wrong when two files change at once. Then it says so every time, until it reads everything again.
fn is_over(said: &str, files: &Path) -> bool {
    // Such as: Model 'model.shop.sales' (models/sales.sql) depends on a node named 'orders' which was not found.
    let parts = |line: &str| {
        let (thing, needs) = line.split_once(") depends on ")?;
        let name = needs.split_once(" named '")?.1.split('\'').next()?;
        Some((PathBuf::from(thing.rsplit_once(" (")?.1), name.to_string()))
    };
    let is_part = |c: char| c.is_alphanumeric() || c == '_';
    let has = |text: &str, name: &str| {
        text.match_indices(name).any(|(at, _)| !text[..at].ends_with(is_part) && !text[at + name.len()..].starts_with(is_part))
    };
    // A source has two names, and the file has them apart from each other.
    let has = |text: &str, names: &str| names.split('.').all(|name| has(text, name));
    // Someone else can have a say in what dbt tells, so this only looks at what can really be a file of the project.
    let is_own = |file: &PathBuf| file.components().all(|part| matches!(part, Component::Normal(_)));
    let read = |file: &Path| {
        let mut text = Vec::new();
        File::open(file).ok()?.take(LARGEST).read_to_end(&mut text).ok()?;
        Some(String::from_utf8_lossy(&text).into_owned())
    };
    let all = said.lines().filter_map(parts).filter(|(file, _)| is_own(file)).map(|(file, name)| (files.join(file), name));
    all.into_iter().any(|(file, name)| !file.is_file() || read(&file).is_some_and(|text| !has(&text, &name)))
}

/// Whether this is a dbt project on Postgres.
pub fn is_here(root: &Path) -> bool {
    root.join("dbt_project.yml").is_file() && Project::profile(&Site::workshop(root)).is_ok_and(|profile| profile.engine == "postgres")
}

/// The folder where dbt looks for profiles.yml first. That's where it starts, and people start it in either of these.
pub fn near(root: &Path, folder: &Path) -> PathBuf {
    let own = root.join(folder);
    if !own.join("profiles.yml").is_file() && root.join("profiles.yml").is_file() { root.into() } else { own }
}

/// Where dbt works: which version of the project it reads, for which target, and where everything goes that it makes.
#[derive(Clone, Debug)]
pub struct Seat {
    pub site: Site,
    /// The folder that dbt starts in. The program itself can be somewhere in there.
    pub root: PathBuf,
    /// Where the dbt project is, seen from the whole pipeline. Empty when that's the same folder.
    pub place: PathBuf,
    /// For everything that dbt writes, and for the profile that it gets from Gremlin.
    pub folder: PathBuf,
    /// The database that Gremlin makes for it.
    pub database: String,
    /// What the step is called where dbt does its work.
    pub step: String,
    /// Whether the dbt project is the whole pipeline, so Gremlin brings in the raw data. In gremlin.yml, other steps do that.
    pub alone: bool,
}

impl Seat {
    /// The files as they are now, in the database that someone builds in every day.
    pub fn workshop(root: &Path) -> Result<Self> {
        let database = database_name(root, &Project::name(root)?);
        Ok(Self::alone(Site::workshop(root), own_folder(root)?.join("dbt"), database))
    }

    /// A dbt project by itself.
    pub fn alone(site: Site, folder: PathBuf, database: String) -> Self {
        Self { root: site.root.clone(), site, place: PathBuf::new(), folder, database, step: BUILD.into(), alone: true }
    }

    /// One step of the pipeline in `root`. `files` has the version of it that this is about.
    pub fn of_step(step: &Step, root: &Path, files: &Path, folder: PathBuf, database: String) -> Self {
        let site = Site { files: files.join(&step.folder), target: step.target.clone(), ..Site::workshop(&near(root, &step.folder)) };
        Self { site, root: root.into(), place: step.folder.clone(), folder, database, step: step.name.clone(), alone: false }
    }

    /// A file of the dbt project, seen from the whole pipeline.
    fn seen(&self, file: String) -> String {
        self.place.join(file).to_string_lossy().into_owned()
    }

    /// Says what's wrong when dbt can't go to a Postgres from here.
    fn on_postgres(&self, profile: &Profile) -> Result<()> {
        let Profile { name, target, engine, .. } = profile;
        let step = &self.step;
        match engine.as_str() {
            "postgres" => Ok(()),
            "" if profile_file(&self.site.root).is_none() => bail!(
                "The step {step} needs a profiles.yml, because that says which schema dbt builds in. Put it next to dbt_project.yml, or in ~/.dbt."
            ),
            "" => bail!("The step {step} needs a profile called '{name}' in profiles.yml, on Postgres"),
            _ => bail!("The step {step} has to build on Postgres, and '{target}' in profiles.yml is on {engine}"),
        }
    }
}

/// The command that a step stands for when dbt does the work, for people to read.
pub fn run(place: &Path) -> String {
    let more = if place == Path::new("") { String::new() } else { format!(" --project-dir {}", place.display()) };
    format!("dbt build{more}")
}

/// The project the way dbt read it the last time.
#[derive(Clone, Debug)]
pub struct Dbt {
    /// How to start it.
    program: String,
    pub seat: Seat,
    pub profile: Profile,
    /// The database with the raw data. None when other steps bring that in.
    origin: Option<Address>,
    /// Where dbt looks for packages, seen from the project.
    packages: PathBuf,
    pub manifest: Arc<Manifest>,
    /// Changes when one of the files does.
    print: String,
}

/// Something that dbt knows, and where that is in the world.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    Machine(String),
    /// The machine and the check.
    Check(String, String),
}

/// What dbt wrote down about a project: every machine, and what goes into what.
#[derive(Debug, Default)]
pub struct Manifest {
    pub nodes: Vec<Node>,
    /// By the name that dbt gives everything.
    pub places: BTreeMap<String, Place>,
    /// How to point at a machine or a check on the command line, with the name that dbt gives it.
    selectors: BTreeMap<String, Vec<(String, String)>>,
    /// What's made straight from something, by the names that dbt gives everything.
    children: BTreeMap<String, Vec<String>>,
    /// The raw tables that the project also makes itself.
    shared: Vec<(String, Name)>,
    /// The raw tables that nothing in the project uses.
    pub unused: BTreeSet<String>,
    /// What the project calls its raw tables: the source, and the table in it.
    pub sources: BTreeMap<String, (String, String)>,
    /// The folder for tests that someone writes in SQL.
    pub tests: String,
    /// Every table that a machine names by itself, in small letters.
    pub names: BTreeMap<String, BTreeSet<String>>,
    /// Which dbt wrote this.
    pub written_by: String,
    pub notices: Vec<String>,
    /// Changes when something in the project would come out in another way.
    pub version: String,
}

/// What came of one thing in a run.
#[derive(Clone, Debug, Deserialize)]
pub struct Outcome {
    pub unique_id: String,
    pub status: String,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub failures: Option<u64>,
    #[serde(default)]
    pub execution_time: f64,
    /// How many rows Postgres says that it put in. Only known while dbt is working.
    #[serde(skip)]
    pub rows: Option<u64>,
}

/// What dbt is told to build.
#[derive(Clone, Debug, Default)]
pub struct Order {
    /// Only these machines. Everything if there's none.
    pub only: Option<BTreeSet<String>>,
    /// The checks on those that can't look yet, because they also need something that isn't there.
    pub without: Vec<String>,
    /// Builds incremental tables from scratch.
    pub anew: bool,
}

/// What came of a machine.
#[derive(Clone, Debug, Default)]
pub struct Fate {
    pub status: Status,
    pub ms: Option<u64>,
    pub message: Option<String>,
}

/// What came of everything that a step went through.
#[derive(Debug, Default)]
pub struct Report {
    pub machines: BTreeMap<String, Fate>,
    /// By machine and check.
    pub checks: BTreeMap<(String, String), CheckState>,
}

impl Outcome {
    /// Whether this is why dbt says that it didn't work.
    fn is_bad(&self) -> bool {
        self.fate().status == Status::Error
    }

    pub fn fate(&self) -> Fate {
        let status = match self.status.as_str() {
            "started" | "compiling" | "executing" => Status::Running,
            "skipped" => Status::Skipped,
            "success" | "pass" | "warn" | "no-op" | "reused" => Status::Built,
            // Also when only a part of it worked.
            _ => Status::Error,
        };
        let message = self.message.clone().filter(|_| status == Status::Error);
        Fate { status, ms: Some((self.execution_time * 1000.0) as u64), message }
    }

    pub fn verdict(&self, check: &Check) -> CheckState {
        let status = match self.status.as_str() {
            "started" | "compiling" | "executing" => CheckStatus::Running,
            "pass" | "success" | "no-op" | "reused" => CheckStatus::Passed,
            "fail" | "warn" => CheckStatus::Failed,
            "skipped" => CheckStatus::Waiting,
            _ => CheckStatus::Error,
        };
        // How many rows it found says enough. A unit test shows what it expected instead.
        let tells = status == CheckStatus::Error || (status == CheckStatus::Failed && self.unique_id.starts_with("unit_test."));
        CheckState {
            status,
            failures: self.failures.filter(|_| matches!(status, CheckStatus::Passed | CheckStatus::Failed)),
            message: self.message.clone().filter(|_| tells),
            stops: matches!(status, CheckStatus::Failed | CheckStatus::Error) && self.status != "warn",
            fingerprint: check.fingerprint(),
        }
    }
}

impl Report {
    /// Finds the place of everything that dbt talks about.
    pub fn of(manifest: &Manifest, outcomes: &[Outcome], covers: impl Fn(&Node) -> bool) -> Self {
        let mut report = Self::default();
        for outcome in outcomes {
            match manifest.places.get(&outcome.unique_id) {
                Some(Place::Machine(id)) => drop(report.machines.insert(id.clone(), outcome.fate())),
                Some(Place::Check(id, check)) => {
                    let node = manifest.nodes.iter().find(|node| node.id == *id);
                    let Some(own) = node.and_then(|node| node.checks.iter().find(|own| own.id == *check)) else { continue };
                    report.checks.insert((id.clone(), check.clone()), outcome.verdict(own));
                }
                None => {}
            }
        }
        // Nothing depends on a hook, but when one fails, dbt doesn't do what comes after it.
        let failed = |node: &&Node| is_hook(node) && report.is_bad(&node.id);
        // The ones at the start decide, whatever goes wrong at the end after that.
        let hook =
            manifest.nodes.iter().filter(failed).min_by_key(|node| !node.name.contains("on-run-start")).map(|node| node.name.clone());
        let hook = |node: &Node| hook.clone().filter(|name| is_hook(node) || name.contains("on-run-start"));
        // They're in the order in which data flows, so what comes before one is known by then.
        for node in manifest.nodes.iter().filter(|node| node.kind != Kind::Source && covers(node)) {
            let culprit = report.culprit(manifest, node).or_else(|| hook(node));
            let fate = match (report.machines.get(&node.id), &culprit) {
                (Some(fate), Some(name)) if fate.status == Status::Skipped => {
                    Fate { message: Some(format!("Waiting for {name}")), ..fate.clone() }
                }
                (Some(_), _) => continue,
                // dbt never says anything about what it doesn't store.
                (None, Some(name)) => Fate { status: Status::Skipped, message: Some(format!("Waiting for {name}")), ms: None },
                (None, None) if matches!(node.kind, Kind::Ephemeral | Kind::Exposure) => Fate { status: Status::Built, ..Fate::default() },
                (None, None) => Fate { status: Status::Skipped, message: Some("dbt didn't build this.".into()), ms: None },
            };
            report.machines.insert(node.id.clone(), fate);
        }
        report
    }

    /// Whether this got made, as far as dbt had anything to do with it.
    pub fn is_fine(&self, id: &str) -> bool {
        self.machines.get(id).is_none_or(|fate| fate.status == Status::Built)
    }

    fn is_bad(&self, id: &str) -> bool {
        let stops = |((node, _), check): (&(String, String), &CheckState)| node == id && check.stops;
        self.machines.get(id).is_some_and(|fate| fate.status == Status::Error) || self.checks.iter().any(stops)
    }

    /// The nearest machine before this one with something wrong.
    fn culprit(&self, manifest: &Manifest, node: &Node) -> Option<String> {
        let (mut near, mut seen) = (node.parents.clone(), HashSet::new());
        while !near.is_empty() {
            let nodes: Vec<&Node> = manifest.nodes.iter().filter(|node| near.contains(&node.id) && seen.insert(&node.id)).collect();
            if let Some(bad) = nodes.iter().find(|node| self.is_bad(&node.id)) {
                return Some(bad.name.clone());
            }
            near = nodes.iter().flat_map(|node| node.parents.clone()).collect();
        }
        None
    }

    /// The first thing that keeps whatever comes after this from going on.
    pub fn blame(&self, manifest: &Manifest) -> Option<String> {
        manifest.nodes.iter().find(|node| self.is_bad(&node.id)).map(|node| node.name.clone())
    }
}

/// Whether dbt does this before or after everything else. A check that isn't about any table is a step as well.
pub fn is_hook(node: &Node) -> bool {
    node.id.starts_with("operation.")
}

fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Shows a line of dbt's log to people, and passes on what it says about a model or a test.
fn hear(line: &str, news: Option<&Sender<Outcome>>) -> Option<String> {
    // What comes from Python itself, or from the shell, isn't JSON.
    let Ok(Json::Object(event)) = serde_json::from_str::<Json>(line) else { return Some(line.into()) };
    let data = event.get("data").unwrap_or(&Json::Null);
    let about = &data["node_info"];
    // What dbt skips never got a status of its own.
    let skips = event.get("info").is_some_and(|info| info["name"] == "SkippingDetails");
    let status = if skips { Some("skipped") } else { about["node_status"].as_str().filter(|status| *status != "None") };
    if let (Some(news), Some(id), Some(status)) = (news, about["unique_id"].as_str(), status) {
        let execution_time = data["execution_time"].as_f64().unwrap_or_default();
        // Such as SELECT 5000, or INSERT 50 for a seed and CREATE 50 for one from scratch. An incremental table has more than that.
        let answer = data["result_message"].as_str().or(data["status"].as_str()).and_then(|answer| answer.split_once(' '));
        let whole = matches!(about["materialized"].as_str(), Some("table" | "seed"));
        let rows =
            answer.filter(|(what, _)| whole && matches!(*what, "SELECT" | "INSERT" | "CREATE")).and_then(|(_, rows)| rows.parse().ok());
        let _ = news.send(Outcome {
            rows,
            unique_id: id.into(),
            status: status.into(),
            message: None,
            failures: data["num_failures"].as_u64(),
            execution_time,
        });
    }
    let info = event.get("info")?;
    (info["level"] != "debug").then(|| info["msg"].as_str().unwrap_or_default().to_string())
}

impl Dbt {
    /// Finds out where everything is. It hasn't been read yet then.
    pub fn new(seat: Seat, settings: &Settings) -> Result<Self> {
        let profile = Project::profile_with(&seat.site, settings)?;
        let origin = if seat.alone {
            Some(Project::postgres(&seat.site, settings)?)
        } else {
            seat.on_postgres(&profile)?;
            None
        };
        // dbt starts as soon as someone opens the project, so the project itself can't decide which program that is.
        if settings.only_in_file(PROGRAM) {
            bail!(
                "{PROGRAM} in .env doesn't count, because then opening a project could start anything. Set it in the terminal: export {PROGRAM}=…"
            );
        }
        let program = settings.get(PROGRAM).map(|text| text.trim().to_string()).filter(|text| !text.is_empty());
        Ok(Self {
            program: program.unwrap_or_else(|| "dbt".into()),
            packages: Project::packages(&seat.site.files, settings)?,
            seat,
            profile,
            origin,
            manifest: Arc::default(),
            print: String::new(),
        })
    }

    /// Who to be in the database with the raw data, if that's someone else than who logs in.
    pub fn role(&self) -> Option<&str> {
        self.origin.as_ref()?.role()
    }

    /// The folder where someone installs packages.
    pub fn packages(&self) -> PathBuf {
        self.seat.site.files.join(&self.packages)
    }

    /// Where the raw data comes from, to show to people. Empty when other steps bring it in.
    pub fn origin(&self) -> String {
        let Some(origin) = &self.origin else { return String::new() };
        format!("{} ({})", origin.setting("dbname").unwrap_or_default(), self.profile.target)
    }

    /// Something else for every place that the raw data can come from, and for everyone who can look at it there.
    pub fn origin_print(&self) -> String {
        let Some(origin) = &self.origin else { return String::new() };
        let user = origin.setting("user").unwrap_or_default();
        let database = origin.setting("dbname").unwrap_or_default();
        hash(&[&origin.host(), origin.port(), database, user, origin.role().unwrap_or_default()])
    }

    /// Where dbt writes what it does in this database.
    fn shelf(&self, database: &str) -> PathBuf {
        self.seat.folder.join(database)
    }

    /// Something that changes when a file or a setting does. It looks at when files were saved, because there can be many.
    fn print(&self, settings: &Settings, around: &Surroundings) -> Result<String> {
        let own = [&self.program, &self.seat.database, &self.seat.step, &self.origin(), &self.origin_print()].map(String::clone);
        let mut parts: Vec<String> = own.into_iter().chain([format!("{:?}", self.profile), format!("{around:?}")]).collect();
        // The packages themselves only change when someone installs them again.
        for path in Project::read_by_dbt(&self.seat.site.files, settings)?.into_iter().chain([self.packages.clone()]) {
            let about = self.seat.site.files.join(&path).metadata().ok();
            let saved = about.as_ref().and_then(|about| about.modified().ok());
            parts.push(format!("{} {:?} {:?}", path.display(), about.map(|about| about.len()), saved));
        }
        Ok(hash(&parts.iter().map(String::as_str).collect::<Vec<_>>()))
    }

    /// Whether someone saved a file between these two. Without a list of the files, Gremlin can't tell, and then this says no.
    pub fn is_saved_since(&self, last: &Self) -> bool {
        self.print != last.print
    }

    /// Lets dbt read the project, unless nothing changed since the last time.
    pub fn read(mut self, settings: &Settings, around: &Surroundings, last: Option<&Self>) -> Result<Self> {
        // Without a list of its files, nobody knows whether something is different.
        self.print = self.print(settings, around).unwrap_or_default();
        if let Some(last) = last.filter(|last| !self.print.is_empty() && self.print == last.print) {
            // How to get to the raw data can have changed.
            return Ok(Self { manifest: last.manifest.clone(), ..self });
        }
        let (shelf, database) = (self.shelf(&self.seat.database), &self.seat.database);
        // Only what this dbt writes itself says which one it is. Whatever was there before doesn't.
        let _ = fs::remove_file(shelf.join("manifest.json"));
        self.write_profile()?;
        let parse = || {
            let (output, shifts) = (Output::default(), Shifts::default());
            output.listen(Box::new(|line| hear(line, None)));
            let shift = shifts.start(Purpose::Workshop)?;
            let (command, place) = (self.command("parse", database, ""), &self.seat.root);
            let ending = process::run(&command, place, &told(harmless(around)), &output, &shift, Some(PATIENCE))?;
            output.close();
            anyhow::Ok(ending.map(|ending| (ending, last_words(output.end(10 * LAST_LINES)))))
        };
        let mut wrong = parse()?;
        if wrong.as_ref().is_some_and(|(_, said)| self.is_stuck(database, said)) {
            wrong = parse()?;
        }
        if let Some((ending, said)) = wrong {
            if ending.ends_with("code 127.") {
                bail!("{}", self.no_program());
            }
            // Such as a ref to a seed that a script still has to write.
            let hint = match !self.seat.alone && said.contains("which was not found") {
                true => {
                    "\nGremlin lets dbt read the project before the first step runs. If a step still has to write what's missing, put one in \
                     the project to begin with."
                }
                false => "",
            };
            bail!("dbt can't read this project.\n{said}\n{ending}{hint}");
        }
        self.manifest = Arc::new(self.look(database, around)?);
        Ok(self)
    }

    /// Whether another attempt helps, because dbt only stopped at something that it remembers wrong. By then it remembers nothing.
    fn is_stuck(&self, database: &str, said: &str) -> bool {
        is_over(said, &self.seat.site.files) && fs::remove_file(self.shelf(database).join("partial_parse.msgpack")).is_ok()
    }

    fn no_program(&self) -> String {
        let near = [".venv/bin/dbt", "venv/bin/dbt"].into_iter().flat_map(|path| [path.into(), self.seat.place.join(path)]);
        let hint = match near.into_iter().find(|path| self.seat.root.join(path).is_file()) {
            Some(path) => {
                format!("There's one in this project. To use it, set {PROGRAM}={}, or activate that environment first.", path.display())
            }
            None => format!(
                "Gremlin runs your own dbt for a project on Postgres. Install it with \"pip install dbt-core dbt-postgres\", or say in the terminal how to \
                 start it, such as {PROGRAM}=\"uv run dbt\"."
            ),
        };
        format!("There's no program called {}. {hint}", self.program)
    }

    /// The project after dbt worked in this database. It writes everything down again then, also what someone saved meanwhile.
    pub fn after(&self, database: &str, around: &Surroundings) -> Result<Self> {
        Ok(Self { manifest: Arc::new(self.look(database, around)?), ..self.clone() })
    }

    fn look(&self, database: &str, around: &Surroundings) -> Result<Manifest> {
        let shelf = self.shelf(database);
        let written = fs::read(shelf.join("manifest.json")).ok().with_context(|| {
            format!(
                "\"{}\" didn't write down what's in this project where Gremlin asked for it. Is it the command of the dbt platform? That one \
                 works with its own connection, so Gremlin can't use it. It needs dbt Core with dbt-postgres.",
                self.program
            )
        })?;
        let json: Json = serde_json::from_slice(&written).context("Can't read what dbt wrote down about this project")?;
        let written_by = accept(&json["metadata"], &self.profile.target)?;
        let files = &self.seat.site.files;
        let vars = Project::vars(files)? + &self.profile.target;
        let setting = |name: &str| around.get(name).cloned().unwrap_or_else(|| std::env::var(name).ok());
        let mut manifest = Manifest::read(&json, &self.seat, (database, &shelf), &vars, &self.profile, &setting);
        (manifest.tests, manifest.written_by) = (self.seat.seen(Project::tests(files)?), written_by);
        let place = self.origin_print();
        manifest
            .nodes
            .iter_mut()
            .filter(|node| node.kind == Kind::Source)
            .for_each(|node| node.fingerprint = hash(&[&node.fingerprint, &place]));
        Ok(manifest)
    }

    /// The profile that leads dbt to Gremlin's database. The target and the schema are called the same as in someone's own, because
    /// macros look at those. What's secret isn't in it.
    fn write_profile(&self) -> Result<()> {
        let Profile { name, target, schema, threads, .. } = &self.profile;
        let from = |setting: &str| format!("{{{{ env_var('{setting}') }}}}");
        let mut output = serde_json::json!({
            "type": "postgres",
            "host": from(HOST),
            "port": format!("{{{{ env_var('{PORT}') | as_number }}}}"),
            "user": from(USER),
            "password": from(PASSWORD),
            "dbname": from(DATABASE),
            "schema": schema,
            "threads": threads,
        });
        if let Some(path) = &self.profile.search_path {
            output["search_path"] = path.clone().into();
        }
        // How safe the connection has to be isn't in here. It comes from what Postgres' own programs use, and Gremlin sets that.
        let profile = serde_json::json!({ name: { "target": target, "outputs": { target: output } } });
        fs::create_dir_all(&self.seat.folder)?;
        // JSON is YAML too.
        Ok(fs::write(self.seat.folder.join("profiles.yml"), serde_json::to_vec_pretty(&profile)?)?)
    }

    fn command(&self, what: &str, database: &str, more: &str) -> String {
        let shelf = self.shelf(database);
        let path = |path: &Path| quoted(&path.to_string_lossy());
        format!(
            "{} --no-send-anonymous-usage-stats --no-use-colors --no-quiet --write-json --log-format json --log-level info \
             --log-level-file none {what} --project-dir {} --profiles-dir {} --target {} --target-path {} --log-path {}{more}",
            self.program,
            path(&self.seat.site.files),
            path(&self.seat.folder),
            quoted(&self.profile.target),
            path(&shelf),
            path(&shelf.join("logs")),
        )
    }

    /// The command that builds this. What the last one did is gone then, so nobody takes that for the outcome.
    pub fn build(&self, database: &str, order: &Order) -> Result<String> {
        self.write_profile()?;
        match fs::remove_file(self.shelf(database).join("run_results.json")) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        let mut more = String::new();
        if let Some(only) = &order.only {
            more = format!(" --indirect-selection eager --select {}", self.manifest.point_at(only));
            let without = self.manifest.point_at(&order.without);
            if !without.is_empty() {
                more += &format!(" --exclude {without}");
            }
        }
        if order.anew {
            more.push_str(" --full-refresh");
        }
        let command = self.command("build", database, &more);
        if command.len() < LONGEST {
            return Ok(command);
        }
        let file = self.shelf(database).join("command.sh");
        fs::create_dir_all(self.shelf(database))?;
        fs::write(&file, command)?;
        Ok(format!(". {}", quoted(&file.to_string_lossy())))
    }

    /// Lets dbt build this. `tell` hears about everything as soon as it happens. The answer has what came of it, and what went
    /// wrong when there's nothing to say about that.
    pub fn run(
        &self,
        around: Surroundings,
        (database, order): (&str, &Order),
        (output, shift, limit): (&Output, &Shift, Option<Duration>),
        tell: &(dyn Fn(&Outcome) + Sync),
    ) -> Result<Vec<Outcome>> {
        let command = self.build(database, order)?;
        let around = told(around);
        let attempt = || {
            let (send, receive) = mpsc::channel();
            output.listen(Box::new(move |line| hear(line, Some(&send))));
            std::thread::scope(|scope| {
                let hearing = scope.spawn(|| {
                    let mut heard: BTreeMap<String, Outcome> = BTreeMap::new();
                    for news in receive {
                        tell(&news);
                        heard.insert(news.unique_id.clone(), news);
                    }
                    heard
                });
                // The program itself can be somewhere in the project, so it always starts there.
                let ending = process::run(&command, &self.seat.root, &around, output, shift, limit);
                // Without this, it would go on listening forever.
                output.close();
                anyhow::Ok((ending?, hearing.join().unwrap_or_default()))
            })
        };
        let last = || last_words(output.end(10 * LAST_LINES).rsplit(AGAIN).next().unwrap_or_default().trim_start().into());
        let (mut ending, mut heard) = attempt()?;
        let never_began = ending.is_some() && heard.is_empty() && self.outcomes(database).is_none() && !shift.cancelled();
        if never_began && self.is_stuck(database, &last()) {
            output.say(AGAIN);
            (ending, heard) = attempt()?;
        }
        let shows = |outcome: &Outcome| outcome.is_bad() && self.manifest.places.contains_key(&outcome.unique_id);
        let Some(mut outcomes) = self.outcomes(database).filter(|_| !shift.cancelled()) else {
            let ending = ending.unwrap_or_else(|| "It never said what came of it.".into());
            let why = format!("{}\n{ending}", last());
            // Something can go wrong in dbt itself after something else did. Then what it said meanwhile is all there is.
            if shift.cancelled() || !heard.values().any(shows) {
                bail!(why);
            }
            let explain = |news: Outcome| match news.fate().status {
                Status::Error => Outcome { message: Some(why.clone()), ..news },
                // Nobody will ever know how this would have ended.
                Status::Running => Outcome { status: "skipped".into(), ..news },
                _ => news,
            };
            return Ok(heard.into_values().map(explain).collect());
        };
        // Something can also go wrong in a part that has no place here. Then the end is all that says so.
        if let Some(ending) = ending.filter(|_| !outcomes.iter().chain(heard.values()).any(shows)) {
            bail!("{}\n{ending}", last());
        }
        // An older dbt only talks about hooks while it's working.
        let hooks = heard.into_values().filter(|news| news.unique_id.starts_with("operation."));
        let hooks: Vec<Outcome> = hooks.filter(|hook| !outcomes.iter().any(|own| own.unique_id == hook.unique_id)).collect();
        outcomes.extend(hooks);
        Ok(outcomes)
    }

    /// What came of everything in the last run. None if it never got that far.
    pub fn outcomes(&self, database: &str) -> Option<Vec<Outcome>> {
        #[derive(Deserialize)]
        struct Results {
            results: Vec<Outcome>,
        }
        let written = fs::read(self.shelf(database).join("run_results.json")).ok()?;
        let mut results = serde_json::from_slice::<Results>(&written).ok()?.results;
        // dbt says where someone can read the SQL of what went wrong. After a rehearsal, that file is gone.
        if self.seat.site.home.is_none() {
            for message in results.iter_mut().filter_map(|outcome| outcome.message.as_mut()) {
                let lines: Vec<&str> = message.lines().filter(|line| !line.trim_start().starts_with("compiled code at ")).collect();
                *message = lines.join("\n");
            }
        }
        Some(results)
    }

    /// Whether a test in this project can have its arguments under "arguments". That depends on the version of dbt, and on a setting in
    /// dbt_project.yml. dbt only says it when it has worked in this database.
    pub fn takes_arguments(&self, database: &str) -> bool {
        let written = fs::read(self.shelf(database).join("run_results.json")).ok();
        let results = written.and_then(|written| serde_json::from_slice::<Json>(&written).ok());
        results.is_some_and(|results| results["args"]["require_generic_test_arguments_property"] == true)
    }

    /// Copies the raw tables that something in the project reads. The answer has what's wrong, by machine. Nothing changes in the
    /// database that they come from: it's one transaction that can't write.
    pub fn fetch(&self, server: &Address, database: &str, output: &Output, shift: &Shift) -> Result<BTreeMap<String, String>> {
        if self.manifest.raw().is_empty() && self.manifest.shared.is_empty() {
            output.say("There's no raw data to copy.");
            return Ok(BTreeMap::new());
        }
        let place = self.origin();
        let origin = self.origin.as_ref().context("Other steps bring in the raw data here")?;
        let mut from = origin.connect(None).with_context(|| format!("Can't get into {place} for the raw data"))?;
        let mut into = server.connect(Some(database))?;
        shift.on_stop(vec![pg::halt(origin, std::slice::from_ref(&from)), pg::halt(server, std::slice::from_ref(&into))]);
        let result = self.copy(&mut from, &mut into, output, shift);
        shift.on_stop(Vec::new());
        result
    }

    fn copy(&self, from: &mut Client, into: &mut Client, output: &Output, shift: &Shift) -> Result<BTreeMap<String, String>> {
        let mut read = from.build_transaction().isolation_level(IsolationLevel::RepeatableRead).read_only(true).start().map_err(refused)?;
        read.batch_execute(PLAIN).map_err(refused)?;
        let there = Blueprint::read(&mut read)?;
        let mut write = into.transaction().map_err(refused)?;
        write.batch_execute(PLAIN).map_err(refused)?;
        let here = Blueprint::read(&mut write)?;
        let mut wrong = BTreeMap::new();
        let mut done = BTreeSet::new();
        // What dbt makes itself only comes along the first time, because something can need it before dbt gets to it. After that
        // it belongs to dbt.
        let shared = self.manifest.shared.iter().filter(|(_, name)| there.has(name) && !here.has(name)).cloned();
        let shared: BTreeMap<String, Name> = shared.collect();
        let all: Vec<(String, Name)> = self.manifest.raw().into_iter().chain(shared.clone()).collect();
        // A table that others point at can't be emptied, and one that points at what an earlier run copied can't take every row. So
        // nothing points anywhere until all the rows are in.
        let mine: BTreeSet<Name> = all.iter().map(|(_, name)| name.clone()).collect();
        let loose: Vec<(&Name, &Link)> = links(&here).filter(|(name, link)| mine.contains(*name) || mine.contains(&link.to)).collect();
        for (name, link) in &loose {
            let sql = format!("ALTER TABLE {} DROP CONSTRAINT {}", name.sql(), quote_ident(&link.name));
            write.batch_execute(&sql).map_err(refused)?;
        }
        for (id, name) in all {
            let copied = match there.has(&name) {
                true => one(&mut read, &mut write, &name, &there, &here),
                false => Err(anyhow::anyhow!("There's no {name} in {}.", self.origin())),
            };
            match copied {
                // Everything is still the way it was before this began.
                _ if shift.cancelled() => return Ok(BTreeMap::new()),
                Ok(rows) => {
                    output.say(&format!("{name}: {rows} rows"));
                    done.insert(name);
                }
                Err(why) => {
                    // What an earlier run copied isn't what's there now.
                    clear(&mut write, &name)?;
                    output.say(&format!("{name}: {why:#}"));
                    if !shared.contains_key(&id) {
                        wrong.insert(id, format!("{why:#}"));
                    }
                }
            }
        }
        // Raw tables point at each other the way they do where they come from, because broken rows don't get past that either. Postgres
        // may never have checked the rows that were there first. If those are wrong, no row could come in again.
        for (name, link) in links(&there).filter(|(name, link)| done.contains(*name) && done.contains(&link.to)) {
            let check = format!("ALTER TABLE {} VALIDATE CONSTRAINT {}", name.sql(), quote_ident(&link.name));
            let _ = try_all(&mut write, &[link.add(name, &link.to), check])?;
        }
        // What dbt made points at them again, unless its rows are about something that isn't there any more.
        for (name, link) in loose.into_iter().filter(|(name, _)| !mine.contains(*name)) {
            let _ = try_all(&mut write, &[link.add(name, &link.to)])?;
        }
        write.commit().map_err(refused)?;
        for name in &done {
            // Without this, Postgres has no idea how large they are, and can take a very slow way.
            into.batch_execute(&format!("ANALYZE {}", name.sql())).map_err(refused)?;
        }
        Ok(wrong)
    }
}

/// Every link between tables, with the table that has it.
fn links(all: &Blueprint) -> impl Iterator<Item = (&Name, &Link)> {
    all.tables.iter().flat_map(|(name, table)| table.links.iter().map(move |link| (name, link)))
}

/// Copies one table, view or whatever else has rows. It becomes a table with the same keys, if that's possible.
fn one(read: &mut Transaction, write: &mut Transaction, name: &Name, there: &Blueprint, here: &Blueprint) -> Result<u64> {
    let columns = there.columns(name).unwrap_or_default();
    let mut read = read.transaction().map_err(refused)?;
    let mut write = write.transaction().map_err(refused)?;
    let table = there.tables.get(name).filter(|_| !there.odd.contains_key(name));
    // Triggers and statistics never come along. Links to other tables have to wait for those.
    let now = here.tables.get(name).filter(|now| match table {
        Some(table) => table.alone().is_like(&now.alone()),
        // Without a key or anything else that could refuse a row.
        None => now.columns() == columns && now.finish(name).is_empty(),
    });
    let mut whole = false;
    if now.is_some() {
        // Whatever dbt made from it stays where it is.
        write.batch_execute(&format!("TRUNCATE {}", name.sql())).map_err(refused)?;
    } else {
        clear(&mut write, name)?;
        write.batch_execute(&format!("CREATE SCHEMA IF NOT EXISTS {}", quote_ident(&name.schema))).map_err(refused)?;
        whole = match table {
            Some(table) => try_all(&mut write, &table.create(name))?.is_ok(),
            None => false,
        };
        if !whole {
            plain(&mut write, name, &columns, there)?;
        }
    }
    // Postgres works some columns out itself, unless this is a plain copy.
    let fields = match table.filter(|_| now.is_some() || whole) {
        Some(table) => table.filled(""),
        None => columns.iter().map(|column| quote_ident(&column.name)).collect::<Vec<_>>().join(", "),
    };
    let rows = pour(&mut read, name, &mut write, name, &fields)?;
    if let (true, Some(table)) = (whole, table) {
        // A key that needs something that isn't here is no reason to leave out the rows.
        for sql in table.finish(name) {
            let _ = try_all(&mut write, &[sql])?;
        }
    }
    write.commit().map_err(refused)?;
    read.commit().map_err(refused)?;
    Ok(rows)
}

/// Throws this away, whatever it is. A model can have made it, before it was a raw table.
fn clear(write: &mut Transaction, name: &Name) -> Result<()> {
    let kind = write.query_opt("SELECT relkind::text FROM pg_class WHERE oid = to_regclass($1)", &[&name.sql()]).map_err(refused)?;
    let what = match kind.map(|row| row.get::<_, String>(0)).as_deref() {
        None => return Ok(()),
        Some("v") => "VIEW",
        Some("m") => "MATERIALIZED VIEW",
        Some("f") => "FOREIGN TABLE",
        Some(_) => "TABLE",
    };
    write.batch_execute(&format!("DROP {what} {} CASCADE", name.sql())).map_err(refused)
}

/// A table with these columns and nothing else. When it needs a type that isn't there yet, that's made first.
fn plain(write: &mut Transaction, name: &Name, columns: &[Column], there: &Blueprint) -> Result<()> {
    let fields: Vec<String> = columns.iter().map(|column| format!("{} {}", quote_ident(&column.name), column.kind)).collect();
    let sql = [format!("CREATE TABLE {} ({})", name.sql(), fields.join(", "))];
    if try_all(write, &sql)?.is_ok() {
        return Ok(());
    }
    let schemas = there.types.keys().map(|name| name.schema.clone()).chain(there.extensions.values().cloned()).collect::<BTreeSet<_>>();
    let schemas = there.schemas.iter().filter(|(name, _)| schemas.contains(*name)).map(|(name, about)| (name.clone(), about.clone()));
    let needed =
        Blueprint { schemas: schemas.collect(), extensions: there.extensions.clone(), types: there.types.clone(), ..Blueprint::default() };
    // Some of them can be there already, and nobody may need the others.
    make_all(write, needed.frame())?;
    try_all(write, &sql)?
}

/// Whether Gremlin can work with the dbt that wrote this, and which version that is.
fn accept(about: &Json, target: &str) -> Result<String> {
    let version = about["dbt_version"].as_str().unwrap_or("unknown");
    let mut numbers = version.split('.').map(|part| part.parse::<u32>().unwrap_or(0));
    let (major, minor) = (numbers.next().unwrap_or(0), numbers.next().unwrap_or(0));
    if major != 1 || minor < 8 {
        bail!("This is dbt {version}. For a project on Postgres, Gremlin needs dbt 1.8 or newer, and it can't use dbt 2 yet.");
    }
    let adapter = about["adapter_type"].as_str().unwrap_or("nothing");
    if adapter != "postgres" {
        bail!("dbt says that {target} is on {adapter}, and not on Postgres.");
    }
    Ok(version.into())
}

/// Which code belongs to a macro, with everything that it calls.
struct Macros<'a> {
    all: &'a Json,
    known: HashMap<String, String>,
    /// Every table that the code of a macro names.
    names: HashMap<String, BTreeSet<String>>,
    /// What a setting is, in the terminal or in .env.
    setting: &'a dyn Fn(&str) -> Option<String>,
}

impl Macros<'_> {
    /// Every macro that something uses, one way or another. The ones that come with dbt itself don't count. It only finds out about most
    /// of those while it's working.
    fn used(&self, node: &Json) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut queue: Vec<String> = strings(&node["depends_on"]["macros"]);
        if !node["test_metadata"].is_null() {
            queue.retain(|id| id.rsplit('.').next().is_some_and(|name| name.starts_with("test_")));
        }
        while let Some(id) = queue.pop() {
            if seen.insert(id.clone()) {
                queue.extend(strings(&self.all[&id]["depends_on"]["macros"]));
            }
        }
        let own = |id: &String| !id.starts_with("macro.dbt.") && !id.starts_with("macro.dbt_postgres.");
        let mut all: Vec<String> = seen.into_iter().filter(own).collect();
        all.sort();
        all
    }

    /// Something else as soon as one of those does something else.
    fn of(&mut self, node: &Json) -> String {
        let all = self.used(node);
        let macros = self.all;
        let setting = self.setting;
        let code = |id: &String| {
            let sql = macros[id]["macro_sql"].as_str().unwrap_or_default();
            hash(&[id, sql, &settings_in(sql, setting)])
        };
        let prints: Vec<String> = all.iter().map(|id| self.known.entry(id.clone()).or_insert_with(|| code(id)).clone()).collect();
        hash(&prints.iter().map(String::as_str).collect::<Vec<_>>())
    }

    /// Every table that a machine names together with its schema, also in a macro. Some of that never gets into the SQL that dbt runs,
    /// such as where a model looks up a number.
    fn names(&mut self, node: &Json, schema: &str) -> BTreeSet<String> {
        let all = self.all;
        let names = |code: &Json| {
            let mut found = BTreeSet::new();
            names_in(&without_comments(code.as_str().unwrap_or_default()), schema, &mut found);
            found
        };
        let mut found = names(&node["raw_code"]);
        for id in self.used(node) {
            let code = &all[&id]["macro_sql"];
            found.extend(self.names.entry(id).or_insert_with(|| names(code)).iter().cloned());
        }
        found
    }
}

/// What the settings are that this code asks for, one way or another. dbt only fills those in while it's working.
fn settings_in(code: &str, setting: &dyn Fn(&str) -> Option<String>) -> String {
    asked(code).iter().map(|name| format!("{name} {:?}\n", setting(name))).collect()
}

/// Every table that some code names together with its schema, in small letters. `schema` is the one of the target.
pub fn names_in(text: &str, schema: &str, found: &mut BTreeSet<String>) {
    let text = text.to_lowercase().replace('"', "");
    let (mut plain, mut rest) = (String::with_capacity(text.len()), text.as_str());
    while let Some((before, after)) = rest.split_once("{{") {
        let (inside, after) = after.split_once("}}").unwrap_or((after, ""));
        plain.push_str(before);
        match inside.trim_matches(['-', ' ', '\n', '\t']) {
            "target.schema" | "schema" => plain.push_str(&schema.to_lowercase()),
            // There can be a name in here as well.
            _ => plain.extend([" ", inside, " "]),
        }
        rest = after;
    }
    plain.push_str(rest);
    for word in plain.split(|c: char| !(c.is_alphanumeric() || "_$.".contains(c))) {
        let parts: Vec<&str> = word.split('.').collect();
        found.extend(parts.windows(2).filter(|two| two.iter().all(|part| !part.is_empty())).map(|two| two.join(".")));
    }
}

/// Whether this table is one of those.
pub fn is_in(names: &BTreeSet<String>, table: &Name) -> bool {
    names.contains(&format!("{}.{}", table.schema, table.name).to_lowercase())
}

/// The code without what's only there to read.
fn without_comments(code: &str) -> String {
    let (mut left, mut rest) = (String::with_capacity(code.len()), code);
    // What's in quotes is no comment, whatever it looks like.
    let ends = [("{#", "#}"), ("/*", "*/"), ("--", "\n"), ("'", "'"), ("\"", "\"")];
    while let Some((at, (start, end))) = ends.iter().filter_map(|pair| Some((rest.find(pair.0)?, pair))).min() {
        let from = at + start.len();
        let to = rest[from..].find(end).map_or(rest.len(), |length| from + length + end.len());
        // The end of a line still keeps two words apart.
        left.extend(if start == end { [&rest[..to], ""] } else { [&rest[..at], " "] });
        rest = &rest[to..];
    }
    left + rest
}

/// Everything that dbt gets to know about where it is. Nothing else counts, so it doesn't read .env once more by itself.
fn told(mut around: Surroundings) -> Surroundings {
    around.insert("PYTHON_DOTENV_DISABLED".into(), Some("1".into()));
    // These would let it look for tables in another place than the one that it builds in. New versions have another name for each of them.
    let names = ["DEFER", "FAVOR_STATE", "STATE", "DEFER_STATE"];
    around.extend(names.iter().flat_map(|name| [format!("DBT_{name}"), format!("DBT_ENGINE_{name}")]).map(|name| (name, None)));
    around
}

/// Without the settings that could make a program load someone else's code. Only reading a project has to be safe, and these can
/// come from the .env in it.
fn harmless(around: &Surroundings) -> Surroundings {
    let loads = |name: &str| {
        let starts = ["LD_", "DYLD_", "PYTHON", "OPENSSL_", "BASH", "GCONV_", "GLIBC_", "UV_", "PIP_"];
        name != "PYTHONUNBUFFERED"
            && (starts.iter().any(|start| name.starts_with(start))
                || matches!(name, "ENV" | "HOME" | "PATH" | "SHELLOPTS" | "LOCPATH" | "VIRTUAL_ENV"))
    };
    around.iter().filter(|(name, value)| value.is_none() || !loads(name)).map(|(name, value)| (name.clone(), value.clone())).collect()
}

/// A part of a selector. Spaces and commas mean something to dbt, and any other sign than these fits in their place.
fn pattern(text: &str, dots: bool) -> String {
    text.chars().map(|c| if c.is_alphanumeric() || "_-/".contains(c) || (dots && c == '.') { c } else { '?' }).collect()
}

fn strings(list: &Json) -> Vec<String> {
    list.as_array().into_iter().flatten().filter_map(Json::as_str).map(String::from).collect()
}

fn said(value: &Json) -> String {
    value.as_str().unwrap_or_default().to_string()
}

/// What dbt sent to Postgres for this, the last time that it did.
fn sent(shelf: &Path, thing: &Json) -> Option<String> {
    let file = said(&thing["original_file_path"]);
    let mut path = shelf.join("compiled").join(said(&thing["package_name"])).join(&file);
    if file.ends_with(".yml") || file.ends_with(".yaml") {
        path.push(said(&thing["path"]));
    }
    fs::read_to_string(path).ok()
}

impl Manifest {
    fn read(
        json: &Json,
        seat: &Seat,
        (database, shelf): (&str, &Path),
        vars: &str,
        Profile { target, schema, .. }: &Profile,
        setting: &dyn Fn(&str) -> Option<String>,
    ) -> Self {
        let empty = Map::new();
        let builds = || Maker { step: seat.step.clone(), run: run(&seat.place), takes: Vec::new(), old: Vec::new() };
        let copies = || Maker { step: SOURCES.into(), run: format!("Gremlin copies this from the database of {target}"), ..builds() };
        let project = said(&json["metadata"]["project_name"]);
        let all = |key: &str| json[key].as_object().unwrap_or(&empty);
        let mut macros = Macros { all: &json["macros"], known: HashMap::new(), names: HashMap::new(), setting };
        let mut manifest = Self::default();
        // A test comes along with every table that it's about, so that's not in here.
        let kinds = ["model.", "seed.", "snapshot.", "function.", "exposure."];
        let children =
            |after: &Json| strings(after).into_iter().filter(|unique| kinds.iter().any(|kind| unique.starts_with(kind))).collect();
        manifest.children = all("child_map").iter().map(|(unique, after)| (unique.clone(), children(after))).collect();
        let mut places: BTreeMap<String, Place> = BTreeMap::new();
        let mut nodes: BTreeMap<String, Node> = BTreeMap::new();
        let mut parents: BTreeMap<String, Vec<String>> = BTreeMap::new();

        let things = all("sources").iter().chain(all("nodes")).chain(all("exposures"));
        for (unique, thing) in things {
            let kind =
                match (thing["resource_type"].as_str().unwrap_or_default(), thing["config"]["materialized"].as_str().unwrap_or_default()) {
                    ("source", _) => Kind::Source,
                    ("seed", _) => Kind::Seed,
                    ("snapshot", _) => Kind::Snapshot,
                    ("exposure", _) => Kind::Exposure,
                    // What runs before or after everything else. It makes nothing that dbt knows about.
                    ("operation", _) => Kind::Step,
                    ("model", "view" | "materialized_view") => Kind::View,
                    ("model", "incremental") => Kind::Incremental,
                    ("model", "ephemeral") => Kind::Ephemeral,
                    ("model", _) => Kind::Table,
                    _ => continue,
                };
            let source = kind == Kind::Source;
            let place = !matches!(kind, Kind::Ephemeral | Kind::Exposure | Kind::Step);
            let table = place.then(|| {
                let own = if source { &thing["identifier"] } else { &thing["alias"] };
                Name::new(thing["schema"].as_str().unwrap_or_default(), own.as_str().unwrap_or_default())
            });
            let id = table.as_ref().map_or_else(|| unique.clone(), table_id);
            let short = said(&thing["name"]);
            let name = match kind {
                // The step that makes it only knows the table.
                Kind::Source if !seat.alone => table.as_ref().map(Name::to_string).unwrap_or_default(),
                Kind::Source => format!("{}.{short}", said(&thing["source_name"])),
                // Such as shop-on-run-end-0, for the first one of the package shop.
                Kind::Step => {
                    let hook = if short.contains("on-run-start") { "on-run-start" } else { "on-run-end" };
                    let more = short.rsplit('-').next().and_then(|number| number.parse::<u32>().ok()).filter(|number| *number > 0);
                    let own = said(&thing["package_name"]) == project;
                    let package = if own { String::new() } else { format!("{}.", said(&thing["package_name"])) };
                    format!("{package}{hook}{}", more.map(|number| format!(" {}", number + 1)).unwrap_or_default())
                }
                _ => match &thing["version"] {
                    Json::Null => short,
                    version => format!("{short}.v{}", version.to_string().trim_matches('"')),
                },
            };
            let fqn = pattern(&strings(&thing["fqn"]).join("."), true);
            let own = said(&thing["package_name"]) == project;
            let selector = match kind {
                Kind::Step => None,
                Kind::Source => {
                    let parts = ["package_name", "source_name", "name"].map(|key| pattern(&said(&thing[key]), false));
                    Some(format!("source:{}", parts.join(".")))
                }
                Kind::Exposure => Some(format!("exposure:{}", pattern(&said(&thing["name"]), true))),
                // A folder can have the same name as a model.
                _ if own => Some(format!("fqn:{fqn},path:{}", pattern(&said(&thing["original_file_path"]), true))),
                _ => Some(format!("fqn:{fqn}")),
            };
            let elsewhere = thing["database"].as_str().filter(|other| place && !other.eq_ignore_ascii_case(database));
            let error = elsewhere.map(|other| {
                format!(
                    "This says that it's in the database {other}. dbt can't reach more than one database on Postgres, and Gremlin works in one of \
                     its own. Leave out 'database', or make it \"{{{{ target.dbname }}}}\"."
                )
            });
            if source {
                manifest.sources.insert(id.clone(), (said(&thing["source_name"]), said(&thing["name"])));
            }
            let columns = thing["columns"].as_object().unwrap_or(&empty);
            let raw = said(&thing["raw_code"]);
            let config = thing["config"].to_string();
            let about = [said(&thing["checksum"]["checksum"]), thing["loader"].to_string(), macros.of(thing)];
            let file = said(&thing["original_file_path"]);
            // In a package, it's seen from there.
            let file = if own { seat.seen(file) } else { file };
            let node = Node {
                listed: (source && own).then(|| file.clone()),
                file: Some(file),
                description: said(&thing["description"]),
                tags: strings(&thing["tags"]),
                columns: columns
                    .iter()
                    .map(|(name, about)| (name.clone(), said(&about["description"])))
                    .filter(|(_, text)| !text.is_empty())
                    .collect(),
                compiled: sent(shelf, thing).unwrap_or_default(),
                config: thing["config"].as_object().cloned().unwrap_or_default(),
                fingerprint: hash(&[&id, &raw, &config, vars, &about.concat(), &settings_in(&raw, setting)]),
                // A seed is a file with rows, and dbt has nothing to say about how it's made.
                raw,
                group: table.as_ref().map(|table| table.schema.clone()),
                relation: table.as_ref().map(|table| Relation {
                    database: String::new(),
                    schema: table.schema.clone(),
                    name: table.name.clone(),
                    sql: table.sql(),
                }),
                error,
                // What nothing uses stays where it is. That's only clear once everything is in the list.
                makers: match source {
                    false => vec![builds()],
                    true if seat.alone => vec![copies()],
                    true => Vec::new(),
                },
                // That's only clear once the rows are there.
                breakable: false,
                // A seed gets its rows again every time, but never another column.
                lasts: matches!(kind, Kind::Incremental | Kind::Seed) && !thing["config"]["full_refresh"].is_boolean(),
                ..blank(id.clone(), name, kind)
            };
            places.insert(unique.clone(), Place::Machine(id.clone()));
            // Some projects fill their own raw tables, with seeds for example. That's one table, so it's one machine too.
            if !source && nodes.get(&id).is_some_and(|other| other.kind == Kind::Source) {
                manifest.shared.extend(table.clone().map(|name| (id.clone(), name)));
            }
            manifest.selectors.entry(id.clone()).or_default().extend(selector.map(|text| (unique.clone(), text)));
            parents.insert(id.clone(), strings(&thing["depends_on"]["nodes"]));
            manifest.names.insert(id.clone(), macros.names(thing, schema));
            nodes.insert(id, node);
        }

        let machine = |unique: &str| match places.get(unique) {
            Some(Place::Machine(id)) => Some(id.clone()),
            _ => None,
        };
        // Only what's enabled is in the list, and a function isn't a machine.
        let parents: BTreeMap<String, Vec<String>> =
            parents.into_iter().map(|(id, from)| (id, from.iter().filter_map(|unique| machine(unique)).collect())).collect();
        let mut parents = parents;
        // dbt itself never goes in a circle. It doesn't know that these are the same table as one of its own, so they still can.
        for (made, _) in &manifest.shared {
            let mut before = BTreeSet::from([made.clone()]);
            let mut queue = vec![made.clone()];
            while let Some(id) = queue.pop() {
                queue.extend(parents[&id].iter().filter(|from| before.insert((*from).clone())).cloned());
            }
            for (id, from) in parents.iter_mut().filter(|(id, _)| before.contains(*id)) {
                let all = from.len();
                from.retain(|from| from != made);
                if from.len() < all {
                    manifest.notices.push(format!(
                        "{} is made from a raw table that it's also needed for. A belt can't go in a circle, so that one isn't there.",
                        nodes[id].name
                    ));
                }
            }
        }
        let order = in_order(&parents);
        let place_of: HashMap<&String, usize> = order.iter().enumerate().map(|(i, id)| (id, i)).collect();
        for id in &order {
            // The SQL of an ephemeral model is a part of whatever uses it.
            let inside: Vec<String> = parents[id]
                .iter()
                .filter(|from| nodes[*from].kind == Kind::Ephemeral)
                .map(|from| nodes[from].fingerprint.clone())
                .collect();
            let node = nodes.get_mut(id).expect("It's in the list");
            node.parents.clone_from(&parents[id]);
            for maker in &mut node.makers {
                maker.takes.clone_from(&parents[id]);
            }
            if !inside.is_empty() {
                node.fingerprint = hash(&[&node.fingerprint, &inside.concat()]);
            }
        }

        let tests = all("nodes").iter().filter(|(_, thing)| thing["resource_type"] == "test").chain(all("unit_tests"));
        let mut checks: Vec<(String, Place)> = Vec::new();
        let mut loose: Vec<Node> = Vec::new();
        for (unique, test) in tests {
            let from = strings(&test["depends_on"]["nodes"]);
            let near: Vec<(String, String)> = from.iter().filter_map(|unique| Some((unique.clone(), machine(unique)?))).collect();
            let named = test["attached_node"].as_str().and_then(machine);
            // For a source, only its own words say which one it's about.
            let about = said(&test["test_metadata"]["kwargs"]["model"]);
            let spoken = || {
                near.iter().find(|(unique, _)| {
                    let source = &json["sources"][unique];
                    let named = |name: &str| about.contains(&format!("'{name}'")) || about.contains(&format!("\"{name}\""));
                    ["source_name", "name"].iter().all(|key| source[key].as_str().is_some_and(named))
                })
            };
            let last = || near.iter().max_by_key(|(_, id)| place_of[id]);
            let is_unit = test["resource_type"] == "unit_test";
            let full = said(&test["name"]);
            let mut says = full.clone() + &said(&test["raw_code"]);
            ["config", "test_metadata", "checksum"].iter().for_each(|key| says += &test[key].to_string());
            // The SQL of an ephemeral model is a part of this as well.
            near.iter().map(|(_, id)| &nodes[id]).filter(|node| node.kind == Kind::Ephemeral).for_each(|node| says += &node.fingerprint);
            let print = hash(&[&says, vars, &macros.of(test), &settings_in(&says, setting)]);
            let selector =
                format!("fqn:{},resource_type:{}", pattern(&strings(&test["fqn"]).join("."), true), said(&test["resource_type"]));
            manifest.selectors.insert(unique.clone(), vec![(unique.clone(), selector)]);
            let Some(id) = named.or_else(|| spoken().or_else(last).map(|(_, id)| id.clone())) else {
                // It isn't about any table, so there's no gate for it. It's a machine of its own, because it can still fail.
                checks.push((unique.clone(), Place::Machine(unique.clone())));
                loose.push(Node {
                    file: Some(seat.seen(said(&test["original_file_path"]))),
                    description: said(&test["description"]),
                    compiled: sent(shelf, test).unwrap_or_default(),
                    raw: said(&test["raw_code"]),
                    fingerprint: print,
                    makers: vec![builds()],
                    ..blank(unique.clone(), full, Kind::Step)
                });
                continue;
            };
            let kind = test["test_metadata"]["name"].as_str().map(String::from);
            let column = test["column_name"].as_str().or(test["test_metadata"]["kwargs"]["column_name"].as_str()).map(String::from);
            let sql = match sent(shelf, test) {
                _ if is_unit => {
                    Err("dbt makes up the rows for a unit test itself, so there's nothing in the database to look at.".to_string())
                }
                Some(sql) => Ok(sql),
                None => Err("dbt hasn't run this check yet.".to_string()),
            };
            let check = Check {
                id: unique.clone(),
                name: kind.unwrap_or_else(|| full.clone()),
                column,
                blocking: !test["config"]["severity"].as_str().is_some_and(|how| how.eq_ignore_ascii_case("warn")),
                needs: near.iter().map(|(_, id)| id.clone()).filter(|other| *other != id).collect(),
                sql,
                dbt: Some(print),
                rule: None,
                file: None,
            };
            checks.push((unique.clone(), Place::Check(id.clone(), unique.clone())));
            nodes.get_mut(&id).expect("It's in the list").checks.push(check);
        }

        let mut prints: Vec<&str> = Vec::new();
        for id in &order {
            prints.push(&nodes[id].fingerprint);
            prints.extend(nodes[id].checks.iter().filter_map(|check| check.dbt.as_deref()));
        }
        prints.extend(loose.iter().map(|node| node.fingerprint.as_str()));
        manifest.version = hash(&prints);
        let functions: Vec<String> = all("functions").values().map(|thing| said(&thing["name"])).collect();
        if !functions.is_empty() {
            manifest.notices.push(format!("dbt also makes functions ({}). Those have no machine here.", functions.join(", ")));
        }
        let checked = nodes.values().flat_map(|node| node.checks.iter().flat_map(|check| check.needs.clone()));
        let used: HashSet<String> = nodes.values().flat_map(|node| node.parents.clone()).chain(checked).collect();
        manifest.nodes = order.iter().filter_map(|id| nodes.remove(id)).chain(loose).collect();
        let raw = manifest.nodes.iter_mut().filter(|node| node.kind == Kind::Source && node.error.is_none());
        let left: Vec<&mut Node> = raw.filter(|node| !used.contains(&node.id) && node.checks.is_empty()).collect();
        if seat.alone && !left.is_empty() {
            let names: Vec<&str> = left.iter().map(|node| node.name.as_str()).collect();
            manifest.notices.push(format!("Nothing uses {}, so Gremlin doesn't copy that.", names.join(", ")));
        }
        for node in left {
            node.makers.clear();
            manifest.unused.insert(node.id.clone());
        }
        places.extend(checks);
        manifest.places = places;
        manifest
    }

    /// Changes when dbt would do something else for this order.
    pub fn print(&self, order: &Order) -> String {
        let mine = |id: &String| order.only.as_ref().is_none_or(|only| only.contains(id));
        let mut parts: Vec<String> = Vec::new();
        // Something new can give the others another place.
        let all: BTreeMap<&String, &Node> = self.nodes.iter().map(|node| (&node.id, node)).collect();
        for node in all.into_values() {
            let builds = mine(&node.id) || is_hook(node);
            parts.extend(builds.then(|| [node.id.clone(), node.fingerprint.clone()]).into_iter().flatten());
            // dbt also builds what someone adds after these.
            parts.extend(node.parents.iter().filter(|id| !builds && mine(id)).flat_map(|from| [node.id.clone(), from.clone()]));
            let checks = node.checks.iter().filter(|check| builds || check.needs.iter().any(mine));
            parts.extend(checks.flat_map(|check| [check.id.clone(), check.fingerprint()]));
        }
        hash(&parts.iter().map(String::as_str).collect::<Vec<_>>())
    }

    /// Whether dbt can build just this one.
    pub fn can_choose(&self, id: &str) -> bool {
        self.selectors.get(id).is_some_and(|all| !all.is_empty())
    }

    /// These, on the command line. dbt goes through the whole project again for every one of them, and with a thousand models that
    /// takes longer than building them. So where everything that's made from something is in the list, that goes without saying.
    fn point_at<'a>(&self, all: impl IntoIterator<Item = &'a String>) -> String {
        let all: Vec<&(String, String)> = all.into_iter().filter_map(|id| self.selectors.get(id)).flatten().collect();
        let mine: HashSet<&str> = all.iter().map(|(unique, _)| unique.as_str()).collect();
        let after = |unique: &str| self.children.get(unique).into_iter().flatten().map(String::as_str);
        // Something else is made from these as well.
        let mut apart: HashSet<&str> = HashSet::new();
        loop {
            let other = |unique: &str| !mine.contains(unique) || apart.contains(unique);
            let more: Vec<&str> = mine.iter().copied().filter(|unique| !apart.contains(unique) && after(unique).any(other)).collect();
            if more.is_empty() {
                break;
            }
            apart.extend(more);
        }
        let along: HashSet<&str> = mine.iter().copied().filter(|unique| !apart.contains(unique)).flat_map(after).collect();
        let list = all.into_iter().filter(|(unique, _)| !along.contains(unique.as_str())).map(|(unique, text)| {
            let whole = !apart.contains(unique.as_str()) && after(unique).next().is_some();
            let parts = text.split(',').map(|part| if whole { format!("{part}+") } else { part.into() });
            quoted(&parts.collect::<Vec<String>>().join(","))
        });
        list.collect::<Vec<_>>().join(" ")
    }

    /// What goes into a machine besides what dbt knows about, because its SQL names a table without a source. By machine, and only for
    /// these tables. That's what Postgres saw dbt read, and that other steps make.
    pub fn unsaid(&self, read: &BTreeSet<&Name>) -> BTreeMap<String, Vec<String>> {
        let nodes: HashMap<&str, &Node> = self.nodes.iter().map(|node| (node.id.as_str(), node)).collect();
        // The SQL of an ephemeral model is a part of what uses it, and that has its own belt already.
        let knows = |node: &Node, id: &String| {
            let mut left = vec![node];
            while let Some(node) = left.pop() {
                if node.parents.contains(id) {
                    return true;
                }
                let inside = node.parents.iter().filter_map(|parent| nodes.get(parent.as_str()));
                left.extend(inside.filter(|parent| parent.kind == Kind::Ephemeral));
            }
            false
        };
        let mut found: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for node in self.nodes.iter().filter(|node| node.kind != Kind::Source) {
            // Until dbt has run a hook, there's only what someone wrote.
            let sql = if node.compiled.is_empty() && node.kind == Kind::Step { &node.raw } else { &node.compiled };
            let mut said: Option<Said> = None;
            for name in read.iter().filter(|name| has_name(sql, &name.name)) {
                let id = table_id(name);
                if !knows(node, &id) && said.get_or_insert_with(|| Said::of(sql)).takes(name) {
                    found.entry(node.id.clone()).or_default().push(id);
                }
            }
        }
        found
    }

    /// Every table and view that dbt makes.
    pub fn own(&self) -> BTreeSet<Name> {
        let own = self.nodes.iter().filter(|node| node.kind != Kind::Source);
        own.filter_map(|node| node.relation.as_ref()).map(|at| Name::new(&at.schema, &at.name)).collect()
    }

    /// What dbt's own names stand for: the table that a model makes or that a source is, or what people call a test.
    pub fn leads(&self) -> Vec<(String, String)> {
        let nodes: HashMap<&str, &Node> = self.nodes.iter().map(|node| (node.id.as_str(), node)).collect();
        let table = |id: &str| {
            let node = nodes.get(id).filter(|_| !self.unused.contains(id))?;
            node.relation.as_ref().map(|at| Name::new(&at.schema, &at.name).to_string())
        };
        let leads = self.places.iter().filter_map(|(unique, place)| {
            // Such as test.shop.unique_orders_id.1a2b3c, or unit_test.shop.orders.adds_it_up.
            let part = |at: usize| unique.split('.').nth(at).map(String::from);
            let name = match (part(0)?.as_str(), place) {
                ("test", _) => part(2)?,
                ("unit_test", _) => part(3)?,
                (_, Place::Machine(id) | Place::Check(id, _)) => table(id)?,
            };
            Some((unique.clone(), name))
        });
        leads.collect()
    }

    /// The raw tables that something is made from, or that dbt checks.
    pub fn raw(&self) -> Vec<(String, Name)> {
        let sources = self.nodes.iter().filter(|node| node.kind == Kind::Source && node.error.is_none() && !self.unused.contains(&node.id));
        sources.filter_map(|node| Some((node.id.clone(), node.relation.as_ref().map(|at| Name::new(&at.schema, &at.name))?))).collect()
    }
}

/// Parents first.
fn in_order(parents: &BTreeMap<String, Vec<String>>) -> Vec<String> {
    let (mut done, mut open, mut order) = (HashSet::new(), HashSet::new(), Vec::new());
    for start in parents.keys() {
        // The second time that something comes up, everything before it is done.
        let mut stack = vec![(start, false)];
        while let Some((id, ready)) = stack.pop() {
            if ready {
                if done.insert(id) {
                    order.push(id.clone());
                }
            } else if !done.contains(id) && open.insert(id) {
                stack.push((id, true));
                stack.extend(parents[id].iter().filter(|from| !done.contains(*from)).map(|from| (from, false)));
            }
        }
    }
    order
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// "id: what's made from it", for every one of these.
    fn known(all: &[&str]) -> Manifest {
        let mut manifest = Manifest::default();
        for line in all {
            let (id, after) = line.split_once(": ").unwrap_or((line, ""));
            let text = if id.starts_with("source.") { format!("source:{id}") } else { format!("fqn:{id},path:{id}.sql") };
            manifest.selectors.insert(id.into(), vec![(id.into(), text)]);
            manifest.children.insert(id.into(), after.split_whitespace().map(String::from).collect());
        }
        manifest
    }

    fn thing(name: &str, kind: &str, how: &str, from: &[&str]) -> Json {
        json!({
            "resource_type": kind, "package_name": "shop", "source_name": "raw", "name": name, "identifier": name, "alias": name, "schema": "main",
            "fqn": ["shop", name], "raw_code": name, "config": {"materialized": how}, "depends_on": {"nodes": from},
        })
    }

    fn read(all: &Json) -> Manifest {
        let seat = Seat::alone(Site::workshop(Path::new("")), PathBuf::new(), "shop".into());
        Manifest::read(all, &seat, ("shop", Path::new("")), "", &Profile::default(), &|_| None)
    }

    #[test]
    fn knows_what_starts_over_when_someone_asks_for_that() {
        let mut nodes = json!({
            "always": thing("always", "model", "incremental", &[]), "asked": thing("asked", "model", "incremental", &[]),
            "never": thing("never", "model", "incremental", &[]), "plain": thing("plain", "model", "table", &[]),
            "seed": thing("seed", "seed", "seed", &[]), "past": thing("past", "snapshot", "snapshot", &[]),
        });
        nodes["always"]["config"]["full_refresh"] = true.into();
        nodes["never"]["config"]["full_refresh"] = false.into();
        let manifest = read(&json!({"metadata": {"project_name": "shop"}, "nodes": nodes}));
        let lasts: Vec<&str> = manifest.nodes.iter().filter(|node| node.lasts).map(|node| node.name.as_str()).collect();
        assert_eq!(lasts, ["asked", "seed"]);
    }

    /// The sales are made from the orders, and from "inside" and "other" as well. A test compares them with "beside". What's inside
    /// and beside is only SQL. The other one has to be built again too, but not the twin, which stands next to the sales.
    #[test]
    fn an_order_changes_with_what_dbt_does_for_it() {
        let changes = |edit: &dyn Fn(&mut Json)| {
            let mut all = json!({
                "metadata": {"project_name": "shop"},
                "sources": {"orders": thing("orders", "source", "", &[])},
                "nodes": {
                    "inside": thing("inside", "model", "ephemeral", &[]),
                    "beside": thing("beside", "model", "ephemeral", &[]),
                    "other": thing("other", "model", "table", &[]),
                    "sales": thing("sales", "model", "table", &["orders", "inside", "other"]),
                    "twin": thing("twin", "model", "table", &["inside", "other"]),
                    "sure": thing("sure", "test", "test", &["sales", "beside"]),
                },
            });
            let only = ["orders", "other", "sales"].map(|name| format!("table.main.{name}"));
            let order = Order { only: Some(only.into()), ..Order::default() };
            let print = |all: &Json| read(all).print(&order);
            let before = print(&all);
            edit(&mut all["nodes"]);
            print(&all) != before
        };
        let edited = |name: &str| changes(&|nodes| nodes[name]["raw_code"] = "something else".into());
        assert_eq!(["sales", "other", "inside", "beside", "sure", "twin"].map(edited), [true, true, true, true, true, false]);
        let added = |from: &str| changes(&|nodes| nodes["new"] = thing("new", "model", "view", &[from]));
        assert_eq!(["orders", "sales", "twin", "inside"].map(added), [true, true, false, false]);
        assert!(changes(&|nodes| nodes["twin"]["depends_on"]["nodes"] = json!(["orders"])));
    }

    #[test]
    fn finds_the_tables_that_code_names_by_itself() {
        let names = |text: &str| {
            let mut found = BTreeSet::new();
            names_in(text, "Analytics", &mut found);
            found.into_iter().collect::<Vec<_>>()
        };
        assert_eq!(names("select * from Raw.Orders o join \"legacy\".\"Prices\" p on true"), ["legacy.prices", "raw.orders"]);
        assert_eq!(names("insert into {{ target.schema }}.log select 1.5, now()"), ["1.5", "analytics.log"]);
        assert_eq!(
            names("{{- schema -}}.audit, {{ keep('ops.runs') }}, shop.raw.lines."),
            ["analytics.audit", "ops.runs", "raw.lines", "shop.raw"]
        );
        assert_eq!(names("select a . b, {{ ref('orders') }}.id, .5, x."), Vec::<String>::new());
        let left = |text: &str| names(&without_comments(text));
        assert_eq!(left("{# a.a #} select b.b -- c.c\n from d.d /* e.e\n f.f */ join {{ look('g.g') }} --h.h"), ["b.b", "d.d", "g.g"]);
        assert_eq!(left("select a.a {# never ends, b.b"), ["a.a"]);
        // What's in quotes only looks like that.
        assert_eq!(left("select coalesce(max(code), '--') from a.a join \"/*\".b on '{#' = c.c -- it's d.d"), ["a.a", "c.c"]);
    }

    #[test]
    fn hears_when_dbt_only_remembers_something() {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("sales.sql"), "select * from {{ ref('orders') }}").unwrap();
        fs::write(folder.path().join("all.yml"), "exposures: [{name: board, depends_on: [ref('sales')]}]").unwrap();
        let over = |line: &str| is_over(&format!("Compilation Error\n  {line}\n"), folder.path());
        assert!(!over("Model 'model.shop.sales' (sales.sql) depends on a node named 'orders' which was not found"));
        assert!(over("Model 'model.shop.sales' (sales.sql) depends on a node named 'prices' which was not found"));
        assert!(over("Exposure 'exposure.shop.list' (all.yml) depends on a source named 'raw.prices' which was not found"));
        assert!(over("Model 'model.shop.sales' (sales.sql) depends on a source named 'old.orders' which was not found"));
        assert!(over("Model 'model.shop.old' (old.sql) depends on a node named 'orders' in package 'x' which was not found"));
        assert!(!over("Model 'model.shop.sales' (sales.sql) has a problem") && !over("depends on nothing"));
        // A longer name is another one.
        fs::write(folder.path().join("sales.sql"), "select * from {{ ref('orders_v2') }}").unwrap();
        assert!(over("Model 'model.shop.sales' (sales.sql) depends on a node named 'orders' which was not found"));
        // Only the files of the project count, whatever else is in there.
        fs::write(folder.path().join("secret"), "").unwrap();
        for far in [folder.path().join("secret").display().to_string(), "../sales.sql".into()] {
            assert!(!over(&format!("Model 'x' ({far}) depends on a node named 'y' which was not found")), "{far}");
        }
    }

    /// A number that a model looks up is in its SQL, and not where it came from.
    #[test]
    fn remembers_which_tables_a_macro_names() {
        let sql = |code: &str, uses: &[&str]| json!({"macro_sql": code, "depends_on": {"macros": uses}});
        let all = json!({
            "macro.shop.top": sql("{% macro top() %}{{ look('raw.prices') }}{% endmacro %}", &["macro.shop.look", "macro.dbt.run_query"]),
            "macro.shop.look": sql("{% macro look(table) %} select max(price) from {{ table }} join {{ schema }}.rates {% endmacro %}", &[]),
            "macro.dbt.run_query": sql("select * from other.things", &[]),
            "macro.shop.unused": sql("select * from raw.unused", &[]),
        });
        let mut macros = Macros { all: &all, known: HashMap::new(), names: HashMap::new(), setting: &|_| None };
        let model = json!({"raw_code": "select {{ top() }} from Raw.Orders", "depends_on": {"macros": ["macro.shop.top"]}});
        let found = macros.names(&model, "main");
        assert_eq!(found.iter().map(String::as_str).collect::<Vec<_>>(), ["main.rates", "raw.orders", "raw.prices"]);
        let named = |schema: &str, name: &str| is_in(&found, &Name::new(schema, name));
        assert!(named("raw", "prices") && named("raw", "Orders") && !named("raw", "unused") && !named("other", "things"));
    }

    #[test]
    fn everything_after_something_goes_without_saying() {
        let all =
            ["source.a: model.b model.c", "model.b: model.d", "model.c: model.d exposure.e", "model.d", "exposure.e", "source.z: model.c"];
        let said = |all: &[&str], wanted: &str| {
            let wanted: Vec<String> = wanted.split_whitespace().map(String::from).collect();
            known(all).point_at(&wanted).replace(['\''], "")
        };
        assert_eq!(said(&all, "source.a model.b model.c model.d exposure.e"), "source:source.a+");
        assert_eq!(said(&all, "model.c model.d exposure.e"), "fqn:model.c+,path:model.c.sql+");
        // Nothing comes along that isn't in the list, not even further down.
        assert_eq!(
            said(&all, "source.a model.b model.c model.d"),
            "source:source.a fqn:model.b+,path:model.b.sql+ fqn:model.c,path:model.c.sql"
        );
        assert_eq!(
            said(&all, "source.a model.b model.c exposure.e"),
            "source:source.a fqn:model.b,path:model.b.sql fqn:model.c,path:model.c.sql fqn:exposure.e,path:exposure.e.sql"
        );
        assert_eq!(said(&all, "model.b"), "fqn:model.b,path:model.b.sql");
        assert_eq!(said(&all, "model.d exposure.e"), "fqn:model.d,path:model.d.sql fqn:exposure.e,path:exposure.e.sql");
        // A function has no machine, so it's never in the list.
        assert_eq!(said(&["model.b: function.f"], "model.b"), "fqn:model.b,path:model.b.sql");
        assert_eq!(said(&all, ""), "");
    }

    /// Linux doesn't start a command that's longer than 128 kB.
    #[test]
    fn a_long_command_still_gets_there() {
        let folder = tempfile::tempdir().unwrap();
        let ids: Vec<String> = (0..3000).map(|n| format!("model.it's number {n} of a lot of them")).collect();
        let mut manifest = known(&ids.iter().map(String::as_str).collect::<Vec<_>>());
        // Otherwise dbt would only hear about the first one.
        manifest.children.insert(ids[0].clone(), vec!["model.other".into()]);
        let dbt = Dbt {
            program: "printf '%s\n'".into(),
            seat: Seat::alone(Site::workshop(folder.path()), folder.path().join("it's here"), "x".into()),
            profile: Profile { target: "dev".into(), ..Profile::default() },
            origin: None,
            packages: "dbt_packages".into(),
            manifest: Arc::new(manifest),
            print: String::new(),
        };
        let build = |some: &[String]| {
            let order = Order { only: Some(some.iter().cloned().collect()), ..Order::default() };
            let command = dbt.build("x", &order).unwrap();
            let said = std::process::Command::new("sh").args(["-c", &command]).output().unwrap();
            let said = String::from_utf8(said.stdout).unwrap();
            (command, said.lines().filter(|line| line.starts_with("fqn:model.it's number ")).count())
        };
        let (command, heard) = build(&ids);
        assert!(command.len() < 1000, "{command}");
        assert_eq!(heard, ids.len());
        assert_eq!(build(&ids[..10]).1, 10);
    }
}
