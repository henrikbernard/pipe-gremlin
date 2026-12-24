//! Lets the gremlin loose on pipelines of someone's own code, on a real Postgres. As in steps.rs, these tests do nothing
//! without GREMLIN_TEST_DB.
#![cfg(unix)]

mod lab;

use std::{
    collections::BTreeMap,
    fs,
    process::{Command, Stdio},
    str::FromStr,
    thread,
    time::{Duration, Instant},
};

use gremlin::{
    attack::State,
    floor::{CheckStatus, Factory, Status},
    runner::Runner,
};
use lab::{Lab, PSQL, after, all, databases, lab, neat, raid, ready, refused, request, run, same, shop, state, statuses, verdicts};

#[test]
fn every_attack_on_raw_tables_gets_the_right_verdict() {
    let Some(lab) = neat() else { return };
    let runner = ready(&lab);
    let project = runner.project();
    let raw: Vec<&str> = project.nodes.iter().filter(|n| n.breakable).map(|n| n.name.as_str()).collect();
    assert_eq!(raw, ["bronze.customers", "bronze.orders"]);

    let reports = raid(&runner, "table.bronze.orders", &[]);
    same(
        verdicts(&project, &reports),
        &[
            // The mart is a view, so it shows whatever gets into silver, also before a check has looked.
            ("twice", "TooLate: unique on silver.orders > marts.sales"),
            ("lost", "Missed: > marts.sales"),
            ("nothing", "Missed: > marts.sales"),
            ("empty:id", "Caught: not_null on silver.orders"),
            ("gone:id", "Caught: step silver"),
            ("wild:id", "Harmless:"),
            ("empty:customer", "Missed: > marts.sales"),
            ("gone:customer", "Caught: step silver"),
            ("wild:customer", "TooLate: relationships on silver.orders > marts.sales"),
            ("empty:amount", "Missed: > marts.sales"),
            ("gone:amount", "Caught: step silver"),
            ("strange:amount", "Caught: step silver"),
        ],
    );
    let twice = after(&reports, "twice");
    assert_eq!((twice.broken, twice.total), (2, 100));
    let silver = &twice.verdict.nodes["table.silver.orders"];
    assert_eq!((silver.state, silver.before, silver.rows), (State::Broken, Some(100), Some(102)));
    let gone = after(&reports, "gone:amount");
    assert!(gone.verdict.alarms[0].message.as_ref().unwrap().contains("column \"amount\" does not exist"), "{gone:?}");
    // The step stopped, so whoever looks at these still sees what was there before.
    assert_eq!(gone.verdict.nodes["table.silver.orders"].state, State::Held);

    same(
        verdicts(&project, &raid(&runner, "table.bronze.customers", &[])),
        &[
            ("twice", "Missed: > marts.sales"),
            ("lost", "TooLate: relationships on silver.orders > marts.sales"),
            ("nothing", "TooLate: relationships on silver.orders > marts.sales"),
            ("empty:id", "TooLate: relationships on silver.orders > marts.sales"),
            // Without this one, SELECT * puts a name where a number belongs.
            ("gone:id", "Caught: step silver"),
            ("wild:id", "TooLate: relationships on silver.orders > marts.sales"),
            ("empty:name", "Missed: > marts.sales"),
            // And without this one, it fits.
            ("gone:name", "Missed: > marts.sales"),
            ("strange:name", "Missed: > marts.sales"),
        ],
    );
}

/// Nobody would guess it from the error: the table that it was filling is empty now.
#[test]
fn a_step_that_stops_halfway_leaves_a_mess() {
    let Some(lab) = shop() else { return };
    let runner = ready(&lab);
    let reports = raid(&runner, "table.bronze.orders", &["gone:amount"]);
    same(verdicts(&runner.project(), &reports), &[("gone:amount", "TooLate: step silver > marts.sales")]);
    let silver = &reports[0].verdict.nodes["table.silver.orders"];
    assert_eq!((silver.state, silver.before, silver.rows), (State::Broken, Some(100), Some(0)));
    let details = runner.details("table.bronze.orders", "gone:amount").unwrap();
    let advice = details.advice.unwrap();
    assert!(advice.text.contains("The step silver stopped halfway") && advice.text.contains("one transaction"), "{advice:?}");

    // Nobody can read this one until it's filled.
    let more = "DROP MATERIALIZED VIEW IF EXISTS marts.share;
                CREATE MATERIALIZED VIEW marts.share AS SELECT 1.0 / (count(*) - 90) AS share FROM silver.orders WITH NO DATA;
                REFRESH MATERIALIZED VIEW marts.share;";
    lab.change("marts.sql", "GROUP BY 1;", &format!("GROUP BY 1; {more}"));
    assert!(runner.reload().unwrap());
    run(&runner, all());
    let reports = raid(&runner, "table.bronze.orders", &["lost"]);
    let lost = after(&reports, "lost");
    same(verdicts(&runner.project(), std::slice::from_ref(lost)), &[("lost", "TooLate: step marts > marts.sales marts.share")]);
    let share = runner.project().nodes.iter().find(|node| node.name == "marts.share").unwrap().id.clone();
    assert!(lost.verdict.nodes[&share].state == State::Broken && !lost.verdict.nodes[&share].readable, "{lost:?}");
}

/// When Postgres goes away, that's not a check that goes off.
#[test]
fn a_lost_connection_is_no_verdict() {
    let Some(lab) = neat() else { return };
    lab.write("checks/gone.sql", "SELECT pg_terminate_backend(pg_backend_pid()) FROM silver.orders WHERE amount IS NULL");
    lab.change("gremlin.yml", "  marts.sales:", "  checks/gone.sql: silver.orders\n  marts.sales:");
    let runner = ready(&lab);
    let refused = refused(&runner, "table.bronze.orders", &["empty:amount"]);
    assert!(refused.contains("Postgres broke off the connection"), "{refused}");
    assert!(runner.reports("table.bronze.orders").0.is_empty());
    assert_eq!(databases(&lab), [""]);
}

/// Once the column is gone, Postgres can't say any more what such a check is about.
#[test]
fn a_check_on_another_table_notices_a_column_that_is_gone() {
    let Some(lab) = neat() else { return };
    lab.change("gremlin.yml", "  silver.orders:", "  bronze.orders:\n    customer: {relationships: bronze.customers.id}\n  silver.orders:");
    let runner = ready(&lab);
    same(
        verdicts(&runner.project(), &raid(&runner, "table.bronze.customers", &["gone:id", "gone:name", "lost"])),
        &[
            ("gone:id", "Caught: relationships on bronze.orders"),
            ("gone:name", "Missed: > marts.sales"),
            ("lost", "Caught: relationships on bronze.orders"),
        ],
    );
}

