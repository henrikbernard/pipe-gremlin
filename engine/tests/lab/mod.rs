//! A pipeline of someone's own code in a temp folder, on a real Postgres. The server comes from GREMLIN_TEST_DB, which
//! "make check" sets to a throwaway one. Without it, the tests that need this say so and do nothing.
// Not every test file uses all of this.
#![allow(dead_code)]

pub mod dock;

use std::{
    collections::BTreeMap,
    env, fs,
    path::Path,
    process::Command,
    sync::{Arc, OnceLock},
    thread,
    time::{Duration, Instant},
};

use anyhow::Result;
use gremlin::{
    attack::Report,
    floor::{Factory, NodeState, RaidRequest, RunRequest, RunState, Status},
    postgres::Address,
    project::Project,
    runner::Runner,
};
use tempfile::TempDir;

/// Databases that a test makes for itself. They're gone when it's done.
pub struct Shelf {
    pub server: String,
    pub made: Vec<String>,
}

impl Shelf {
    pub fn new() -> Option<Self> {
        let server = server()?;
        Some(Self { server, made: Vec::new() })
    }

    /// Makes one, with a name that nothing else has.
    pub fn database(&mut self, name: &str) -> postgres::Client {
        let name = format!("test_{name}_{}", gremlin::release::new_id().unwrap());
        let address = Address::parse(&self.server).unwrap();
        address.connect(None).unwrap().batch_execute(&format!("CREATE DATABASE {name}")).unwrap();
        self.made.push(name.clone());
        address.connect(Some(&name)).unwrap()
    }
}

impl Drop for Shelf {
    fn drop(&mut self) {
        let Ok(mut admin) = Address::parse(&self.server).unwrap().connect(None) else { return };
        for name in &self.made {
            let _ = admin.batch_execute(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"));
        }
    }
}

/// The Postgres for the tests, if there is one.
fn server() -> Option<String> {
    let server = env::var("GREMLIN_TEST_DB").ok();
    if server.is_none() {
        assert!(env::var_os("CI").is_none(), "There has to be a Postgres in CI");
        eprintln!("Skipped: GREMLIN_TEST_DB isn't set. \"make check\" does that.");
    }
    server
}

/// The dbt for the tests, if there is one. It comes from GREMLIN_TEST_DBT, from engine/target/dbt or from the PATH.
pub fn dbt() -> Option<&'static str> {
    static FOUND: OnceLock<Option<String>> = OnceLock::new();
    let found = FOUND.get_or_init(|| {
        let near = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/dbt/bin/dbt");
        let near = near.exists().then(|| near.to_string_lossy().into_owned());
        let program = env::var("GREMLIN_TEST_DBT").ok().or(near).unwrap_or_else(|| "dbt".into());
        let works = Command::new(&program).arg("--version").output().is_ok_and(|out| {
            let said = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
            out.status.success() && said.contains("postgres")
        });
        if !works {
            assert!(env::var_os("CI").is_none(), "CI has to try the real dbt");
            eprintln!("Skipped: there's no dbt with dbt-postgres. GREMLIN_TEST_DBT can say where it is.");
            return None;
        }
        // Safety: every test here waits for this before it does anything else, so nothing else looks at the settings meanwhile.
        unsafe { env::set_var("GREMLIN_DBT", &program) };
        Some(program)
    });
    found.as_deref()
}

/// A project in a folder of its own, and the databases that belong to it.
pub struct Lab {
    pub dir: TempDir,
    pub server: String,
    pub extra: Vec<String>,
}

pub fn lab(yml: &str, files: &[(&str, &str)]) -> Option<Lab> {
    let server = server()?;
    let lab = Lab { dir: TempDir::new().unwrap(), server, extra: Vec::new() };
    lab.write(".env", &format!("BUILD_DB={}\nPROD_DB=postgresql://boss:hunter2-prod@prod.invalid/live\n", lab.server));
    let head = "name: Lab\ndatabase: TARGET_DB\nbuild_on: BUILD_DB\ntargets: {prod: PROD_DB}\n";
    lab.write("gremlin.yml", &format!("{head}{yml}"));
    for (path, text) in files {
        lab.write(path, text);
    }
    Some(lab)
}

