//! dbt as one step of a pipeline, between steps of someone's own. That's on a real Postgres, with the real dbt. AGENTS.md says how to get
//! those. Without them, these tests say so and do nothing.
#![cfg(unix)]

mod lab;

use std::{collections::BTreeMap, fs, process::Command, thread};

use gremlin::{
    floor::{CheckStatus, Factory, RunRequest, Status},
    postgres::Address,
    project::{Kind, Way},
    runner::Runner,
};
use lab::{
    Lab, PSQL, Shelf, after, all, databases, dbt, gremlin, only, raid, ready, refused, request, run, same, state, until_it_sleeps,
    verdicts, web,
};

const FILES: [(&str, &str); 13] = [
    (
        "tables.sql",
        "CREATE SCHEMA raw; CREATE SCHEMA reports;
         CREATE TABLE raw.orders (id int, customer_id int, amount numeric, status text);
         CREATE TABLE raw.customers (id int, name text);
         CREATE TABLE raw.prices (order_id int, price numeric);
         CREATE TABLE reports.daily (customer_id int, total numeric);",
    ),
    (
        "load.sql",
        "TRUNCATE raw.orders, raw.customers, raw.prices;
         INSERT INTO raw.orders SELECT i, i % 10, i, CASE WHEN i % 4 = 0 THEN 'open' ELSE 'paid' END FROM generate_series(1, 100) i;
         INSERT INTO raw.customers SELECT i, 'c' || i FROM generate_series(0, 9) i;
         INSERT INTO raw.prices SELECT i, i * 2 FROM generate_series(1, 50) i;",
    ),
    ("report.sql", "BEGIN; TRUNCATE reports.daily; INSERT INTO reports.daily SELECT customer_id, total FROM shop.revenue; COMMIT;"),
    (
        "transform/dbt_project.yml",
        "name: shop
version: '1.0'
profile: shop
models: {shop: {+materialized: table, staging: {+materialized: view}}}
",
    ),
    (
        "transform/profiles.yml",
        "shop:
  target: dev
  outputs:
    dev:
      type: postgres
      host: \"{{ env_var('WAREHOUSE_HOST') }}\"
      port: 5432
      user: boss
      password: \"{{ env_var('WAREHOUSE_PASSWORD') }}\"
      dbname: live
      schema: shop
      threads: 4
",
    ),
    (
        "transform/models/sources.yml",
        "sources:
  - name: bronze
    schema: raw
    tables:
      - name: orders
        description: Straight from the till.
        columns: [{name: id, description: The number on the receipt., data_tests: [unique]}]
      - name: clients
        identifier: customers
      - name: unused
",
    ),
    (
        "transform/models/schema.yml",
        "models:
  - name: stg_orders
    description: Every order, once.
    columns: [{name: id, data_tests: [not_null]}]
  - name: revenue
    columns: [{name: customer_id, data_tests: [unique]}]
exposures:
  - {name: board, type: dashboard, owner: {name: Someone}, depends_on: [ref('revenue')]}
",
    ),
    ("transform/models/staging/stg_orders.sql", "select id, customer_id, amount, status from {{ source('bronze', 'orders') }}"),
    ("transform/models/staging/stg_customers.sql", "select id, name from {{ source('bronze', 'clients') }}"),
    ("transform/models/only_big.sql", "{{ config(materialized='ephemeral') }} select * from {{ ref('stg_orders') }} where amount > 90"),
    ("transform/models/big.sql", "select id, amount from {{ ref('only_big') }}"),
    (
        "transform/models/revenue.sql",
        "select o.customer_id, sum(o.amount)::int as total from {{ ref('stg_orders') }} o
         join {{ ref('stg_customers') }} c on c.id = o.customer_id group by 1",
    ),
    // dbt has never heard of this raw table, and Postgres doesn't care about capitals.
    (
        "transform/models/margins.sql",
        "select o.id, o.amount - p.price as margin from {{ ref('stg_orders') }} o join RAW.Prices p on p.order_id = o.id",
    ),
];

fn yml() -> String {
    format!(
        "steps:
  - {{name: tables, run: '{PSQL} -f tables.sql', once: true}}
  - {{name: load, run: '{PSQL} -f load.sql', from: SQL Server}}
  - {{name: models, dbt: transform}}
  - {{name: report, run: '{PSQL} -f report.sql'}}
checks:
  raw.orders: {{id: not_null}}
  shop.revenue: {{total: not_null}}
"
    )
}

