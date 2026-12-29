//! A pipeline of someone's own code, as it's described in gremlin.yml.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    env, fs,
    ops::Range,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};
use sha2::{Digest, Sha256};

use crate::{
    dbt::{self, Dbt, Seat, stray},
    files::{Ledger, Library, News, Source, inside},
    jinja::{Relation, quote_ident, quote_text},
    lineage::{self, Said, Seen},
    postgres::{Address, Catalog, Name, Thing, encode, is_address, scheme, with_views},
    process::Surroundings,
    production::hex,
    project::{Check, Kind, Maker, Node, PROFILES_DIR, Profile, Project, Way, blank, hash},
    runner::database_name,
    warehouse::own_folder,
    yaml,
};

pub const FILE: &str = "gremlin.yml";
/// A host that can't exist. Whatever leads to production leads here while Gremlin runs a step.
pub const NOWHERE: &str = "gremlin-keeps-this-out-of-reach.invalid";
/// The name or the password that goes with it.
const NOBODY: &str = "none";
/// Parts of a name that say that there's a secret behind it.
const TELLING: [&str; 9] = ["PASSWORD", "PASSWD", "PASS", "PWD", "SECRET", "TOKEN", "KEY", "CREDENTIAL", "CREDENTIALS"];
/// Where Postgres' own programs look when nobody tells them where to go.
const USUAL: [&str; 6] = ["PGHOST", "PGHOSTADDR", "PGPORT", "PGDATABASE", "PGSERVICE", "PGSERVICEFILE"];

/// The settings that say where a database is: one with everything in it, or one for every part.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Slot {
    Whole(String),
    Parts { host: String, port: Option<String>, name: String, user: Option<String>, password: Option<String> },
}

impl Slot {
    fn read(value: &Json, place: &str) -> Result<Self> {
        if let Some(name) = value.as_str() {
            return Ok(Self::Whole(setting(name, place)?));
        }
        let Json::Object(parts) = value else {
            bail!("{FILE}: '{place}' has to be the name of a setting, or a list of names for host, port, name, user and password");
        };
        only(parts, &["host", "port", "name", "user", "password"], place)?;
        let part = |key: &str| {
            let place = format!("{place}.{key}");
            parts.get(key).map(|value| setting(value.as_str().unwrap_or_default(), &place)).transpose()
        };
        let needed = |key: &str| {
            part(key)?.with_context(|| {
                format!("{FILE}: '{place}' has no '{key}'. Without it, Gremlin can't be sure that your code ends up in the right database.")
            })
        };
        Ok(Self::Parts {
            host: needed("host")?,
            name: needed("name")?,
            port: part("port")?,
            user: part("user")?,
            password: part("password")?,
        })
    }

    pub fn names(&self) -> Vec<&str> {
        match self {
            Self::Whole(name) => vec![name],
            Self::Parts { host, port, name, user, password } => [Some(host), port.as_ref(), Some(name), user.as_ref(), password.as_ref()]
                .into_iter()
                .flatten()
                .map(String::as_str)
                .collect(),
        }
    }

    /// What these settings have to be for code to end up in this database.
    fn lead_to(&self, address: &Address, database: &str, settings: &Settings) -> Vec<(String, String)> {
        let Self::Parts { host, port, name, user, password } = self else {
            let Self::Whole(name) = self else { return Vec::new() };
            return vec![(name.clone(), address.with_database_like(database, settings.get(name).as_deref()))];
        };
        let login = address.setting("user").map(String::from).or_else(|| env::var("USER").ok()).unwrap_or_default();
        let mut all = vec![(host.clone(), address.host()), (name.clone(), database.into())];
        all.extend(port.clone().map(|key| (key, address.port().into())));
        all.extend(user.clone().map(|key| (key, login)));
        all.extend(password.clone().map(|key| (key, address.password().unwrap_or_default().into())));
        all
    }

    /// Where these settings lead now.
    pub fn address(&self, settings: &Settings) -> Result<Address> {
        let get = |name: &str| {
            let value = settings.get(name).filter(|value| !value.trim().is_empty());
            value.with_context(|| {
                format!("There's no setting called {name}. It says where production is. It can also be in a file called .env.")
            })
        };
        let (address, name) = match self {
            Self::Whole(name) => (Address::parse(&get(name)?).with_context(|| format!("Can't use what's in {name}"))?, name),
            Self::Parts { host, port, name, user, password } => {
                let mut all = vec![("host", get(host)?), ("dbname", get(name)?)];
                let more = [("port", port), ("user", user), ("password", password)];
                for (key, name) in more.into_iter().filter_map(|(key, name)| Some((key, name.as_ref()?))) {
                    all.push((key, get(name)?));
                }
                let words = all.iter().map(|(key, value)| format!("{key}='{}'", value.replace('\\', r"\\").replace('\'', r"\'")));
                (Address::parse(&words.collect::<Vec<_>>().join(" ")).context("Can't use these settings")?, host)
            }
        };
        if address.host().contains(',') {
            bail!("There are several servers in {name}. Gremlin has to know which one production is, so name one.");
        }
        Ok(address)
    }

    /// Which server this leads to, and as whom.
    fn login(&self, settings: &Settings) -> Option<(String, String, String)> {
        let (host, port, user) = match self {
            Self::Whole(name) => {
                let address = Address::parse(&settings.get(name)?).ok()?;
                (address.host(), address.port().to_string(), address.setting("user").map(String::from))
            }
            Self::Parts { host, port, user, .. } => {
                let get = |name: &Option<String>| name.as_ref().and_then(|name| settings.get(name));
                (settings.get(host)?, get(port).unwrap_or_else(|| "5432".into()), get(user))
            }
        };
        let here = host.starts_with('/') || ["localhost", "127.0.0.1", "::1"].contains(&host.as_str());
        Some((
            if here { "localhost".into() } else { host.to_lowercase() },
            port,
            user.or_else(|| env::var("USER").ok()).unwrap_or_default(),
        ))
    }

    /// Not left out: code that reads a .env file would fill in what's missing. Not empty either: Postgres
    /// takes that for the database on this computer.
    fn lead_nowhere(&self, settings: &Settings) -> Vec<(String, String)> {
        match self {
            Self::Whole(name) => {
                // Written in the same way, because the code expects that.
                let now = settings.get(name).filter(|now| is_address(now));
                let away = match now.as_deref().map(scheme) {
                    None => format!("postgresql://{NOWHERE}/none"),
                    Some(Some(scheme)) => format!("{scheme}://{NOWHERE}/none"),
                    Some(None) => format!("host={NOWHERE} dbname=none"),
                };
                vec![(name.clone(), away)]
            }
            Self::Parts { host, port, name, user, password } => {
                let mut all = vec![(host.clone(), NOWHERE.into()), (name.clone(), "none".into())];
                all.extend(port.clone().map(|key| (key, "5432".into())));
                all.extend([user, password].into_iter().flatten().map(|key| (key.clone(), NOBODY.into())));
                all
            }
        }
    }
}

/// The name of an environment variable. Someone who fills in the connection itself hears about it here,
/// before it ends up in git.
fn setting(name: &str, place: &str) -> Result<String> {
    let fine = |c: char| c.is_ascii_alphanumeric() || c == '_';
    if name.is_empty() || !name.chars().all(fine) || name.starts_with(|c: char| c.is_ascii_digit()) {
        bail!("{FILE}: '{place}' has to be the name of a setting, such as TARGET_DB. The connection itself doesn't belong in this file.");
    }
    Ok(name.into())
}

/// What a step does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Work {
    /// A command of someone's own.
    #[default]
    Command,
    /// Gremlin copies the raw data of a dbt project.
    Sources,
    /// dbt builds and checks everything.
    Dbt,
}

/// One part of a pipeline. Mostly that's a command of someone's own.
#[derive(Clone, Debug)]
pub struct Step {
    pub name: String,
    pub run: String,
    pub work: Work,
    /// For dbt: changes when something in the project would come out in another way, or when the raw data comes from another place.
    pub version: String,
    /// The other system that it brings data in from.
    pub from: Option<String>,
    /// Only for a new database, such as a script that makes the tables.
    pub once: bool,
    /// It does something that can't be tried out.
    pub only_release: bool,
    /// The settings with another Postgres that it needs, such as the one that it gets its data from.
    pub uses: Vec<String>,
    /// The files that belong to it, as far as Gremlin can tell. Also the ones that it writes itself.
    pub files: Vec<Source>,
    /// Changes when the command or one of its files does, unless a step did that itself.
    pub fingerprint: String,
    /// What's different since it ran.
    pub news: News,
    /// Why it's too dangerous to run.
    pub danger: Option<String>,
    /// The folder where dbt has to look for profiles.yml when this step starts it by itself. None when that can be any of them.
    pub profiles: Option<PathBuf>,
    /// For dbt: the folder of its project, seen from this one, and the output in profiles.yml that it always uses.
    pub folder: PathBuf,
    pub target: Option<String>,
}

impl Step {
    /// Whether it only runs when someone asks for it, or when it has changed.
    pub fn rests(&self) -> bool {
        self.once || self.from.is_some()
    }

    /// Whether its code says that it writes in this table. A program that never says where it writes gets the
    /// benefit of the doubt as soon as it mentions the table.
    pub fn may_write(&self, name: &Name) -> bool {
        let flows = self.said().flows;
        if flows.is_empty() { self.mentions(name) } else { flows.iter().any(|flow| flow.into.is(name)) }
    }

    /// Everything that the SQL in its code says.
    fn said(&self) -> Said {
        let mut said = Said::default();
        self.say(&mut said);
        said
    }

    fn say(&self, said: &mut Said) {
        // A command can have SQL in it as well.
        lineage::strings(&self.run, "#").iter().for_each(|sql| said.add(sql));
        for (file, text) in self.files.iter().filter_map(|file| Some((file, file.text()?))) {
            if file.is("sql") {
                said.add(text);
            } else {
                lineage::strings(text, file.comment().unwrap_or("#")).iter().for_each(|sql| said.add(sql));
            }
        }
    }

    pub fn mentions(&self, name: &Name) -> bool {
        self.files.iter().filter_map(Source::text).chain([self.command()]).any(|text| lineage::has_name(text, &name.name))
    }

    /// What it's told to do.
    pub fn order(&self) -> String {
        let version = Some(&self.version).filter(|version| !version.is_empty());
        digest([&self.run].into_iter().chain(&self.uses).chain(version).map(String::as_str))
    }

    /// The command to find files with. dbt says itself which ones it has.
    pub fn command(&self) -> &str {
        if self.work == Work::Command { &self.run } else { "" }
    }

    /// Finds out what's different since the last time that it ran, and so which version of it this is.
    fn compare(&mut self, root: &Path, trace: Option<&Trace>, ledger: &Ledger, earlier: impl Fn(&str) -> bool + Copy) {
        let order = self.order();
        let telling = ledger.telling(&self.name, &self.files, self.rests(), earlier);
        let about: Vec<(String, &str)> = telling.into_iter().map(|file| (file.name(), file.print())).collect();
        let version = digest([order.as_str()].into_iter().chain(about.iter().flat_map(|(name, print)| [name.as_str(), print])));
        // The last time can be one that didn't get to the end. If someone undoes what they did after it did, that's fine too.
        let tries = trace.and_then(|trace| trace.half.as_deref()).into_iter().chain(trace.filter(|trace| trace.ever()));
        (self.news, self.fingerprint) = (News::Changed, version);
        for last in tries {
            let news = match last.order == order {
                true => ledger.news(root, &self.name, &self.files, &last.files, earlier),
                false => News::Changed,
            };
            // Any other step runs every time, so what an earlier one gives it is never news.
            if news == News::Nothing || (news == News::Fed && !self.rests()) || last.fingerprint == self.fingerprint {
                (self.news, self.fingerprint) = (News::Nothing, last.fingerprint.clone());
                return;
            }
            self.news = news;
        }
    }
}

/// One short text for all of these, in this order.
fn digest<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    let mut all = Sha256::new();
    for part in parts {
        all.update(part.as_bytes());
        all.update([0]);
    }
    hex(&all.finalize())[..16].into()
}

/// A check that someone asked for.
#[derive(Clone, Debug)]
struct Wanted {
    table: Name,
    name: String,
    column: Option<String>,
    blocking: bool,
    sql: String,
}

#[derive(Clone, Debug)]
pub struct Pipeline {
    pub name: String,
    pub database: Slot,
    pub build_on: String,
    pub targets: Vec<(String, Slot)>,
    pub steps: Vec<Step>,
    checks: Vec<Wanted>,
    notices: Vec<String>,
    /// What dbt knows about its project, when it does some or all of the work.
    pub dbt: Option<Arc<Dbt>>,
    /// The settings that its profiles.yml takes a server from, and those with a password. Only Gremlin itself needs what's in there.
    servers: BTreeSet<String>,
    passwords: BTreeSet<String>,
}

/// What a step did the last times that it ran.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trace {
    pub writes: BTreeSet<Name>,
    pub reads: BTreeSet<Name>,
    /// The tables that it left empty, for a step after it to fill.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub empties: BTreeSet<Name>,
    /// The version of the step that did this. Empty if it never got to the end.
    pub fingerprint: String,
    /// What it did when it started again after that and didn't get to the end. What it left behind can still be
    /// there, and nobody knows whether that's right.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub half: Option<Box<Trace>>,
    /// What it was told to do.
    #[serde(default)]
    pub order: String,
    /// What was in the files that it uses, by name.
    #[serde(default)]
    pub files: BTreeMap<String, String>,
}

impl Trace {
    pub fn ever(&self) -> bool {
        !self.fingerprint.is_empty()
    }

    /// Whether this version of the step has done all of its work.
    pub fn is_done(&self, step: &Step) -> bool {
        self.fingerprint == step.fingerprint && self.half.is_none()
    }

    /// The same for a step that still has to do this again, somewhere else. So what it made before can still turn up.
    pub fn to_come(&self) -> Self {
        Self { half: Some(Box::default()), ..self.clone() }
    }

    /// It starts now, and may never get to the end.
    pub fn begin(&mut self, step: &Step) {
        let half = self.half.get_or_insert_default();
        if half.fingerprint != step.fingerprint {
            half.writes.retain(|name| step.mentions(name));
            half.reads.retain(|name| step.mentions(name));
            half.fingerprint.clone_from(&step.fingerprint);
        }
        half.order = step.order();
        half.files = step.files.iter().map(|file| (file.name(), file.print().to_string())).collect();
    }
}

