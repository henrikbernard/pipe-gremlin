//! Reads a dbt project from disk and works out what to build, in which order.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ffi::OsString,
    fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

use crate::{
    jinja::{
        Jinja, NOT_YET, Relation, Seen, Target, asked_by, only_settings, quote_ident, quote_text, render_for, render_profile_text, unquoted,
    },
    pipeline::Settings,
    postgres::Address,
    process::Surroundings,
    production::hex,
    warehouse::from_scratch,
    yaml,
};

/// The catalog name of Gremlin's own database, .gremlin/workshop.duckdb.
pub const WORKSHOP: &str = "workshop";
/// Where the workshop keeps the results of earlier runs.
pub const NOTEBOOK: &str = "_gremlin";
/// The catalog name of the empty database that Gremlin starts from when there is no workshop.
pub const DESK: &str = "gremlin_desk";
/// The catalog names of the throwaway databases in which the gremlin breaks things.
pub const TRIAL: &str = "gremlin_trial";
pub const CONTROL: &str = "gremlin_control";
/// The catalog names of the databases of a try: what the project makes now, and what it made in the last run. There can be a few tries
/// at once: the one of someone's own change, that of an idea of the gremlin, and two of the idea that it's still working on.
pub const RIGS: [[&str; 2]; 4] = [
    ["gremlin_try", "gremlin_before"],
    ["gremlin_try_2", "gremlin_before_2"],
    ["gremlin_try_3", "gremlin_before_3"],
    ["gremlin_try_4", "gremlin_before_4"],
];
/// The same for what it makes when it's built once more. That's only there while one of them is being made.
pub const RIG_AGAIN: &str = "gremlin_again";
/// The catalog name of the database in which a release is built and checked.
pub const RELEASE: &str = "gremlin_release";
/// The catalog name of the empty database that shows what production will make of a release.
pub const DRAFT: &str = "gremlin_draft";
/// The catalog name of the database with the tables that a release replaced.
pub const SAVED: &str = "gremlin_saved";
/// Where production keeps the list of its releases.
pub const JOURNAL: &str = "gremlin";
/// Ephemeral models are pasted into each other, so their SQL can grow beyond all reason.
const MAX_SQL: usize = 2_000_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Source,
    Seed,
    View,
    Table,
    Incremental,
    /// Keeps what every row was before it changed. Only dbt itself can make those, so never on DuckDB.
    Snapshot,
    /// Never stored: its SQL is pasted into the models that use it.
    Ephemeral,
    /// Something outside the project that uses the data, such as a dashboard.
    Exposure,
    /// Another system that a step brings data in from. Gremlin never goes in there itself.
    Origin,
    /// A step that has no table to show for it, or that hasn't run yet.
    Step,
}

/// What fills a table, in a project with code of its own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Maker {
    pub step: String,
    pub run: String,
    /// The machines that it makes this one from.
    #[serde(skip)]
    pub takes: Vec<String>,
    /// The ones that it only takes the old rows of, before it fills them again itself.
    #[serde(skip)]
    pub old: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Node {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub file: Option<String>,
    /// The .yml file that says something about it.
    #[serde(skip)]
    pub listed: Option<String>,
    pub description: String,
    pub tags: Vec<String>,
    pub parents: Vec<String>,
    pub checks: Vec<Check>,
    pub columns: BTreeMap<String, String>,
    /// Why this node can't be built, if we already know.
    pub error: Option<String>,
    #[serde(skip)]
    pub relation: Option<Relation>,
    #[serde(skip)]
    pub raw: String,
    #[serde(skip)]
    pub compiled: String,
    /// The SQL for later runs of an incremental model, or why there is none.
    #[serde(skip)]
    pub compiled_next: Option<Result<String, String>>,
    #[serde(skip)]
    pub config: Map<String, Json>,
    #[serde(skip)]
    pub path: PathBuf,
    /// Changes whenever a rebuild would give a different result.
    #[serde(skip)]
    pub fingerprint: String,
    /// Changes whenever there is something else to read here, even if a rebuild gives the same.
    pub revision: String,
    /// Machines with the same one stand together.
    pub group: Option<String>,
    /// The parents that it only counts the rows of. So it isn't made from what's in them.
    #[serde(skip)]
    pub counts: Vec<String>,
    /// Nothing for a dbt project.
    pub makers: Vec<Maker>,
    /// Whether the gremlin can break a copy of it.
    pub breakable: bool,
    /// Whether it only starts over when someone asks for that. With full_refresh in its config, it always does or it never does.
    pub lasts: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct Check {
    pub id: String,
    pub name: String,
    pub column: Option<String>,
    /// False for checks that only warn.
    #[serde(skip)]
    pub blocking: bool,
    #[serde(skip)]
    pub needs: Vec<String>,
    #[serde(skip)]
    pub sql: Result<String, String>,
    /// Only when dbt itself does this check. It changes whenever dbt would look for something else.
    #[serde(skip)]
    pub dbt: Option<String>,
    /// What it looks for, if it's one of dbt's own checks on a column.
    #[serde(skip)]
    pub rule: Option<Rule>,
    /// The file with its SQL, if someone wrote that by hand.
    #[serde(skip)]
    pub file: Option<String>,
}

/// What dbt's own checks look for in a column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rule {
    NotNull,
    Unique,
    /// It only has these values.
    Known(Vec<String>),
    /// Every value is also in a column of this machine.
    Match {
        node: String,
        field: String,
    },
}

impl Check {
    /// What people call it, with the machine and the column that it looks at.
    pub fn title(&self, machine: &str) -> String {
        let column = self.column.as_ref().map(|column| format!(".{column}")).unwrap_or_default();
        format!("{} on {machine}{column}", self.name)
    }

    /// True when Gremlin can't do this check yet, although dbt can.
    pub fn unsupported(&self) -> bool {
        self.sql.as_ref().is_err_and(|why| why.contains(NOT_YET))
    }

    pub fn fingerprint(&self) -> String {
        // What dbt made of it says where the tables are as well, and it's only there after a run.
        let what = self.dbt.as_deref().or(self.sql.as_deref().ok()).unwrap_or_default();
        hash(&[what, if self.blocking { "error" } else { "warn" }])
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Profile {
    pub name: String,
    pub engine: String,
    pub target: String,
    pub schema: String,
    pub threads: i64,
    /// The main database, the way profiles.yml writes it.
    pub path: String,
    /// Existing DuckDB files to read sources from. Always opened read-only.
    pub databases: Vec<(String, PathBuf)>,
    /// The database that dbt builds in, and that sources are in when they don't name one.
    pub main: Option<String>,
    /// Where Postgres looks for a name without a schema.
    pub search_path: Option<String>,
}

/// Which version of a project to read, and where its tables go.
#[derive(Clone, Debug)]
pub struct Site {
    /// The folder of the project. Its data, its profile and .gremlin are found from here.
    pub root: PathBuf,
    /// The folder with dbt_project.yml. Another one for a version that was put aside.
    pub files: PathBuf,
    /// The output in profiles.yml. None for the one that the profile picks itself.
    pub target: Option<String>,
    /// The database that the tables go to. None for the real one.
    pub home: Option<&'static str>,
}

impl Site {
    pub fn workshop(root: &Path) -> Self {
        Self { root: root.into(), files: root.into(), target: None, home: Some(WORKSHOP) }
    }
}

/// An output in profiles.yml.
#[derive(Clone, Debug, Serialize)]
pub struct Output {
    pub name: String,
    /// The one that's used when nobody asks for another.
    pub usual: bool,
    /// The database file, seen from the project.
    pub file: Option<String>,
    /// Why nothing can be deployed there.
    pub problem: Option<String>,
}

/// Who does the work in a project.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Way {
    /// Gremlin itself, on DuckDB.
    Dbt,
    /// The dbt that someone has.
    DbtOnPostgres,
    /// Someone's own code, on Postgres.
    Own,
}

#[derive(Debug, Serialize)]
pub struct Project {
    pub name: String,
    pub target: String,
    pub way: Way,
    /// The step where someone's own dbt does its work. None when there's no such step.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dbt: Option<String>,
    /// Parents always come before children.
    pub nodes: Vec<Node>,
    /// Parts of the project that Gremlin noticed but can't use yet.
    pub notices: Vec<String>,
    /// The notices about something that dbt would do in the database, or would check.
    #[serde(skip)]
    pub obstacles: Vec<String>,
    /// The folder for hand-written checks.
    #[serde(skip)]
    pub tests: String,
    #[serde(skip)]
    pub profile: Profile,
}

impl Project {
    pub fn node(&self, id: &str) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }

    pub fn load(site: &Site) -> Result<Self> {
        Loader::new(site, None)?.load()
    }

    /// Says what Gremlin needs, when this folder has nothing in it that it knows.
    pub fn expect(root: &Path) -> Result<()> {
        if !root.join("dbt_project.yml").exists() {
            bail!(
                "There's no dbt_project.yml or gremlin.yml in {}, so there's no project here. To try Gremlin without one: gremlin example",
                root.display()
            );
        }
        Ok(())
    }

    pub fn name(root: &Path) -> Result<String> {
        Ok(read_project(root)?.1)
    }

    /// What profiles.yml says about the target.
    pub fn profile(site: &Site) -> Result<Profile> {
        Self::profile_with(site, &Settings::read(&site.root))
    }

    /// The same for whoever already knows what's in .env.
    pub fn profile_with(site: &Site, file: &Settings) -> Result<Profile> {
        let (yml, name) = read_project(&site.files)?;
        let profile = text(&yml["profile"]).unwrap_or(name);
        read_profile(&site.root, &profile, site.target.as_deref(), file, &mut Notices::default())
    }

    /// Where the database of a project on Postgres is, for this target.
    pub fn postgres(site: &Site, file: &Settings) -> Result<Address> {
        let (yml, name) = read_project(&site.files)?;
        let name = text(&yml["profile"]).unwrap_or(name);
        let Profile { target, engine, .. } = read_profile(&site.root, &name, site.target.as_deref(), file, &mut Notices::default())?;
        if engine != "postgres" {
            let engine = if engine.is_empty() { "nothing that Gremlin knows" } else { &engine };
            bail!("This project builds on Postgres, and '{target}' is on {engine}. A release can't go from one to the other.");
        }
        let output = find_profile(&site.root, &name)?.unwrap_or_default()["outputs"][&target].take();
        let get =
            |keys: &[&str]| filled_in(keys.iter().map(|key| &output[key]).find(|value| text(value).is_some()).unwrap_or(&Json::Null), file);
        let mut parts = Vec::new();
        for (key, names) in [
            ("host", &["host"][..]),
            ("port", &["port"]),
            ("user", &["user"]),
            ("password", &["password", "pass"]),
            ("dbname", &["dbname", "database"]),
            ("sslmode", &["sslmode"]),
            ("sslrootcert", &["sslrootcert"]),
            ("sslcert", &["sslcert"]),
            ("sslkey", &["sslkey"]),
        ] {
            let Some(value) = get(names)?.filter(|value| !value.is_empty()) else { continue };
            parts.push(format!("{key}='{}'", value.replace('\\', r"\\").replace('\'', r"\'")));
        }
        let address = Address::parse(&parts.join(" ")).with_context(|| format!("Can't use the output {target} in profiles.yml"))?;
        if address.setting("dbname").is_none() {
            bail!("profiles.yml: the output {target} doesn't say which database it is (dbname)");
        }
        Ok(address.acting_as(get(&["role"])?.as_deref()))
    }