/// Neither of these is in the database itself.
#[test]
fn a_copy_has_the_settings_and_the_privileges_of_the_original() {
    let Some(lab) = neat() else { return };
    let mine = "DO $$ BEGIN
        EXECUTE format('ALTER DATABASE %I SET search_path = silver, \"$user\"', current_database());
        EXECUTE format('REVOKE ALL ON DATABASE %I FROM PUBLIC', current_database());
        EXECUTE format('GRANT TEMPORARY ON DATABASE %I TO PUBLIC', current_database());
        EXECUTE format('GRANT CONNECT ON DATABASE %I TO pg_monitor WITH GRANT OPTION', current_database());
        EXECUTE format('REVOKE CREATE ON DATABASE %I FROM CURRENT_USER', current_database());
    END $$; COMMENT ON";
    lab.change("tables.sql", "COMMENT ON", mine);
    let seen = "SELECT current_setting('search_path'), (SELECT string_agg(item::text, ' ' ORDER BY item::text) FROM unnest(datacl) AS item)
        FROM pg_database WHERE datname = current_database();";
    lab.write("seen.sql", seen);
    lab.change("gremlin.yml", "-f marts.sql", "-f marts.sql -At -f seen.sql >> seen.log");
    let runner = ready(&lab);
    raid(&runner, "table.bronze.orders", &["lost"]);
    let seen = fs::read_to_string(lab.dir.path().join("seen.log")).unwrap();
    let mut seen: Vec<&str> = seen.lines().collect();
    assert_eq!(seen.len(), 5, "{seen:?}");
    seen.dedup();
    let odd = ["silver, \"$user\"|", "=T/", "=Tc/", "pg_monitor=c*/"];
    assert!(seen.len() == 1 && odd.iter().all(|part| seen[0].contains(part)), "{seen:?}");
}

/// Real pipelines write logs and reports. Those are no reason to say that a step has changed, and in the end they have
/// to be about good data again.
#[test]
fn steps_that_write_files_stay_the_same() {
    let yml = format!(
        "steps:
  - {{name: tables, run: '{PSQL} -f tables.sql > tables.log; date +%s%N >> all.log', once: true}}
  - {{name: load, run: '{PSQL} -f load.sql; date +%s%N >> all.log', from: SQL Server}}
  - {{name: silver, run: '{PSQL} -f silver.sql; date +%s%N >> all.log'}}
  - {{name: report, run: '{PSQL} -At -c \"select * from report order by 1\" > report.txt'}}
"
    );
    let files = [
        ("tables.sql", "SELECT 'made'; CREATE TABLE raw (id int, n int); CREATE TABLE report (id int, n int);"),
        ("load.sql", "TRUNCATE raw; INSERT INTO raw SELECT i, i FROM generate_series(1, 3) i;"),
        ("silver.sql", "TRUNCATE report; INSERT INTO report SELECT * FROM raw;"),
        // From before Gremlin was there.
        ("all.log", "old\n"),
    ];
    let Some(lab) = lab(&yml, &files) else { return };
    let report = || fs::read_to_string(lab.dir.path().join("report.txt")).unwrap();
    let steps = |runner: &Runner| {
        let mut names: Vec<String> = runner.plan(&all()).unwrap().names().into_iter().collect();
        names.sort();
        names.join(" ")
    };
    let mut runner = lab.open();
    for _ in 0..2 {
        run(&runner, all());
        assert_eq!(steps(&runner), "report silver");
        assert!(statuses(&runner).values().all(|status| *status == Status::Built));
        // Also for whoever opens it again.
        drop(runner);
        runner = lab.open();
        assert!(statuses(&runner).values().all(|status| *status == Status::Built));
        assert_eq!(steps(&runner), "report silver");
    }
    assert_eq!(report(), "1|1\n2|2\n3|3\n");
    // Nor is it news when someone clears one of them up.
    lab.write("report.txt", "");
    assert!(runner.reload().unwrap());
    assert!(statuses(&runner).values().all(|status| *status == Status::Built));

    let reports = raid(&runner, "table.public.raw", &["wild:n", "nothing"]);
    same(verdicts(&runner.project(), &reports), &[("nothing", "Missed: > report"), ("wild:n", "Missed: > report")]);
    assert_eq!(report(), "1|1\n2|2\n3|3\n");
    assert_eq!(steps(&runner), "report silver");

    // Someone's own change does count.
    lab.write("load.sql", "TRUNCATE raw; INSERT INTO raw VALUES (9, 9);");
    assert_eq!(steps(&runner), "load report silver");
}

/// Everything in these tables, and what Postgres itself remembers about them.
fn everything(client: &mut postgres::Client, tables: &[&str]) -> Vec<String> {
    let rows = |table: &&str| {
        let sql = format!("SELECT string_agg(t::text, ';') || max(t.ctid::text) || max(t.xmin::text) FROM {table} t");
        client.query_one(&sql, &[]).unwrap().get::<_, Option<String>>(0).unwrap_or_default()
    };
    tables.iter().map(rows).collect()
}

#[test]
fn only_copies_get_broken_and_nothing_of_them_stays() {
    let Some(lab) = neat() else { return };
    lab.change("gremlin.yml", "-f marts.sql", "-f marts.sql -At -c \"select current_database()\" >> where.log");
    let runner = ready(&lab);
    let tables = ["bronze.orders", "bronze.customers", "silver.orders", "silver.customers"];
    let before = (everything(&mut lab.inside(), &tables), statuses(&runner), lab::web(&runner.project()));
    let checks = || runner.states().into_values().map(|state| (state.rows, state.ms, state.checks.len())).collect::<Vec<_>>();
    let (seen, name) = (checks(), lab.database().unwrap());
    fs::remove_file(lab.dir.path().join("where.log")).unwrap();

    raid(&runner, "table.bronze.orders", &[]);
    assert_eq!((everything(&mut lab.inside(), &tables), statuses(&runner), lab::web(&runner.project())), before);
    assert_eq!(checks(), seen);
    assert_eq!(databases(&lab), [""]);
    let places = fs::read_to_string(lab.dir.path().join("where.log")).unwrap();
    let mut places: Vec<&str> = places.lines().map(|line| line.strip_prefix(&name).unwrap()).collect();
    // Two runs on good data, one for every attack that got past the checks and one to be sure at the end.
    assert_eq!(places.len(), 2 + 5 + 1, "{places:?}");
    places.sort();
    places.dedup();
    assert_eq!(places, ["_control", "_trial"]);

    // Whoever opens it again finds the factory the way it was.
    drop(runner);
    assert_eq!(statuses(&lab.open()), before.1);
}