/// By step.
pub type Traces = BTreeMap<String, Trace>;

/// Whether Gremlin runs this project step by step on Postgres: someone's own code, or dbt.
pub fn exists(root: &Path) -> bool {
    root.join(FILE).is_file() || dbt::is_here(root)
}

/// Refuses what nobody would ever notice: a setting with a typing error in it.
fn only(map: &Map<String, Json>, known: &[&str], place: &str) -> Result<()> {
    match map.keys().find(|key| !known.contains(&key.as_str())) {
        Some(key) => bail!("{FILE}: '{key}' in {place} isn't something Gremlin knows. It knows {}.", known.join(", ")),
        None => Ok(()),
    }
}

fn text(value: &Json, place: &str) -> Result<String> {
    let text = value.as_str().map(str::trim).unwrap_or_default();
    if text.is_empty() {
        bail!("{FILE}: {place} is missing, or isn't text");
    }
    Ok(text.into())
}

impl Pipeline {
    /// The pipeline in this folder, whichever kind it is. dbt only reads its project again when something is different.
    pub fn read(root: &Path, settings: &Settings, library: &mut Library, last: Option<&Self>) -> Result<Self> {
        let last = last.and_then(|last| last.dbt.as_deref());
        if !root.join(FILE).is_file() {
            return Self::of_dbt(Seat::workshop(root)?, settings, last);
        }
        let pipeline = Self::load(root, settings, library)?;
        let Some(step) = pipeline.dbt_step() else { return Ok(pipeline) };
        let seat = Seat::of_step(step, root, root, own_folder(root)?.join("dbt"), database_name(root, &pipeline.name));
        pipeline.asked(seat, root, settings, last)
    }

    /// The same for when it's clear already where dbt works. `root` has the files of this version.
    pub fn at(seat: Seat, root: &Path, settings: &Settings, library: &mut Library, last: Option<&Dbt>) -> Result<Self> {
        if seat.alone { Self::of_dbt(seat, settings, last) } else { Self::load(root, settings, library)?.asked(seat, root, settings, last) }
    }

    /// The same pipeline, now that dbt has said what's in its part of it.
    pub fn asked(mut self, seat: Seat, root: &Path, settings: &Settings, last: Option<&Dbt>) -> Result<Self> {
        self.ask(seat, settings, last)?;
        self.compare(root, &Traces::new(), &Ledger::default());
        Ok(self)
    }

    /// Whether this is a dbt project by itself. In gremlin.yml, dbt is only one of the steps.
    pub fn only_dbt(&self) -> bool {
        self.steps.iter().any(|step| step.work == Work::Sources)
    }

    /// The step where dbt does its work.
    pub fn dbt_step(&self) -> Option<&Step> {
        self.steps.iter().find(|step| step.work == Work::Dbt)
    }

    /// Whether dbt has had its turn before this step. It only tests when it builds, so what it said then stays that way.
    pub fn follows_dbt(&self, step: &Step) -> bool {
        self.steps.iter().take_while(|other| other.name != step.name).any(|other| other.work == Work::Dbt)
    }

    /// What people should know about steps that change something after dbt tested it.
    pub fn untested(&self, nodes: &[Node], catalog: &Catalog, traces: &Traces) -> Vec<String> {
        let tests = nodes.iter().flat_map(|node| node.checks.iter().filter(|check| check.dbt.is_some()).map(move |check| (node, check)));
        let tested: BTreeSet<&String> = tests.flat_map(|(node, check)| check.needs.iter().chain([&node.id])).collect();
        let after = self.steps.iter().filter(|step| self.follows_dbt(step));
        let changes = after.filter_map(|step| {
            let writes = with_views(&traces.get(&step.name)?.writes, catalog);
            let names: Vec<String> = writes.iter().filter(|name| tested.contains(&table_id(name))).map(Name::to_string).collect();
            let them = if names.len() == 1 { "it" } else { "them" };
            (!names.is_empty()).then(|| {
                format!(
                    "dbt tests {} before the step {} changes {them}, and not again after that. What has to be right at the end needs a check \
                     in {FILE}.",
                    names.join(", "),
                    step.name
                )
            })
        });
        changes.collect()
    }

    /// The place of the step with dbt, when this is how someone asks for all of that. Every other step stands for what it makes.
    pub fn all_of_dbt(&self, id: &str) -> Option<usize> {
        self.steps.iter().position(|step| step.work == Work::Dbt && id.strip_prefix("step.") == Some(&step.name))
    }

    /// Whether dbt makes this, whoever else writes in it.
    pub fn is_in_dbt(&self, node: &Node) -> bool {
        self.dbt_step().is_some_and(|step| node.makers.iter().any(|maker| maker.step == step.name))
    }

    /// The pipeline of a dbt project: Gremlin brings the raw data in, and dbt does the rest.
    pub fn of_dbt(seat: Seat, settings: &Settings, last: Option<&Dbt>) -> Result<Self> {
        let name = Project::name(&seat.site.files)?;
        let step = |name: &str, work: Work| Step {
            name: name.into(),
            run: String::new(),
            work,
            version: String::new(),
            from: None,
            once: false,
            only_release: false,
            uses: Vec::new(),
            files: Vec::new(),
            fingerprint: String::new(),
            news: News::Changed,
            danger: None,
            profiles: None,
            folder: PathBuf::new(),
            target: None,
        };
        let mut pipeline = Self {
            servers: BTreeSet::new(),
            passwords: BTreeSet::new(),
            database: for_dbt(),
            build_on: dbt::BUILD_ON.into(),
            targets: Vec::new(),
            steps: vec![step(dbt::SOURCES, Work::Sources), step(dbt::BUILD, Work::Dbt)],
            checks: Vec::new(),
            notices: Vec::new(),
            dbt: None,
            name,
        };
        let root = seat.root.clone();
        pipeline.ask(seat, settings, last)?;
        pipeline.compare(&root, &Traces::new(), &Ledger::default());
        Ok(pipeline)
    }

    /// Lets dbt say what's in its project.
    fn ask(&mut self, seat: Seat, settings: &Settings, last: Option<&Dbt>) -> Result<()> {
        self.servers = Project::asked_for(&seat.site.root, settings, &["host"])?;
        self.passwords = Project::asked_for(&seat.site.root, settings, &["password", "pass"])?;
        let server = self.server(settings)?;
        let step = self.dbt_step().context("There's no dbt in this pipeline")?;
        let around = self.surroundings(step, settings, &server, &seat.database);
        let read = Dbt::new(seat, settings)?.read(settings, &around, last);
        // What a macro prints can be in there.
        self.adopt(read.map_err(|why| anyhow!(settings.secrets(self).hide(&format!("{why:#}"))))?);
        Ok(())
    }

    /// Goes on with what dbt says about the project now.
    pub fn adopt(&mut self, read: Dbt) {
        for step in &mut self.steps {
            match step.work {
                Work::Command => {}
                Work::Sources => {
                    let names: Vec<String> = read.manifest.raw().into_iter().map(|(_, name)| name.to_string()).collect();
                    step.from = Some(read.origin());
                    step.run = format!("Copy {} from {}", names.join(", "), read.origin());
                    step.version = read.origin_print();
                }
                Work::Dbt => {
                    step.run = dbt::run(&step.folder);
                    step.version.clone_from(&read.manifest.version);
                }
            }
        }
        self.dbt = Some(Arc::new(read));
    }

    /// What gremlin.yml says. When one of the steps is dbt, that hasn't said anything yet.
    pub fn load(root: &Path, settings: &Settings, library: &mut Library) -> Result<Self> {
        let written = fs::read_to_string(root.join(FILE)).with_context(|| format!("Can't read {FILE}"))?;
        let yml = yaml::parse(&written).with_context(|| format!("{FILE} isn't valid YAML"))?;
        let Json::Object(yml) = yml else { bail!("{FILE} is empty. docs/custom-code.md shows what goes in it.") };
        only(&yml, &["name", "database", "build_on", "targets", "steps", "checks"], "this file")?;
        let name = text(&yml.get("name").cloned().unwrap_or_default(), "'name'")?;
        let need = |key: &str, about: &str| yml.get(key).with_context(|| format!("{FILE} has no '{key}'. That's {about}."));
        let database =
            Slot::read(need("database", "the name of the setting that your code reads its Postgres connection from")?, "database")?;
        let build_on = need("build_on", "the name of the setting with a Postgres where Gremlin may make databases")?;
        let build_on = setting(build_on.as_str().unwrap_or_default(), "build_on")?;
        let targets = match yml.get("targets") {
            None | Some(Json::Null) => Vec::new(),
            Some(Json::Object(all)) => {
                all.iter().map(|(name, value)| Ok((name.clone(), Slot::read(value, &format!("targets.{name}"))?))).collect::<Result<_>>()?
            }
            Some(_) => bail!("{FILE}: 'targets' has to be a list of names with a setting behind each"),
        };
        for (target, slot) in &targets {
            let ours: Vec<&str> = database.names().into_iter().chain([build_on.as_str()]).collect();
            if let Some(same) = slot.names().into_iter().find(|name| ours.contains(name)) {
                bail!(
                    "{FILE}: {same} can't lead to {target} as well as to the database that Gremlin builds in. \
                     Give {target} a setting of its own, such as PROD_DB."
                );
            }
        }

        let Some(Json::Array(list)) = yml.get("steps") else {
            bail!("{FILE} has no 'steps'. Those are the commands of your pipeline, in order.")
        };
        let mut steps: Vec<Step> = Vec::new();
        for (i, step) in list.iter().enumerate() {
            let step = Step::read(step, &format!("step {}", i + 1))?;
            if steps.iter().any(|other| other.name == step.name) {
                bail!("{FILE} has two steps called '{}'", step.name);
            }
            if step.work == Work::Dbt {
                if let Some(other) = steps.iter().find(|other| other.work == Work::Dbt) {
                    bail!(
                        "{FILE} has two steps with dbt, {} and {}. Gremlin can only work with one in a pipeline, and that builds the whole project.",
                        other.name,
                        step.name
                    );
                }
                let (place, real) = (root.join(&step.folder), root.canonicalize()?.join(&step.folder));
                let folder = if step.folder == Path::new("") { "this folder".into() } else { step.folder.display().to_string() };
                if !place.join("dbt_project.yml").is_file() {
                    bail!("{FILE}: the step {} is a dbt project, but there's no dbt_project.yml in {folder}", step.name);
                }
                if place.canonicalize()? != real {
                    bail!("{FILE}: {folder} is a link. The dbt project of the step {} has to be in this folder itself.", step.name);
                }
            }
            steps.push(step);
        }
        if steps.iter().all(|step| step.only_release) {
            bail!("{FILE} has no steps that Gremlin can run");
        }
        for step in &steps {
            for name in &step.uses {
                let target = targets.iter().find(|(_, slot)| slot.names().contains(&name.as_str())).map(|(target, _)| target.as_str());
                let ours =
                    (database.names().contains(&name.as_str()) || *name == build_on).then_some("the database that Gremlin builds in");
                if let Some(place) = target.or(ours) {
                    bail!("{FILE}: the step {} can't use {name}, because that leads to {place}", step.name);
                }
            }
        }
        let checks = match yml.get("checks") {
            None | Some(Json::Null) => Vec::new(),
            Some(Json::Object(all)) => {
                let all = all.iter().map(|(key, value)| if is_sql(key) { own_check(root, key, value) } else { table_checks(key, value) });
                all.collect::<Result<Vec<_>>>()?.concat()
            }
            Some(_) => bail!("{FILE}: 'checks' has to be a list of tables with their checks"),
        };
        let mut notices = Vec::new();
        let ours = Slot::Whole(build_on.clone()).login(settings);
        for (target, slot) in targets.iter().filter(|(_, slot)| ours.is_some() && slot.login(settings) == ours) {
            notices.push(format!(
                "{build_on} and {} lead to the same Postgres, with the same login. A step that names a database by itself can get into \
                 {target} that way. Give Gremlin a login that can't, or another Postgres.",
                slot.names()[0]
            ));
        }
        let (dbt, servers, passwords) = (None, BTreeSet::new(), BTreeSet::new());
        let mut pipeline = Self { name, database, build_on, targets, steps, checks, notices, dbt, servers, passwords };
        pipeline.look(library);
        for at in 0..pipeline.steps.len() {
            pipeline.guard(at, root, settings, None);
        }
        pipeline.compare(root, &Traces::new(), &Ledger::default());
        Ok(pipeline)
    }

    /// What the checks look at.
    pub fn queries(&self) -> Vec<String> {
        self.checks.iter().map(|check| format!("{} {}", check.table, check.sql)).collect()
    }

    pub fn step(&self, name: &str) -> Option<&Step> {
        self.steps.iter().find(|step| step.name == name)
    }

    /// Finds the files behind every step, the way they are now.
    pub fn look(&mut self, library: &mut Library) {
        let found = library.find(self.steps.iter().map(Step::command));
        for (step, files) in self.steps.iter_mut().zip(found) {
            step.files = files;
        }
    }

    /// Finds out whether it's safe to run this step of the project in `root`, with what's in its files and with these settings. `place` is
    /// the database that it's going to work in, once that's there.
    pub fn guard(&mut self, at: usize, root: &Path, settings: &Settings, place: Option<(&Address, &str)>) {
        // Gremlin decides itself where dbt goes, and tells it not to read .env.
        if self.steps[at].work != Work::Command {
            return;
        }
        let own = self.database.names().into_iter().chain(self.targets.iter().flat_map(|(_, slot)| slot.names()));
        let danger = danger(&self.steps[at], &own.collect::<Vec<_>>(), &self.build_on, settings);
        let (stray, profiles) = match self.strays(&self.steps[at], root, settings, place) {
            Ok(folder) => (None, folder),
            Err(why) => (Some(why), Some(stray::NO_PROFILES.into())),
        };
        let step = &mut self.steps[at];
        (step.danger, step.profiles) = (danger.or(stray), profiles);
    }

