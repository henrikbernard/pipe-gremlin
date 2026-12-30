//! Releases of a pipeline of someone's own code, to a production database that a test makes for itself. Without GREMLIN_TEST_DB
//! these tests say so and do nothing.
#![cfg(unix)]

mod lab;

use std::{
    collections::BTreeMap,
    fs,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
    thread,
    time::{Duration, Instant},
};

use gremlin::{
    production::What,
    release::{Change, Pad, Stage, Wish},
};
use lab::{
    Lab, PSQL, Shelf,
    dock::{Dock, Logins, cargo, lines, to_prod},
    lab, ready, shop,
};

fn dock(lab: Option<Lab>, before: &str) -> Option<Dock> {
    let lab = lab?;
    let mut shelf = Shelf::new()?;
    let mut real = shelf.database("prod");
    real.batch_execute(before).unwrap();
    let (server, _) = shelf.server.rsplit_once('/').unwrap();
    lab.write(".env", &format!("BUILD_DB={}\nPROD_DB={server}/{}\n", shelf.server, shelf.made[0]));
    let pad = Pad::alone(lab.dir.path()).unwrap();
    Some(Dock { lab, pad, real, shelf })
}

#[test]
fn a_pipeline_goes_to_production_and_back() {
    let Some(mut dock) = dock(shop(), "") else { return };
    let empty = dock.all();
    let (state, entry) = dock.deploy();
    assert!(state.live.is_none());
    assert_eq!(
        lines(&state),
        [
            "bronze.customers: New ? > 10",
            "bronze.orders: New ? > 100",
            "marts.sales: New ? > 10",
            "silver.customers: New ? > 10",
            "silver.orders: New ? > 100",
        ]
    );
    assert_eq!((entry.number, entry.version, entry.what), (1, 1, What::Deploy));
    assert_eq!(dock.ask("SELECT sum(total) FROM marts.sales"), "10100");
    assert_eq!(dock.ask("SELECT obj_description('silver.orders'::regclass)"), "Clean orders");
    let first = dock.all();

    // Nothing is different, so there's nothing to send.
    let state = dock.rehearse(&to_prod());
    assert_eq!((state.stage, lines(&state)), (Stage::Settled, vec![]), "{state:#?}");

    // The first run with other code.
    dock.lab.change("silver.sql", "amount::numeric", "amount::numeric + 1");
    let (state, entry) = dock.deploy();
    assert_eq!(lines(&state), ["silver.orders: Changed 100 > 100 -100 +100"]);
    assert_eq!((entry.number, dock.ask("SELECT sum(total) FROM marts.sales")), (2, "10200".into()));
    assert_eq!(state.cargo.iter().find(|item| item.name == "silver.orders").unwrap().values, ["amount"]);

    let undone = dock.undo().unwrap();
    assert_eq!((undone.number, undone.what), (3, What::Undo));
    assert_eq!(dock.all(), first);
    dock.undo().unwrap();
    assert_eq!(dock.all(), empty);
    assert!(dock.undo().unwrap_err().contains("no release"));
}

/// Gremlin knows from the last run what every step makes, although nothing is there yet.
#[test]
fn a_first_release_has_nothing_to_complain_about() {
    let Some(lab) = shop() else { return };
    drop(ready(&lab));
    let Some(dock) = dock(Some(lab), "") else { return };
    let mut events = dock.pad.subscribe();
    dock.rehearse(&to_prod());
    let mut seen = 0;
    while let Ok(event) = events.try_recv() {
        assert!(!event.contains("no step makes it"), "{event}");
        seen += usize::from(event.contains("silver.orders"));
    }
    assert!(seen > 0);
}

#[test]
fn a_refresh_runs_the_version_that_is_live() {
    let Some(mut dock) = dock(shop(), "CREATE TABLE public.source AS SELECT 100 AS n") else { return };
    dock.lab.write(
        "load.sql",
        "TRUNCATE bronze.orders, bronze.customers;
        INSERT INTO bronze.customers SELECT i, 'c' || i FROM generate_series(1, 10) i;
        INSERT INTO bronze.orders SELECT i, i % 10 + 1, (i * 2)::text FROM source, generate_series(1, n) i;",
    );
    dock.deploy();
    let (state, entry) = dock.refresh();
    assert_eq!((state.stage, entry.is_none(), lines(&state)), (Stage::Settled, true, vec![]));

    // Someone is working on the next version, and there's more data.
    dock.lab.change("silver.sql", "amount::numeric", "amount::numeric + 1");
    dock.lab.write("marts.sql", "this isn't even SQL");
    dock.real.batch_execute("UPDATE source SET n = 120").unwrap();
    let (state, entry) = dock.refresh();
    let entry = entry.unwrap_or_else(|| panic!("{state:#?}"));
    assert_eq!(lines(&state), ["bronze.orders: Changed 100 > 120 -0 +20", "silver.orders: Changed 100 > 120 -0 +20"]);
    assert_eq!((entry.number, entry.version, entry.what), (2, 1, What::Refresh));
    assert_eq!(dock.ask("SELECT sum(total) FROM marts.sales"), "14520");

    let list = dock.pad.history("prod").unwrap();
    assert_eq!(list.iter().map(|line| (line.entry.number, line.live, line.undo)).collect::<Vec<_>>(), [(2, true, true), (1, false, false)]);
}

/// A bigger pipeline: raw data comes in, a table that only grows, tables that are made again every time and views on top.
fn port() -> Option<Lab> {
    let yml = format!(
        "steps:
  - {{name: tables, run: '{PSQL} -f tables.sql', once: true}}
  - {{name: load, run: '{PSQL} -f load.sql', from: SQL Server}}
  - {{name: silver, run: '{PSQL} -f silver.sql'}}
  - {{name: marts, run: '{PSQL} -f marts.sql'}}
checks:
  silver.ships:
    id: [unique, not_null]
"
    );
    lab(
        &yml,
        &[
            (
                "tables.sql",
                "CREATE SCHEMA IF NOT EXISTS bronze; CREATE SCHEMA IF NOT EXISTS silver; CREATE SCHEMA IF NOT EXISTS marts;
                 CREATE TABLE bronze.ships (id int, name text, tons numeric);
                 CREATE TABLE silver.visits (id bigserial PRIMARY KEY, ship int NOT NULL, day date DEFAULT '2026-01-01');",
            ),
            ("load.sql", "TRUNCATE bronze.ships; INSERT INTO bronze.ships SELECT i, 'ship ' || i, i * 1.5 FROM generate_series(1, 20) i;"),
            (
                "silver.sql",
                "BEGIN;
                 DROP TABLE IF EXISTS silver.ships CASCADE;
                 CREATE TABLE silver.ships AS SELECT id, name, tons FROM bronze.ships;
                 ALTER TABLE silver.ships ADD PRIMARY KEY (id);
                 INSERT INTO silver.visits (ship) SELECT id FROM silver.ships WHERE id <= 5;
                 COMMIT;",
            ),
            (
                "marts.sql",
                "CREATE OR REPLACE VIEW marts.tonnage AS SELECT s.name, s.tons, count(v.id) AS visits
                 FROM silver.ships s LEFT JOIN silver.visits v ON v.ship = s.id GROUP BY 1, 2;",
            ),
        ],
    )
}

/// What other people have in the same database.
const OTHERS: &str = "CREATE SCHEMA reports;
    CREATE VIEW reports.heavy AS SELECT id, name FROM silver.ships WHERE tons > 10;
    CREATE VIEW reports.top AS SELECT * FROM reports.heavy WHERE id < 18;
    CREATE VIEW reports.ships AS SELECT id FROM silver.ships;
    CREATE FUNCTION reports.first() RETURNS SETOF silver.ships LANGUAGE sql AS 'SELECT * FROM silver.ships WHERE id = 1';
    CREATE FUNCTION reports.one() RETURNS text LANGUAGE sql RETURN (SELECT name FROM silver.ships WHERE id = 1);
    CREATE TABLE reports.notes (ship int REFERENCES silver.ships (id), note text);
    INSERT INTO reports.notes VALUES (3, 'late');
    GRANT USAGE ON SCHEMA reports, silver, marts TO pg_monitor;
    GRANT SELECT ON silver.ships, reports.heavy, marts.tonnage TO pg_monitor;
    COMMENT ON VIEW reports.heavy IS 'Ask Kim';";

#[test]
fn what_others_made_keeps_working() {
    let Some(mut dock) = dock(port(), "") else { return };
    dock.deploy();
    dock.real.batch_execute(OTHERS).unwrap();
    let before = dock.all();
    let number = dock.ask("SELECT max(id) FROM silver.visits");
    assert_eq!(number, "5");

    // A run that adds five visits. The table that's made again every time doesn't change.
    let (state, entry) = dock.refresh();
    assert_eq!(lines(&state), ["silver.visits: Changed 5 > 10 -0 +5"]);
    assert!(entry.is_some());
    // The next number that production gives out is free.
    assert_eq!(dock.ask("SELECT last_value + is_called::int FROM silver.visits_id_seq"), "11");
    // The steps drop the table with everything that needs it, and one of these views even has a name that's in their code.
    let theirs = "SELECT (SELECT count(*) FROM reports.ships) || ' ' || (SELECT name FROM reports.first()) || ' ' || reports.one()";
    assert_eq!(dock.ask(theirs), "20 ship 1 ship 1");
    dock.undo().unwrap();
    assert_eq!(dock.all(), before);

    // A new column in the middle, and another type.
    dock.lab.change("silver.sql", "SELECT id, name, tons FROM", "SELECT id, upper(name) AS name, 'NL' AS flag, tons::float8 AS tons FROM");
    let state = dock.rehearse(&to_prod());
    assert!(
        state.problems.iter().any(|problem| problem.starts_with("function reports.first() needs silver.ships the way it was")),
        "{:?}",
        state.problems
    );
    dock.real.batch_execute("DROP FUNCTION reports.first(), reports.one()").unwrap();
    let before = dock.all();
    let (state, _) = dock.deploy();
    assert_eq!(
        lines(&state),
        ["marts.tonnage: Changed 20 > 20", "silver.ships: Changed 20 > 20", "silver.visits: Changed 5 > 10 -0 +5"],
        "{state:#?}"
    );
    let ships = state.cargo.iter().find(|item| item.name == "silver.ships").unwrap();
    assert_eq!(ships.added.iter().map(|column| column.name.as_str()).collect::<Vec<_>>(), ["flag"]);
    assert_eq!(ships.retyped, [["tons", "numeric", "double precision"]]);
    assert_eq!(dock.ask("SELECT string_agg(name, ',' ORDER BY id) FROM reports.top WHERE id > 15"), "SHIP 16,SHIP 17");
    assert_eq!(dock.ask("SELECT obj_description('reports.heavy'::regclass)"), "Ask Kim");
    for table in ["silver.ships", "reports.heavy", "marts.tonnage"] {
        assert_eq!(dock.ask(&format!("SELECT has_table_privilege('pg_monitor', '{table}', 'SELECT')")), "true", "{table}");
    }
    assert!(dock.real.batch_execute("INSERT INTO reports.notes VALUES (99, 'no such ship')").is_err());
    dock.undo().unwrap();
    assert_eq!(dock.all(), before);
}

#[test]
fn a_view_of_others_that_would_break_stops_it() {
    let Some(mut dock) = dock(port(), "") else { return };
    dock.deploy();
    dock.real.batch_execute(OTHERS).unwrap();
    let before = dock.all();
    dock.lab.change("silver.sql", "SELECT id, name, tons FROM", "SELECT id, tons FROM");
    dock.lab.change("marts.sql", "s.name, s.tons", "s.id AS name, s.tons");
    let state = dock.rehearse(&to_prod());
    assert_eq!(state.stage, Stage::Blocked, "{state:#?}");
    assert!(state.problems.iter().any(|problem| problem.contains("reports.heavy")), "{:#?}", state.problems);
    assert_eq!(dock.all(), before);
}

#[test]
fn production_can_move_on_after_the_rehearsal() {
    let Some(mut dock) = dock(port(), "") else { return };
    dock.deploy();
    dock.lab.change("silver.sql", "SELECT id, name, tons FROM", "SELECT id, name, tons + 1 AS tons FROM");
    dock.rehearse(&to_prod());
    dock.real.batch_execute("UPDATE silver.ships SET name = 'x' WHERE id = 1").unwrap();
    let before = dock.all();
    let id = dock.pad.state().id;
    let why = format!("{:#}", dock.pad.launch(dock.pad.start().unwrap(), &id, "prod").unwrap_err());
    assert!(why.contains("silver.ships"), "{why}");
    assert_eq!((dock.pad.state().stage, dock.all()), (Stage::Blocked, before));

    // Someone wrote in a table after a release. An undo would throw that away.
    dock.deploy();
    dock.real.batch_execute("INSERT INTO silver.visits (ship) VALUES (7)").unwrap();
    let why = dock.undo().unwrap_err();
    assert!(why.contains("silver.visits"), "{why}");
}

#[test]
fn steps_that_make_the_tables_run_once() {
    // Someone made the tables in production by hand, long before Gremlin came. They already have rows.
    let sql = "CREATE SCHEMA bronze; CREATE SCHEMA silver; CREATE SCHEMA marts;
        CREATE TABLE bronze.ships (id int, name text, tons numeric);
        CREATE TABLE silver.visits (id bigserial PRIMARY KEY, ship int NOT NULL, day date DEFAULT '2026-01-01');
        INSERT INTO silver.visits (ship) SELECT 1 FROM generate_series(1, 50);";
    let Some(mut dock) = dock(port(), sql) else { return };
    let (state, _) = dock.deploy();
    assert_eq!(
        lines(&state),
        [
            "bronze.ships: Changed 0 > 20 -0 +20",
            "marts.tonnage: New ? > 20",
            "silver.ships: New ? > 20",
            "silver.visits: Changed 50 > 55 -0 +5"
        ]
    );

    // A new table in the script that makes them. Production doesn't have that one yet.
    let text = fs::read_to_string(dock.lab.dir.path().join("tables.sql")).unwrap();
    dock.lab.write(
        "tables.sql",
        &format!("{text} CREATE TABLE silver.ports (id int PRIMARY KEY, name text); INSERT INTO silver.ports VALUES (1, 'Vlissingen');"),
    );
    let (state, _) = dock.deploy();
    assert_eq!(lines(&state), ["silver.ports: New ? > 1", "silver.visits: Changed 55 > 60 -0 +5"], "{state:#?}");
    assert_eq!(dock.ask("SELECT name FROM silver.ports"), "Vlissingen");
}