/// Scripts bring in the raw data and read what comes out, and dbt does what's in between.
fn shop() -> Option<Lab> {
    dbt()?;
    lab::lab(&yml(), &FILES)
}

fn checks(runner: &Runner, id: &str) -> BTreeMap<String, CheckStatus> {
    let project = runner.project();
    let node = project.node(id).unwrap();
    let states = state(runner, id).checks;
    node.checks.iter().map(|check| (check.name.clone(), states.get(&check.id).map_or(CheckStatus::Waiting, |state| state.status))).collect()
}

/// "status: message", for everything that isn't fine.
fn trouble(runner: &Runner) -> BTreeMap<String, String> {
    let bad = runner.states().into_iter().filter(|(_, state)| state.status != Status::Built);
    bad.map(|(id, state)| (id, format!("{:?}: {}", state.status, state.message.unwrap_or_default()))).collect()
}

fn count(lab: &Lab, sql: &str) -> i64 {
    lab.inside().query_one(sql, &[]).unwrap().get(0)
}

#[test]
fn dbt_goes_on_with_what_a_step_brings_in() {
    let Some(lab) = shop() else { return };
    let runner = lab.open();
    let project = runner.project();
    assert_eq!((project.way, project.name.as_str(), project.notices.len()), (Way::Own, "Lab", 0), "{:?}", project.notices);
    // Until it has run, all there is to know about a script is what it comes after. dbt says more.
    assert_eq!(
        web(&project),
        [
            "tables < ",
            "SQL Server < ",
            "load < SQL Server",
            "raw.customers < load",
            "raw.orders < load",
            "stg_customers < raw.customers",
            "stg_orders < raw.orders",
            "revenue < stg_orders stg_customers",
            "board < revenue",
            "only_big < stg_orders",
            "big < only_big",
            "margins < stg_orders",
            "report < revenue big margins",
        ]
    );
    let run = |request| run(&runner, request);
    run(all());
    assert_eq!(trouble(&runner), BTreeMap::new());
    let project = runner.project();
    assert_eq!(
        web(&project),
        [
            "SQL Server < ",
            "raw.customers < SQL Server",
            "raw.orders < SQL Server",
            "raw.prices < SQL Server",
            "stg_customers < raw.customers",
            "stg_orders < raw.orders",
            "revenue < stg_orders stg_customers",
            "reports.daily < revenue",
            "board < revenue",
            "only_big < stg_orders",
            "big < only_big",
            // Postgres saw that dbt read this one, and only the SQL of the model says what for.
            "margins < stg_orders raw.prices",
        ]
    );
    assert!(project.notices.is_empty(), "{:?}", project.notices);

    // One machine, with what both know about it.
    let orders = project.node("table.raw.orders").unwrap();
    assert_eq!((orders.kind, orders.name.as_str(), orders.breakable), (Kind::Table, "raw.orders", true));
    assert_eq!((orders.description.as_str(), orders.columns["id"].as_str()), ("Straight from the till.", "The number on the receipt."));
    let makers = |id: &str| project.node(id).unwrap().makers.iter().map(|maker| maker.step.clone()).collect::<Vec<_>>();
    assert_eq!((makers("table.raw.orders"), makers("table.shop.revenue")), (vec!["tables".into(), "load".into()], vec!["models".into()]));
    let revenue = project.node("table.shop.revenue").unwrap();
    assert_eq!((revenue.makers[0].run.as_str(), revenue.breakable), ("dbt build --project-dir transform", false));
    assert_eq!(revenue.file.as_deref(), Some("transform/models/revenue.sql"));
    let passed = |all: &[&str]| all.iter().map(|name| (name.to_string(), CheckStatus::Passed)).collect::<BTreeMap<_, _>>();
    assert_eq!(checks(&runner, "table.raw.orders"), passed(&["not_null", "unique"]));
    assert_eq!(checks(&runner, "table.shop.revenue"), passed(&["not_null", "unique"]));
    let labels = |id: &str| runner.code(id).unwrap().into_iter().map(|code| code.label).collect::<Vec<_>>();
    assert_eq!(labels("table.shop.revenue"), ["As written", "As it ran the last time"]);
    assert_eq!(labels("table.raw.orders"), ["load.sql", "tables.sql", "Command"]);
    // What dbt says is with everything that it makes, and nowhere else.
    let said = |id: &str| runner.output(id).unwrap().into_iter().map(|code| code.label).collect::<Vec<_>>();
    assert_eq!((said("table.shop.big"), said("table.raw.orders")), (vec!["models".to_string()], vec!["tables".into(), "load".into()]));

    // The load rests now, and everything else runs every time.
    let before = state(&runner, "table.raw.orders").finished_at;
    assert_eq!(run(all()).total, 2);
    assert_eq!((trouble(&runner), state(&runner, "table.raw.orders").finished_at), (BTreeMap::new(), before));
    // Nothing is different for anyone who opens it again.
    let drawn = format!("{:?}", runner.project());
    drop(runner);
    let runner = lab.open();
    assert_eq!((format!("{:?}", runner.project()), trouble(&runner)), (drawn, BTreeMap::new()));
}

