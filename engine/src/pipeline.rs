//! A pipeline of someone's own code, as it's described in gremlin.yml.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    env,
    fs::{self, File},
    io::Read,
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

use crate::{
    jinja::{Relation, quote_ident, quote_text},
    lineage::{self, Flow, Said, Seen},
    postgres::{Address, Catalog, Name, encode, is_address, scheme},
    process::Surroundings,
    production::hex,
    project::{Check, Kind, Maker, Node, Profile, Project, blank, hash},
    yaml,
};

pub const FILE: &str = "gremlin.yml";
/// A host that can't exist. Whatever leads to production leads here while Gremlin runs a step.
pub const NOWHERE: &str = "gremlin-keeps-this-out-of-reach.invalid";
/// Files with code in them, and how a comment starts there.
const CODE: [(&str, &str); 18] = [
    ("sql", "--"),
    ("py", "#"),
    ("sh", "#"),
    ("bash", "#"),
    ("zsh", "#"),
    ("ksh", "#"),
    ("mk", "#"),
    ("rb", "#"),
    ("r", "#"),
    ("pl", "#"),
    ("js", "//"),
    ("mjs", "//"),
    ("ts", "//"),
    ("go", "//"),
    ("java", "//"),
    ("kt", "//"),
    ("cs", "//"),
    ("php", "//"),
];
/// Bigger files than this aren't read. A change shows in their size and date.
const MAX_FILE: u64 = 4 << 20;
const MAX_FILES: usize = 400;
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
                all.extend([user, password].into_iter().flatten().map(|key| (key.clone(), "none".into())));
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

/// One command of someone's own.
#[derive(Clone, Debug)]
pub struct Step {
    pub name: String,
    pub run: String,
    /// The other system that it brings data in from.
    pub from: Option<String>,
    /// Only for a new database, such as a script that makes the tables.
    pub once: bool,
    /// It does something that can't be tried out.
    pub only_release: bool,
    /// The settings with another Postgres that it needs, such as the one that it gets its data from.
    pub uses: Vec<String>,
    /// The files that belong to it, as far as Gremlin can tell.
    pub files: Vec<Source>,
    /// Changes when the command or one of its files does.
    pub fingerprint: String,
    /// Why it's too dangerous to run.
    pub danger: Option<String>,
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
        let same = |flow: &Flow| flow.into.name == name.name && flow.into.schema.as_ref().is_none_or(|schema| *schema == name.schema);
        if flows.is_empty() { self.mentions(name) } else { flows.iter().any(same) }
    }

    /// Everything that the SQL in its code says.
    fn said(&self) -> Said {
        let mut said = Said::default();
        // A command can have SQL in it as well.
        lineage::strings(&self.run, "#").iter().for_each(|sql| said.add(sql));
        for (file, text) in self.files.iter().filter_map(|file| Some((file, file.text.as_ref()?))) {
            if file.is("sql") {
                said.add(text);
            } else {
                lineage::strings(text, file.comment().unwrap_or("#")).iter().for_each(|sql| said.add(sql));
            }
        }
        said
    }

    pub fn mentions(&self, name: &Name) -> bool {
        self.run.contains(&name.name) || self.files.iter().any(|file| file.text.as_ref().is_some_and(|text| text.contains(&name.name)))
    }
}

/// A file that a step uses.
#[derive(Clone, Debug)]
pub struct Source {
    /// Seen from the folder of the project.
    pub path: PathBuf,
    /// Only for code.
    pub text: Option<String>,
    /// What it's written in, as the end of a file name.
    kind: String,
}

impl Source {
    /// Without its text. A script without anything behind its name says on its first line what it's written in.
    fn new(root: &Path, path: PathBuf) -> Self {
        let name = path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        let kind = match path.extension() {
            _ if name.starts_with("makefile") || name.starts_with("gnumakefile") => "mk".into(),
            Some(extension) => extension.to_string_lossy().to_lowercase(),
            None => {
                let mut start = Vec::new();
                let _ = File::open(root.join(&path)).and_then(|file| file.take(200).read_to_end(&mut start));
                let start = String::from_utf8_lossy(&start).into_owned();
                let program = start.strip_prefix("#!").and_then(|rest| rest.lines().next()).unwrap_or_default();
                let kinds =
                    [("python", "py"), ("node", "js"), ("ruby", "rb"), ("perl", "pl"), ("Rscript", "r"), ("php", "php"), ("sh", "sh")];
                kinds.iter().find(|(name, _)| program.contains(name)).map(|(_, kind)| kind.to_string()).unwrap_or_default()
            }
        };
        Self { path, text: None, kind }
    }