#[test]
fn some_steps_only_run_after_the_release() {
    let Some(mut dock) = dock(port(), "") else { return };
    let yml = fs::read_to_string(dock.lab.dir.path().join("gremlin.yml")).unwrap();
    dock.lab.write("gremlin.yml", &yml.replace("checks:\n", &format!("  - {{name: tell, run: 'echo told >> told.txt; {PSQL} -c \"CREATE TABLE IF NOT EXISTS public.told (at timestamptz); INSERT INTO told VALUES (now())\"', only: release}}\nchecks:\n")));
    let told = |dock: &mut Dock| match dock.ask("SELECT to_regclass('told')").as_str() {
        "" => "never".to_string(),
        _ => dock.ask("SELECT count(*) FROM told"),
    };
    dock.rehearse(&to_prod());
    assert_eq!(told(&mut dock), "never");
    dock.launch();
    assert_eq!((told(&mut dock), dock.pad.state().notes), ("1".into(), vec!["After that, tell ran in production.".into()]));
    dock.refresh();
    assert_eq!(told(&mut dock), "2");
    dock.undo().unwrap();
    assert_eq!(told(&mut dock), "2");

    // Whatever goes wrong there, the release is out.
    dock.lab.change("gremlin.yml", "echo told", "false; exit 3; echo told");
    dock.lab.change("silver.sql", "SELECT id, name, tons FROM", "SELECT id, name, tons + 1 AS tons FROM");
    dock.deploy();
    let problems = dock.pad.state().problems;
    assert!(problems.len() == 1 && problems[0].contains("tell"), "{problems:?}");
    assert_eq!(dock.ask("SELECT tons FROM silver.ships WHERE id = 1"), "2.5");
    dock.undo().unwrap();
    assert_eq!(dock.pad.state().problems, Vec::<String>::new());
}

#[test]
fn a_check_that_fails_keeps_yesterday() {
    let Some(mut dock) = dock(port(), "CREATE TABLE public.source AS SELECT i AS id FROM generate_series(1, 20) i") else { return };
    dock.lab.write("load.sql", "TRUNCATE bronze.ships; INSERT INTO bronze.ships SELECT id, 'ship ' || id, 1 FROM source;");
    dock.lab.change("silver.sql", "ALTER TABLE silver.ships ADD PRIMARY KEY (id);", "");
    dock.deploy();
    let before = dock.all();
    dock.real.batch_execute("INSERT INTO source VALUES (20)").unwrap();
    let (state, entry) = dock.refresh();
    assert!(entry.is_none());
    assert_eq!((state.stage, state.problems.len()), (Stage::Blocked, 1), "{state:#?}");
    assert!(state.problems[0].contains("silver.ships: unique on id"), "{:?}", state.problems);
    dock.real.batch_execute("DELETE FROM source WHERE ctid = (SELECT max(ctid) FROM source)").unwrap();
    assert_eq!(dock.all(), before);
}

#[test]
fn what_the_code_no_longer_makes_goes_away() {
    let Some(mut dock) = dock(port(), "") else { return };
    dock.deploy();
    let before = dock.all();
    dock.lab.change(
        "marts.sql",
        "CREATE OR REPLACE VIEW marts.tonnage",
        "DROP VIEW IF EXISTS marts.tonnage; CREATE OR REPLACE VIEW marts.weight",
    );
    let (state, _) = dock.deploy();
    assert_eq!(
        lines(&state),
        ["marts.tonnage: Gone 20 > ?", "marts.weight: New ? > 20", "silver.visits: Changed 5 > 10 -0 +5"],
        "{state:#?}"
    );
    assert_eq!(dock.ask("SELECT to_regclass('marts.tonnage') IS NULL"), "true");
    dock.undo().unwrap();
    assert_eq!(dock.all(), before);
}

impl Dock {
    /// Another connection to production, as this login.
    fn connect(&self, login: &str) -> postgres::Client {
        let text = fs::read_to_string(self.lab.dir.path().join(".env")).unwrap();
        let address = text.lines().find_map(|line| line.strip_prefix("PROD_DB=")).unwrap();
        let mut config: postgres::Config = address.parse().unwrap();
        if !login.is_empty() {
            config.options(&format!("-c role={login}"));
        }
        config.connect(postgres::NoTls).unwrap()
    }
}

#[test]
fn everything_a_step_can_make_goes_along() {
    let Some(mut dock) = dock(port(), "") else { return };
    dock.lab.change(
        "silver.sql",
        "BEGIN;",
        "BEGIN;
        CREATE OR REPLACE FUNCTION silver.heavy(tons numeric) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT tons > 10';
        DO $$ BEGIN CREATE TYPE silver.size AS ENUM ('small', 'large'); EXCEPTION WHEN duplicate_object THEN END $$;",
    );
    dock.lab.change(
        "silver.sql",
        "SELECT id, name, tons FROM",
        "SELECT id, name, tons, CASE WHEN silver.heavy(tons) THEN 'large' ELSE 'small' END::silver.size AS size FROM",
    );
    dock.lab.change(
        "silver.sql",
        "ADD PRIMARY KEY (id);",
        "ADD PRIMARY KEY (id); CREATE INDEX by_name ON silver.ships (lower(name)); COMMENT ON COLUMN silver.ships.tons IS 'In tonnes';
        GRANT USAGE ON SCHEMA silver TO pg_monitor; GRANT SELECT ON silver.ships TO pg_monitor;",
    );
    dock.lab.write(
        "marts.sql",
        "DROP MATERIALIZED VIEW IF EXISTS marts.sizes;
        CREATE MATERIALIZED VIEW marts.sizes AS SELECT size, count(*) AS ships FROM silver.ships GROUP BY 1;
        CREATE UNIQUE INDEX one_each ON marts.sizes (size);",
    );
    let empty = dock.all();
    let (state, _) = dock.deploy();
    assert_eq!(
        state.also,
        [
            "The schema bronze is new.",
            "The schema marts is new.",
            "The schema silver is new.",
            "The type silver.size is new.",
            "The function silver.heavy(tons numeric) is new.",
            "pg_monitor gets SELECT on silver.ships.",
            "pg_monitor gets USAGE on the schema silver."
        ],
        "{:#?}",
        state.also
    );
    assert_eq!(dock.ask("SELECT string_agg(size || ':' || ships, ' ' ORDER BY size) FROM marts.sizes"), "small:6 large:14");
    assert_eq!(dock.ask("SELECT col_description('silver.ships'::regclass, 3)"), "In tonnes");
    assert_eq!(dock.ask("SELECT has_table_privilege('pg_monitor', 'silver.ships', 'SELECT')"), "true");
    let first = dock.all();

    // Only what the function does is different.
    dock.lab.change("silver.sql", "tons > 10", "tons > 20");
    let (state, _) = dock.deploy();
    assert_eq!(state.also, ["The function silver.heavy(tons numeric) changes."]);
    assert_eq!(
        lines(&state),
        ["marts.sizes: Changed 2 > 2 -2 +2", "silver.ships: Changed 20 > 20 -7 +7", "silver.visits: Changed 5 > 10 -0 +5"]
    );
    assert_eq!(dock.ask("SELECT string_agg(size || ':' || ships, ' ' ORDER BY size) FROM marts.sizes"), "small:13 large:7");
    dock.undo().unwrap();
    assert_eq!(dock.all(), first);
    dock.undo().unwrap();
    assert_eq!(dock.all(), empty);
}

#[test]
fn an_earlier_version_can_go_out_again() {
    let Some(mut dock) = dock(port(), "") else { return };
    dock.deploy();
    let ships = "SELECT sum(tons) FROM silver.ships";
    let old = dock.ask(ships);
    dock.lab.change("silver.sql", "SELECT id, name, tons FROM", "SELECT id, name, tons + 1 AS tons FROM");
    dock.deploy();
    assert_ne!(dock.ask(ships), old);
    let state = dock.rehearse(&Wish { from: Some(1), ..to_prod() });
    assert_eq!((state.stage, state.from), (Stage::Ready, Some(1)), "{state:#?}");
    let entry = dock.launch();
    assert_eq!((entry.number, entry.version, dock.ask(ships)), (3, 1, old));
    // And that's what a refresh goes on with.
    let (_, entry) = dock.refresh();
    assert_eq!(entry.unwrap().version, 1);

    // The same database, but nobody could tell from what it's called now.
    let env = dock.lab.text(".env");
    let real = env.lines().find(|line| line.starts_with("PROD_DB=")).unwrap();
    let [host, other] = if real.contains("127.0.0.1") { ["127.0.0.1", "localhost"] } else { ["localhost", "127.0.0.1"] };
    dock.lab.write(".env", &env.replace(real, &real.replace(host, other)));
    let refusal = |dock: &Dock| dock.pad.refresh(dock.pad.start().unwrap(), "prod").unwrap_err().to_string();
    let why = refusal(&dock);
    assert!(why.contains(&format!("This would now go to {other}")) && why.contains("different than in release 4"), "{why}");
    dock.rehearse(&Wish { from: Some(1), ..to_prod() });
    dock.launch();
    assert_eq!(dock.refresh().1.map(|entry| (entry.number, entry.version)), Some((6, 1)));
    dock.lab.write(".env", &env);
    assert!(refusal(&dock).contains(&format!("This would now go to {host}")));

    let folder = dock.lab.dir.path().join(".gremlin/releases");
    let first = dock.pad.history("prod").unwrap().pop().unwrap().entry;
    fs::write(folder.join(&first.id).join("project/silver.sql"), "DROP TABLE silver.visits").unwrap();
    let why = refusal(&dock);
    assert!(why.contains("Something changed the files"), "{why}");
}

#[test]
fn everything_can_be_made_again() {
    let Some(mut dock) = dock(port(), "") else { return };
    dock.deploy();
    dock.refresh();
    assert_eq!(dock.ask("SELECT count(*) FROM silver.visits"), "10");
    dock.real.batch_execute("CREATE TABLE silver.mine (id int); INSERT INTO silver.mine VALUES (1)").unwrap();
    let state = dock.rehearse(&Wish { full_refresh: true, ..to_prod() });
    assert_eq!(lines(&state), ["silver.visits: Changed 10 > 5 -5 +0"], "{state:#?}");
    dock.launch();
    assert_eq!((dock.ask("SELECT count(*) FROM silver.visits"), dock.ask("SELECT count(*) FROM silver.mine")), ("5".into(), "1".into()));
}

impl Dock {
    /// Makes these logins, and lets the project use the first one for production.
    fn logins<const N: usize>(&self, names: [&str; N]) -> ([String; N], Logins) {
        let id = gremlin::release::new_id().unwrap();
        let names = names.map(|name| format!("test_{name}_{id}"));
        let mut logins = Logins { real: self.connect(""), names: names.to_vec() };
        for name in &names {
            logins.real.batch_execute(&format!("CREATE ROLE {name} LOGIN PASSWORD 'x'")).unwrap();
        }
        let text = fs::read_to_string(self.lab.dir.path().join(".env")).unwrap();
        let line = text.lines().find(|line| line.starts_with("PROD_DB=")).unwrap();
        let (_, rest) = line.split_once("://").unwrap();
        let place = rest.split_once('@').map_or(rest, |(_, place)| place);
        self.lab.write(".env", &text.replace(line, &format!("PROD_DB=postgresql://{}:x@{place}", names[0])));
        (names, logins)
    }
}

#[test]
fn a_login_that_may_not_do_it_hears_what_helps() {
    let Some(mut dock) = dock(port(), "") else { return };
    dock.deploy();
    let ([name], _logins) = dock.logins(["reader"]);
    dock.real
        .batch_execute(&format!(
            "GRANT USAGE ON SCHEMA bronze, silver, marts, gremlin TO {name}; GRANT SELECT ON ALL SEQUENCES IN SCHEMA silver TO {name};
             GRANT SELECT ON ALL TABLES IN SCHEMA bronze, silver, marts, gremlin TO {name}"
        ))
        .unwrap();
    let state = dock.rehearse(&to_prod());
    dock.pad.discard();
    assert_eq!(state.stage, Stage::Blocked);
    let has = |what: &str| state.problems.iter().any(|problem| problem.contains(what));
    assert!(has("GRANT CREATE ON DATABASE") && has("ALTER TABLE") && has("OWNER TO"), "{:#?}", state.problems);
}

#[test]
fn files_that_steps_write_stay_with_the_release() {
    let Some(dock) = dock(port(), "") else { return };
    let yml = fs::read_to_string(dock.lab.dir.path().join("gremlin.yml")).unwrap();
    let count =
        "  - {name: count, run: 'n=$(cat state/runs.txt 2>/dev/null || echo 0); mkdir -p state; echo $((n + 1)) > state/runs.txt'}\n";
    dock.lab.write("gremlin.yml", &yml.replace("checks:\n", &format!("{count}checks:\n")));
    let runs = dock.lab.dir.path().join("state/runs.txt");
    let runs = || fs::read_to_string(&runs).ok().map(|text| text.trim().to_string());
    dock.rehearse(&Wish { no_attacks: false, ..to_prod() });
    assert_eq!(runs(), None);
    dock.launch();
    assert_eq!(runs().as_deref(), Some("1"));
    dock.refresh();
    assert_eq!(runs().as_deref(), Some("2"));
    // A rehearsal that nobody confirms leaves nothing behind.
    dock.lab.change("silver.sql", "SELECT id, name, tons FROM", "SELECT id, name, tons + 1 AS tons FROM");
    dock.rehearse(&to_prod());
    dock.pad.discard();
    assert_eq!(runs().as_deref(), Some("2"));
}