    /// The settings that anything in profiles.yml takes this from. That can also be there for another project.
    pub fn asked_for(root: &Path, file: &Settings, keys: &[&str]) -> Result<BTreeSet<String>> {
        let all = profile_file(root).map(|path| read_yaml(&path)).transpose()?.unwrap_or_default();
        let values = every_output(&all).flat_map(|output| keys.iter().filter_map(|key| text(&output[key])).collect::<Vec<_>>());
        Ok(values.flat_map(|value| asked_by(&value, file)).collect())
    }

    /// The server and the database of every Postgres in this profiles.yml, for a program that gets the settings in `around`. What comes
    /// from a setting that nobody set is `unset`. None when nobody can tell.
    pub fn places(file: &Path, around: &Surroundings, settings: &Settings, unset: &'static str) -> Option<Vec<(String, String)>> {
        let all = read_yaml(file).ok()?;
        let mut places = Vec::new();
        for output in every_output(&all) {
            let get = |keys: &[&str]| {
                let value = keys.iter().find_map(|key| text(&output[key])).unwrap_or_default();
                render_for(&value, around, settings, unset).ok()
            };
            if get(&["type"])? == "postgres" {
                places.push((get(&["host"])?, get(&["dbname", "database"])?));
            }
        }
        Some(places)
    }

    /// The variables of a project on Postgres, as they're written there. dbt also takes them from a file of their own.
    pub fn vars(root: &Path) -> Result<String> {
        Ok(read_project(root)?.0["vars"].to_string() + &fs::read_to_string(root.join("vars.yml")).unwrap_or_default())
    }

    /// The folder for hand-written checks.
    pub fn tests(root: &Path) -> Result<String> {
        let folders = folders(&read_project(root)?.0, "test-paths", "tests");
        Ok(folders.first().map_or("tests".into(), |folder| folder.to_string_lossy().into_owned()))
    }

    /// Every output in profiles.yml, with where `place` says that it leads. `files` has the version of the project that this is about, and
    /// `file` what's in .env.
    pub fn outputs(root: &Path, files: &Path, file: &Settings, place: impl Fn(&Site) -> Result<String>) -> Result<Vec<Output>> {
        let (yml, name) = read_project(files)?;
        let profile = text(&yml["profile"]).unwrap_or(name);
        let Some(all) = find_profile(root, &profile)? else { return Ok(Vec::new()) };
        let usual = chosen(&all, None, file).map_or_else(|_| "default".into(), |(target, _)| target);
        let names = all["outputs"].as_object().into_iter().flatten().map(|(name, _)| name.clone());
        let outputs = names.map(|name| {
            let place = if name.trim().is_empty() {
                Err(anyhow::anyhow!("Give this target a name, so you can type it to confirm a release."))
            } else {
                place(&Site { root: root.into(), files: files.into(), target: Some(name.clone()), home: None })
            };
            let (file, problem) = match place {
                Ok(place) => (Some(place), None),
                Err(why) => (None, Some(format!("{why:#}"))),
            };
            Output { usual: name == usual, name, file, problem }
        });
        Ok(outputs.collect())
    }

    /// The same for a project on DuckDB, where every one of them is a file.
    pub fn databases(root: &Path) -> Result<Vec<Output>> {
        let file = Settings::read(root);
        Self::outputs(root, root, &file, |site| {
            let profile = Self::profile_with(site, &file)?;
            let path = profile.place()?;
            Ok(path.strip_prefix(root).unwrap_or(path).to_string_lossy().into_owned())
        })
    }

    /// Every file that dbt reads for this project, seen from its folder. Never the profile, because that
    /// can have passwords in it. Another file with the same name can say something about models.
    pub fn files(root: &Path) -> Result<Vec<PathBuf>> {
        let (yml, _) = read_project(root)?;
        let mut found = BTreeSet::new();
        for (key, default) in FOLDERS {
            for folder in folders(&yml, key, default) {
                stays_inside(key, &folder)?;
                let files = walk(&root.join(folder), &["sql", "yml", "yaml", "csv", "py", "md"])?;
                found.extend(files.iter().filter_map(|path| Some(path.strip_prefix(root).ok()?.to_path_buf())));
            }
        }
        let own = ["dbt_project.yml", "packages.yml", "dependencies.yml", "package-lock.yml", "selectors.yml"].map(PathBuf::from);
        found.extend(own.into_iter().filter(|name| root.join(name).is_file()));
        Ok(without_profile(root, found).into_iter().collect())
    }

    /// The folder for the packages of a project on Postgres, seen from the project. `file` has what's in .env.
    pub fn packages(root: &Path, file: &Settings) -> Result<PathBuf> {
        Ok(direct(&text(&with_places(root, file)?["packages-install-path"]).unwrap_or_else(|| "dbt_packages".into())))
    }

    /// Every file of a project on Postgres that dbt itself reads, seen from its folder. That's more than what Gremlin's own engine
    /// takes. Packages aren't in here.
    pub fn read_by_dbt(root: &Path, file: &Settings) -> Result<BTreeSet<PathBuf>> {
        Ok(without_profile(root, read_by_dbt(root, file, "")?))
    }

    /// The same for the packages that someone installed. git doesn't have those, so a version that's kept needs its own.
    pub fn read_in_packages(root: &Path, file: &Settings) -> Result<BTreeSet<PathBuf>> {
        let mut found = BTreeSet::new();
        for (package, whose) in installed(root, file)? {
            found.extend(read_by_dbt(&root.join(&package), file, &whose)?.into_iter().map(|file| package.join(file)));
        }
        Ok(without_profile(root, found))
    }

    /// The folders of a project on Postgres that an environment variable decides about, also in its packages. With what asks for them.
    pub fn folders(root: &Path, file: &Settings) -> Result<BTreeSet<(String, String)>> {
        let mut all = BTreeSet::new();
        let own = (PathBuf::new(), String::new());
        for (package, whose) in installed(root, file)?.into_iter().chain([own]) {
            let folder = root.join(&package);
            places(&folder, file, &whose)?;
            let (written, filled) = (read_project(&folder)?.0, with_places(&folder, file)?);
            for (key, value) in filled.as_object().into_iter().flatten().filter(|(key, value)| written[key.as_str()] != **value) {
                let values = if let Json::Array(values) = value { values.clone() } else { vec![value.clone()] };
                let seen = values.iter().filter_map(text).map(|value| package.join(direct(&value)).display().to_string());
                all.extend(seen.map(|folder| (format!("{key}{whose}"), folder)));
            }
        }
        Ok(all)
    }

    /// The same project, but with a part of it built in another database. The rest still comes from the usual one.
    pub fn load_aside(site: &Site, swap: Swap) -> Result<Self> {
        Loader::new(site, Some(swap))?.load()
    }

    /// The same, for a raw table that's swapped for a copy that can be broken, and everything after it.
    pub fn load_trial(site: &Site, swap: Swap) -> Result<Self> {
        let mut project = Self::load_aside(site, swap)?;
        // A trial starts from nothing every time, so there's no history to protect.
        for node in &mut project.nodes {
            node.config.remove("full_refresh");
        }
        Ok(project)
    }

    /// The indices of everything that uses this node, directly or not.
    pub fn after(&self, id: &str) -> Vec<usize> {
        let mut found = HashSet::from([id]);
        let mut after = Vec::new();
        // Parents always come first, so one pass finds them all.
        for (i, node) in self.nodes.iter().enumerate() {
            if node.parents.iter().any(|p| found.contains(p.as_str())) {
                found.insert(&node.id);
                after.push(i);
            }
        }
        after
    }

    /// Everything that these nodes are made from and that isn't one of them.
    pub fn before(&self, nodes: &[usize]) -> Vec<usize> {
        let mut found: HashSet<&str> = nodes.iter().flat_map(|i| self.nodes[*i].parents.iter().map(String::as_str)).collect();
        for node in self.nodes.iter().rev().filter(|n| !n.parents.is_empty()) {
            if found.contains(node.id.as_str()) {
                found.extend(node.parents.iter().map(String::as_str));
            }
        }
        (0..self.nodes.len()).filter(|i| found.contains(self.nodes[*i].id.as_str()) && !nodes.contains(i)).collect()
    }
}

/// What's somewhere else than the rest of the project, by node id.
pub struct Swap {
    /// The database that it's in.
    pub to: &'static str,
    /// The raw table that's swapped for a copy, if there is one.
    pub target: Option<String>,
    pub built: HashSet<String>,
}

/// What Gremlin noticed but can't use yet.
#[derive(Default)]
struct Notices {
    all: BTreeSet<String>,
    obstacles: BTreeSet<String>,
}

impl Notices {
    /// Something without a place in the database.
    fn mention(&mut self, text: impl Into<String>) {
        self.all.insert(text.into());
    }

    /// Something that dbt would do in the database, or would check. Without it, production wouldn't be
    /// what dbt makes of it.
    fn lack(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.obstacles.insert(text.clone());
        self.mention(text);
    }
}

struct Loader {
    /// The folder with dbt_project.yml.
    root: PathBuf,
    /// The database that the tables go to.
    home: String,
    name: String,
    yml: Json,
    profile: Profile,
    jinja: Jinja,
    notices: Notices,
    /// Why a setting couldn't be read, until someone picks it up with `take_trouble`.
    trouble: Option<String>,
    swap: Option<Swap>,
}

impl Loader {
    fn new(site: &Site, swap: Option<Swap>) -> Result<Self> {
        let (yml, name) = read_project(&site.files)?;
        let mut notices = Notices::default();
        let profile_name = text(&yml["profile"]).unwrap_or_else(|| name.clone());
        let profile = read_profile(&site.root, &profile_name, site.target.as_deref(), &Settings::read(&site.root), &mut notices)?;
        let home = match site.home {
            Some(home) => home.to_string(),
            None => profile.place().map(|_| profile.main.clone().unwrap_or_default())?,
        };
        let vars = project_vars(&yml["vars"], &name);
        let target = Target::new(&profile, &home);
        let jinja = Jinja::new(&name, &target, vars);
        Ok(Self { root: site.files.clone(), home, name, yml, profile, jinja, notices, trouble: None, swap })
    }

    fn load(mut self) -> Result<Project> {
        let macros = self.files("macro-paths", "macros", "sql")?;
        let mut macro_files = Vec::new();
        for path in macros.iter().chain(&self.generic_check_files()?) {
            macro_files.push((self.relative(path), read(path)?));
        }
        for (path, why) in self.jinja.add_macros(macro_files) {
            self.notices.lack(format!("{path} was skipped. {why}"));
        }
        self.look_for_the_rest()?;

        let mut props = Props::default();
        for path in self.yaml_files()? {
            let yml = read_yaml(&path)?;
            props.add(yml, &self.relative(&path), &mut self.notices);
        }

        // To dbt, target.database is the real one, and that's where raw data is.
        let real = self.profile.main.clone().unwrap_or_else(|| "memory".into());
        self.jinja.set_database(&real);
        let mut nodes = self.sources(&props)?;
        self.jinja.set_database(&self.home);
        nodes.extend(self.seeds(&props)?);
        nodes.extend(self.models(&props)?);
        self.look_for_strays(&props)?;
        nodes.extend(self.exposures(&props));
        self.link(&mut nodes)?;
        let mut nodes = sort(nodes)?;
        self.compile(&mut nodes);
        self.checks(&mut nodes, &props)?;
        for node in &mut nodes {
            node.fingerprint = fingerprint(node);
            node.revision = hash(&[&node.fingerprint, &node.raw]);
            node.lasts = node.kind == Kind::Incremental && from_scratch(node, true) && !from_scratch(node, false);
        }
        let tests = self.folders("test-paths", "tests").first().map_or("tests".into(), |folder| self.relative(folder));
        let Notices { all, obstacles } = self.notices;
        Ok(Project {
            dbt: None,
            name: self.name,
            target: self.profile.target.clone(),
            way: Way::Dbt,
            nodes,
            notices: all.into_iter().collect(),
            obstacles: obstacles.into_iter().collect(),
            tests,
            profile: self.profile,
        })
    }