    fn is(&self, extension: &str) -> bool {
        self.kind == extension
    }

    fn comment(&self) -> Option<&'static str> {
        CODE.iter().find(|(extension, _)| self.is(extension)).map(|(_, comment)| *comment)
    }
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
}

/// What a step did the last times that it ran.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trace {
    pub writes: BTreeSet<Name>,
    pub reads: BTreeSet<Name>,
    /// The version of the step that did this. Empty if it never got to the end.
    pub fingerprint: String,
    /// What it did when it started again after that and didn't get to the end. What it left behind can still be
    /// there, and nobody knows whether that's right.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub half: Option<Box<Trace>>,
}

impl Trace {
    pub fn ever(&self) -> bool {
        !self.fingerprint.is_empty()
    }

    /// Whether this version of the step has done all of its work.
    pub fn is_done(&self, step: &Step) -> bool {
        self.fingerprint == step.fingerprint && self.half.is_none()
    }

    /// It starts now, and may never get to the end.
    pub fn begin(&mut self, step: &Step) {
        let half = self.half.get_or_insert_default();
        if half.fingerprint != step.fingerprint {
            half.writes.retain(|name| step.mentions(name));
            half.reads.retain(|name| step.mentions(name));
            half.fingerprint.clone_from(&step.fingerprint);
        }
    }
}

/// By step.
pub type Traces = BTreeMap<String, Trace>;