impl Lab {
    pub fn write(&self, path: &str, text: &str) {
        let path = self.dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    pub fn text(&self, path: &str) -> String {
        fs::read_to_string(self.dir.path().join(path)).unwrap()
    }

    pub fn change(&self, path: &str, old: &str, new: &str) {
        let text = fs::read_to_string(self.dir.path().join(path)).unwrap();
        assert!(text.contains(old), "{old}");
        self.write(path, &text.replace(old, new));
    }

    pub fn open(&self) -> Arc<Runner> {
        Arc::new(self.try_open().unwrap())
    }

    /// While another test starts a command, that one has a copy of every open file for a few milliseconds. So a project
    /// that was just closed can still seem open.
    pub fn try_open(&self) -> Result<Runner> {
        let start = Instant::now();
        loop {
            match Runner::open(self.dir.path()) {
                Err(error) if error.to_string().contains("Another Gremlin") && start.elapsed() < Duration::from_secs(5) => {
                    thread::sleep(Duration::from_millis(5));
                }
                opened => return opened,
            }
        }
    }

    pub fn admin(&self) -> postgres::Client {
        Address::parse(&self.server).unwrap().connect(None).unwrap()
    }

    /// The database that Gremlin made for this project.
    pub fn database(&self) -> Option<String> {
        self.databases().into_iter().next()
    }

    /// That one, and after it the copies that the gremlin works in.
    pub fn databases(&self) -> Vec<String> {
        let Ok(notebook) = fs::read_to_string(self.dir.path().join(".gremlin/pipeline.json")) else { return Vec::new() };
        let notebook: serde_json::Value = serde_json::from_str(&notebook).unwrap();
        let Some(word) = notebook["word"].as_str().filter(|word| !word.is_empty()) else { return Vec::new() };
        let sql = "SELECT datname::text FROM pg_database WHERE shobj_description(oid, 'pg_database') = $1 ORDER BY length(datname)";
        let mark = format!("Made by Pipe Gremlin, which can throw it away at any moment. {word}");
        self.admin().query(sql, &[&mark]).unwrap().iter().map(|row| row.get(0)).collect()
    }

    pub fn inside(&self) -> postgres::Client {
        Address::parse(&self.server).unwrap().connect(Some(&self.database().unwrap())).unwrap()
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        for name in self.databases().into_iter().chain(self.extra.clone()) {
            let _ = self.admin().batch_execute(&format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"));
        }
    }
}

pub fn run(runner: &Arc<Runner>, request: RunRequest) -> RunState {
    runner.execute(runner.plan(&request).unwrap()).unwrap()
}

pub fn all() -> RunRequest {
    RunRequest::default()
}

pub fn only(node: &str) -> RunRequest {
    RunRequest { node: Some(node.into()), ..all() }
}

pub fn state(runner: &Runner, id: &str) -> NodeState {
    runner.states().remove(id).unwrap_or_else(|| panic!("{id} isn't there"))
}

/// "name < its parents", for every machine.
pub fn web(project: &Project) -> Vec<String> {
    let name = |id: &String| project.node(id).unwrap().name.clone();
    let line = |node: &gremlin::project::Node| format!("{} < {}", node.name, node.parents.iter().map(name).collect::<Vec<_>>().join(" "));
    project.nodes.iter().map(line).collect()
}

pub fn statuses(runner: &Runner) -> BTreeMap<String, Status> {
    runner.states().into_iter().map(|(id, state)| (id, state.status)).collect()
}

pub const PSQL: &str = "psql -qX -v ON_ERROR_STOP=1 \"$TARGET_DB\"";

pub fn shop() -> Option<Lab> {
    let yml = format!(
        "steps:
  - {{name: tables, run: '{PSQL} -f tables.sql', once: true}}
  - {{name: load, run: '{PSQL} -f load.sql', from: SQL Server}}
  - {{name: silver, run: '{PSQL} -f silver.sql'}}
  - {{name: marts, run: '{PSQL} -f marts.sql'}}
checks:
  silver.orders:
    id: [unique, not_null]
    customer: {{relationships: silver.customers.id}}
  marts.sales:
    total: not_null
"
    );
    lab(
        &yml,
        &[
            (
                "tables.sql",
                "CREATE SCHEMA bronze; CREATE SCHEMA silver; CREATE SCHEMA marts;
                 CREATE TABLE bronze.orders (id int, customer int, amount text);
                 CREATE TABLE bronze.customers (id int, name text);
                 CREATE TABLE silver.orders (id int, customer int, amount numeric);
                 CREATE TABLE silver.customers (id int, name text);
                 COMMENT ON TABLE silver.orders IS 'Clean orders';",
            ),
            (
                "load.sql",
                "TRUNCATE bronze.orders, bronze.customers;
                 INSERT INTO bronze.customers SELECT i, 'c' || i FROM generate_series(1, 10) i;
                 INSERT INTO bronze.orders SELECT i, i % 10 + 1, (i * 2)::text FROM generate_series(1, 100) i;",
            ),
            (
                "silver.sql",
                "TRUNCATE silver.orders; INSERT INTO silver.orders SELECT id, customer, amount::numeric FROM bronze.orders;
                 TRUNCATE silver.customers; INSERT INTO silver.customers SELECT * FROM bronze.customers;",
            ),
            (
                "marts.sql",
                "CREATE OR REPLACE VIEW marts.sales AS SELECT c.name, sum(o.amount) AS total
                 FROM silver.orders o JOIN silver.customers c ON c.id = o.customer GROUP BY 1;",
            ),
        ],
    )
}

/// Opens a project and runs it. Everything has to work.
pub fn ready(lab: &Lab) -> Arc<Runner> {
    let runner = lab.open();
    run(&runner, all());
    assert!(statuses(&runner).values().all(|status| *status == Status::Built), "{:#?}", runner.states());
    runner
}

pub fn request(node: &str, attacks: &[&str]) -> RaidRequest {
    RaidRequest { node: node.into(), attacks: attacks.iter().map(|a| a.to_string()).collect() }
}

/// Lets the gremlin do everything it can think of, or only these.
pub fn raid(runner: &Arc<Runner>, node: &str, attacks: &[&str]) -> Vec<Report> {
    let done = runner.clone().plan_attack(&request(node, attacks), None).unwrap()().unwrap();
    assert_eq!((done.done, done.stopped, done.running), (done.total, false, false), "{node}");
    runner.reports(node).0
}

pub fn refused(runner: &Arc<Runner>, node: &str, attacks: &[&str]) -> String {
    let raid = runner.clone().plan_attack(&request(node, attacks), None);
    format!("{:#}", raid.and_then(|raid| raid()).map(|_| ()).expect_err("it should have been refused"))
}

pub fn after<'a>(reports: &'a [Report], attack: &str) -> &'a Report {
    reports.iter().find(|r| r.attack.id == attack).unwrap_or_else(|| panic!("{attack} wasn't tried"))
}

