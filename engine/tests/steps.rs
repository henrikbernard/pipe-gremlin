//! Pipelines of someone's own code, on a real Postgres. The server comes from GREMLIN_TEST_DB, which "make check"
//! sets to a throwaway one. Without it, these tests say so and do nothing.
#![cfg(unix)]

use std::{
    collections::BTreeMap,
    env, fs,
    path::Path,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use gremlin::{
    floor::{CheckStatus, Factory, NodeState, RunRequest, RunState, Status},
    postgres::Address,
    project::{Kind, Project},
    runner::Runner,
};
use tempfile::TempDir;

/// A project in a folder of its own, and the databases that belong to it.
struct Lab {
    dir: TempDir,
    server: String,
    extra: Vec<String>,
}

fn lab(yml: &str, files: &[(&str, &str)]) -> Option<Lab> {
    let Ok(server) = env::var("GREMLIN_TEST_DB") else {
        assert!(env::var_os("CI").is_none(), "There has to be a Postgres in CI");
        eprintln!("Skipped: GREMLIN_TEST_DB isn't set. \"make check\" does that.");
        return None;
    };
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
    fn write(&self, path: &str, text: &str) {
        let path = self.dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn change(&self, path: &str, old: &str, new: &str) {
        let text = fs::read_to_string(self.dir.path().join(path)).unwrap();
        assert!(text.contains(old), "{old}");
        self.write(path, &text.replace(old, new));
    }

    fn open(&self) -> Arc<Runner> {
        Arc::new(Runner::open(self.dir.path()).unwrap())
    }

    fn admin(&self) -> postgres::Client {
        Address::parse(&self.server).unwrap().connect(None).unwrap()
    }

    /// The database that Gremlin made for this project.
    fn database(&self) -> Option<String> {
        let notebook = fs::read_to_string(self.dir.path().join(".gremlin/pipeline.json")).ok()?;
        let word = serde_json::from_str::<serde_json::Value>(&notebook).unwrap()["word"].as_str()?.to_string();
        let sql = "SELECT datname::text, shobj_description(oid, 'pg_database') FROM pg_database";
        let all = self.admin().query(sql, &[]).unwrap();
        let ours = all.iter().find(|row| row.get::<_, Option<String>>(1).is_some_and(|about| !word.is_empty() && about.ends_with(&word)));
        ours.map(|row| row.get(0))
    }

    fn inside(&self) -> postgres::Client {
        Address::parse(&self.server).unwrap().connect(Some(&self.database().unwrap())).unwrap()
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        for name in self.database().into_iter().chain(self.extra.clone()) {
            let _ = self.admin().batch_execute(&format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"));
        }
    }
}

fn run(runner: &Arc<Runner>, request: RunRequest) -> RunState {
    runner.execute(runner.plan(&request).unwrap()).unwrap()
}

fn all() -> RunRequest {
    RunRequest::default()
}

fn only(node: &str) -> RunRequest {
    RunRequest { node: Some(node.into()), ..all() }
}

fn state(runner: &Runner, id: &str) -> NodeState {
    runner.states().remove(id).unwrap_or_else(|| panic!("{id} isn't there"))
}

/// "name < its parents", for every machine.
fn web(project: &Project) -> Vec<String> {
    let name = |id: &String| project.node(id).unwrap().name.clone();
    let line = |node: &gremlin::project::Node| format!("{} < {}", node.name, node.parents.iter().map(name).collect::<Vec<_>>().join(" "));
    project.nodes.iter().map(line).collect()
}

fn statuses(runner: &Runner) -> BTreeMap<String, Status> {
    runner.states().into_iter().map(|(id, state)| (id, state.status)).collect()
}

const PSQL: &str = "psql -qX -v ON_ERROR_STOP=1 \"$TARGET_DB\"";

fn shop() -> Option<Lab> {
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

#[test]
fn finds_out_what_every_step_made_and_from_what() {
    let Some(lab) = shop() else { return };
    let runner = lab.open();
    assert_eq!(web(&runner.project()), ["tables < ", "SQL Server < ", "load < SQL Server", "silver < load", "marts < silver"]);

    let done = run(&runner, all());
    assert_eq!((done.total, done.done, done.stopped), (4, 4, false));
    let project = runner.project();
    let mut found = web(&project);
    found.sort();
    let wanted = [
        "SQL Server < ",
        "bronze.customers < SQL Server",
        "bronze.orders < SQL Server",
        "marts.sales < silver.customers silver.orders",
        "silver.customers < bronze.customers",
        "silver.orders < bronze.orders",
    ];
    assert_eq!(found, wanted);
    let orders = project.node("table.silver.orders").unwrap();
    assert_eq!((orders.kind, orders.group.as_deref(), orders.description.as_str()), (Kind::Table, Some("silver"), "Clean orders"));
    assert_eq!(orders.makers.iter().map(|maker| maker.step.as_str()).collect::<Vec<_>>(), ["tables", "silver"]);
    assert_eq!(project.node("table.marts.sales").unwrap().kind, Kind::View);

    let orders = state(&runner, "table.silver.orders");
    assert_eq!((orders.status, orders.rows), (Status::Built, Some(100)));
    assert!(orders.checks.values().all(|check| check.status == CheckStatus::Passed) && orders.checks.len() == 3);
    assert_eq!(state(&runner, "table.marts.sales").rows, Some(10));
    assert_eq!(state(&runner, "origin.SQL Server").status, Status::Built);

    // Whoever opens it again sees the same, without running anything.
    let before = (web(&project), statuses(&runner));
    drop(runner);
    let runner = lab.open();
    assert_eq!((web(&runner.project()), statuses(&runner)), before);
}

#[test]
fn only_brings_in_data_when_asked() {
    let Some(lab) = shop() else { return };
    let runner = lab.open();
    run(&runner, all());
    let steps = |request: RunRequest| {
        let mut names: Vec<String> = runner.plan(&request).unwrap().names().into_iter().collect();
        names.sort();
        names.join(" ")
    };
    assert_eq!(steps(all()), "marts silver");
    assert_eq!(steps(RunRequest { load: true, ..all() }), "load marts silver");
    assert_eq!(steps(RunRequest { full_refresh: true, ..all() }), "load marts silver tables");
    assert_eq!(steps(only("origin.SQL Server")), "load");
    assert_eq!(steps(only("table.silver.orders")), "silver");
    assert_eq!(steps(RunRequest { downstream: true, ..only("table.bronze.orders") }), "load marts silver");

    lab.change("load.sql", "generate_series(1, 100)", "generate_series(1, 60)");
    assert_eq!(steps(all()), "load marts silver");
    run(&runner, all());
    assert_eq!(state(&runner, "table.silver.orders").rows, Some(60));

    // Its tables are there already, so this takes a new database.
    lab.change("tables.sql", "id int, name text", "id int, name varchar(20)");
    let refused = runner.plan(&only("table.silver.orders")).err().unwrap().to_string();
    assert!(refused.contains("tables has changed"), "{refused}");
    assert_eq!(steps(all()), "load marts silver tables");
    run(&runner, all());
    let kind = "SELECT data_type FROM information_schema.columns WHERE table_schema = 'silver' AND table_name = 'customers' AND column_name = 'name'";
    assert_eq!(lab.inside().query_one(kind, &[]).unwrap().get::<_, String>(0), "character varying");
}

#[test]
fn a_step_that_fails_stops_the_rest_and_says_why() {
    let Some(lab) = shop() else { return };
    let runner = lab.open();
    run(&runner, all());
    lab.change("silver.sql", "amount::numeric", "(amount || 'x')::numeric");
    run(&runner, all());
    let orders = state(&runner, "table.silver.orders");
    let why = orders.message.unwrap();
    assert_eq!(orders.status, Status::Error);
    assert!(why.contains("invalid input syntax for type numeric") && why.ends_with("The command ended with code 3."), "{why}");
    let sales = state(&runner, "table.marts.sales");
    assert_eq!((sales.status, sales.message.as_deref()), (Status::Skipped, Some("Waiting for silver")));
    assert_eq!(state(&runner, "table.bronze.orders").status, Status::Built);

    lab.change("silver.sql", "(amount || 'x')::numeric", "amount::numeric");
    assert!(runner.reload().unwrap());
    run(&runner, all());
    assert!(statuses(&runner).values().all(|status| *status == Status::Built));
}

#[test]
fn a_check_that_fails_stops_the_rest_unless_it_only_warns() {
    let Some(lab) = shop() else { return };
    lab.change("load.sql", "i % 10 + 1", "i % 10 + 2");
    let runner = lab.open();
    run(&runner, all());
    let orders = state(&runner, "table.silver.orders");
    let bad = orders.checks.iter().find(|(id, _)| id.contains("relationships")).unwrap();
    assert_eq!((orders.status, bad.1.status, bad.1.failures, bad.1.stops), (Status::Built, CheckStatus::Failed, Some(10), true));
    assert_eq!(state(&runner, "step.marts").message.as_deref(), Some("Waiting for silver.orders"));
    let rows = runner.failing_rows("table.silver.orders", bad.0, 5).unwrap();
    assert_eq!((rows.rows.len(), rows.more, rows.columns[1].name.as_str()), (5, true, "customer"));
    assert!(rows.rows.iter().all(|row| row[1].as_deref() == Some("11")));

    lab.change("gremlin.yml", "{relationships: silver.customers.id}", "{relationships: {to: silver.customers, field: id, severity: warn}}");
    run(&runner, all());
    let orders = state(&runner, "table.silver.orders");
    assert!(orders.checks.values().any(|check| check.status == CheckStatus::Failed && !check.stops));
    assert_eq!(state(&runner, "table.marts.sales").status, Status::Built);
}

#[test]
fn a_check_waits_for_everything_that_it_looks_at() {
    // On the first run, customers is still empty when orders is there.
    let yml = format!(
        "steps:
  - {{name: tables, run: '{PSQL} -f tables.sql', once: true}}
  - {{name: orders, run: '{PSQL} -c \"insert into orders select i, i from generate_series(1, 5) i\"'}}
  - {{name: customers, run: '{PSQL} -c \"insert into customers select i from generate_series(1, 5) i\"'}}
checks:
  orders: {{customer: {{relationships: customers.id}}}}
  big.sql: orders
  gone: {{id: unique}}
"
    );
    let files = [
        ("tables.sql", "create table orders (id int, customer int); create table customers (id int);"),
        ("big.sql", "select * from orders where id > 5;\n"),
    ];
    let Some(lab) = lab(&yml, &files) else { return };
    let runner = lab.open();
    run(&runner, all());
    let orders = state(&runner, "table.public.orders");
    assert!(orders.checks.len() == 2 && orders.checks.values().all(|check| check.status == CheckStatus::Passed), "{orders:?}");
    // Nobody makes this one, and that has to be said.
    let gone = state(&runner, "table.public.gone");
    assert_eq!(gone.status, Status::Error);
    assert!(gone.message.unwrap().contains("no step makes it"));
}

#[test]
fn a_load_that_fails_is_not_done() {
    let Some(lab) = shop() else { return };
    let runner = lab.open();
    run(&runner, all());
    // This setting isn't part of the code, so the step itself stays the same.
    lab.change("gremlin.yml", "-f load.sql", "-f load.sql -f \"$EXTRA\"");
    let env = fs::read_to_string(lab.dir.path().join(".env")).unwrap();
    lab.write(".env", &format!("{env}EXTRA=/dev/null\n"));
    run(&runner, all());
    assert_eq!(state(&runner, "table.silver.orders").rows, Some(100));
    lab.write(".env", &format!("{env}EXTRA=gone.sql\n"));
    run(&runner, RunRequest { load: true, ..all() });
    assert_eq!(state(&runner, "table.bronze.orders").status, Status::Error);
    // Nothing in the project changed, but nobody should go on with what that left behind.
    drop(runner);
    let runner = lab.open();
    run(&runner, all());
    assert_eq!(state(&runner, "table.bronze.orders").status, Status::Error);
    assert_eq!(state(&runner, "table.silver.orders").status, Status::Skipped);
    lab.write(".env", &format!("{env}EXTRA=/dev/null\n"));
    run(&runner, all());
    assert!(statuses(&runner).values().all(|status| *status == Status::Built), "{:?}", statuses(&runner));
}

#[test]
fn raw_data_with_something_wrong_stays_wrong() {
    let Some(lab) = shop() else { return };
    let runner = lab.open();
    run(&runner, all());
    // A new check on something that isn't loaded again.
    lab.change("gremlin.yml", "checks:\n", "checks:\n  bronze.orders:\n    amount: {accepted_values: [2]}\n");
    for _ in 0..2 {
        run(&runner, all());
        let orders = state(&runner, "table.bronze.orders");
        assert_eq!(orders.checks.values().map(|check| check.status).collect::<Vec<_>>(), [CheckStatus::Failed]);
        let silver = state(&runner, "table.silver.orders");
        assert_eq!((silver.status, silver.message.as_deref()), (Status::Skipped, Some("Waiting for bronze.orders")));
    }
    lab.change("gremlin.yml", "accepted_values: [2]", "not_null: {severity: warn}");
    run(&runner, all());
    assert!(statuses(&runner).values().all(|status| *status == Status::Built), "{:?}", statuses(&runner));
}

#[test]
fn a_setup_that_fails_halfway_starts_over() {
    let yml =
        format!("steps: [{{name: tables, run: '{PSQL} -f one.sql -f two.sql', once: true}}, {{name: fill, run: '{PSQL} -f fill.sql'}}]\n");
    let files = [("one.sql", "CREATE TABLE a (id int);"), ("two.sql", "SELECT oops;"), ("fill.sql", "INSERT INTO a VALUES (1);")];
    let Some(lab) = lab(&yml, &files) else { return };
    let runner = lab.open();
    for _ in 0..2 {
        run(&runner, all());
        let why = state(&runner, "step.tables").message.unwrap();
        assert!(why.contains("oops") && !why.contains("already exists"), "{why}");
    }
    lab.write("two.sql", "CREATE TABLE b (id int);");
    run(&runner, all());
    assert_eq!(statuses(&runner), [("table.public.a".into(), Status::Built), ("table.public.b".into(), Status::Built)].into());
    assert_eq!(state(&runner, "table.public.a").rows, Some(1));
}

#[test]
fn notices_changes_that_leave_the_rows_alone() {
    let rename = "DO $$ BEGIN IF EXISTS (SELECT 1 FROM information_schema.columns WHERE table_name = 'a' AND column_name = 'old')
                  THEN ALTER TABLE a RENAME COLUMN old TO new; END IF; END $$;";
    let yml = format!("steps: [{{name: make, run: '{PSQL} -f make.sql', once: true}}, {{name: rename, run: '{PSQL} -f rename.sql'}}]\n");
    let Some(lab) = lab(&yml, &[("make.sql", "CREATE TABLE a (old int);"), ("rename.sql", rename)]) else { return };
    let runner = lab.open();
    run(&runner, all());
    let makers =
        |runner: &Runner| runner.project().node("table.public.a").unwrap().makers.iter().map(|m| m.step.clone()).collect::<Vec<_>>();
    assert_eq!(makers(&runner), ["make", "rename"]);
}

#[test]
fn a_check_waits_for_the_pieces_of_a_table() {
    let yml = format!(
        "steps:
  - {{name: tables, run: '{PSQL} -f tables.sql', once: true}}
  - {{name: sales, run: '{PSQL} -c \"truncate sales; insert into sales values (1), (2)\"'}}
  - {{name: days, run: '{PSQL} -c \"truncate days; insert into days values (1), (2)\"'}}
checks:
  sales:
    day: {{relationships: days.day}}
"
    );
    let tables = "CREATE TABLE sales (day int); CREATE TABLE days (day int) PARTITION BY LIST (day);
                  CREATE TABLE days_1 PARTITION OF days FOR VALUES IN (1); CREATE TABLE days_2 PARTITION OF days FOR VALUES IN (2);";
    let Some(lab) = lab(&yml, &[("tables.sql", tables)]) else { return };
    let runner = lab.open();
    for _ in 0..2 {
        run(&runner, all());
        assert!(statuses(&runner).values().all(|status| *status == Status::Built), "{:?}", statuses(&runner));
        assert!(state(&runner, "table.public.sales").checks.values().all(|check| check.status == CheckStatus::Passed));
    }
}

#[test]
fn a_check_never_keeps_an_answer_about_something_else() {
    let yml = format!(
        "steps:
  - {{name: base, run: '{PSQL} -f base.sql', once: true}}
  - {{name: other, run: '{PSQL} -f \"$OTHER\"'}}
checks:
  a:
    id: {{relationships: b.id}}
"
    );
    let base = "CREATE TABLE a (id int); CREATE TABLE b (id int); INSERT INTO a VALUES (1); INSERT INTO b VALUES (1);";
    let files = [
        ("base.sql", base),
        ("nothing", "SELECT 1;"),
        ("half", "DELETE FROM b; SELECT oops;"),
        ("back", "INSERT INTO b VALUES (1);"),
        ("drop", "DROP TABLE b;"),
    ];
    let Some(lab) = lab(&yml, &files) else { return };
    let env = fs::read_to_string(lab.dir.path().join(".env")).unwrap();
    let other = |file: &str| lab.write(".env", &format!("{env}OTHER={file}\n"));
    let runner = {
        other("nothing");
        lab.open()
    };
    let check = || state(&runner, "table.public.a").checks.into_values().next().unwrap().status;
    run(&runner, all());
    assert_eq!(check(), CheckStatus::Passed);
    // It fails, but what it did stays.
    other("half");
    run(&runner, all());
    assert_eq!(check(), CheckStatus::Waiting);
    other("nothing");
    run(&runner, all());
    assert_eq!(check(), CheckStatus::Failed);
    other("back");
    run(&runner, all());
    assert_eq!(check(), CheckStatus::Failed, "It's wrong until someone does something about it");
    lab.inside().batch_execute("DELETE FROM b; INSERT INTO b VALUES (1)").unwrap();
    other("nothing");
    run(&runner, all());
    assert_eq!(check(), CheckStatus::Passed);
    other("drop");
    run(&runner, all());
    assert_eq!(check(), CheckStatus::Error);
}

#[test]
fn half_a_table_is_not_a_table() {
    let yml = format!(
        "steps:
  - {{name: empty, run: '{PSQL} -c \"create table if not exists a (id int)\" -c \"truncate a\"'}}
  - {{name: broken, run: '{PSQL} -c \"create table if not exists made_$X (id int)\"; exit $HOW'}}
  - {{name: fill, run: '{PSQL} -c \"insert into a values (1)\"'}}
"
    );
    let Some(lab) = lab(&yml, &[]) else { return };
    let env = fs::read_to_string(lab.dir.path().join(".env")).unwrap();
    let set = |x: &str, how: u8| lab.write(".env", &format!("{env}X={x}\nHOW={how}\n"));
    set("before", 0);
    let runner = lab.open();
    run(&runner, all());
    assert_eq!(state(&runner, "table.public.a").status, Status::Built);
    set("here", 3);
    run(&runner, all());
    let a = state(&runner, "table.public.a");
    assert_eq!((a.status, a.message.as_deref()), (Status::Skipped, Some("Waiting for broken")));
    // That did make its table before it failed. Now it only sees that it's there.
    set("here", 0);
    run(&runner, all());
    assert_eq!(state(&runner, "table.public.made_here").status, Status::Built);
    assert_eq!(state(&runner, "table.public.a").rows, Some(1));
}

#[test]
fn a_check_can_only_look() {
    let yml = format!("steps: [{{name: make, run: '{PSQL} -f make.sql'}}]\nchecks:\n  sneaky.sql: a\n");
    let sneaky = "SELECT 1 WHERE false) AS x; COMMIT; CREATE TABLE sneaked (id int); SELECT * FROM (SELECT 1 WHERE false";
    let Some(lab) = lab(&yml, &[("make.sql", "CREATE TABLE IF NOT EXISTS a (id int); TRUNCATE a;"), ("sneaky.sql", sneaky)]) else {
        return;
    };
    let runner = lab.open();
    run(&runner, all());
    assert_eq!(state(&runner, "table.public.a").checks.values().next().unwrap().status, CheckStatus::Error);
    let made: Option<String> = lab.inside().query_one("SELECT to_regclass('sneaked')::text", &[]).unwrap().get(0);
    assert_eq!(made, None);
}

#[test]
fn another_postgres_takes_a_word_in_gremlin_yml() {
    let Some(lab) = lab("steps: [{name: load, run: 'psql -Xqc \"select 1\" \"$CRM_DB\"', from: CRM}]\n", &[]) else { return };
    let env = fs::read_to_string(lab.dir.path().join(".env")).unwrap();
    lab.write(".env", &format!("{env}CRM_DB={}\n", lab.server));
    let runner = lab.open();
    run(&runner, all());
    let why = state(&runner, "step.load").message.unwrap();
    assert!(why.contains("add \"uses: CRM_DB\" to this step"), "{why}");
    lab.change("gremlin.yml", "from: CRM", "from: CRM, uses: CRM_DB");
    run(&runner, all());
    assert_eq!(state(&runner, "step.load").status, Status::Built);
    lab.change("gremlin.yml", "uses: CRM_DB", "uses: PROD_DB");
    let refused = runner.plan(&all()).err().unwrap().to_string();
    assert!(refused.contains("can't use PROD_DB, because that leads to prod"), "{refused}");
}

#[test]
fn production_is_out_of_reach() {
    let Some(mut lab) = lab(
        "steps: [{name: look, run: env}, {name: pg, run: 'psql -Xqc \"create table by_default (id int)\"'}, {name: prod, run: 'psql -X \"$PROD_DB\" -c \"select 1\"'}]\n",
        &[],
    ) else {
        return;
    };
    let real = format!("real_{}", std::process::id());
    lab.admin().batch_execute(&format!("CREATE DATABASE {real}")).unwrap();
    lab.extra.push(real.clone());
    let address = Address::parse(&lab.server).unwrap();
    lab.write(
        ".env",
        &format!(
            "BUILD_DB={0}\nPROD_DB={1}\nTARGET_DB={1}\nOTHER={1}\nAPI_KEY=very-secret-key\n",
            lab.server,
            address.with_database(&real)
        ),
    );
    let runner = lab.open();
    run(&runner, all());

    let said = runner.output("step.look").unwrap().remove(0).text;
    let line = |name: &str| said.lines().find_map(|line| line.strip_prefix(&format!("{name}="))).unwrap_or_default().to_string();
    assert!(line("TARGET_DB").contains("/gremlin_lab_"), "{said}");
    for name in ["PROD_DB", "BUILD_DB", "OTHER"] {
        assert_eq!(line(name), "postgresql://gremlin-keeps-this-out-of-reach.invalid/none");
    }
    assert!(line("PGDATABASE").starts_with("gremlin_lab_"));
    assert!(!said.contains(&real), "{said}");
    // Nobody gets to see these, not even in what a program says.
    assert_eq!(line("API_KEY"), "•••");
    if let Some(password) = address.password().filter(|password| password.len() > 3 && *password != "postgres") {
        assert!(!said.contains(password));
    }
    assert!(runner.project().node("table.public.by_default").is_some());
    let prod = state(&runner, "step.prod");
    assert!(prod.status == Status::Error && prod.message.unwrap().contains("gremlin-keeps-this-out-of-reach.invalid"));
    let count = "SELECT count(*) FROM pg_class WHERE relnamespace = 'public'::regnamespace";
    assert_eq!(address.connect(Some(&real)).unwrap().query_one(count, &[]).unwrap().get::<_, i64>(0), 0);
}

#[test]
fn refuses_code_that_reads_the_real_address_by_itself() {
    let python = "from dotenv import load_dotenv\nload_dotenv( override = True )\n";
    let Some(lab) = lab("steps: [{name: go, run: 'python3 go.py'}]\n", &[("go.py", python)]) else { return };
    let env = fs::read_to_string(lab.dir.path().join(".env")).unwrap();
    lab.write(".env", &format!("{env}TARGET_DB=postgresql://boss@prod.invalid/live\n"));
    let runner = lab.open();
    run(&runner, all());
    let why = state(&runner, "step.go").message.unwrap();
    assert!(why.contains("go.py lets .env win") && why.contains("TARGET_DB"), "{why}");
    assert!(runner.output("step.go").unwrap().is_empty());
}

#[test]
fn code_can_read_the_parts_of_a_connection() {
    let Some(lab) = lab(
        "steps: [{name: go, run: 'psql -Xqc \"create table made (id int)\" \"host=$DB_HOST port=$DB_PORT dbname=$DB_NAME user=$DB_USER password=$DB_PASS\"'}]\n",
        &[],
    ) else {
        return;
    };
    lab.change(
        "gremlin.yml",
        "database: TARGET_DB",
        "database: {host: DB_HOST, port: DB_PORT, name: DB_NAME, user: DB_USER, password: DB_PASS}",
    );
    let runner = lab.open();
    run(&runner, all());
    assert_eq!(state(&runner, "table.public.made").status, Status::Built);
}

#[test]
fn can_be_stopped_halfway() {
    let yml = format!(
        "steps: [{{name: quick, run: '{PSQL} -c \"create table quick (id int)\"'}}, {{name: slow, run: '{PSQL} -c \"select pg_sleep(60)\"'}}]\n"
    );
    let Some(lab) = lab(&yml, &[]) else { return };
    let runner = lab.open();
    let start = Instant::now();
    thread::scope(|scope| {
        let plan = runner.plan(&all()).unwrap();
        let work = scope.spawn(|| runner.execute(plan).unwrap());
        while state(&runner, "step.slow").status != Status::Running {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!runner.reload().unwrap());
        runner.stop();
        assert!(work.join().unwrap().stopped);
    });
    assert!(start.elapsed() < Duration::from_secs(20));
    assert_eq!((state(&runner, "table.public.quick").status, state(&runner, "step.slow").status), (Status::Built, Status::New));
    let busy = "SELECT count(*) FROM pg_stat_activity WHERE query LIKE '%pg_sleep(60)%' AND datname = $1";
    let database = lab.database().unwrap();
    assert_eq!(lab.admin().query_one(busy, &[&database]).unwrap().get::<_, i64>(0), 0);
}

#[test]
fn stopping_leaves_no_answer_about_what_was_there_before() {
    let yml = format!(
        "steps:
  - {{name: base, run: '{PSQL} -c \"create table a (id int)\" -c \"create table b as select 1 as id\"', once: true}}
  - {{name: slow, run: '{PSQL} -f \"$SLOW\"'}}
  - {{name: fill, run: '{PSQL} -c \"truncate a; insert into a values (1)\"'}}
checks:
  a:
    id: {{relationships: b.id}}
"
    );
    let Some(lab) = lab(&yml, &[("quick", "SELECT 1;"), ("slow", "DELETE FROM b; SELECT pg_sleep(60);")]) else { return };
    let env = fs::read_to_string(lab.dir.path().join(".env")).unwrap();
    lab.write(".env", &format!("{env}SLOW=quick\n"));
    let runner = lab.open();
    run(&runner, all());
    let a = || state(&runner, "table.public.a");
    let check = || a().checks.into_values().next().unwrap().status;
    assert_eq!(check(), CheckStatus::Passed);
    lab.write(".env", &format!("{env}SLOW=slow\n"));
    thread::scope(|scope| {
        let plan = runner.plan(&all()).unwrap();
        let work = scope.spawn(|| runner.execute(plan).unwrap());
        while lab.inside().query_one("SELECT count(*) FROM b", &[]).unwrap().get::<_, i64>(0) > 0 {
            thread::sleep(Duration::from_millis(20));
        }
        runner.stop();
        assert!(work.join().unwrap().stopped);
    });
    // The step that fills it never started, so it's still there. Whether it's right is another question.
    assert_eq!((a().status, a().rows, check()), (Status::Built, Some(1), CheckStatus::Waiting));
}

#[test]
fn looking_at_a_table_is_not_a_step_that_reads_it() {
    let yml = format!(
        "steps:
  - {{name: first, run: '{PSQL} -c \"create table a as select 1 as id\" -c \"create table b as select 2 as id\"', once: true}}
  - {{name: second, run: 'sleep 1; {PSQL} -c \"create table if not exists c (id int)\" -f more.sql'}}
"
    );
    // The program says nothing about where it reads.
    let Some(lab) = lab(&yml, &[("more.sql", "\\set t b\ntruncate c; insert into c select * from :t;")]) else { return };
    let runner = lab.open();
    run(&runner, all());
    assert!(web(&runner.project()).contains(&"c < b".to_string()), "{:?}", web(&runner.project()));
    thread::scope(|scope| {
        let plan = runner.plan(&all()).unwrap();
        let work = scope.spawn(|| runner.execute(plan).unwrap());
        while !work.is_finished() {
            runner.rows("table.public.a", 10).unwrap();
            runner.columns("table.public.a").unwrap();
            thread::sleep(Duration::from_millis(20));
        }
    });
    assert!(web(&runner.project()).contains(&"c < b".to_string()), "{:?}", web(&runner.project()));
}

#[test]
fn starts_over_when_its_database_is_gone_but_never_touches_another_one() {
    let Some(mut lab) = shop() else { return };
    let runner = lab.open();
    run(&runner, all());
    let name = lab.database().unwrap();
    lab.admin().batch_execute(&format!("DROP DATABASE \"{name}\" WITH (FORCE)")).unwrap();
    run(&runner, all());
    assert!(statuses(&runner).values().all(|status| *status == Status::Built));

    // From a copy of this computer that's busy in there.
    drop(runner);
    let mut other = lab.inside();
    let notebook = lab.dir.path().join(".gremlin/pipeline.json");
    let ours = fs::read(&notebook).unwrap();
    fs::remove_file(&notebook).unwrap();
    let runner = lab.open();
    let refused = runner.execute(runner.plan(&all()).unwrap()).unwrap_err().to_string();
    assert!(refused.contains("Something else is working in"), "{refused}");
    assert!(other.simple_query("SELECT 1").is_ok());
    drop((runner, other));
    fs::write(&notebook, ours).unwrap();

    // Someone else's, with the same name by accident.
    lab.admin().batch_execute(&format!("DROP DATABASE \"{name}\" WITH (FORCE)")).unwrap();
    lab.admin().batch_execute(&format!("CREATE DATABASE \"{name}\"")).unwrap();
    lab.extra.push(name.clone());
    let refused = Runner::open(lab.dir.path()).err().unwrap().to_string();
    assert!(refused.contains("Gremlin didn't make it"), "{refused}");
}

#[test]
fn only_one_gremlin_at_a_time() {
    let Some(lab) = shop() else { return };
    let runner = lab.open();
    let refused = Runner::open(lab.dir.path()).err().unwrap().to_string();
    assert!(refused.contains("Another Gremlin"), "{refused}");
    drop(runner);
    lab.open();
}

#[test]
fn shows_the_code_the_rows_and_the_columns() {
    let Some(lab) = shop() else { return };
    let runner = lab.open();
    run(&runner, all());
    let labels = |id: &str| runner.code(id).unwrap().into_iter().map(|code| code.label).collect::<Vec<_>>();
    assert_eq!(labels("table.silver.orders"), ["silver.sql", "tables.sql", "Command"]);
    assert_eq!(labels("table.marts.sales"), ["marts.sql", "As Postgres reads it", "Command"]);
    let rows = runner.rows("table.marts.sales", 3).unwrap();
    assert_eq!((rows.columns.len(), rows.rows.len(), rows.more), (2, 3, true));
    let columns = runner.columns("table.bronze.orders").unwrap();
    let texts = |row: &Vec<Option<String>>| row.iter().map(|cell| cell.clone().unwrap_or_default()).collect::<Vec<_>>().join("|");
    assert_eq!(
        columns.iter().map(texts).collect::<Vec<_>>(),
        ["id|integer|1|100|100|0", "customer|integer|1|10|10|0", "amount|text|10|98|100|0"]
    );
    assert!(runner.rows("origin.SQL Server", 3).is_err());
}

#[test]
fn understands_partitions_materialized_views_and_new_versions() {
    let yml = format!(
        "steps:
  - {{name: raw, run: '{PSQL} -f raw.sql', once: true}}
  - {{name: swap, run: '{PSQL} -f swap.sql'}}
  - {{name: show, run: '{PSQL} -f show.sql'}}
"
    );
    let files = [
        (
            "raw.sql",
            "create table events (id int, day date) partition by range (day);
             create table events_1 partition of events for values from ('2026-01-01') to ('2026-02-01');
             create table events_2 partition of events for values from ('2026-02-01') to ('2026-03-01');
             insert into events select i, date '2026-01-01' + i from generate_series(0, 50) i;",
        ),
        (
            "swap.sql",
            "begin; create table days_new as select day, count(*) as n from events group by 1;
             drop table if exists days cascade; alter table days_new rename to days; commit;",
        ),
        ("show.sql", "create materialized view busy as select * from days where n > 0;"),
    ];
    let Some(lab) = lab(&yml, &files) else { return };
    let runner = lab.open();
    for _ in 0..2 {
        run(&runner, all());
        assert_eq!(web(&runner.project()), ["events < ", "days < events", "busy < days"]);
        let rows = |id: &str| state(&runner, id).rows;
        assert_eq!([rows("table.public.events"), rows("table.public.days"), rows("table.public.busy")], [Some(51); 3]);
    }
}

#[test]
fn the_example_works() {
    let Ok(server) = env::var("GREMLIN_TEST_DB") else { return };
    let psycopg = std::process::Command::new("python3").args(["-c", "import psycopg"]).output().is_ok_and(|out| out.status.success());
    if !psycopg {
        assert!(env::var_os("CI").is_none(), "CI has to try the example");
        eprintln!("Skipped: python3 has no psycopg, and the example needs that.");
        return;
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
    let runner = lab.open();
    run(&runner, all());
    assert!(statuses(&runner).values().all(|status| *status == Status::Built), "{:?}", runner.states());
    let project = runner.project();
    assert_eq!(project.node("table.silver.sales").unwrap().parents, ["table.bronze.sales", "table.silver.products"]);
    let checks: Vec<CheckStatus> = runner.states().values().flat_map(|state| state.checks.values().map(|check| check.status)).collect();
    // Two cards belong to nobody any more. That's how the example is meant to be.
    assert_eq!((checks.len(), checks.iter().filter(|status| **status != CheckStatus::Passed).count()), (10, 1));
}
