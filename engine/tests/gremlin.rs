//! Breaks small real projects on purpose and looks at what the gremlin says about it.

mod common;

use std::{
    fs,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use common::{cells, project, run, state, write};
use duckdb::Connection;
use gremlin::{
    attack::{Outcome, Report, State},
    engine::Engine,
    floor::{Factory, RaidRequest, RunRequest, Status},
};

fn raid(engine: &Engine, node: &str) -> Vec<Report> {
    let raid = engine.plan_raid(&RaidRequest { node: node.into(), attacks: Vec::new() }).unwrap();
    engine.execute_raid(raid).unwrap();
    engine.reports(node).0
}

fn after<'a>(reports: &'a [Report], attack: &str) -> &'a Report {
    reports.iter().find(|r| r.attack.id == attack).unwrap_or_else(|| panic!("{attack} wasn't tried"))
}

fn refused(engine: &Engine, node: &str, attacks: &[&str]) -> String {
    let request = RaidRequest { node: node.into(), attacks: attacks.iter().map(|a| a.to_string()).collect() };
    engine.plan_raid(&request).err().expect("it should have been refused").to_string()
}

const ORDERS: &str = "id,amount,note\n1,10,a\n2,20,b\n3,30,c\n";

#[test]
fn every_attack_gets_the_right_verdict() {
    let dir = project(&[
        ("seeds/orders.csv", ORDERS),
        ("models/clean.sql", "{{ config(materialized='table') }} select id, amount from {{ ref('orders') }}"),
        ("models/report.sql", "{{ config(materialized='table') }} select sum(amount) as total, count(*) as n from {{ ref('clean') }}"),
        ("models/s.yml", "models:\n  - name: clean\n    columns:\n      - {name: amount, data_tests: [not_null]}\n"),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    let reports = raid(&engine, "seed.orders");
    let outcome = |id: &str| after(&reports, id).verdict.outcome;

    // The check on clean keeps it out of the report.
    assert_eq!(outcome("empty:amount"), Outcome::Caught);
    let caught = after(&reports, "empty:amount");
    assert_eq!((caught.broken, caught.total), (1, 3));
    let alarm = &caught.verdict.alarms[0];
    assert_eq!((alarm.check.as_deref(), alarm.stops, alarm.failures), (Some("test.not_null_clean_amount"), true, Some(1)));
    assert_eq!(caught.verdict.nodes["model.clean"].state, State::Broken);
    assert_eq!(caught.verdict.nodes["model.clean"].columns, ["amount"]);
    assert_eq!(caught.verdict.nodes["model.report"].state, State::Held);
    // A build that fails is noticed too.
    assert_eq!(outcome("gone:amount"), Outcome::Caught);
    assert_eq!(after(&reports, "gone:amount").verdict.alarms[0].check, None);

    for id in ["wild:amount", "twice", "lost", "nothing"] {
        assert_eq!(outcome(id), Outcome::Missed, "{id}");
        assert_eq!(after(&reports, id).verdict.reached, ["model.report"]);
    }
    let twice = &after(&reports, "twice").verdict.nodes["model.clean"];
    assert_eq!((twice.before, twice.rows), (Some(3), Some(4)));
    for id in ["empty:note", "gone:note", "strange:note"] {
        assert_eq!(outcome(id), Outcome::Harmless, "{id}");
    }
}

/// dbt refuses a table that's listed twice, so the advice has to say where it is already.
#[test]
fn the_advice_names_the_file_that_lists_the_table() {
    let dir = project(&[
        ("seeds/orders.csv", ORDERS),
        (
            "models/about.yml",
            "seeds: [{name: orders, description: Everything sold}]\nsources: [{name: app, schema: main, tables: [{name: users}]}]\n",
        ),
        (
            "models/report.sql",
            "{{ config(materialized='table') }} select o.*, u.name from {{ ref('orders') }} o left join {{ source('app', 'users') }} u using (id)",
        ),
    ]);
    Connection::open(dir.path().join("shop.duckdb")).unwrap().execute_batch("create table users as select 1 as id, 'x' as name").unwrap();
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    for (table, attack) in [("seed.orders", "empty:amount"), ("source.app.users", "empty:name")] {
        let request = RaidRequest { node: table.into(), attacks: vec![attack.into()] };
        engine.execute_raid(engine.plan_raid(&request).unwrap()).unwrap();
        let advice = engine.details(table, attack).unwrap().advice.unwrap();
        assert_eq!(advice.file.as_deref(), Some("models/about.yml"), "{table}");
    }
}

/// As in dbt: a check runs once the table has been replaced, and a view shows whatever its tables hold.
#[test]
fn a_check_on_the_last_table_comes_too_late() {
    let dir = project(&[
        ("seeds/orders.csv", ORDERS),
        ("models/clean.sql", "{{ config(materialized='table') }} select * from {{ ref('orders') }}"),
        ("models/live.sql", "select count(amount) as filled from {{ ref('clean') }}"),
        ("models/copy.sql", "{{ config(materialized='table') }} select count(amount) as filled from {{ ref('clean') }}"),
        (
            "models/s.yml",
            "models:\n  - name: clean\n    columns:\n      - {name: amount, data_tests: [not_null]}
exposures:\n  - {name: board, type: dashboard, owner: {name: x}, depends_on: [ref('clean')]}\n",
        ),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    let reports = raid(&engine, "seed.orders");
    let verdict = &after(&reports, "empty:amount").verdict;
    assert_eq!(verdict.outcome, Outcome::TooLate);
    let mut reached = verdict.reached.clone();
    reached.sort();
    assert_eq!(reached, ["exposure.board", "model.live"]);
    assert_eq!(verdict.nodes["model.copy"].state, State::Held);
    // This time clean itself could still be built, but the view that reads it only gives errors now.
    let gone = &after(&reports, "gone:amount").verdict;
    assert_eq!((gone.outcome, gone.nodes["model.live"].readable), (Outcome::TooLate, false));
}

#[test]
fn a_view_on_raw_data_breaks_on_the_spot() {
    let dir = project(&[
        ("models/sources.yml", "sources:\n  - name: app\n    schema: main\n    tables: [{name: users}]\n"),
        ("models/u.sql", "select id, name from {{ source('app', 'users') }}"),
    ]);
    Connection::open(dir.path().join("shop.duckdb")).unwrap().execute_batch("create table users as select 7 as id, 'x' as name").unwrap();
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    let reports = raid(&engine, "source.app.users");
    let gone = &after(&reports, "gone:name").verdict;
    assert_eq!(gone.outcome, Outcome::TooLate);
    assert!(!gone.nodes["model.u"].readable);
}

#[test]
fn only_copies_get_broken() {
    let dir = project(&[
        ("models/sources.yml", "sources:\n  - name: app\n    schema: main\n    tables: [{name: users}]\n"),
        ("models/u.sql", "{{ config(materialized='table') }} select * from {{ source('app', 'users') }}"),
        ("models/h.sql", "{{ config(materialized='incremental', unique_key='id') }} select * from {{ ref('u') }}"),
        ("models/v.sql", "select count(*) as n from {{ ref('h') }}"),
    ]);
    let path = dir.path().join("shop.duckdb");
    Connection::open(&path).unwrap().execute_batch("create table users as select range as id from range(200)").unwrap();
    let before = fs::read(&path).unwrap();
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    let states = serde_json::to_value(engine.states()).unwrap();
    let rows = |id: &str| cells(&engine, id);
    let good = ["model.u", "model.h", "model.v"].map(rows);

    let reports = raid(&engine, "source.app.users");
    assert_eq!(after(&reports, "nothing").verdict.nodes["model.v"].state, State::Broken);
    assert_eq!(["model.u", "model.h", "model.v"].map(rows), good);
    assert_eq!(serde_json::to_value(engine.states()).unwrap(), states);
    assert_eq!(fs::read(&path).unwrap(), before);
    let left: Vec<_> = fs::read_dir(dir.path().join(".gremlin")).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).collect();
    assert!(!left.iter().any(|name| name.starts_with("trial")), "{left:?}");
    // The factory goes on as if nothing happened, and dbt can write again.
    Connection::open(&path).unwrap().execute_batch("insert into users values (1000)").unwrap();
    run(&engine, RunRequest::default());
    assert_eq!(cells(&engine, "model.v"), [[Some("201".to_string())]]);
}

#[test]
fn what_changes_by_itself_is_nobodys_fault() {
    let dir = project(&[
        ("seeds/orders.csv", ORDERS),
        (
            "models/stamped.sql",
            "{{ config(materialized='table') }} select id, now() as loaded_at, random() as dice, epoch(now())::bigint as second,
             (select sum(1.0 / (range + 1)) + avg(sqrt(range)) from range(300000)) as fraction from {{ ref('orders') }}",
        ),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    let reports = raid(&engine, "seed.orders");
    for id in ["empty:note", "wild:amount", "gone:amount"] {
        assert_eq!(after(&reports, id).verdict.outcome, Outcome::Harmless, "{id}: {:?}", after(&reports, id).verdict.nodes);
    }
    assert_eq!(after(&reports, "wild:id").verdict.outcome, Outcome::Missed);
    let notes = engine.reports("seed.orders").1.join(" ");
    assert!(notes.contains("stamped.dice") && notes.contains("stamped.loaded_at"), "{notes}");
}

#[test]
fn the_advice_really_works() {
    let dir = project(&[
        ("seeds/orders.csv", "id,amount,kind,placed_on\n1,10,web,2026-01-01\n2,20,web,2026-01-02\n3,30,shop,2026-01-02\n"),
        ("models/report.sql", "{{ config(materialized='table') }} select * from {{ ref('orders') }}"),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    let attacks = ["twice", "nothing", "empty:amount", "strange:kind", "wild:amount", "ahead:placed_on"];
    let reports = raid(&engine, "seed.orders");
    for (i, id) in attacks.into_iter().enumerate() {
        assert_eq!(after(&reports, id).verdict.outcome, Outcome::Missed, "{id}");
        let advice = engine.details("seed.orders", id).unwrap().advice.unwrap();
        let code = advice.code.unwrap_or_else(|| panic!("{id} has no code: {}", advice.text));
        let file = advice.file.unwrap_or(format!("models/advice_{i}.yml"));
        // Several .yml files about the same seed don't add up, so try them one by one.
        write(dir.path(), &file, &code);
        engine.reload().unwrap();
        assert!(engine.snapshot()["trials"]["seed.orders"]["reports"][0]["outdated"].as_bool().unwrap());
        let request = RaidRequest { node: "seed.orders".into(), attacks: vec![id.into()] };
        engine.execute_raid(engine.plan_raid(&request).unwrap()).unwrap();
        let again = engine.reports("seed.orders").0;
        assert_eq!(after(&again, id).verdict.outcome, Outcome::Caught, "{id}\n{code}");
        // On good data, it has nothing to say.
        run(&engine, RunRequest::default());
        assert_eq!(state(&engine, "model.report").status, Status::Built, "{id}\n{code}");
        fs::remove_file(dir.path().join(&file)).unwrap();
        engine.reload().unwrap();
    }
    // There's no ready-made check for this, and saying so beats inventing one.
    let lost = engine.details("seed.orders", "lost").unwrap().advice.unwrap();
    assert!(lost.code.is_none() && !lost.text.is_empty());
}

#[test]
fn the_evidence_shows_what_happened() {
    let dir = project(&[
        ("seeds/orders.csv", ORDERS),
        ("models/report.sql", "{{ config(materialized='table') }} select sum(amount) as total, now() as at from {{ ref('orders') }}"),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    raid(&engine, "seed.orders");
    let details = engine.details("seed.orders", "wild:amount").unwrap();
    let sample = details.sample.unwrap();
    assert_eq!(sample.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["amount, before", "amount", "id", "note"]);
    let number = |cell: &Option<String>| cell.as_ref().unwrap().parse::<i64>().unwrap();
    assert_eq!(number(&sample.rows[0][1]), number(&sample.rows[0][0]) * 100);
    let change = &details.changes[0];
    assert_eq!((change.node.as_str(), change.before.columns.len()), ("model.report", 1));
    let empty = engine.details("seed.orders", "empty:amount").unwrap().sample.unwrap();
    assert_eq!((empty.columns[0].kind.as_str(), empty.columns[1].kind.as_str()), ("INTEGER", "INTEGER"));
    assert_eq!(change.before.rows, [[Some("60".to_string())]]);
    assert_ne!(change.now.rows, change.before.rows);
}

#[test]
fn a_light_that_was_already_red_notices_nothing() {
    let dir = project(&[
        ("seeds/orders.csv", "id,amount\n1,10\n2,\n3,30\n"),
        ("models/good.sql", "{{ config(materialized='table') }} select sum(amount) as total from {{ ref('orders') }}"),
        ("models/bad.sql", "select * from {{ ref('orders') }}"),
        ("models/behind.sql", "select * from {{ ref('bad') }}"),
        ("models/broken.sql", "select nope from {{ ref('orders') }}"),
        ("models/s.yml", "models:\n  - name: bad\n    columns:\n      - {name: amount, data_tests: [not_null]}\n"),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    let reports = raid(&engine, "seed.orders");
    let verdict = &after(&reports, "empty:amount").verdict;
    assert_eq!((verdict.outcome, verdict.alarms.len()), (Outcome::Missed, 0));
    assert_eq!(verdict.reached, ["model.good"]);
    let (_, notes) = engine.reports("seed.orders");
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert!(notes[0].ends_with(": broken, behind.") && notes[1].ends_with(": not_null on bad."), "{notes:?}");
}

#[test]
fn checks_elsewhere_count_too() {
    let dir = project(&[
        ("seeds/orders.csv", "id,shop\n1,a\n2,b\n"),
        ("seeds/shops.csv", "shop\na\nb\n"),
        ("models/sold.sql", "{{ config(materialized='table') }} select * from {{ ref('orders') }}"),
        (
            "models/s.yml",
            "seeds:\n  - name: shops\n    columns:\n      - name: shop\n        data_tests:
          - relationships: {arguments: {to: ref('sold'), field: shop}}\n",
        ),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    let reports = raid(&engine, "seed.orders");
    // Every shop has a sale. That check belongs to shops, which doesn't use orders at all.
    let verdict = &after(&reports, "strange:shop").verdict;
    assert_eq!((verdict.outcome, verdict.alarms[0].node.as_str()), (Outcome::TooLate, "seed.shops"));
}

#[test]
fn odd_names_and_types_survive_an_attack() {
    let dir = project(&[
        ("models/sources.yml", "sources:\n  - name: app\n    schema: main\n    tables: [{name: odd}]\n"),
        ("models/all.sql", "{{ config(materialized='table', alias='it''s') }} select * from {{ source('app', 'odd') }}"),
    ]);
    let table =
        "create table odd as select range::integer as \"a \"\"b\", 'x' || range as \"it's\", 1.5::decimal(4,2) as d, 2.5::float as f,
        [1.5, 2] as list, {'a': 1} as pair, true as yes, 'infinity'::timestamp as forever, timestamptz '2026-01-01 00:00:00+00' as moment,
        time '10:00' as clock, 'a'::blob as raw, 200::utinyint as tiny, null as nothing, date '2026-01-01' as day, 5::hugeint as huge
        from range(120)";
    Connection::open(dir.path().join("shop.duckdb")).unwrap().execute_batch(table).unwrap();
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    assert_eq!(state(&engine, "model.all").message, None);
    let reports = raid(&engine, "source.app.odd");
    assert_eq!(reports.len(), engine.attacks("source.app.odd").unwrap().len());
    for report in &reports {
        // There's nothing to break when it's empty or endless already, or when there's no room for more.
        let impossible = ["empty:nothing", "wild:nothing", "ahead:forever", "wild:tiny", "wild:d"].contains(&report.attack.id.as_str());
        assert_eq!(report.verdict.outcome, if impossible { Outcome::Harmless } else { Outcome::Missed }, "{}", report.attack.id);
        assert_eq!(report.broken == 0, impossible, "{}", report.attack.id);
    }
}

#[test]
fn the_gremlin_only_starts_when_it_can() {
    let dir =
        project(&[("seeds/orders.csv", ORDERS), ("seeds/unused.csv", "x\n1\n"), ("models/clean.sql", "select * from {{ ref('orders') }}")]);
    let engine = Engine::open(dir.path()).unwrap();
    assert!(refused(&engine, "seed.orders", &[]).contains("Run the factory first"));
    run(&engine, RunRequest::default());
    assert!(refused(&engine, "model.clean", &[]).contains("only breaks raw data"));
    assert!(refused(&engine, "seed.unused", &[]).contains("Nothing uses unused"));
    assert!(refused(&engine, "seed.orders", &["empty:nope"]).contains("no attack called"));
    let first = engine.plan_raid(&RaidRequest { node: "seed.orders".into(), attacks: vec!["twice".into()] }).unwrap();
    assert!(refused(&engine, "seed.orders", &[]).contains("already running"));
    assert!(engine.plan(&RunRequest::default()).is_err());
    engine.execute_raid(first).unwrap();
    assert_eq!(engine.reports("seed.orders").0.len(), 1);
}

#[test]
fn a_raid_can_be_stopped() {
    let slow = "select o.*, (select count(*) from range(3000000) a, range(3000000) b where hash(a.range, b.range) = 1) as n";
    let dir = project(&[
        ("seeds/orders.csv", ORDERS),
        ("models/slow.sql", &format!("{{{{ config(materialized='table') }}}} {slow} from {{{{ ref('orders') }}}} o")),
        ("models/quick.sql", "select * from {{ ref('orders') }}"),
    ]);
    let engine = Arc::new(Engine::open(dir.path()).unwrap());
    run(&engine, RunRequest { node: Some("model.quick".into()), ..RunRequest::default() });
    let raid = engine.plan_raid(&RaidRequest { node: "seed.orders".into(), attacks: Vec::new() }).unwrap();
    let worker = {
        let engine = engine.clone();
        thread::spawn(move || engine.execute_raid(raid).unwrap())
    };
    thread::sleep(Duration::from_millis(400));
    let started = Instant::now();
    engine.stop();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(worker.join().unwrap().stopped);
    assert!(engine.reports("seed.orders").0.is_empty());
    run(&engine, RunRequest { node: Some("model.quick".into()), ..RunRequest::default() });
}

#[test]
fn every_attack_starts_from_nothing() {
    let dir = project(&[
        ("seeds/orders.csv", ORDERS),
        // This one keeps its rows, even when dbt is asked for a full refresh.
        ("models/history.sql", "{{ config(materialized='incremental', full_refresh=false) }} select * from {{ ref('orders') }}"),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    let reports = raid(&engine, "seed.orders");
    let rows = |id: &str| after(&reports, id).verdict.nodes["model.history"].rows;
    assert_eq!((rows("twice"), rows("lost"), rows("nothing")), (Some(4), Some(2), Some(0)));
    assert!(engine.reports("seed.orders").1[0].contains("incremental tables from scratch"));
}

#[test]
fn a_column_can_go_missing_from_an_empty_table() {
    let dir = project(&[
        ("models/sources.yml", "sources:\n  - name: app\n    schema: main\n    tables: [{name: users}]\n"),
        ("models/u.sql", "{{ config(materialized='table') }} select name from {{ source('app', 'users') }}"),
    ]);
    Connection::open(dir.path().join("shop.duckdb")).unwrap().execute_batch("create table users (id int, name text)").unwrap();
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    let reports = raid(&engine, "source.app.users");
    assert_eq!(after(&reports, "gone:name").verdict.outcome, Outcome::Caught);
    assert_eq!(after(&reports, "gone:id").verdict.outcome, Outcome::Harmless);
    assert!(after(&reports, "nothing").verdict.nodes.is_empty());
}

#[test]
fn a_view_that_never_says_the_same_thing_twice_is_copied_first() {
    let dir = project(&[
        ("models/sources.yml", "sources:\n  - name: app\n    schema: main\n    tables: [{name: users}]\n"),
        ("models/a.sql", "{{ config(materialized='table') }} select id, dice from {{ source('app', 'users') }}"),
    ]);
    let view = "create view users as select range as id, random() as dice, 'x' as note from range(100)";
    Connection::open(dir.path().join("shop.duckdb")).unwrap().execute_batch(view).unwrap();
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    let reports = raid(&engine, "source.app.users");
    assert_eq!(after(&reports, "wild:dice").verdict.outcome, Outcome::Missed);
    assert_eq!(after(&reports, "wild:dice").verdict.nodes["model.a"].columns, ["dice"]);
    assert_eq!(after(&reports, "gone:note").verdict.outcome, Outcome::Harmless);
    assert!(engine.reports("source.app.users").1.is_empty());
}

#[test]
fn equal_rows_are_not_all_hit_at_once() {
    let dir = project(&[
        ("models/sources.yml", "sources:\n  - name: app\n    schema: main\n    tables: [{name: clicks}, {name: own}]\n"),
        ("models/n.sql", "select count(*) as n from {{ source('app', 'clicks') }}"),
        ("models/m.sql", "select count(*) as n from {{ source('app', 'own') }}"),
    ]);
    let tables =
        "create table clicks as select 'home' as page from range(100); create table own as select range as rowid, 1 as x from range(100)";
    Connection::open(dir.path().join("shop.duckdb")).unwrap().execute_batch(tables).unwrap();
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    // The second one has a column with the name that DuckDB uses for its row numbers.
    for table in ["source.app.clicks", "source.app.own"] {
        let reports = raid(&engine, table);
        assert_eq!((after(&reports, "lost").broken, after(&reports, "twice").broken), (10, 2), "{table}");
    }
}

#[test]
fn a_dashboard_on_raw_data_is_an_end_and_an_unused_piece_of_sql_is_not() {
    let dir = project(&[
        ("seeds/orders.csv", ORDERS),
        ("seeds/shops.csv", "shop\na\nb\n"),
        ("models/e.yml", "exposures:\n  - {name: board, type: dashboard, owner: {name: x}, depends_on: [ref('orders')]}\n"),
        ("models/piece.sql", "{{ config(materialized='ephemeral') }} select * from {{ ref('shops') }}"),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    assert_eq!(after(&raid(&engine, "seed.orders"), "twice").verdict.reached, ["exposure.board"]);
    let unused = raid(&engine, "seed.shops");
    assert_eq!(after(&unused, "twice").verdict.outcome, Outcome::Harmless);
}

#[test]
fn a_warning_that_becomes_an_error_is_news() {
    let dir = project(&[
        ("seeds/orders.csv", "id,amount\n1,10\n2,\n3,30\n"),
        ("models/ids.sql", "{{ config(materialized='table') }} select id from {{ ref('orders') }}"),
        (
            "models/s.yml",
            "seeds:\n  - name: orders\n    columns:\n      - name: amount\n        data_tests: [{not_null: {config: {severity: warn}}}]\n",
        ),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    let reports = raid(&engine, "seed.orders");
    let gone = &after(&reports, "gone:amount").verdict;
    assert_eq!((gone.outcome, gone.alarms.len(), gone.alarms[0].stops), (Outcome::Caught, 1, true));
    assert!(engine.reports("seed.orders").1.join(" ").contains("not_null on orders"));
    // More of the same warning isn't.
    assert_eq!(after(&reports, "empty:amount").verdict.outcome, Outcome::Harmless);
}

#[test]
fn results_are_about_the_project_as_it_is() {
    let dir = project(&[
        ("seeds/orders.csv", "id,shop\n1,a\n2,b\n"),
        ("seeds/shops.csv", "shop\na\nb\n"),
        ("models/names.sql", "{{ config(materialized='table') }} select shop from {{ ref('shops') }}"),
        ("models/sold.sql", "{{ config(materialized='table') }} select * from {{ ref('orders') }} join {{ ref('names') }} using (shop)"),
    ]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    raid(&engine, "seed.orders");
    let outdated = |engine: &Engine| {
        engine.reload().unwrap();
        engine.snapshot()["trials"]["seed.orders"]["reports"][0]["outdated"].as_bool().unwrap()
    };
    assert!(!outdated(&engine));
    // A check on a table that doesn't use orders, but that looks at one that does.
    let check = "seeds:\n  - name: shops\n    columns:\n      - name: shop\n        data_tests:
          - relationships: {arguments: {to: ref('sold'), field: shop}}\n";
    write(dir.path(), "models/s.yml", check);
    assert!(outdated(&engine));

    // A table that only a check compares orders with.
    let compare = format!(
        "{check}  - name: orders\n    columns:\n      - name: shop\n        data_tests:
          - relationships: {{arguments: {{to: ref('towns'), field: shop}}}}\n"
    );
    write(dir.path(), "models/s.yml", &compare);
    write(dir.path(), "models/towns.sql", "select 'a' as shop union all select 'b'");
    engine.reload().unwrap();
    run(&engine, RunRequest::default());
    raid(&engine, "seed.orders");
    assert!(!outdated(&engine));
    write(dir.path(), "models/towns.sql", "select 'a' as shop union all select 'c'");
    assert!(outdated(&engine));

    // Neither the table itself nor what it's combined or compared with may be an old version.
    for (file, text) in [
        ("models/towns.sql", "select 'a' as shop union all select 'd'"),
        ("models/names.sql", "{{ config(materialized='table') }} select upper(shop) as shop from {{ ref('shops') }}"),
        ("seeds/orders.csv", "id,shop\n1,a\n2,a\n9,a\n"),
    ] {
        run(&engine, RunRequest::default());
        write(dir.path(), file, text);
        engine.reload().unwrap();
        assert!(refused(&engine, "seed.orders", &[]).contains("has changed since it was built"), "{file}");
    }
}

/// Whatever is in the data stays data, also after someone pastes a check into the project.
#[test]
fn data_never_becomes_code_in_the_advice() {
    let dir = project(&[
        ("models/sources.yml", "sources:\n  - name: app\n    schema: main\n    tables: [{name: t}]\n"),
        ("models/a.sql", "{{ config(materialized='table') }} select * from {{ source('app', 't') }}"),
    ]);
    let table = "create table t as select 'a' as fine, '{{ env_var(''SECRET'') }}' as kind, 1 as \"{% raw %}\", 'env_var(\"HOME\")' as call, 'it''s' as quote, '{{ env_var(\"HOME\") }}' as braces";
    Connection::open(dir.path().join("shop.duckdb")).unwrap().execute_batch(table).unwrap();
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    raid(&engine, "source.app.t");
    let code = |attack: &str| engine.details("source.app.t", attack).unwrap().advice.unwrap().code;
    assert!(code("strange:fine").is_some() && code("empty:kind").is_some());
    for attack in ["strange:kind", "strange:call", "strange:quote", "strange:braces", "empty:{% raw %}", "wild:{% raw %}"] {
        assert_eq!(code(attack), None, "{attack}");
    }
}

/// Nothing has run yet, so Gremlin hasn't looked at any source. The check on users needs both.
#[test]
fn checks_that_need_another_table_count_from_the_start() {
    let dir = project(&[
        (
            "models/sources.yml",
            "sources:\n  - name: app\n    schema: main\n    tables:\n      - name: users\n      - name: orders\n        columns:\n          - name: buyer
            data_tests: [{relationships: {arguments: {to: \"source('app', 'users')\", field: name}}}]\n",
        ),
        ("models/a.sql", "{{ config(materialized='table') }} select * from {{ source('app', 'orders') }}"),
    ]);
    let tables = "create table users as select 'ann' as name; create table orders as select 1 as id, 'ann' as buyer";
    Connection::open(dir.path().join("shop.duckdb")).unwrap().execute_batch(tables).unwrap();
    let engine = Engine::open(dir.path()).unwrap();
    let reports = raid(&engine, "source.app.orders");
    let verdict = &after(&reports, "strange:buyer").verdict;
    // As in dbt, it doesn't hold up a, because a doesn't use users.
    assert_eq!((verdict.outcome, verdict.alarms.len()), (Outcome::TooLate, 1));
}

#[test]
fn the_advice_quotes_names_that_mean_something_in_sql() {
    let dir = project(&[
        ("models/sources.yml", "sources:\n  - name: app\n    schema: main\n    tables: [{name: t}]\n"),
        ("models/a.sql", "{{ config(materialized='table') }} select * from {{ source('app', 't') }}"),
    ]);
    let table = "create table t as select 1 as id, 'a' as \"order\", 'b' as plain";
    Connection::open(dir.path().join("shop.duckdb")).unwrap().execute_batch(table).unwrap();
    let engine = Engine::open(dir.path()).unwrap();
    raid(&engine, "source.app.t");
    let code = |attack: &str| engine.details("source.app.t", attack).unwrap().advice.unwrap().code.unwrap();
    assert!(code("empty:order").contains("quote: true") && !code("empty:plain").contains("quote"));
    write(dir.path(), "models/sources.yml", &code("empty:order").replace("name: app", "name: app\n    schema: main"));
    engine.reload().unwrap();
    let again = raid(&engine, "source.app.t");
    assert_eq!(after(&again, "empty:order").verdict.outcome, Outcome::Caught);
}

/// The numbers are handed out by chance, next to a column that's chance itself.
#[test]
fn rows_that_shuffle_by_themselves_are_not_blamed_on_anyone() {
    let shuffled = "{{ config(materialized='table') }}
        select id, row_number() over (order by dice) as place, dice from (select *, random() as dice from {{ ref('orders') }})";
    let ids: String = (0..200).map(|id| format!("{id},x\n")).collect();
    let seed = format!("id,note\n{ids}");
    let dir = project(&[("seeds/orders.csv", &seed), ("models/shuffled.sql", shuffled)]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    let reports = raid(&engine, "seed.orders");
    assert_eq!(after(&reports, "empty:note").verdict.outcome, Outcome::Harmless);
    let id = after(&reports, "empty:id").verdict.nodes["model.shuffled"].clone();
    assert_eq!((id.columns, after(&reports, "lost").verdict.outcome), (vec!["id".to_string()], Outcome::Missed));
}