#[test]
fn the_gremlin_attacks_a_release_and_leaves_it_alone() {
    let Some(mut dock) = dock(port(), "") else { return };
    let state = dock.rehearse(&Wish { no_attacks: false, ..to_prod() });
    assert!(state.attacks > 5 && !state.holes.is_empty(), "{state:#?}");
    let entry = dock.launch();
    assert_eq!((entry.attacks, entry.got_through.len()), (state.attacks, state.holes.len()));
    assert_eq!(dock.ask("SELECT sum(tons) FROM silver.ships"), "315.0");
    // Nothing is left on the server that it was built on.
    let mut left = dock.lab.admin();
    let sql =
        "SELECT count(*) FROM pg_database WHERE datname LIKE 'gremlin_lab_%' AND shobj_description(oid, 'pg_database') LIKE '%' || $1";
    assert_eq!(left.query_one(sql, &[&entry.id]).unwrap().get::<_, i64>(0), 0);
}

#[test]
fn whoever_reads_sees_all_of_it_or_nothing() {
    let Some(dock) = dock(port(), "") else { return };
    dock.deploy();
    dock.lab.change("silver.sql", "SELECT id, name, tons FROM", "SELECT id, 'x' AS extra, name, tons + 1000 AS tons FROM");
    dock.rehearse(&to_prod());
    let (done, looks) = (AtomicBool::new(false), AtomicU32::new(0));
    let mut reader = dock.connect("");
    let id = dock.pad.state().id;
    let (seen, trouble) = thread::scope(|scope| {
        let reads = scope.spawn(|| {
            let mut seen: BTreeMap<String, u32> = BTreeMap::new();
            let mut trouble = Vec::new();
            while !done.load(Ordering::Relaxed) {
                match reader.query_one("SELECT concat(min(tons) > 1000, ' ', max(tons) > 1000, ' ', max(visits)) FROM marts.tonnage", &[]) {
                    Ok(row) => *seen.entry(row.get(0)).or_default() += 1,
                    Err(why) => trouble.push(why.as_db_error().map_or(why.to_string(), |why| format!("{why:?}"))),
                }
                looks.fetch_add(1, Ordering::Relaxed);
            }
            (seen, trouble)
        });
        // Someone else is in the middle of reading it, and takes their time.
        let mut slow = dock.connect("");
        let holds = scope.spawn(move || {
            slow.batch_execute("BEGIN; SELECT * FROM marts.tonnage").unwrap();
            thread::sleep(Duration::from_millis(1500));
            slow.batch_execute("COMMIT").unwrap();
        });
        thread::sleep(Duration::from_millis(200));
        let sent = dock.pad.launch(dock.pad.start().unwrap(), &id, "prod");
        let (before, start) = (looks.load(Ordering::Relaxed), Instant::now());
        thread::sleep(Duration::from_millis(200));
        // On a busy computer, that isn't always enough to look often.
        while looks.load(Ordering::Relaxed) - before < 25 && start.elapsed() < Duration::from_secs(20) {
            thread::sleep(Duration::from_millis(10));
        }
        // Before anything can go wrong here, or the others would never stop.
        done.store(true, Ordering::Relaxed);
        holds.join().unwrap();
        sent.unwrap();
        reads.join().unwrap()
    });
    assert_eq!(trouble, Vec::<String>::new());
    assert_eq!(seen.keys().collect::<Vec<_>>(), ["f f 1", "t t 2"], "{seen:?}");
    assert!(seen.values().all(|count| *count > 20), "{seen:?}");
}

#[test]
fn someone_can_stop_waiting_for_others() {
    let Some(mut dock) = dock(port(), "") else { return };
    dock.deploy();
    dock.lab.change("silver.sql", "SELECT id, name, tons FROM", "SELECT id, 'x' AS extra, name, tons FROM");
    dock.rehearse(&to_prod());
    let before = dock.all();
    let mut slow = dock.connect("");
    slow.batch_execute("SET application_name = 'coffee'; BEGIN; SELECT * FROM silver.ships").unwrap();
    let id = dock.pad.state().id;
    let (waiting, stopped, result) = thread::scope(|scope| {
        let launch = scope.spawn(|| dock.pad.launch(dock.pad.start().unwrap(), &id, "prod"));
        let waiting = (0..200).find_map(|_| {
            thread::sleep(Duration::from_millis(50));
            dock.pad.state().waiting
        });
        (waiting, dock.pad.stop(), launch.join().unwrap())
    });
    assert!(waiting.as_deref().is_some_and(|who| who.contains("coffee")), "{waiting:?}");
    assert!(stopped);
    assert!(format!("{:#}", result.unwrap_err()).contains("Stopped"));
    slow.batch_execute("COMMIT").unwrap();
    assert_eq!((dock.pad.state().stage, dock.all()), (Stage::Ready, before));
    dock.launch();
    assert_eq!(dock.ask("SELECT min(extra) FROM silver.ships"), "x");
}

#[test]
fn every_check_runs_also_on_what_no_step_touched() {
    let Some(dock) = dock(port(), "") else { return };
    // This one only adds a visit when there's a new ship.
    dock.lab.change("silver.sql", "WHERE id <= 5;", "WHERE id <= 5 AND id NOT IN (SELECT ship FROM silver.visits);");
    dock.deploy();
    let (state, entry) = dock.refresh();
    assert_eq!(
        (state.stage, lines(&state), state.notes.len(), entry.is_none()),
        (Stage::Settled, vec![], 0, true),
        "{:?} {:?}",
        state.notes,
        state.cargo.iter().map(|item| (&item.name, item.before, item.after)).collect::<Vec<_>>()
    );

    dock.lab.change("gremlin.yml", "checks:\n", "checks:\n  silver.visits:\n    ship: {accepted_values: [1, 2, 3, 4]}\n");
    let state = dock.rehearse(&to_prod());
    assert_eq!(state.stage, Stage::Blocked);
    assert!(state.problems[0].contains("silver.visits: accepted_values on ship found 1 bad rows"), "{:?}", state.problems);
}

#[test]
fn many_rows_can_change_at_once() {
    let lab = lab(
        &format!("steps:\n  - {{name: load, run: '{PSQL} -f load.sql'}}\n"),
        &[(
            "load.sql",
            "DROP TABLE IF EXISTS big; CREATE TABLE big AS SELECT i AS id, 'row ' || i AS what, 1 AS day FROM generate_series(1, 120000) i; ALTER TABLE big ADD PRIMARY KEY (id);",
        )],
    );
    let Some(mut dock) = dock(lab, "") else { return };
    dock.deploy();
    dock.real.batch_execute("CREATE VIEW mine AS SELECT day, count(*) FROM big GROUP BY 1").unwrap();
    let before = dock.all();
    dock.lab.change("load.sql", "1 AS day", "2 AS day");
    let (state, _) = dock.deploy();
    assert_eq!(lines(&state), ["big: Changed 120000 > 120000 -120000 +120000"], "{state:#?}");
    assert_eq!(dock.ask("SELECT day || ' ' || count FROM mine"), "2 120000");
    dock.undo().unwrap();
    assert_eq!(dock.all(), before);
}

#[test]
fn what_others_started_to_use_stays_after_an_undo() {
    let Some(mut dock) = dock(port(), "") else { return };
    dock.deploy();
    dock.lab.change(
        "marts.sql",
        "CREATE OR REPLACE VIEW marts.tonnage",
        "CREATE SCHEMA IF NOT EXISTS extra; DROP TABLE IF EXISTS extra.kinds; DROP TYPE IF EXISTS extra.kind;
         CREATE TYPE extra.kind AS ENUM ('a', 'b'); CREATE TABLE extra.kinds (kind extra.kind);
         CREATE OR REPLACE FUNCTION extra.twice(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x * 2';
         CREATE OR REPLACE VIEW marts.tonnage",
    );
    dock.lab.change("gremlin.yml", "checks:\n", "checks:\n  extra.kinds:\n    kind: not_null\n");
    let (state, _) = dock.deploy();
    let new = ["The schema extra is new.", "The type extra.kind is new.", "The function extra.twice(x integer) is new."];
    assert!(new.iter().all(|text| state.also.iter().any(|also| also == text)), "{:?}", state.also);
    dock.real
        .batch_execute("CREATE TABLE extra.mine AS SELECT 'a'::extra.kind AS kind; CREATE VIEW extra.four AS SELECT extra.twice(2) AS x")
        .unwrap();
    dock.undo().unwrap();
    assert_eq!(dock.ask("SELECT (SELECT kind FROM extra.mine) || ' ' || (SELECT x FROM extra.four)"), "a 4");
    assert_eq!(dock.ask("SELECT to_regclass('extra.kinds') IS NULL"), "true");
}

#[test]
fn what_only_counts_in_the_rehearsal_is_said() {
    let Some(mut dock) = dock(port(), "") else { return };
    dock.lab.change(
        "marts.sql",
        "CREATE OR REPLACE VIEW",
        "ALTER DEFAULT PRIVILEGES IN SCHEMA marts GRANT SELECT ON TABLES TO pg_monitor; CREATE OR REPLACE VIEW",
    );
    let (state, _) = dock.deploy();
    assert!(state.notes.iter().any(|note| note.contains("ALTER DEFAULT PRIVILEGES")), "{:?}", state.notes);
    // The view did get the right in the rehearsal, so it has that in production as well.
    assert!(state.also.contains(&"pg_monitor gets SELECT on marts.tonnage.".to_string()), "{:?}", state.also);
    assert_eq!(dock.ask("SELECT has_table_privilege('pg_monitor', 'marts.tonnage', 'SELECT')"), "true");
}

#[test]
fn an_old_schedule_does_not_go_unnoticed() {
    let Some(mut dock) = dock(port(), "") else { return };
    dock.deploy();
    // The scripts still run by themselves every night. The next release shows what they did, and an undo doesn't throw it away.
    dock.real.batch_execute("INSERT INTO silver.visits (ship) VALUES (7)").unwrap();
    let why = dock.undo().unwrap_err();
    assert!(why.contains("silver.visits"), "{why}");
    let (state, _) = dock.refresh();
    assert_eq!(cargo(&state)["silver.visits"], "Changed 6 > 11 -0 +5");
    dock.undo().unwrap();
    assert_eq!(dock.ask("SELECT count(*) FROM silver.visits"), "6");
}

#[test]
fn the_terminal_releases_your_own_code_too() {
    let Some(mut dock) = dock(port(), "") else { return };
    let root = dock.lab.dir.path().to_path_buf();
    let gremlin = |args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_gremlin"));
        let output = command.args(args).args(["--target", "prod"]).arg(&root).stdin(Stdio::null()).output().unwrap();
        (output.status.code().unwrap(), String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr))
    };
    let (code, text) = gremlin(&["refresh"]);
    assert!(code != 0 && text.contains("Nothing was released to prod from here yet"), "{text}");
    let (code, text) = gremlin(&["deploy", "--dry-run", "--no-attacks"]);
    assert!(code == 0 && text.contains("silver.ships") && text.contains("The schema silver is new."), "{text}");
    // Without anyone who can type the name, nothing goes out.
    let (code, text) = gremlin(&["deploy", "--no-attacks"]);
    assert!(code != 0 && text.contains("silver.ships"), "{text}");
    assert_eq!(dock.ask("SELECT count(*) FROM pg_namespace WHERE nspname IN ('silver', 'gremlin')"), "0");

    dock.deploy();
    let (code, text) = gremlin(&["refresh"]);
    assert!(code == 0 && text.contains("silver.visits") && text.contains("Release 2 is in prod."), "{text}");
    let (code, text) = gremlin(&["releases"]);
    assert!(code == 0 && text.lines().count() == 2 && text.contains("live") && text.contains("refresh"), "{text}");
    // A step that only runs in production can go wrong when the release is out already.
    let yml = fs::read_to_string(dock.lab.dir.path().join("gremlin.yml")).unwrap();
    dock.lab.write("gremlin.yml", &yml.replace("checks:\n", "  - {name: mail, run: 'exit 3', only: release}\nchecks:\n"));
    dock.deploy();
    let (code, text) = gremlin(&["refresh"]);
    assert!(code == 1 && text.contains("Release 4 is in prod.") && text.contains("The release is out, but the step mail"), "{text}");
}

#[test]
fn the_example_goes_to_production() {
    let Some(mut dock) = dock(lab::cafe(), "") else { return };
    dock.lab.write(".env", &fs::read_to_string(dock.lab.dir.path().join(".env")).unwrap().replace("BUILD_DB=", "GREMLIN_DB="));
    let (state, _) = dock.deploy();
    assert_eq!(state.cargo.iter().filter(|item| item.change == Change::New).count(), state.cargo.len(), "{:?}", lines(&state));
    // Some people still have the card of a customer who was removed. That's a warning.
    assert!(state.notes.iter().any(|note| note.contains("silver.sales") && note.contains("12 bad rows")), "{:?}", state.notes);
    let sales = dock.ask("SELECT count(*) FROM marts.sales_per_day");
    let before = dock.all();

    dock.lab.change("sql/silver/3_sales.sql", "WHERE s.voided = 0", "WHERE true");
    let (state, _) = dock.deploy();
    assert!(cargo(&state).contains_key("silver.sales"), "{:?}", lines(&state));
    dock.undo().unwrap();
    assert_eq!((dock.ask("SELECT count(*) FROM marts.sales_per_day"), dock.all()), (sales, before));
    let (state, _) = dock.refresh();
    assert!(state.problems.is_empty(), "{:?}", state.problems);
}

/// Something that's in production already, and that a step called more does something with.
fn more(before: &str, sql: &str) -> Option<Dock> {
    let lab = port()?;
    lab.change("gremlin.yml", "checks:\n", &format!("  - {{name: more, run: '{PSQL} -f more.sql'}}\nchecks:\n"));
    lab.write("more.sql", sql);
    dock(Some(lab), before)
}