#[test]
fn a_part_of_it_can_run_by_itself() {
    let Some(lab) = shop() else { return };
    lab.write(
        "transform/models/events.sql",
        "{{ config(materialized='incremental') }} select id, status from {{ ref('stg_orders') }}
         {% if is_incremental() %} where id > (select max(id) from {{ this }}) {% endif %}",
    );
    let runner = ready(&lab);
    let total = |request: RunRequest| run(&runner, request).total;
    let seen = |id: &str| state(&runner, id).finished_at.unwrap();
    let everything = ["raw.orders", "shop.stg_orders", "shop.revenue", "shop.big", "shop.events", "reports.daily"];
    // Seconds are all there is, so nothing can happen twice in one.
    let again = |request: RunRequest, steps: usize| {
        let before = everything.map(|name| seen(&format!("table.{name}")));
        std::thread::sleep(std::time::Duration::from_millis(1100));
        assert_eq!(total(request), steps);
        assert_eq!(trouble(&runner), BTreeMap::new());
        let now = everything.map(|name| seen(&format!("table.{name}")));
        everything
            .into_iter()
            .zip(before.into_iter().zip(now))
            .filter(|(_, (then, now))| then != now)
            .map(|(name, _)| name)
            .collect::<Vec<_>>()
    };
    // Only this model, because everything before it is fine. No script has to run for that.
    assert_eq!(again(only("table.shop.revenue"), 1), ["shop.revenue"]);
    assert_eq!(again(only("table.reports.daily"), 1), ["reports.daily"]);
    // dbt has a check for this one, so it gets a turn as well. It builds nothing.
    assert_eq!(again(only("table.raw.orders"), 2), ["raw.orders"]);
    assert_eq!(checks(&runner, "table.raw.orders").into_values().collect::<Vec<_>>(), [CheckStatus::Passed, CheckStatus::Passed]);
    // A script does everything that it can. So this one also brought in the orders, and nobody has checked those since.
    assert_eq!(again(only("table.raw.prices"), 1), ["raw.orders"]);
    let unique = || checks(&runner, "table.raw.orders")["unique"];
    assert_eq!(unique(), CheckStatus::Waiting);
    assert_eq!(again(only("table.shop.revenue"), 1), ["shop.stg_orders", "shop.revenue"]);
    assert_eq!(unique(), CheckStatus::Passed);
    let onward = |id: &str| RunRequest { downstream: true, ..only(id) };
    assert_eq!(again(onward("table.shop.revenue"), 2), ["shop.revenue", "reports.daily"]);
    assert_eq!(again(onward("table.raw.orders"), 3), everything);

    // From scratch is a new database for the scripts, and dbt has a way of its own for a model.
    let anew = |request: RunRequest| RunRequest { full_refresh: true, ..request };
    lab.inside().batch_execute("UPDATE shop.events SET status = 'edited'").unwrap();
    let edited = || count(&lab, "SELECT count(*) FROM shop.events WHERE status = 'edited'");
    run(&runner, only("table.shop.events"));
    assert_eq!(edited(), 100);
    run(&runner, anew(only("table.shop.events")));
    assert_eq!((edited(), count(&lab, "SELECT count(*) FROM shop.events")), (0, 100));
    let why = |request: RunRequest| format!("{:#}", runner.plan(&request).map(drop).unwrap_err());
    assert!(why(anew(only("table.raw.orders"))).contains("Only the whole pipeline can start from scratch"));
    assert_eq!(total(anew(all())), 4);
    assert_eq!(trouble(&runner), BTreeMap::new());
}