#[test]
fn postgres_itself_can_refuse_broken_data() {
    let yml = format!(
        "steps:
  - {{name: tables, run: '{PSQL} -f tables.sql', once: true}}
  - {{name: load, run: '{PSQL} -f load.sql', from: SQL Server}}
  - {{name: marts, run: '{PSQL} -f marts.sql'}}
"
    );
    let files = [
        (
            "tables.sql",
            "CREATE SCHEMA raw;
             CREATE TABLE raw.customers (id int PRIMARY KEY, name text NOT NULL, email varchar(20) CHECK (email LIKE '%@%'), code varchar(8));
             CREATE TABLE raw.orders (id int PRIMARY KEY, customer int NOT NULL REFERENCES raw.customers DEFERRABLE INITIALLY DEFERRED, price numeric(6, 2));
             CREATE VIEW raw.names AS SELECT name FROM raw.customers;",
        ),
        (
            "load.sql",
            "TRUNCATE raw.customers, raw.orders;
             INSERT INTO raw.customers SELECT i, 'c' || i, 'c' || i || '@shop.io', 'k' || i FROM generate_series(1, 20) i;
             INSERT INTO raw.orders SELECT i, i % 20 + 1, i * 90 FROM generate_series(1, 60) i;",
        ),
        (
            "marts.sql",
            "BEGIN; DROP TABLE IF EXISTS sales;
             CREATE TABLE sales AS SELECT c.name, c.email, c.code, sum(o.price) AS total
             FROM raw.orders o LEFT JOIN raw.customers c ON c.id = o.customer GROUP BY 1, 2, 3; COMMIT;",
        ),
    ];
    let Some(lab) = lab(&yml, &files) else { return };
    let runner = ready(&lab);
    let reports = raid(&runner, "table.raw.customers", &[]);
    same(
        verdicts(&runner.project(), &reports),
        &[
            ("twice", "Caught: Postgres on raw.customers"),
            // The orders point at them.
            ("lost", "Caught: Postgres on raw.customers"),
            ("nothing", "Caught: Postgres on raw.customers"),
            ("empty:id", "Caught: Postgres on raw.customers"),
            ("gone:id", "Caught: Postgres on raw.customers"),
            ("wild:id", "Caught: Postgres on raw.customers"),
            ("empty:name", "Caught: Postgres on raw.customers"),
            // A view needs it.
            ("gone:name", "Caught: Postgres on raw.customers"),
            ("strange:name", "Missed: > raw.names sales"),
            ("empty:email", "Missed: > sales"),
            ("gone:email", "Caught: step marts"),
            ("strange:email", "Missed: > sales"),
            ("empty:code", "Missed: > sales"),
            ("gone:code", "Caught: step marts"),
            // It only has room for the start of it.
            ("strange:code", "Missed: > sales"),
        ],
    );
    let twice = after(&reports, "twice");
    assert!(twice.verdict.alarms[0].message.as_ref().unwrap().contains("duplicate key"), "{twice:?}");
    assert!(twice.verdict.nodes.values().all(|fate| fate.state == State::Held), "{twice:?}");
    let sample = runner.details("table.raw.customers", "twice").unwrap().sample.unwrap();
    assert_eq!((sample.columns.len(), sample.rows.len()), (4, 1));

    let reports = raid(&runner, "table.raw.orders", &["twice", "lost", "empty:customer", "gone:customer", "wild:customer", "wild:price"]);
    same(
        verdicts(&runner.project(), &reports),
        &[
            ("twice", "Caught: Postgres on raw.orders"),
            ("lost", "Missed: > sales"),
            ("empty:customer", "Caught: Postgres on raw.orders"),
            ("gone:customer", "Caught: step marts"),
            // Also when that's only checked at the end.
            ("wild:customer", "Caught: Postgres on raw.orders"),
            ("wild:price", "Missed: > sales"),
        ],
    );
    // Only one price is low enough to become 100 times as high.
    assert_eq!(after(&reports, "wild:price").broken, 1);
}

#[test]
fn what_changes_by_itself_is_nobodys_fault() {
    let yml = format!(
        "steps:
  - {{name: load, run: '{PSQL} -f load.sql', from: SQL Server}}
  - {{name: marts, run: '{PSQL} -f marts.sql'}}
"
    );
    let files = [
        (
            "load.sql",
            "CREATE TABLE IF NOT EXISTS orders (id int, amount int, note text); TRUNCATE orders;
             INSERT INTO orders SELECT i, i, 'n' || i FROM generate_series(1, 30) i;",
        ),
        (
            "marts.sql",
            "DROP TABLE IF EXISTS total, numbered;
             CREATE TABLE total AS SELECT clock_timestamp() AS made, gen_random_uuid() AS key, count(*) AS n, sum(amount) AS amount FROM orders;
             CREATE TABLE numbered AS SELECT row_number() OVER () AS nr, amount FROM orders;",
        ),
    ];
    let Some(lab) = lab(&yml, &files) else { return };
    let runner = ready(&lab);
    let reports = raid(&runner, "table.public.orders", &["wild:amount", "empty:note", "lost"]);
    let project = runner.project();
    same(
        verdicts(&project, &reports),
        &[("wild:amount", "Missed: > numbered total"), ("empty:note", "Harmless:"), ("lost", "Missed: > numbered total")],
    );
    let columns = |attack: &str, node: &str| after(&reports, attack).verdict.nodes[node].columns.clone();
    assert_eq!(columns("wild:amount", "table.public.total"), ["amount"]);
    assert_eq!(columns("lost", "table.public.total"), ["amount", "n"]);
    // The rows arrive in the order that they had, so their numbers stay the same.
    assert_eq!(columns("wild:amount", "table.public.numbered"), ["amount"]);
    let notes = runner.reports("table.public.orders").1.join(" ");
    assert!(notes.contains("made") && notes.contains("key") && !notes.contains("numbered"), "{notes}");
}

/// Nobody can see what these do, so the gremlin says that it doesn't know.
#[test]
fn a_step_without_a_table_really_runs() {
    let yml = |mail: &str| {
        format!(
            "steps:
  - {{name: load, run: '{PSQL} -f load.sql', from: SQL Server}}
  - {{name: marts, run: '{PSQL} -f marts.sql'}}
  - {{name: mail, run: '{PSQL} -At -c \"select count(*) from sales\" >> mail.txt'{mail}}}
"
        )
    };
    let files = [
        (
            "load.sql",
            "CREATE TABLE IF NOT EXISTS orders (id int, note text); TRUNCATE orders; INSERT INTO orders SELECT i, 'x' FROM generate_series(1, 30) i;",
        ),
        ("marts.sql", "CREATE TABLE IF NOT EXISTS sales (id int); TRUNCATE sales; INSERT INTO sales SELECT id FROM orders;"),
    ];
    let Some(lab) = lab(&yml(""), &files) else { return };
    let runner = ready(&lab);
    let mails = || fs::read_to_string(lab.dir.path().join("mail.txt")).unwrap().lines().map(String::from).collect::<Vec<_>>();
    let reports = raid(&runner, "table.public.orders", &["nothing", "empty:note", "gone:id"]);
    // It worked with broken data, but nobody looks at a step.
    same(
        verdicts(&runner.project(), &reports),
        &[("nothing", "Missed: > sales"), ("empty:note", "Harmless:"), ("gone:id", "TooLate: step marts > sales")],
    );
    let state = |attack: &str| after(&reports, attack).verdict.nodes["step.mail"].state;
    assert_eq!([state("nothing"), state("empty:note"), state("gone:id")], [State::Broken, State::Clean, State::Held]);
    // One run, two on good data, two attacks that got this far and one on good data at the end.
    assert_eq!(mails(), ["30", "30", "30", "0", "30", "30"]);
    let notes = runner.reports("table.public.orders").1.join(" ");
    assert!(notes.contains("I can't see what mail does") && notes.contains("only: release"), "{notes}");

    let head = fs::read_to_string(lab.dir.path().join("gremlin.yml")).unwrap();
    let head = head.split("steps:").next().unwrap();
    lab.write("gremlin.yml", &format!("{head}{}", yml(", only: release")));
    fs::write(lab.dir.path().join("mail.txt"), "").unwrap();
    raid(&runner, "table.public.orders", &["nothing"]);
    assert!(mails().is_empty());
    assert_eq!(runner.reports("table.public.orders").1, Vec::<String>::new());
}