/// "TooLate: unique on silver.orders > marts.sales", for every attack.
pub fn verdicts(project: &Project, reports: &[Report]) -> BTreeMap<String, String> {
    let name = |id: &String| project.node(id).unwrap().name.clone();
    let line = |report: &Report| {
        let who = report.verdict.alarms.iter().map(|alarm| match (&alarm.check, &alarm.step) {
            (Some(check), _) => {
                let node = project.node(&alarm.node).unwrap();
                format!(" {} on {}", node.checks.iter().find(|c| c.id == *check).unwrap().name, node.name)
            }
            (None, Some(step)) => format!(" step {step}"),
            (None, None) if alarm.node == report.node => format!(" Postgres on {}", name(&alarm.node)),
            (None, None) => format!(" {} can't be built", name(&alarm.node)),
        });
        let who: Vec<String> = who.collect();
        let mut reached: Vec<String> = report.verdict.reached.iter().map(name).collect();
        reached.sort();
        let reached = if reached.is_empty() { String::new() } else { format!(" > {}", reached.join(" ")) };
        format!("{:?}:{}{reached}", report.verdict.outcome, who.join(","))
    };
    reports.iter().map(|report| (report.attack.id.clone(), line(report))).collect()
}

pub fn same(found: BTreeMap<String, String>, wanted: &[(&str, &str)]) {
    let wanted: BTreeMap<String, String> = wanted.iter().map(|(id, verdict)| (id.to_string(), verdict.to_string())).collect();
    assert_eq!(found, wanted, "{found:#?}");
}