    /// Whole parts of dbt that Gremlin doesn't have yet.
    fn look_for_the_rest(&mut self) -> Result<()> {
        if self.root.join("packages.yml").exists() || self.root.join("dependencies.yml").exists() {
            self.notices.lack("dbt packages aren't loaded yet. Models that use one show an error.");
        }
        if !self.files("snapshot-paths", "snapshots", "sql")?.is_empty() {
            self.notices.lack(skipped("Snapshots"));
        }
        if ["sql", "py"].iter().any(|kind| self.files("function-paths", "functions", kind).is_ok_and(|found| !found.is_empty())) {
            self.notices.lack(skipped("Functions"));
        }
        for hook in ["on-run-start", "on-run-end"] {
            if is_set(&self.yml[hook]) {
                self.notices.lack(format!("{hook} is ignored."));
            }
        }
        for name in ["generate_database_name", "generate_alias_name"] {
            if self.jinja.has_macro(name) {
                self.notices.lack(format!("The macro {name} is ignored."));
            }
        }
        Ok(())
    }

    /// What a file says about a model or seed that isn't there. After a typing mistake in a name, its
    /// checks would never run.
    fn look_for_strays(&mut self, props: &Props) -> Result<()> {
        let mut known = HashSet::new();
        for (key, default, kind) in [("model-paths", "models", "sql"), ("model-paths", "models", "py"), ("seed-paths", "seeds", "csv")] {
            known.extend(self.files(key, default, kind)?.iter().map(|path| stem(path)));
        }
        for (name, prop) in &props.named {
            // Every version has a file of its own, and that has another name.
            if is_set(&prop["versions"]) {
                self.notices.lack("Versions of models aren't supported yet.");
            } else if !known.contains(name) {
                let file = props.files.get(name).map_or("A file", String::as_str);
                self.notices.mention(format!("{file} describes '{name}', but there is no model or seed with that name."));
            }
        }
        Ok(())
    }

    fn relative(&self, path: &Path) -> String {
        path.strip_prefix(&self.root).unwrap_or(path).to_string_lossy().replace('\\', "/")
    }

    fn folders(&self, key: &str, default: &str) -> Vec<PathBuf> {
        folders(&self.yml, key, default).iter().map(|folder| self.root.join(folder)).collect()
    }

    fn files(&self, key: &str, default: &str, extension: &str) -> Result<Vec<PathBuf>> {
        let mut found = Vec::new();
        for folder in self.folders(key, default) {
            found.extend(walk(&folder, &[extension])?);
        }
        Ok(found)
    }

    fn yaml_files(&self) -> Result<Vec<PathBuf>> {
        let mut found = BTreeSet::new();
        for (key, default) in FOLDERS {
            for folder in self.folders(key, default) {
                found.extend(walk(&folder, &["yml", "yaml"])?);
            }
        }
        Ok(found.into_iter().collect())
    }

    fn generic_check_files(&self) -> Result<Vec<PathBuf>> {
        let mut found = Vec::new();
        for folder in self.folders("test-paths", "tests") {
            found.extend(walk(&folder.join("generic"), &["sql"])?);
        }
        Ok(found)
    }

    /// Settings from dbt_project.yml, from the general to the specific folder.
    fn folder_config(&mut self, section: &str, folders: &[PathBuf], path: &Path) -> Map<String, Json> {
        let mut config = Map::new();
        let mut level = self.yml[section].clone();
        collect_config(&level, &mut config);
        let steps = std::iter::once(self.name.clone()).chain(inside(path, folders));
        for step in steps {
            level = level[&step].clone();
            if level.is_null() {
                break;
            }
            collect_config(&level, &mut config);
            for key in ["column_types", "persist_docs", "contract"].iter().filter(|key| level[**key].is_object()) {
                self.notices.mention(format!("dbt ignores {key} in dbt_project.yml, because it has no plus sign in front of it: +{key}."));
            }
        }
        self.render_config(&mut config);
        config
    }

    /// Settings in .yml files may contain Jinja. As in dbt, "{{ 1 == 1 }}" is then a real true.
    fn render_config(&mut self, config: &mut Map<String, Json>) {
        for (key, value) in config.iter_mut() {
            let Some(raw) = value.as_str().filter(|s| s.contains("{{") || s.contains("{%")) else { continue };
            // Hooks are SQL for later, so dbt doesn't read them here either.
            if key.ends_with("hook") {
                continue;
            }
            match self.jinja.text(raw) {
                Ok(rendered) => {
                    *value = match rendered.as_str() {
                        "true" | "True" => true.into(),
                        "false" | "False" => false.into(),
                        // Only when nothing is lost: "007" stays as it is.
                        text => text.parse::<i64>().ok().filter(|n| n.to_string() == text).map_or_else(|| text.into(), Json::from),
                    }
                }
                // Going on with the raw text could switch off a setting that protects data.
                Err(why) => drop(self.trouble.get_or_insert(format!("The setting '{key}' can't be read. {why}"))),
            }
        }
    }

    fn take_trouble(&mut self) -> Option<String> {
        self.trouble.take()
    }

    fn merge_props(&mut self, config: &mut Map<String, Json>, prop: Option<&Json>) {
        let mut own = prop.and_then(|p| p["config"].as_object()).cloned().unwrap_or_default();
        self.render_config(&mut own);
        for (key, value) in &own {
            put_config(config, key, value);
        }
    }

    fn sources(&mut self, props: &Props) -> Result<Vec<Node>> {
        let mut nodes = Vec::new();
        for (source, file) in &props.sources {
            let Some(group) = text(&source["name"]) else { continue };
            for table in source["tables"].as_array().into_iter().flatten() {
                let Some(name) = text(&table["name"]) else { continue };
                let mut switch = Map::new();
                if let Some(enabled) = setting(table, "enabled").or(setting(source, "enabled")) {
                    switch.insert("enabled".into(), enabled.clone());
                }
                self.render_config(&mut switch);
                let mut unreadable = self.take_trouble().or_else(|| mistyped(&switch));
                if switch.get("enabled") == Some(&Json::Bool(false)) {
                    continue;
                }
                let mut render = |v: Option<String>| {
                    v.map(|raw| {
                        self.jinja.text(&raw).unwrap_or_else(|why| {
                            unreadable.get_or_insert(why);
                            raw
                        })
                    })
                };
                let schema = render(text(&source["schema"])).unwrap_or_else(|| group.clone());
                let identifier = render(text(&table["identifier"])).unwrap_or_else(|| name.clone());
                let location = [table, source].into_iter().find_map(|level| {
                    let meta = setting(level, "meta")?;
                    text(&meta["external_location"])
                });
                let mut error = None;
                let relation = if let Some(location) = render(location) {
                    let place = location.replace("{name}", &name).replace("{identifier}", &identifier).replace("{schema}", &schema);
                    let quoted = place.contains('(') || place.starts_with('\'');
                    Relation { database: String::new(), schema, name: identifier, sql: if quoted { place } else { quote_text(&place) } }
                } else {
                    let database = render(text(&source["database"])).or_else(|| self.profile.main.clone());
                    let known = |name: &String| self.profile.databases.iter().any(|(alias, _)| alias.eq_ignore_ascii_case(name));
                    if !database.as_ref().is_some_and(known) {
                        error = Some(match (self.profile.engine.as_str(), &database) {
                            ("", _) => "No dbt profile was found, so Gremlin doesn't know where this table lives.".into(),
                            ("duckdb", Some(name)) => format!("profiles.yml has no database called '{name}'"),
                            ("duckdb", None) => {
                                "The database in profiles.yml is in memory, so it holds no tables. Set 'database' on this source.".into()
                            }
                            (other, _) => format!("This table lives in {other}. Gremlin can only read DuckDB databases and files so far."),
                        });
                    }
                    Relation::table(&database.unwrap_or_default(), &schema, &identifier)
                };
                let relation = self.broken_copy(&format!("source.{group}.{name}"), &relation.name).unwrap_or(relation);
                self.jinja.add_source(&group, &name, relation.clone());
                nodes.push(Node {
                    description: text(&table["description"]).or(text(&source["description"])).unwrap_or_default(),
                    file: Some(file.clone()),
                    listed: Some(file.clone()),
                    columns: columns(table),
                    error: unreadable.or(error),
                    relation: Some(relation),
                    ..blank(format!("source.{group}.{name}"), format!("{group}.{name}"), Kind::Source)
                });
            }
        }
        Ok(nodes)
    }

    fn seeds(&mut self, props: &Props) -> Result<Vec<Node>> {
        let folders = self.folders("seed-paths", "seeds");
        let mut nodes = Vec::new();
        for path in self.files("seed-paths", "seeds", "csv")? {
            let name = stem(&path);
            let mut config = self.folder_config("seeds", &folders, &path);
            let prop = props.named.get(&name);
            self.merge_props(&mut config, prop);
            let trouble = self.take_trouble().or_else(|| mistyped(&config));
            if config.get("enabled") == Some(&Json::Bool(false)) {
                continue;
            }
            self.look_for_ignored(&config);
            let relation = self.place(&name, "seed", &path, &folders, &config);
            let mut node = blank(format!("seed.{name}"), name, Kind::Seed);
            node.listed = props.files.get(&node.name).cloned();
            node.error = trouble.or(relation.as_ref().err().cloned());
            node.relation = relation.ok();
            node.describe(prop);
            node.tags = tags(&config);
            node.file = Some(self.relative(&path));
            // The rows stay on disk, but editing the file must mark the seed as changed.
            node.raw = imprint(&path)?;
            node.path = path;
            node.config = config;
            nodes.push(node);
        }
        Ok(nodes)
    }