#[test]
fn rights_that_a_step_gives_and_takes_go_along() {
    let Some(mut dock) = more(
        "CREATE SCHEMA core; CREATE TABLE core.open (id int); GRANT SELECT ON core.open TO PUBLIC; GRANT SELECT (id) ON core.open TO pg_monitor;
         CREATE VIEW core.old AS SELECT id FROM core.open; GRANT SELECT ON core.old TO pg_monitor;
         CREATE FUNCTION core.secret() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'SELECT 42';
         REVOKE ALL ON FUNCTION core.secret() FROM PUBLIC; GRANT EXECUTE ON FUNCTION core.secret() TO pg_monitor;
         CREATE FUNCTION core.shut() RETURNS int LANGUAGE sql AS 'SELECT 1';",
        "REVOKE SELECT ON core.open FROM PUBLIC; DROP FUNCTION IF EXISTS core.secret(); DROP VIEW IF EXISTS core.old;
         CREATE OR REPLACE FUNCTION core.mine() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'SELECT 7';
         REVOKE ALL ON FUNCTION core.mine() FROM PUBLIC; REVOKE ALL ON FUNCTION core.shut() FROM PUBLIC;",
    ) else {
        return;
    };
    let before = dock.all();
    let (state, _) = dock.deploy();
    for line in [
        "Everyone loses SELECT on core.open.",
        "Everyone loses EXECUTE on the function core.shut().",
        "The function core.secret() goes away.",
    ] {
        assert!(state.also.iter().any(|also| also == line), "{line} {:#?}", state.also);
    }
    let everyone =
        "EXISTS (SELECT FROM pg_proc p, aclexplode(coalesce(proacl, acldefault('f', proowner))) a WHERE a.grantee = 0 AND p.oid = ";
    assert_eq!(dock.ask(&format!("SELECT {everyone}'core.mine()'::regprocedure)")), "false");
    assert_eq!(dock.ask(&format!("SELECT {everyone}'core.shut()'::regprocedure)")), "false");
    assert_eq!(
        dock.ask("SELECT relacl::text LIKE '%{=r/%' OR relacl::text LIKE '%,=r/%' FROM pg_class WHERE oid = 'core.open'::regclass"),
        "false"
    );
    // Nothing is different after that.
    let (state, entry) = dock.refresh();
    assert_eq!((state.also, entry.is_some()), (vec![], true));
    dock.undo().unwrap();
    dock.undo().unwrap();
    assert_eq!(dock.all(), before);
}

#[test]
fn what_someone_else_changed_meanwhile_stays() {
    let Some(mut dock) = more(
        "CREATE SCHEMA core; CREATE FUNCTION core.rate() RETURNS int LANGUAGE sql AS 'SELECT 1'",
        "CREATE OR REPLACE FUNCTION core.rate() RETURNS int LANGUAGE sql AS 'SELECT 2'",
    ) else {
        return;
    };
    let launch = |dock: &Dock| {
        let id = dock.pad.state().id;
        format!("{:#}", dock.pad.launch(dock.pad.start().unwrap(), &id, "prod").unwrap_err())
    };
    let fix = "CREATE OR REPLACE FUNCTION core.rate() RETURNS int LANGUAGE sql AS 'SELECT 3'";
    dock.rehearse(&to_prod());
    dock.real.batch_execute(fix).unwrap();
    let why = launch(&dock);
    assert!(why.contains("core.rate()"), "{why}");
    assert_eq!(dock.ask("SELECT core.rate()"), "3");
    dock.deploy();
    dock.real.batch_execute(fix).unwrap();
    let why = dock.undo().unwrap_err();
    assert!(why.contains("core.rate()"), "{why}");
    assert_eq!(dock.ask("SELECT core.rate()"), "3");

    // Someone took a number, and hasn't done anything with it yet.
    dock.rehearse(&to_prod());
    let next = "SELECT nextval('silver.visits_id_seq')";
    assert_eq!(dock.ask(next), "6");
    let why = launch(&dock);
    assert!(why.contains("silver.visits_id_seq"), "{why}");
    dock.deploy();
    assert_eq!((dock.ask("SELECT max(id) FROM silver.visits"), dock.ask(next)), ("11".into(), "12".into()));
    dock.undo().unwrap();
    assert_eq!((dock.ask("SELECT max(id) FROM silver.visits"), dock.ask(next)), ("5".into(), "13".into()));
}

#[test]
fn columns_can_have_any_name() {
    let Some(mut dock) = more(
        "CREATE SCHEMA core; CREATE TABLE core.odd (old int, new int, h1 int, h2 int, n int, place int, pair int, \"row\" int, row_of_gremlin int);
         INSERT INTO core.odd SELECT i, i, i, i, i, i, i, i, i FROM generate_series(1, 9) i",
        "UPDATE core.odd SET new = new + 1 WHERE old <= 3",
    ) else {
        return;
    };
    let before = dock.all();
    let (state, _) = dock.deploy();
    assert_eq!(cargo(&state)["core.odd"], "Changed 9 > 9 -3 +3");
    assert_eq!(dock.ask("SELECT sum(new) FROM core.odd"), "48");
    dock.undo().unwrap();
    assert_eq!(dock.all(), before);
    dock.rehearse(&to_prod());
    dock.real.batch_execute("UPDATE core.odd SET new = 0 WHERE old = 9").unwrap();
    let id = dock.pad.state().id;
    let why = format!("{:#}", dock.pad.launch(dock.pad.start().unwrap(), &id, "prod").unwrap_err());
    assert!(why.contains("core.odd"), "{why}");
}

#[test]
fn a_materialized_view_can_be_empty_or_behind() {
    let Some(mut dock) = more(
        "CREATE SCHEMA core; CREATE TABLE core.raw (id int); CREATE MATERIALIZED VIEW core.none AS SELECT id FROM core.raw WITH NO DATA;
         CREATE MATERIALIZED VIEW core.late AS SELECT count(*) AS n FROM core.raw; INSERT INTO core.raw VALUES (1), (2);",
        "SELECT to_regclass('core.none'); CREATE TABLE IF NOT EXISTS silver.seen (n int); TRUNCATE silver.seen; INSERT INTO silver.seen SELECT n FROM core.late",
    ) else {
        return;
    };
    let (state, _) = dock.deploy();
    assert!(state.notes.iter().any(|note| note.starts_with("The steps read core.late")), "{:#?}", state.notes);
    assert_eq!(dock.ask("SELECT (SELECT n FROM core.late) || ' ' || (SELECT n FROM silver.seen)"), "0 2");
    assert_eq!(dock.ask("SELECT relispopulated FROM pg_class WHERE oid = 'core.none'::regclass"), "false");
    dock.real.batch_execute("REFRESH MATERIALIZED VIEW core.late").unwrap();
    let (state, _) = dock.refresh();
    assert!(!state.notes.iter().any(|note| note.starts_with("The steps read")), "{:#?}", state.notes);
}

#[test]
fn a_function_that_others_need_stays() {
    let Some(mut dock) = more(
        "CREATE SCHEMA core; CREATE FUNCTION core.twice(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x * 2';
         CREATE SCHEMA reports; CREATE VIEW reports.four AS SELECT core.twice(2) AS x;",
        "DROP FUNCTION IF EXISTS core.twice(int)",
    ) else {
        return;
    };
    let (state, _) = dock.deploy();
    assert!(state.notes.iter().any(|note| note.contains("core.twice(x integer), but it stays")), "{:#?}", state.notes);
    assert!(!state.also.iter().any(|also| also.contains("core.twice")), "{:#?}", state.also);
    assert_eq!(dock.ask("SELECT x FROM reports.four"), "4");
}

#[test]
fn an_undo_only_puts_back_what_nobody_touched() {
    let Some(mut dock) = dock(port(), "") else { return };
    dock.deploy();
    dock.lab.change("silver.sql", "SELECT id, name, tons FROM", "SELECT id, name, tons::float8 AS tons FROM");
    dock.deploy();
    let old = dock.ask("SELECT oid::regclass FROM pg_class WHERE relname = 'ships' AND relnamespace::regnamespace::text ~ '^gremlin'");
    dock.real.batch_execute(&format!("UPDATE {old} SET tons = 0 WHERE id = 1")).unwrap();
    let before = dock.all();
    let why = dock.undo().unwrap_err();
    assert!(why.contains("kept the rows of silver.ships"), "{why}");
    assert_eq!(dock.all(), before);
}

#[test]
fn a_full_refresh_notices_what_nobody_expected() {
    let Some(mut dock) = dock(port(), "") else { return };
    dock.deploy();
    dock.real.batch_execute("CREATE TABLE silver.surprise (id int); INSERT INTO silver.surprise VALUES (1)").unwrap();
    dock.lab.change(
        "silver.sql",
        "BEGIN;",
        "BEGIN; DO $$ BEGIN EXECUTE 'CREATE TABLE IF NOT EXISTS silver.' || 'sur' || 'prise AS SELECT 5 AS id'; END $$;",
    );
    let state = dock.rehearse(&Wish { full_refresh: true, ..to_prod() });
    assert_eq!(cargo(&state)["silver.surprise"], "Changed 1 > 1 -1 +1", "{state:#?}");
    dock.real.batch_execute("INSERT INTO silver.surprise VALUES (2)").unwrap();
    let why = format!("{:#}", dock.pad.launch(dock.pad.start().unwrap(), &state.id, "prod").unwrap_err());
    assert!(why.contains("silver.surprise"), "{why}");
}

#[test]
fn a_step_can_throw_files_away_and_write_code() {
    let Some(dock) = dock(port(), "") else { return };
    let steps =
        "  - {name: files, run: 'rm -f todo.txt; [ -f made.sql ] || echo \"SELECT 1;\" > made.sql; echo \"-- again\" >> notes.sql'}\n";
    dock.lab.change("gremlin.yml", "checks:\n", &format!("{steps}checks:\n"));
    dock.lab.write("todo.txt", "everything");
    dock.lab.write("notes.sql", "-- first\n");
    let there = |name: &str| fs::read_to_string(dock.lab.dir.path().join(name)).ok();
    let state = dock.rehearse(&Wish { no_attacks: false, ..to_prod() });
    assert!(state.notes.iter().any(|note| note.starts_with("The steps write in notes.sql themselves")), "{:#?}", state.notes);
    assert!(there("todo.txt").is_some() && there("made.sql").is_none());
    dock.launch();
    assert!(there("todo.txt").is_none());
    assert_eq!((there("made.sql").as_deref(), there("notes.sql").as_deref()), (Some("SELECT 1;\n"), Some("-- first\n-- again\n")));

    // This time nobody writes it, so it's a part of the version like everything else.
    dock.lab.change("silver.sql", "SELECT id, name, tons FROM", "SELECT id, name, tons + 1 AS tons FROM");
    dock.deploy();
    let (_, entry) = dock.refresh();
    assert_eq!(entry.unwrap().version, 2);
}

#[test]
fn a_login_with_just_enough_rights_can_release() {
    let Some(mut dock) = dock(port(), "") else { return };
    let ([name, other], _logins) = dock.logins(["deployer", "other"]);
    let database = dock.ask("SELECT current_database()");
    dock.real
        .batch_execute(&format!(
            "GRANT CREATE, TEMP ON DATABASE \"{database}\" TO {name}; CREATE SCHEMA gremlin AUTHORIZATION {other};
             GRANT ALL ON SCHEMA gremlin TO {name}; ALTER DEFAULT PRIVILEGES FOR ROLE {name} GRANT ALL ON TABLES TO {other};"
        ))
        .unwrap();

    // Whoever owns the list of releases decides what an undo does.
    let blocked = dock.rehearse(&to_prod());
    assert!(blocked.problems.iter().any(|problem| problem.contains(&format!("belongs to {other}"))), "{:#?}", blocked.problems);
    dock.real.batch_execute("DROP SCHEMA gremlin").unwrap();
    dock.deploy();
    let rights = dock.ask(&format!(
        "SELECT string_agg(has_table_privilege('{other}', name, what)::text, ' ' ORDER BY name, what)
         FROM unnest(ARRAY['gremlin.releases', 'silver.ships']) name, unnest(ARRAY['SELECT', 'TRIGGER', 'UPDATE']) what"
    ));
    assert_eq!(rights, "true false false true true true");
    assert!(dock.refresh().1.is_some());
    dock.undo().unwrap();
}