pub fn exists(root: &Path) -> bool {
    root.join(FILE).is_file()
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
    pub fn load(root: &Path, settings: &Settings) -> Result<Self> {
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
            steps.push(step);
        }
        if steps.iter().all(|step| step.only_release) {
            bail!("{FILE} has no steps that Gremlin can run");
        }
        for step in &mut steps {
            step.files = reach(root, &step.run);
            step.fingerprint = fingerprint(root, step);
            for name in &step.uses {
                let target = targets.iter().find(|(_, slot)| slot.names().contains(&name.as_str())).map(|(target, _)| target.as_str());
                let ours =
                    (database.names().contains(&name.as_str()) || *name == build_on).then_some("the database that Gremlin builds in");
                if let Some(place) = target.or(ours) {
                    bail!("{FILE}: the step {} can't use {name}, because that leads to {place}", step.name);
                }
            }
            let mut own = database.names();
            own.extend(targets.iter().flat_map(|(_, slot)| slot.names()));
            step.danger = danger(step, &own, &build_on, settings);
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
        Ok(Self { name, database, build_on, targets, steps, checks, notices })
    }

    pub fn step(&self, name: &str) -> Option<&Step> {
        self.steps.iter().find(|step| step.name == name)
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

    /// The settings for a step: the usual ones, but with the way to every other database cut off.
    pub fn surroundings(&self, step: &Step, settings: &Settings, address: &Address, database: &str) -> Surroundings {
        let some = |all: Vec<(String, String)>| all.into_iter().map(|(name, value)| (name, Some(value)));
        let mut all: Surroundings = settings.file.iter().map(|(name, value)| (name.clone(), Some(value.clone()))).collect();
        all.retain(|name, _| env::var_os(name).is_none());
        all.insert("PYTHONUNBUFFERED".into(), Some("1".into()));
        // Every other Postgres, unless gremlin.yml says that the step needs it.
        all.extend(some(self.closed(step, settings).into_iter().flat_map(|name| Slot::Whole(name).lead_nowhere(settings)).collect()));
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
        // Last, because this is the one that has to be right.
        all.extend(some(self.database.lead_to(address, database, settings)));
        all
    }

    /// Everything there is to see: what Postgres has, and which step made it.
    pub fn draw(&self, catalog: &Catalog, traces: &Traces) -> Project {
        let steps: Vec<&Step> = self.steps.iter().filter(|step| !step.only_release).collect();
        let none = Trace::default();
        // A table that nobody makes any more stays behind in the database, but it's no part of the pipeline.
        let made = |step: &Step| -> BTreeSet<Name> {
            let trace = traces.get(&step.name).unwrap_or(&none);
            let still = |name: &&Name| catalog.contains_key(*name) && (trace.fingerprint == step.fingerprint || step.mentions(name));
            trace.writes.iter().filter(still).cloned().collect()
        };
        let made: Vec<BTreeSet<Name>> = steps.iter().map(|step| made(step)).collect();
        let all: BTreeSet<&Name> = made.iter().flatten().collect();

        let mut web = Web::default();
        let mut nodes: BTreeMap<String, Node> = BTreeMap::new();
        let mut last: Vec<String> = Vec::new();
        for (step, made) in steps.iter().zip(&made) {
            let origin = step.from.as_ref().map(|from| {
                let id = format!("origin.{from}");
                let node = nodes.entry(id.clone()).or_insert_with(|| blank(id.clone(), from.clone(), Kind::Origin));
                node.makers.push(step.maker());
                node.fingerprint = hash(&[&node.fingerprint, &step.fingerprint]);
                web.add(&id);
                id
            });
            let trace = traces.get(&step.name).unwrap_or(&none);
            let reads: BTreeSet<Name> = trace.reads.iter().filter(|name| all.contains(*name)).cloned().collect();
            if made.is_empty() {
                let id = format!("step.{}", step.name);
                let node = Node {
                    fingerprint: step.fingerprint.clone(),
                    makers: vec![step.maker()],
                    ..blank(id.clone(), step.name.clone(), Kind::Step)
                };
                nodes.insert(id.clone(), node);
                web.add(&id);
                // Until it has run, all there is to know is what it comes after.
                let ran = trace.ever();
                let before = if ran { reads.iter().map(table_id).collect() } else { std::mem::take(&mut last) };
                for parent in origin.iter().chain(before.iter().filter(|_| origin.is_none() || ran)) {
                    web.join(parent, &id);
                }
                last = vec![id];
                continue;
            }
            let parents = Seen { written: made, read: &reads, catalog }.parents(&step.said());
            for name in made {
                let (id, thing) = (table_id(name), &catalog[name]);
                let kind = if thing.definition.is_some() { Kind::View } else { Kind::Table };
                let node = nodes.entry(id.clone()).or_insert_with(|| Node {
                    description: thing.description.clone(),
                    columns: thing.columns.clone(),
                    compiled: thing.definition.clone().unwrap_or_default(),
                    group: Some(name.schema.clone()),
                    relation: Some(relation(name)),
                    ..blank(id.clone(), name.to_string(), kind)
                });
                node.makers.push(step.maker());
                node.fingerprint = hash(&[&node.fingerprint, &step.fingerprint]);
                web.add(&id);
            }
            for name in made {
                let id = table_id(name);
                if let (Some(origin), None) = (&origin, &catalog[name].definition) {
                    web.join(origin, &id);
                }
                for parent in parents.get(name).into_iter().flatten().filter(|parent| all.contains(parent)) {
                    web.join(&table_id(parent), &id);
                }
            }
            last = made.iter().map(table_id).collect();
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
                let near = catalog.keys().find(|name| name.to_string().eq_ignore_ascii_case(&wanted.table.to_string()));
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
                let check = wanted.check(&id, node.checks.len());
                node.checks.push(check);
            }
        }

        let mut order = web.sorted();
        let mut sorted = Vec::new();
        for (id, parents) in order.drain(..) {
            let Some(mut node) = nodes.remove(&id) else { continue };
            node.parents = parents;
            let files = self.files_of(&node);
            node.file = files.first().map(|file| file.path.to_string_lossy().into_owned());
            let texts: Vec<&str> = files.iter().filter_map(|file| file.text.as_deref()).collect();
            node.revision = hash(&[&node.compiled, &node.fingerprint, &texts.concat()]);
            sorted.push(node);
        }
        let left: Vec<String> = traces
            .values()
            .flat_map(|trace| &trace.writes)
            .filter(|name| catalog.contains_key(*name) && !all.contains(name))
            .map(Name::to_string)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut notices = self.notices.clone();
        for step in self.steps.iter().filter(|step| step.only_release) {
            notices.push(format!("The step {} only runs in a release, so nothing here shows what it does.", step.name));
        }
        if !left.is_empty() {
            notices.push(format!("No step makes {} any more. It's gone after a run that starts from scratch.", left.join(", ")));
        }
        Project {
            name: self.name.clone(),
            target: "workshop".into(),
            nodes: sorted,
            notices,
            obstacles: Vec::new(),
            tests: String::new(),
            profile: Profile::default(),
        }
    }

    /// The code behind a machine: what makes it, and nothing that's the same for everything first.
    pub fn files_of(&self, node: &Node) -> Vec<&Source> {
        let mut steps: Vec<&Step> = node.makers.iter().filter_map(|maker| self.step(&maker.step)).collect();
        steps.sort_by_key(|step| step.once);
        let mut files: Vec<(bool, &Source)> = Vec::new();
        for step in steps {
            for file in step.files.iter().filter(|file| file.text.is_some()) {
                if !files.iter().any(|(_, other)| other.path == file.path) {
                    files.push((step.once, file));
                }
            }
        }
        // The file that talks about this table says the most. What fills a table says more than what made it once,
        // and SQL says more than what runs it.
        let name = node.name.rsplit('.').next().unwrap_or_default().to_string();
        files.sort_by_key(|(once, file)| {
            let about = node.kind != Kind::Origin && file.text.as_ref().is_some_and(|text| text.contains(&name));
            (!about, *once, !file.is("sql"))
        });
        files.into_iter().map(|(_, file)| file).collect()
    }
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
        only(step, &["name", "run", "from", "once", "only", "uses"], &place)?;
        let run = text(&get("run"), &format!("the command ('run') of {place}"))?;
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
        Ok(Self { name, run, from, once, only_release, uses, files: Vec::new(), fingerprint: String::new(), danger: None })
    }

    fn maker(&self) -> Maker {
        Maker { step: self.name.clone(), run: self.run.clone() }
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
#[derive(Clone, Debug, Default)]
pub struct Settings {
    file: BTreeMap<String, String>,
}

impl Settings {
    pub fn read(root: &Path) -> Self {
        let text = fs::read_to_string(root.join(".env")).unwrap_or_default();
        Self { file: dotenv(&text) }
    }

    /// The terminal wins, as it does everywhere else.
    pub fn get(&self, name: &str) -> Option<String> {
        env::var(name).ok().or_else(|| self.file.get(name).cloned())
    }

    fn all(&self) -> impl Iterator<Item = (String, String)> {
        let set = env::vars_os().filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)));
        set.chain(self.file.clone())
    }

    /// Everything that nobody should see on a screen or in a file.
    pub fn secrets(&self, pipeline: &Pipeline) -> Secrets {
        let slots = [&pipeline.database].into_iter().chain(pipeline.targets.iter().map(|(_, slot)| slot));
        let named = slots.filter_map(|slot| if let Slot::Parts { password, .. } = slot { password.as_deref() } else { None });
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

/// The place of a file seen from the project, if it's really in there and isn't hidden.
fn inside(root: &Path, path: &Path) -> Option<PathBuf> {
    let (root, path) = (root.canonicalize().ok()?, path.canonicalize().ok()?);
    let own = path.strip_prefix(&root).ok()?;
    let hidden = own.components().any(|part| matches!(part, Component::Normal(name) if name.to_string_lossy().starts_with('.')));
    (!hidden && path.is_file()).then(|| own.to_path_buf())
}

/// Finds the files that a command uses: the ones it names, what those name in turn, and the modules that
/// Python code imports. A folder counts with everything in it.
fn reach(root: &Path, run: &str) -> Vec<Source> {
    let mut found: Vec<Source> = Vec::new();
    let mut queue: VecDeque<PathBuf> = VecDeque::new();
    let words = |text: &str| -> Vec<String> {
        let part = |c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '~'));
        text.split(part).filter(|word| word.contains(['.', '/'])).map(String::from).collect()
    };
    let within = |folder: PathBuf| -> Vec<PathBuf> {
        let own = folder.canonicalize().ok().filter(|path| path.is_dir() && root.canonicalize().is_ok_and(|root| *path != root));
        let files = own.into_iter().flat_map(|path| WalkDir::new(path).max_depth(3).sort_by_file_name()).flatten();
        files.filter(|file| file.file_type().is_file()).map(|file| file.into_path()).take(MAX_FILES).collect()
    };
    for word in run.split_whitespace().map(|word| word.trim_matches(['"', '\'', ';'])).filter(|word| !word.is_empty()) {
        queue.extend(within(root.join(word)));
        queue.push_back(root.join(word));
    }
    // Make has a file that nobody names, unless someone does.
    let parts: Vec<&str> = run.split_whitespace().collect();
    let mut chosen = None;
    if parts.iter().any(|part| ["make", "gmake"].contains(part)) {
        let named = parts.iter().position(|part| ["-f", "--file", "--makefile"].contains(part)).and_then(|at| parts.get(at + 1));
        chosen = named.map(|name| root.join(name.trim_matches(['"', '\''])));
        match &chosen {
            Some(path) => queue.push_back(path.clone()),
            None => queue.extend(["GNUmakefile", "makefile", "Makefile"].map(|name| root.join(name))),
        }
    }
    let chosen = chosen.and_then(|path| inside(root, &path));
    queue.extend(words(run).into_iter().map(|word| root.join(word)));
    let mut parts = run.split_whitespace();
    while let Some(part) = parts.next() {
        if part == "-m" {
            queue.extend(parts.next().into_iter().flat_map(|module| module_files(&[root.into()], module)));
        }
    }
    let mut seen = HashSet::new();
    while let Some(path) = queue.pop_front() {
        let Some(own) = inside(root, &path).filter(|own| seen.insert(own.clone())) else { continue };
        if found.len() >= MAX_FILES {
            break;
        }
        let mut source = Source::new(root, own.clone());
        if chosen.as_ref() == Some(&own) {
            source.kind = "mk".into();
        }
        let small = fs::metadata(root.join(&own)).is_ok_and(|about| about.len() <= MAX_FILE);
        if source.comment().is_some() && small {
            source.text = fs::read(root.join(&own)).ok().map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
        }
        if let Some(text) = &source.text {
            let folder = root.join(&own).parent().map(Path::to_path_buf).unwrap_or_default();
            let near = [folder.clone(), root.to_path_buf()];
            for word in words(text) {
                queue.extend(near.iter().map(|near| near.join(&word)));
            }
            if source.is("py") {
                queue.extend(imports(text, &folder, root));
            }
            if !source.is("sql") {
                for named in lineage::strings(text, source.comment().unwrap_or("#")) {
                    let named = named.trim_end_matches('/');
                    if !named.is_empty() && named.len() < 200 && !named.contains(['\n', '*', '?']) && !named.starts_with('.') {
                        queue.extend(near.iter().flat_map(|near| within(near.join(named))));
                    }
                }
            }
        }
        found.push(source);
    }
    found
}