    fn models(&mut self, props: &Props) -> Result<Vec<Node>> {
        let folders = self.folders("model-paths", "models");
        let python = self.files("model-paths", "models", "py")?.len();
        if python > 0 {
            self.notices.lack(format!("{python} Python model(s) were skipped. Gremlin only runs SQL models so far."));
        }
        let mut nodes = Vec::new();
        for path in self.files("model-paths", "models", "sql")? {
            let name = stem(&path);
            let raw = read(&path)?;
            let (seen, mut error) = self.jinja.scan(&raw);
            let mut config = self.folder_config("models", &folders, &path);
            let prop = props.named.get(&name);
            self.merge_props(&mut config, prop);
            if let Some(why) = self.take_trouble() {
                error.get_or_insert(why);
            }
            let mut all_tags = tags(&config);
            all_tags.extend(tags(&seen.config));
            config.extend(seen.config.clone());
            if !all_tags.is_empty() {
                config.insert("tags".into(), all_tags.clone().into());
            }
            if let Some(why) = mistyped(&config) {
                error.get_or_insert(why);
            }
            if config.get("enabled") == Some(&Json::Bool(false)) {
                continue;
            }
            let kind = match config.get("materialized").and_then(Json::as_str).unwrap_or("view") {
                "view" => Kind::View,
                "table" => Kind::Table,
                "incremental" => Kind::Incremental,
                "ephemeral" => Kind::Ephemeral,
                other => {
                    error.get_or_insert(format!("Gremlin can't build '{other}' models yet"));
                    Kind::Table
                }
            };
            if kind == Kind::Incremental
                && let Some(why) = unsupported_incremental(&config)
            {
                error.get_or_insert(why);
            }
            self.look_for_ignored(&config);
            let relation = self.place(&name, "model", &path, &folders, &config);
            if let Err(why) = &relation {
                error.get_or_insert(why.clone());
            }
            let mut node = blank(format!("model.{name}"), name, kind);
            node.listed = props.files.get(&node.name).cloned();
            node.describe(prop);
            node.parents = parent_names(&seen);
            node.relation = relation.ok();
            node.error = error;
            node.tags = all_tags;
            node.file = Some(self.relative(&path));
            node.raw = raw;
            node.path = path;
            node.config = config;
            nodes.push(node);
        }
        Ok(nodes)
    }

    fn exposures(&mut self, props: &Props) -> Vec<Node> {
        let mut nodes = Vec::new();
        for (exposure, file) in &props.exposures {
            let Some(name) = text(&exposure["name"]) else { continue };
            let mut parents = Vec::new();
            for wanted in exposure["depends_on"].as_array().into_iter().flatten().filter_map(text) {
                parents.extend(parent_names(&self.jinja.scan(&format!("{{{{ {wanted} }}}}")).0));
            }
            nodes.push(Node {
                description: text(&exposure["description"]).unwrap_or_default(),
                file: Some(file.clone()),
                parents,
                ..blank(format!("exposure.{name}"), text(&exposure["label"]).unwrap_or(name), Kind::Exposure)
            });
        }
        nodes
    }

    /// Settings that Gremlin does nothing with, because they don't change which rows come out. They do
    /// change what production looks like.
    fn look_for_ignored(&mut self, config: &Map<String, Json>) {
        let get = |key: &str| config.get(key).unwrap_or(&Json::Null);
        if ["pre_hook", "post_hook", "pre-hook", "post-hook"].iter().any(|key| is_set(get(key))) {
            self.notices.lack("Hooks (pre_hook and post_hook) are ignored.");
        }
        if get("contract")["enforced"] == true {
            self.notices.lack("Contracts aren't enforced.");
        }
        if ["relation", "columns"].iter().any(|key| get("persist_docs")[key] == true) {
            self.notices.lack("persist_docs is ignored.");
        }
        for key in ["indexes", "sql_header", "table_properties", "partitioned_by", "partition_by", "sorted_by", "sort_by"] {
            if is_set(get(key)) {
                self.notices.lack(format!("The setting {key} is ignored."));
            }
        }
        let elsewhere =
            text(get("database")).filter(|name| !self.profile.main.as_ref().is_some_and(|main| main.eq_ignore_ascii_case(name)));
        if elsewhere.is_some_and(|name| !name.eq_ignore_ascii_case(&self.home)) {
            self.notices.lack("Some models belong in another database than the rest. Gremlin builds them all in one.");
        }
    }

    /// Where a model or seed goes, honouring a project's own generate_schema_name macro.
    fn place(&mut self, name: &str, kind: &str, path: &Path, folders: &[PathBuf], config: &Map<String, Json>) -> Result<Relation, String> {
        let custom = config.get("schema").and_then(text);
        let alias = config.get("alias").and_then(text).unwrap_or_else(|| name.to_string());
        let schema = if self.jinja.has_macro("generate_schema_name") {
            let node = serde_json::json!({
                "name": name,
                "alias": alias,
                "resource_type": kind,
                "package_name": self.name,
                "original_file_path": self.relative(path),
                "path": path.strip_prefix(folders.iter().find(|f| path.starts_with(f)).unwrap_or(&self.root)).unwrap_or(path).to_string_lossy(),
                "fqn": std::iter::once(self.name.clone()).chain(inside(path, folders)).collect::<Vec<_>>(),
                "tags": tags(config),
                "config": config,
            });
            let custom = custom.map_or(Json::Null, Json::String);
            self.jinja
                .text(&format!("{{{{ generate_schema_name({}, {}) }}}}", jinja_literal(&custom), jinja_literal(&node)))?
                .trim()
                .to_string()
        } else {
            match custom {
                Some(custom) => format!("{}_{}", self.profile.schema, custom.trim()),
                None => self.profile.schema.clone(),
            }
        };
        let reserved = [Some(NOTEBOOK), (self.home != WORKSHOP).then_some(JOURNAL)];
        if let Some(own) = reserved.into_iter().flatten().find(|own| schema.eq_ignore_ascii_case(own)) {
            return Err(format!("The schema '{own}' is where Gremlin keeps its own notes. Pick another one."));
        }
        let id = format!("{kind}.{name}");
        if let Some(copy) = self.broken_copy(&id, &alias) {
            return Ok(copy);
        }
        let aside = self.swap.as_ref().filter(|swap| swap.built.contains(&id));
        Ok(Relation::table(aside.map_or(&self.home, |swap| swap.to), &schema, &alias))
    }

    /// Where the gremlin puts its broken version of a raw table, if this is the one it's after.
    fn broken_copy(&self, id: &str, name: &str) -> Option<Relation> {
        // No model can be built in this schema, so nothing else is called the same.
        let swap = self.swap.as_ref().filter(|swap| swap.target.as_deref() == Some(id))?;
        Some(Relation::table(swap.to, NOTEBOOK, name))
    }

    /// Turns the names that files mention into node ids.
    fn link(&mut self, nodes: &mut [Node]) -> Result<()> {
        let mut ids = HashMap::new();
        let mut places = HashMap::new();
        for node in nodes.iter() {
            let key = if node.kind == Kind::Source { node.id.clone() } else { node.name.clone() };
            if node.kind == Kind::Exposure {
                continue;
            }
            if ids.insert(key, node.id.clone()).is_some() {
                bail!("Two models or seeds are called '{}'. Names must be unique in a dbt project.", node.name);
            }
            if let (Some(relation), false) = (&node.relation, matches!(node.kind, Kind::Source | Kind::Ephemeral))
                && let Some(other) = places.insert(relation.sql.to_ascii_lowercase(), node.name.clone())
            {
                bail!("'{other}' and '{}' would both be written to {}.", node.name, relation.sql);
            }
        }
        for node in nodes.iter_mut() {
            let mut linked = Vec::new();
            for wanted in &node.parents {
                match ids.get(wanted) {
                    Some(id) if *id == node.id => {
                        node.error.get_or_insert(format!("'{}' refers to itself", node.name));
                    }
                    Some(id) if !linked.contains(id) => linked.push(id.clone()),
                    Some(_) => {}
                    None => {
                        let shown = wanted.strip_prefix("source.").unwrap_or(wanted);
                        node.error.get_or_insert(format!("'{shown}' isn't in this project, or it's disabled"));
                    }
                }
            }
            node.parents = linked;
        }
        Ok(())
    }

    fn compile(&mut self, nodes: &mut [Node]) {
        let names: HashSet<String> = nodes.iter().map(|n| n.name.clone()).collect();
        for node in nodes {
            let Some(relation) = node.relation.clone() else { continue };
            if matches!(node.kind, Kind::Source | Kind::Exposure) {
                continue;
            }
            if node.kind == Kind::Seed {
                self.jinja.add_ref(&node.name, relation);
                continue;
            }
            let mut compile = |incremental| {
                let sql = self.jinja.compile(&node.raw, &relation, node.config.clone(), incremental);
                // First, because a model that nothing waits for may not even be known yet.
                if let Some(name) = unannounced(&self.jinja.seen(), &node.parents).filter(|name| names.contains(name)) {
                    return Err(announce(&name));
                }
                let sql = sql?;
                if sql.len() > MAX_SQL {
                    return Err("With every ephemeral model pasted in, this SQL is too long to run".into());
                }
                Ok(sql)
            };
            let first = compile(false);
            let next = (node.kind == Kind::Incremental).then(|| compile(true));
            node.compiled_next = next;
            match first {
                Ok(sql) => node.compiled = sql,
                Err(why) => {
                    node.error.get_or_insert(why);
                }
            }
            let used_as = if node.kind == Kind::Ephemeral {
                // The newline keeps a trailing "-- comment" from swallowing the bracket.
                Relation { sql: format!("(\n{}\n)", node.compiled), ..relation }
            } else {
                relation
            };
            self.jinja.add_ref(&node.name, used_as);
        }
    }

    fn checks(&mut self, nodes: &mut [Node], props: &Props) -> Result<()> {
        let order: HashMap<String, usize> = nodes.iter().enumerate().map(|(i, n)| (n.id.clone(), i)).collect();
        let by_name: HashMap<String, String> = nodes
            .iter()
            .filter(|n| n.kind != Kind::Exposure)
            .map(|n| (if n.kind == Kind::Source { n.id.clone() } else { n.name.clone() }, n.id.clone()))
            .collect();
        let resolve = |seen: &Seen| -> Vec<String> { parent_names(seen).iter().filter_map(|name| by_name.get(name).cloned()).collect() };
        let mut used = HashSet::new();

        for node in nodes.iter_mut().filter(|n| n.kind != Kind::Exposure) {
            let prop = match node.kind {
                Kind::Source => props.source_table(&node.id),
                _ => props.named.get(&node.name).cloned().zip(props.files.get(&node.name).cloned()),
            };
            let Some((prop, file)) = prop else { continue };
            let file = self.root.join(file);
            let mut wanted: Vec<(Option<String>, Json)> = check_list(&prop).map(|c| (None, c)).collect();
            for column in prop["columns"].as_array().into_iter().flatten() {
                let name = text(&column["name"]).unwrap_or_default();
                let quoted = column["quote"].as_bool().unwrap_or(false);
                let shown = if quoted { quote_ident(&name) } else { name };
                wanted.extend(check_list(column).map(|c| (Some(shown.clone()), c)));
            }
            for (column, spec) in wanted {
                let Some(mut check) = self.generic_check(node, &file, column, &spec, &resolve) else { continue };
                let base = check.id.clone();
                let mut n = 2;
                while !used.insert(check.id.clone()) {
                    check.id = format!("{base}_{n}");
                    n += 1;
                }
                node.checks.push(check);
            }
        }

        // Hand-written checks: any row they return is a failure.
        for folder in self.folders("test-paths", "tests") {
            for path in walk(&folder, &["sql"])? {
                if path.starts_with(folder.join("generic")) {
                    continue;
                }
                let (raw, name) = (read(&path)?, stem(&path));
                let (seen, _) = self.jinja.scan(&raw);
                let mut config = self.check_defaults(&path);
                config.extend(seen.config.clone());
                let trouble = self.take_trouble().or_else(|| mistyped(&config));
                if config.get("enabled") == Some(&Json::Bool(false)) {
                    continue;
                }
                self.look_for_ignored_in_check(&config);
                let needs = resolve(&seen);
                let this = Relation::table(&self.home, &self.profile.schema, &name);
                let blocking = !is_warning(config.get("severity"));
                let sql = trouble.map_or_else(|| self.jinja.compile(&raw, &this, config, false), Err);
                let seen_late = self.jinja.seen();
                let late = resolve(&seen_late);
                let sql = sql.and_then(|sql| unannounced(&seen_late, &needs).map_or(Ok(sql), |name| Err(announce(&name))));
                let mut id = format!("test.{name}");
                while !used.insert(id.clone()) {
                    id.push('_');
                }
                // One that only shows at run time what it reads can't run, and that has to be seen somewhere.
                let read = if needs.is_empty() { &late } else { &needs };
                let Some(owner) = read.iter().filter_map(|id| order.get(id)).max() else {
                    self.notices.lack(format!("{} doesn't read any model, so it isn't run.", self.relative(&path)));
                    continue;
                };
                let file = Some(self.relative(&path));
                nodes[*owner].checks.push(Check { id, name, column: None, blocking, needs, sql, dbt: None, rule: None, file });
            }
        }
        Ok(())
    }