#[test]
fn what_a_login_cannot_read_only_matters_when_a_step_needs_it() {
    let Some(mut dock) = more(
        "CREATE SCHEMA hr; CREATE TABLE hr.people (id int PRIMARY KEY, name text); INSERT INTO hr.people VALUES (1, 'Kim'), (2, 'Robin');
         CREATE VIEW hr.names AS SELECT name FROM hr.people;
         CREATE SCHEMA core; CREATE TABLE core.shifts (id int, who int REFERENCES hr.people (id)); INSERT INTO core.shifts VALUES (1, 2);
         CREATE VIEW core.crew AS SELECT id FROM hr.people; CREATE VIEW core.half AS SELECT id FROM core.crew WHERE id > 1;
         CREATE VIEW core.own WITH (security_invoker) AS SELECT id FROM hr.people;
         CREATE MATERIALIZED VIEW core.sizes AS SELECT count(*) AS people FROM hr.people; INSERT INTO hr.people VALUES (3, 'Sam');
         CREATE TABLE core.pay AS SELECT generate_series(1, 4) AS id; ALTER TABLE core.pay ENABLE ROW LEVEL SECURITY;
         CREATE POLICY few ON core.pay USING (id < 2); CREATE VIEW core.paid AS SELECT id FROM core.pay;",
        "-- Without names. Those are in hr.people, and that's private.
         DROP TABLE IF EXISTS marts.shifts;
         CREATE TABLE marts.shifts AS SELECT (SELECT count(*) FROM core.crew) AS crew, (SELECT count(*) FROM core.half) AS half,
             (SELECT count(*) FROM core.paid) AS paid, people FROM core.sizes;",
    ) else {
        return;
    };
    let ([name], _logins) = dock.logins(["deployer"]);
    let database = dock.ask("SELECT current_database()");
    dock.real
        .batch_execute(&format!(
            "GRANT CREATE, TEMP ON DATABASE \"{database}\" TO {name}; GRANT USAGE ON SCHEMA core TO {name};
             GRANT SELECT ON ALL TABLES IN SCHEMA core TO {name}"
        ))
        .unwrap();
    let views = "SELECT string_agg(pg_get_viewdef(oid), ' ' ORDER BY relname) FROM pg_class WHERE relnamespace = 'core'::regnamespace AND relkind IN ('v', 'm')";
    let before = dock.ask(views);
    let (state, _) = dock.deploy();
    assert!(state.notes.iter().all(|note| !note.contains("core.")), "{:#?}", state.notes);
    assert_eq!(dock.ask("SELECT concat_ws(' ', crew, half, paid, people) FROM marts.shifts"), "3 2 4 2");
    assert_eq!(dock.ask(views), before);

    // What it says has to help.
    let blocked = |dock: &Dock, sql: &str, problem: &str| -> String {
        dock.lab.write("more.sql", sql);
        let state = dock.rehearse(&to_prod());
        assert_eq!((state.stage, state.notes.as_slice()), (Stage::Blocked, [].as_slice()), "{state:#?}");
        assert!(state.problems[0].starts_with(problem), "{:#?}", state.problems);
        let help = |problem: &String| -> Option<String> { Some(problem.split_once("To allow it: ")?.1.strip_suffix('.')?.into()) };
        state.problems.iter().map(|problem| help(problem).unwrap_or_else(|| panic!("{problem}"))).collect::<Vec<_>>().join("; ")
    };
    let needs = |what: &str| format!("The login {name} isn't allowed to read {what} in production, and this release needs that. ");
    let count = |of: &str| format!("DROP TABLE IF EXISTS marts.shifts; CREATE TABLE marts.shifts AS SELECT count(*) AS n FROM {of};");
    // This one looks with the rights of whoever reads it.
    blocked(&dock, &count("core.own"), &needs("hr.people"));
    let help = blocked(&dock, &count("hr.names"), &needs("hr.names"));
    dock.real.batch_execute(&help).unwrap();
    dock.deploy();
    assert_eq!(dock.ask("SELECT n FROM marts.shifts"), "3");

    let sql = "INSERT INTO core.shifts VALUES (2, 1);";
    let link = "core.shifts changes, but Gremlin couldn't copy it from production the way it is. It can't have the link from core.shifts to hr.people: ";
    let help = blocked(&dock, sql, &format!("{link}the login {name} isn't allowed to read hr.people. "));
    dock.real.batch_execute(&help).unwrap();
    let owner = dock.ask("SELECT relowner::regrole::text FROM pg_class WHERE oid = 'core.shifts'::regclass");
    let owned = format!("The login {name} can't change core.shifts, because {owner} owns that. ");
    let help = blocked(&dock, sql, &owned);
    assert!(help.contains("GRANT REFERENCES ON \"hr\".\"people\""), "{help}");
    // The link is to another column than this one.
    dock.real.batch_execute(&format!("GRANT REFERENCES (name) ON hr.people TO {name}")).unwrap();
    assert_eq!(blocked(&dock, sql, &owned), help);
    dock.real.batch_execute(&help.replace("GRANT REFERENCES ON", "GRANT REFERENCES (id) ON")).unwrap();
    dock.deploy();
    assert_eq!(dock.ask("SELECT count(*) FROM core.shifts"), "2");
}

/// In the copy, a view on private data is a table. That's fine until the steps change something that it shows.
#[test]
fn a_view_on_private_data_can_fall_behind() {
    let Some(mut dock) = more(
        "CREATE SCHEMA hr; CREATE TABLE hr.people (id int PRIMARY KEY, name text); INSERT INTO hr.people VALUES (1, 'Kim'), (2, 'Robin');
         CREATE SCHEMA core; CREATE TABLE core.shifts (id int, who int); INSERT INTO core.shifts VALUES (1, 1);
         CREATE VIEW core.roster AS SELECT s.id, p.name FROM core.shifts s JOIN hr.people p ON p.id = s.who;
         CREATE VIEW core.names AS SELECT id, name FROM core.roster;
         CREATE MATERIALIZED VIEW core.board AS SELECT * FROM core.roster;
         CREATE VIEW core.titles AS SELECT name, (SELECT count(*) FROM core.shifts) AS shifts FROM core.board;
         CREATE MATERIALIZED VIEW core.sizes AS SELECT count(*) AS people FROM hr.people;",
        "CREATE TABLE IF NOT EXISTS marts.names (id int, name text); TRUNCATE marts.names; INSERT INTO marts.names SELECT * FROM core.names;",
    ) else {
        return;
    };
    dock.lab.change("gremlin.yml", "checks:\n", &format!("  - {{name: last, run: '{PSQL} -f last.sql'}}\nchecks:\n"));
    let last = "INSERT INTO core.shifts VALUES (2, 2);";
    let titles = "CREATE TABLE IF NOT EXISTS marts.titles (name text, shifts int); TRUNCATE marts.titles; INSERT INTO marts.titles";
    dock.lab.write("last.sql", &format!("{last} {titles} SELECT * FROM core.titles;"));
    let first = "CREATE SCHEMA IF NOT EXISTS core; CREATE TABLE IF NOT EXISTS core.shifts (id int, who int);";
    dock.lab.write("tables.sql", &(dock.lab.text("tables.sql") + first));
    let ([name], _logins) = dock.logins(["deployer"]);
    let database = dock.ask("SELECT current_database()");
    dock.real
        .batch_execute(&format!(
            "GRANT CREATE, TEMP ON DATABASE \"{database}\" TO {name}; GRANT USAGE, CREATE ON SCHEMA core TO {name};
             GRANT SELECT ON ALL TABLES IN SCHEMA core TO {name}; ALTER TABLE core.shifts OWNER TO {name}"
        ))
        .unwrap();
    // Nothing reads it after the change. What's stored doesn't change by itself, and the step that made the table doesn't run again.
    dock.deploy();
    assert_eq!(
        dock.ask("SELECT concat(name, ' ', (SELECT string_agg(name || ' ' || shifts, ' ') FROM marts.titles)) FROM marts.names"),
        "Kim Kim 2"
    );

    let help = |dock: &Dock, problem: &str| -> String {
        let state = dock.rehearse(&to_prod());
        assert_eq!((state.stage, state.problems.len()), (Stage::Blocked, 1), "{state:#?}");
        let (why, help) = state.problems[0].split_once(" To allow it: ").unwrap();
        assert_eq!(why, problem);
        help.strip_suffix('.').unwrap().into()
    };
    let read = dock.lab.text("more.sql");
    dock.lab.write("more.sql", &format!("INSERT INTO core.shifts VALUES (3, 2); {read}"));
    let behind = format!(
        "The steps change core.shifts, and they read core.names, which shows that. In the rehearsal, that view is a copy that can't follow, \
         because it also shows hr.people, and the login {name} isn't allowed to read that."
    );
    let sql = help(&dock, &behind);
    dock.real.batch_execute(&sql).unwrap();
    dock.deploy();
    assert_eq!(dock.ask("SELECT string_agg(name, ' ' ORDER BY id) FROM marts.names"), "Kim Robin Robin");

    // Whoever owns a table can still have lost the right to look in it.
    dock.lab.write("last.sql", last);
    dock.real.batch_execute(&format!("REVOKE SELECT ON core.shifts FROM {name}; REVOKE SELECT ON hr.people FROM {name}")).unwrap();
    dock.lab
        .write("more.sql", "CREATE MATERIALIZED VIEW IF NOT EXISTS marts.sizes AS SELECT 1 AS n; REFRESH MATERIALIZED VIEW marts.sizes;");
    let needs = format!("The login {name} isn't allowed to read core.shifts in production, and this release needs that.");
    let sql = help(&dock, &needs);
    dock.real.batch_execute(&sql).unwrap();
    dock.deploy();
    assert_eq!(dock.ask("SELECT count(*) FROM core.shifts"), "5");
    // The pipeline made this one itself, and somebody took it over.
    dock.real
        .batch_execute(&format!("ALTER MATERIALIZED VIEW marts.sizes OWNER TO CURRENT_USER; REVOKE ALL ON marts.sizes FROM {name}"))
        .unwrap();
    let owner = dock.ask("SELECT current_user::text");
    let sql = help(&dock, &format!("The login {name} can't change marts.sizes, because {owner} owns that."));
    dock.real.batch_execute(&sql).unwrap();
    dock.deploy();

    dock.lab.write("more.sql", "REFRESH MATERIALIZED VIEW core.sizes;");
    let state = dock.rehearse(&to_prod());
    assert!(state.problems[0].contains("\"sizes\" is not a materialized view"), "{state:#?}");
    let why = format!(
        "In the rehearsal, core.sizes is a plain table with the same rows, because it shows something that the login {name} can't read itself."
    );
    assert!(state.stage == Stage::Blocked && state.notes.contains(&why), "{state:#?}");
}

/// Its rows can't come along, and without the right to read what it shows, nobody can make them again.
#[test]
fn a_materialized_view_of_ones_own_can_show_private_data() {
    let make = "CREATE MATERIALIZED VIEW IF NOT EXISTS marts.sizes AS SELECT 1 AS id, count(*)::int AS people FROM hr.people;
         CREATE UNIQUE INDEX IF NOT EXISTS one_size ON marts.sizes (id); CREATE OR REPLACE VIEW marts.size AS SELECT people FROM marts.sizes;
         CREATE MATERIALIZED VIEW IF NOT EXISTS marts.pairs AS SELECT people / 2 AS people FROM marts.sizes;
         CREATE MATERIALIZED VIEW IF NOT EXISTS marts.names AS SELECT count(*)::int AS people FROM core.names;
         CREATE MATERIALIZED VIEW IF NOT EXISTS marts.same AS SELECT count(*)::int AS people FROM hr.people;
         CREATE TABLE IF NOT EXISTS marts.log (people int);";
    let Some(mut dock) = more(
        "CREATE SCHEMA hr; CREATE TABLE hr.people (id int, name text); INSERT INTO hr.people VALUES (1, 'Kim'), (2, 'Robin');
         CREATE SCHEMA core; CREATE VIEW core.names AS SELECT name FROM hr.people;",
        make,
    ) else {
        return;
    };
    let ([name], _logins) = dock.logins(["deployer"]);
    let database = dock.ask("SELECT current_database()");
    let people = format!("SELECT ON hr.people TO {name}");
    dock.real
        .batch_execute(&format!(
            "GRANT CREATE, TEMP ON DATABASE \"{database}\" TO {name}; GRANT USAGE ON SCHEMA hr, core TO {name}; GRANT {people};
             GRANT SELECT ON core.names TO {name}"
        ))
        .unwrap();
    dock.deploy();
    dock.real
        .batch_execute(&format!(
            "REVOKE {}; CREATE MATERIALIZED VIEW core.total AS SELECT sum(people)::int AS people FROM marts.sizes;
             GRANT SELECT ON core.total TO {name}",
            people.replace(" TO ", " FROM ")
        ))
        .unwrap();

    let why = format!("The login {name} isn't allowed to read hr.people in production, and this release needs that. To allow it: ");
    for sql in [
        // Gremlin looks at every view that a step makes, and marts.size is made again every time.
        make,
        "INSERT INTO marts.log SELECT people FROM marts.size",
        "INSERT INTO marts.log SELECT people FROM marts.pairs",
        "INSERT INTO marts.log SELECT people FROM core.total",
        "INSERT INTO marts.log SELECT people FROM marts.sizes; DROP MATERIALIZED VIEW marts.sizes CASCADE",
        "REFRESH MATERIALIZED VIEW marts.sizes",
        "ALTER MATERIALIZED VIEW marts.sizes RENAME id TO number",
        "ALTER MATERIALIZED VIEW marts.sizes RENAME TO others",
        "ALTER MATERIALIZED VIEW marts.sizes SET SCHEMA silver",
        "CREATE INDEX by_people ON marts.sizes (people)",
        "DROP INDEX marts.one_size",
    ] {
        dock.lab.write("more.sql", &format!("{sql};"));
        let state = dock.rehearse(&to_prod());
        assert!(state.stage == Stage::Blocked && state.problems.last().unwrap().starts_with(&why), "{sql}: {state:#?}");
    }
    // Here, Postgres doesn't say which one it is, and there are more of them.
    dock.lab.write("more.sql", "REFRESH MATERIALIZED VIEW CONCURRENTLY marts.sizes;");
    let state = dock.rehearse(&to_prod());
    let empty =
        |view: &str| format!("In the rehearsal, {view} has no rows, because it shows something that the login {name} can't read itself.");
    assert!(state.stage == Stage::Blocked && state.problems.len() == 1, "{state:#?}");
    assert_eq!(state.notes, ["marts.pairs", "marts.same", "marts.sizes"].map(empty));
    // Whoever makes it without what's private doesn't need that. Someone else lets this login see the names, so their number is right in
    // the copy as well. And what nobody looks at keeps its rows in production.
    let sql = "DROP MATERIALIZED VIEW marts.sizes CASCADE; CREATE MATERIALIZED VIEW marts.sizes AS SELECT 7 AS people;
         INSERT INTO marts.log SELECT people FROM marts.names;";
    dock.lab.write("more.sql", sql);
    // This one shows what's made again, so it has to be as well. Only whoever owns it can do that.
    let state = dock.rehearse(&to_prod());
    let owner = dock.ask("SELECT current_user::text");
    let why = format!(
        "core.total shows something that gets another shape, so it has to be made again. The login {name} can't change core.total, \
         because {owner} owns that. To allow it: "
    );
    let create = format!("The login {name} isn't allowed to make tables in core. To allow it: ");
    assert!(state.stage == Stage::Blocked && state.problems.len() == 2, "{state:#?}");
    for (problem, start) in state.problems.iter().zip([why, create]) {
        dock.real.batch_execute(problem.strip_prefix(&start).unwrap().strip_suffix('.').unwrap()).unwrap();
    }
    dock.deploy();
    let rows = "SELECT concat_ws(' ', l.people, z.people, t.people, s.people) FROM marts.log l, marts.sizes z, core.total t, marts.same s";
    assert_eq!(dock.ask(rows), "2 7 7 2");
}