/// Where a module can be. Python also runs the __init__.py of every folder on the way there.
fn module_files(folders: &[PathBuf], module: &str) -> Vec<PathBuf> {
    let path = module.replace('.', "/");
    let above: Vec<&Path> = Path::new(&path).ancestors().skip(1).filter(|folder| !folder.as_os_str().is_empty()).collect();
    folders
        .iter()
        .flat_map(|folder| {
            let own = [folder.join(format!("{path}.py")), folder.join(&path).join("__init__.py"), folder.join(&path).join("__main__.py")];
            own.into_iter().chain(above.iter().map(|package| folder.join(package).join("__init__.py"))).collect::<Vec<_>>()
        })
        .collect()
}

/// The files that a Python file imports, as far as they're in the project.
fn imports(text: &str, folder: &Path, root: &Path) -> Vec<PathBuf> {
    let near = [folder.to_path_buf(), root.to_path_buf(), root.join("src")];
    let mut files = Vec::new();
    for line in text.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("import ") {
            files.extend(rest.split(',').filter_map(|part| part.split_whitespace().next()).flat_map(|module| module_files(&near, module)));
        } else if let Some((module, names)) = line.strip_prefix("from ").and_then(|rest| rest.split_once(" import ")) {
            let dots = module.chars().take_while(|c| *c == '.').count();
            let up = (1..dots).fold(folder.to_path_buf(), |at, _| at.parent().map(Path::to_path_buf).unwrap_or(at));
            let near = if dots > 0 { vec![up] } else { near.to_vec() };
            let module = module.trim_start_matches('.').trim();
            files.extend(module_files(&near, module));
            for name in names.split(',').filter_map(|part| part.trim_matches(['(', ')', ' ']).split_whitespace().next()) {
                files.extend(module_files(&near, if module.is_empty() { name.into() } else { format!("{module}.{name}") }.as_str()));
            }
        }
    }
    files
}