    /// Where dbt has to look for profiles.yml when this step starts it by itself, or why it can't do that. dbt works in the database that's
    /// in there, and that can be the real one.
    fn strays(&self, step: &Step, root: &Path, settings: &Settings, place: Option<(&Address, &str)>) -> Result<Option<PathBuf>, String> {
        // In production, that's where it belongs.
        if step.only_release {
            return Ok(None);
        }
        let found = stray::find(root, &programs(step), settings);
        let bad = |files: &BTreeSet<PathBuf>| files.iter().find(|file| !self.leads(step, file, settings, place)).cloned();
        let real = |program: &str, file: &Path| {
            let file = file.strip_prefix(root).unwrap_or(file).display();
            let why = format!("{program} starts dbt, and that works in the database that {file} names, also when it's the real one.");
            Err(format!("{why} {}", self.instead(root)))
        };
        // What the code says itself wins from everything that Gremlin says, also when nobody sees that it starts dbt.
        if let Some((program, file)) = found.told.iter().find_map(|(program, files)| Some((program, bad(files)?))) {
            return real(program, &file);
        }
        let known: BTreeSet<PathBuf> = found.told.iter().flat_map(|(_, files)| files).cloned().collect();
        let files = found.usual.as_ref().unwrap_or(&known);
        let bad = bad(files);
        let only = files.first().filter(|_| files.len() == 1 && bad.is_none());
        let folder = only.and_then(|file| std::path::absolute(file.parent()?).ok());
        let Some(program) = &found.works else { return Ok(Some(folder.unwrap_or(stray::NO_PROFILES.into()))) };
        if let Some(file) = bad {
            return real(program, &file);
        }
        if found.told.iter().any(|(_, files)| files.is_empty()) || (found.usual.is_some() && folder.is_none()) {
            let why =
                format!("{program} starts dbt, and Gremlin can't tell which profiles.yml that uses. It can be one with the real database.");
            return Err(format!("{why} {}", self.instead(root)));
        }
        Ok(Some(folder.unwrap_or(stray::NO_PROFILES.into())))
    }

    /// What someone can do instead of starting dbt with a command.
    pub fn instead(&self, root: &Path) -> String {
        if let Some(step) = self.dbt_step() {
            return format!("Gremlin can only work with dbt in the step {}, and that builds and tests the whole project.", step.name);
        }
        let folder = stray::projects(root).first().map_or("<the folder of the dbt project>".into(), |folder| folder.display().to_string());
        let folder = if folder.is_empty() { "." } else { &folder };
        format!("Use a step with \"dbt: {folder}\" instead of \"run\". Then Gremlin gives dbt a database of its own.")
    }

    /// Whether everything in this profiles.yml leads dbt to the database that Gremlin made, because that comes from the settings of this step.
    fn leads(&self, step: &Step, file: &Path, settings: &Settings, place: Option<(&Address, &str)>) -> bool {
        // Nothing real is called this, so whatever leads there comes from those settings.
        const SERVER: &str = "gremlins-own.invalid";
        const DATABASE: &str = "gremlins-own-database.invalid";
        const USED: &str = "used.invalid";
        let Ok(server) = Address::parse(&format!("host={SERVER} dbname={DATABASE}")) else { return false };
        // Some of what it uses leads to Gremlin's own database, whoever uses it.
        let ours = self.surroundings(step, settings, &server, DATABASE);
        let is_ours = |name: &String| ours.get(name).into_iter().flatten().any(|value| value.contains(SERVER) || value.contains(DATABASE));
        let used: Vec<&String> = step.uses.iter().filter(|name| !is_ours(name)).collect();
        let is_fine = |(server, database): (&Address, &str)| {
            let mut around = self.surroundings(step, settings, server, database);
            around.extend(used.iter().map(|name| ((*name).clone(), Some(USED.into()))));
            let Some(all) = Project::places(file, &around, settings, NOWHERE) else { return false };
            let is_own = |(host, name): &(String, String)| *host == server.host() && name == database;
            let is_safe = |place: &(String, String)| is_own(place) || [NOWHERE, USED].contains(&place.0.as_str());
            // dbt on another kind of database is like any other code that works there.
            all.is_empty() || (all.iter().all(is_safe) && all.iter().any(|(host, _)| host != NOWHERE))
        };
        // It can do something else with the real names, such as {{ 'shop' if env_var('PGHOST') == 'localhost' }}.
        is_fine((&server, DATABASE)) && place.is_none_or(is_fine)
    }

    /// Finds out for every step what's different since it ran. What the steps write themselves is no news.
    pub fn compare(&mut self, root: &Path, traces: &Traces, ledger: &Ledger) {
        let names: Vec<String> = self.steps.iter().map(|step| step.name.clone()).collect();
        for (at, step) in self.steps.iter_mut().enumerate() {
            step.compare(root, traces.get(&step.name.clone()), ledger, |name: &str| names[..at].iter().any(|other| other == name));
        }
    }

    /// The same pipeline with another version of this step, and what dbt said about the project then.
    pub fn with(&self, step: &Step, dbt: Option<&Arc<Dbt>>) -> Self {
        let steps = self.steps.iter().map(|old| if old.name == step.name { step } else { old });
        let mut pipeline = Self { steps: steps.cloned().collect(), ..self.clone() };
        if let Some(dbt) = dbt {
            pipeline.dbt = Some(dbt.clone());
        }
        pipeline
    }

    /// The Postgres to build on.
    pub fn server(&self, settings: &Settings) -> Result<Address> {
        let name = &self.build_on;
        let written = settings.get(name).filter(|value| !value.trim().is_empty()).with_context(|| {
            format!(
                "There's no setting called {name}. Set it to a Postgres where Gremlin may make databases, such as \
                 postgresql://me:password@localhost:5432/postgres. It can also be in a file called .env."
            )
        })?;
        let address = Address::parse(&written).with_context(|| format!("Can't use what's in {name}"))?;
        if address.host().contains(',') {
            bail!("There are several servers in {name}. Gremlin has to know which one it builds on, so name one.");
        }
        if address.setting("hostaddr").is_some() {
            // It would win from the host in every other connection of a step.
            bail!("Write the server in {name} as host instead of hostaddr");
        }
        Ok(address)
    }

    /// The settings with a Postgres that this step doesn't get to see, apart from those in gremlin.yml.
    pub fn closed(&self, step: &Step, settings: &Settings) -> Vec<String> {
        let mut own = self.database.names();
        own.extend(self.targets.iter().flat_map(|(_, slot)| slot.names()));
        let all: BTreeSet<String> = settings.all().filter(|(_, value)| is_address(value)).map(|(name, _)| name).collect();
        all.into_iter().filter(|name| *name != self.build_on && !own.contains(&name.as_str()) && !step.uses.contains(name)).collect()
    }

    /// The settings that profiles.yml takes a server or a password from, as far as this step doesn't get to see them.
    pub fn shut(&self, step: &Step) -> Vec<&str> {
        let own = |name: &&str| self.database.names().contains(name) || self.targets.iter().any(|(_, slot)| slot.names().contains(name));
        let all = self.servers.iter().chain(&self.passwords).map(String::as_str);
        all.filter(|name| !own(name) && !step.uses.iter().any(|used| used == name)).collect()
    }

    /// The settings for a step: the usual ones, but with the way to every other database cut off.
    pub fn surroundings(&self, step: &Step, settings: &Settings, address: &Address, database: &str) -> Surroundings {
        let some = |all: Vec<(String, String)>| all.into_iter().map(|(name, value)| (name, Some(value)));
        let mut all: Surroundings = settings.file.iter().map(|(name, value)| (name.clone(), Some(value.clone()))).collect();
        all.retain(|name, _| env::var_os(name).is_none());
        all.insert("PYTHONUNBUFFERED".into(), Some("1".into()));
        // Every other Postgres, unless gremlin.yml says that the step needs it.
        all.extend(some(self.closed(step, settings).into_iter().flat_map(|name| Slot::Whole(name).lead_nowhere(settings)).collect()));
        let shut = |names: &BTreeSet<String>, value: &str| {
            names.iter().filter(|name| !step.uses.contains(name)).map(|name| (name.clone(), value.to_string())).collect::<Vec<_>>()
        };
        all.extend(some(shut(&self.servers, NOWHERE)));
        all.extend(some(shut(&self.passwords, NOBODY)));
        // What Postgres' own programs use when nobody says where to go. What isn't there could still come from
        // a .env file that the code reads, so that's only for the one that can't be empty. Without a file with
        // services, no name of a service leads anywhere.
        all.insert("PGSERVICE".into(), None);
        all.extend(
            [("PGSERVICEFILE", "/dev/null"), ("PGSYSCONFDIR", "/dev/null"), ("PGHOSTADDR", "")].map(|(k, v)| (k.into(), Some(v.into()))),
        );
        all.insert("PGSSLMODE".into(), Some(address.setting("sslmode").filter(|mode| !mode.is_empty()).unwrap_or("prefer").into()));
        all.extend(address.setting("sslrootcert").map(|path| ("PGSSLROOTCERT".into(), Some(path.into()))));
        let usual = Slot::Parts {
            host: "PGHOST".into(),
            port: Some("PGPORT".into()),
            name: "PGDATABASE".into(),
            user: address.setting("user").map(|_| "PGUSER".into()),
            password: address.password().map(|_| "PGPASSWORD".into()),
        };
        all.extend(some(usual.lead_to(address, database, settings)));
        all.extend(some(Slot::Whole(self.build_on.clone()).lead_nowhere(settings)));
        all.extend(some(self.targets.iter().flat_map(|(_, slot)| slot.lead_nowhere(settings)).collect()));
        // Last, because these are the ones that have to be right.
        all.extend(some(self.database.lead_to(address, database, settings)));
        if step.work == Work::Dbt {
            all.extend(some(for_dbt().lead_to(address, database, settings)));
        }
        // dbt gets into a database with nothing but a file in the home folder, so that's shut as well. Only a new version knows the first
        // of these names, and some versions stop when they don't.
        if let Some(folder) = &step.profiles {
            let names = PROFILES_DIR.into_iter().enumerate().filter(|(i, name)| *i > 0 || settings.get(name).is_some());
            all.extend(names.map(|(_, name)| (name.to_string(), Some(folder.to_string_lossy().into_owned()))));
        }
        all
    }

    /// Which of these settings dbt sees as something else than what they are, because that leads to a database or is a password.
    pub fn hides(&self, names: BTreeSet<String>, settings: &Settings) -> Result<BTreeSet<String>> {
        let Some(step) = self.dbt_step() else { return Ok(BTreeSet::new()) };
        let around = self.surroundings(step, settings, &self.server(settings)?, "");
        Ok(names.into_iter().filter(|name| around.get(name).is_some_and(|seen| *seen != settings.get(name))).collect())
    }