    /// Settings for checks from dbt_project.yml, by folder and by name. A check in a .yml file belongs to
    /// the folder of that file.
    fn check_defaults(&mut self, path: &Path) -> Map<String, Json> {
        let mut folders = self.folders("test-paths", "tests");
        folders.extend(self.folders("model-paths", "models"));
        folders.extend(self.folders("seed-paths", "seeds"));
        let mut config = self.folder_config("tests", &folders, path);
        config.extend(self.folder_config("data_tests", &folders, path));
        config
    }

    fn look_for_ignored_in_check(&mut self, config: &Map<String, Json>) {
        if ["error_if", "warn_if", "fail_calc"].iter().any(|key| config.contains_key(*key)) {
            self.notices.lack("error_if, warn_if and fail_calc are ignored. Any failing row fails the check.");
        }
        if config.get("store_failures") == Some(&Json::Bool(true)) || config.get("store_failures_as").is_some_and(|how| how != "ephemeral")
        {
            self.notices.lack("store_failures is ignored. You can look at the failing rows, but they aren't kept in a table.");
        }
    }

    fn generic_check(
        &mut self,
        node: &Node,
        file: &Path,
        column: Option<String>,
        spec: &Json,
        resolve: &impl Fn(&Seen) -> Vec<String>,
    ) -> Option<Check> {
        // Either "unique" or {accepted_values: {values: [...]}}, optionally with "arguments".
        let (test, args) = match spec {
            Json::String(name) => (name.clone(), Map::new()),
            Json::Object(map) if map.len() == 1 => {
                let (name, args) = map.iter().next()?;
                (name.clone(), args.as_object().cloned().unwrap_or_default())
            }
            Json::Object(map) => {
                let mut map = map.clone();
                (map.remove("test_name").as_ref().and_then(text)?, map)
            }
            _ => return None,
        };
        let mut args = args;
        if let Some(Json::Object(inner)) = args.remove("arguments") {
            args.extend(inner);
        }
        let mut own = args.remove("config").and_then(|c| c.as_object().cloned()).unwrap_or_default();
        for key in ["severity", "where", "enabled", "error_if", "warn_if", "fail_calc", "limit", "tags", "store_failures"] {
            if let Some(value) = args.remove(key) {
                own.insert(key.into(), value);
            }
        }
        self.render_config(&mut own);
        let custom_name = args.remove("name").as_ref().and_then(text);
        args.remove("description");
        let full_name = custom_name.clone().unwrap_or_else(|| dbt_name(&test, node, column.as_ref(), &args));
        let mut config = self.check_defaults(&file.with_file_name(format!("{}.yml", full_name.replace('/', "_"))));
        config.extend(own);
        let mut trouble = self.take_trouble().or_else(|| mistyped(&config));
        if config.get("enabled") == Some(&Json::Bool(false)) {
            return None;
        }
        self.look_for_ignored_in_check(&config);

        let model = match node.kind {
            Kind::Ephemeral => format!("(\n{}\n)", node.compiled),
            _ => node.relation.as_ref().map(|r| r.sql.clone()).unwrap_or_default(),
        };
        let short = node.name.replace('.', "_");
        let suffix = column.as_ref().map(|c| format!("_{}", c.trim_matches('"'))).unwrap_or_default();
        let id = format!("test.{}_{short}{suffix}", test.replace('.', "_"));

        let (mut needs, mut call, mut to) = (vec![node.id.clone()], String::from("model=gremlin_model"), None);
        if let Some(column) = &column {
            call += &format!(", column_name={}", jinja_literal(&Json::String(column.clone())));
        }
        for (key, value) in &args {
            match argument(value) {
                Some(value) => {
                    let read = resolve(&self.jinja.scan(&format!("{{{{ {value} }}}}")).0);
                    if key == "to" {
                        to = read.first().cloned();
                    }
                    needs.extend(read);
                    call += &format!(", {key}={value}");
                }
                None => trouble = trouble.or(Some(format!("{key} has Jinja in the middle of a text, and that isn't {NOT_YET}."))),
            }
        }

        let macro_name = format!("test_{test}");
        let rule = || match test.as_str() {
            "not_null" => Some(Rule::NotNull),
            "unique" => Some(Rule::Unique),
            "accepted_values" => Some(Rule::Known(args.get("values")?.as_array()?.iter().filter_map(text).collect())),
            "relationships" => Some(Rule::Match { node: to?, field: args.get("field").and_then(text)? }),
            _ => None,
        };
        let rule = if column.is_some() && self.jinja.is_builtin(&macro_name) { rule() } else { None };
        let sql = if let Some(why) = trouble {
            Err(why)
        } else if let Some((package, _)) = test.split_once('.') {
            Err(format!("This check comes from the package {package}, and packages aren't {NOT_YET}."))
        } else if !self.jinja.has_macro(&macro_name) {
            Err(format!("There is no check called '{test}'"))
        } else {
            let model = match config.get("where").and_then(text) {
                Some(filter) => format!("(select * from {model} where {filter}) as dbt_subquery"),
                None => model,
            };
            let source = format!("{{% set gremlin_model = {} %}}{{{{ {macro_name}({call}) }}}}", jinja_literal(&Json::String(model)));
            let this = node.relation.clone().unwrap_or_else(|| Relation::table("", "", ""));
            // The check's own macro can read other models too.
            needs.extend(resolve(&self.jinja.scan(&source).0));
            let sql = self.jinja.compile(&source, &this, Map::new(), false);
            sql.and_then(|sql| unannounced(&self.jinja.seen(), &needs).map_or(Ok(sql), |name| Err(announce(&name))))
        };
        let mut once = HashSet::new();
        needs.retain(|id| once.insert(id.clone()));
        Some(Check {
            id,
            name: custom_name.unwrap_or(test),
            column: column.map(|c| unquoted(&c).to_string()),
            blocking: !is_warning(config.get("severity")),
            needs,
            sql,
            dbt: None,
            rule,
            file: None,
        })
    }
}

/// Everything the project's .yml files say about its models.
#[derive(Default)]
struct Props {
    named: HashMap<String, Json>,
    /// The .yml file that each of those is in.
    files: HashMap<String, String>,
    sources: Vec<(Json, String)>,
    exposures: Vec<(Json, String)>,
}

impl Props {
    fn add(&mut self, yml: Json, file: &str, notices: &mut Notices) {
        let list = |key: &str| yml[key].as_array().cloned().unwrap_or_default();
        for item in list("models").into_iter().chain(list("seeds")) {
            if let Some(name) = text(&item["name"]) {
                self.files.insert(name.clone(), file.to_string());
                self.named.insert(name, item);
            }
        }
        self.sources.extend(list("sources").into_iter().map(|s| (s, file.to_string())));
        self.exposures.extend(list("exposures").into_iter().map(|s| (s, file.to_string())));
        for (key, label) in [("snapshots", "Snapshots"), ("functions", "Functions"), ("unit_tests", "Unit tests")] {
            if yml[key].is_array() {
                notices.lack(skipped(label));
            }
        }
        for (key, label) in [("semantic_models", "Semantic models"), ("metrics", "Metrics")] {
            if yml[key].is_array() {
                notices.mention(skipped(label));
            }
        }
    }

    fn source_table(&self, id: &str) -> Option<(Json, String)> {
        self.sources.iter().find_map(|(source, file)| {
            let group = text(&source["name"])?;
            let tables = source["tables"].as_array()?;
            let table = tables.iter().find(|t| text(&t["name"]).is_some_and(|n| id == format!("source.{group}.{n}")))?;
            Some((table.clone(), file.clone()))
        })
    }
}

impl Node {
    fn describe(&mut self, prop: Option<&Json>) {
        if let Some(prop) = prop {
            self.description = text(&prop["description"]).unwrap_or_default();
            self.columns = columns(prop);
        }
    }
}

pub fn blank(id: String, name: String, kind: Kind) -> Node {
    Node {
        id,
        name,
        kind,
        file: None,
        listed: None,
        description: String::new(),
        tags: Vec::new(),
        parents: Vec::new(),
        checks: Vec::new(),
        columns: BTreeMap::new(),
        error: None,
        relation: None,
        raw: String::new(),
        compiled: String::new(),
        compiled_next: None,
        config: Map::new(),
        path: PathBuf::new(),
        fingerprint: String::new(),
        revision: String::new(),
        group: None,
        counts: Vec::new(),
        makers: Vec::new(),
        breakable: matches!(kind, Kind::Source | Kind::Seed),
        lasts: false,
    }
}

fn parent_names(seen: &Seen) -> Vec<String> {
    let sources = seen.sources.iter().map(|(group, table)| format!("source.{group}.{table}"));
    seen.refs.iter().cloned().chain(sources).collect()
}

/// Parents first. A circle is an error, as in dbt.
fn sort(nodes: Vec<Node>) -> Result<Vec<Node>> {
    let mut waiting: BTreeMap<String, Node> = nodes.into_iter().map(|n| (n.id.clone(), n)).collect();
    let (mut done, mut sorted) = (HashSet::new(), Vec::new());
    while !waiting.is_empty() {
        let ready: Vec<String> = waiting.values().filter(|n| n.parents.iter().all(|p| done.contains(p))).map(|n| n.id.clone()).collect();
        if ready.is_empty() {
            // Follow unfinished parents until one repeats.
            let mut trail = vec![waiting.keys().next().cloned().unwrap_or_default()];
            loop {
                let node = &waiting[trail.last().unwrap()];
                let next = node.parents.iter().find(|p| !done.contains(*p)).cloned().unwrap_or_default();
                if let Some(start) = trail.iter().position(|t| *t == next) {
                    let mut names: Vec<_> = trail[start..].iter().rev().map(|t| waiting[t].name.as_str()).collect();
                    names.push(names[0]);
                    bail!("These models depend on each other in a circle: {}", names.join(" → "));
                }
                trail.push(next);
            }
        }
        for id in ready {
            done.insert(id.clone());
            sorted.extend(waiting.remove(&id));
        }
    }
    Ok(sorted)
}