/// The databases that belong to this project, without the part of the name that they all have.
pub fn databases(lab: &Lab) -> Vec<String> {
    let base = lab.database().unwrap();
    let rows = lab.admin().query("SELECT datname::text FROM pg_database WHERE starts_with(datname, $1) ORDER BY 1", &[&base]).unwrap();
    rows.iter().map(|row| row.get::<_, String>(0)[base.len()..].to_string()).collect()
}

/// Waits until something in this copy is asleep. With good data, nothing in there sleeps at all.
pub fn until_it_sleeps(lab: &Lab, copy: &str) {
    let asleep = "SELECT count(*) FROM pg_stat_activity WHERE datname = $1 AND wait_event = 'PgSleep'";
    let (mut admin, name, start) = (lab.admin(), lab.database().unwrap() + copy, Instant::now());
    while admin.query_one(asleep, &[&name]).unwrap().get::<_, i64>(0) == 0 {
        assert!(start.elapsed() < Duration::from_secs(180), "It never got there");
        thread::sleep(Duration::from_millis(10));
    }
}

pub fn gremlin(lab: &Lab, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_gremlin"));
    command.args(args).arg(lab.dir.path());
    command
}

/// How the command ended, and what it said.
pub fn says(lab: &Lab, args: &[&str]) -> (i32, String) {
    let output = gremlin(lab, args).output().unwrap();
    (output.status.code().unwrap(), String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr))
}

/// The shop, with a silver step that changes everything at once or nothing at all.
pub fn neat() -> Option<Lab> {
    let lab = shop()?;
    let silver = fs::read_to_string(lab.dir.path().join("silver.sql")).unwrap();
    lab.write("silver.sql", &format!("BEGIN; {silver} COMMIT;"));
    Some(lab)
}

/// The example that's in this repository. It needs Python with psycopg.
pub fn cafe() -> Option<Lab> {
    let server = env::var("GREMLIN_TEST_DB").ok()?;
    let psycopg = Command::new("python3").args(["-c", "import psycopg"]).output().is_ok_and(|out| out.status.success());
    if !psycopg {
        assert!(env::var_os("CI").is_none(), "CI has to try the example");
        eprintln!("Skipped: python3 has no psycopg, and the example needs that.");
        return None;
    }
    let lab = Lab { dir: TempDir::new().unwrap(), server, extra: Vec::new() };
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/harbour-cafe");
    let hidden = |name: &std::ffi::OsStr| name.to_string_lossy().starts_with('.');
    for file in walkdir::WalkDir::new(&from).into_iter().filter_entry(|e| e.depth() == 0 || !hidden(e.file_name())).flatten() {
        let place = file.path().strip_prefix(&from).unwrap();
        if file.file_type().is_file() && file.path().extension().is_none_or(|end| end != "pyc") {
            lab.write(place.to_str().unwrap(), &fs::read_to_string(file.path()).unwrap());
        }
    }
    lab.write(".env", &format!("GREMLIN_DB={}\n", lab.server));
    Some(lab)
}