    /// Everything there is to see: what Postgres has, and which step made it.
    pub fn draw(&self, catalog: &Catalog, traces: &Traces) -> Project {
        let steps: Vec<&Step> = self.steps.iter().filter(|step| !step.only_release).collect();
        let none = Trace::default();
        let of_dbt = self.dbt.as_ref().map(|dbt| dbt.manifest.own()).unwrap_or_default();
        // A table that nobody makes any more stays behind in the database, but it's no part of the pipeline.
        let made = |step: &Step| -> BTreeSet<Name> {
            let trace = traces.get(&step.name).unwrap_or(&none);
            let still = |name: &&Name| trace.fingerprint == step.fingerprint || step.mentions(name);
            // What dbt has a model for is its own, also when that has changed, or when there was nothing new to put in it.
            let known = of_dbt.iter().filter(|_| step.work == Work::Dbt);
            trace.writes.iter().filter(still).chain(known).filter(|name| catalog.contains_key(*name)).cloned().collect()
        };
        let made: Vec<BTreeSet<Name>> = steps.iter().map(|step| made(step)).collect();
        let all: BTreeSet<&Name> = made.iter().flatten().collect();
        // Whether a step works with what a table got in the run before, because it's only filled after that step.
        let fills = |some: Range<usize>, name: &Name| {
            steps[some.clone()].iter().zip(&made[some]).any(|(step, made)| !step.once && made.contains(name))
        };
        let is_old = |at: usize, name: &Name| fills(at + 1..steps.len(), name) && !fills(0..at + 1, name);
        let shown = |name: &Name| {
            let mut shown = BTreeSet::from([name.clone()]);
            lineage::behind(catalog, name, &mut shown);
            shown
        };
        let old = |at: usize, name: &Name| shown(name).iter().any(|name| is_old(at, name));
        let alone = self.only_dbt();
        // The tables of other steps that dbt read, and what in dbt that was.
        let read: BTreeSet<&Name> = match self.dbt_step().filter(|_| !alone).and_then(|step| traces.get(&step.name)) {
            Some(trace) => trace.reads.iter().filter(|name| all.contains(name) && !of_dbt.contains(*name)).collect(),
            None => BTreeSet::new(),
        };
        let unsaid = self.dbt.as_ref().map(|dbt| dbt.manifest.unsaid(&read)).unwrap_or_default();

        let mut web = Web::default();
        let mut nodes: BTreeMap<String, Node> = BTreeMap::new();
        let mut last: Vec<String> = Vec::new();
        // These lead back to an earlier step. When that makes a circle, the ones that lead on count.
        let mut back: Vec<(String, String)> = Vec::new();
        // Whether a machine only counts the rows of another one, whoever fills it.
        let mut counts: HashMap<(String, String), bool> = HashMap::new();
        let machine = |name: &Name| {
            let thing = &catalog[name];
            let kind = if thing.definition.is_some() { Kind::View } else { Kind::Table };
            Node {
                description: thing.description.clone(),
                columns: thing.columns.clone(),
                compiled: thing.definition.clone().unwrap_or_default(),
                group: Some(name.schema.clone()),
                relation: Some(relation(name)),
                ..blank(table_id(name), name.to_string(), kind)
            }
        };
        for (at, (step, made)) in steps.iter().zip(&made).enumerate() {
            if let Some(dbt) = self.dbt.as_ref().filter(|_| step.work != Work::Command) {
                let manifest = &dbt.manifest;
                if !alone {
                    // Other steps make its raw tables. What none of them makes is here as well when dbt needs it.
                    let ready = steps[..at].iter().all(|step| traces.get(&step.name).is_some_and(|trace| trace.is_done(step)));
                    for source in manifest.nodes.iter().filter(|node| node.kind == Kind::Source && !manifest.unused.contains(&node.id)) {
                        let name = source.relation.as_ref().map(name_at);
                        if name.as_ref().is_some_and(|name| all.contains(name)) {
                            continue;
                        }
                        let mut node = source.clone();
                        // Until the steps before this one have run, it can still turn up.
                        if ready && node.error.is_none() && name.is_some_and(|name| !catalog.contains_key(&name)) {
                            let why = format!(
                                "dbt needs this table, but no step makes it. Add one to {FILE} that does, before the step {}.",
                                step.name
                            );
                            node.error = Some(why);
                        }
                        web.add(&node.id);
                        last.iter().filter(|_| !ready).for_each(|from| web.join(from, &node.id));
                        nodes.insert(node.id.clone(), node);
                    }
                }
                // Only what a step makes can come from the run before.
                let others = all.iter().filter(|name| !alone && old(at, name));
                let late: HashSet<String> = others.map(|name| table_id(name)).collect();
                // dbt says itself what there is, also before anything has run.
                for node in manifest.nodes.iter().filter(|node| (node.kind == Kind::Source) == (step.work == Work::Sources)) {
                    let (mut node, more) = (node.clone(), unsaid.get(&node.id).cloned().unwrap_or_default());
                    node.makers.iter_mut().for_each(|maker| maker.takes.extend(more.clone()));
                    if let Some(other) = nodes.remove(&node.id) {
                        // An earlier step writes in it too.
                        node.fingerprint = hash(&[&other.fingerprint, &node.fingerprint]);
                        node.makers.splice(0..0, other.makers);
                    }
                    web.add(&node.id);
                    let has_rows = node.relation.as_ref().and_then(|at| catalog.get(&name_at(at))).is_some_and(Thing::has_rows);
                    for parent in node.parents.iter().chain(&more) {
                        if has_rows && late.contains(parent) {
                            back.push((parent.clone(), node.id.clone()));
                        } else {
                            web.join(parent, &node.id);
                        }
                    }
                    nodes.insert(node.id.clone(), node);
                }
                // What it doesn't talk about is there as well, such as the table that a hook writes in.
                for name in made.iter().filter(|name| step.work == Work::Dbt && !of_dbt.contains(*name)) {
                    let node = nodes.entry(table_id(name)).or_insert_with(|| machine(name));
                    node.makers.push(step.maker(Vec::new()));
                    node.fingerprint =
                        if node.makers.len() > 1 { hash(&[&node.fingerprint, &step.fingerprint]) } else { step.fingerprint.clone() };
                    web.add(&node.id);
                }
                let used: HashSet<&String> =
                    manifest.nodes.iter().filter(|node| node.relation.is_some()).flat_map(|node| &node.parents).collect();
                let ends =
                    manifest.nodes.iter().filter(|node| node.kind != Kind::Source && node.relation.is_some() && !used.contains(&node.id));
                let ends: Vec<String> = ends.map(|node| node.id.clone()).collect();
                if !ends.is_empty() {
                    last = ends;
                }
                continue;
            }
            let origin = step.from.as_ref().map(|from| {
                let id = format!("origin.{from}");
                let node = nodes.entry(id.clone()).or_insert_with(|| blank(id.clone(), from.clone(), Kind::Origin));
                node.makers.push(step.maker(Vec::new()));
                node.fingerprint = hash(&[&node.fingerprint, &step.fingerprint]);
                web.add(&id);
                id
            });
            let trace = traces.get(&step.name).unwrap_or(&none);
            let reads: BTreeSet<Name> = trace.reads.iter().filter(|name| all.contains(*name)).cloned().collect();
            if made.is_empty() {
                let id = format!("step.{}", step.name);
                // Until it has run, all there is to know is what it comes after.
                let ran = trace.ever();
                let before: Vec<String> = if ran { reads.iter().map(table_id).collect() } else { std::mem::take(&mut last) };
                let node = Node {
                    fingerprint: step.fingerprint.clone(),
                    makers: vec![step.maker(before.clone())],
                    ..blank(id.clone(), step.name.clone(), Kind::Step)
                };
                nodes.insert(id.clone(), node);
                web.add(&id);
                for parent in origin.iter().chain(before.iter().filter(|_| origin.is_none() || ran)) {
                    web.join(parent, &id);
                }
                last = vec![id];
                continue;
            }
            let memory = match step.from {
                Some(_) => made.iter().cloned().chain(all.iter().copied().filter(|name| is_old(at, name)).cloned()).collect(),
                None => BTreeSet::new(),
            };
            let said = step.said();
            let parents = Seen { written: made, read: &reads, catalog, memory: &memory }.parents(&said);
            let takes = |name: &Name| parents.get(name).into_iter().flatten().filter(|parent| all.contains(parent));
            // A step can also keep the old rows itself, before it makes new ones.
            let keeps = |name: &Name, parent: &Name| {
                let first = |table: &&Name| made.contains(*table) && !fills(0..at, table);
                catalog[name].has_rows() && shown(parent).iter().filter(first).any(|table| said.takes_old(name, parent, table))
            };
            for name in made {
                let id = table_id(name);
                let node = nodes.entry(id.clone()).or_insert_with(|| machine(name));
                let old = takes(name).filter(|parent| keeps(name, parent)).map(table_id).collect();
                node.makers.push(Maker { old, ..step.maker(takes(name).map(table_id).collect()) });
                node.fingerprint = hash(&[&node.fingerprint, &step.fingerprint]);
                web.add(&id);
            }
            for name in made {
                let id = table_id(name);
                let shows = catalog[name].definition.as_ref().map(|sql| Said::of(sql));
                for parent in takes(name) {
                    let only = match &shows {
                        Some(shows) => shows.only_counts(parent),
                        None => said.explains(name) && said.only_counts(parent),
                    };
                    *counts.entry((id.clone(), table_id(parent))).or_insert(true) &= only;
                }
                if let (Some(origin), None) = (&origin, &catalog[name].definition) {
                    web.join(origin, &id);
                }
                // A plain view always shows what's in its tables now.
                let is_late = |parent: &&Name| (catalog[name].has_rows() && old(at, parent)) || keeps(name, parent);
                let (late, now): (Vec<&Name>, Vec<&Name>) = takes(name).partition(is_late);
                now.into_iter().for_each(|parent| web.join(&table_id(parent), &id));
                back.extend(late.into_iter().map(|parent| (table_id(parent), id.clone())));
            }
            last = made.iter().map(table_id).collect();
        }
        back.iter().for_each(|(from, to)| web.join(from, to));

        let mut notices = self.notices.clone();
        if let Some(dbt) = &self.dbt {
            notices.extend(dbt.manifest.notices.iter().cloned());
            // What dbt says about a raw table goes with what the step made that brought it in.
            let sources = dbt.manifest.nodes.iter().filter(|node| !alone && node.kind == Kind::Source);
            for source in sources {
                let Some(node) = nodes.get_mut(&source.id).filter(|node| !node.makers.is_empty()) else { continue };
                if !source.description.is_empty() {
                    node.description.clone_from(&source.description);
                }
                node.columns.extend(source.columns.clone());
                node.tags.extend(source.tags.clone());
                node.checks.extend(source.checks.clone());
                notices.extend(source.error.iter().map(|why| format!("{}: {why}", source.name)));
            }
            let known: HashSet<&String> =
                dbt.manifest.nodes.iter().flat_map(|node| node.parents.iter().chain([&node.id])).chain(unsaid.values().flatten()).collect();
            let vague: Vec<String> = read.iter().filter(|name| !known.contains(&table_id(name))).map(|name| name.to_string()).collect();
            if !vague.is_empty() {
                notices.push(format!(
                    "dbt also read {}, and nothing in its project says what for. So there's no belt for that.",
                    vague.join(", ")
                ));
            }
        }

        // Only what comes from somewhere else, or is made once and never again. Breaking a table that a step makes
        // again every time wouldn't last. And whoever writes in a foreign table writes in the other system.
        for node in nodes.values_mut() {
            let thing = node.relation.as_ref().and_then(|at| catalog.get(&Name::new(&at.schema, &at.name)));
            let is_table = thing.is_some_and(|thing| thing.definition.is_none() && !thing.foreign);
            node.breakable = is_table && self.first_load(node).is_some();
        }

        let ran = |step: &&Step| traces.get(&step.name).is_some_and(|trace| trace.is_done(step));
        let finished = steps.iter().all(ran);
        for wanted in &self.checks {
            let id = table_id(&wanted.table);
            if !nodes.contains_key(&id) {
                // Before everything has run, it can still turn up.
                if !finished {
                    continue;
                }
                let alike = |name: &&Name| **name != wanted.table && name.to_string().eq_ignore_ascii_case(&wanted.table.to_string());
                let near = catalog.keys().find(alike);
                let hint = near.map(|name| format!(" Do you mean {name}?")).unwrap_or_default();
                let why = format!("{FILE} has checks for this table, but no step makes it.{hint}");
                let node = Node {
                    error: Some(why),
                    group: Some(wanted.table.schema.clone()),
                    ..blank(id.clone(), wanted.table.to_string(), Kind::Table)
                };
                nodes.insert(id.clone(), node);
                web.add(&id);
            }
            if let Some(node) = nodes.get_mut(&id) {
                let mut check = wanted.check(&id, node.checks.iter().filter(|check| check.dbt.is_none()).count());
                // It can compare the table with others.
                let said = Said::of(&wanted.sql);
                let others = all.iter().filter(|name| **name != &wanted.table && said.looks.iter().any(|(mention, _)| mention.is(name)));
                check.needs.extend(others.map(|name| table_id(name)));
                node.checks.push(check);
            }
        }

        let mut order = web.sorted();
        let mut sorted = Vec::new();
        for (id, parents) in order.drain(..) {
            let Some(mut node) = nodes.remove(&id) else { continue };
            let counted = |parent: &&String| counts.get(&(id.clone(), parent.to_string())).is_some_and(|only| *only);
            node.counts = parents.iter().filter(counted).cloned().collect();
            node.parents = parents;
            let files = self.files_of(&node);
            node.file = files.first().map(|file| file.path.to_string_lossy().into_owned()).or(node.file.take());
            let texts: Vec<&str> = files.iter().filter_map(|file| file.text()).collect();
            node.revision = hash(&[&node.compiled, &node.fingerprint, &texts.concat()]);
            sorted.push(node);
        }
        // What dbt made with another version of the project can still be right. It says so the next time.
        let known = |(name, _): &(&String, &Trace)| self.step(name).is_none_or(|step| step.work == Work::Command);
        let left: Vec<String> = traces
            .iter()
            .filter(known)
            .flat_map(|(_, trace)| &trace.writes)
            .filter(|name| catalog.contains_key(*name) && !all.contains(name))
            .map(Name::to_string)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        notices.extend(self.untested(&sorted, catalog, traces));
        for step in self.steps.iter().filter(|step| step.only_release) {
            notices.push(format!("The step {} only runs in a release, so nothing here shows what it does.", step.name));
        }
        if !left.is_empty() {
            notices.push(format!("No step makes {} any more. It's gone after a run that starts from scratch.", left.join(", ")));
        }
        Project {
            name: self.name.clone(),
            target: "workshop".into(),
            way: if alone { Way::DbtOnPostgres } else { Way::Own },
            dbt: self.dbt_step().map(|step| step.name.clone()),
            nodes: sorted,
            notices,
            obstacles: Vec::new(),
            tests: self.dbt.as_ref().map(|dbt| dbt.manifest.tests.clone()).unwrap_or_default(),
            profile: Profile::default(),
        }
    }

    /// The steps that bring this table in, if it's raw data. What's made once and never again counts as well.
    pub fn loads(&self, node: &Node) -> Vec<usize> {
        let makes = |i: &usize| node.makers.iter().any(|maker| maker.step == self.steps[*i].name);
        let makers: Vec<usize> = (0..self.steps.len()).filter(makes).collect();
        let loads: Vec<usize> = makers.iter().copied().filter(|i| self.steps[*i].from.is_some()).collect();
        if loads.is_empty() && makers.iter().all(|i| self.steps[*i].rests()) { makers } else { loads }
    }

    /// Everything after this step can see new raw data.
    pub fn first_load(&self, node: &Node) -> Option<usize> {
        self.loads(node).first().copied()
    }

    /// What the code says that brings this table in.
    pub fn said_by_loads(&self, node: &Node) -> Said {
        let mut said = Said::default();
        self.loads(node).into_iter().for_each(|i| self.steps[i].say(&mut said));
        said
    }

    /// The code behind a machine: what makes it, and nothing that's the same for everything first.
    pub fn files_of(&self, node: &Node) -> Vec<&Source> {
        let mut steps: Vec<&Step> = node.makers.iter().filter_map(|maker| self.step(&maker.step)).collect();
        steps.sort_by_key(|step| step.once);
        let mut files: Vec<(bool, &Source)> = Vec::new();
        for step in steps {
            for file in step.files.iter().filter(|file| file.text().is_some()) {
                if !files.iter().any(|(_, other)| other.path == file.path) {
                    files.push((step.once, file));
                }
            }
        }
        // The file that talks about this table says the most. What fills a table says more than what made it once,
        // and SQL says more than what runs it.
        let name = node.name.rsplit('.').next().unwrap_or_default().to_string();
        files.sort_by_key(|(once, file)| {
            let about = node.kind != Kind::Origin && file.text().is_some_and(|text| text.contains(&name));
            (!about, *once, !file.is("sql"))
        });
        files.into_iter().map(|(_, file)| file).collect()
    }
}

/// The settings that Gremlin's own profile for dbt reads.
fn for_dbt() -> Slot {
    Slot::Parts {
        host: dbt::HOST.into(),
        port: Some(dbt::PORT.into()),
        name: dbt::DATABASE.into(),
        user: Some(dbt::USER.into()),
        password: Some(dbt::PASSWORD.into()),
    }
}

/// The folder of a dbt project, without anything that doesn't lead anywhere.
fn folder_in(written: &str, place: &str) -> Result<PathBuf> {
    let folder: PathBuf = Path::new(written).components().filter(|part| *part != Component::CurDir).collect();
    if !folder.components().all(|part| matches!(part, Component::Normal(_))) {
        bail!("{FILE}: the folder after 'dbt' in {place} has to be in this project, and seen from here, such as \"dbt: transform\"");
    }
    Ok(folder)
}

fn name_at(relation: &Relation) -> Name {
    Name::new(&relation.schema, &relation.name)
}

fn relation(name: &Name) -> Relation {
    Relation { database: String::new(), schema: name.schema.clone(), name: name.name.clone(), sql: name.sql() }
}