/// Settings of the wrong kind, which dbt refuses. A guess could switch off what protects the data.
fn mistyped(config: &Map<String, Json>) -> Option<String> {
    let set = |key: &str| config.get(key).filter(|value| !value.is_null());
    for key in ["enabled", "full_refresh"] {
        if let Some(value) = set(key).filter(|value| !value.is_boolean()) {
            return Some(format!("{key} has to be true or false, without quotes. It is {value}."));
        }
    }
    if let Some(value) = set("severity")
        && !value.as_str().is_some_and(|s| ["warn", "error"].iter().any(|known| s.eq_ignore_ascii_case(known)))
    {
        return Some(format!("severity has to be warn or error. It is {value}."));
    }
    let wrong = set("materialized").filter(|value| !value.is_string());
    wrong.map(|value| format!("materialized has to be a name, like view or table. It is {value}."))
}

fn unsupported_incremental(config: &Map<String, Json>) -> Option<String> {
    if let Some(value) = config.get("incremental_strategy").filter(|value| !value.is_null() && !value.is_string()) {
        return Some(format!("incremental_strategy has to be a name, like append. It is {value}."));
    }
    let names = match config.get("unique_key") {
        None | Some(Json::Null | Json::String(_)) => true,
        Some(Json::Array(keys)) => keys.iter().all(Json::is_string),
        _ => false,
    };
    if !names {
        return Some("unique_key has to be the name of a column, or a list of names. Without quotes, yes and no aren't names.".into());
    }
    let strategy = config.get("incremental_strategy").and_then(Json::as_str);
    if let Some(other) = strategy.filter(|s| !["append", "delete+insert", "merge"].contains(s)) {
        return Some(format!("The incremental strategy '{other}' isn't supported yet"));
    }
    if config.get("on_schema_change").and_then(Json::as_str).is_some_and(|s| s != "ignore") {
        return Some("on_schema_change isn't supported yet".into());
    }
    let special = config.iter().find(|(key, value)| {
        let known = key.starts_with("merge_") || ["incremental_predicates", "predicates"].contains(&key.as_str());
        known && !value.is_null()
    });
    special.map(|(key, _)| format!("The setting '{key}' isn't supported yet"))
}

/// As in dbt, a file has to show what it reads from before it runs. A ref() inside
/// "if is_incremental()" doesn't, so nothing would wait for that model.
fn unannounced(seen: &Seen, parents: &[String]) -> Option<String> {
    let known = |name: &str| parents.iter().any(|p| p.strip_prefix("model.").or(p.strip_prefix("seed.")) == Some(name));
    seen.refs.iter().find(|name| !known(name)).cloned()
}

fn announce(name: &str) -> String {
    format!(
        "ref('{name}') only turns up while this runs, so dbt can't plan for it. \
         Put this at the top of the file: -- depends_on: {{{{ ref('{name}') }}}}"
    )
}

/// What dbt calls a check. In dbt_project.yml, that name can have settings of its own.
fn dbt_name(test: &str, node: &Node, column: Option<&String>, args: &Map<String, Json>) -> String {
    let mut values: BTreeMap<&str, Json> = args.iter().map(|(key, value)| (key.as_str(), value.clone())).collect();
    if let Some(column) = column {
        values.insert("column_name", column.clone().into());
    }
    let parts = values.into_values().flat_map(|value| match value {
        Json::Array(list) => list,
        Json::Object(map) => map.into_iter().map(|(_, value)| value).collect(),
        value => vec![value],
    });
    let words = parts.map(|part| match part {
        Json::String(text) => text,
        Json::Bool(yes) => if yes { "True" } else { "False" }.into(),
        Json::Null => "None".into(),
        other => other.to_string(),
    });
    // Everything but letters, digits and underscores turns into one underscore.
    let clean = |text: String| {
        let mut out = String::new();
        for c in text.chars() {
            if c.is_ascii_alphanumeric() || c == '_' {
                out.push(c);
            } else if !out.ends_with('\u{0}') {
                out.push('\u{0}');
            }
        }
        out.replace('\u{0}', "_")
    };
    let words: Vec<String> = words.map(clean).collect();
    let prefix = if node.kind == Kind::Source { "source_" } else { "" };
    format!("{prefix}{}_{}_{}", test.replace('.', "_"), node.name.replace('.', "_"), words.join("__"))
}

/// The folders between models or seeds and a file, and then the name of the file.
fn inside(path: &Path, folders: &[PathBuf]) -> Vec<String> {
    let inside = folders.iter().find_map(|f| path.strip_prefix(f).ok()).unwrap_or(path).with_extension("");
    inside.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect()
}

/// As in dbt, a list of keys without a plus sign is a folder, and anything else is a setting.
fn collect_config(level: &Json, config: &mut Map<String, Json>) {
    for (key, value) in level.as_object().into_iter().flatten() {
        match key.strip_prefix('+') {
            Some(name) => put_config(config, name.trim(), value),
            None if value.is_object() => {}
            None => put_config(config, key, value),
        }
    }
}

fn put_config(config: &mut Map<String, Json>, name: &str, value: &Json) {
    if name == "tags" {
        let mut all = tags(config);
        all.extend(tags(&Map::from_iter([("tags".to_string(), value.clone())])));
        config.insert("tags".into(), all.into());
    } else {
        config.insert(name.into(), value.clone());
    }
}

fn tags(config: &Map<String, Json>) -> Vec<String> {
    match config.get("tags") {
        Some(Json::Array(list)) => list.iter().filter_map(text).collect(),
        Some(Json::String(one)) => vec![one.clone()],
        _ => Vec::new(),
    }
}

fn columns(prop: &Json) -> BTreeMap<String, String> {
    let list = prop["columns"].as_array().into_iter().flatten();
    list.filter_map(|c| Some((text(&c["name"])?, text(&c["description"]).unwrap_or_default()))).collect()
}

fn check_list(prop: &Json) -> impl Iterator<Item = Json> {
    let mut all = Vec::new();
    for key in ["tests", "data_tests"] {
        all.extend(prop[key].as_array().cloned().unwrap_or_default());
    }
    all.into_iter()
}

/// Newer dbt versions keep settings under "config", older ones at the top.
fn setting<'a>(level: &'a Json, key: &str) -> Option<&'a Json> {
    [&level["config"][key], &level[key]].into_iter().find(|v| !v.is_null())
}

fn is_warning(severity: Option<&Json>) -> bool {
    severity.and_then(Json::as_str).is_some_and(|s| s.eq_ignore_ascii_case("warn"))
}

/// Text like this in the arguments of a check is code to dbt, also without curly braces around it.
pub fn is_call(text: &str) -> bool {
    let Some((name, rest)) = text.trim().split_once('(') else { return false };
    ["env_var", "ref", "var", "source", "doc"].contains(&name.trim_end()) && rest.len() > 1 && rest.ends_with(')')
}

/// An argument of a check as a Jinja expression. dbt runs what's in there, also inside a list. None when
/// it's something Gremlin can't run yet.
fn argument(value: &Json) -> Option<String> {
    let code = |text: &str| ["{{", "{%", "{#"].iter().any(|start| text.contains(start));
    match value {
        Json::String(text) if is_call(text) => Some(text.trim().into()),
        Json::String(text) if code(text) => {
            let inside = text.trim().strip_prefix("{{")?.strip_suffix("}}")?;
            // The dashes only say that the spaces around it don't matter.
            let inside = inside.strip_prefix('-').unwrap_or(inside);
            let inside = inside.strip_suffix('-').unwrap_or(inside).trim();
            (!code(inside) && !inside.is_empty()).then(|| format!("({inside})"))
        }
        Json::Array(list) => Some(format!("[{}]", list.iter().map(argument).collect::<Option<Vec<_>>>()?.join(", "))),
        Json::Object(map) => {
            let pairs = map.iter().map(|(k, v)| Some(format!("{}: {}", jinja_literal(&Json::String(k.clone())), argument(v)?)));
            Some(format!("{{{}}}", pairs.collect::<Option<Vec<_>>>()?.join(", ")))
        }
        other => Some(jinja_literal(other)),
    }
}

pub fn jinja_literal(value: &Json) -> String {
    match value {
        Json::Null => "none".into(),
        Json::String(s) => {
            let escaped = s.replace('\\', "\\\\").replace('\'', "\\'").replace('\n', "\\n");
            format!("'{escaped}'")
        }
        Json::Array(list) => format!("[{}]", list.iter().map(jinja_literal).collect::<Vec<_>>().join(", ")),
        Json::Object(map) => {
            let pairs = map.iter().map(|(k, v)| format!("{}: {}", jinja_literal(&Json::String(k.clone())), jinja_literal(v)));
            format!("{{{}}}", pairs.collect::<Vec<_>>().join(", "))
        }
        other => other.to_string(),
    }
}

fn project_vars(vars: &Json, project: &str) -> Map<String, Json> {
    let mut all = vars.as_object().cloned().unwrap_or_default();
    if let Some(Json::Object(own)) = all.remove(project) {
        all.extend(own);
    }
    all
}

/// Settings in dbt_project.yml, and the name of the project.
fn read_project(folder: &Path) -> Result<(Json, String)> {
    let file = folder.join("dbt_project.yml");
    if !file.exists() {
        bail!("{} has no dbt_project.yml, so it isn't a dbt project", folder.display());
    }
    let yml = read_yaml(&file)?;
    let name = text(&yml["name"]).context("dbt_project.yml has no name")?;
    Ok((yml, name))
}

/// The setting for folders with descriptions of what the data means.
const OSI: &str = "osi-paths";
/// The folders in which dbt looks for files, and what they're called when nobody says.
const FOLDERS: [(&str, &str); 7] = [
    ("model-paths", "models"),
    ("seed-paths", "seeds"),
    ("test-paths", "tests"),
    ("macro-paths", "macros"),
    ("snapshot-paths", "snapshots"),
    ("function-paths", "functions"),
    ("analysis-paths", "analyses"),
];

fn folders(yml: &Json, key: &str, default: &str) -> Vec<PathBuf> {
    listed(yml, key).unwrap_or_else(|| vec![default.into()])
}

fn listed(yml: &Json, key: &str) -> Option<Vec<PathBuf>> {
    Some(yml[key].as_array()?.iter().filter_map(text).map(|folder| direct(&folder)).collect())
}

/// A path without anything that doesn't lead anywhere, such as "./". So there's only one way to write it.
fn direct(path: &str) -> PathBuf {
    Path::new(path).components().filter(|part| *part != Component::CurDir).collect()
}

/// Whether a copy of the project can have this folder in it.
fn stays_inside(key: &str, folder: &Path) -> Result<()> {
    // dbt can also fill in other things than settings, such as the name of the target.
    if ["{{", "{%"].iter().any(|sign| folder.to_string_lossy().contains(sign)) {
        bail!("dbt_project.yml has {key} that Gremlin can't fill in ({}), so it can't keep a copy of this version.", folder.display());
    }
    if !folder.components().all(|part| matches!(part, Component::Normal(_))) {
        bail!("dbt_project.yml has {key} outside the project ({}), so Gremlin can't keep a copy of this version.", folder.display());
    }
    Ok(())
}

/// Leaves out the profile, because that can have passwords in it. However it gets in there: through another folder, or a link.
fn without_profile(root: &Path, mut files: BTreeSet<PathBuf>) -> BTreeSet<PathBuf> {
    let profile = profile_file(root).and_then(|file| file.canonicalize().ok());
    let secret = |path: &Path| profile.is_some() && root.join(path).canonicalize().ok() == profile;
    files.retain(|path| path != Path::new("profiles.yml") && !secret(path));
    files
}