#[test]
fn a_view_that_is_empty_in_the_rehearsal_keeps_its_rows() {
    let Some(mut dock) = more(
        "CREATE SCHEMA hr; CREATE TABLE hr.people (id int); INSERT INTO hr.people VALUES (1), (2);",
        "CREATE MATERIALIZED VIEW marts.sizes AS SELECT count(*)::int AS people FROM hr.people;",
    ) else {
        return;
    };
    let ([name], _logins) = dock.logins(["deployer"]);
    let database = dock.ask("SELECT current_database()");
    dock.real
        .batch_execute(&format!(
            "GRANT CREATE, TEMP ON DATABASE \"{database}\" TO {name}; GRANT USAGE ON SCHEMA hr TO {name}; GRANT SELECT ON hr.people TO {name}"
        ))
        .unwrap();
    dock.deploy();
    // Whoever gets a right and loses it again leaves a trace of that behind, so there's one from the start.
    let trace = "GRANT SELECT ON marts.sizes TO pg_monitor; REVOKE SELECT ON marts.sizes FROM pg_monitor";
    dock.real.batch_execute(&format!("REVOKE SELECT ON hr.people FROM {name}; {trace}")).unwrap();
    let before = dock.all();
    dock.lab.write("more.sql", "REFRESH MATERIALIZED VIEW CONCURRENTLY marts.sizes;");
    let state = dock.rehearse(&to_prod());
    let why = format!("The login {name} isn't allowed to read hr.people in production, and this release needs that. To allow it: ");
    assert!(state.stage == Stage::Blocked && state.problems.last().unwrap().starts_with(&why), "{state:#?}");

    // None of this has anything to do with its rows.
    let sql = "GRANT SELECT ON marts.sizes TO pg_monitor; COMMENT ON MATERIALIZED VIEW marts.sizes IS 'Sizes';
         COMMENT ON COLUMN marts.sizes.people IS 'How many';";
    dock.lab.write("more.sql", sql);
    dock.deploy();
    let says = "SELECT concat_ws(', ', people, obj_description('marts.sizes'::regclass), col_description('marts.sizes'::regclass, 1),
                    has_table_privilege('pg_monitor', 'marts.sizes', 'SELECT')) FROM marts.sizes";
    assert_eq!(dock.ask(says), "2, Sizes, How many, t");
    dock.undo().unwrap();
    assert_eq!((dock.ask(says), dock.all()), ("2, f".into(), before));
}

#[test]
fn a_link_to_a_table_that_no_step_knows_stays() {
    let Some(mut dock) = more(
        "CREATE SCHEMA core; CREATE TABLE core.sorts (id int PRIMARY KEY); INSERT INTO core.sorts VALUES (1), (2);
         CREATE TABLE core.things (id int, sort int REFERENCES core.sorts (id)); INSERT INTO core.things VALUES (1, 1);",
        "INSERT INTO core.things SELECT max(id) + 1, 2 FROM core.things",
    ) else {
        return;
    };
    let before = dock.all();
    let (state, _) = dock.deploy();
    assert_eq!(cargo(&state)["core.things"], "Changed 1 > 2 -0 +1", "{state:#?}");
    assert_eq!(dock.ask("SELECT count(*) FROM pg_constraint WHERE conrelid = 'core.things'::regclass AND contype = 'f'"), "1");
    dock.undo().unwrap();
    assert_eq!(dock.all(), before);

    // This one can't be made anywhere else, because its rows don't follow its own rules.
    dock.real
        .batch_execute("ALTER TABLE core.things DISABLE TRIGGER ALL; INSERT INTO core.things VALUES (7, 7); ALTER TABLE core.things ENABLE TRIGGER ALL")
        .unwrap();
    let state = dock.rehearse(&to_prod());
    assert_eq!(state.stage, Stage::Blocked);
    let why = &state.problems[0];
    assert!(
        why.starts_with("core.things changes, but Gremlin couldn't copy it") && why.contains("the link from core.things to core.sorts"),
        "{why}"
    );
}

#[test]
fn materialized_views_can_be_on_top_of_each_other() {
    let Some(mut dock) = more(
        "",
        "CREATE SCHEMA IF NOT EXISTS sums;
         CREATE MATERIALIZED VIEW IF NOT EXISTS sums.z_base AS SELECT ship, count(*) AS n FROM silver.visits GROUP BY 1;
         CREATE OR REPLACE VIEW sums.m_plain AS SELECT * FROM sums.z_base;
         CREATE MATERIALIZED VIEW IF NOT EXISTS sums.a_total AS SELECT sum(n) AS n FROM sums.m_plain;
         REFRESH MATERIALIZED VIEW sums.z_base; REFRESH MATERIALIZED VIEW sums.a_total;",
    ) else {
        return;
    };
    let sums = "SELECT (SELECT sum(n) FROM sums.z_base) || ' ' || (SELECT n FROM sums.a_total)";
    dock.deploy();
    let first = dock.all();
    assert_eq!(dock.ask(sums), "5 5");
    dock.refresh();
    assert_eq!(dock.ask(sums), "10 10");
    // One gets another column, so it's made again. The other one stays.
    dock.lab.change("more.sql", "SELECT sum(n) AS n FROM", "SELECT sum(n) AS n, max(n) AS most FROM");
    dock.lab.change(
        "more.sql",
        "CREATE SCHEMA IF NOT EXISTS sums;",
        "CREATE SCHEMA IF NOT EXISTS sums; DROP MATERIALIZED VIEW IF EXISTS sums.a_total;",
    );
    dock.deploy();
    assert_eq!((dock.ask(sums), dock.ask("SELECT most FROM sums.a_total")), ("15 15".into(), "3".into()));
    dock.undo().unwrap();
    assert_eq!(dock.ask(sums), "10 10");
    dock.undo().unwrap();
    assert_eq!((dock.ask(sums), dock.all()), ("5 5".into(), first));
}

#[test]
fn everything_on_top_of_a_table_that_makes_way_comes_back() {
    let Some(mut dock) = dock(port(), "") else { return };
    dock.lab.change(
        "tables.sql",
        "CREATE SCHEMA IF NOT EXISTS bronze;",
        "CREATE SCHEMA IF NOT EXISTS bronze; CREATE SCHEMA IF NOT EXISTS new_silver;",
    );
    let more = "DROP TABLE IF EXISTS new_silver.ships; CREATE TABLE new_silver.ships AS SELECT id FROM silver.ships; COMMIT;";
    dock.lab.change("silver.sql", "COMMIT;", more);
    dock.deploy();
    dock.real
        .batch_execute(
            "CREATE SCHEMA reports; CREATE MATERIALIZED VIEW reports.z_count AS SELECT count(*) AS n FROM silver.ships;
             CREATE VIEW reports.a_both AS SELECT s.id, z.n FROM silver.ships s, reports.z_count z;
             CREATE FUNCTION reports.two() RETURNS SETOF reports.a_both LANGUAGE sql AS 'SELECT * FROM reports.a_both WHERE id = 2';
             GRANT USAGE ON SCHEMA silver TO pg_monitor; GRANT SELECT ON silver.ships TO pg_monitor WITH GRANT OPTION;
             SET ROLE pg_monitor; GRANT SELECT ON silver.ships TO pg_read_all_stats; RESET ROLE;",
        )
        .unwrap();
    // Both tables get another shape, and their schemas have names that look like each other.
    dock.lab.change("silver.sql", "SELECT id, name, tons FROM", "SELECT id, name, tons::float8 AS tons FROM");
    dock.lab.change("silver.sql", "SELECT id FROM silver.ships;", "SELECT id::int8 AS id FROM silver.ships;");
    let state = dock.rehearse(&to_prod());
    assert_eq!(state.stage, Stage::Blocked);
    assert!(state.problems[0].contains("function reports.two() depends on"), "{:?}", state.problems);
    dock.real.batch_execute("DROP FUNCTION reports.two()").unwrap();
    let before = dock.all();
    dock.deploy();
    assert_eq!(dock.ask("SELECT count(*) || ' ' || max(n) FROM reports.a_both"), "20 20");
    assert_eq!(dock.ask("SELECT has_table_privilege('pg_read_all_stats', 'silver.ships', 'SELECT')"), "true");
    dock.undo().unwrap();
    assert_eq!(dock.all(), before);
}

/// A view with the rows that its owner may see, on a table that gets another shape.
#[test]
fn a_view_of_others_is_filled_with_their_own_rights() {
    let Some(mut dock) = dock(port(), "") else { return };
    dock.deploy();
    let env = dock.lab.text(".env");
    let ([other], _logins) = dock.logins(["other"]);
    dock.lab.write(".env", &env);
    dock.real
        .batch_execute(&format!(
            "CREATE SCHEMA reports; GRANT USAGE, CREATE ON SCHEMA reports TO {other}; GRANT USAGE ON SCHEMA silver TO {other}; GRANT SELECT ON silver.ships TO {other};
             SET ROLE {other};
             CREATE FUNCTION reports.me() RETURNS text LANGUAGE sql AS 'SELECT current_user::text';
             CREATE MATERIALIZED VIEW reports.mine AS SELECT reports.me() AS who, count(*) AS n FROM silver.ships;
             CREATE UNIQUE INDEX ON reports.mine (who); RESET ROLE;"
        ))
        .unwrap();
    let before = dock.all();
    dock.lab.change("silver.sql", "SELECT id, name, tons FROM", "SELECT id, name, tons::float8 AS tons FROM");
    let (state, _) = dock.deploy();
    assert!(state.notes.iter().any(|note| note.starts_with("reports.mine keeps rows of its own")), "{:#?}", state.notes);
    assert_eq!(dock.ask("SELECT who || ' ' || n FROM reports.mine"), format!("{other} 20"));
    dock.undo().unwrap();
    assert_eq!(dock.ask("SELECT who FROM reports.mine"), other);
    assert_eq!(dock.all(), before);
}

#[test]
fn what_the_shape_of_a_table_does_not_say_counts_too() {
    let Some(mut dock) = dock(port(), "") else { return };
    dock.deploy();
    let shape = "ALTER TABLE silver.visits ADD COLUMN IF NOT EXISTS note text; COMMIT;";
    dock.lab.change("silver.sql", "COMMIT;", shape);
    let stopped = |dock: &Dock| {
        let id = dock.pad.state().id;
        format!("{:#}", dock.pad.launch(dock.pad.start().unwrap(), &id, "prod").unwrap_err())
    };
    // Someone takes a number, and no row says so.
    assert_eq!(dock.rehearse(&to_prod()).stage, Stage::Ready);
    dock.ask("SELECT nextval('silver.visits_id_seq')");
    let why = stopped(&dock);
    assert!(why.contains("silver.visits"), "{why}");
    // And someone says who may see which rows.
    assert_eq!(dock.rehearse(&to_prod()).stage, Stage::Ready);
    dock.real
        .batch_execute("CREATE POLICY few ON silver.visits USING (id < 3); ALTER TABLE silver.visits ENABLE ROW LEVEL SECURITY")
        .unwrap();
    let why = stopped(&dock);
    assert!(why.contains("silver.visits"), "{why}");
    dock.real.batch_execute("DROP POLICY few ON silver.visits; ALTER TABLE silver.visits DISABLE ROW LEVEL SECURITY").unwrap();
    dock.deploy();
    assert_eq!(dock.ask("SELECT count(*) || ' ' || max(id) FROM silver.visits"), "10 11");
}

#[test]
fn an_index_follows_the_function_that_is_in_it() {
    let Some(mut dock) = more(
        "CREATE SCHEMA core; CREATE FUNCTION core.tidy(t text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT lower(t)';
         COMMENT ON FUNCTION core.tidy IS NULL;",
        "CREATE OR REPLACE FUNCTION core.tidy(t text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT upper(t)';
         COMMENT ON FUNCTION core.tidy IS 'Large letters';
         CREATE TABLE IF NOT EXISTS core.names (name text); TRUNCATE core.names; INSERT INTO core.names VALUES ('a'), ('b');
         DROP INDEX IF EXISTS core.tidied; CREATE INDEX tidied ON core.names (core.tidy(name));",
    ) else {
        return;
    };
    let before = dock.all();
    dock.deploy();
    dock.real.batch_execute("SET enable_seqscan = off").unwrap();
    assert_eq!(dock.ask("SELECT name FROM core.names WHERE core.tidy(name) = 'A'"), "a");
    // The rows stay the same, and what the index says about them doesn't.
    dock.lab.change("more.sql", "SELECT upper(t)", "SELECT upper(t) || ''!''");
    dock.lab.change("more.sql", "('a'), ('b')", "('a'), ('b'), ('c')");
    dock.deploy();
    assert_eq!(dock.ask("SELECT string_agg(name, '') FROM core.names WHERE core.tidy(name) IN ('A!', 'C!')"), "ac");
    dock.undo().unwrap();
    assert_eq!(dock.ask("SELECT name FROM core.names WHERE core.tidy(name) = 'A'"), "a");
    assert_eq!(dock.ask("SELECT obj_description('core.tidy'::regproc)"), "Large letters");
    dock.undo().unwrap();
    assert_eq!(dock.ask("SELECT coalesce(obj_description('core.tidy'::regproc), 'nothing')"), "nothing");
    assert_eq!(dock.all(), before);
}

#[test]
fn a_schema_that_is_made_again_keeps_what_others_have_in_it() {
    let Some(mut dock) = more(
        "CREATE SCHEMA stage; CREATE TABLE stage.theirs AS SELECT 1 AS id; CREATE FUNCTION stage.help() RETURNS int LANGUAGE sql AS 'SELECT 1';",
        "DROP SCHEMA IF EXISTS stage CASCADE; CREATE SCHEMA stage; CREATE TABLE stage.ours AS SELECT 2 AS id;",
    ) else {
        return;
    };
    let before = dock.all();
    let (state, _) = dock.deploy();
    assert_eq!(cargo(&state).get("stage.theirs"), None);
    assert!(state.notes.iter().any(|note| note.contains("stage.theirs") && note.contains("stage.help()")), "{:#?}", state.notes);
    assert_eq!(dock.ask("SELECT (SELECT id FROM stage.theirs) + (SELECT id FROM stage.ours) + stage.help()"), "4");
    // What this pipeline made itself does go when the code doesn't make it any more.
    dock.lab.change("more.sql", "CREATE TABLE stage.ours AS SELECT 2 AS id;", "");
    let (state, _) = dock.deploy();
    assert_eq!(cargo(&state)["stage.ours"], "Gone 1 > ?");
    dock.undo().unwrap();
    dock.undo().unwrap();
    assert_eq!(dock.all(), before);
}