/// How a table is called in the world.
pub fn table_id(name: &Name) -> String {
    // A dot in a name isn't the one between two names.
    let part = |text: &str| if text.contains('.') { quote_ident(text) } else { text.into() };
    format!("table.{}.{}", part(&name.schema), part(&name.name))
}

impl Step {
    fn read(value: &Json, place: &str) -> Result<Self> {
        let Json::Object(step) = value else { bail!("{FILE}: {place} has to have a name and a command (run)") };
        let get = |key: &str| step.get(key).cloned().unwrap_or_default();
        let name = text(&get("name"), &format!("the 'name' of {place}"))?;
        let place = format!("the step {name}");
        let in_dbt = step.contains_key("dbt");
        if in_dbt {
            if step.contains_key("run") {
                bail!("{FILE}: {place} has a command ('run') as well as a dbt project ('dbt'). Make that two steps.");
            }
            only(step, &["name", "dbt", "target", "uses"], &format!("{place}, which is dbt,"))?;
        } else {
            only(step, &["name", "run", "from", "once", "only", "uses"], &place)?;
        }
        let (work, folder, run) = if in_dbt {
            let folder = folder_in(&text(&get("dbt"), &format!("the folder after 'dbt' in {place}"))?, &place)?;
            (Work::Dbt, folder.clone(), dbt::run(&folder))
        } else {
            (Work::Command, PathBuf::new(), text(&get("run"), &format!("the command ('run') of {place}"))?)
        };
        let target = step.contains_key("target").then(|| text(&get("target"), &format!("the 'target' of {place}"))).transpose()?;
        let from = step.contains_key("from").then(|| text(&get("from"), &format!("what comes after 'from' in {place}"))).transpose()?;
        let once = match get("once") {
            Json::Null => false,
            Json::Bool(once) => once,
            _ => bail!("{FILE}: 'once' in {place} is either true or false"),
        };
        let only_release = match get("only") {
            Json::Null => false,
            Json::String(when) if when == "release" => true,
            _ => bail!("{FILE}: the only thing 'only' can say in {place} is release"),
        };
        let uses = match get("uses") {
            Json::Null => Vec::new(),
            Json::Array(all) => all,
            one => vec![one],
        };
        let list = format!("{name}.uses");
        let uses = uses.iter().map(|one| setting(one.as_str().unwrap_or_default(), &list)).collect::<Result<_>>()?;
        Ok(Self {
            name,
            run,
            work,
            version: String::new(),
            from,
            once,
            only_release,
            uses,
            files: vec![],
            fingerprint: String::new(),
            news: News::Changed,
            danger: None,
            profiles: (work == Work::Command).then(|| stray::NO_PROFILES.into()),
            folder,
            target,
        })
    }

    fn maker(&self, takes: Vec<String>) -> Maker {
        Maker { step: self.name.clone(), run: self.run.clone(), takes, old: Vec::new() }
    }
}

/// Which machine gives to which. It never goes around in a circle: whatever would close one is left out.
#[derive(Default)]
struct Web {
    order: Vec<String>,
    parents: HashMap<String, Vec<String>>,
}

impl Web {
    fn add(&mut self, id: &str) {
        if !self.parents.contains_key(id) {
            self.order.push(id.into());
            self.parents.insert(id.into(), Vec::new());
        }
    }

    fn join(&mut self, from: &str, to: &str) {
        self.add(from);
        self.add(to);
        if from == to || self.parents[to].iter().any(|parent| parent == from) || self.above(from, to) {
            return;
        }
        self.parents.entry(to.into()).or_default().push(from.into());
    }

    /// Whether the second is somewhere above the first.
    fn above(&self, id: &str, wanted: &str) -> bool {
        let (mut queue, mut seen) = (vec![id], HashSet::new());
        while let Some(next) = queue.pop() {
            if next == wanted {
                return true;
            }
            if seen.insert(next) {
                queue.extend(self.parents.get(next).into_iter().flatten().map(String::as_str));
            }
        }
        false
    }

    /// Parents first, and otherwise in the order in which the steps made them.
    fn sorted(mut self) -> Vec<(String, Vec<String>)> {
        let (mut done, mut sorted) = (HashSet::new(), Vec::new());
        while !self.order.is_empty() {
            let ready = |id: &String| self.parents[id].iter().all(|parent| done.contains(parent));
            let next = self.order.iter().position(ready).unwrap_or(0);
            let id = self.order.remove(next);
            done.insert(id.clone());
            sorted.push((id.clone(), self.parents.remove(&id).unwrap_or_default()));
        }
        sorted
    }
}

impl Wanted {
    fn check(&self, node: &str, index: usize) -> Check {
        let column = self.column.as_ref().map(|column| format!("{column}.")).unwrap_or_default();
        Check {
            id: format!("{index}.{column}{}", self.name),
            name: self.name.clone(),
            column: self.column.clone(),
            blocking: self.blocking,
            needs: vec![node.into()],
            sql: Ok(self.sql.clone()),
            dbt: None,
            rule: None,
            file: None,
        }
    }
}

fn is_sql(key: &str) -> bool {
    key.to_lowercase().ends_with(".sql")
}

/// checks/no_negative_amounts.sql: silver.orders
fn own_check(root: &Path, file: &str, value: &Json) -> Result<Vec<Wanted>> {
    let (table, blocking) = match value {
        Json::Object(more) => {
            only(more, &["table", "severity"], file)?;
            (more.get("table").cloned().unwrap_or_default(), blocks(more, file)?)
        }
        _ => (value.clone(), true),
    };
    let table = text(&table, &format!("the table that {file} is about"))?;
    let path = inside(root, &root.join(file)).with_context(|| format!("{FILE}: there is no file {file} in this project"))?;
    let sql = fs::read_to_string(root.join(path)).with_context(|| format!("Can't read {file}"))?;
    let sql = sql.trim().trim_end_matches(';').trim_end();
    if sql.is_empty() {
        bail!("{file} is empty. It has to be a query that finds the rows that are wrong.");
    }
    let name = Path::new(file).file_stem().unwrap_or_default().to_string_lossy().into_owned();
    Ok(vec![Wanted { table: Name::read(&table), name, column: None, blocking, sql: sql.into() }])
}

fn blocks(more: &Map<String, Json>, place: &str) -> Result<bool> {
    match more.get("severity").map(|severity| severity.as_str().unwrap_or_default()) {
        None | Some("error") => Ok(true),
        Some("warn") => Ok(false),
        Some(_) => bail!("{FILE}: the severity of {place} is either error or warn"),
    }
}

/// silver.orders: {id: [unique, not_null]}
fn table_checks(table: &str, value: &Json) -> Result<Vec<Wanted>> {
    let Json::Object(columns) = value else {
        bail!("{FILE}: the checks of {table} have to say which column they're about, such as \"id: [unique, not_null]\"");
    };
    let name = Name::read(table);
    let mut all = Vec::new();
    for (column, list) in columns {
        let place = format!("{table}.{column}");
        let list = match list {
            Json::Array(list) => list.clone(),
            one => vec![one.clone()],
        };
        for check in &list {
            all.push(built_in(&name, column, check, &place)?);
        }
    }
    Ok(all)
}

/// The checks on columns in a piece of a gremlin.yml: the table of each, and the query that finds the rows that are
/// wrong. It's a way to try one out before anyone writes it down.
pub fn checks_in(written: &str) -> Result<Vec<(Name, String)>> {
    let yml = yaml::parse(written)?;
    let checks = yml.get("checks").and_then(Json::as_object).context("There are no checks in here")?;
    let all = checks.iter().map(|(table, value)| table_checks(table, value)).collect::<Result<Vec<_>>>()?;
    Ok(all.concat().into_iter().map(|check| (check.table, check.sql)).collect())
}

/// The four checks that dbt has, with the same SQL.
fn built_in(table: &Name, column: &str, check: &Json, place: &str) -> Result<Wanted> {
    let known = "unique, not_null, accepted_values and relationships";
    let (name, more) = match check {
        Json::String(name) => (name.as_str(), Json::Null),
        Json::Object(map) if map.len() == 1 => map.iter().next().map(|(name, more)| (name.as_str(), more.clone())).unwrap_or_default(),
        _ => bail!("{FILE}: a check on {place} isn't written the right way. The checks are {known}."),
    };
    let options = more.as_object().cloned().unwrap_or_default();
    let blocking = blocks(&options, place)?;
    let (from, field) = (table.sql(), quote_ident(column));
    let sql = match name {
        "not_null" | "unique" => {
            if !more.is_null() {
                only(&options, &["severity"], place)?;
            }
            if name == "unique" {
                format!("SELECT {field}, count(*) AS n_records FROM {from} WHERE {field} IS NOT NULL GROUP BY {field} HAVING count(*) > 1")
            } else {
                format!("SELECT * FROM {from} WHERE {field} IS NULL")
            }
        }
        "accepted_values" => {
            only(&options, &["values", "severity"], place)?;
            let values = more.as_array().or_else(|| options.get("values")?.as_array()).filter(|values| !values.is_empty());
            let values = values.with_context(|| format!("{FILE}: accepted_values on {place} needs a list of values"))?;
            let word = |value: &Json| match value {
                Json::String(text) => Ok(quote_text(text)),
                Json::Number(_) | Json::Bool(_) => Ok(quote_text(&value.to_string())),
                _ => bail!("{FILE}: accepted_values on {place} has something in it that isn't a value"),
            };
            let values = values.iter().map(word).collect::<Result<Vec<_>>>()?.join(", ");
            format!("SELECT {field}, count(*) AS n_records FROM {from} GROUP BY {field} HAVING {field} NOT IN ({values})")
        }
        "relationships" => {
            only(&options, &["to", "field", "severity"], place)?;
            let how =
                || format!("{FILE}: relationships on {place} needs a table and a column, such as \"relationships: silver.customers.id\"");
            let short = more.as_str().and_then(|to| to.rsplit_once('.'));
            let long = || Some((options.get("to")?.as_str()?, options.get("field")?.as_str()?));
            let (to, key) = short.or_else(long).with_context(how)?;
            let (to, key) = (Name::read(to).sql(), quote_ident(key));
            format!(
                "SELECT child.* FROM {from} AS child LEFT JOIN {to} AS parent ON child.{field} = parent.{key} WHERE child.{field} IS NOT NULL AND parent.{key} IS NULL"
            )
        }
        other => bail!("{FILE}: Gremlin doesn't know the check '{other}' on {place}. It knows {known}, and SQL files of your own."),
    };
    Ok(Wanted { table: table.clone(), name: name.into(), column: Some(column.into()), blocking, sql })
}

/// Everything that's set for this project: what the terminal has, and what's in .env.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    file: BTreeMap<String, String>,
}

impl Settings {
    pub fn read(root: &Path) -> Self {
        let text = fs::read_to_string(root.join(".env")).unwrap_or_default();
        Self { file: dotenv(&text) }
    }

    /// The settings as they are now. What isn't in there any more still counts, because someone can be halfway through
    /// saving the file, and what isn't known here can't be kept out of reach.
    pub fn again(&self, root: &Path) -> Self {
        let mut now = self.clone();
        now.file.extend(Self::read(root).file);
        now
    }

    /// The terminal wins, as it does everywhere else.
    pub fn get(&self, name: &str) -> Option<String> {
        env::var(name).ok().or_else(|| self.file.get(name).cloned())
    }

    fn all(&self) -> impl Iterator<Item = (String, String)> {
        let set = env::vars_os().filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)));
        set.chain(self.file.clone())
    }

    /// Whether this is only in the file of the project, and not in the terminal.
    pub fn only_in_file(&self, name: &str) -> bool {
        env::var_os(name).is_none() && self.file.contains_key(name)
    }

    /// Everything that nobody should see on a screen or in a file.
    pub fn secrets(&self, pipeline: &Pipeline) -> Secrets {
        let slots = [&pipeline.database].into_iter().chain(pipeline.targets.iter().map(|(_, slot)| slot));
        let named = slots.filter_map(|slot| if let Slot::Parts { password, .. } = slot { password.as_deref() } else { None });
        let named = named.chain(pipeline.passwords.iter().map(String::as_str));
        Secrets::among(self.all(), &named.collect::<Vec<_>>())
    }
}

/// Reads a .env file the way python-dotenv does.
fn dotenv(text: &str) -> BTreeMap<String, String> {
    let mut all: BTreeMap<String, String> = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        let line = line.strip_prefix("export").filter(|rest| rest.starts_with(char::is_whitespace)).map_or(line, str::trim_start);
        let Some((name, value)) = line.split_once('=').filter(|_| !line.starts_with('#')) else { continue };
        let value = value.trim();
        let value = if let Some(rest) = value.strip_prefix('\'') {
            rest.split('\'').next().unwrap_or_default().to_string()
        } else {
            let plain = match value.strip_prefix('"') {
                Some(rest) => rest.rsplit_once('"').map_or(rest, |(inside, _)| inside).replace("\\n", "\n").replace("\\\"", "\""),
                None => value.split(" #").next().unwrap_or_default().trim_end().to_string(),
            };
            fill_in(&plain, &all)
        };
        all.insert(name.trim().trim_matches(['\'', '"']).into(), value);
    }
    all
}

/// Puts other settings where it says ${NAME}.
fn fill_in(value: &str, known: &BTreeMap<String, String>) -> String {
    let (mut done, mut rest) = (String::new(), value);
    while let Some((before, after)) = rest.split_once("${") {
        let Some((name, tail)) = after.split_once('}') else { break };
        done.push_str(before);
        done.push_str(&env::var(name).ok().or_else(|| known.get(name).cloned()).unwrap_or_default());
        rest = tail;
    }
    done + rest
}

/// Whether a setting with this name holds a secret.
fn tells(name: &str) -> bool {
    let name = name.to_uppercase();
    name.split('_').any(|part| TELLING.contains(&part)) || name.ends_with("PASSWORD")
}

/// Passwords, to take out of everything that's shown or saved.
#[derive(Clone, Default)]
pub struct Secrets {
    all: Vec<String>,
    /// Short ones, and words that everybody uses. Without them, half of the text would be gone. So they're only
    /// taken out where it's clear that they are a password.
    plain: Vec<String>,
}