/// The packages that someone installed, seen from the project, and how to talk about their settings.
fn installed(root: &Path, file: &Settings) -> Result<Vec<(PathBuf, String)>> {
    let packages = Project::packages(root, file)?;
    stays_inside("packages-install-path", &packages)?;
    let names = fs::read_dir(root.join(&packages)).into_iter().flatten().flatten().map(|package| package.file_name());
    // One that starts like this isn't a package, and without this file, dbt refuses to go on by itself.
    let counts =
        |name: &OsString| !name.to_string_lossy().starts_with("__") && root.join(&packages).join(name).join("dbt_project.yml").is_file();
    Ok(names.filter(counts).map(|name| (packages.join(&name), format!(" of the package {}", name.to_string_lossy()))).collect())
}

/// What's in dbt_project.yml, with the names of all folders filled in. dbt does that as well.
fn with_places(root: &Path, file: &Settings) -> Result<Json> {
    let (mut yml, _) = read_project(root)?;
    let places = yml.as_object_mut().into_iter().flatten().filter(|(key, _)| key.ends_with("-paths") || key.ends_with("-path"));
    for value in places.flat_map(|(_, value)| if let Json::Array(all) = value { all.iter_mut().collect() } else { vec![value] }) {
        // What Gremlin can't fill in is a question for dbt itself.
        if let Some(Ok(Some(place))) = text(value).filter(|text| only_settings(text)).map(|_| filled_in(value, file)) {
            *value = place.into();
        }
    }
    Ok(yml)
}

/// The folders where dbt looks for the files of a project or a package, seen from there. `whose` says which one it is.
fn places(root: &Path, file: &Settings, whose: &str) -> Result<Vec<(String, PathBuf)>> {
    let yml = with_places(root, file)?;
    let mut all: Vec<(&str, PathBuf)> = Vec::new();
    for (key, default) in FOLDERS {
        all.extend(folders(&yml, key, default).into_iter().map(|folder| (key, folder)));
    }
    // Descriptions are in the same folders, unless someone says otherwise.
    for (key, usual) in [("docs-paths", &[][..]), (OSI, &["osi", "OSI"])] {
        let own = listed(&yml, key).unwrap_or_else(|| usual.iter().map(PathBuf::from).collect());
        all.extend(own.into_iter().map(|folder| (key, folder)));
    }
    let all: Vec<(String, PathBuf)> = all.into_iter().map(|(key, folder)| (format!("{key}{whose}"), folder)).collect();
    all.iter().try_for_each(|(key, folder)| stays_inside(key, folder))?;
    Ok(all)
}

/// Everything that dbt itself looks at in the folder of a project or a package, seen from there.
fn read_by_dbt(root: &Path, file: &Settings, whose: &str) -> Result<BTreeSet<PathBuf>> {
    let mut found = BTreeSet::new();
    for (key, folder) in places(root, file, whose)? {
        let kinds = ["sql", "yml", "yaml", "csv", "py", "js", "md", "jinja", "jinja2", "j2"];
        let files = walk(&root.join(folder), if key.starts_with(OSI) { &["json"] } else { &kinds })?;
        found.extend(files.iter().filter_map(|path| Some(path.strip_prefix(root).ok()?.to_path_buf())));
    }
    let own = [
        "dbt_project.yml",
        "packages.yml",
        "dependencies.yml",
        "package-lock.yml",
        "selectors.yml",
        "vars.yml",
        "catalogs.yml",
        ".dbtignore",
    ];
    found.extend(own.into_iter().map(PathBuf::from).filter(|name| root.join(name).is_file()));
    // This one is about passwords instead of models, also when it's from a package that's in one of these folders. The same goes for
    // whatever leads to the same file.
    let real = |file: &Path| root.join(file).canonicalize().ok();
    let is_profile = |file: &Path| file.ends_with("profiles.yml") && root.join(file).with_file_name("dbt_project.yml").is_file();
    let own = PathBuf::from("profiles.yml");
    let secret: BTreeSet<PathBuf> = found.iter().chain([&own]).filter(|file| is_profile(file)).filter_map(|file| real(file)).collect();
    found.retain(|file| !is_profile(file) && real(file).is_none_or(|file| !secret.contains(&file)));
    Ok(found)
}

fn skipped(what: &str) -> String {
    format!("{what} aren't supported yet and were skipped.")
}

/// Whether a setting says anything. An empty list is the same as no list.
fn is_set(value: &Json) -> bool {
    match value {
        Json::Null | Json::Bool(false) => false,
        Json::String(text) => !text.trim().is_empty(),
        Json::Array(list) => list.iter().any(is_set),
        Json::Object(map) => !map.is_empty(),
        _ => true,
    }
}

/// The settings that tell dbt where profiles.yml is. A new version takes the first one, and an old one doesn't know that.
pub const PROFILES_DIR: [&str; 2] = ["DBT_ENGINE_PROFILES_DIR", "DBT_PROFILES_DIR"];

/// The profiles.yml that dbt would use.
pub fn profile_file(root: &Path) -> Option<PathBuf> {
    let named = PROFILES_DIR.iter().filter_map(std::env::var_os).find(|folder| !folder.is_empty());
    let mut places: Vec<PathBuf> = named.map(PathBuf::from).into_iter().collect();
    places.push(root.into());
    places.extend(std::env::home_dir().map(|h| h.join(".dbt")));
    places.iter().map(|p| p.join("profiles.yml")).find(|p| p.exists())
}

/// Every output in this profiles.yml, of any project.
fn every_output(all: &Json) -> impl Iterator<Item = &Json> {
    all.as_object().into_iter().flat_map(Map::values).filter_map(|profile| profile["outputs"].as_object()).flat_map(Map::values)
}

/// The part of profiles.yml that belongs to this project. None when there is no profiles.yml.
fn find_profile(root: &Path, name: &str) -> Result<Option<Json>> {
    let Some(file) = profile_file(root) else { return Ok(None) };
    let mut yml = read_yaml(&file)?;
    Ok(Some(yml.get_mut(name).map(Json::take).unwrap_or_default()))
}

impl Profile {
    /// The file that dbt builds in, if a release can go there.
    pub fn place(&self) -> Result<&Path> {
        if self.engine != "duckdb" {
            bail!("From a project on DuckDB, Gremlin can only deploy to DuckDB files, and '{}' isn't one.", self.target);
        }
        let main = self.databases.iter().find(|(alias, _)| self.main.as_ref() == Some(alias));
        let main = main.with_context(|| format!("'{}' has no DuckDB file of its own, so there's nothing to deploy to.", self.target))?;
        Ok(&main.1)
    }
}

/// These say how DuckDB works, not what comes out.
const HARMLESS: [&str; 10] = [
    "threads",
    "worker_threads",
    "memory_limit",
    "max_memory",
    "temp_directory",
    "max_temp_directory_size",
    "extension_directory",
    "autoload_known_extensions",
    "autoinstall_known_extensions",
    "enable_progress_bar",
];

/// What a value in profiles.yml comes down to.
fn filled_in(value: &Json, file: &Settings) -> Result<Option<String>> {
    // It counts the lines in this value, and nobody else does.
    let told = |why: String| anyhow::anyhow!("profiles.yml: {}", why.strip_prefix("Line 1: ").unwrap_or(&why));
    text(value).map(|t| render_profile_text(&t, file)).transpose().map_err(told)
}

/// The output that someone means, and the settings that it can ask for besides those in the terminal. dbt also takes them from .env,
/// and `file` has those. Gremlin's own engine, for DuckDB, doesn't do that anywhere, so there it doesn't count here either.
fn chosen(profile: &Json, wanted: Option<&str>, file: &Settings) -> Result<(String, Settings)> {
    let target = |file: &Settings| match wanted {
        Some(target) => Ok(target.to_string()),
        None => filled_in(&profile["target"], file).map(|target| target.unwrap_or_else(|| "default".into())),
    };
    let (plain, found) = (target(&Settings::default()), target(file));
    let kind = |target: &Result<String>| text(&profile["outputs"][target.as_ref().ok()?]["type"]);
    match (kind(&plain).as_deref(), kind(&found).as_deref()) {
        // What .env says can also be about something else.
        (_, Some("duckdb")) | (Some("duckdb"), None) => Ok((plain?, Settings::default())),
        _ => Ok((found?, file.clone())),
    }
}

fn read_profile(root: &Path, name: &str, wanted: Option<&str>, file: &Settings, notices: &mut Notices) -> Result<Profile> {
    let blank = Profile { name: name.into(), threads: 1, path: ":memory:".into(), ..Profile::default() };
    let nothing = Profile { target: "dev".into(), schema: "main".into(), ..blank.clone() };
    let profile = match (find_profile(root, name)?, wanted) {
        (Some(profile), _) if !profile.is_null() => profile,
        (None, Some(target)) => bail!("There is no profiles.yml, so nobody knows where '{target}' is."),
        (_, Some(_)) => bail!("profiles.yml has no profile called '{name}'."),
        (found, None) => {
            if found.is_some() {
                notices.mention(format!("profiles.yml has no profile called '{name}', so sources can't be found."));
            }
            return Ok(nothing);
        }
    };
    let (target, file) = chosen(&profile, wanted, file)?;
    let show = |value: &Json| filled_in(value, &file);
    let output = &profile["outputs"][&target];
    if output.is_null() {
        bail!("profiles.yml: '{name}' has no output called '{target}'");
    }
    let engine = show(&output["type"])?.unwrap_or_default();
    let schema = show(&output["schema"])?.unwrap_or_else(|| "main".into());
    let mut result = Profile { schema, engine, target, ..blank };
    if let Some(threads) = show(&output["threads"])? {
        // Without saying what it is. It can come from a variable that nobody should see.
        result.threads = threads.trim().parse().context("profiles.yml: threads has to be a number")?;
    }
    if let Some(path) = show(&output["path"])? {
        result.path = path;
    }
    result.search_path = show(&output["search_path"])?.filter(|path| !path.is_empty());
    if result.engine == "duckdb" {
        let main = show(&output["path"])?.map(|p| (None, p, true));
        let mut found: Vec<(Option<String>, String, bool)> = main.into_iter().collect();
        for extra in output["attach"].as_array().into_iter().flatten() {
            if text(&extra["type"]).is_some_and(|t| t != "duckdb") {
                notices.mention("Attached databases other than DuckDB files aren't supported yet.");
            } else if let Some(path) = show(&extra["path"])? {
                found.push((text(&extra["alias"]), path, false));
            }
        }
        for (alias, path, main) in found {
            if path == ":memory:" {
                continue;
            }
            // DuckDB takes what's in front of a colon for a kind of database: md:, ducklake: or https:.
            let kind = path.split_once(':').map_or("", |(kind, _)| kind);
            if kind.len() > 1 && kind.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                notices.mention("Remote DuckDB databases aren't supported yet.");
                continue;
            }
            let path = root.join(path);
            let alias = alias.unwrap_or_else(|| stem(&path));
            // Gremlin writes in its own folder, so nothing of yours may live there.
            if leads_to(&path).starts_with(leads_to(&root.join(".gremlin"))) {
                bail!("profiles.yml points at {}, which is Gremlin's own folder", path.display());
            }
            let own = [WORKSHOP, DESK, TRIAL, CONTROL, RIG_AGAIN, RELEASE, DRAFT, SAVED];
            if own.iter().chain(RIGS.iter().flatten()).any(|own| alias.eq_ignore_ascii_case(own)) {
                bail!(
                    "profiles.yml has a database called '{alias}', but that's the name of one of Gremlin's own. Give yours another name."
                );
            }
            if main {
                result.main = Some(alias.clone());
            }
            result.databases.push((alias, path));
        }
        if is_set(&output["extensions"]) || is_set(&output["secrets"]) {
            notices.mention("DuckDB extensions and secrets in profiles.yml are ignored.");
        }
        for (key, _) in ["settings", "config_options"].iter().flat_map(|part| output[part].as_object()).flatten() {
            if !HARMLESS.contains(&key.to_lowercase().as_str()) {
                notices.lack(format!("The DuckDB setting {key} in profiles.yml is ignored."));
            }
        }
    }
    Ok(result)
}