#[test]
fn what_others_put_next_to_it_is_never_thrown_away() {
    let Some(mut dock) = more("", "CREATE SCHEMA IF NOT EXISTS core; CREATE SEQUENCE IF NOT EXISTS core.tickets;") else { return };
    let env = dock.lab.text(".env");
    let ([other], _logins) = dock.logins(["other"]);
    dock.lab.write(".env", &env);
    dock.real
        .batch_execute(&format!(
            "ALTER DEFAULT PRIVILEGES GRANT USAGE ON SCHEMAS TO {other}; ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO {other}"
        ))
        .unwrap();
    dock.deploy();
    // Another one with the same name isn't Gremlin's.
    dock.real.batch_execute("DROP SEQUENCE core.tickets; CREATE SEQUENCE core.tickets START 500").unwrap();
    dock.undo().unwrap();
    assert_eq!(dock.ask("SELECT start_value FROM pg_sequences WHERE sequencename = 'tickets'"), "500");
    dock.deploy();
    dock.refresh();
    let side = "SELECT string_agg(nspname, ' ' ORDER BY nspname) FROM pg_namespace WHERE nspname LIKE 'gremlin\\_%'";
    let first = dock.ask(side).split(' ').next().unwrap().to_string();
    // Nobody else sees the rows that were put aside, whatever the usual rights are.
    assert_eq!(dock.ask(&format!("SELECT has_schema_privilege('{other}', '{first}', 'USAGE')")), "false");
    assert_eq!(dock.ask(&format!("SELECT has_table_privilege('{other}', 'silver.ships', 'SELECT')")), "true");
    dock.real.batch_execute(&format!("CREATE TABLE {first}.mine AS SELECT 7 AS n")).unwrap();
    for _ in 0..4 {
        dock.refresh();
    }
    assert_eq!(dock.ask(&format!("SELECT n FROM {first}.mine")), "7");
    assert_eq!(dock.ask(&format!("SELECT count(*) FROM pg_tables WHERE schemaname = '{first}'")), "1");
    assert_eq!(dock.ask(side).split(' ').count(), 4);

    // Whoever writes in the list decides what an undo does.
    dock.real.batch_execute(&format!("GRANT UPDATE ON gremlin.releases TO {other}")).unwrap();
    let why = dock.undo().unwrap_err();
    assert!(why.contains(&format!("{other} may write in the list of releases")), "{why}");
    dock.real
        .batch_execute(&format!("REVOKE UPDATE ON gremlin.releases FROM {other}; GRANT UPDATE (undo) ON gremlin.releases TO {other}"))
        .unwrap();
    let why = dock.undo().unwrap_err();
    assert!(why.contains(&format!("{other} may write in the list of releases")), "{why}");
    dock.real.batch_execute(&format!("REVOKE UPDATE ON gremlin.releases FROM {other}")).unwrap();
    dock.undo().unwrap();
}

#[test]
fn a_view_can_get_another_trigger_or_default() {
    let Some(mut dock) = more(
        "",
        "CREATE SCHEMA IF NOT EXISTS core; CREATE TABLE IF NOT EXISTS core.notes (id int, note text);
         CREATE OR REPLACE FUNCTION core.write() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO core.notes VALUES (NEW.id, NEW.note); RETURN NEW; END $$;
         CREATE OR REPLACE VIEW core.board AS SELECT id, note FROM core.notes;
         ALTER VIEW core.board ALTER note SET DEFAULT 'first';
         CREATE OR REPLACE TRIGGER write INSTEAD OF INSERT ON core.board FOR EACH ROW EXECUTE FUNCTION core.write();",
    ) else {
        return;
    };
    dock.deploy();
    dock.lab.change("more.sql", "'first'", "'second'");
    dock.lab.change("more.sql", "INSTEAD OF INSERT ON", "INSTEAD OF INSERT OR UPDATE ON");
    dock.deploy();
    dock.real.batch_execute("INSERT INTO core.board (id) VALUES (1); UPDATE core.board SET note = 'third'").unwrap();
    assert_eq!(dock.ask("SELECT string_agg(note, ' ') FROM core.notes"), "second third");
    dock.lab.change(
        "more.sql",
        "SELECT id, note FROM core.notes;",
        "SELECT id, note, 1 AS extra FROM core.notes; ALTER VIEW core.board ALTER extra SET DEFAULT 5;",
    );
    dock.deploy();
    let default = "SELECT column_default FROM information_schema.columns WHERE table_name = 'board' AND column_name = 'extra'";
    assert_eq!(dock.ask(default), "5");
}

#[test]
fn a_table_can_have_nothing_to_fill() {
    let Some(mut dock) = more(
        "CREATE SCHEMA core; CREATE TABLE core.ticks (); INSERT INTO core.ticks DEFAULT VALUES; INSERT INTO core.ticks DEFAULT VALUES;",
        "INSERT INTO core.ticks DEFAULT VALUES; CREATE TABLE IF NOT EXISTS core.seen (n int); INSERT INTO core.seen SELECT count(*) FROM core.ticks;",
    ) else {
        return;
    };
    let before = dock.all();
    dock.deploy();
    assert_eq!(dock.ask("SELECT (SELECT count(*) FROM core.ticks) || ' ' || (SELECT n FROM core.seen)"), "3 3");
    dock.undo().unwrap();
    assert_eq!(dock.all(), before);
}

#[test]
fn a_full_refresh_closes_what_the_code_closes() {
    let Some(mut dock) = more(
        "CREATE SCHEMA core; CREATE FUNCTION core.secret() RETURNS int LANGUAGE sql AS 'SELECT 42'; GRANT EXECUTE ON FUNCTION core.secret() TO pg_monitor;",
        "CREATE SCHEMA IF NOT EXISTS core; CREATE OR REPLACE FUNCTION core.secret() RETURNS int LANGUAGE sql AS 'SELECT 42';
         REVOKE ALL ON FUNCTION core.secret() FROM PUBLIC;",
    ) else {
        return;
    };
    let before = dock.all();
    let state = dock.rehearse(&Wish { full_refresh: true, ..to_prod() });
    assert!(state.also.iter().any(|line| line == "Everyone loses EXECUTE on the function core.secret()."), "{:#?}", state.also);
    dock.launch();
    let may = "SELECT concat(has_function_privilege('pg_read_all_stats', 'core.secret()', 'EXECUTE'), ' ', has_function_privilege('pg_monitor', 'core.secret()', 'EXECUTE'))";
    assert_eq!(dock.ask(may), "f t");
    dock.undo().unwrap();
    assert_eq!(dock.all(), before);
}

#[test]
fn a_step_that_runs_once_finds_no_files_of_its_own() {
    let Some(lab) = port() else { return };
    lab.change("gremlin.yml", &format!("'{PSQL} -f tables.sql'"), &format!("'{PSQL} -f tables.sql && echo done >> steps.txt'"));
    let Some(dock) = dock(Some(lab), "") else { return };
    dock.lab.write("steps.txt", "start\n");
    dock.deploy();
    assert_eq!(dock.lab.text("steps.txt"), "start\ndone\n");
}

#[test]
fn a_table_that_cannot_be_copied_is_never_replaced() {
    let Some(mut dock) = more(
        "CREATE SCHEMA core; CREATE TYPE core.span AS RANGE (subtype = int4); CREATE TABLE core.spans (id int, span core.span);
         INSERT INTO core.spans VALUES (1, core.span(1, 5));",
        "CREATE TABLE IF NOT EXISTS core.spans (id int); INSERT INTO core.spans (id) VALUES (2);",
    ) else {
        return;
    };
    let before = dock.all();
    let state = dock.rehearse(&to_prod());
    assert_eq!(state.stage, Stage::Blocked, "{state:#?}");
    assert!(state.problems.iter().any(|why| why.starts_with("core.spans changes, but Gremlin couldn't copy it")), "{:#?}", state.problems);
    assert_eq!(dock.all(), before);
}

#[test]
fn an_index_goes_along_without_any_new_rows() {
    let Some(mut dock) = more(
        "CREATE SCHEMA core; CREATE TABLE core.log (id int, note text); INSERT INTO core.log VALUES (1, 'a'), (2, 'b');
         CREATE MATERIALIZED VIEW core.notes AS SELECT note FROM core.log;",
        "CREATE INDEX IF NOT EXISTS by_note ON core.log (note); CREATE UNIQUE INDEX IF NOT EXISTS once ON core.notes (note);
         DO $$ BEGIN EXECUTE 'ALTER TABLE silver.' || 'visits ' || 'SET (fillfactor = 80)'; END $$;",
    ) else {
        return;
    };
    let before = dock.all();
    let (state, _) = dock.deploy();
    assert_eq!(
        (cargo(&state)["core.log"].as_str(), cargo(&state)["core.notes"].as_str()),
        ("Changed 2 > 2", "Changed 2 > 2"),
        "{state:#?}"
    );
    assert_eq!(dock.ask("SELECT count(*) FROM pg_indexes WHERE indexname IN ('by_note', 'once')"), "2");
    assert_eq!(dock.ask("SELECT string_agg(id || note, ' ' ORDER BY id) FROM core.log"), "1a 2b");
    dock.undo().unwrap();
    assert_eq!(dock.all(), before);
}

#[test]
fn links_of_others_survive_a_table_that_is_made_again() {
    let Some(mut dock) = more("", "SELECT count(*) FROM theirs.orders;") else { return };
    dock.lab.change("more.sql", "SELECT count(*) FROM theirs.orders;", "SELECT 1;");
    dock.deploy();
    dock.real
        .batch_execute(
            "CREATE SCHEMA theirs; CREATE TABLE theirs.orders (id int, ship int REFERENCES silver.ships (id) ON DELETE CASCADE);
             COMMENT ON CONSTRAINT orders_ship_fkey ON theirs.orders IS 'Theirs'; INSERT INTO theirs.orders VALUES (1, 1), (2, 20);",
        )
        .unwrap();
    let before = dock.all();
    let link = "SELECT string_agg(conname || ' ' || pg_get_constraintdef(oid) || ' ' || obj_description(oid, 'pg_constraint'), ',') FROM pg_constraint
                WHERE conrelid = 'theirs.orders'::regclass";
    let was = dock.ask(link);
    dock.lab.change("more.sql", "SELECT 1;", "SELECT count(*) FROM theirs.orders;");
    dock.lab.change("silver.sql", "SELECT id, name, tons FROM", "SELECT id, name, tons::float8 AS tons FROM");
    let (state, _) = dock.deploy();
    assert_eq!(cargo(&state).get("theirs.orders"), None, "{state:#?}");
    assert_eq!((dock.ask(link), dock.ask("SELECT count(*) FROM theirs.orders")), (was.clone(), "2".into()));
    dock.undo().unwrap();
    assert_eq!((dock.ask(link), dock.all()), (was, before));
}

#[test]
fn a_table_with_a_link_can_become_a_view() {
    let Some(mut dock) = more(
        "CREATE SCHEMA core; CREATE TABLE core.sorts (id int PRIMARY KEY); INSERT INTO core.sorts VALUES (1), (2);
         CREATE TABLE core.things (id int, sort int REFERENCES core.sorts (id)); INSERT INTO core.things VALUES (1, 1);",
        "DROP TABLE IF EXISTS core.things; CREATE OR REPLACE VIEW core.things AS SELECT 1 AS id, id AS sort FROM core.sorts;",
    ) else {
        return;
    };
    let before = dock.all();
    let state = dock.rehearse(&to_prod());
    assert_eq!(state.stage, Stage::Ready, "{:#?}", state.problems);
    dock.launch();
    // The old table is only kept for an undo, so it's in nobody's way.
    dock.real.batch_execute("BEGIN; DELETE FROM core.sorts WHERE id = 1; ROLLBACK").unwrap();
    dock.undo().unwrap();
    assert_eq!(dock.all(), before);
}

#[test]
fn functions_follow_the_tables_that_they_are_about() {
    let Some(mut dock) = more(
        "CREATE SCHEMA core; CREATE FUNCTION core.fine(n int) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT n < 10';
         CREATE TABLE core.limits (n int CHECK (core.fine(n))); INSERT INTO core.limits VALUES (1);
         CREATE FUNCTION core.secret() RETURNS int LANGUAGE sql AS 'SELECT 1'; GRANT EXECUTE ON FUNCTION core.secret() TO pg_monitor;",
        "CREATE OR REPLACE FUNCTION core.fine(n int) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT n < 100';
         INSERT INTO core.limits VALUES (50);
         CREATE OR REPLACE FUNCTION core.heavy() RETURNS SETOF silver.ships LANGUAGE sql AS 'SELECT * FROM silver.ships WHERE tons > 20';
         DROP FUNCTION IF EXISTS core.secret(); CREATE FUNCTION core.secret() RETURNS int LANGUAGE sql AS 'SELECT 2';
         REVOKE ALL ON FUNCTION core.secret() FROM PUBLIC;",
    ) else {
        return;
    };
    dock.lab.write("later.sql", &dock.lab.text("more.sql"));
    dock.lab.write("more.sql", "SELECT 1;");
    dock.deploy();
    let before = dock.all();
    // The table gets another shape together with the first function that returns its rows.
    dock.lab.write("more.sql", &dock.lab.text("later.sql"));
    dock.lab.change("silver.sql", "SELECT id, name, tons FROM", "SELECT id, name, tons::float8 AS tons FROM");
    dock.deploy();
    assert_eq!(dock.ask("SELECT count(*) FROM core.heavy()"), "7");
    assert_eq!(dock.ask("SELECT string_agg(n::text, ' ') FROM core.limits"), "1 50");
    // Nobody took that away. It went with the old function, in the rehearsal.
    let may = "SELECT concat(has_function_privilege('pg_monitor', 'core.secret()', 'EXECUTE'), ' ', has_function_privilege('pg_read_all_stats', 'core.secret()', 'EXECUTE'))";
    assert_eq!(dock.ask(may), "t f");
    dock.undo().unwrap();
    assert_eq!(dock.all(), before);
}