impl Secrets {
    fn among(settings: impl Iterator<Item = (String, String)>, named: &[&str]) -> Self {
        let mut found = BTreeSet::new();
        for (name, value) in settings {
            if named.contains(&name.as_str()) || (tells(&name) && !matches!(name.as_str(), "PWD" | "OLDPWD")) {
                found.insert(value.trim().to_string());
            }
            if value.contains("://") || value.contains('=') {
                found.extend(Address::parse(&value).ok().and_then(|address| address.password().map(String::from)));
                // As in postgresql://, but for any other system.
                let login = value.split_once("://").and_then(|(_, rest)| rest.split(['/', '?']).next()?.rsplit_once('@'));
                found.extend(login.and_then(|(login, _)| Some(login.split_once(':')?.1.to_string())));
                // As in SQL Server's DRIVER=…;UID=…;PWD=…
                let parts = value.split(';').filter_map(|part| part.split_once('='));
                found.extend(
                    parts
                        .filter(|(key, _)| TELLING.contains(&key.trim().to_uppercase().as_str()))
                        .map(|(_, value)| value.trim().to_string()),
                );
            }
        }
        found.remove("");
        // The way it's written in a link.
        found.extend(found.iter().map(|secret| encode(secret)).collect::<Vec<_>>());
        let known = |secret: &String| ["postgres", "password", "none", "true", "false"].contains(&secret.as_str());
        let (plain, mut all): (Vec<String>, Vec<String>) = found.into_iter().partition(|s| s.chars().count() < 4 || known(s));
        all.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
        Self { all, plain }
    }

    /// These, and the other ones as well.
    pub fn and(&self, other: &Self) -> Self {
        let both = |one: &[String], other: &[String]| one.iter().chain(other).cloned().collect::<BTreeSet<_>>();
        let mut all: Vec<String> = both(&self.all, &other.all).into_iter().collect();
        all.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
        Self { all, plain: both(&self.plain, &other.plain).into_iter().collect() }
    }

    pub fn hide(&self, text: &str) -> String {
        let text = self.all.iter().fold(text.to_string(), |text, secret| text.replace(secret.as_str(), "•••"));
        self.plain.iter().fold(text, |text, secret| hide_plain(&text, secret))
    }
}

/// Takes this out in DB_PASSWORD=…, 'password': '…' and ://me:…@, and nowhere else.
fn hide_plain(text: &str, secret: &str) -> String {
    let (mut done, mut from) = (String::with_capacity(text.len()), 0);
    for (at, _) in text.match_indices(secret) {
        let (before, after) = (&text[..at], &text[at + secret.len()..]);
        let name =
            before.trim_end_matches([' ', '"', '\'']).strip_suffix(['=', ':']).unwrap_or_default().trim_end_matches([' ', '"', '\'']);
        let part = name.char_indices().rev().take_while(|(_, c)| c.is_alphanumeric() || *c == '_');
        let start = part.last().map_or(name.len(), |(i, _)| i);
        let whole = !after.starts_with(|c: char| c.is_alphanumeric() || c == '_');
        if whole && (tells(&name[start..]) || (before.ends_with(':') && after.starts_with('@'))) {
            done.push_str(&text[from..at]);
            done.push_str("•••");
            from = at + secret.len();
        }
    }
    done + &text[from..]
}

/// What's between the brackets of a call, without the first one.
pub fn arguments(rest: &str) -> &str {
    let mut open = 1;
    let end = rest.find(|c| {
        open += i32::from(matches!(c, '(' | '[' | '{')) - i32::from(matches!(c, ')' | ']' | '}'));
        open == 0
    });
    &rest[..end.unwrap_or(rest.len())]
}

/// Gremlin tells a step where to work with settings. Code that lets the .env file win from those would work in
/// the real database instead, so it never gets to run. These are the ways that people do that. It can't know
/// every one of them, and docs/custom-code.md says so.
fn danger(step: &Step, own: &[&str], build_on: &str, settings: &Settings) -> Option<String> {
    let other = settings.file.iter().filter(|(name, value)| is_address(value) && !step.uses.contains(name)).map(|(name, _)| name.as_str());
    let texts = || step.files.iter().filter_map(Source::text).chain([step.run.as_str()]);
    // It's in most .env files, and only matters to code that knows about it.
    let other = other.filter(|name| *name != build_on || texts().any(|text| text.contains(build_on)));
    let name = own.iter().copied().chain(USUAL).chain(PROFILES_DIR).filter(|name| settings.file.contains_key(*name)).chain(other).next()?;

    if let Some((file, why)) = step.files.iter().find_map(|file| Some((file, file.trouble()?))) {
        return Some(format!(
            "Gremlin can't read {}: {why}. So it doesn't know whether that gets the real {name} from .env, and that has to stay out of reach. \
             Try again, or take {name} out of .env.",
            file.path.display()
        ));
    }
    programs(step).into_iter().find_map(|program| {
        let what = overrules(program.text, program.sign, program.is_shell)?;
        Some(format!(
            "{} {what}. So it would get the real {name} from there, and that has to stay out of reach. \
             Change that, or take {name} out of .env.",
            program.name
        ))
    })
}

/// Something in a step that can start other programs.
pub struct Program<'a> {
    pub name: String,
    pub text: &'a str,
    /// How a comment starts in there.
    pub sign: &'static str,
    pub is_shell: bool,
}

/// Everything in a step that can start a program. The command comes first.
fn programs(step: &Step) -> Vec<Program<'_>> {
    let run = Program { name: "The command".into(), text: &step.run, sign: "#", is_shell: true };
    let files = step.files.iter().filter_map(|file| {
        let sign = file.comment().filter(|_| !file.is("sql"))?;
        Some(Program { name: file.path.display().to_string(), text: file.text()?, sign, is_shell: file.is_shell() })
    });
    [run].into_iter().chain(files).collect()
}