/// Where a path really ends up, also when nothing is there yet.
pub fn leads_to(path: &Path) -> PathBuf {
    let mut path = plain(path);
    // Even a link can lead to something that isn't there yet. After this many, the system doesn't follow them
    // either.
    for _ in 0..40 {
        let Ok(next) = fs::read_link(&path) else { break };
        path = plain(&path.parent().unwrap_or(Path::new("")).join(next));
    }
    path
}

/// The same, unless the last part of it is a link to something that isn't there. All other parts that don't
/// exist are only names.
fn plain(path: &Path) -> PathBuf {
    let parts: Vec<Component> = path.components().collect();
    for known in (1..=parts.len()).rev() {
        let Ok(mut real) = parts[..known].iter().collect::<PathBuf>().canonicalize() else { continue };
        for part in &parts[known..] {
            match part {
                Component::ParentDir => drop(real.pop()),
                part => real.push(part),
            }
        }
        return real;
    }
    path.into()
}

pub(crate) fn text(value: &Json) -> Option<String> {
    match value {
        Json::String(s) => Some(s.clone()),
        Json::Number(n) => Some(n.to_string()),
        Json::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn read(path: &Path) -> Result<String> {
    fs::read_to_string(path).with_context(|| format!("Can't read {}", path.display()))
}

fn read_yaml(path: &Path) -> Result<Json> {
    yaml::parse(&read(path)?).with_context(|| format!("{} isn't valid YAML", path.display()))
}

/// Follows symbolic links, as dbt does. A link that leads back into itself or to nothing is skipped.
/// Emacs makes the second kind for every file that's being edited.
fn walk(folder: &Path, extensions: &[&str]) -> Result<Vec<PathBuf>> {
    if !folder.is_dir() {
        return Ok(Vec::new());
    }
    let mut found = Vec::new();
    // Gremlin's own folder has copies of the project in it.
    let own = |entry: &walkdir::DirEntry| entry.depth() > 0 && entry.file_name() == ".gremlin";
    for entry in WalkDir::new(folder).follow_links(true).sort_by_file_name().into_iter().filter_entry(|entry| !own(entry)) {
        let path = match entry {
            Err(e) if e.loop_ancestor().is_some() || e.io_error().is_some_and(|e| e.kind() == ErrorKind::NotFound) => continue,
            entry => entry?.into_path(),
        };
        let matches = path.extension().and_then(|e| e.to_str()).is_some_and(|e| extensions.contains(&e));
        if matches && path.is_file() {
            found.push(path);
        }
    }
    Ok(found)
}

/// Stands for what's in a seed. When there's a lot in it, that's only its size and its date.
fn imprint(path: &Path) -> Result<String> {
    let about = fs::metadata(path)?;
    // dbt draws the line at the same size.
    let small = about.len() <= 1 << 20;
    let read = small.then(|| fs::read(path).ok()).flatten();
    Ok(read.map_or_else(|| format!("{}:{:?}", about.len(), about.modified().ok()), |bytes| hex(&Sha256::digest(&bytes))))
}

fn stem(path: &Path) -> String {
    path.file_stem().unwrap_or_default().to_string_lossy().into_owned()
}

fn fingerprint(node: &Node) -> String {
    let relation = node.relation.as_ref().map_or("", |r| r.sql.as_str());
    let config = serde_json::to_string(&node.config).unwrap_or_default();
    let next = match &node.compiled_next {
        Some(Ok(sql) | Err(sql)) => sql.as_str(),
        None => "",
    };
    let raw = if node.kind == Kind::Seed { node.raw.as_str() } else { "" };
    hash(&[relation, &config, &node.compiled, next, raw])
}

/// FNV-1a: small, and the same in every version, so saved results stay valid.
pub fn hash(parts: &[&str]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for byte in part.bytes().chain([0]) {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        dir
    }

    #[test]
    fn a_version_has_everything_that_dbt_reads() {
        let project = "name: shop\nmodel-paths: [\"{{ env_var('GREMLIN_TEST_MODELS') }}\"]\npackages-install-path: ./deps";
        let dir = folder(&[
            ("dbt_project.yml", project),
            (".env", "GREMLIN_TEST_MODELS=sql\n"),
            ("vars.yml", "vars: {a: 1}"),
            ("sql/a.sql", ""),
            ("sql/a.txt", ""),
            ("sql/profiles.yml", "This is about models."),
            ("models/old.sql", ""),
            ("macros/cents.sql", ""),
            ("profiles.yml", "This has a password."),
            ("target/compiled.sql", ""),
            ("deps/one/dbt_project.yml", "name: one"),
            ("deps/one/models/b.sql", ""),
            ("deps/one/profiles.yml", ""),
            ("deps/one/ci/c.sql", ""),
            ("deps/all/dbt_project.yml", "name: all\nmacro-paths: [./]"),
            ("deps/all/e.sql", ""),
            ("deps/all/profiles.yml", "This has a password as well."),
            ("deps/two/models/d.sql", ""),
            ("deps/__three/dbt_project.yml", "name: three"),
        ]);
        #[cfg(unix)]
        for (from, to) in [("secrets.txt", "profiles.yml"), ("profiles.yml", "vars.yml")] {
            // One leads to the other, and that one leads on to where the password really is.
            fs::write(dir.path().join("deps/one/secrets.txt"), "This has a password too.").unwrap();
            let _ = fs::remove_file(dir.path().join("deps/one").join(to));
            std::os::unix::fs::symlink(from, dir.path().join("deps/one").join(to)).unwrap();
        }
        let settings = Settings::read(dir.path());
        assert_eq!(Project::folders(dir.path(), &settings).unwrap(), BTreeSet::from([("model-paths".into(), "sql".into())]));
        let names = |files: Result<BTreeSet<PathBuf>>| files.unwrap().iter().map(|file| file.display().to_string()).collect::<Vec<_>>();
        let own = ["dbt_project.yml", "macros/cents.sql", "sql/a.sql", "sql/profiles.yml", "vars.yml"];
        assert_eq!(names(Project::read_by_dbt(dir.path(), &settings)), own);
        let packages = ["deps/all/dbt_project.yml", "deps/all/e.sql", "deps/one/dbt_project.yml", "deps/one/models/b.sql"];
        assert_eq!(names(Project::read_in_packages(dir.path(), &settings)), packages);

        // A copy of this version wouldn't have these.
        for (key, problem) in [
            ("macro-paths: [../macros]", "has macro-paths outside the project (../macros)"),
            ("packages-install-path: /opt/deps", "has packages-install-path outside the project (/opt/deps)"),
            ("test-paths: ['checks/{{ target.name }}']", "has test-paths that Gremlin can't fill in (checks/{{ target.name }})"),
            ("test-paths: [\"{{ 'a' if target is defined else 'b' }}\"]", "has test-paths that Gremlin can't fill in"),
        ] {
            fs::write(dir.path().join("dbt_project.yml"), format!("name: shop\n{key}")).unwrap();
            let all = Project::read_by_dbt(dir.path(), &settings).and_then(|_| Project::read_in_packages(dir.path(), &settings));
            let why = all.unwrap_err().to_string();
            assert!(why.contains(problem), "{why}");
            assert_eq!(Project::folders(dir.path(), &settings).unwrap_err().to_string(), why);
        }

        // The packages can also be in one of the other folders.
        fs::write(dir.path().join("dbt_project.yml"), "name: shop\ndocs-paths: [deps]\npackages-install-path: deps").unwrap();
        let all = names(Project::read_by_dbt(dir.path(), &settings));
        assert!(all.contains(&"deps/one/ci/c.sql".into()) && !all.iter().any(|file| file.contains("profiles")), "{all:?}");
    }

    /// dbt reads .env, and Gremlin's own engine doesn't.
    #[test]
    fn a_profile_can_ask_for_what_is_in_env() {
        let profile = "shop:
  target: \"{{ env_var('GREMLIN_TEST_TARGET', 'file') }}\"
  outputs:
    file: {type: duckdb, path: \"{{ env_var('GREMLIN_TEST_PLACE', 'usual') }}.duckdb\"}
    server: {type: postgres, host: \"{{ env_var('GREMLIN_TEST_PLACE') }}\", user: me, dbname: shop, schema: main, role: Owner}
";
        let env = "GREMLIN_TEST_PLACE=db.example\n";
        let dir = folder(&[("dbt_project.yml", "name: shop"), ("profiles.yml", profile), (".env", env)]);
        let site = |target: Option<&str>| Site { target: target.map(String::from), home: None, ..Site::workshop(dir.path()) };
        let settings = || Settings::read(dir.path());
        let address = Project::postgres(&site(Some("server")), &settings()).unwrap();
        assert_eq!((address.host().as_str(), address.role()), ("db.example", Some("owner")));
        assert!(Project::profile(&site(Some("file"))).unwrap().path.ends_with("usual.duckdb"));
        assert_eq!(Project::profile(&site(None)).unwrap().target, "file");
        let why = Project::postgres(&site(Some("file")), &settings()).unwrap_err().to_string();
        assert!(why.contains("'file' is on duckdb"), "{why}");
        let before = settings();
        fs::write(dir.path().join(".env"), "").unwrap();
        assert_eq!(Project::postgres(&site(Some("server")), &before).unwrap().host(), "db.example");
        let why = Project::postgres(&site(Some("server")), &settings()).unwrap_err().to_string();
        assert_eq!(why, "profiles.yml: environment variable GREMLIN_TEST_PLACE isn't set");
        for (target, found) in [("server", "server"), ("something_else", "file")] {
            fs::write(dir.path().join(".env"), format!("{env}GREMLIN_TEST_TARGET={target}\n")).unwrap();
            assert_eq!(Project::profile(&site(None)).unwrap().target, found);
        }

        // Also what another project asks for, or what only turns out to be a name once it's put together.
        let more = "bills:\n  outputs: {live: {type: postgres, host: \"{{ env_var('GREMLIN_TEST_' ~ 'FAR') }}\"}}\nconfig: {send: no}\n";
        fs::write(dir.path().join("profiles.yml"), format!("{profile}{more}")).unwrap();
        let asked = Project::asked_for(dir.path(), &settings(), &["host", "path"]).unwrap();
        assert!(["GREMLIN_TEST_PLACE", "GREMLIN_TEST_FAR"].iter().all(|name| asked.contains(*name)), "{asked:?}");
    }
}