#[test]
fn a_step_that_runs_once_can_make_other_things_than_tables() {
    let Some(mut dock) = more("", "SELECT 1;") else { return };
    dock.deploy();
    let step = format!("  - {{name: kinds, run: '{PSQL} -f kinds.sql', once: true}}\n  - {{name: more,");
    dock.lab.change("gremlin.yml", "  - {name: more,", &step);
    let sql = "CREATE SCHEMA IF NOT EXISTS core; CREATE TYPE core.size AS ENUM ('small', 'large');
               CREATE FUNCTION core.secret() RETURNS int LANGUAGE sql AS 'SELECT 1'; REVOKE ALL ON FUNCTION core.secret() FROM PUBLIC;";
    dock.lab.write("kinds.sql", sql);
    // It ran here already, and production knows nothing about that.
    let runner = dock.lab.open();
    assert!(!lab::run(&runner, lab::all()).stopped);
    drop(runner);
    dock.deploy();
    assert_eq!(dock.ask("SELECT enum_range(NULL::core.size)"), "{small,large}");
    assert_eq!(dock.ask("SELECT has_function_privilege('pg_monitor', 'core.secret()', 'EXECUTE')"), "false");
    let state = dock.rehearse(&to_prod());
    assert_eq!((state.stage, state.also.len()), (Stage::Ready, 0), "{state:#?}");
    // An undo takes that away, so the next release has to bring it again.
    dock.undo().unwrap();
    assert_eq!(dock.ask("SELECT to_regtype('core.size')"), "");
    dock.deploy();
    assert_eq!(dock.ask("SELECT enum_range(NULL::core.size)"), "{small,large}");
}

#[test]
fn a_comment_is_reason_enough_for_a_release() {
    let Some(mut dock) = more("", "COMMENT ON TABLE silver.ships IS 'Every ship';") else { return };
    // This one only adds a visit when there's a new ship.
    dock.lab.change("silver.sql", "WHERE id <= 5;", "WHERE id <= 5 AND id NOT IN (SELECT ship FROM silver.visits);");
    dock.deploy();
    let says = "SELECT coalesce(obj_description('silver.ships'::regclass), 'nothing')";
    let state = dock.rehearse(&to_prod());
    assert_eq!((state.stage, dock.ask(says)), (Stage::Settled, "Every ship".into()), "{state:#?}");
    dock.real.batch_execute("COMMENT ON TABLE silver.ships IS NULL").unwrap();
    let (state, entry) = dock.refresh();
    assert_eq!((state.also.len(), entry.is_some(), dock.ask(says)), (1, true, "Every ship".into()), "{state:#?}");
    let (state, entry) = dock.refresh();
    assert_eq!((state.stage, entry.is_none()), (Stage::Settled, true), "{state:#?}");
}

#[test]
fn a_comment_on_what_stays_the_same_goes_along() {
    let Some(mut dock) = more(
        "CREATE SCHEMA core; CREATE TABLE core.log (id int); COMMENT ON TABLE core.log IS 'Old'; COMMENT ON COLUMN core.log.id IS 'Number';
         CREATE VIEW core.logs AS SELECT id FROM core.log;",
        "COMMENT ON TABLE core.log IS 'Log'; COMMENT ON VIEW core.logs IS 'Logs';",
    ) else {
        return;
    };
    let ([name], _logins) = dock.logins(["deployer"]);
    let database = dock.ask("SELECT current_database()");
    dock.real
        .batch_execute(&format!(
            "GRANT CREATE, TEMP ON DATABASE \"{database}\" TO {name}; GRANT USAGE ON SCHEMA core TO {name};
             GRANT SELECT ON core.log, core.logs TO {name}"
        ))
        .unwrap();
    // Only whoever owns it can say something about it.
    let state = dock.rehearse(&to_prod());
    let owner = dock.ask("SELECT current_user::text");
    let help = format!("The login {name} can't change core.log, core.logs, because {owner} owns that. To allow it: ");
    assert!(state.stage == Stage::Blocked && state.problems.len() == 1, "{state:#?}");
    dock.real.batch_execute(state.problems[0].strip_prefix(&help).unwrap().strip_suffix('.').unwrap()).unwrap();
    let before = dock.all();
    dock.deploy();
    let says = "SELECT concat_ws(' ', obj_description('core.log'::regclass), col_description('core.log'::regclass, 1),
                    obj_description('core.logs'::regclass))";
    assert_eq!(dock.ask(says), "Log Number Logs");
    let state = dock.rehearse(&to_prod());
    assert!(state.also.is_empty(), "{state:#?}");
    dock.undo().unwrap();
    assert_eq!((dock.ask(says), dock.all()), ("Old Number".into(), before));
}

#[test]
fn a_view_with_a_name_that_code_puts_together_is_no_surprise() {
    let Some(mut dock) = more(
        "CREATE SCHEMA core; CREATE TABLE core.few AS SELECT 1 AS id; CREATE VIEW core.surprise AS SELECT id FROM core.few;",
        "DO $$ BEGIN EXECUTE 'CREATE OR REPLACE VIEW core.' || 'sur' || 'prise AS SELECT 2 AS id'; END $$;",
    ) else {
        return;
    };
    let before = dock.all();
    let (state, _) = dock.deploy();
    assert!(cargo(&state)["core.surprise"].starts_with("Changed"), "{state:#?}");
    assert_eq!(dock.ask("SELECT id FROM core.surprise"), "2");
    dock.undo().unwrap();
    assert_eq!(dock.all(), before);
}

#[test]
fn a_sequence_can_move_to_another_table_and_back() {
    let Some(mut dock) = more(
        "CREATE SCHEMA core; CREATE SEQUENCE core.ticket; SELECT nextval('core.ticket'), nextval('core.ticket');
         CREATE TABLE core.old (id int); CREATE SEQUENCE core.spare OWNED BY core.old.id; INSERT INTO core.old VALUES (1);",
        "SELECT count(*) FROM core.old;",
    ) else {
        return;
    };
    let owner =
        "SELECT string_agg(s.relname || ' ' || coalesce(d.refobjid::regclass::text, 'nobody'), ', ' ORDER BY s.relname) FROM pg_class s
                 LEFT JOIN pg_depend d ON d.objid = s.oid AND d.deptype = 'a' AND d.refclassid = 'pg_class'::regclass
                 WHERE s.relkind = 'S' AND s.relnamespace = 'core'::regnamespace";
    let before = dock.all();
    assert_eq!(dock.ask(owner), "spare core.old, ticket nobody");
    // A new table takes one, and the table of the other one gets another shape.
    dock.lab.write(
        "more.sql",
        "CREATE TABLE IF NOT EXISTS core.desk (id bigint); ALTER SEQUENCE core.ticket OWNED BY core.desk.id;
         ALTER TABLE core.old ADD COLUMN IF NOT EXISTS extra int;",
    );
    dock.deploy();
    assert_eq!(dock.ask(owner), "spare core.old, ticket core.desk");
    assert_eq!(dock.ask("SELECT nextval('core.ticket') || ' ' || nextval('core.spare')"), "3 1");
    dock.undo().unwrap();
    assert_eq!((dock.ask(owner), dock.all()), ("spare core.old, ticket nobody".into(), before));
}

#[test]
fn nobody_gets_the_same_number_twice() {
    let Some(mut dock) = more(
        "CREATE SCHEMA core; CREATE TABLE core.bills (id bigserial, note text); INSERT INTO core.bills (note) VALUES ('a'), ('b');",
        "ALTER TABLE core.bills ADD COLUMN IF NOT EXISTS extra int;",
    ) else {
        return;
    };
    let next = "SELECT nextval(pg_get_serial_sequence('core.bills', 'id'))";
    dock.rehearse(&to_prod());
    assert_eq!(dock.ask(next), "3");
    let state = dock.pad.state();
    let why = dock.pad.launch(dock.pad.start().unwrap(), &state.id, "prod").unwrap_err();
    assert!(format!("{why:#}").contains("core.bills"), "{why:#}");

    dock.deploy();
    assert_eq!(dock.ask("SELECT count(extra) FROM core.bills"), "0");
    // Someone has a number, and is still busy with what gets it.
    assert_eq!(dock.ask(next), "4");
    dock.undo().unwrap();
    assert_eq!(dock.ask("SELECT count(*) FROM information_schema.columns WHERE table_name = 'bills'"), "2");
    assert_eq!(dock.ask(next), "5");
}

#[test]
fn a_function_with_its_tables_built_in_follows_them() {
    let Some(mut dock) = more(
        "",
        "CREATE SCHEMA IF NOT EXISTS core;
         CREATE OR REPLACE FUNCTION core.total() RETURNS numeric LANGUAGE sql BEGIN ATOMIC SELECT sum(tons) FROM silver.ships; END;",
    ) else {
        return;
    };
    // The step before this one throws the table away, together with the function.
    dock.deploy();
    assert_eq!(dock.ask("SELECT core.total()"), "315.0");
    let before = dock.all();
    dock.lab.change("silver.sql", "SELECT id, name, tons FROM", "SELECT id, name, tons, 1 AS extra FROM");
    dock.lab.change("more.sql", "SELECT sum(tons)", "SELECT sum(tons) + 1");
    dock.deploy();
    assert_eq!(dock.ask("SELECT core.total()"), "316.0");
    dock.undo().unwrap();
    assert_eq!((dock.ask("SELECT core.total()"), dock.all()), ("315.0".into(), before));
}

#[test]
fn only_indexes_with_that_function_are_made_again() {
    let Some(mut dock) = more(
        "CREATE SCHEMA core; CREATE SCHEMA theirs;
         CREATE FUNCTION core.tidy(t text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT lower(t)';
         CREATE FUNCTION theirs.neat(t text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT core.tidy(t)';
         CREATE TABLE theirs.names (name text); INSERT INTO theirs.names VALUES ('a');
         CREATE INDEX by_tidy ON theirs.names (core.tidy(name)); CREATE INDEX by_neat ON theirs.names (theirs.neat(name));
         CREATE INDEX by_lower ON theirs.names (lower(name)) WHERE name > '';",
        "SELECT 1;",
    ) else {
        return;
    };
    let ([name, other], _logins) = dock.logins(["deployer", "other"]);
    let database = dock.ask("SELECT current_database()");
    dock.real
        .batch_execute(&format!(
            "GRANT CREATE, TEMP ON DATABASE \"{database}\" TO {name}; ALTER SCHEMA core OWNER TO {name}; ALTER FUNCTION core.tidy OWNER TO {name};
             GRANT USAGE ON SCHEMA theirs TO {name}; GRANT USAGE ON SCHEMA core TO {other}; GRANT SELECT ON theirs.names TO {name}"
        ))
        .unwrap();
    dock.deploy();
    let made = "SELECT string_agg(relname || ' ' || relfilenode, ', ' ORDER BY relname) FROM pg_class WHERE relname LIKE 'by\\_%'";
    let split = |all: String| -> Vec<String> { all.split(", ").map(String::from).collect() };
    let first = split(dock.ask(made));

    // They belong to someone else, so all that Gremlin can do is say so.
    dock.lab.write("more.sql", "CREATE OR REPLACE FUNCTION core.tidy(t text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT upper(t)';");
    let (state, _) = dock.deploy();
    let notes: Vec<&String> = state.notes.iter().filter(|note| note.contains("REINDEX INDEX")).collect();
    assert!(notes.len() == 2 && notes[0].contains("by_neat") && notes[1].contains("by_tidy"), "{:#?}", state.notes);
    assert_eq!(split(dock.ask(made)), first);

    dock.undo().unwrap();
    dock.real.batch_execute(&format!("ALTER TABLE theirs.names OWNER TO {name}; GRANT CREATE ON SCHEMA theirs TO {name}")).unwrap();
    let (state, _) = dock.deploy();
    assert!(!state.notes.iter().any(|note| note.contains("REINDEX INDEX")), "{:#?}", state.notes);
    let then = split(dock.ask(made));
    let same: Vec<bool> = first.iter().zip(&then).map(|(first, then)| first == then).collect();
    assert_eq!(same, [true, false, false], "{first:?} {then:?}");
    dock.real.batch_execute("SET enable_seqscan = off").unwrap();
    assert_eq!(dock.ask("SELECT (SELECT name FROM theirs.names WHERE core.tidy(name) = 'A') || (SELECT name FROM theirs.names WHERE theirs.neat(name) = 'A')"), "aa");
}

#[test]
fn a_table_that_only_loses_its_link_is_not_copied() {
    let Some(mut dock) = dock(port(), "") else { return };
    dock.deploy();
    dock.real
        .batch_execute(
            "CREATE SCHEMA far; CREATE TABLE far.away (ship int REFERENCES silver.ships (id)); INSERT INTO far.away VALUES (1), (2)",
        )
        .unwrap();
    dock.lab.change("silver.sql", "SELECT id, name, tons FROM", "SELECT id, name, tons::float8 AS tons FROM");
    let state = dock.rehearse(&to_prod());
    assert_eq!(state.stage, Stage::Ready, "{:#?}", state.problems);
    let copy = dock.ask(&format!("SELECT datname FROM pg_database WHERE datname LIKE '%\\_r{}'", &state.id[..8]));
    let mut config: postgres::Config = std::env::var("GREMLIN_TEST_DB").unwrap().parse().unwrap();
    let rows = config.dbname(&copy).connect(postgres::NoTls).unwrap().query_one("SELECT count(*) FROM far.away", &[]).unwrap();
    assert_eq!(rows.get::<_, i64>(0), 0);
    dock.launch();
    assert_eq!(dock.ask("SELECT count(*) FROM pg_constraint WHERE conrelid = 'far.away'::regclass AND contype = 'f'"), "1");
}