/// A shop where the silver step takes a minute as soon as an amount is missing.
fn slow() -> Option<Lab> {
    let lab = neat()?;
    lab.change(
        "silver.sql",
        "BEGIN;",
        "SELECT pg_sleep(CASE WHEN EXISTS (SELECT FROM bronze.orders WHERE amount IS NULL) THEN 60 ELSE 0 END); BEGIN;",
    );
    Some(lab)
}

/// Waits until something in this copy is asleep. With good data, the slow step doesn't sleep at all.
fn until_it_sleeps(lab: &Lab, copy: &str) {
    let asleep = "SELECT count(*) FROM pg_stat_activity WHERE datname = $1 AND wait_event = 'PgSleep'";
    let (mut admin, name, start) = (lab.admin(), lab.database().unwrap() + copy, Instant::now());
    while admin.query_one(asleep, &[&name]).unwrap().get::<_, i64>(0) == 0 {
        assert!(start.elapsed() < Duration::from_secs(180), "It never got there");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_raid_can_be_stopped() {
    let Some(lab) = slow() else { return };
    let runner = ready(&lab);
    let before = statuses(&runner);
    thread::scope(|scope| {
        let raid = runner.clone().plan_attack(&request("table.bronze.orders", &["lost", "empty:amount", "gone:amount"]), None).unwrap();
        let work = scope.spawn(|| raid().unwrap());
        until_it_sleeps(&lab, "_trial");
        let start = Instant::now();
        runner.stop();
        let done = work.join().unwrap();
        assert_eq!((done.stopped, done.running, done.done, done.total), (true, false, 3, 5));
        // The step would have gone on for a minute.
        assert!(start.elapsed() < Duration::from_secs(30), "{:?}", start.elapsed());
    });
    assert_eq!((databases(&lab), statuses(&runner)), (vec![String::new()], before));
    // What it had found out by then still counts.
    let (reports, notes) = runner.reports("table.bronze.orders");
    same(verdicts(&runner.project(), &reports), &[("lost", "Missed: > marts.sales")]);
    assert!(notes.is_empty(), "{notes:?}");
    raid(&runner, "table.bronze.orders", &["gone:amount"]);
    assert_eq!(runner.reports("table.bronze.orders").0.len(), 2);
}

/// Without the last run on good data, a file can still have something of the gremlin in it.
#[test]
fn a_raid_that_stops_halfway_says_what_it_left_behind() {
    let Some(lab) = slow() else { return };
    lab.change("gremlin.yml", "-f marts.sql", "-f marts.sql -At -c \"select sum(total) from marts.sales\" > sales.txt; PSQL -f nap.sql");
    lab.change("gremlin.yml", "PSQL", PSQL);
    lab.write("nap.sql", "SELECT 1;");
    let runner = ready(&lab);
    let stopped = || {
        thread::scope(|scope| {
            let raid = runner.clone().plan_attack(&request("table.bronze.orders", &["empty:amount"]), None).unwrap();
            let work = scope.spawn(|| raid().unwrap());
            until_it_sleeps(&lab, "_trial");
            runner.stop();
            assert!(work.join().unwrap().stopped);
        });
        let (reports, notes) = runner.reports("table.bronze.orders");
        assert!(reports.is_empty());
        notes
    };
    // The silver step is still busy, so the next one never saw any of it.
    assert_eq!(stopped(), Vec::<String>::new());

    lab.change("silver.sql", "THEN 60", "THEN 0");
    lab.write("nap.sql", "SELECT pg_sleep(CASE WHEN EXISTS (SELECT FROM bronze.orders WHERE amount IS NULL) THEN 60 ELSE 0 END);");
    run(&runner, all());
    for _ in 0..2 {
        let notes = stopped();
        assert!(notes.len() == 1 && notes[0].contains("What marts left behind"), "{notes:?}");
    }
    raid(&runner, "table.bronze.orders", &["gone:amount"]);
    assert_eq!(runner.reports("table.bronze.orders").1, Vec::<String>::new());
}

/// Also while it looks up what people still see after a step that failed.
#[test]
fn a_raid_can_be_stopped_while_it_looks_back() {
    let Some(lab) = neat() else { return };
    let nap = "sum(o.amount) AS total, CASE WHEN current_database() LIKE '%\\_good' AND pg_sleep(60) IS NOT NULL THEN 1 ELSE 0 END AS nap";
    lab.change("marts.sql", "sum(o.amount) AS total", nap);
    let runner = ready(&lab);
    thread::scope(|scope| {
        let raid = runner.clone().plan_attack(&request("table.bronze.orders", &["gone:amount"]), None).unwrap();
        let work = scope.spawn(|| raid().unwrap());
        until_it_sleeps(&lab, "_good");
        let start = Instant::now();
        runner.stop();
        assert!(work.join().unwrap().stopped);
        assert!(start.elapsed() < Duration::from_secs(30), "{:?}", start.elapsed());
    });
    assert_eq!(databases(&lab), [""]);
}

/// A shop where something happens in the last run of a raid. Before that one come the run itself, two more on good data
/// and one for every attack.
fn at_last(attacks: usize, what: &str) -> Option<Lab> {
    let lab = neat()?;
    lab.write("last.sh", &format!("echo x >> runs.txt; if [ $(wc -l < runs.txt) -eq {} ]; then {what}; fi", 4 + attacks));
    lab.write("more.sql", "SELECT 1 / count(*) FROM bronze.orders;");
    lab.change("gremlin.yml", &format!("{PSQL} -f marts.sql"), &format!("sh last.sh; {PSQL} -f marts.sql -f more.sql > sales.txt"));
    Some(lab)
}

#[test]
fn a_step_that_fails_now_and_then_proves_nothing() {
    let Some(lab) = at_last(2, "exit 1") else { return };
    let runner = ready(&lab);
    // Without rows, the last step divides by zero. But this time that step also fails with good data.
    raid(&runner, "table.bronze.orders", &["lost", "nothing"]);
    let (reports, notes) = runner.reports("table.bronze.orders");
    same(verdicts(&runner.project(), &reports), &[("lost", "Missed: > marts.sales")]);
    let notes = notes.join(" ");
    for part in [
        "also without me. The step marts stops with an error: The command ended with code 1.",
        "What marts left behind outside the database can still be about broken data",
    ] {
        assert!(notes.contains(part), "{part}: {notes}");
    }
    let unclear = runner.unclear("table.bronze.orders");
    assert!(
        unclear.len() == 1 && unclear[0].attack.id == "nothing" && unclear[0].why.contains("also goes wrong now and then"),
        "{unclear:?}"
    );
    // The next time it works.
    let reports = raid(&runner, "table.bronze.orders", &["nothing"]);
    assert!(runner.unclear("table.bronze.orders").is_empty());
    same(verdicts(&runner.project(), &reports), &[("lost", "Missed: > marts.sales"), ("nothing", "TooLate: step marts > marts.sales")]);
}

#[test]
fn the_last_run_is_about_the_same_code() {
    let Some(lab) = at_last(1, "echo '-- more' >> marts.sql") else { return };
    let runner = ready(&lab);
    let refused = refused(&runner, "table.bronze.orders", &["lost"]);
    assert!(refused.contains("The step marts changed while the gremlin was busy"), "{refused}");
    same(verdicts(&runner.project(), &runner.reports("table.bronze.orders").0), &[("lost", "Missed: > marts.sales")]);
}

/// Postgres doesn't drop a template. The other copies still go, and whoever stopped the gremlin hears about it too.
#[test]
fn a_copy_that_will_not_go_is_no_secret() {
    let Some(lab) = slow() else { return };
    let stay = "DO $$ BEGIN IF current_database() LIKE '%\\_control' THEN
        EXECUTE format('ALTER DATABASE %I IS_TEMPLATE true', current_database()); END IF; END $$;";
    let silver = fs::read_to_string(lab.dir.path().join("silver.sql")).unwrap();
    lab.write("silver.sql", &format!("{stay} {silver}"));
    let runner = ready(&lab);
    let free = || lab.admin().batch_execute(&format!("ALTER DATABASE \"{}_control\" IS_TEMPLATE false", lab.database().unwrap())).unwrap();
    let refused = refused(&runner, "table.bronze.orders", &["gone:amount"]);
    assert!(refused.contains("Can't throw away the copies of the database: cannot drop a template database"), "{refused}");
    assert_eq!(databases(&lab), ["", "_control"]);
    free();

    thread::scope(|scope| {
        let raid = runner.clone().plan_attack(&request("table.bronze.orders", &["empty:amount"]), None).unwrap();
        let work = scope.spawn(|| raid().unwrap());
        until_it_sleeps(&lab, "_trial");
        runner.stop();
        assert!(work.join().unwrap().stopped);
    });
    let notes = runner.reports("table.bronze.orders").1.join(" ");
    assert!(notes.contains("Can't throw away the copies of the database"), "{notes}");
    assert_eq!(databases(&lab), ["", "_control"]);
    free();
    drop(runner);
    lab.open();
    assert_eq!(databases(&lab), [""]);
}

/// It would compare what the new code makes of broken data with what the old code made of good data.
#[test]
fn a_raid_stops_when_the_code_changes() {
    let Some(lab) = slow() else { return };
    lab.change("silver.sql", "THEN 60", "THEN 3");
    let runner = ready(&lab);
    thread::scope(|scope| {
        let raid = runner.clone().plan_attack(&request("table.bronze.orders", &["empty:amount"]), None).unwrap();
        let work = scope.spawn(|| raid().unwrap_err().to_string());
        until_it_sleeps(&lab, "_trial");
        lab.change("marts.sql", "sum(o.amount)", "sum(o.amount) + 1");
        assert!(!runner.reload().unwrap());
        let refused = work.join().unwrap();
        assert!(refused.contains("The step marts changed while the gremlin was busy"), "{refused}");
    });
    assert!(runner.reports("table.bronze.orders").0.is_empty());
    assert_eq!(databases(&lab), [""]);
    let refused = refused(&runner, "table.bronze.orders", &[]);
    assert!(refused.contains("The step marts has changed. Run the factory first"), "{refused}");
}

#[test]
fn what_an_unlucky_raid_left_behind_is_cleaned_up() {
    let Some(mut lab) = shop() else { return };
    let runner = ready(&lab);
    let name = lab.database().unwrap();
    drop(runner);
    let mut admin = lab.admin();
    let about = "SELECT shobj_description(oid, 'pg_database') FROM pg_database WHERE datname = $1";
    let mark: String = admin.query_one(about, &[&name]).unwrap().get(0);
    // It wasn't even finished, so nobody can get in.
    admin.batch_execute(&format!("CREATE DATABASE \"{name}_trial\" ALLOW_CONNECTIONS false")).unwrap();
    admin.batch_execute(&format!("COMMENT ON DATABASE \"{name}_trial\" IS '{mark}'")).unwrap();
    // Someone else's, with the same name by accident.
    admin.batch_execute(&format!("CREATE DATABASE \"{name}_good\"")).unwrap();
    lab.extra.push(format!("{name}_good"));
    let runner = lab.open();
    assert_eq!(databases(&lab), ["", "_good"]);
    let refused = refused(&runner, "table.bronze.orders", &["lost"]);
    assert!(refused.contains(&format!("{name}_good")) && refused.contains("Gremlin didn't make it"), "{refused}");
    assert_eq!(databases(&lab), ["", "_good"]);
}

/// Postgres only copies a database that nobody is using.
#[test]
fn whoever_looks_into_the_database_has_to_leave_first() {
    let Some(lab) = shop() else { return };
    let runner = ready(&lab);
    let mut other = postgres::Config::from_str(&lab.server).unwrap();
    let mut other = other.dbname(&lab.database().unwrap()).connect(postgres::NoTls).unwrap();
    let refused = refused(&runner, "table.bronze.orders", &["lost"]);
    assert!(refused.contains("Something else is looking into"), "{refused}");
    // It's their connection, so it stays. This one never said what it's called, so here's how to find it.
    let pid: i32 = other.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
    assert!(refused.contains(&format!("(one without a name, that you can end with SELECT pg_terminate_backend({pid}))")), "{refused}");
    drop(other);
    raid(&runner, "table.bronze.orders", &["lost"]);

    // The world itself may look around all the time.
    thread::scope(|scope| {
        let work = scope.spawn(|| raid(&runner, "table.bronze.orders", &["lost", "twice"]));
        while !work.is_finished() {
            assert_eq!(runner.rows("table.silver.orders", 10).unwrap().rows.len(), 10);
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(work.join().unwrap().len(), 2);
    });
}

#[test]
fn the_gremlin_only_starts_when_it_can() {
    let yml = format!(
        "steps:
  - {{name: load, run: '{PSQL} -f load.sql', from: SQL Server}}
  - {{name: fill, run: '{PSQL} -f fill.sql'}}
  - {{name: marts, run: '{PSQL} -f marts.sql'}}
"
    );
    let files = [
        (
            "load.sql",
            "DROP TABLE IF EXISTS raw, lonely, ticks; CREATE TABLE raw AS SELECT 1 AS id, 'x' AS name; CREATE TABLE lonely AS SELECT 1 AS id;
             CREATE TABLE ticks (id int GENERATED ALWAYS AS IDENTITY); INSERT INTO ticks DEFAULT VALUES;",
        ),
        ("fill.sql", "DROP TABLE IF EXISTS countries; CREATE TABLE countries AS SELECT 'dk' AS code;"),
        ("marts.sql", "CREATE TABLE sales AS SELECT raw.*, code FROM raw, countries;"),
    ];
    let Some(lab) = lab(&yml, &files) else { return };
    let runner = lab.open();
    let says = |node: &str, attacks: &[&str], text: &str| {
        let refused = refused(&runner, node, attacks);
        assert!(refused.contains(text), "{refused}");
    };
    says("step.load", &[], "Run the factory first");
    run(&runner, all());
    says("table.public.nowhere", &[], "That machine isn't in the project");
    says("table.public.raw", &["empty:nothing"], "There is no attack called 'empty:nothing'");
    says("table.public.lonely", &[], "Nothing uses lonely");
    says("table.public.ticks", &[], "Postgres fills every column of ticks itself");
    says("table.public.sales", &[], "The gremlin only breaks raw data. sales is made from it.");
    says("table.public.countries", &[], "If the step fill brings countries in from another system, say so in gremlin.yml with \"from\".");
    says("origin.SQL Server", &[], "There's no table to break at SQL Server");
    assert!(runner.attacks("table.public.sales").is_err());
    let attacks: Vec<String> = runner.attacks("table.public.raw").unwrap().into_iter().map(|attack| attack.id).collect();
    assert_eq!(attacks.join(" "), "twice lost nothing empty:id gone:id wild:id empty:name gone:name strange:name");
    // It made its table without taking away the old one, so it only works the first time.
    says("table.public.raw", &["lost"], "Nothing after raw works when I run it again with the same data");
    says("table.public.raw", &["lost"], "The step marts stops with an error: ");
    assert_eq!(databases(&lab), [""]);

    lab.write("marts.sql", "DROP TABLE IF EXISTS sales; CREATE TABLE sales AS SELECT raw.*, code FROM raw, countries;");
    says("table.public.raw", &[], "The step marts has changed. Run the factory first");
    run(&runner, all());
    raid(&runner, "table.public.raw", &["lost"]);
    lab.write("marts.sql", "SELECT 1 / 0;");
    run(&runner, all());
    says("table.public.raw", &[], "The step marts didn't get to the end. Run the factory first");
}

#[test]
fn there_is_not_always_time_for_everything() {
    let Some(lab) = shop() else { return };
    let runner = ready(&lab);
    let raid = runner.clone().plan_attack(&request("table.bronze.customers", &[]), Some(Instant::now())).unwrap();
    assert!(!raid().unwrap().stopped);
    let (reports, notes) = runner.reports("table.bronze.customers");
    assert!(reports.is_empty());
    assert_eq!(notes, ["There was no time for 9 more attacks."]);
}

const ORDERS: &str = "DROP TABLE IF EXISTS raw.orders; CREATE SCHEMA IF NOT EXISTS raw;
    CREATE TABLE raw.orders AS SELECT i AS id, (ARRAY['new', 'paid', 'it''s: sent'])[i % 3 + 1] AS \"State\", (i * 1.5)::numeric AS price,
        date '2025-01-01' + i AS sold, now()::timestamp AS \"Loaded at\", CASE WHEN i % 4 > 0 THEN i END AS coupon FROM generate_series(1, 40) i;";

/// Every check that the gremlin comes up with has to pass on good data, and notice the attack.
#[test]
fn the_advice_really_works() {
    let yml = format!(
        "steps:
  - {{name: load, run: '{PSQL} -f load.sql', from: SQL Server}}
  - {{name: marts, run: '{PSQL} -f marts.sql'}}
"
    );
    let files = [("load.sql", ORDERS), ("marts.sql", "DROP TABLE IF EXISTS copy; CREATE TABLE copy AS SELECT * FROM raw.orders;")];
    let Some(lab) = lab(&yml, &files) else { return };
    let runner = ready(&lab);
    let reports = raid(&runner, "table.raw.orders", &[]);
    let advice = |attack: &str| runner.details("table.raw.orders", attack).unwrap().advice.unwrap();
    let mut tried = BTreeMap::new();
    for report in &reports {
        assert!(format!("{:?}", report.verdict.outcome) == "Missed", "{report:?}");
        tried.insert(report.attack.id.clone(), advice(&report.attack.id));
    }
    let coded: Vec<&str> = tried.iter().filter(|(_, advice)| advice.code.is_some()).map(|(id, _)| id.as_str()).collect();
    let wanted = "ahead:Loaded at ahead:sold empty:Loaded at empty:State empty:id empty:price empty:sold nothing strange:State twice wild:coupon wild:id wild:price";
    assert_eq!(coded.join(" "), wanted);
    assert!(tried["empty:coupon"].text.contains("already empty in some rows"), "{:?}", tried["empty:coupon"]);
    assert!(tried["gone:price"].text.contains("Name price in the first step"), "{:?}", tried["gone:price"]);
    assert_eq!(tried["twice"].code.as_deref(), Some("checks:\n  raw.orders:\n    id:\n      - unique\n"));
    assert_eq!(tried["wild:price"].listing.as_deref(), Some("checks:\n  checks/raw_orders_price_too_big.sql: raw.orders\n"));

    // All of them at once. What's about the same column goes together.
    let (mut columns, mut own) = (BTreeMap::<String, String>::new(), String::new());
    for advice in coded.iter().map(|id| &tried[*id]) {
        let (file, code) = (advice.file.as_ref().unwrap(), advice.code.as_ref().unwrap());
        if let Some(listing) = &advice.listing {
            lab.write(file, code);
            own += listing.strip_prefix("checks:\n").unwrap();
        } else {
            assert_eq!(file, "gremlin.yml");
            let (column, check) = code.strip_prefix("checks:\n  raw.orders:\n").unwrap().split_once(":\n").unwrap();
            columns.entry(column.into()).or_default().push_str(check);
        }
    }
    let columns: String = columns.iter().map(|(column, checks)| format!("{column}:\n{checks}")).collect();
    let original = fs::read_to_string(lab.dir.path().join("gremlin.yml")).unwrap();
    lab.write("gremlin.yml", &format!("{original}checks:\n  raw.orders:\n{columns}{own}"));
    run(&runner, all());
    let node = runner.project().node("table.raw.orders").unwrap().clone();
    let passed = state(&runner, &node.id).checks.values().filter(|check| check.status == CheckStatus::Passed).count();
    assert_eq!((passed, node.checks.len()), (coded.len(), coded.len()));

    let reports = raid(&runner, "table.raw.orders", &coded);
    for id in coded {
        let (report, advice) = (after(&reports, id), &tried[id]);
        assert_eq!(format!("{:?}", report.verdict.outcome), "Caught", "{id}: {report:?}");
        let noticed =
            report.verdict.alarms.iter().filter_map(|alarm| node.checks.iter().find(|check| Some(&check.id) == alarm.check.as_ref()));
        let mut noticed = noticed.map(|check| format!("{:?} {}", check.column, check.name));
        let wanted = match &advice.listing {
            Some(_) => format!("None {}", advice.file.as_ref().unwrap().strip_prefix("checks/").unwrap().strip_suffix(".sql").unwrap()),
            None => {
                let check = advice.code.as_ref().unwrap().rsplit("- ").next().unwrap().trim();
                format!("{:?} {}", report.attack.column.as_ref().or(Some(&"id".to_string())), check.split(':').next().unwrap())
            }
        };
        assert!(noticed.any(|name| name == wanted), "{id}: {wanted} isn't in {report:?}");
    }
}

/// One table with everything that could trip up a program that writes SQL about a table that it doesn't know.
#[test]
fn odd_names_and_types_survive_an_attack() {
    let yml = format!(
        "steps:
  - {{name: tables, run: '{PSQL} -f tables.sql', once: true}}
  - {{name: load, run: '{PSQL} -f load.sql', from: SQL Server}}
  - {{name: marts, run: '{PSQL} -f marts.sql'}}
"
    );
    let files = [
        (
            "tables.sql",
            r#"CREATE SCHEMA "Raw. Data";
            CREATE TYPE mood AS ENUM ('ok', 'sad');
            CREATE DOMAIN short AS varchar(10);
            CREATE DOMAIN mail AS text CHECK (VALUE LIKE '%@shop.io');
            CREATE TYPE pair AS (a int, b text);
            CREATE TABLE "Raw. Data"."Order ""Lines""" (
                "Id" bigint, "select" text, "it's" varchar(12), tags text[], info jsonb, doc json, "when" timestamptz, until timestamp(0),
                day date, clock time, mood mood, flag boolean, key uuid, bytes bytea, ratio double precision, small real, tiny smallint,
                price numeric(8, 2), free numeric, doubled bigint GENERATED ALWAYS AS (tiny * 2) STORED, short short, money money,
                span interval, network inet, box box, bits bit(4), fixed char(9), "naïve ☃" text, gremlin_row int, gremlin_tie int, c0 int,
                pair pair, period int4range, mail mail, empty text, "tab	and
line" text);"#,
        ),
        (
            "load.sql",
            r#"TRUNCATE "Raw. Data"."Order ""Lines""";
            INSERT INTO "Raw. Data"."Order ""Lines""" ("Id", "select", "it's", tags, info, doc, "when", until, day, clock, mood, flag, key, bytes,
                ratio, small, tiny, price, free, short, money, span, network, box, bits, fixed, "naïve ☃", gremlin_row, gremlin_tie, c0, pair,
                period, mail, "tab	and
line")
            SELECT i, E'a\tb\\c\n' || i, 'it''s ' || i, ARRAY['x', NULL, 'y,' || i], jsonb_build_object('n', i), '{"b": 1,  "a": 2}', now(), now(),
                CASE WHEN i = 1 THEN 'infinity' ELSE date '2025-02-28' + i END, '12:00', 'ok', i % 2 = 0, md5(i::text)::uuid, '\x00ff',
                CASE i WHEN 1 THEN 'NaN' WHEN 2 THEN '-Infinity' WHEN 3 THEN 1e300 WHEN 4 THEN 1e-300 ELSE i / 3.0 END, i / 3.0, i, i, i,
                'short', i, make_interval(days => i), '10.0.0.1', '((0,0),(1,1))', '1010', 'fix', '\N', i, i, i, ROW(i, 'x,)')::pair, int4range(i, i + 5),
                'a@shop.io', '' FROM generate_series(1, 120) i;"#,
        ),
        ("marts.sql", r#"DROP TABLE IF EXISTS copy; CREATE TABLE copy AS SELECT * FROM "Raw. Data"."Order ""Lines""";"#),
    ];
    let Some(lab) = lab(&yml, &files) else { return };
    let runner = ready(&lab);
    let project = runner.project();
    let raw = project.nodes.iter().find(|node| node.breakable).unwrap();
    assert_eq!(raw.name, "Raw. Data.Order \"Lines\"");
    let known: Vec<String> = runner.attacks(&raw.id).unwrap().into_iter().map(|attack| attack.id).collect();
    assert!(!known.iter().any(|id| id.ends_with(":doubled")), "Nobody delivers that one");
    // Not everything, because that takes a minute.
    let chosen = |id: &&str| match id.split_once(':') {
        None => true,
        Some(("empty", column)) => {
            !["Id", "it's", "when", "day", "ratio", "small", "price", "free", "short", "fixed", "gremlin_row", "c0"].contains(&column)
        }
        Some(("gone", column)) => ["tiny", "info", "naïve ☃"].contains(&column),
        Some((_, column)) => column != "c0",
    };
    let reports = raid(&runner, &raw.id, &known.iter().map(String::as_str).filter(chosen).collect::<Vec<_>>());
    let copy = "table.public.copy";
    for report in &reports {
        let (id, fate) = (&report.attack.id, report.verdict.nodes.get(copy));
        if id == "empty:empty" || id == "strange:empty" {
            assert_eq!((report.broken, format!("{:?}", report.verdict.outcome).as_str()), (0, "Harmless"), "{id}");
            continue;
        }
        if id == "gone:tiny" {
            // Another column is worked out from this one.
            assert!(report.verdict.alarms[0].message.as_ref().unwrap().contains("column doubled"), "{report:?}");
            continue;
        }
        assert_eq!(format!("{:?}", report.verdict.outcome), "Missed", "{id}: {report:?}");
        assert!(report.broken > 0 && report.total == 120, "{id}: {report:?}");
        if let Some(column) = &report.attack.column {
            let mut columns = fate.unwrap().columns.clone();
            // Postgres works this one out from the other.
            columns.retain(|name| column != "tiny" || name != "doubled");
            assert_eq!(columns, std::slice::from_ref(column), "{id}");
        }
        let details = runner.details(&raw.id, id).unwrap();
        assert!(details.advice.is_some(), "{id}");
        assert!(!details.changes.is_empty() || report.attack.column.is_none() || id.starts_with("gone:"), "{id}");
        assert!(details.sample.is_some_and(|sample| !sample.rows.is_empty()) || id == "nothing" || id.starts_with("gone:"), "{id}");
    }
    let broken = |id: &str| after(&reports, id).broken;
    // One in fifty, and only where the new value fits: a smallint holds 100 times 327.
    assert_eq!([broken("empty:tags"), broken("wild:tiny"), broken("lost"), broken("nothing")], [3, 3, 12, 120]);
    let strange = runner.details(&raw.id, "strange:short").unwrap().sample.unwrap();
    assert_eq!(strange.rows[0][..2], [Some("short".to_string()), Some("gremlin sh".into())]);
}

#[test]
fn partitions_and_numbers_are_postgres_own_business() {
    let yml = format!(
        "steps:
  - {{name: tables, run: '{PSQL} -f tables.sql', once: true}}
  - {{name: load, run: '{PSQL} -f load.sql', from: SQL Server}}
  - {{name: marts, run: '{PSQL} -f marts.sql'}}
"
    );
    let files = [
        (
            "tables.sql",
            "CREATE TABLE events (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, body text);
             CREATE TABLE sales (sold date NOT NULL, amount int) PARTITION BY RANGE (sold);
             CREATE TABLE sales_1 PARTITION OF sales FOR VALUES FROM ('2025-01-01') TO ('2025-07-01');
             CREATE TABLE sales_2 PARTITION OF sales FOR VALUES FROM ('2025-07-01') TO ('2026-01-01');
             CREATE TABLE countries (code text, name text); INSERT INTO countries VALUES ('dk', 'Denmark'), ('no', 'Norway');
             CREATE VIEW named AS SELECT name FROM countries;",
        ),
        (
            "load.sql",
            "TRUNCATE events; INSERT INTO events (body) SELECT 'b' || i FROM generate_series(1, 60) i;
             TRUNCATE sales; INSERT INTO sales SELECT date '2025-01-01' + i * 5, i FROM generate_series(1, 60) i;",
        ),
        (
            "marts.sql",
            "BEGIN; DROP TABLE IF EXISTS words, months; CREATE TABLE words AS SELECT body FROM events;
             CREATE TABLE months AS SELECT date_trunc('month', sold) AS month, sum(amount) AS amount FROM sales GROUP BY 1; COMMIT;",
        ),
    ];
    let Some(lab) = lab(&yml, &files) else { return };
    let runner = ready(&lab);
    let project = runner.project();
    let mut raw: Vec<&str> = project.nodes.iter().filter(|n| n.breakable).map(|n| n.name.as_str()).collect();
    raw.sort();
    assert_eq!(raw, ["countries", "events", "sales"]);
    // The numbers don't arrive, so they can't be missing either. And a row that arrives twice gets a new one.
    same(
        verdicts(&project, &raid(&runner, "table.public.events", &[])),
        &[
            ("twice", "Missed: > words"),
            ("lost", "Missed: > words"),
            ("nothing", "Missed: > words"),
            ("empty:body", "Missed: > words"),
            ("strange:body", "Missed: > words"),
        ],
    );
    same(
        verdicts(&project, &raid(&runner, "table.public.sales", &[])),
        &[
            ("twice", "Missed: > months"),
            ("lost", "Missed: > months"),
            ("nothing", "Missed: > months"),
            ("empty:sold", "Caught: Postgres on sales"),
            ("gone:sold", "Caught: Postgres on sales"),
            // There's no partition for the year 2035.
            ("ahead:sold", "Caught: Postgres on sales"),
            ("empty:amount", "Missed: > months"),
            ("gone:amount", "Caught: step marts"),
            ("wild:amount", "Missed: > months"),
        ],
    );
    // No step runs after this one. The view just shows what's there.
    same(
        verdicts(&project, &raid(&runner, "table.public.countries", &["lost", "gone:name", "gone:code", "empty:name"])),
        &[
            ("lost", "Missed: > named"),
            ("gone:name", "Caught: Postgres on countries"),
            ("gone:code", "Harmless:"),
            ("empty:name", "Missed: > named"),
        ],
    );
}

/// What was wrong before the gremlin came can't notice anything. And what a step prints isn't always for everyone.
#[test]
fn a_raid_only_counts_what_is_new_and_keeps_secrets() {
    let Some(lab) = neat() else { return };
    lab.change(
        "gremlin.yml",
        "    customer: {relationships: silver.customers.id}",
        "    customer: [{relationships: {to: silver.customers, field: id, severity: warn}}]\n    amount: [{not_null: {severity: warn}}]",
    );
    lab.change("load.sql", "SELECT i, i % 10 + 1,", "SELECT i, i % 10 + 2,");
    lab.change(
        "gremlin.yml",
        "-f marts.sql",
        "-f marts.sql -f more.sql || {{ echo cannot reach $TARGET_DB; exit 1; }}".replace("{{", "{").replace("}}", "}").as_str(),
    );
    lab.write("more.sql", "SELECT 1 / count(*) FROM bronze.orders;");
    let runner = ready(&lab);
    let reports = raid(&runner, "table.bronze.orders", &["wild:customer", "empty:amount", "nothing"]);
    same(
        verdicts(&runner.project(), &reports),
        &[
            // It already found customers that don't exist, so finding more of them is no news.
            ("wild:customer", "Missed: > marts.sales"),
            // This one only warns, so it doesn't keep anything out.
            ("empty:amount", "TooLate: not_null on silver.orders > marts.sales"),
            ("nothing", "TooLate: step marts > marts.sales"),
        ],
    );
    let notes = runner.reports("table.bronze.orders").1.join(" ");
    assert!(notes.contains("Already failing on the good data") && notes.contains("relationships on silver.orders"), "{notes}");
    let message = after(&reports, "nothing").verdict.alarms[0].message.clone().unwrap();
    let password = postgres::Config::from_str(&lab.server).unwrap().get_password().map(|word| String::from_utf8(word.to_vec()).unwrap());
    assert!(message.contains("division by zero") && message.contains("cannot reach "), "{message}");
    assert!(password.is_none_or(|password| !message.contains(&format!(":{password}@"))), "{message}");
}

/// What the README of the example promises.
#[test]
fn the_example_has_something_to_find() {
    let Some(lab) = lab::cafe() else { return };
    let runner = ready(&lab);
    let reports = raid(&runner, "table.bronze.products", &["wild:pricecents", "strange:category", "gone:title"]);
    same(
        verdicts(&runner.project(), &reports),
        &[
            ("wild:pricecents", "Missed: > marts.best_customers marts.sales_per_day"),
            ("strange:category", "TooLate: accepted_values on silver.products > marts.sales_per_day"),
            // This step does everything in one transaction.
            ("gone:title", "Caught: step silver"),
        ],
    );
    let advice = runner.details("table.bronze.products", "wild:pricecents").unwrap().advice.unwrap();
    assert_eq!(advice.file.as_deref(), Some("checks/bronze_products_pricecents_too_big.sql"));
    assert_eq!(databases(&lab), [""]);
}

fn gremlin(lab: &Lab, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_gremlin"));
    command.args(args).arg(lab.dir.path());
    command
}

fn says(lab: &Lab, args: &[&str]) -> (i32, String) {
    let output = gremlin(lab, args).output().unwrap();
    (output.status.code().unwrap(), String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr))
}

#[test]
fn the_command_says_what_got_through() {
    let Some(lab) = neat() else { return };
    let (code, text) = says(&lab, &["attack"]);
    assert!(code == 2 && text.contains("Gremlin only knows which tables those are after \"gremlin run\""), "{code} {text}");
    assert_eq!(says(&lab, &["run"]).0, 0);
    let (code, text) = says(&lab, &["attack", "--select", "bronze.orders"]);
    assert_eq!(code, 1, "{text}");
    for line in [
        "What they do outside it is real.",
        "bronze.orders\n",
        "! Some rows arrive twice                    noticed by unique on silver.orders, but already in marts.sales\n",
        "✗ One in ten rows never arrives             nothing noticed, and it's in marts.sales\n",
        "✓ The column amount is gone                 noticed by the step silver, which stopped with an error\n",
        "- id is sometimes 100 times too big         it got no further than silver.orders\n",
        "5 caught, 2 noticed too late, 4 missed, 1 harmless.",
    ] {
        assert!(text.contains(line), "{line}: {text}");
    }
    assert!(!text.contains("bronze.customers"), "{text}");
    let (code, text) = says(&lab, &["attack", "--minutes", "0"]);
    assert!(
        code == 1 && text.contains("There was no time for 2 more raw tables.") && text.contains("this says nothing about your checks"),
        "{code} {text}"
    );
    let (code, text) = says(&lab, &["attack", "--select", "silver.orders"]);
    assert!(code == 1 && text.contains("The gremlin only breaks raw data. silver.orders is made from it."), "{code} {text}");
    assert_eq!(databases(&lab), [""]);
}

#[test]
fn the_command_cleans_up_when_someone_stops_it() {
    let Some(lab) = slow() else { return };
    assert_eq!(says(&lab, &["run"]).0, 0);
    let attack = gremlin(&lab, &["attack", "--select", "bronze.orders"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    until_it_sleeps(&lab, "_trial");
    assert!(Command::new("kill").args(["-INT", &attack.id().to_string()]).status().unwrap().success());
    let output = attack.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
    assert!(output.status.code() == Some(130) && text.contains("Stopped."), "{text}");
    // What it had found out by then is still worth something.
    assert!(text.contains("✗ One in ten rows never arrives"), "{text}");
    assert_eq!(databases(&lab), [""]);
}