fn fingerprint(root: &Path, step: &Step) -> String {
    let mut all = Sha256::new();
    all.update(step.run.as_bytes());
    for name in &step.uses {
        all.update([1]);
        all.update(name.as_bytes());
    }
    for file in &step.files {
        all.update([0]);
        all.update(file.path.to_string_lossy().as_bytes());
        all.update([0]);
        let path = root.join(&file.path);
        let Ok(about) = fs::metadata(&path) else { continue };
        if let Some(text) = &file.text {
            all.update(text.as_bytes());
        } else if about.len() <= MAX_FILE {
            let mut bytes = Vec::new();
            let _ = File::open(&path).and_then(|mut file| file.read_to_end(&mut bytes));
            all.update(&bytes);
        } else {
            all.update(format!("{} {:?}", about.len(), about.modified().ok()).as_bytes());
        }
    }
    hex(&all.finalize())[..16].into()
}

/// What's between the brackets of a call, without the first one.
fn arguments(rest: &str) -> &str {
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
    let texts = || step.files.iter().filter_map(|file| file.text.as_deref()).chain([step.run.as_str()]);
    // It's in most .env files, and only matters to code that knows about it.
    let other = other.filter(|name| *name != build_on || texts().any(|text| text.contains(build_on)));
    let name = own.iter().copied().chain(USUAL).filter(|name| settings.file.contains_key(*name)).chain(other).next()?;

    let run = [("The command".to_string(), step.run.as_str(), "#", true)];
    let files = step.files.iter().filter_map(|file| {
        let sign = file.comment().filter(|_| !file.is("sql"))?;
        Some((
            file.path.display().to_string(),
            file.text.as_deref()?,
            sign,
            ["sh", "bash", "zsh", "ksh", "mk"].contains(&file.kind.as_str()),
        ))
    });
    run.into_iter().chain(files).find_map(|(place, text, sign, shell)| {
        let what = overrules(text, sign, shell)?;
        Some(format!(
            "{place} {what}. So it would get the real {name} from there, and that has to stay out of reach. \
             Change that, or take {name} out of .env."
        ))
    })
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
        Pipeline::load(folder.path(), &Settings::read(folder.path()))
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
        let pipeline = Pipeline::load(folder.path(), &settings).unwrap();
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
        let pipeline = Pipeline::load(folder.path(), &settings).unwrap();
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
        let read = || Pipeline::load(folder.path(), &Settings::default()).unwrap();
        let paths = |step: &Step| step.files.iter().map(|file| file.path.display().to_string()).collect::<BTreeSet<_>>();
        let before = read();
        assert_eq!(paths(&before.steps[0]), ["app/__init__.py", "app/db.py", "load.py"].map(String::from).into());
        assert_eq!(
            paths(&before.steps[1]),
            ["app/__init__.py", "app/db.py", "app/run.py", "sql/silver/sales.sql"].map(String::from).into()
        );
        // A change only concerns the steps that use the file.
        fs::write(folder.path().join("sql/silver/sales.sql"), "SELECT 3").unwrap();
        let after = read();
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
        let pipeline = Pipeline::load(folder.path(), &Settings::default()).unwrap();
        let makers = [&pipeline.steps[0], &pipeline.steps[2]].map(Step::maker).to_vec();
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
