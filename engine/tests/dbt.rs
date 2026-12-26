//! dbt projects on a real Postgres, with the real dbt. The server comes from GREMLIN_TEST_DB, which "make check" sets to a
//! throwaway one. dbt comes from GREMLIN_TEST_DBT, from engine/target/dbt or from the PATH. Without them, these tests say so
//! and do nothing. AGENTS.md says how to get it.
#![cfg(unix)]

mod lab;

use std::{
    collections::BTreeMap,
    env, fs,
    ops::Deref,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::Command,
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

use gremlin::{
    attack::Advice,
    floor::{CheckStatus, Factory, RunRequest, Status},
    pipeline,
    postgres::Address,
    project::Kind,
    release::Pad,
    runner::Runner,
};
use lab::{
    Lab, Shelf, after, all, databases, gremlin, only, raid, refused, request, run, same, says, state, statuses, until_it_sleeps, verdicts,
    web,
};
use tempfile::TempDir;

/// A dbt project, and the database that its raw data is in.
struct Shop {
    lab: Lab,
    shelf: Shelf,
}

impl Deref for Shop {
    type Target = Lab;

    fn deref(&self) -> &Lab {
        &self.lab
    }
}

impl Shop {
    /// Someone's own database, where the raw data is.
    fn raw(&self) -> postgres::Client {
        Address::parse(&self.shelf.server).unwrap().connect(Some(&self.shelf.made[0])).unwrap()
    }

    fn said(&self, runner: &Runner) -> String {
        runner.output("table.dbt_me_marts.revenue").unwrap().iter().map(|code| code.text.clone()).collect::<Vec<_>>().join("\n")
    }
}

fn dbt() -> Option<&'static str> {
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

const RAW: &str = "CREATE SCHEMA raw;
    CREATE TABLE raw.orders (id int PRIMARY KEY, customer_id int, amount numeric, status text);
    INSERT INTO raw.orders SELECT i, i % 10, i, CASE WHEN i % 4 = 0 THEN 'open' ELSE 'paid' END FROM generate_series(1, 100) i;
    CREATE TABLE raw.customers (id int, name text);
    INSERT INTO raw.customers SELECT i, 'c' || i FROM generate_series(0, 9) i;";

const FILES: [(&str, &str); 14] = [
    (
        "dbt_project.yml",
        "name: shop
version: '1.0'
profile: shop
models:
  shop:
    staging: {+materialized: view, +schema: staging}
    marts: {+materialized: table, +schema: marts}
on-run-end: ['create schema if not exists {{ target.schema }}; create table if not exists {{ target.schema }}.log (at timestamptz)', 'insert into {{ target.schema }}.log select now()']
",
    ),
    (
        "models/sources.yml",
        "sources:
  - name: raw
    tables:
      - name: orders
        columns: [{name: id, data_tests: [unique, not_null]}]
      - name: customers
      - name: unused
",
    ),
    (
        "models/schema.yml",
        "models:
  - name: stg_orders
    description: Every order, once.
    columns:
      - {name: id, description: The number on the receipt.}
      - name: status
        data_tests:
          - accepted_values:
              arguments: {values: [paid]}
              config: {severity: warn}
      - name: customer_id
        data_tests:
          - relationships:
              arguments: {to: ref('stg_customers'), field: id}
  - name: revenue
    columns: [{name: customer_id, data_tests: [unique]}]
unit_tests:
  - name: adds_up
    model: revenue
    given:
      - input: ref('stg_orders')
        rows: [{id: 1, customer_id: 7, amount: 5}, {id: 2, customer_id: 7, amount: 6}]
      - input: ref('stg_customers')
        rows: [{id: 7, name: A}]
    expect:
      rows: [{customer_id: 7, total: 11}]
exposures:
  - {name: board, type: dashboard, owner: {name: Someone}, depends_on: [ref('revenue')]}
",
    ),
    ("models/staging/stg_orders.sql", "select id, customer_id, amount, status from {{ source('raw', 'orders') }}"),
    ("models/staging/stg_customers.sql", "select id, name from {{ source('raw', 'customers') }}"),
    (
        "models/marts/only_big.sql",
        "{{ config(materialized='ephemeral') }} select * from {{ ref('stg_orders') }} where amount > {{ var('big', 90) }}",
    ),
    ("models/marts/big.sql", "select id, {{ cents('amount') }} as cents from {{ ref('only_big') }}"),
    (
        "models/marts/revenue.sql",
        "select o.customer_id, sum(o.amount)::int as total from {{ ref('stg_orders') }} o
         join {{ ref('stg_customers') }} c on c.id = o.customer_id group by 1",
    ),
    (
        "models/marts/events.sql",
        "{{ config(materialized='incremental', unique_key='id') }} select id, status from {{ ref('stg_orders') }}
         {% if is_incremental() %} where id > (select max(id) from {{ this }}) {% endif %}",
    ),
    ("models/marts/countries.sql", "select code, name from {{ ref('country') }}"),
    ("macros/cents.sql", "{% macro cents(column) %}({{ column }} * 100)::int{% endmacro %}"),
    ("seeds/country.csv", "code,name\nNO,Norway\nDK,Denmark\n"),
    (
        "snapshots/status.yml",
        "snapshots:
  - name: order_status
    relation: ref('stg_orders')
    config: {strategy: check, unique_key: id, check_cols: [status], schema: history}
",
    ),
    ("tests/no_negative.sql", "select * from {{ ref('stg_orders') }} where amount < 0"),
];

fn shop() -> Option<Shop> {
    dbt()?;
    let mut shelf = Shelf::new()?;
    shelf.database("raw").batch_execute(RAW).unwrap();
    let lab = Lab { dir: TempDir::new().unwrap(), server: shelf.server.clone(), extra: Vec::new() };
    let address = Address::parse(&shelf.server).unwrap();
    let password = address.password().unwrap_or_default();
    let output = format!(
        "{{type: postgres, host: '{}', port: {}, user: '{}', password: '{password}', dbname: {}, schema: dbt_me, threads: 4}}",
        address.host(),
        address.port(),
        address.setting("user").unwrap_or("postgres"),
        shelf.made[0],
    );
    lab.write("profiles.yml", &format!("shop: {{target: dev, outputs: {{dev: {output}}}}}\n"));
    lab.write(".env", &format!("GREMLIN_DB={}\n", lab.server));
    FILES.iter().for_each(|(path, text)| lab.write(path, text));
    Some(Shop { lab, shelf })
}

fn why(opened: anyhow::Result<Runner>) -> String {
    format!("{:#}", opened.map(|_| ()).expect_err("it should have been refused"))
}

/// The machines that aren't fine, and what they say.
fn trouble(runner: &Runner) -> BTreeMap<String, String> {
    let project = runner.project();
    let bad = runner.states().into_iter().filter(|(_, state)| state.status != Status::Built);
    bad.map(|(id, state)| (project.node(&id).unwrap().name.clone(), state.message.unwrap_or_else(|| format!("{:?}", state.status))))
        .collect()
}

fn list(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

#[test]
fn builds_everything_that_dbt_does_in_a_database_of_its_own() {
    let Some(shop) = shop() else { return };
    assert!(pipeline::exists(shop.dir.path()));
    let runner = shop.open();
    let wanted = [
        "big < only_big",
        "board < revenue",
        "countries < country",
        "country < ",
        "events < stg_orders",
        "on-run-end 2 < ",
        "on-run-end < ",
        "only_big < stg_orders",
        "order_status < stg_orders",
        "raw.customers < ",
        "raw.orders < ",
        "raw.unused < ",
        "revenue < stg_orders stg_customers",
        "stg_customers < raw.customers",
        "stg_orders < raw.orders",
    ];
    // Also before anything has run.
    let sorted = |runner: &Runner| {
        let mut all = web(&runner.project());
        all.sort();
        all
    };
    assert_eq!(sorted(&runner), wanted);
    assert!(statuses(&runner).values().all(|status| *status == Status::New));

    let done = run(&runner, all());
    assert_eq!((done.total, done.done, done.stopped), (2, 2, false));
    assert_eq!(trouble(&runner), list(&[("raw.unused", "New")]), "{}", shop.said(&runner));
    let project = runner.project();
    assert_eq!(project.notices, ["Nothing uses raw.unused, so Gremlin doesn't copy that."]);
    // The table that the hooks write in is there as well.
    let log = "table.dbt_me.log";
    assert_eq!((state(&runner, log).rows, project.node(log).unwrap().kind), (Some(1), Kind::Table));
    let rows = |id: &str| state(&runner, id).rows;
    assert_eq!(
        (rows("table.raw.orders"), rows("table.dbt_me_staging.stg_orders"), rows("table.dbt_me.country")),
        (Some(100), Some(100), Some(2))
    );
    assert_eq!(
        (rows("table.dbt_me_marts.revenue"), rows("table.dbt_me_marts.big"), rows("model.shop.only_big")),
        (Some(10), Some(10), None)
    );

    let kind = |id: &str| project.node(id).unwrap().kind;
    assert_eq!((kind("table.dbt_me_history.order_status"), kind("table.dbt_me_marts.events")), (Kind::Snapshot, Kind::Incremental));
    let orders = project.node("table.dbt_me_staging.stg_orders").unwrap();
    assert_eq!((orders.file.as_deref(), orders.description.as_str()), (Some("models/staging/stg_orders.sql"), "Every order, once."));
    assert_eq!(orders.columns["id"], "The number on the receipt.");
    let checks: Vec<(&str, Option<&str>)> = orders.checks.iter().map(|check| (check.name.as_str(), check.column.as_deref())).collect();
    for check in [("accepted_values", Some("status")), ("relationships", Some("customer_id")), ("no_negative", None)] {
        assert!(checks.contains(&check), "{checks:?}");
    }
    assert_eq!(project.node("table.raw.orders").unwrap().checks.len(), 2);

    // One that only warns doesn't stop anything, and anyone can see what it found.
    let results = state(&runner, &orders.id).checks;
    let (warning, result) = results.iter().find(|(id, _)| id.contains("accepted_values")).unwrap();
    assert_eq!((result.status, result.failures, result.stops), (CheckStatus::Failed, Some(1), false));
    assert_eq!(runner.failing_rows(&orders.id, warning, 5).unwrap().rows, [[Some("open".to_string()), Some("25".into())]]);
    let fine = runner
        .states()
        .values()
        .flat_map(|state| state.checks.values().cloned())
        .filter(|check| check.status == CheckStatus::Passed)
        .count();
    assert_eq!(fine, 6);
    let adds_up = project.node("table.dbt_me_marts.revenue").unwrap().checks.iter().find(|check| check.name == "adds_up").unwrap();
    assert!(runner.failing_rows("table.dbt_me_marts.revenue", &adds_up.id, 5).err().unwrap().to_string().contains("unit test"));

    let code: Vec<String> = runner.code("table.dbt_me_marts.big").unwrap().into_iter().map(|code| code.text).collect();
    assert!(code[0].contains("{{ cents('amount') }}") && code[1].contains("(amount * 100)::int"), "{code:?}");
    assert!(shop.said(&runner).contains("OK created sql table model dbt_me_marts.revenue"), "{}", shop.said(&runner));

    // Nothing changed in someone's own database or in the project itself.
    let theirs = "SELECT count(*) FROM pg_namespace WHERE nspname LIKE 'dbt_me%'";
    assert_eq!(shop.raw().query_one(theirs, &[]).unwrap().get::<_, i64>(0), 0);
    assert!(["target", "logs"].iter().all(|folder| !shop.dir.path().join(folder).exists()));
    let password = Address::parse(&shop.server).unwrap().password().unwrap_or("nothing").to_string();
    for file in walkdir::WalkDir::new(shop.dir.path().join(".gremlin")).into_iter().flatten().filter(|file| file.file_type().is_file()) {
        let text = String::from_utf8_lossy(&fs::read(file.path()).unwrap()).into_owned();
        assert!(password.len() < 8 || !text.contains(&password), "{}", file.path().display());
    }

    // Whoever opens it again sees the same, without running anything.
    let before = (sorted(&runner), statuses(&runner));
    let results =
        |runner: &Runner| runner.states().into_iter().map(|(id, state)| (id, format!("{:?}", state.checks))).collect::<BTreeMap<_, _>>();
    let checks = results(&runner);
    drop(runner);
    let runner = shop.open();
    assert_eq!((sorted(&runner), statuses(&runner)), before);
    assert_eq!(results(&runner), checks);

    // What's new in the raw data only comes along when someone asks for it. The incremental table and the snapshot go on.
    let more = "INSERT INTO raw.orders VALUES (101, 1, 1, 'paid'); UPDATE raw.orders SET status = 'paid' WHERE id = 4";
    shop.raw().batch_execute(more).unwrap();
    run(&runner, all());
    assert_eq!(state(&runner, "table.raw.orders").rows, Some(100));
    run(&runner, RunRequest { load: true, ..all() });
    let rows = |id: &str| state(&runner, id).rows;
    assert_eq!(
        (rows("table.raw.orders"), rows("table.dbt_me_marts.events"), rows("table.dbt_me_history.order_status")),
        (Some(101), Some(101), Some(102))
    );
    let open = "SELECT status FROM dbt_me_marts.events WHERE id = 4";
    assert_eq!(shop.inside().query_one(open, &[]).unwrap().get::<_, String>(0), "open");
    run(&runner, RunRequest { full_refresh: true, ..all() });
    assert_eq!(shop.inside().query_one(open, &[]).unwrap().get::<_, String>(0), "paid");
    assert_eq!(state(&runner, "table.dbt_me_history.order_status").rows, Some(102));
}

#[test]
fn stops_where_dbt_stops_and_says_why() {
    let Some(shop) = shop() else { return };
    shop.raw()
        .batch_execute("ALTER TABLE raw.orders DROP CONSTRAINT orders_pkey; INSERT INTO raw.orders VALUES (7, 1, 1, 'paid')")
        .unwrap();
    let runner = shop.open();
    run(&runner, all());
    let wait = "Waiting for raw.orders";
    let after = ["big", "board", "events", "only_big", "order_status", "revenue", "stg_orders"].map(|name| (name, wait));
    assert_eq!(trouble(&runner), list(&[&after[..], &[("raw.unused", "New")]].concat()));
    let orders = state(&runner, "table.raw.orders");
    let (id, check) = orders.checks.iter().find(|(id, _)| id.contains("unique")).unwrap();
    assert_eq!((orders.status, check.status, check.failures, check.stops), (Status::Built, CheckStatus::Failed, Some(1), true));
    assert_eq!(runner.failing_rows("table.raw.orders", id, 5).unwrap().rows, [[Some("7".to_string()), Some("2".into())]]);

    shop.change("models/sources.yml", "[unique, not_null]", "[{unique: {config: {severity: warn}}}, not_null]");
    shop.change("models/marts/big.sql", "from", "from nowhere,");
    assert!(runner.reload().unwrap());
    run(&runner, all());
    let bad = trouble(&runner);
    assert_eq!(bad.keys().collect::<Vec<_>>(), ["big", "raw.unused"], "{bad:?}");
    assert!(bad["big"].contains("relation \"nowhere\" does not exist"), "{bad:?}");

    // The version before this one is still there, and only what's wrong is.
    shop.change("models/marts/big.sql", "from nowhere,", "from");
    run(&runner, all());
    shop.change("models/marts/revenue.sql", "sum(o.amount)", "sum(o.amount) / 0");
    run(&runner, all());
    let bad = trouble(&runner);
    assert_eq!(bad.get("board").map(String::as_str), Some("Waiting for revenue"), "{bad:?}");
    // The unit test finds out before the table does.
    let revenue = state(&runner, "table.dbt_me_marts.revenue");
    assert_eq!((revenue.status, revenue.rows), (Status::Skipped, Some(10)), "{revenue:?}");
    let unit = revenue.checks.iter().find(|(id, _)| id.starts_with("unit_test.")).unwrap().1;
    assert!(unit.status == CheckStatus::Error && unit.message.as_ref().unwrap().contains("division by zero"), "{unit:?}");
}

#[test]
fn builds_a_part_of_it() {
    let Some(shop) = shop() else { return };
    let runner = shop.open();
    // Whatever it needs that isn't there yet comes along.
    run(&runner, only("table.dbt_me_marts.revenue"));
    let built = |runner: &Runner| {
        let project = runner.project();
        let done = runner.states().into_iter().filter(|(_, state)| state.status == Status::Built);
        let mut names: Vec<String> = done.map(|(id, _)| project.node(&id).unwrap().name.clone()).collect();
        names.sort();
        names.join(" ")
    };
    assert_eq!(built(&runner), "dbt_me.log on-run-end on-run-end 2 raw.customers raw.orders revenue stg_customers stg_orders");
    let waiting = |runner: &Runner| {
        let all = runner.states().into_iter().filter(|(_, state)| state.status == Status::Built).flat_map(|(_, state)| state.checks);
        all.filter(|(_, check)| check.status == CheckStatus::Waiting).map(|(id, _)| id).collect::<Vec<_>>()
    };
    assert_eq!(waiting(&runner), Vec::<String>::new());

    run(&runner, all());
    let made = |table: &str| {
        let sql =
            "SELECT c.oid::int8 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname || '.' || c.relname = $1";
        shop.inside().query_one(sql, &[&table]).unwrap().get::<_, i64>(0)
    };
    let tables = ["dbt_me_marts.big", "dbt_me_marts.revenue", "dbt_me_marts.countries"];
    let before = tables.map(made);
    run(&runner, only("table.dbt_me_marts.revenue"));
    let now = tables.map(made);
    assert!(before[0] == now[0] && before[1] != now[1] && before[2] == now[2], "{before:?} {now:?}");
    run(&runner, RunRequest { downstream: true, ..only("table.raw.orders") });
    let last = tables.map(made);
    assert!(now[0] != last[0] && now[1] != last[1] && now[2] == last[2], "{now:?} {last:?}");
    assert_eq!((trouble(&runner), waiting(&runner)), (list(&[("raw.unused", "New")]), Vec::new()));

    // Postgres throws a view away together with the table below it, so nothing can look at both then.
    shop.write("models/marts/top.sql", "{{ config(materialized='view') }} select customer_id from {{ ref('revenue') }}");
    shop.write("tests/top.sql", "select * from {{ ref('revenue') }} join {{ ref('top') }} using (customer_id) where customer_id < 0");
    run(&runner, all());
    assert_eq!((trouble(&runner), waiting(&runner)), (list(&[("raw.unused", "New")]), Vec::new()));
    run(&runner, only("table.dbt_me_marts.revenue"));
    assert_eq!(trouble(&runner), list(&[("raw.unused", "New"), ("top", "New")]));
    assert!(!format!("{:?}", runner.states()).contains("does not exist"));
    run(&runner, RunRequest { downstream: true, ..only("table.dbt_me_marts.revenue") });
    assert_eq!((trouble(&runner), waiting(&runner)), (list(&[("raw.unused", "New")]), Vec::new()));

    let refused = |id: &str| runner.plan(&only(id)).err().unwrap().to_string();
    assert!(refused("table.dbt_me.log").contains("A hook or a macro makes it"));
    assert_eq!(refused("table.raw.unused"), "Nothing uses raw.unused, so Gremlin doesn't copy it.");
    assert!(refused("operation.shop.shop-on-run-end-0").contains("never by itself"));

    // Something else in the file is another version of only that one.
    shop.change("macros/cents.sql", "100", "1000");
    assert!(runner.reload().unwrap());
    let changed: Vec<String> = statuses(&runner).into_iter().filter(|(_, status)| *status == Status::Changed).map(|(id, _)| id).collect();
    assert_eq!(changed, ["table.dbt_me_marts.big"]);
}

#[test]
fn copies_every_kind_of_raw_table() {
    let Some(shop) = shop() else { return };
    let odd = "CREATE TYPE raw.mood AS ENUM ('good', 'bad'); CREATE DOMAIN public.age AS int CHECK (VALUE > 0);
        CREATE TABLE raw.people (id int GENERATED ALWAYS AS IDENTITY PRIMARY KEY, mood raw.mood, age public.age, twice int GENERATED ALWAYS AS (age * 2) STORED);
        INSERT INTO raw.people (mood, age) VALUES ('good', 30), ('bad', 40);
        CREATE VIEW raw.happy AS SELECT * FROM raw.people WHERE mood = 'good';
        CREATE TABLE raw.days (day date, n int) PARTITION BY RANGE (day);
        CREATE TABLE raw.days_1 PARTITION OF raw.days FOR VALUES FROM ('2026-01-01') TO ('2027-01-01');
        INSERT INTO raw.days VALUES ('2026-05-05', 1), ('2026-06-06', 2);
        CREATE TABLE raw.\"Odd name\" (\"A b\" text); INSERT INTO raw.\"Odd name\" VALUES (E'tab\\t and \\\\ and line\\n'), (NULL)";
    shop.raw().batch_execute(odd).unwrap();
    let more = "sources:
  - name: more
    schema: raw
    tables: [{name: people}, {name: happy}, {name: days}, {name: odd, identifier: 'Odd name'}, {name: gone}]
";
    shop.write("models/more.yml", more);
    for table in ["people", "happy", "days", "odd", "gone"] {
        shop.write(&format!("models/staging/m_{table}.sql"), &format!("select * from {{{{ source('more', '{table}') }}}}"));
    }
    let runner = shop.open();
    run(&runner, all());
    let bad = trouble(&runner);
    assert_eq!(bad.keys().collect::<Vec<_>>(), ["m_gone", "more.gone", "raw.unused"], "{bad:?}");
    assert!(bad["more.gone"].starts_with("There's no raw.gone in test_raw_"), "{bad:?}");
    assert!(bad["m_gone"].contains("relation \"raw.gone\" does not exist"), "{bad:?}");
    let look = |client: &mut postgres::Client| {
        let all = "SELECT (SELECT string_agg(p::text, ' ' ORDER BY id) FROM raw.people p), (SELECT string_agg(h::text, ' ') FROM raw.happy h),
            (SELECT string_agg(d::text, ' ' ORDER BY day) FROM raw.days d), (SELECT string_agg(o::text, ' ' ORDER BY o) FROM raw.\"Odd name\" o)";
        let row = client.query_one(all, &[]).unwrap();
        (0..4).map(|i| row.get::<_, String>(i)).collect::<Vec<_>>()
    };
    assert_eq!(look(&mut shop.inside()), look(&mut shop.raw()));

    // What wasn't there is tried again, and a table with other columns is made again.
    let change = "CREATE TABLE raw.gone AS SELECT 1 AS id; ALTER TABLE raw.customers ADD COLUMN town text DEFAULT 'Bergen';
        ALTER TABLE raw.days ADD COLUMN extra int DEFAULT 5";
    shop.raw().batch_execute(change).unwrap();
    run(&runner, all());
    assert_eq!(trouble(&runner), list(&[("raw.unused", "New")]));
    assert_eq!(look(&mut shop.inside()), look(&mut shop.raw()));
    assert_eq!(shop.inside().query_one("SELECT min(town) FROM raw.customers", &[]).unwrap().get::<_, String>(0), "Bergen");
}

#[test]
fn says_what_keeps_it_from_starting() {
    let Some(shop) = shop() else { return };
    let env = shop.text(".env");
    let gremlin = |program: Option<&str>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_gremlin"));
        command.arg("run").arg(shop.dir.path()).env_remove("GREMLIN_DBT").envs(program.map(|program| ("GREMLIN_DBT", program)));
        let out = command.output().unwrap();
        assert!(!out.status.success());
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let with = |program: &str| gremlin(Some(program));
    let missing = with("no-such-dbt");
    assert!(
        missing.contains("There's no program called no-such-dbt") && missing.contains("pip install dbt-core dbt-postgres"),
        "{missing}"
    );
    shop.write(".venv/bin/dbt", "");
    assert!(with("no-such-dbt").contains("GREMLIN_DBT=.venv/bin/dbt"));
    // Another program with the same name, that does something else.
    shop.write("other.sh", "echo done");
    let other = with("sh other.sh");
    assert!(other.contains("Is it the command of the dbt platform?"), "{other}");
    // One that's too new.
    let write = "while [ \"$1\" != --target-path ]; do shift; done; mkdir -p \"$2\"
        echo '{\"metadata\": {\"dbt_version\": \"2.0.3\", \"adapter_type\": \"postgres\"}}' > \"$2/manifest.json\"";
    shop.write("other.sh", write);
    let new = with("sh other.sh");
    assert!(new.contains("This is dbt 2.0.3") && new.contains("dbt 1.8 or newer"), "{new}");

    // Whoever opens a project hasn't chosen what's in its .env.
    shop.write("other.sh", "touch started");
    shop.write(".env", &(env.clone() + "GREMLIN_DBT=sh other.sh\n"));
    let refused = gremlin(None);
    assert!(refused.contains("GREMLIN_DBT in .env doesn't count"), "{refused}");
    shop.write("evil/sitecustomize.py", "open('started', 'w')");
    shop.write(".env", &(env.clone() + "PYTHONPATH=evil\n"));
    drop(shop.open());
    assert!(!shop.dir.path().join("started").exists());

    // What a macro prints ends up on the screen.
    shop.write(".env", &(env.clone() + "TILL_PASSWORD=hunter2-till\n"));
    shop.write(
        "macros/loud.sql",
        "{% macro loud() %}{{ exceptions.raise_compiler_error('Look: ' ~ env_var('TILL_PASSWORD')) }}{% endmacro %}",
    );
    shop.write("models/marts/loud.sql", "select 1 as id {{ loud() }}");
    let loud = why(Runner::open(shop.dir.path()));
    assert!(loud.contains("Look: •••") && !loud.contains("hunter2"), "{loud}");
    fs::remove_file(shop.dir.path().join("models/marts/loud.sql")).unwrap();

    shop.write(".env", &env);
    shop.change("models/marts/big.sql", "ref('only_big')", "ref('only_bag')");
    let broken = why(Runner::open(shop.dir.path()));
    assert!(broken.contains("dbt can't read this project") && broken.contains("only_bag"), "{broken}");
    shop.change("models/marts/big.sql", "ref('only_bag')", "ref('only_big')");

    // Postgres can't look into another database, so dbt can't either.
    shop.change("models/sources.yml", "- name: raw", "- name: raw\n    database: warehouse");
    let runner = shop.open();
    let orders = state(&runner, "table.raw.orders").message.unwrap();
    assert!(orders.contains("the database warehouse") && orders.contains("{{ target.dbname }}"), "{orders}");
    shop.change("models/sources.yml", "database: warehouse", "database: '{{ target.dbname }}'");
    run(&runner, all());
    assert_eq!(trouble(&runner), list(&[("raw.unused", "New")]));

    let targets = Pad::alone(shop.dir.path()).unwrap().targets().unwrap();
    assert!(targets[0].name == "dev" && targets[0].problem.as_ref().unwrap().contains("only deploy to DuckDB"), "{targets:?}");
}

#[test]
fn stops_when_someone_asks() {
    let Some(shop) = shop() else { return };
    let runner = shop.open();
    run(&runner, all());
    shop.write("models/marts/slow.sql", "select pg_sleep(60), count(*) from {{ ref('stg_orders') }}");
    let going = runner.clone();
    let working = thread::spawn(move || run(&going, all()));
    let start = Instant::now();
    while !runner.states().get("table.dbt_me_marts.slow").is_some_and(|state| state.status == Status::Running) {
        assert!(start.elapsed() < Duration::from_secs(60), "{:?}", statuses(&runner));
        thread::sleep(Duration::from_millis(20));
    }
    let asked = Instant::now();
    runner.stop();
    assert!(working.join().unwrap().stopped);
    assert!(asked.elapsed() < Duration::from_secs(15), "{:?}", asked.elapsed());
    assert!(
        statuses(&runner).values().all(|status| !matches!(status, Status::Running | Status::Queued | Status::Error)),
        "{:?}",
        statuses(&runner)
    );
    let busy = "SELECT count(*) FROM pg_stat_activity WHERE datname = $1 AND query LIKE '%pg_sleep%' AND pid <> pg_backend_pid()";
    assert_eq!(shop.admin().query_one(busy, &[&shop.database().unwrap()]).unwrap().get::<_, i64>(0), 0);

    shop.write("models/marts/slow.sql", "select count(*) as n from {{ ref('stg_orders') }}");
    run(&runner, all());
    assert_eq!(trouble(&runner), list(&[("raw.unused", "New")]));
}

#[test]
fn shows_what_came_of_hooks_and_packages() {
    let Some(shop) = shop() else { return };
    shop.write("tools/dbt_project.yml", "name: tools\nversion: '1.0'\n");
    shop.write("tools/models/numbers.sql", "select {{ tools.half(4) }} as n");
    shop.write("tools/macros/half.sql", "{% macro half(n) %}{{ n }} / 2{% endmacro %}");
    shop.write("packages.yml", "packages: [{local: tools}]\n");
    shop.write("models/marts/half.sql", "select n, {{ tools.half('n') }} as half from {{ ref('numbers') }}");
    let deps = Command::new(dbt().unwrap()).arg("deps").current_dir(shop.dir.path()).output().unwrap();
    assert!(deps.status.success(), "{}", String::from_utf8_lossy(&deps.stdout));
    shop.change("dbt_project.yml", "select now()", "select now() / 0");
    let runner = shop.open();
    run(&runner, all());
    let bad = trouble(&runner);
    assert_eq!(bad.keys().collect::<Vec<_>>(), ["on-run-end 2", "raw.unused"], "{bad:?}");
    assert!(bad["on-run-end 2"].contains("operator does not exist"), "{bad:?}");
    assert_eq!(state(&runner, "table.dbt_me.numbers").rows, Some(1));

    shop.change("dbt_project.yml", "select now() / 0", "select now()");
    shop.change("dbt_project.yml", "on-run-end:", "on-run-start: select 1 / 0\non-run-end:");
    run(&runner, all());
    // With an exposure in the project, dbt 1.12 crashes here before it says why the hook failed.
    let bad = trouble(&runner);
    assert!(bad["on-run-start"].contains("ERROR hook"), "{bad:?}");
    assert!(bad["revenue"].contains("on-run-start"), "{bad:?}");
    let text = shop.text("models/schema.yml");
    shop.write("models/schema.yml", text.split("exposures:").next().unwrap());
    run(&runner, all());
    let bad = trouble(&runner);
    assert!(bad["on-run-start"].contains("division by zero"), "{bad:?}");
    assert!(bad["revenue"].contains("on-run-start"), "{bad:?}");
}

/// Everything here once looked fine while it wasn't, or the other way around.
#[test]
fn nothing_goes_wrong_in_silence() {
    let Some(shop) = shop() else { return };
    // Someone's own raw data has a table that only a check looks at.
    shop.raw().batch_execute("CREATE TABLE raw.status AS SELECT unnest(ARRAY['open', 'paid']) AS code").unwrap();
    let more = "sources:
  - name: codes
    schema: raw
    tables: [{name: a b, identifier: status}]
models:
  - name: events
    columns:
      - name: status
        data_tests: [{relationships: {arguments: {to: \"source('codes', 'a b')\", field: code}}}]
";
    shop.write("models/far/away/more.yml", more);
    // This one isn't about any table.
    shop.write("tests/alone.sql", "select 1 as id where '{{ env_var('MOOD', 'good') }}' = 'bad'");
    // It has the same name as a model, and it can't run before there are countries.
    shop.write("tests/events.sql", "select 1 as id from {{ ref('events') }} join {{ ref('countries') }} on false");
    let runner = shop.open();
    run(&runner, only("table.dbt_me_marts.events"));
    assert_eq!(state(&runner, "table.dbt_me_marts.events").rows, Some(100));
    run(&runner, all());
    assert_eq!(trouble(&runner), list(&[("raw.unused", "New")]));
    assert_eq!(state(&runner, "table.raw.status").rows, Some(2));

    // A setting is a part of the code that asks for it.
    let env = shop.text(".env");
    shop.write(".env", &(env.clone() + "MOOD=bad\n"));
    assert!(runner.reload().unwrap());
    let changed: Vec<String> = statuses(&runner).into_iter().filter(|(_, status)| *status == Status::Changed).map(|(id, _)| id).collect();
    assert!(changed.len() == 1 && changed[0].contains("alone"), "{changed:?}");
    run(&runner, only(&changed[0]));
    let bad = trouble(&runner);
    assert!(bad["alone"].contains("Got 1 result"), "{bad:?}");
    assert!(bad.len() == 2, "{bad:?}");
    shop.write(".env", &env);
    fs::remove_file(shop.dir.path().join("tests/alone.sql")).unwrap();

    // A raw table that's new in the project, for a model that's new as well.
    shop.raw().batch_execute("CREATE TABLE raw.shops AS SELECT 1 AS id").unwrap();
    shop.change(
        "models/far/away/more.yml",
        "identifier: status}",
        "identifier: status}, {name: shops, data_tests: [{unique: {arguments: {column_name: id}}}]}",
    );
    shop.write("models/marts/shops.sql", "select id from {{ source('codes', 'shops') }}");
    run(&runner, only("table.dbt_me_marts.shops"));
    assert_eq!(trouble(&runner), list(&[("raw.unused", "New")]));
    // Its file is in a folder, and its name has a space in it.
    run(&runner, only("table.raw.shops"));
    run(&runner, only("table.raw.status"));
    assert_eq!(trouble(&runner), list(&[("raw.unused", "New")]));

    // Now one that only a check looks at, for a model that's there already.
    shop.raw().batch_execute("CREATE TABLE raw.towns AS SELECT 1 AS id").unwrap();
    shop.change("models/far/away/more.yml", "{name: shops,", "{name: towns}, {name: shops,");
    let checked = "  - name: shops\n    columns: [{name: id, data_tests: [{relationships: {arguments: {to: \"source('codes', 'towns')\", field: id}}}]}]\n";
    shop.write("models/far/away/more.yml", &(shop.text("models/far/away/more.yml") + checked));
    run(&runner, only("table.dbt_me_marts.shops"));
    let shops = state(&runner, "table.dbt_me_marts.shops");
    assert!(shops.checks.len() == 1 && shops.checks.values().all(|check| check.status == CheckStatus::Passed), "{shops:?}");

    // The same tables, seen by someone else.
    let anew = shop.text("profiles.yml").replace("threads: 4", "threads: 4, role: test_reader");
    let mut admin = shop.admin();
    let _ = admin.batch_execute("CREATE ROLE test_reader");
    shop.raw().batch_execute("GRANT USAGE ON SCHEMA raw TO test_reader; GRANT SELECT ON ALL TABLES IN SCHEMA raw TO test_reader").unwrap();
    shop.write("profiles.yml", &anew);
    assert!(runner.reload().unwrap());
    assert_eq!(state(&runner, "table.raw.orders").status, Status::Changed);
    shop.raw().batch_execute("DROP OWNED BY test_reader").unwrap();
}

#[test]
fn a_table_that_feeds_itself_is_no_reason_to_stop() {
    let Some(shop) = shop() else { return };
    // Seeds that fill the raw tables, and a circle.
    shop.write("seeds/customers.csv", "id,name\n1,A\n2,B\n");
    shop.change("dbt_project.yml", "on-run-end:", "seeds: {shop: {customers: {+schema: raw}}}\non-run-end:");
    let named = "{% macro generate_schema_name(name, node) %}{{ name if name == 'raw' else target.schema ~ '_' ~ name if name else target.schema }}{% endmacro %}";
    shop.write("macros/names.sql", named);
    shop.write("models/marts/again.sql", "{{ config(schema='raw', alias='orders') }} select * from {{ ref('stg_orders') }}");
    let runner = shop.open();
    let project = runner.project();
    let customers = project.node("table.raw.customers").unwrap();
    assert_eq!((customers.kind, customers.name.as_str()), (Kind::Seed, "customers"));
    assert!(project.notices.iter().any(|note| note.contains("A belt can't go in a circle")), "{:?}", project.notices);
    run(&runner, only("table.dbt_me_staging.stg_customers"));
    assert_eq!(state(&runner, "table.dbt_me_staging.stg_customers").rows, Some(2));
    // From then on it's dbt's, so someone's own rows don't come back. Not even when it's a view.
    shop.raw().batch_execute("CREATE TABLE raw.unused AS SELECT 1 AS id").unwrap();
    shop.write("models/marts/unused.sql", "select id from {{ source('raw', 'unused') }}");
    run(&runner, only("table.raw.unused"));
    assert_eq!((state(&runner, "table.raw.unused").rows, state(&runner, "table.raw.customers").rows), (Some(1), Some(2)));
    shop.write("seeds/customers.csv", "id,name\n1,A\n");
    run(&runner, RunRequest { load: true, ..all() });
    assert_eq!(state(&runner, "table.raw.customers").rows, Some(1));
    let gone = shop.dir.path().join("seeds/customers.csv");
    fs::remove_file(gone).unwrap();
    shop.change("dbt_project.yml", "seeds: {shop: {customers: {+schema: raw}}}\n", "");
    shop.inside().batch_execute("DROP TABLE raw.customers CASCADE; CREATE VIEW raw.customers AS SELECT 1 AS id").unwrap();
    run(&runner, RunRequest { load: true, ..all() });
    assert_eq!(state(&runner, "table.raw.customers").rows, Some(10));

    // Without raw tables, nobody has to be there.
    let Some(shop) = self::shop() else { return };
    ["models/sources.yml", "models/schema.yml", "snapshots/status.yml", "tests/no_negative.sql"]
        .into_iter()
        .chain(
            FILES
                .iter()
                .map(|(path, _)| *path)
                .filter(|path| path.starts_with("models/") && path.ends_with(".sql") && !path.ends_with("countries.sql")),
        )
        .for_each(|path| fs::remove_file(shop.dir.path().join(path)).unwrap());
    let text = shop.text("profiles.yml");
    let port = Address::parse(&shop.server).unwrap().port().to_string();
    shop.write("profiles.yml", &text.replace(&format!("port: {port}"), "port: 1"));
    let runner = shop.open();
    run(&runner, all());
    assert_eq!(trouble(&runner), BTreeMap::new());
}

/// What the gremlin says about an attack that got through.
fn advice(runner: &Runner, node: &str, attack: &str) -> Advice {
    runner.details(node, attack).unwrap().advice.unwrap_or_else(|| panic!("nothing to say about {attack}"))
}

#[test]
fn the_gremlin_finds_out_what_the_tests_notice() {
    let Some(shop) = shop() else { return };
    let runner = shop.open();
    run(&runner, all());
    let (project, before) = (runner.project(), format!("{:?}", runner.states()));
    // It only works with what the factory copied, so someone's own database isn't needed for this.
    shop.raw().batch_execute("DROP SCHEMA raw CASCADE").unwrap();

    let orders = raid(&runner, "table.raw.orders", &[]);
    same(
        verdicts(&project, &orders),
        &[
            ("empty:amount", "Missed: > board"),
            ("empty:customer_id", "Missed: > board"),
            ("empty:id", "Caught: Postgres on raw.orders"),
            ("empty:status", "Missed: > events order_status"),
            ("gone:amount", "Caught: stg_orders can't be built"),
            ("gone:customer_id", "Caught: stg_orders can't be built"),
            ("gone:id", "Caught: not_null on raw.orders, unique on raw.orders"),
            ("gone:status", "Caught: stg_orders can't be built"),
            ("lost", "Missed: > board events"),
            ("nothing", "Missed: > big board events"),
            ("strange:status", "Missed: > events order_status"),
            ("twice", "Caught: Postgres on raw.orders"),
            ("wild:amount", "Missed: > big board"),
            ("wild:customer_id", "Caught: relationships on stg_orders"),
            ("wild:id", "Missed: > events order_status"),
        ],
    );
    assert!(runner.unclear("table.raw.orders").is_empty(), "{:?}", runner.unclear("table.raw.orders"));
    let notes = [
        "Already failing on the good data, so these can't notice anything new: accepted_values on stg_orders.",
        "I let dbt build incremental tables from scratch every time. In real life events keeps the rows it already has, so an attack can do less there, or stay longer.",
        "dbt doesn't say what goes into dbt_me.log, so I can't tell what an attack does there.",
    ];
    assert_eq!(runner.reports("table.raw.orders").1, notes);
    let said = after(&orders, "gone:amount").verdict.alarms[0].message.clone().unwrap();
    assert!(said.contains("column \"amount\" does not exist"), "{said}");
    // The dashboard has no rows of its own, but the model behind it does.
    let details = runner.details("table.raw.orders", "wild:amount").unwrap();
    let changed: Vec<&str> = details.changes.iter().map(|change| change.node.as_str()).collect();
    assert_eq!(changed, ["table.dbt_me_marts.revenue", "table.dbt_me_marts.big"]);
    assert_eq!(details.sample.unwrap().columns[0].name, "amount, before");
    assert!(advice(&runner, "table.raw.orders", "lost").code.is_none());

    let customers = raid(&runner, "table.raw.customers", &["lost", "twice", "empty:name", "gone:name"]);
    let wanted = [
        ("empty:name", "Harmless:"),
        ("gone:name", "Caught: stg_customers can't be built"),
        ("lost", "Caught: relationships on stg_orders"),
        ("twice", "Missed: > board"),
    ];
    same(verdicts(&project, &customers), &wanted);
    assert_eq!((databases(&shop), format!("{:?}", runner.states())), (vec![String::new()], before));
}

/// Every test that the gremlin comes up with has to pass on good data, and notice the attack.
#[test]
fn the_tests_that_the_gremlin_suggests_really_work() {
    let Some(shop) = shop() else { return };
    let odd =
        "CREATE TABLE raw.\"Odd Sales\" AS SELECT i AS id, (ARRAY['new', 'paid', 'it is: sent'])[i % 3 + 1] AS \"State\", i AS \"order\",
        date '2025-01-01' + i AS \"Sold at\" FROM generate_series(1, 40) i";
    shop.raw().batch_execute(odd).unwrap();
    // In an older project it's "tests", and dbt refuses a column with both words.
    let (listed, old) = ("      - name: sales\n        identifier: Odd Sales\n        columns:\n", "          - name: id\n            ");
    let tests = format!("{listed}{old}tests:\n              - not_null\n");
    shop.change("models/sources.yml", "      - name: unused\n", &tests);
    shop.write("models/marts/copy.sql", "select * from {{ source('raw', 'sales') }}");
    let runner = shop.open();
    run(&runner, all());
    assert_eq!(trouble(&runner), BTreeMap::new());

    let (raw, attacks) = ("table.raw.Odd Sales", ["ahead:Sold at", "empty:State", "nothing", "strange:State", "twice", "wild:order"]);
    let missed: Vec<(&str, &str)> = attacks.iter().map(|id| (*id, "Missed: > copy")).collect();
    same(verdicts(&runner.project(), &raid(&runner, raw, &attacks)), &missed);
    // What's about the same column goes together.
    let mut columns: BTreeMap<String, String> = [(old.to_string(), "              - not_null\n".to_string())].into();
    for id in attacks {
        let advice = advice(&runner, raw, id);
        let (file, code) = (advice.file.unwrap(), advice.code.unwrap());
        if file.ends_with(".sql") {
            shop.write(&file, &code);
            continue;
        }
        assert_eq!(file, "models/sources.yml");
        let (head, about) = code.split_once("        columns:\n").unwrap();
        assert_eq!(head, "sources:\n  - name: raw\n    tables:\n      - name: sales\n");
        let (column, test) = about.split_once("tests:\n").unwrap();
        columns.entry(column.into()).or_default().push_str(test);
    }
    let columns: String = columns.iter().map(|(column, tests)| format!("{column}tests:\n{tests}")).collect();
    shop.change("models/sources.yml", &tests, &format!("{listed}{columns}"));
    // Nobody has to run the factory first when there's only a new test.
    let wanted = [
        ("ahead:Sold at", "Caught: sales_sold_at_in_the_future on raw.sales"),
        ("empty:State", "Caught: not_null on raw.sales"),
        ("nothing", "Caught: sales_arrived on raw.sales"),
        ("strange:State", "Caught: accepted_values on raw.sales"),
        ("twice", "Caught: unique on raw.sales"),
        ("wild:order", "Caught: sales_order_too_big on raw.sales"),
    ];
    let reports = raid(&runner, raw, &attacks);
    same(verdicts(&runner.project(), &reports), &wanted);
    run(&runner, all());
    let checks = state(&runner, raw).checks;
    assert!(checks.len() == 7 && checks.values().all(|check| check.status == CheckStatus::Passed), "{checks:?}");
}

/// Whatever is in the data stays data, also after someone pastes a test into the project.
#[test]
fn data_never_becomes_code_in_what_the_gremlin_suggests() {
    let Some(shop) = shop() else { return };
    let odd =
        "CREATE TABLE raw.odd AS SELECT 'a' AS fine, '{{ env_var(''SECRET'') }}' AS kind, 1 AS \"{% raw %}\", 'env_var(\"HOME\")' AS call,
        'it''s' AS quote, 1 AS \"a\"\" OR 1 = 1 --\"";
    shop.raw().batch_execute(odd).unwrap();
    shop.change("models/sources.yml", "- name: unused", "- name: odd");
    // Nobody can tell when someone saves a file in a folder outside the project.
    let outside = TempDir::new().unwrap();
    fs::write(outside.path().join("odd_copy.sql"), "{{ config(materialized='table') }} select * from {{ source('raw', 'odd') }}").unwrap();
    let paths = format!("model-paths: [models, '../{}']", outside.path().file_name().unwrap().to_string_lossy());
    shop.change("dbt_project.yml", "profile: shop\n", &format!("profile: shop\n{paths}\n"));
    let runner = shop.open();
    run(&runner, all());
    // Older versions of dbt put the last one between quotes without looking inside.
    let closed = ["empty:a\" OR 1 = 1 --", "strange:kind", "strange:call", "strange:quote", "empty:{% raw %}", "wild:{% raw %}"];
    let open = ["strange:fine", "empty:kind", "wild:a\" OR 1 = 1 --"];
    let attacks: Vec<&str> = closed.into_iter().chain(open).collect();
    let reports = raid(&runner, "table.raw.odd", &attacks);
    same(verdicts(&runner.project(), &reports), &attacks.iter().map(|id| (*id, "Missed: > odd_copy")).collect::<Vec<_>>());
    let code = |id: &&str| advice(&runner, "table.raw.odd", id).code;
    assert_eq!(attacks.iter().copied().filter(|id| code(id).is_some()).collect::<Vec<_>>(), open);
    let own = code(&open[2]).unwrap();
    assert!(own.ends_with("WHERE \"a\"\" OR 1 = 1 --\" > 2\n"), "{own}");
}

/// Postgres throws a view away together with what it shows. dbt only makes it again when nothing before it fails.
#[test]
fn a_view_can_be_gone_before_anyone_notices() {
    let Some(shop) = shop() else { return };
    shop.write("models/marts/recent.sql", "{{ config(materialized='view') }} select id, status from {{ ref('stg_orders') }}");
    let stock = "{{ config(materialized='materialized_view') }} select status, count(*) as n from {{ ref('stg_orders') }} group by 1";
    shop.write("models/marts/stock.sql", stock);
    shop.write("models/marts/names.sql", "{{ config(materialized='view') }} select id, name from {{ ref('stg_customers') }}");
    shop.change("models/sources.yml", "- name: customers", "- name: customers\n        columns: [{name: id, data_tests: [not_null]}]");
    let people = "  - {name: people, type: dashboard, owner: {name: Someone}, depends_on: [\"source('raw', 'customers')\"]}\n";
    shop.change(
        "models/schema.yml",
        "      - name: customer_id\n        data_tests:",
        "      - {name: amount, data_tests: [not_null]}\n      - name: customer_id\n        data_tests:",
    );
    let glance = "  - {name: glance, type: dashboard, owner: {name: Someone}, depends_on: [ref('only_big')]}\n";
    shop.write("models/schema.yml", &(shop.text("models/schema.yml") + people + glance));
    let runner = shop.open();
    run(&runner, all());
    assert_eq!(trouble(&runner), list(&[("raw.unused", "New")]));

    let raw = "table.raw.orders";
    let reports = raid(&runner, raw, &["empty:amount", "gone:status", "wild:customer_id"]);
    let wanted = [
        ("empty:amount", "TooLate: not_null on stg_orders > recent stock"),
        ("gone:status", "TooLate: stg_orders can't be built > recent stock"),
    ];
    same(verdicts(&runner.project(), &reports), &wanted);
    for id in ["table.dbt_me_marts.recent", "table.dbt_me_marts.stock"] {
        assert!(!after(&reports, "empty:amount").verdict.nodes[id].readable, "{id}");
    }
    // A test on the raw table keeps dbt from replacing anything.
    assert_eq!(advice(&runner, raw, "empty:amount").file.as_deref(), Some("models/sources.yml"));
    let said = advice(&runner, raw, "gone:status").text;
    assert!(said.starts_with("recent, stock are gone. Postgres throws a view away together with a column that it shows"), "{said}");
    // dbt only holds back what's made from both of the tables that this test is about, so it still makes the views again.
    let why = &runner.unclear(raw)[0].why;
    assert_eq!(
        why,
        "relationships on stg_orders noticed this, but it can also get to glance, where nobody can tell what it did. The notes say why."
    );
    let hidden = "glance uses only_big. That's only SQL inside other models, so there's no table that shows what gets there.";
    assert!(runner.reports(raw).1.iter().any(|note| note == hidden), "{:?}", runner.reports(raw).1);

    // What shows the raw table itself can't wait for a test.
    let raw = "table.raw.customers";
    same(
        verdicts(&runner.project(), &raid(&runner, raw, &["empty:id"])),
        &[("empty:id", "TooLate: not_null on raw.customers > names people")],
    );
    let said = advice(&runner, raw, "empty:id").text;
    assert!(
        said.contains("but names shows that table itself") && said.ends_with("Then it keeps what it has until that test passes."),
        "{said}"
    );
    shop.change("models/marts/names.sql", "view", "table");
    let why = refused(&runner, raw, &["empty:id"]);
    assert_eq!(why, "names has changed. Run the factory first, so the gremlin works with the new version.");
    run(&runner, only("table.dbt_me_marts.names"));
    same(verdicts(&runner.project(), &raid(&runner, raw, &["empty:id"])), &[("empty:id", "TooLate: not_null on raw.customers > people")]);
    let said = advice(&runner, raw, "empty:id").text;
    assert!(said.starts_with("people reads raw.customers itself, so no test can keep broken data away from it."), "{said}");
}

#[test]
fn the_gremlin_only_breaks_what_comes_in_and_is_up_to_date() {
    let Some(shop) = shop() else { return };
    let runner = shop.open();
    let raw = "table.raw.orders";
    let why = |node: &str| refused(&runner, node, &["lost"]);
    assert!(why(raw).starts_with("Run the factory first."), "{}", why(raw));
    let (code, text) = says(&shop, &["attack"]);
    assert!(code == 2 && text.contains("Another Gremlin already has this project open"), "{code} {text}");
    run(&runner, all());
    let project = runner.project();
    let breakable: Vec<&str> = project.nodes.iter().filter(|node| node.breakable).map(|node| node.name.as_str()).collect();
    assert_eq!(breakable, ["raw.customers", "raw.orders"]);
    let seed = "The gremlin only breaks raw data that comes in from somewhere else, and country is a file in your project.";
    let made = "The gremlin only breaks raw data. revenue is made from it.";
    for (node, wanted) in [
        ("table.raw.unused", "Nothing uses raw.unused, so Gremlin doesn't copy it."),
        ("table.dbt_me.country", seed),
        ("table.dbt_me_marts.revenue", made),
    ] {
        assert_eq!(why(node), wanted);
    }

    shop.write("models/marts/fresh.sql", "select id from {{ ref('stg_orders') }}");
    assert_eq!(why(raw), "fresh isn't there yet. Run the factory first.");
    fs::remove_file(shop.dir.path().join("models/marts/fresh.sql")).unwrap();
    // Revenue is made from both, so it would be about the old customers.
    shop.change("models/staging/stg_customers.sql", "id, name", "id, upper(name) as name");
    let changed = " has changed. Run the factory first, so the gremlin works with the new version.";
    assert_eq!(why(raw), format!("stg_customers{changed}"));
    // The new version doesn't work, so nothing that needs it gets its turn. The old customers are still there.
    shop.change("models/staging/stg_customers.sql", "upper(name) as name", "nobody");
    run(&runner, all());
    same(verdicts(&runner.project(), &raid(&runner, raw, &["lost"])), &[("lost", "Missed: > events")]);
    let left_out = "Left out, because it doesn't work without the gremlin either: revenue.";
    assert!(runner.reports(raw).1.iter().any(|note| note == left_out), "{:?}", runner.reports(raw).1);
    shop.change("models/staging/stg_customers.sql", "nobody", "name");
    run(&runner, all());
    // Something that has nothing to do with this can wait.
    shop.change("models/marts/countries.sql", "code, name", "code");
    same(verdicts(&runner.project(), &raid(&runner, raw, &["lost"])), &[("lost", "Missed: > board events")]);
    let settings = shop.text("profiles.yml");
    shop.write("profiles.yml", &settings.replace("threads: 4", "threads: 4, role: someone_else"));
    assert_eq!(why(raw), format!("raw.orders{changed}"));
}

/// A model that takes a while as soon as an amount is missing, or too big.
fn slow(seconds: u32) -> Option<Shop> {
    let shop = shop()?;
    let wrong = "exists (select from {{ source('raw', 'orders') }} where amount is null or amount > 1000)";
    let nap = format!(
        "select count(*) as n from {{{{ ref('stg_orders') }}}} where pg_sleep(case when id = 1 and {wrong} then {seconds} else 0 end) is not null"
    );
    shop.write("models/marts/nap.sql", &nap);
    Some(shop)
}

#[test]
fn a_raid_on_a_dbt_project_can_be_stopped() {
    let Some(shop) = slow(60) else { return };
    let runner = shop.open();
    run(&runner, all());
    let (raw, before) = ("table.raw.orders", format!("{:?}", runner.states()));
    thread::scope(|scope| {
        let raid = runner.clone().plan_attack(&request(raw, &["lost", "empty:amount", "gone:amount"]), None).unwrap();
        let work = scope.spawn(|| raid().unwrap());
        until_it_sleeps(&shop, "_trial");
        let start = Instant::now();
        runner.stop();
        let done = work.join().unwrap();
        assert_eq!((done.stopped, done.running, done.done, done.total), (true, false, 3, 5));
        assert!(start.elapsed() < Duration::from_secs(30), "{:?}", start.elapsed());
    });
    assert_eq!((databases(&shop), format!("{:?}", runner.states())), (vec![String::new()], before));
    same(verdicts(&runner.project(), &runner.reports(raw).0), &[("lost", "Missed: > board events nap")]);
}

/// It would compare what the new project makes of broken data with what the old one made of good data.
#[test]
fn a_raid_stops_when_the_project_changes() {
    let Some(shop) = slow(4) else { return };
    let runner = shop.open();
    run(&runner, all());
    let raw = "table.raw.orders";
    thread::scope(|scope| {
        let raid = runner.clone().plan_attack(&request(raw, &["empty:amount", "wild:amount"]), None).unwrap();
        let work = scope.spawn(|| raid().unwrap_err().to_string());
        until_it_sleeps(&shop, "_trial");
        // This has nothing to do with it.
        shop.change("models/marts/countries.sql", "code, name", "code");
        while runner.reports(raw).0.is_empty() {
            thread::sleep(Duration::from_millis(10));
        }
        until_it_sleeps(&shop, "_trial");
        shop.change("models/marts/revenue.sql", "sum(o.amount)", "sum(o.amount) + 1");
        assert_eq!(work.join().unwrap(), "The project changed while the gremlin was busy, so it stopped. Let it loose again.");
    });
    assert_eq!(databases(&shop), [""]);
    same(verdicts(&runner.project(), &runner.reports(raw).0), &[("empty:amount", "Missed: > board")]);
    let why = refused(&runner, raw, &[]);
    assert_eq!(why, "revenue has changed. Run the factory first, so the gremlin works with the new version.");
}

#[test]
fn the_command_says_what_dbt_noticed() {
    let (Some(program), Some(shop)) = (dbt(), shop()) else { return };
    shop.raw().batch_execute("CREATE TABLE raw.visits AS SELECT generate_series(1, 40) AS id").unwrap();
    shop.change("models/sources.yml", "- name: unused", "- name: visits\n        columns: [{name: id, data_tests: [not_null]}]");
    shop.write("models/marts/visits.sql", "{{ config(materialized='view') }} select id from {{ source('raw', 'visits') }}");
    // A hook that doesn't work when there's nothing.
    shop.change("dbt_project.yml", "now()']", "now()', 'select 1 / (select count(*) from {{ target.schema }}_marts.visits)']");
    let (code, text) = says(&shop, &["attack"]);
    assert!(
        code == 2 && text.contains("The raw data isn't here yet, so there's nothing to break. \"gremlin run\" copies it."),
        "{code} {text}"
    );
    let (code, text) = says(&shop, &["run"]);
    assert_eq!(code, 0, "{text}");
    // Two builds on good data come first. During the third one, someone saves something that doesn't work and takes it back.
    let script = format!(
        "#!/bin/sh
case \" $* \" in *' build '*) echo >> builds; [ $(wc -l < builds) -ne 3 ] || edit=yes ;; esac
[ \"$edit\" ] || exec '{program}' \"$@\"
cp models/marts/visits.sql kept
echo 'select oops' > models/marts/visits.sql
'{program}' \"$@\"
code=$?
cp kept models/marts/visits.sql
exit $code
"
    );
    shop.write("dbt.sh", &script);
    let start = shop.dir.path().join("dbt.sh");
    fs::set_permissions(&start, fs::Permissions::from_mode(0o755)).unwrap();
    let output = gremlin(&shop, &["attack", "--select", "raw.visits"]).env("GREMLIN_DBT", &start).output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{text}");
    // So that round began again. After the five attacks, there's one more on good data.
    assert_eq!(shop.text("builds").len(), 2 + 1 + 5 + 1);
    for line in [
        "For every attack, dbt builds everything after the broken table again, in a copy of the database.",
        "✗ One in ten rows never arrives      nothing noticed, and it's in visits\n",
        "! Nothing arrives at all             noticed by on-run-end 3, which stopped with an error, but already in visits\n",
        "! id is sometimes empty              noticed by not_null on raw.visits, but already in visits\n",
        "0 caught, 2 noticed too late, 3 missed, 0 harmless.",
    ] {
        assert!(text.contains(line), "{line}: {text}");
    }
    assert_eq!(databases(&shop), [""]);
}

/// Then there's nothing between the raw table and the people who look at it, apart from a test.
#[test]
fn a_dashboard_can_show_the_raw_data_itself() {
    let Some(shop) = shop() else { return };
    shop.raw().batch_execute("CREATE TABLE raw.visits AS SELECT generate_series(1, 40) AS id").unwrap();
    for folder in ["models", "snapshots", "tests"] {
        fs::remove_dir_all(shop.dir.path().join(folder)).unwrap();
    }
    shop.write("models/sources.yml", "sources: [{name: raw, tables: [{name: visits, columns: [{name: id, data_tests: [not_null]}]}]}]");
    shop.write("models/part.sql", "{{ config(materialized='ephemeral') }} select id from {{ source('raw', 'visits') }}");
    let (code, text) = says(&shop, &["run"]);
    assert_eq!(code, 0, "{text}");
    // Nobody can see what that model does.
    let (code, text) = says(&shop, &["attack"]);
    assert_eq!((code, text.trim()), (0, "There's no raw data that anything uses, so there's nothing to break."));
    let (runner, raw) = (shop.open(), "table.raw.visits");
    let why = || refused(&runner, raw, &["empty:id"]);
    assert_eq!(why(), "Nothing shows what's in raw.visits, so breaking it changes nothing.");

    let board = "exposures: [{name: board, type: dashboard, owner: {name: Someone}, depends_on: [\"source('raw', 'visits')\"]}]";
    shop.write("models/board.yml", board);
    let reports = raid(&runner, raw, &["empty:id", "lost"]);
    let wanted = [("empty:id", "TooLate: not_null on raw.visits > board"), ("lost", "Missed: > board")];
    same(verdicts(&runner.project(), &reports), &wanted);
    // When this goes wrong, dbt doesn't do anything else.
    shop.change("dbt_project.yml", "on-run-end:", "on-run-start: ['select 1 / 0']\non-run-end:");
    let said = "dbt never gets to the checks on raw.visits, not even with good data, so I can't tell what they'd notice. on-run-start: ";
    assert!(why().starts_with(said), "{}", why());
}

/// Postgres looks after these where the raw data comes from, so broken rows don't get in there either.
#[test]
fn raw_tables_still_point_at_each_other() {
    let Some(shop) = shop() else { return };
    let tie = "ALTER TABLE raw.customers ADD PRIMARY KEY (id), ADD COLUMN boss int REFERENCES raw.customers (id);
        CREATE TABLE raw.towns AS SELECT 1 AS id;
        ALTER TABLE raw.towns ADD PRIMARY KEY (id);
        ALTER TABLE raw.orders ADD CONSTRAINT who FOREIGN KEY (customer_id) REFERENCES raw.customers (id),
        ADD CONSTRAINT unchecked FOREIGN KEY (id) REFERENCES raw.customers (id) NOT VALID,
        ADD COLUMN town int DEFAULT 1 CONSTRAINT town REFERENCES raw.towns (id)";
    shop.raw().batch_execute(tie).unwrap();
    shop.change("models/sources.yml", "- name: unused", "- name: unused\n      - name: towns");
    shop.write("models/marts/towns.sql", "select * from {{ source('raw', 'towns') }}");
    // Its config is different every time that dbt starts, although nobody changes anything.
    let join = "{{ config(tags=[invocation_id]) }} select o.id, c.id as customer_id from {{ source('raw', 'orders') }} o
        join {{ source('raw', 'customers') }} c on c.id = o.customer_id";
    shop.write("models/marts/sales.sql", join);
    let contract = "  - name: sales
    config: {contract: {enforced: true}}
    constraints: [{type: foreign_key, name: buyer, columns: [customer_id], to: \"source('raw', 'customers')\", to_columns: [id]}]
    columns: [{name: id, data_type: int}, {name: customer_id, data_type: int}]
unit_tests:";
    shop.change("models/schema.yml", "unit_tests:", contract);
    let runner = shop.open();
    let ties = || {
        let all = "SELECT string_agg(conname, ' ' ORDER BY conname) FROM pg_constraint WHERE contype = 'f'";
        shop.inside().query_one(all, &[]).unwrap().get::<_, String>(0)
    };
    // The second time, there's something in the way.
    for _ in 0..2 {
        run(&runner, RunRequest { load: true, ..all() });
        assert_eq!((trouble(&runner), ties()), (list(&[("raw.unused", "New")]), "buyer customers_boss_fkey town who".into()));
    }
    // This sale is about someone who isn't there any more, until dbt makes it again.
    shop.raw().batch_execute("DELETE FROM raw.orders WHERE customer_id = 9; DELETE FROM raw.customers WHERE id = 9").unwrap();
    run(&runner, RunRequest { load: true, ..only("table.raw.customers") });
    assert_eq!(ties(), "customers_boss_fkey town who");
    run(&runner, all());
    assert_eq!((trouble(&runner), ties()), (list(&[("raw.unused", "New")]), "buyer customers_boss_fkey town who".into()));

    let reports = raid(&runner, "table.raw.orders", &["wild:customer_id", "lost"]);
    let wanted = [("lost", "Missed: > big board events sales"), ("wild:customer_id", "Caught: Postgres on raw.orders")];
    same(verdicts(&runner.project(), &reports), &wanted);
    let said = after(&reports, "wild:customer_id").verdict.alarms[0].message.clone().unwrap();
    assert!(said.contains("violates foreign key constraint \"who\""), "{said}");
    let lost = || verdicts(&runner.project(), &raid(&runner, "table.raw.customers", &["lost"]));
    same(lost(), &[("lost", "Caught: Postgres on raw.customers")]);

    // The sales are about the old customers, and dbt makes them again after this. So they keep nothing out. They read the raw
    // tables themselves, so the test on another table doesn't hold them back either. And nothing uses the towns any more, so Gremlin
    // doesn't hear about the new one.
    let news = "ALTER TABLE raw.orders DROP CONSTRAINT who; INSERT INTO raw.towns VALUES (2); UPDATE raw.orders SET town = 2 WHERE id = 1";
    shop.raw().batch_execute(news).unwrap();
    fs::remove_file(shop.dir.path().join("models/marts/towns.sql")).unwrap();
    shop.change("models/sources.yml", "- name: unused\n      - name: towns", "- name: missing");
    shop.write("models/marts/lonely.sql", "select * from {{ source('raw', 'missing') }}");
    run(&runner, RunRequest { load: true, ..all() });
    assert_eq!(
        (trouble(&runner).into_keys().collect::<Vec<_>>(), ties()),
        (vec!["lonely".into(), "raw.missing".into()], "buyer customers_boss_fkey".into())
    );
    same(lost(), &[("lost", "TooLate: relationships on stg_orders > sales")]);
}