/// dbt tests a table when it builds. By the time that a later step empties it, for example, nobody wants to hear about it any more.
#[test]
fn what_dbt_said_stands_until_it_builds_again() {
    let Some(lab) = shop() else { return };
    lab.change("report.sql", "COMMIT;", "UPDATE raw.orders SET status = 'done' WHERE id < 10; COMMIT;");
    // It has the same name as the step.
    lab.write("transform/models/models.sql", "select 1 as id");
    let runner = ready(&lab);
    let passed = BTreeMap::from(["not_null", "unique"].map(|name| (name.to_string(), CheckStatus::Passed)));
    assert_eq!(checks(&runner, "table.raw.orders"), passed);
    let note = "dbt tests raw.orders, shop.stg_orders before the step report changes them, and not again after that. \
                What has to be right at the end needs a check in gremlin.yml.";
    assert_eq!(runner.project().notices, [note]);
    // An attack doesn't say either that those never got their turn.
    let reports = raid(&runner, "table.raw.customers", &["lost"]);
    same(verdicts(&runner.project(), &reports), &[("lost", "Missed: > board reports.daily")]);
    assert_eq!(after(&reports, "lost").verdict.waiting, []);
    drop(runner);

    let run = |select: &str| {
        let output = gremlin(&lab, &["run", "--select", select]).output().unwrap();
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let text = run("load");
    assert!(text.contains("raw.orders") && text.contains(", 0 failed, 1 waits for the step models."), "{text}");
    let text = run("step.models");
    assert!(text.contains("revenue") && text.contains("5 checks passed, 0 failed."), "{text}");
    let text = run("models");
    assert!(!text.contains("revenue") && text.contains("0 checks passed, 0 failed."), "{text}");
}

#[test]
fn whatever_goes_wrong_stops_what_comes_after_it() {
    let Some(lab) = shop() else { return };
    let runner = ready(&lab);
    let load = || RunRequest { load: true, ..all() };
    let waits = |culprit: &str, names: &[&str]| {
        let mut all: BTreeMap<String, String> =
            names.iter().map(|id| (id.to_string(), format!("Skipped: Waiting for {culprit}"))).collect();
        all.extend(trouble(&runner).into_iter().filter(|(id, _)| !names.contains(&id.as_str())));
        assert_eq!(trouble(&runner), all);
        trouble(&runner).len() - names.len()
    };
    let models = ["table.shop.big", "table.shop.margins", "table.shop.revenue", "table.shop.stg_customers", "table.shop.stg_orders"];
    let rest = ["exposure.shop.board", "model.shop.only_big", "table.reports.daily"];
    let every: Vec<&str> = models.into_iter().chain(rest).collect();

    // A check in gremlin.yml looks right after the load, so dbt never starts.
    let fine = lab.text("load.sql");
    lab.write("load.sql", &format!("{fine} INSERT INTO raw.orders VALUES (NULL, 1, 1, 'paid');"));
    run(&runner, load());
    assert_eq!(waits("raw.orders", &every), 0);
    // This one belongs to dbt, and that builds nothing on top of it. The customers have nothing to do with it.
    lab.write("load.sql", &format!("{fine} INSERT INTO raw.orders VALUES (1, 1, 1, 'paid');"));
    run(&runner, load());
    let most: Vec<&str> = every.iter().copied().filter(|id| *id != "table.shop.stg_customers").collect();
    assert_eq!(waits("raw.orders", &most), 0);
    assert_eq!(checks(&runner, "table.raw.orders")["unique"], CheckStatus::Failed);
    // What's in there is from the last run, so an answer about that says nothing about this one.
    assert_eq!(checks(&runner, "table.shop.revenue").into_values().collect::<Vec<_>>(), [CheckStatus::Waiting, CheckStatus::Waiting]);
    lab.write("load.sql", &fine);
    run(&runner, load());
    assert_eq!(trouble(&runner), BTreeMap::new());

    // The script after dbt waits for all of it, as it would after "dbt build && ./report".
    lab.change("transform/models/big.sql", "select id", "select 1 / 0 as id");
    run(&runner, all());
    assert_eq!(waits("big", &["table.reports.daily"]), 1);
    assert!(trouble(&runner)["table.shop.big"].contains("division by zero"), "{:?}", trouble(&runner));
    // When dbt can't even read its project, nobody can open the pipeline.
    lab.change("transform/models/big.sql", "ref('only_big')", "ref('nothing')");
    let why = format!("{:#}", runner.plan(&all()).map(drop).unwrap_err());
    assert!(why.contains("dbt can't read this project") && why.contains("nothing"), "{why}");
}

#[test]
fn says_which_raw_table_nobody_brings_in() {
    let Some(lab) = shop() else { return };
    lab.change("transform/models/sources.yml", "      - name: unused\n", "      - name: unused\n      - name: shops\n");
    lab.write("transform/models/places.sql", "select * from {{ source('bronze', 'shops') }}");
    let runner = lab.open();
    // Until the scripts have run, it can still turn up.
    let project = runner.project();
    assert!(project.node("table.raw.shops").unwrap().error.is_none() && project.node("table.raw.unused").is_none());
    run(&runner, all());
    let why = trouble(&runner);
    let error = "Error: dbt needs this table, but no step makes it. Add one to gremlin.yml that does, before the step models.";
    assert_eq!(why["table.raw.shops"], error);
    assert!(why["table.shop.places"].contains("raw.shops\" does not exist"), "{why:?}");
    assert_eq!(why.len(), 3, "{why:?}");
    lab.change("tables.sql", "CREATE TABLE raw.prices", "CREATE TABLE raw.shops AS SELECT 1 AS id; CREATE TABLE raw.prices");
    run(&runner, all());
    assert_eq!(trouble(&runner), BTreeMap::new());
    assert_eq!(
        web(&runner.project()).iter().filter(|line| line.contains("raw.shops")).collect::<Vec<_>>(),
        ["raw.shops < ", "places < raw.shops"]
    );
}

#[test]
fn the_gremlin_goes_through_scripts_and_models() {
    let Some(lab) = shop() else { return };
    let runner = ready(&lab);
    let before = format!("{:?}", runner.states());
    let orders = "table.raw.orders";
    let reports = raid(&runner, orders, &["twice", "empty:id", "empty:customer_id", "wild:id", "gone:status"]);
    same(
        verdicts(&runner.project(), &reports),
        &[
            // This one belongs to dbt, and the other one is in gremlin.yml.
            ("twice", "Caught: unique on raw.orders"),
            ("empty:id", "Caught: not_null on raw.orders"),
            // The script after dbt works with whatever dbt makes of it.
            ("empty:customer_id", "Missed: > board reports.daily"),
            ("wild:id", "Missed: > margins"),
            ("gone:status", "Caught: Postgres on raw.orders"),
        ],
    );
    let waiting = |attack: &str| after(&reports, attack).verdict.waiting.iter().map(|(node, _)| node.clone()).collect::<Vec<_>>();
    assert_eq!(waiting("twice"), ["table.shop.stg_orders"]);
    // dbt never got its turn.
    assert_eq!(waiting("empty:id"), [orders, "table.shop.stg_orders"]);
    let advice = runner.details(orders, "empty:customer_id").unwrap().advice.unwrap();
    assert_eq!((advice.text.as_str(), advice.file.as_deref()), ("Check that customer_id is never empty.", Some("gremlin.yml")));
    // dbt doesn't know this table, and still it matters.
    same(
        verdicts(&runner.project(), &raid(&runner, "table.raw.prices", &["lost", "gone:price"])),
        &[("lost", "Missed: > margins"), ("gone:price", "Caught: margins can't be built")],
    );
    let advice = runner.details("table.raw.prices", "gone:price").unwrap().advice;
    assert!(advice.is_none(), "{advice:?}");
    assert_eq!((databases(&lab), format!("{:?}", runner.states())), (vec![String::new()], before));
    assert_eq!(refused(&runner, "table.shop.revenue", &[]), "The gremlin only breaks raw data. revenue is made from it.");
    assert_eq!(refused(&runner, "table.reports.daily", &[]), "The gremlin only breaks raw data. reports.daily is made from it.");

    // Something in dbt has changed, but that has nothing to do with the prices.
    lab.change("transform/models/big.sql", "id, amount", "id, amount + 1 as amount");
    assert_eq!(refused(&runner, orders, &["lost"]), "big has changed. Run the factory first, so the gremlin works with the new version.");
    let again = |node: &str, attack: &str| {
        let reports = raid(&runner, node, &[attack]);
        assert!(!after(&reports, attack).outdated);
        verdicts(&runner.project(), &reports).remove(attack).unwrap()
    };
    assert_eq!(again("table.raw.prices", "lost"), "Missed: > margins");
    run(&runner, only("table.shop.big"));
    assert_eq!(again(orders, "wild:id"), "Missed: > margins");
}

const TABLES: &str = "CREATE SCHEMA raw; CREATE SCHEMA silver; CREATE SCHEMA reports;
    CREATE TABLE raw.orders (id int, customer_id int, amount numeric);
    CREATE TABLE raw.customers (id int, name text);
    CREATE TABLE raw.shops (id int, name text);
    CREATE TABLE reports.daily (name text, total numeric);";

const LOAD: &str = "TRUNCATE raw.orders, raw.customers, raw.shops;
    INSERT INTO raw.orders SELECT i, i % 10, i FROM generate_series(1, 100) i;
    INSERT INTO raw.shops SELECT i, 's' || i FROM generate_series(1, 5) i;
    INSERT INTO raw.customers SELECT i, 'c' || i FROM generate_series(0, 9) i;";

#[test]
fn what_a_step_takes_away_comes_back_in_a_trial() {
    if dbt().is_none() {
        return;
    }
    let yml = format!(
        "steps:
  - {{name: tables, run: '{PSQL} -f tables.sql', once: true}}
  - {{name: load, run: '{PSQL} -f load.sql', from: SQL Server}}
  - {{name: clean, run: '{PSQL} -f clean.sql'}}
  - {{name: models, dbt: transform}}
  - {{name: report, run: '{PSQL} -f report.sql'}}
"
    );
    let files = [
        ("tables.sql", TABLES),
        ("load.sql", LOAD),
        // Every view of dbt's on these goes away with them, whichever raw table it's about.
        (
            "clean.sql",
            "BEGIN; DROP TABLE IF EXISTS silver.orders, silver.customers CASCADE; CREATE TABLE silver.orders AS SELECT * FROM raw.orders;
             CREATE TABLE silver.customers AS SELECT * FROM raw.customers; COMMIT;",
        ),
        (
            "report.sql",
            "BEGIN; TRUNCATE reports.daily; INSERT INTO reports.daily
             SELECT p.name, r.total FROM shop.revenue r JOIN shop.people p ON p.id = r.customer_id; COMMIT;",
        ),
        FILES[3],
        FILES[4],
        (
            "transform/models/schema.yml",
            "sources:
  - {name: silver, tables: [{name: orders, columns: [{name: id, data_tests: [unique]}]}, {name: customers}]}
  - {name: raw, tables: [{name: shops, columns: [{name: id, data_tests: [unique]}]}]}
exposures:
  - {name: map, type: dashboard, owner: {name: Someone}, depends_on: [\"source('raw', 'shops')\"]}
",
        ),
        ("transform/models/people.sql", "{{ config(materialized='view') }} select id, name from {{ source('silver', 'customers') }}"),
        ("transform/models/revenue.sql", "select customer_id, sum(amount) as total from {{ source('silver', 'orders') }} group by 1"),
        (
            "transform/models/events.sql",
            "{{ config(materialized='incremental') }} select id from {{ source('silver', 'orders') }}
             {% if is_incremental() %} where id > (select max(id) from {{ this }}) {% endif %}",
        ),
    ];
    let Some(lab) = lab::lab(&yml, &files) else { return };
    let runner = ready(&lab);
    let orders = "table.raw.orders";
    same(
        verdicts(&runner.project(), &raid(&runner, orders, &["twice", "empty:customer_id"])),
        &[("twice", "Caught: unique on silver.orders"), ("empty:customer_id", "Missed: > reports.daily")],
    );
    let anew = "I let dbt build incremental tables from scratch every time. In real life events keeps the rows it already has, so an attack can do less there, or stay longer.";
    assert_eq!(runner.reports(orders).1, [anew]);
    // Nothing gets in between here.
    same(
        verdicts(&runner.project(), &raid(&runner, "table.raw.shops", &["twice", "lost"])),
        &[("twice", "TooLate: unique on raw.shops > map"), ("lost", "Missed: > map")],
    );
    let advice = runner.details("table.raw.shops", "twice").unwrap().advice.unwrap();
    assert!(advice.text.starts_with("map reads raw.shops itself, so no check can keep broken data away from it."), "{}", advice.text);
}

#[test]
fn dbt_can_come_before_the_data() {
    if dbt().is_none() {
        return;
    }
    let yml = format!(
        "steps:
  - {{name: tables, run: '{PSQL} -f tables.sql', once: true}}
  - {{name: models, dbt: transform}}
  - {{name: load, run: '{PSQL} -f load.sql', from: SQL Server}}
  - {{name: report, run: '{PSQL} -f report.sql'}}
"
    );
    let files = [
        ("tables.sql", TABLES),
        ("load.sql", LOAD),
        ("report.sql", "BEGIN; TRUNCATE reports.daily; INSERT INTO reports.daily SELECT name, 1 FROM raw.customers; COMMIT;"),
        FILES[3],
        FILES[4],
        ("transform/models/sources.yml", "sources: [{name: raw, tables: [{name: orders}, {name: customers}]}]"),
        ("transform/models/revenue.sql", "select customer_id, sum(amount) as total from {{ source('raw', 'orders') }} group by 1"),
        ("transform/models/people.sql", "{{ config(materialized='view') }} select id, name from {{ source('raw', 'customers') }}"),
    ];
    let Some(lab) = lab::lab(&yml, &files) else { return };
    let runner = ready(&lab);
    // It works with what the last run brought in.
    let rows = |id: &str| state(&runner, id).rows;
    assert_eq!((rows("table.shop.revenue"), rows("table.shop.people")), (Some(0), Some(10)));
    run(&runner, all());
    assert_eq!(rows("table.shop.revenue"), Some(10));
    assert!(web(&runner.project()).contains(&"revenue < raw.orders".into()), "{:?}", web(&runner.project()));
    assert_eq!(
        refused(&runner, "table.raw.orders", &["lost"]),
        "Nothing that runs after raw.orders came in does anything with it, so I can't tell what an attack does. The step models works with raw.orders before the new data is in there. That only gets to revenue in the next run."
    );
    // A view doesn't wait for anyone.
    let reports = raid(&runner, "table.raw.customers", &["lost"]);
    same(verdicts(&runner.project(), &reports), &[("lost", "Missed: > people reports.daily")]);
}

#[test]
fn admits_when_it_cannot_tell_what_dbt_does_with_a_table() {
    let Some(lab) = shop() else { return };
    // The number is in the SQL that dbt runs, and not where it came from.
    let sql = "{% if execute %} select {{ run_query('select count(*) from raw.prices').rows[0][0] }} as n {% endif %}";
    lab.write("transform/models/margins.sql", sql);
    let runner = ready(&lab);
    let why = || refused(&runner, "table.raw.prices", &["lost"]);
    let vague = "dbt reads raw.prices, but it doesn't say what comes of that. So I can't tell what an attack does.";
    assert_eq!((why().as_str(), state(&runner, "table.shop.margins").rows), (vague, Some(1)));
    // With a dashboard on it as well, there's something to see, but maybe not everything.
    let (sources, boards) = (lab.text("transform/models/sources.yml"), lab.text("transform/models/schema.yml"));
    lab.change("transform/models/sources.yml", "- name: unused", "- name: prices");
    let list = "exposures:\n  - {name: list, type: dashboard, owner: {name: Someone}, depends_on: [\"source('bronze', 'prices')\"]}";
    lab.change("transform/models/schema.yml", "exposures:", list);
    run(&runner, all());
    same(verdicts(&runner.project(), &raid(&runner, "table.raw.prices", &["lost"])), &[("lost", "Missed: > list")]);
    let more = "dbt doesn't say everything that it uses raw.prices for, so an attack can do more than I see.";
    assert_eq!(runner.reports("table.raw.prices").1, [more]);
    // Without a fresh start, dbt would now keep looking for a dashboard that's gone.
    lab.write("transform/models/sources.yml", &sources);
    lab.write("transform/models/schema.yml", &boards);
    // One model that uses it the normal way doesn't say anything about another one.
    lab.write("transform/models/margins.sql", "select price from raw.prices");
    lab.write("transform/models/top.sql", "select {{ top() }} as price");
    let sql = "{% if execute %}{{ return(run_query('select max(price) from raw.prices').rows[0][0]) }}{% endif %}{{ return(0) }}";
    lab.write("transform/macros/top.sql", &format!("{{% macro top() %}}{sql}{{% endmacro %}}"));
    run(&runner, all());
    same(verdicts(&runner.project(), &raid(&runner, "table.raw.prices", &["lost"])), &[("lost", "Missed: > margins")]);
    assert_eq!((runner.reports("table.raw.prices").1, state(&runner, "table.shop.top").rows), (vec![more.to_string()], Some(1)));
    // dbt does say which tables a hook reads, but not what it makes.
    fs::remove_file(lab.dir.path().join("transform/models/margins.sql")).unwrap();
    lab.change("transform/dbt_project.yml", "profile: shop", "profile: shop\non-run-end: '{{ remember() }}'");
    let sql = "create table if not exists shop.seen as select count(*) as n from raw.prices";
    lab.write("transform/macros/remember.sql", &format!("{{% macro remember() %}} {sql} {{% endmacro %}}"));
    run(&runner, all());
    assert!(web(&runner.project()).contains(&"on-run-end < raw.prices".into()), "{:?}", web(&runner.project()));
    assert_eq!(why(), vague);
}

/// Gremlin doesn't see every way to start dbt. Then dbt finds no profile, also not the one in someone's home folder that leads to a real
/// database.
#[test]
fn a_start_that_nobody_sees_never_gets_to_the_real_database() {
    let (Some(lab), Some(mut shelf), Some(program)) = (shop(), Shelf::new(), dbt()) else { return };
    let mut real = shelf.database("real");
    let at = Address::parse(&lab.server).unwrap();
    let login = |name: &str| at.setting(name).unwrap_or("''").to_string();
    lab.write(
        "home/.dbt/profiles.yml",
        &format!(
            "shop: {{target: dev, outputs: {{dev: {{type: postgres, host: {}, port: {}, user: {}, password: {}, dbname: {}, schema: oops, threads: 1}}}}}}\n",
            at.host(),
            at.port(),
            login("user"),
            login("password"),
            shelf.made[0]
        ),
    );
    let home = lab.dir.path().join("home");
    lab.write("build.sh", "exec \"$TOOL\" build --project-dir transform --exclude margins\n");
    lab.change("gremlin.yml", "dbt: transform", "run: sh build.sh");
    lab.write(".env", &format!("{}TOOL={program}\n", lab.text(".env")));
    let mut got_in = || real.query_one("SELECT count(*) FROM pg_namespace WHERE nspname = 'oops'", &[]).unwrap().get::<_, i64>(0) == 1;

    let output = gremlin(&lab, &["run"]).env("HOME", &home).output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
    let why = "It started dbt, and Gremlin doesn't let that near the database in profiles.yml. Use a step with \"dbt: transform\" instead of \"run\".";
    assert!(output.status.code() == Some(1) && text.contains(why), "{text}");
    assert!(!got_in(), "{text}");
    // By itself, that same script does get in.
    let alone = Command::new("sh").arg("build.sh").current_dir(lab.dir.path()).env("HOME", &home).env("TOOL", program).output().unwrap();
    assert!(got_in(), "{alone:?}");
}

#[test]
fn a_raid_stops_when_any_part_of_it_changes() {
    let Some(lab) = shop() else { return };
    // Only broken data makes it slow.
    lab.write("transform/models/nap.sql", "select id, pg_sleep(4) is null as slept from {{ ref('stg_orders') }} where customer_id is null");
    let runner = ready(&lab);
    let orders = "table.raw.orders";
    let during = |change: &dyn Fn()| {
        thread::scope(|scope| {
            let raid = runner.clone().plan_attack(&request(orders, &["empty:customer_id"]), None).unwrap();
            let work = scope.spawn(|| raid().map(drop).map_err(|why| why.to_string()));
            until_it_sleeps(&lab, "_trial");
            change();
            work.join().unwrap()
        })
    };
    // Nobody asked for a trial of this one, and dbt says that it makes no difference.
    assert_eq!(during(&|| lab.write("transform/models/other.sql", "select 1 as one")), Ok(()));
    let why = "The project changed while the gremlin was busy, so it stopped. Let it loose again.";
    assert_eq!(during(&|| lab.change("transform/models/revenue.sql", "sum(o.amount)", "sum(o.amount) + 1")), Err(why.into()));
    run(&runner, all());
    // dbt doesn't write in this one, so it was someone else.
    let why = "The step report changed while the gremlin was busy, so it stopped. Run the factory and let it loose again.";
    assert_eq!(during(&|| lab.change("report.sql", "customer_id, total", "customer_id, total + 1")), Err(why.into()));
    assert_eq!(databases(&lab), [""]);
}
