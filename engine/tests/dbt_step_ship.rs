//! Releases of a pipeline with dbt as one of its steps, with the real dbt. dbt_step.rs says what these tests need.
#![cfg(unix)]

mod lab;

use std::{fs, os::unix::fs::symlink, path::Path};

use gremlin::{
    floor::Status,
    production::What,
    release::{Pad, Stage, State, Wish},
};
use lab::{
    PSQL, Shelf, dbt,
    dock::{Dock, cargo, lines, to_prod},
    ready, says, web,
};

/// What's in production before anyone releases anything: a raw table that another program fills, and an old one that only one query
/// knows about.
const THERE: &str = "CREATE SCHEMA raw; CREATE TABLE raw.shops (id int PRIMARY KEY, name text); INSERT INTO raw.shops SELECT i, 'shop ' || i FROM generate_series(0, 4) i;
    CREATE SCHEMA legacy; CREATE TABLE legacy.prices AS SELECT 1 AS shop, 2 AS factor;";

const PROFILE: &str = "till:
  target: dev
  outputs:
    dev: {type: postgres, host: \"{{ env_var('WAREHOUSE') }}\", user: me, password: \"{{ env_var('WAREHOUSE_PASSWORD') }}\", dbname: live, schema: dbt_me}
    prod: {type: postgres, host: \"{{ env_var('WAREHOUSE') }}\", user: me, password: x, dbname: live, schema: \"{{ env_var('TILL_SCHEMA', 'main') }}\"}
";

const FILES: [(&str, &str); 16] = [
    (
        "tables.sql",
        "CREATE SCHEMA IF NOT EXISTS raw; CREATE SCHEMA reports; CREATE TABLE raw.orders (id int PRIMARY KEY, shop int, amount numeric);
         CREATE TABLE reports.daily (name text, total numeric);",
    ),
    // Only the new ones, so this goes on where it was.
    (
        "load.sql",
        "INSERT INTO raw.orders SELECT i, i % 5, i FROM generate_series((SELECT coalesce(max(id), 0) + 1 FROM raw.orders), :orders) i;",
    ),
    ("report.sql", "BEGIN; TRUNCATE reports.daily; INSERT INTO reports.daily SELECT name, total FROM marts.sales; COMMIT;"),
    ("transform/profiles.yml", PROFILE),
    (
        "transform/dbt_project.yml",
        "name: till
version: '1.0'
profile: till
models: {till: {marts: {+materialized: table, +schema: marts}}}
seeds: {till: {+schema: lists}}
on-run-end: ['create table if not exists {{ target.schema }}.runs (target text)', \"insert into {{ target.schema }}.runs values ('{{ target.name }}')\"]
",
    ),
    (
        "transform/macros/generate_schema_name.sql",
        "{% macro generate_schema_name(own, node) %}
           {{ (own or target.schema) if target.name == 'prod' else target.schema ~ ('_' ~ own if own else '') }}
         {% endmacro %}",
    ),
    ("transform/packages.yml", "packages: [{local: shared}]"),
    ("transform/shared/dbt_project.yml", "name: shared\nversion: '1.0'\n"),
    ("transform/shared/macros/twice.sql", "{% macro twice(column) %}({{ column }} * 2){% endmacro %}"),
    (
        "transform/models/sources.yml",
        "sources: [{name: raw, tables: [{name: orders, columns: [{name: id, data_tests: [unique]}]}, {name: shops}]}]",
    ),
    ("transform/models/orders.sql", "select id, shop, {{ shared.twice('amount') }} as amount from {{ source('raw', 'orders') }}"),
    (
        "transform/models/marts/sales.sql",
        "select s.name, sum(o.amount * coalesce(p.factor, 1)) as total from {{ ref('orders') }} o
         join {{ source('raw', 'shops') }} s on s.id = o.shop left join legacy.prices p on p.shop = s.id group by 1",
    ),
    (
        "transform/models/marts/visits.sql",
        "{{ config(materialized='incremental') }} select id, shop from {{ ref('orders') }}
         {% if is_incremental() %} where id > (select max(id) from {{ this }}) {% endif %}",
    ),
    (
        "transform/models/marts/busy.sql",
        "{{ config(materialized='view') }} select shop, count(*) as visits from {{ ref('visits') }} group by 1",
    ),
    ("transform/seeds/areas.csv", "area,shop\nnorth,1\nsouth,2\n"),
    (
        "transform/snapshots/names.sql",
        "{% snapshot names %} {{ config(target_schema='history', strategy='check', unique_key='id', check_cols=['name']) }}
         select * from {{ source('raw', 'shops') }} {% endsnapshot %}",
    ),
];

/// Scripts bring in the orders and make the report, and dbt does what's in between.
fn till() -> Option<Dock> {
    dbt()?;
    let yml = format!(
        "steps:
  - {{name: tables, run: '{PSQL} -f tables.sql', once: true}}
  - {{name: load, run: '{PSQL} -v orders=$ORDERS -f load.sql', from: the till}}
  - {{name: models, dbt: transform}}
  - {{name: report, run: '{PSQL} -f report.sql'}}
checks:
  marts.sales: {{total: not_null}}
"
    );
    let lab = lab::lab(&yml, &FILES)?;
    let mut shelf = Shelf::new()?;
    let mut real = shelf.database("prod");
    real.batch_execute(THERE).unwrap();
    // What "dbt deps" does with a package that's in the project itself.
    fs::create_dir(lab.dir.path().join("transform/dbt_packages")).unwrap();
    symlink("../shared", lab.dir.path().join("transform/dbt_packages/shared")).unwrap();
    let pad = Pad::alone(lab.dir.path()).unwrap();
    let dock = Dock { lab, pad, real, shelf };
    settings(&dock, 100, "");
    Some(dock)
}

/// How many orders there are in the till now, and what else the settings say.
fn settings(dock: &Dock, orders: u32, more: &str) {
    let (server, _) = dock.shelf.server.rsplit_once('/').unwrap();
    let place = format!("BUILD_DB={}\nPROD_DB={server}/{}\n", dock.shelf.server, dock.shelf.made[0]);
    dock.lab.write(".env", &format!("{place}WAREHOUSE=db.internal\nWAREHOUSE_PASSWORD=x\nORDERS={orders}\n{more}\n"));
}

fn refusal(dock: &Dock) -> String {
    format!("{:#}", dock.pad.refresh(dock.pad.start().unwrap(), "prod").expect_err("it should have been refused"))
}

#[test]
fn scripts_and_models_go_to_production_and_back() {
    let Some(mut dock) = till() else { return };
    let empty = dock.all();
    let (state, entry) = dock.deploy();
    let all = [
        "history.names: New ? > 5",
        "lists.areas: New ? > 2",
        "main.orders: New ? > 100",
        "main.runs: New ? > 1",
        "marts.busy: New ? > 5",
        "marts.sales: New ? > 5",
        "marts.visits: New ? > 100",
        "raw.orders: New ? > 100",
        "reports.daily: New ? > 5",
    ];
    assert_eq!((lines(&state), entry.number), (all.map(String::from).to_vec(), 1), "{state:#?}");
    // One of the shops has other prices.
    let daily = "SELECT string_agg(name || ' ' || total, ', ' ORDER BY name) FROM reports.daily WHERE name < 'shop 2'";
    assert_eq!(
        (dock.ask(daily), dock.ask("SELECT string_agg(target, ' ') FROM main.runs")),
        ("shop 0 2100, shop 1 3880".into(), "prod".into())
    );

    let others = "CREATE SCHEMA team; CREATE VIEW team.best AS SELECT name FROM marts.sales WHERE total < 2400;
        GRANT SELECT ON marts.sales, team.best TO pg_monitor;
        UPDATE raw.shops SET name = 'Corner' WHERE id = 2;";
    dock.real.batch_execute(others).unwrap();
    settings(&dock, 110, "");
    let before = dock.all();
    // The next version isn't finished yet, and what someone installed is gone.
    dock.lab.write("transform/models/marts/sales.sql", "select {{ nothing that works");
    dock.lab.write("transform/models/marts/next.sql", "select 1 as id");
    dock.lab.write("transform/seeds/next.csv", "id\n1\n");
    dock.lab.write("report.sql", "this isn't even SQL");
    fs::remove_dir_all(dock.lab.dir.path().join("transform/dbt_packages")).unwrap();
    let (state, entry) = dock.refresh();
    let changed = [
        "history.names: Changed 5 > 6 -1 +2",
        "main.runs: Changed 1 > 2 -0 +1",
        "marts.sales: Changed 5 > 5 -5 +5",
        "marts.visits: Changed 100 > 110 -0 +10",
        "raw.orders: Changed 100 > 110 -0 +10",
        "reports.daily: Changed 5 > 5 -5 +5",
    ];
    assert_eq!(lines(&state), changed, "{state:#?}");
    assert_eq!(entry.map(|entry| (entry.number, entry.version, entry.what)), Some((2, 1, What::Refresh)));
    assert_eq!(dock.ask("SELECT string_agg(name, ' ' ORDER BY name) FROM team.best"), "Corner");
    assert_eq!(dock.ask("SELECT has_table_privilege('pg_monitor', 'marts.sales', 'SELECT')"), "true");

    dock.undo().unwrap();
    assert_eq!(dock.all(), before);
    let back = "DROP SCHEMA team CASCADE; REVOKE SELECT ON marts.sales FROM pg_monitor; UPDATE raw.shops SET name = 'shop 2' WHERE id = 2";
    dock.real.batch_execute(back).unwrap();
    dock.undo().unwrap();
    assert_eq!(dock.all(), empty);
    assert!(dock.undo().unwrap_err().contains("no release"));
}

/// It means the same as in dbt. The raw data stays, because nobody knows whether that can be brought in again.
#[test]
fn a_full_refresh_is_for_the_models() {
    let Some(mut dock) = till() else { return };
    dock.lab.write(
        "transform/models/marts/log.sql",
        "{{ config(materialized='incremental', full_refresh=false) }} select id, amount from {{ ref('orders') }}
         {% if is_incremental() %} where id > (select max(id) from {{ this }}) {% endif %}",
    );
    dock.deploy();
    // Someone changed some of it by hand since.
    let edits = "UPDATE marts.visits SET shop = 9 WHERE id = 1; UPDATE marts.log SET amount = 0 WHERE id = 1;
        UPDATE raw.orders SET amount = 0 WHERE id = 2; UPDATE raw.shops SET name = 'Corner' WHERE id = 2;";
    dock.real.batch_execute(edits).unwrap();
    let whole = Wish { full_refresh: true, ..to_prod() };
    let changed = [
        "history.names: Changed 5 > 6 -1 +2",
        "main.runs: Changed 1 > 2 -0 +1",
        "marts.sales: Changed 5 > 5 -1 +1",
        "marts.visits: Changed 100 > 100 -1 +1",
        "reports.daily: Changed 5 > 5 -1 +1",
    ];
    let state = dock.rehearse(&whole);
    assert_eq!(lines(&state), changed, "{state:#?}");
    // Another program fills this one, so it's only there because production has it.
    let shops = dock.pad.release().unwrap().engine.states().remove("table.raw.shops").unwrap();
    assert_eq!((shops.status, shops.rows), (Status::Built, Some(5)));
    dock.launch();
    assert_eq!(dock.ask("SELECT concat(count(*), ' ', min(amount)) FROM marts.log"), "100 0");
}

#[test]
fn what_is_wrong_in_any_part_stays_out_of_production() {
    let Some(mut dock) = till() else { return };
    let before = dock.all();
    let test = "models: [{name: visits, columns: [{name: shop, data_tests: [{accepted_values: {values: [0, 1, 2, 3]}}]}]}]";
    dock.lab.write("transform/models/tests.yml", test);
    let state = dock.rehearse(&to_prod());
    let found = |state: &State| (state.stage, state.problems.join("\n"), state.notes.join("\n"));
    let blocked = |problems: &str, notes: &str| (Stage::Blocked, problems.to_string(), notes.to_string());
    let more = "3 more weren't built, because they need something above.";
    assert_eq!(found(&state), blocked("visits: accepted_values on shop found 1 bad rows.", more));
    // gremlin.yml can have a check on what dbt makes, and then the next step waits for that one too.
    dock.lab.write("transform/models/tests.yml", "models: []");
    dock.lab.change("gremlin.yml", "{total: not_null}", "{total: {accepted_values: [2000]}}");
    let state = dock.rehearse(&to_prod());
    let more = "2 more weren't built, because they need something above.";
    assert_eq!(found(&state), blocked("sales: accepted_values on total found 5 bad rows.", more));
    dock.lab.change("gremlin.yml", "{total: {accepted_values: [2000]}}", "{total: not_null}");
    dock.lab.change("report.sql", "SELECT name, total", "SELECT nome, total");
    let (stage, problems, _) = found(&dock.rehearse(&to_prod()));
    assert!(stage == Stage::Blocked && problems.starts_with("report can't be built.") && problems.contains("nome"), "{problems}");
    // Whatever a step does after that is up to that step. But people should know that dbt never saw it.
    dock.lab.change("report.sql", "SELECT nome, total", "SELECT name, total");
    dock.lab.change("report.sql", "COMMIT;", "UPDATE raw.orders SET amount = 0 WHERE id = 1; COMMIT;");
    let note = "dbt tests raw.orders before the step report changes it, and not again after that. What has to be right at the end needs a check in gremlin.yml.";
    assert_eq!(found(&dock.rehearse(&to_prod())), (Stage::Ready, String::new(), note.to_string()));
    assert_eq!(dock.all(), before);
}

/// The whole way, from what a script brings in to what another one makes of dbt's tables.
#[test]
fn the_gremlin_attacks_scripts_and_models_before_a_release() {
    let Some(mut dock) = till() else { return };
    for gone in ["models/marts", "snapshots", "seeds"] {
        fs::remove_dir_all(dock.lab.dir.path().join("transform").join(gone)).unwrap();
    }
    dock.lab.change("gremlin.yml", "marts.sales: {total: not_null}", "main.orders: {amount: not_null}");
    dock.lab.change("report.sql", "SELECT name, total FROM marts.sales", "SELECT shop, sum(amount) FROM main.orders GROUP BY 1");
    let state = dock.rehearse(&Wish { no_attacks: false, ..to_prod() });
    // dbt has a test for the id, and gremlin.yml has one for the amount. Nothing looks at the shop.
    let holes: Vec<&str> = state.holes.iter().map(|hole| hole.attack.as_str()).collect();
    assert_eq!((state.attacks, holes), (12, vec!["lost", "nothing", "empty:shop", "wild:shop", "wild:amount"]), "{state:#?}");
    let entry = dock.launch();
    assert_eq!((entry.attacks, entry.got_through.len()), (state.attacks, state.holes.len()));
    assert_eq!(dock.ask("SELECT concat(count(*), ' ', (SELECT count(*) FROM reports.daily)) FROM main.orders"), "100 5");
    let left = "SELECT count(*) FROM pg_database WHERE shobj_description(oid, 'pg_database') LIKE '%' || $1";
    assert_eq!(dock.lab.admin().query_one(left, &[&entry.id]).unwrap().get::<_, i64>(0), 0);
}

/// A step that tells someone about it only does that once everything is in production, also when an old version goes there again.
#[test]
fn a_version_can_come_back_and_tell_someone() {
    let Some(mut dock) = till() else { return };
    let tell = format!(
        "  - {{name: tell, run: '{PSQL} -c \"CREATE TABLE IF NOT EXISTS public.told (best text); INSERT INTO told SELECT max(name) FROM marts.sales\"', only: release}}\n"
    );
    dock.lab.change("gremlin.yml", "checks:\n", &format!("{tell}checks:\n"));
    let (state, _) = dock.deploy();
    let will = "Once this is in production, this step will run there: tell.";
    assert_eq!(state.notes, [will]);
    assert_eq!(dock.ask("SELECT string_agg(best, ' ') FROM public.told"), "shop 4");
    dock.lab.write("transform/models/marts/sales.sql", "select 'nobody' as name, 0 as total");
    dock.lab.write("transform/models/marts/extra.sql", "select 1 as id");
    fs::remove_file(dock.lab.dir.path().join("transform/models/marts/busy.sql")).unwrap();
    let (state, _) = dock.deploy();
    assert_eq!(state.notes, [will]);
    assert_eq!(state.others, ["marts.busy"]);
    let state = dock.rehearse(&Wish { from: Some(1), ..to_prod() });
    let changed = ["main.runs: Changed 2 > 3 -0 +1", "marts.sales: Changed 1 > 5", "reports.daily: Changed 1 > 5 -1 +5"];
    assert_eq!(lines(&state), changed);
    assert_eq!(state.notes, [will]);
    assert_eq!(state.others, ["marts.extra"]);
    dock.launch();
    assert_eq!(dock.ask("SELECT string_agg(best, ' ') FROM public.told"), "shop 4 nobody shop 4");
}

/// Every step uses the login of the target, so everything belongs to that one.
#[test]
fn a_role_for_dbt_is_left_out() {
    let Some(mut dock) = till() else { return };
    dock.lab.write("transform/profiles.yml", &PROFILE.replace("password: x,", "password: x, role: loader,"));
    let (state, _) = dock.deploy();
    let me = dock.ask("SELECT current_user");
    let note = format!(
        "profiles.yml says that dbt works as the role loader. In a pipeline with other steps, Gremlin doesn't do that: everything that's new here belongs to {me}."
    );
    assert_eq!(state.notes, [note]);
    let owners = "SELECT string_agg(DISTINCT relowner::regrole::text, ' ') FROM pg_class WHERE relnamespace::regnamespace::text IN ('main', 'marts', 'reports')";
    assert_eq!(dock.ask(owners), me);
}

/// Everything that profiles.yml can say, and what becomes of that in a release.
#[test]
fn dbt_uses_the_output_that_goes_with_the_target() {
    let Some(dock) = till() else { return };
    dock.deploy();
    // Nobody keeps that one, because it can have passwords in it.
    let entry = dock.pad.history("prod").unwrap().remove(0).entry;
    let kept = dock.lab.dir.path().join(format!(".gremlin/releases/{}/project/transform", entry.id));
    assert!(kept.join("dbt_packages/shared/macros/twice.sql").is_file() && !kept.join("profiles.yml").exists());

    settings(&dock, 100, "TILL_SCHEMA=other");
    let (code, why) = says(&dock.lab, &["refresh", "--target", "prod"]);
    let said = "This would now make other.orders instead of main.orders, because profiles.yml, an environment variable or dbt itself";
    assert!(code == 2 && why.contains(said), "{code}: {why}");
    settings(&dock, 100, "");
    dock.lab.write("transform/profiles.yml", &PROFILE.replace("    prod:", "    live:"));
    let why = refusal(&dock);
    let said = "The step models can't tell which output in profiles.yml goes with prod. It has: dev, live. Call one of them prod, or add";
    assert!(why.contains(said), "{why}");
    let targets = dock.pad.targets().unwrap();
    assert!(targets[0].problem.as_ref().is_some_and(|problem| problem.contains(said)), "{targets:?}");
    // With another name for the output, every schema gets another name as well.
    dock.lab.change("gremlin.yml", "marts.sales", "main_marts.sales");
    dock.lab.change("report.sql", "marts.sales", "main_marts.sales");
    dock.lab.change("gremlin.yml", "dbt: transform", "dbt: transform, target: live");
    let state = dock.rehearse(&to_prod());
    assert!(cargo(&state).contains_key("main_marts.sales"), "{state:#?}");
}

/// People often have gremlin.yml next to dbt_project.yml, and everything else around it.
#[test]
fn everything_can_be_in_one_folder() {
    if dbt().is_none() {
        return;
    }
    let yml = format!(
        "steps:
  - {{name: load, run: '{PSQL} -f sql/load.sql', from: the till}}
  - {{name: models, dbt: .}}
  - {{name: report, run: '{PSQL} -f sql/report.sql'}}
"
    );
    let files = [
        (
            "sql/load.sql",
            "CREATE SCHEMA IF NOT EXISTS raw; DROP TABLE IF EXISTS raw.orders CASCADE; CREATE TABLE raw.orders AS SELECT 1 AS id, 5 AS amount;",
        ),
        (
            "sql/report.sql",
            "DROP TABLE IF EXISTS report; CREATE TABLE report AS SELECT count(*) AS n, sum(amount) AS total FROM main.sales;",
        ),
        ("profiles.yml", PROFILE),
        ("dbt_project.yml", "name: till\nversion: '1.0'\nprofile: till\nmodels: {till: {+materialized: table}}\n"),
        ("models/sources.yml", "sources: [{name: raw, tables: [{name: orders, columns: [{name: id, data_tests: [unique]}]}]}]"),
        ("models/sales.sql", "select * from {{ source('raw', 'orders') }}"),
    ];
    let Some(lab) = lab::lab(&yml, &files) else { return };
    // In the workshop, dbt builds in another schema.
    lab.write("sql/report.sql", &lab.text("sql/report.sql").replace("main.sales", ":schema.sales"));
    lab.change("gremlin.yml", "-f sql/report.sql", "-v schema=${SCHEMA:-main} -f sql/report.sql");
    let mut shelf = Shelf::new().unwrap();
    let real = shelf.database("prod");
    let pad = Pad::alone(lab.dir.path()).unwrap();
    let dock = Dock { lab, pad, real, shelf };
    settings(&dock, 0, "SCHEMA=dbt_me");
    let runner = ready(&dock.lab);
    assert_eq!(web(&runner.project()), ["the till < ", "raw.orders < the till", "sales < raw.orders", "report < sales"]);
    drop(runner);
    settings(&dock, 0, "");
    let (state, entry) = dock.deploy();
    assert_eq!(lines(&state), ["main.sales: New ? > 1", "raw.orders: New ? > 1", "report: New ? > 1"], "{state:#?}");
    let mut kept: Vec<String> = walk(&dock.lab.dir.path().join(format!(".gremlin/releases/{}/project", entry.id)));
    kept.sort();
    let wanted = ["dbt_project.yml", "gremlin.yml", "models/sales.sql", "models/sources.yml", "sql/load.sql", "sql/report.sql"];
    assert_eq!(kept, wanted);
    dock.lab.change("sql/load.sql", "5 AS amount", "6 AS amount");
    dock.lab.write("models/sales.sql", "select 1 / 0 as id");
    let (state, _) = dock.refresh();
    assert_eq!((state.stage, lines(&state)), (Stage::Settled, vec![]), "{state:#?}");
}

/// Every file in a folder, seen from there.
fn walk(folder: &Path) -> Vec<String> {
    let inside = fs::read_dir(folder).unwrap().map(|entry| entry.unwrap());
    let found = inside.flat_map(|entry| {
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.path().is_dir() { walk(&entry.path()).into_iter().map(|more| format!("{name}/{more}")).collect() } else { vec![name] }
    });
    found.collect()
}