/// How this code gets around the settings that it's given, if it does.
fn overrules(text: &str, sign: &str, shell: bool) -> Option<&'static str> {
    const WINS: &str = "lets .env win from everything else (override)";
    const READS: &str = "reads .env by itself";
    let lines: Vec<&str> = text.lines().filter(|line| !line.trim_start().starts_with(sign)).collect();
    let code: String = lines.concat().to_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
    let calls = |name: &str| code.split(name).skip(1).map(arguments).collect::<Vec<_>>();
    // Anything but a plain no may turn out to be a yes.
    let wins = |given: &&str| {
        ["override=", "override:", "overwrite=", "overwrite:"].iter().any(|key| {
            given
                .split(key)
                .skip(1)
                .any(|rest| !rest.strip_prefix("false").is_some_and(|rest| rest.is_empty() || rest.starts_with([',', '}'])))
        })
    };
    // The fourth thing that load_dotenv takes is the same without its name.
    let fourth = |given: &&str| {
        let mut depth = 0;
        let parts = given.split(|c| {
            depth += i32::from(matches!(c, '(' | '[' | '{')) - i32::from(matches!(c, ')' | ']' | '}'));
            c == ',' && depth == 0
        });
        let parts: Vec<&str> = parts.collect();
        parts.iter().any(|part| part.starts_with('*')) || parts.get(3).is_some_and(|part| !part.contains('=') && *part != "false")
    };
    let loads = ["load_dotenv(", "read_env(", "dotenv.config(", "dotenv.load("];
    let always = ["dotenv.overload", "godotenv.overload(", "createmutable(", "createunsafemutable(", "readrenviron("];
    if loads.iter().any(|call| calls(call).iter().any(wins))
        || calls("load_dotenv(").iter().any(fourth)
        || always.iter().any(|c| code.contains(c))
    {
        return Some(WINS);
    }
    let opens = ["open(", "readfilesync(", "readfile(", "file.read(", "file.readlines(", "file.foreach(", "file_get_contents("];
    let names = |given: &&str| given.contains(".env\"") || given.contains(".env'");
    let read = [".env\"", ".env'"].iter().flat_map(|name| code.split(name).skip(1));
    let read = read.map(|rest| rest.trim_start_matches(')')).any(|rest| [".read", ".open("].iter().any(|way| rest.starts_with(way)));
    let parses = ["dotenv_values(", "godotenv.read(", "dotenv.parse("];
    if read || parses.iter().any(|call| code.contains(call)) || opens.iter().any(|call| calls(call).iter().any(names)) {
        return Some(READS);
    }
    if !shell {
        return None;
    }
    lines.iter().find_map(|line| {
        let words = line.split(|c: char| c.is_whitespace() || matches!(c, ';' | '(' | ')' | '"' | '\'' | '`' | '<' | '='));
        let words: Vec<&str> = words.filter(|word| !word.is_empty()).take_while(|word| !word.starts_with('#')).collect();
        let has = |all: &[&str]| words.iter().any(|word| all.contains(word));
        // The command that comes with python-dotenv, which lets the file win unless you tell it not to.
        // In a Makefile there can be an @ in front.
        let is_it = |word: &&str| word.trim_start_matches(['@', '-', '+']).rsplit('/').next() == Some("dotenv");
        let program = words.iter().position(is_it);
        if program.is_some_and(|at| words[at..].contains(&"run")) && !has(&["--no-override"]) {
            return Some(WINS);
        }
        // These only fill in what isn't there yet. Docker has the same option, and gives the program nothing else.
        let fills_in = |at: usize| {
            let program = |at: usize, all: &[&str]| all.contains(&words[at]) && (at == 0 || !words[at - 1].starts_with('-'));
            match (0..at).rev().find(|i| !words[*i].starts_with('-')) {
                Some(at) if at > 0 && words[at] == "run" => program(at - 1, &["uv", "bun", "deno"]),
                at => at.is_some_and(|at| program(at, &["node", "bun", "deno"])),
            }
        };
        let reads = words.iter().enumerate().any(|(i, word)| {
            let before = i.checked_sub(1).map_or("", |i| words[i]);
            let looks = matches!(before, "-f" | "-e" | "-r" | "-s") && has(&["[", "[[", "test"]);
            (*word == ".env" || word.ends_with("/.env")) && !looks && !(before == "--env-file" && fills_in(i))
        });
        reads.then_some(READS)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const YML: &str = "name: shop
database: UNIT_TARGET
build_on: UNIT_BUILD
targets: {prod: UNIT_PROD}
steps:
  - {name: load, run: python load.py, from: SQL Server}
  - {name: silver, run: python -m app.run sql/silver}
";

    fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
        let folder = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let path = folder.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        folder
    }

    fn load(files: &[(&str, &str)]) -> Result<Pipeline> {
        let folder = project(files);
        Pipeline::load(folder.path(), &Settings::read(folder.path()), &mut Library::new(folder.path()))
    }

    fn why(yml: &str) -> String {
        format!("{:#}", load(&[(FILE, yml)]).err().unwrap_or_else(|| panic!("nothing wrong with {yml}")))
    }

    #[test]
    fn says_what_is_wrong_with_the_file() {
        let with = |from: &str, to: &str| why(&YML.replace(from, to));
        assert!(why("").contains("is empty"));
        assert!(with("name: shop\n", "").contains("'name' is missing"));
        assert!(with("build_on: UNIT_BUILD\n", "").contains("no 'build_on'"));
        assert!(with("build_on:", "build-on:").contains("'build-on' in this file isn't something Gremlin knows"));
        assert!(with("UNIT_TARGET", "postgresql://me:secret@db/shop").contains("doesn't belong in this file"));
        assert!(!with("UNIT_TARGET", "postgresql://me:secret@db/shop").contains("secret"));
        assert!(with("UNIT_PROD", "UNIT_TARGET").contains("can't lead to prod as well"));
        assert!(with("UNIT_PROD", "UNIT_BUILD").contains("can't lead to prod as well"));
        assert!(with("name: silver", "name: load").contains("two steps called 'load'"));
        assert!(with("from: SQL Server", "form: SQL Server").contains("'form' in the step load"));
        assert!(with("from: SQL Server", "once: yes please").contains("either true or false"));
        assert!(with("from: SQL Server", "only: sundays").contains("is release"));
        assert!(with("UNIT_TARGET", "{host: UNIT_HOST}").contains("no 'name'"));
        assert!(why(YML.split_once("steps:").unwrap().0).contains("no 'steps'"));
        assert!(why(&format!("{YML}checks: {{silver.sales: [unique]}}")).contains("which column"));
        assert!(why(&format!("{YML}checks: {{silver.sales: {{id: [uniqe]}}}}")).contains("doesn't know the check 'uniqe'"));
        assert!(why(&format!("{YML}checks: {{silver.sales: {{id: [{{accepted_values: []}}]}}}}")).contains("needs a list of values"));
        assert!(why(&format!("{YML}checks: {{silver.sales: {{id: [{{unique: {{severity: loud}}}}]}}}}")).contains("either error or warn"));
        assert!(why(&format!("{YML}checks: {{checks/gone.sql: silver.sales}}")).contains("no file checks/gone.sql"));
        assert!(why(&format!("{YML}checks: {{../outside.sql: silver.sales}}")).contains("no file ../outside.sql"));
    }

    #[test]
    fn writes_the_same_checks_as_dbt() {
        let yml = format!(
            "{YML}checks:
  silver.sales:
    Id: [unique, {{not_null: {{severity: warn}}}}]
    status: [{{accepted_values: [open, \"it's\", 3]}}]
    customer: [{{relationships: silver.customers.id}}, {{relationships: {{to: customers, field: id}}}}]
  checks/late.sql: {{table: silver.sales, severity: warn}}
"
        );
        let pipeline = load(&[(FILE, &yml), ("checks/late.sql", "SELECT 1;\n")]).unwrap();
        let sql: Vec<&str> = pipeline.checks.iter().map(|check| check.sql.as_str()).collect();
        assert!(sql.contains(
            &r#"SELECT "Id", count(*) AS n_records FROM "silver"."sales" WHERE "Id" IS NOT NULL GROUP BY "Id" HAVING count(*) > 1"#
        ));
        assert!(sql.iter().any(|sql| sql.ends_with(r#"HAVING "status" NOT IN ('open', 'it''s', '3')"#)));
        assert!(sql.iter().any(|sql| sql.contains(r#"LEFT JOIN "silver"."customers" AS parent ON child."customer" = parent."id""#)));
        assert!(sql.iter().any(|sql| sql.contains(r#"LEFT JOIN "public"."customers""#)));
        assert!(sql.contains(&"SELECT 1"));
        let warnings: Vec<&str> = pipeline.checks.iter().filter(|check| !check.blocking).map(|check| check.name.as_str()).collect();
        assert_eq!(warnings, ["late", "not_null"]);
    }

    #[test]
    fn leads_a_step_to_the_throwaway_database_and_nowhere_else() {
        let env = "UNIT_TARGET=postgresql://app:real@real.example/shop
UNIT_PROD=postgresql://app:real@prod.example/shop
UNIT_BUILD=postgresql://me:mine@localhost:5433/postgres
UNIT_OTHER=postgresql+asyncpg://app:real@other.example/crm
UNIT_WORDS=host=other.example dbname=crm user=app
'UNIT_QUOTED'=host=other.example dbname=crm password='postgres://x'
UNIT_CRM=postgresql://app:real@crm.example/crm
PGHOSTADDR=10.0.0.1
PGSERVICE=live
UNIT_COLOUR=blue
";
        let yml = YML.replace("run: python load.py", "run: python load.py, uses: UNIT_CRM");
        let folder = project(&[(FILE, &yml), (".env", env)]);
        let settings = Settings::read(folder.path());
        let pipeline = Pipeline::load(folder.path(), &settings, &mut Library::new(folder.path())).unwrap();
        let address = pipeline.server(&settings).unwrap();
        let [load, silver] = pipeline.steps.as_slice() else { panic!() };
        for step in [load, silver] {
            let all = pipeline.surroundings(step, &settings, &address, "gremlin_shop_1");
            let get = |name: &str| all.get(name).cloned().flatten().unwrap_or_default();
            let target = Address::parse(&get("UNIT_TARGET")).unwrap();
            assert_eq!((target.host(), target.port(), target.password()), ("localhost".into(), "5433", Some("mine")));
            assert!(get("UNIT_TARGET").contains("gremlin_shop_1"));
            assert_eq!((get("PGHOST"), get("PGDATABASE")), ("localhost".into(), "gremlin_shop_1".into()));
            assert!(get("UNIT_QUOTED").contains(NOWHERE));
            // Code that reads .env fills in what isn't there.
            assert_eq!((all["PGSERVICE"].as_ref(), get("PGSERVICEFILE"), get("PGHOSTADDR")), (None, "/dev/null".into(), "".into()));
            assert!(all.contains_key("PGHOSTADDR") && get("UNIT_OTHER").starts_with("postgresql+asyncpg://"));
            assert_eq!(get("UNIT_WORDS"), format!("host={NOWHERE} dbname=none"));
            for away in ["UNIT_PROD", "UNIT_BUILD", "UNIT_OTHER"] {
                assert!(get(away).contains(NOWHERE), "{away}");
            }
            // Only the step that says so gets to see this one.
            assert_eq!(get("UNIT_CRM").contains(NOWHERE), step.name != "load");
            assert_eq!(get("UNIT_COLOUR"), "blue");
        }
    }

    #[test]
    fn a_step_can_be_a_dbt_project() {
        let files = |steps: &str| {
            project(&[
                (FILE, &format!("{YML}{steps}")),
                ("transform/dbt_project.yml", "name: shop"),
                (".env", "UNIT_BUILD=postgresql://me:mine@localhost/postgres\n"),
            ])
        };
        let open = |folder: &Path| Pipeline::load(folder, &Settings::read(folder), &mut Library::new(folder));
        let folder =
            files("  - {name: models, dbt: ./transform/, target: live, uses: UNIT_CRM}\n  - {name: report, run: python report.py}\n");
        let mut pipeline = open(folder.path()).unwrap();
        let step = pipeline.dbt_step().unwrap().clone();
        assert_eq!((step.folder.as_path(), step.target.as_deref()), (Path::new("transform"), Some("live")));
        assert_eq!((step.run.as_str(), pipeline.only_dbt()), ("dbt build --project-dir transform", false));

        // Only dbt gets to know where its own database is, and nobody sees what profiles.yml takes a way in from.
        pipeline.servers = ["UNIT_HOST", "UNIT_CRM"].map(String::from).into();
        pipeline.passwords = BTreeSet::from(["UNIT_KEY".into()]);
        let settings = Settings::read(folder.path());
        let server = pipeline.server(&settings).unwrap();
        for step in &pipeline.steps {
            let all = pipeline.surroundings(step, &settings, &server, "gremlin_shop_1");
            let get = |name: &str| all.get(name).cloned().flatten();
            let in_dbt = step.name == "models";
            assert_eq!(get(dbt::DATABASE), in_dbt.then(|| "gremlin_shop_1".into()), "{}", step.name);
            assert_eq!(get(dbt::PASSWORD), in_dbt.then(|| "mine".into()), "{}", step.name);
            assert_eq!((get("UNIT_HOST"), get("UNIT_KEY")), (Some(NOWHERE.into()), Some(NOBODY.into())));
            assert_eq!(get("UNIT_CRM"), (!in_dbt).then(|| NOWHERE.into()), "{}", step.name);
            assert_eq!(pipeline.shut(step), if in_dbt { vec!["UNIT_HOST", "UNIT_KEY"] } else { vec!["UNIT_CRM", "UNIT_HOST", "UNIT_KEY"] });
        }

        let why = |steps: &str| format!("{:#}", open(files(steps).path()).err().unwrap_or_else(|| panic!("nothing wrong with {steps}")));
        let step = |more: &str| why(&format!("  - {{name: models, dbt: {more}}}\n"));
        assert!(step("transform, run: dbt build").contains("Make that two steps"));
        assert!(step("transform, once: true").contains("'once' in the step models, which is dbt,"));
        for outside in ["../transform", "/srv/transform"] {
            assert!(step(outside).contains("has to be in this project"), "{outside}");
        }
        assert!(step("models").contains("there's no dbt_project.yml in models"));
        assert!(step(".").contains("there's no dbt_project.yml in this folder"));
        let twice = "  - {name: models, dbt: transform}\n  - {name: again, dbt: transform}\n";
        assert!(why(twice).contains("two steps with dbt, models and again"));
        #[cfg(unix)]
        {
            let folder = files("  - {name: models, dbt: linked}\n");
            std::os::unix::fs::symlink("transform", folder.path().join("linked")).unwrap();
            assert!(format!("{:#}", open(folder.path()).err().unwrap()).contains("linked is a link"));
        }
    }

    #[test]
    fn dbt_only_works_where_gremlin_can_lead_it() {
        let danger = |step: &str, database: &str, outputs: &str, more: &[(&str, &str)]| {
            let yml = YML.replace("run: python load.py", step).replace("database: UNIT_TARGET", &format!("database: {database}"));
            let profile = format!("shop: {{target: dev, outputs: {{{outputs}}}}}");
            let files = [(FILE, yml.as_str()), ("transform/dbt_project.yml", "name: shop"), ("transform/profiles.yml", &profile)];
            let pipeline = load(&[&files, more].concat()).unwrap();
            assert_eq!(pipeline.steps[1].danger, None);
            pipeline.steps[0].danger.clone().unwrap_or_default()
        };
        let (dbt, fixed) = ("run: cd transform && dbt build", "dev: {type: postgres, host: db.example, dbname: shop}");
        let wanted = "starts dbt, and that works in the database that transform/profiles.yml names, also when it's the real one. \
                      Use a step with \"dbt: transform\" instead of \"run\". Then Gremlin gives dbt a database of its own.";
        assert_eq!(danger(dbt, "UNIT_TARGET", fixed, &[]), format!("The command {wanted}"));
        assert_eq!(danger("run: python load.py", "UNIT_TARGET", fixed, &[]), "");
        let script = ("load.py", "import subprocess\nsubprocess.run(['dbt', 'build'], cwd='transform')\n");
        assert_eq!(danger("run: python load.py", "UNIT_TARGET", fixed, &[script]), format!("load.py {wanted}"));
        // A release does this in production, and that's where it belongs then.
        assert_eq!(danger(&format!("{dbt}, only: release"), "UNIT_TARGET", fixed, &[]), "");
        // One that isn't easy to find can be anywhere.
        let far = load(&[(FILE, &YML.replace("run: python load.py", "run: dbt build --profiles-dir /srv/shop"))]).unwrap();
        let why = "The command starts dbt, and Gremlin can't tell which profiles.yml that uses. It can be one with the real database. \
                   Use a step with \"dbt: <the folder of the dbt project>\" instead of \"run\". Then Gremlin gives dbt a database of its own.";
        assert_eq!(far.steps[0].danger.as_deref(), Some(why));

        // It's fine when the settings that Gremlin gives a step decide where dbt goes.
        let parts = "{host: UNIT_HOST, name: UNIT_NAME}";
        let led = |outputs: &str, more: &str| danger(&format!("{dbt}{more}"), parts, outputs, &[]).is_empty();
        let output = |name: &str, host: &str, database: &str| {
            let setting = |name: &str| {
                if name.starts_with("UNIT_") || name.starts_with("PG") { format!("\"{{{{ env_var('{name}') }}}}\"") } else { name.into() }
            };
            format!("{name}: {{type: postgres, host: {}, dbname: {}}}", setting(host), setting(database))
        };
        let dev = output("dev", "UNIT_HOST", "UNIT_NAME");
        assert!(led(&dev, "") && led(&output("dev", "PGHOST", "PGDATABASE"), ""));
        assert!(led(&format!("{dev}, old: {{type: duckdb, path: shop.duckdb}}"), "") && led("old: {type: duckdb, path: shop.duckdb}", ""));
        // Not when any of them can be real, or when only the server is Gremlin's.
        assert!(!led(&format!("{dev}, {}", output("prod", "db.example", "shop")), ""));
        assert!(!led(&output("dev", "UNIT_HOST", "shop"), ""));
        assert!(!led(&output("dev", "localhost", "UNIT_NAME"), "") && !led(&output("dev", "UNIT_HOST", "UNIT_HOST"), ""));
        // Also when the step says that it uses that setting, because it still leads to Gremlin's server.
        assert!(!led(&output("dev", "PGHOST", "shop"), ", uses: PGHOST") && led(&output("dev", "PGHOST", "PGDATABASE"), ", uses: PGHOST"));
        // What nobody set leads nowhere, and dbt can't build there.
        assert!(led(&format!("{dev}, {}", output("prod", "UNIT_LIVE", "shop")), "") && !led(&output("prod", "UNIT_LIVE", "shop"), ""));
        assert!(led(&output("prod", "UNIT_LIVE", "shop"), ", uses: UNIT_LIVE"));
        assert!(!led("dev: {type: postgres, host: \"{{ target.name }}\", dbname: shop}", ""));
        assert!(!led("dev: [", ""));

        // Wherever dbt can start, and however the code says where profiles.yml is.
        let real = ("tools/profiles.yml", "shop: {outputs: {live: {type: postgres, host: db.example, dbname: shop}}}");
        let where_to = |run: &str, more: &[(&str, &str)]| danger(&format!("run: {run}"), parts, &dev, &[&[real], more].concat());
        let named = "that works in the database that tools/profiles.yml names";
        for run in [
            "cd tools && dbt build --project-dir ../transform",
            "cd tools && dbt build --project-dir ../transform --profiles-dir .",
            "dbt ls && DBT_PROFILES_DIR=tools dbt build",
            "sh -c 'dbt run --profiles-dir \"tools\"'",
            "'\"$TOOL\" build --profiles-dir tools'",
        ] {
            assert!(where_to(run, &[]).contains(named), "{run}: {}", where_to(run, &[]));
        }
        let code = |text: &str| where_to("python load.py", &[("load.py", text)]);
        let hidden = "subprocess.run(\"echo 'now' && dbt run --profiles-dir tools\", shell=True)";
        assert!(code(hidden).starts_with("load.py starts dbt") && code(hidden).contains(named), "{}", code(hidden));
        let somewhere = "subprocess.run(['dbt', 'run', '--profiles-dir', '.'], cwd=place)";
        assert!(code(somewhere).contains(named), "{}", code(somewhere));
        for run in [
            "dbt seed --profiles-dir transform; dbt run --profiles-dir transform",
            "cd transform && dbt build --profiles-dir . > \"$OUT\"",
            "cd transform && dbt deps && dbt parse && dbt build",
            "cd tools && dbt build --project-dir ../transform --profiles-dir ../transform",
        ] {
            assert_eq!(where_to(run, &[]), "", "{run}");
        }
    }

    /// Those can lead somewhere else than the names that Gremlin makes up to find that out.
    #[test]
    fn looks_at_the_profile_again_with_the_real_names() {
        let yml = YML.replace("run: python load.py", "run: cd transform && dbt build");
        let own = "dev: {type: postgres, host: \"{{ env_var('PGHOST') }}\", dbname: \"{{ env_var('PGDATABASE') }}\"}";
        let local = |then: &str, other: &str| format!("\"{{{{ '{then}' if env_var('PGHOST') == 'localhost' else {other} }}}}\"");
        for (host, name) in [
            ("\"{{ env_var('PGHOST') }}\"".into(), local("shop", "env_var('PGDATABASE')")),
            // Also when that seems to lead nowhere at first.
            (local("db.example", &format!("'{NOWHERE}'")), "shop".into()),
            (local("db.example", "'used.invalid'"), "shop".into()),
        ] {
            let profile = format!("shop: {{outputs: {{{own}, odd: {{type: postgres, host: {host}, dbname: {name}}}}}}}");
            let project = project(&[(FILE, &yml), ("transform/dbt_project.yml", "name: shop"), ("transform/profiles.yml", &profile)]);
            let settings = Settings::read(project.path());
            let mut pipeline = Pipeline::load(project.path(), &settings, &mut Library::new(project.path())).unwrap();
            assert_eq!(pipeline.steps[0].danger, None, "{profile}");
            for (server, is_safe) in [("db.example", true), ("localhost", false)] {
                let server = Address::parse(&format!("host={server}")).unwrap();
                pipeline.guard(0, project.path(), &settings, Some((&server, "throwaway")));
                assert_eq!(pipeline.steps[0].danger.is_none(), is_safe, "{profile}");
            }
        }
    }

    /// Nobody can see everything that code does. So this doesn't depend on whether anyone saw that it starts dbt.
    #[test]
    fn dbt_only_finds_a_profile_that_gremlin_looked_at() {
        let profile =
            "shop: {outputs: {dev: {type: postgres, host: \"{{ env_var('PGHOST') }}\", dbname: \"{{ env_var('PGDATABASE') }}\"}}}";
        let folder = |run: &str, env: &str| {
            let yml = YML.replace("run: python load.py", run);
            let env = format!("UNIT_BUILD=postgresql://me@localhost/postgres\n{env}");
            let fixed = ("old/profiles.yml", "old: {outputs: {live: {type: postgres, host: db.example, dbname: shop}}}");
            let shop = [("transform/dbt_project.yml", "name: shop"), ("transform/profiles.yml", profile)];
            let project = project(&[&[(FILE, yml.as_str()), (".env", &env), fixed], &shop[..]].concat());
            let settings = Settings::read(project.path());
            let pipeline = Pipeline::load(project.path(), &settings, &mut Library::new(project.path())).unwrap();
            assert_eq!(pipeline.steps[0].danger, None, "{run}");
            let all = pipeline.surroundings(&pipeline.steps[0], &settings, &pipeline.server(&settings).unwrap(), "throwaway");
            let short = |value: String| value.strip_prefix(&*project.path().to_string_lossy()).map(String::from).unwrap_or(value);
            PROFILES_DIR.map(|name| all.get(name).cloned().flatten().map(short))
        };
        let nowhere = || Some(stray::NO_PROFILES.to_string());
        let there = || Some("/transform".to_string());
        // These don't need one, or nobody sees that they do. Or it's one that Gremlin can't lead anywhere, for something that never works in
        // a database.
        for run in ["run: python load.py", "run: dbt deps", "run: ./tools/models", "run: cd old && dbt ls && \"$TOOL\" build"] {
            assert_eq!(folder(run, ""), [None, nowhere()], "{run}");
        }
        for run in ["dbt run", "dbt run --profiles-dir .", "dbt parse && \"$TOOL\" build"] {
            assert_eq!(folder(&format!("run: cd transform && {run}"), ""), [None, there()], "{run}");
        }
        // In a release, dbt works in the real one.
        assert_eq!(folder("run: cd transform && dbt run, only: release", ""), [None, None]);
        // The new name for this setting wins from the old one.
        assert_eq!(folder("run: python load.py", "DBT_ENGINE_PROFILES_DIR=/srv/profiles"), [nowhere(), nowhere()]);
        assert_eq!(folder("run: python load.py", "DBT_PROFILES_DIR=/srv/profiles"), [None, nowhere()]);
        assert_eq!(folder("run: cd transform && dbt run", "DBT_ENGINE_PROFILES_DIR=."), [there(), there()]);
    }

    #[test]
    fn fills_in_every_part_of_a_connection() {
        let yml = YML
            .replace(
                "database: UNIT_TARGET",
                "database: {host: UNIT_HOST, port: UNIT_PORT, name: UNIT_NAME, user: UNIT_USER, password: UNIT_PASSWORD}",
            )
            .replace("prod: UNIT_PROD", "prod: {host: UNIT_PROD_HOST, name: UNIT_PROD_NAME}");
        let folder =
            project(&[(FILE, &yml), (".env", "UNIT_BUILD=postgresql://me:mine@localhost:5433/postgres\nUNIT_PROD_HOST=prod.example\n")]);
        let settings = Settings::read(folder.path());
        let pipeline = Pipeline::load(folder.path(), &settings, &mut Library::new(folder.path())).unwrap();
        let all = pipeline.surroundings(&pipeline.steps[1], &settings, &pipeline.server(&settings).unwrap(), "throwaway");
        let get = |name: &str| all[name].clone().unwrap();
        let parts = ["HOST", "PORT", "NAME", "USER", "PASSWORD"].map(|part| get(&format!("UNIT_{part}")));
        assert_eq!(parts, ["localhost", "5433", "throwaway", "me", "mine"]);
        assert_eq!((get("UNIT_PROD_HOST"), get("UNIT_PROD_NAME")), (NOWHERE.into(), "none".into()));
    }

    #[test]
    fn refuses_code_that_would_work_in_the_real_database() {
        let danger = |code: &str, env: &str| {
            let files = [(FILE, YML), ("load.py", code), (".env", env)];
            load(&files).unwrap().steps[0].danger.clone().unwrap_or_default()
        };
        let set = "UNIT_TARGET=postgresql://app:real@real.example/shop";
        assert!(danger("load_dotenv(find_dotenv(), override = True)", set).contains("load.py lets .env win"));
        assert!(danger("config = dotenv_values('.env')", set).contains("reads .env by itself"));
        assert_ne!(danger("load_dotenv('.env', None, False, True)", set), "");
        assert_ne!(danger("load_dotenv(override=False if testing else True)", set), "");
        assert_ne!(danger("load_dotenv(find('.env', up=True), **options)", set), "");
        assert_ne!(danger("for line in open(root / '.env'):", set), "");
        assert_ne!(danger("text = (Path(__file__).parent / \".env\").read_text()", set), "");
        assert_eq!(danger("load_dotenv(Path('.env'), None, False, False)", set), "");
        assert_eq!(danger("# load_dotenv(override=True)\nload_dotenv(root / '.env')", set), "");
        assert_ne!(danger("load_dotenv(path, override=strict())", set), "");
        assert_ne!(danger("env.read_env(override=True)", set), "");
        assert_eq!(danger("load_dotenv(find_dotenv(), override=False)\nsave(override=True)", set), "");
        assert_eq!(danger("load_dotenv()", set), "");
        // Any other way to a Postgres in there would come back as well.
        for other in ["UNIT_PROD=whatever", "UNIT_CRM=host=crm.example dbname=crm user=app", "PGHOSTADDR=10.0.0.1"] {
            assert!(danger("load_dotenv(override=True)", other).contains(other.split('=').next().unwrap()), "{other}");
        }
        // Then .env says nothing about where the code works.
        assert_eq!(danger("load_dotenv(override=True)", "UNIT_COLOUR=blue\nUNIT_BUILD=postgresql://me@localhost/postgres"), "");
        let yml = YML.replace("python load.py", "bash load.sh");
        let shell = load(&[(FILE, &yml), ("load.sh", "set -a; source ./.env; set +a\npsql"), (".env", set)]).unwrap();
        assert!(shell.steps[0].danger.as_ref().unwrap().contains("load.sh reads .env by itself"));
        let command = |run: &str| {
            let yml = YML.replace("python load.py", &format!("'{run}'"));
            let (go, make) = ("#!/usr/bin/env bash\n. ./.env\npsql", "include .env\nexport\ngo:\n\tpsql\n");
            load(&[
                (FILE, &yml),
                (".env", set),
                ("go", go),
                ("Makefile", make),
                ("other.mine", "go:\n\t@dotenv run -- ./x"),
                ("safe.mk", "go:\n\tpsql"),
            ])
            .unwrap()
            .steps[0]
                .danger
                .is_some()
        };
        for bad in [
            "dotenv run -- python go.py",
            "docker run --env-file .env shop",
            "export $(cat .env | xargs); ./x",
            "env $(grep -v x ./.env) x",
            "docker run --env-file .env shop node x.js",
            "docker run --name node --env-file .env shop",
            "./go",
            "bash go",
            "make all",
            "make -f other.mine all",
        ] {
            assert!(command(bad), "{bad}");
        }
        for fine in [
            "dotenv run --no-override -- python go.py",
            "uv run --env-file .env go.py",
            "node --env-file=.env go.js",
            "test -f .env && ./run",
            "make -f safe.mk all",
        ] {
            assert!(!command(fine), "{fine}");
        }
    }

    /// Nobody knows what's in it, so it can also be something that reads .env.
    #[test]
    fn refuses_code_that_it_cannot_read() {
        let folder = project(&[(FILE, YML), ("load.py", "print()"), (".env", "UNIT_TARGET=postgresql://app:real@real.example/shop")]);
        let settings = Settings::read(folder.path());
        let mut step = Pipeline::load(folder.path(), &settings, &mut Library::new(folder.path())).unwrap().steps.remove(0);
        let danger = |step: &Step| danger(step, &["UNIT_TARGET"], "UNIT_BUILD", &settings).unwrap_or_default();
        assert_eq!(danger(&step), "");
        step.files.push(Source::broken("app/db.py", "the disk is gone"));
        let wanted = "Gremlin can't read app/db.py: the disk is gone. So it doesn't know whether that gets the real UNIT_TARGET from .env";
        assert!(danger(&step).starts_with(wanted), "{}", danger(&step));
    }

    #[test]
    fn finds_the_files_behind_a_step() {
        let files = [
            (FILE, YML),
            ("load.py", "from app.db import connect\nimport requests\n"),
            ("app/__init__.py", ""),
            ("app/db.py", "KEY = open('../secret.txt')\n"),
            ("app/run.py", "from .db import connect\n"),
            ("sql/silver/sales.sql", "INSERT INTO silver.sales SELECT * FROM bronze.sales"),
            ("sql/silver/.hidden.sql", "SELECT 1"),
            ("sql/marts/other.sql", "SELECT 2"),
        ];
        let folder = project(&files);
        let read = || Pipeline::load(folder.path(), &Settings::default(), &mut Library::new(folder.path())).unwrap();
        let paths = |step: &Step| step.files.iter().map(|file| file.path.display().to_string()).collect::<BTreeSet<_>>();
        let before = read();
        assert_eq!(paths(&before.steps[0]), ["app/__init__.py", "app/db.py", "load.py"].map(String::from).into());
        assert_eq!(
            paths(&before.steps[1]),
            ["app/__init__.py", "app/db.py", "app/run.py", "sql/silver/sales.sql"].map(String::from).into()
        );
        // A change only concerns the steps that use the file.
        fs::write(folder.path().join("sql/silver/sales.sql"), "TRUNCATE Silver.SALES").unwrap();
        let after = read();
        assert!(after.steps[1].mentions(&Name::new("silver", "sales")) && !after.steps[0].mentions(&Name::new("silver", "sales")));
        assert_eq!(before.steps[0].fingerprint, after.steps[0].fingerprint);
        assert_ne!(before.steps[1].fingerprint, after.steps[1].fingerprint);
        fs::write(folder.path().join(FILE), YML.replace("run: python load.py", "run: python load.py, uses: UNIT_CRM")).unwrap();
        assert_ne!(read().steps[0].fingerprint, after.steps[0].fingerprint);
    }

    #[test]
    fn shows_what_fills_a_table_before_what_made_it() {
        let yml = YML.replace("steps:\n", "steps:\n  - {name: tables, run: psql -f sql/tables.sql, once: true}\n");
        let folder = project(&[
            (FILE, &yml),
            ("sql/tables.sql", "CREATE TABLE silver.sales (id int); CREATE TABLE silver.customers (id int);"),
            ("app/run.py", "import sys"),
            ("sql/silver/customers.sql", "INSERT INTO silver.customers SELECT 1"),
            ("sql/silver/sales.sql", "INSERT INTO silver.sales SELECT 1"),
        ]);
        let pipeline = Pipeline::load(folder.path(), &Settings::default(), &mut Library::new(folder.path())).unwrap();
        let makers = [&pipeline.steps[0], &pipeline.steps[2]].map(|step| step.maker(Vec::new())).to_vec();
        let node = Node { makers, ..blank("table.silver.sales".into(), "silver.sales".into(), Kind::Table) };
        let paths: Vec<String> = pipeline.files_of(&node).iter().map(|file| file.path.display().to_string()).collect();
        assert_eq!(paths, ["sql/silver/sales.sql", "sql/tables.sql", "sql/silver/customers.sql", "app/run.py"]);
    }

    #[test]
    fn reads_env_files_like_python_does() {
        let all = dotenv(
            "# a comment\nexport A=one\nB = 'single ${A}' \nC=\"two\\nlines\" # why\nD=${A}-${B}\nE=plain # why\nF=a#b\nnothing\nG=\nH=\"x=y;z\"\n",
        );
        let get = |name: &str| all.get(name).map(String::as_str);
        assert_eq!(get("A"), Some("one"));
        assert_eq!(get("B"), Some("single ${A}"));
        assert_eq!(get("C"), Some("two\nlines"));
        assert_eq!(get("D"), Some("one-single ${A}"));
        assert_eq!(get("E"), Some("plain"));
        assert_eq!(get("F"), Some("a#b"));
        assert_eq!(get("G"), Some(""));
        assert_eq!(get("H"), Some("x=y;z"));
        assert_eq!(all.len(), 8);
    }

    #[test]
    fn hides_every_kind_of_password() {
        let set = [
            ("UNIT_DB", "postgresql://app:p%40ss-word@db/shop"),
            ("UNIT_REDIS", "redis://:hunter22@cache"),
            ("UNIT_MSSQL", "DRIVER={ODBC Driver 18};SERVER=till;UID=reader;PWD=S3cret;"),
            ("API_TOKEN", "tok-12345"),
            ("MSSQL_PASSWORD", "letmein"),
            ("PWD", "/home/me/shop"),
            ("UNIT_COLOUR", "blue"),
            ("UNIT_AUTH", "n0-name-for-it"),
            ("UNIT_PASS", "abc"),
            ("UNIT_LOCAL", "postgres://postgres:postgres@localhost/x"),
        ];
        let secrets = Secrets::among(set.iter().map(|(name, value)| (name.to_string(), value.to_string())), &["UNIT_AUTH"]);
        let text = "p%40ss-word p@ss-word hunter22 S3cret tok-12345 letmein /home/me/shop blue reader";
        assert_eq!(secrets.hide(text), "••• ••• ••• ••• ••• ••• /home/me/shop blue reader");
        // These could be anything, so only where it's clear what they are.
        assert_eq!(secrets.hide("🔑PASSWORD=abc €=abc"), "🔑PASSWORD=••• €=abc");
        let text = "n0-name-for-it PGPASSWORD=abc {'password': 'abc'} abc abcd psql: postgres postgres://postgres:postgres@localhost";
        let hidden = "••• PGPASSWORD=••• {'password': '•••'} abc abcd psql: postgres postgres://postgres:•••@localhost";
        assert_eq!(secrets.hide(text), hidden);
    }

    #[test]
    fn never_draws_a_circle() {
        let mut web = Web::default();
        for (from, to) in [("a", "b"), ("b", "c"), ("c", "a"), ("a", "b"), ("c", "c")] {
            web.join(from, to);
        }
        let sorted = web.sorted();
        let ids: Vec<&str> = sorted.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["a", "b", "c"]);
        assert_eq!(sorted[1].1, ["a"]);
    }
}
