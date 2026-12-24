//! What the gremlin says when it can't be sure, and when it would be wrong to say that all is well. As in steps.rs, these
//! tests do nothing without GREMLIN_TEST_DB.
#![cfg(unix)]

mod lab;

use std::{
    cell::RefCell,
    fs,
    process::{Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use gremlin::{
    attack::State,
    floor::{Factory, RunRequest, Stopped},
    postgres::Address,
    runner::Runner,
};
use lab::{Lab, PSQL, after, all, databases, lab, neat, raid, ready, refused, request, run, same, shop, state, verdicts, web};

/// A pipeline of SQL files: the name of every step, what else gremlin.yml says about it, and the SQL.
fn files(steps: &[(&str, &str, &str)], rest: &str) -> Option<Lab> {
    let list = steps.iter().map(|(name, more, _)| format!("  - {{name: {name}, run: '{PSQL} -f {name}.sql'{more}}}\n"));
    let list: String = list.collect();
    let texts: Vec<(String, &str)> = steps.iter().map(|(name, _, sql)| (format!("{name}.sql"), *sql)).collect();
    let texts: Vec<(&str, &str)> = texts.iter().map(|(name, sql)| (name.as_str(), *sql)).collect();
    lab(&format!("steps:\n{list}{rest}"), &texts)
}

fn says(lab: &Lab, args: &[&str]) -> (i32, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_gremlin")).args(args).arg(lab.dir.path()).output().unwrap();
    (output.status.code().unwrap(), String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr))
}

fn unclear(runner: &Arc<Runner>, node: &str) -> Vec<(String, String)> {
    runner.unclear(node).into_iter().map(|unclear| (unclear.attack.id, unclear.why)).collect()
}

const TABLES: &str = "CREATE SCHEMA bronze; CREATE SCHEMA silver; CREATE SCHEMA marts;
    CREATE TABLE bronze.orders (id int, amount int); CREATE TABLE bronze.shops (id int);
    CREATE TABLE silver.orders (id int, amount int); CREATE TABLE silver.shops (id int); CREATE TABLE marts.sales (total int);";
const LOAD: &str = "TRUNCATE bronze.orders, bronze.shops; INSERT INTO bronze.shops SELECT generate_series(1, 10);
    INSERT INTO bronze.orders SELECT i, i FROM generate_series(1, 100) i;";
const SILVER: &str = "TRUNCATE silver.orders, silver.shops; INSERT INTO silver.orders SELECT id, amount FROM bronze.orders;
    INSERT INTO silver.shops SELECT * FROM bronze.shops;";
const MARTS: &str = "TRUNCATE marts.sales; INSERT INTO marts.sales SELECT sum(amount) FROM silver.orders;";
const ONCE: &str = ", once: true";
const FROM: &str = ", from: SQL Server";

/// The gremlin never runs a load again. If that also makes the rest, nothing would ever seem to break.
#[test]
fn a_load_that_does_everything_hides_what_would_break() {
    let everything = format!("{LOAD} {SILVER} {MARTS}");
    let Some(lab) = files(&[("tables", ONCE, TABLES), ("everything", FROM, &everything)], "") else { return };
    let runner = ready(&lab);
    let refused = refused(&runner, "table.bronze.orders", &["lost"]);
    let wanted = "The step everything makes silver.orders, but it also brings data in";
    assert!(
        refused.contains("Nothing that runs after bronze.orders came in does anything with it") && refused.contains(wanted),
        "{refused}"
    );
    drop(runner);
    let (code, text) = says(&lab, &["attack"]);
    assert!(code == 1 && text.contains(wanted) && !text.contains("harmless"), "{code} {text}");
}

/// A trial doesn't run whatever brings data in, but all of that has its turn before a check further on can stop anything.
#[test]
fn what_stops_everything_comes_too_late_for_the_load() {
    let tables = format!("{TABLES} CREATE TABLE bronze.total (n int); CREATE VIEW marts.total AS SELECT * FROM bronze.total;");
    let load = format!("{LOAD} TRUNCATE bronze.total; INSERT INTO bronze.total SELECT sum(amount) FROM bronze.orders;");
    let weather = "CREATE TABLE silver.weather AS SELECT id FROM bronze.orders;";
    // This one does run, but it only gets to see good data.
    let plan = "CREATE TABLE IF NOT EXISTS marts.plan (n int); TRUNCATE marts.plan; INSERT INTO marts.plan SELECT id FROM silver.weather;";
    let forecast = "CREATE TABLE marts.forecast AS SELECT id FROM silver.orders;";
    let more = ", from: Weather";
    let checks = "checks:\n  silver.orders:\n    id: not_null\n";
    let steps = [
        ("tables", ONCE, &*tables),
        ("load", FROM, &load),
        ("weather", more, weather),
        ("plan", "", plan),
        ("silver", "", SILVER),
        ("forecast", more, forecast),
    ];
    let Some(lab) = files(&steps, checks) else { return };
    let runner = ready(&lab);
    let reports = raid(&runner, "table.bronze.orders", &["lost", "empty:id"]);
    // Nobody can see what's made from that, so this is as far as it goes.
    same(verdicts(&runner.project(), &reports), &[("lost", "Missed: > silver.orders")]);
    // marts.total shows what the load itself makes. Nobody can be in time for that, so it doesn't count.
    let why = "not_null on silver.orders noticed this, but it can also get to marts.plan, where nobody can tell what it did. \
               The notes say why.";
    assert_eq!(unclear(&runner, "table.bronze.orders"), [("empty:id".to_string(), why.to_string())]);

    // The forecast has to wait for that check, and the first orders are only made in a new database.
    let tables = TABLES.replace("bronze.orders (id int, amount int)", "bronze.orders (id int, amount int NOT NULL)");
    let first = ("first", ONCE, "CREATE TABLE marts.first AS SELECT id FROM bronze.orders;");
    let steps = [("tables", ONCE, &*tables), ("load", FROM, LOAD), first, steps[4], steps[5]];
    let Some(lab) = files(&steps, checks) else { return };
    let runner = ready(&lab);
    let reports = raid(&runner, "table.bronze.orders", &["empty:id", "empty:amount"]);
    let wanted = [("empty:id", "Caught: not_null on silver.orders"), ("empty:amount", "Caught: Postgres on bronze.orders")];
    same(verdicts(&runner.project(), &reports), &wanted);
    for report in &reports {
        let state = |id: &str| report.verdict.nodes[id].state;
        assert_eq!([state("table.marts.first"), state("table.marts.forecast")], [State::Held, State::Held], "{}", report.attack.id);
    }
}

/// A load can also make tables from what it brings in. The trial never runs it, so what it shows of those can be too good.
#[test]
fn what_a_load_makes_itself_is_never_a_reason_to_relax() {
    let tables = format!(
        "{TABLES} CREATE TABLE bronze.counted (n int); CREATE TABLE marts.both (total int, n int); CREATE TABLE marts.report (n int);
        CREATE TABLE marts.first AS SELECT id FROM bronze.orders;"
    );
    let notes = RefCell::new(String::new());
    let raid = |rest: &str, steps: &[(&str, &str, &str)], attack: &str| {
        let load = format!("{LOAD} {rest}");
        let all: Vec<_> = [("tables", ONCE, &*tables), ("load", FROM, &*load)].into_iter().chain(steps.iter().copied()).collect();
        let lab = files(&all, "checks:\n  silver.orders:\n    id: not_null\n")?;
        let runner = ready(&lab);
        let reports = raid(&runner, "table.bronze.orders", &[attack]);
        *notes.borrow_mut() = runner.reports("table.bronze.orders").1.join(" ");
        Some((verdicts(&runner.project(), &reports).into_values().collect::<String>(), unclear(&runner, "table.bronze.orders")))
    };
    let doubt = |why: &str, attack: &str| (String::new(), vec![(attack.to_string(), format!("{why} The notes say why."))]);

    // A later step works on the same table. It only counts the rows, but the load adds them up.
    let sum = "DELETE FROM marts.both; INSERT INTO marts.both (total) SELECT sum(amount) FROM bronze.orders;";
    let count = ("count", "", "UPDATE marts.both SET n = (SELECT count(*) FROM bronze.orders);");
    let Some(found) = raid(sum, &[count], "empty:amount") else { return };
    assert_eq!(found, doubt("This can get to marts.both, where nobody can tell what it did.", "empty:amount"));

    // With less data, the load would count less as well. Then nobody would notice.
    let counted = "TRUNCATE bronze.counted; INSERT INTO bronze.counted SELECT count(*) FROM bronze.orders;";
    let compare = "TRUNCATE marts.report, marts.sales; INSERT INTO marts.report
        SELECT 1 / (CASE WHEN n = (SELECT count(*) FROM bronze.orders) THEN 1 ELSE 0 END) FROM bronze.counted;
        INSERT INTO marts.sales SELECT count(*) FROM bronze.orders;";
    let found = raid(counted, &[("report", "", compare)], "lost").unwrap();
    let why = "The step report noticed this, but bronze.counted would be different in real life.";
    assert_eq!(found, doubt(why, "lost"));

    // Nobody can keep the load from what it does itself, or from what a view shows of that.
    let mixed = "CREATE OR REPLACE VIEW marts.mixed AS SELECT s.total, c.n FROM marts.sales s, bronze.counted c;";
    let steps = [("silver", "", SILVER), ("marts", "", MARTS), ("mixed", "", mixed)];
    let found = raid(counted, &steps, "empty:id").unwrap();
    assert_eq!(found, ("Caught: not_null on silver.orders".to_string(), vec![]));
    let wanted =
        "bronze.counted is filled before anything can notice the broken data, and I can't tell what it does there. The step load makes";
    assert!(notes.borrow().contains(wanted), "{notes:?}");
    // But this step works with it before anyone looks at the orders.
    let steps = [("send", "", "SELECT * FROM bronze.counted;"), ("silver", "", SILVER), ("marts", "", MARTS)];
    let found = raid(counted, &steps, "empty:id").unwrap();
    let why = "not_null on silver.orders noticed this, but it can also get to send, where nobody can tell what it did.";
    assert_eq!(found, doubt(why, "empty:id"));

    // What a view shows of the raw table itself is no secret, whoever made it.
    let ids = "TRUNCATE silver.orders; INSERT INTO silver.orders SELECT id, 1 FROM bronze.orders;";
    for (shows, wanted) in [("id", "Harmless:"), ("amount", "Missed: > marts.all")] {
        let view = format!("CREATE OR REPLACE VIEW marts.all AS SELECT {shows} FROM bronze.orders;");
        let found = raid(&view, &[("silver", "", ids)], "empty:amount").unwrap();
        assert_eq!(found, (wanted.to_string(), vec![]));
    }

    // What's only made in a new database stays the way it is.
    let found = raid("", &[("silver", "", ids)], "empty:amount").unwrap();
    assert_eq!((found, &*notes.borrow()), (("Harmless:".to_string(), vec![]), &String::new()));
}

/// Many pipelines keep the old rows before they make new ones. Then it takes one more run before broken data gets there.
#[test]
fn what_comes_a_run_later_is_not_harmless() {
    let tables = format!("{TABLES} CREATE TABLE silver.history (id int, amount int); CREATE TABLE bronze.archive (id int, amount int);");
    let keep = "INSERT INTO silver.history SELECT id, amount FROM silver.orders WHERE id <= 5;";
    let silver = "TRUNCATE silver.orders; INSERT INTO silver.orders SELECT id, amount FROM bronze.orders;";
    let marts = "TRUNCATE marts.sales; INSERT INTO marts.sales SELECT id FROM silver.orders;";
    let own = format!("{keep} {silver}");
    let archive = format!("INSERT INTO bronze.archive SELECT * FROM bronze.orders WHERE id <= 5; {LOAD}");
    let nothing = "SELECT 1;";
    let with = |[load, early, silver, marts]: [&str; 4]| {
        let steps = [("tables", ONCE, &*tables), ("load", FROM, load), ("early", "", early), ("silver", "", silver), ("marts", "", marts)];
        files(&steps, "checks:\n  silver.orders:\n    id: not_null\n")
    };
    // The load, a step that has its turn early, silver and the marts. Then who works with the old rows of what, to make this.
    let lines = [
        ([LOAD, keep, silver, marts], "early", "silver.orders", "silver.history"),
        // This one makes no table.
        ([LOAD, "SELECT * FROM silver.orders;", silver, marts], "early", "silver.orders", "early"),
        ([LOAD, nothing, &own, marts], "silver", "silver.orders", "silver.history"),
        ([&archive, nothing, silver, marts], "load", "bronze.orders", "bronze.archive"),
    ];
    let attacks = ["lost", "empty:amount", "empty:id"];
    let (lost, caught) = (("lost", "Missed: > marts.sales"), ("empty:id", "Caught: not_null on silver.orders"));
    for (line, step, input, name) in lines {
        let Some(lab) = with(line) else { return };
        let runner = ready(&lab);
        // The first time, there were no old rows yet.
        run(&runner, RunRequest { load: true, ..all() });
        let reports = raid(&runner, "table.bronze.orders", &attacks);
        same(verdicts(&runner.project(), &reports), &[lost, caught]);
        let why = format!("This can get to {name}, where nobody can tell what it did. The notes say why.");
        assert_eq!(unclear(&runner, "table.bronze.orders"), [("empty:amount".to_string(), why)], "{step}");
        let notes = runner.reports("table.bronze.orders").1;
        let wanted = format!("The step {step} works with {input} before the new data is in there. That only gets to {name} in the next");
        assert!(notes.iter().any(|note| note.contains(&wanted)), "{notes:?}");
    }

    // When the new rows also depend on the old ones, one of the belts would make a circle. Nobody knows what comes of that in the
    // next run, so the line ends at the last table that's clear.
    let circle = silver.replace("bronze.orders;", "bronze.orders WHERE coalesce(id, 0) NOT IN (SELECT -id FROM silver.history);");
    let own = format!("{keep} {circle}");
    for line in [[LOAD, keep, &circle, marts], [LOAD, nothing, &own, marts]] {
        let lab = with(line).unwrap();
        let runner = ready(&lab);
        run(&runner, all());
        let web = web(&runner.project());
        let wanted = ["silver.history < ", "silver.orders < bronze.orders silver.history"];
        assert!(wanted.iter().all(|line| web.iter().any(|belt| belt == line)), "{web:?}");
        let reports = raid(&runner, "table.bronze.orders", &attacks);
        same(verdicts(&runner.project(), &reports), &[lost, caught, ("empty:amount", "Missed: > silver.orders")]);
    }

    // These rows aren't old, although this step also changes the table after that.
    let marts = "INSERT INTO silver.history SELECT id FROM silver.orders; UPDATE silver.orders SET amount = amount + 1;";
    let lab = with([LOAD, nothing, silver, marts]).unwrap();
    let runner = ready(&lab);
    let reports = raid(&runner, "table.bronze.orders", &attacks);
    let late = ("empty:id", "TooLate: not_null on silver.orders > silver.history");
    let wanted = [("lost", "Missed: > silver.history"), late, ("empty:amount", "Harmless:")];
    same(verdicts(&runner.project(), &reports), &wanted);

    // A step can also look up how far it got the last time. As long as that's still right, nothing comes later.
    let tables = format!("{TABLES} CREATE SCHEMA meta; CREATE TABLE meta.newest AS SELECT 0 AS id;");
    let silver = "DELETE FROM silver.orders WHERE id > (SELECT id FROM meta.newest) - 50; INSERT INTO silver.orders
        SELECT id, 1 FROM bronze.orders WHERE id > (SELECT id FROM meta.newest) - 50;";
    let newest = "UPDATE meta.newest SET id = (SELECT max(id) FROM silver.orders);";
    let steps = [("tables", ONCE, &*tables), ("load", FROM, LOAD), ("silver", "", silver), ("newest", "", newest), ("marts", "", MARTS)];
    let lab = files(&steps, "").unwrap();
    let runner = ready(&lab);
    run(&runner, all());
    let reports = raid(&runner, "table.bronze.orders", &["lost", "empty:amount", "wild:id"]);
    let wanted = [("lost", "Missed: > marts.sales"), ("empty:amount", "Harmless:"), ("wild:id", "Missed: > marts.sales meta.newest")];
    same(verdicts(&runner.project(), &reports), &wanted);
}

/// A pipeline that ends with a log of what's in marts.all.
fn logs(marts: &str, log: &str) -> Option<Lab> {
    let tables = format!(
        "{TABLES} CREATE SCHEMA meta; CREATE TABLE meta.log (what text, n int);
         CREATE TABLE meta.queries AS SELECT 'SELECT ''marts.all'', id FROM marts.all' AS query;"
    );
    let steps = [("tables", ONCE, &*tables), ("load", FROM, LOAD), ("silver", "", SILVER), ("marts", "", marts), ("log", "", log)];
    files(&steps, "checks:\n  silver.orders:\n    id: not_null\n")
}

/// Many pipelines write down how many rows everything has. People still look at the tables themselves.
#[test]
fn a_log_is_not_what_people_look_at() {
    let marts = "CREATE OR REPLACE VIEW marts.all AS SELECT * FROM silver.orders;";
    let attacks = ["lost", "empty:id", "empty:amount"];
    let found = |runner: &Arc<Runner>| verdicts(&runner.project(), &raid(runner, "table.bronze.orders", &attacks));
    let count = "TRUNCATE meta.log; INSERT INTO meta.log SELECT 'marts.all', count(*) FROM marts.all;";
    let view = "CREATE OR REPLACE VIEW meta.counts AS SELECT count(*) AS n FROM marts.all;";
    for (name, log) in [("meta.log", count), ("meta.counts", view)] {
        let Some(lab) = logs(marts, log) else { return };
        let runner = ready(&lab);
        assert!(web(&runner.project()).contains(&format!("{name} < marts.all")), "It does depend on that");
        let lost = format!("Missed: > marts.all {name}");
        let late = "TooLate: not_null on silver.orders > marts.all";
        same(found(&runner), &[("lost", &lost), ("empty:id", late), ("empty:amount", "Missed: > marts.all")]);
    }

    // When a step puts more than that in there, nobody can say that it's a log. Then it's enough to say how far everything got.
    let more = format!("{marts} TRUNCATE meta.log; INSERT INTO meta.log SELECT 'sum', sum(id) FROM marts.all;");
    let lab = logs(&more, &count.replace("TRUNCATE meta.log;", "")).unwrap();
    let runner = ready(&lab);
    let caught = "Caught: not_null on silver.orders";
    same(found(&runner), &[("lost", "Missed: > meta.log"), ("empty:id", caught), ("empty:amount", "Harmless:")]);
    drop(runner);
    let (_, text) = says(&lab, &["attack", "--select", "bronze.orders"]);
    let line = |attack: &str| text.lines().find(|line| line.contains(attack)).unwrap_or(&text).to_string();
    let told = ["id is sometimes empty", "amount is sometimes empty"].map(line);
    let wanted = ["noticed by not_null on silver.orders, but it did get to marts.all", "it got no further than marts.all"];
    assert!(told[0].ends_with(wanted[0]) && told[1].ends_with(wanted[1]), "{told:?}");
}

/// People can look at what a load works with as well, also when that's only through a view with a log.
#[test]
fn what_a_load_works_with_can_be_worth_an_attack() {
    let tables = format!("{TABLES} CREATE TABLE marts.log (n int);");
    let load = "TRUNCATE bronze.orders, bronze.shops; INSERT INTO bronze.shops SELECT generate_series(1, 10);
        INSERT INTO bronze.orders SELECT id, id FROM bronze.shops;";
    let silver = "TRUNCATE silver.orders; INSERT INTO silver.orders SELECT * FROM bronze.orders;";
    let view = "CREATE OR REPLACE VIEW marts.shops AS SELECT * FROM bronze.shops;
        TRUNCATE marts.log; INSERT INTO marts.log SELECT count(*) FROM marts.shops;";
    let steps = [("tables", ONCE, &*tables), ("load", FROM, load), ("silver", "", silver), ("view", "", view)];
    let Some(lab) = files(&steps, "") else { return };
    drop(ready(&lab));
    let (_, text) = says(&lab, &["attack"]);
    assert!(text.contains("\nbronze.shops\n") && text.contains("nothing noticed, and it's in marts.shops"), "{text}");
}

/// Code can count something, and get the rest from a place where nobody can see it.
#[test]
fn who_hides_a_query_does_more_than_count() {
    let marts = "CREATE TABLE IF NOT EXISTS marts.all (LIKE silver.orders); TRUNCATE marts.all;
        INSERT INTO marts.all SELECT * FROM silver.orders;";
    let log = "TRUNCATE meta.log;
        DO $$ DECLARE n int; BEGIN
            EXECUTE 'SELECT count(*) FROM ' || 'marts.all' INTO n;
            EXECUTE 'INSERT INTO meta.log ' || (SELECT query FROM meta.queries);
        END $$;";
    let Some(lab) = logs(marts, log) else { return };
    let runner = ready(&lab);
    assert!(web(&runner.project()).contains(&"meta.log < marts.all meta.queries".to_string()));
    let reports = raid(&runner, "table.bronze.orders", &["lost", "empty:amount"]);
    same(verdicts(&runner.project(), &reports), &[("lost", "Missed: > meta.log"), ("empty:amount", "Harmless:")]);
}

/// It can also get there in time from one table, and too early from another.
#[test]
fn half_in_time_is_not_in_time() {
    let tables = format!("{TABLES} CREATE TABLE silver.history (id int, amount int);");
    let early =
        "TRUNCATE silver.history; INSERT INTO silver.history SELECT id, s.amount FROM bronze.orders b JOIN silver.orders s USING (id);";
    let rates =
        "CREATE TABLE IF NOT EXISTS bronze.rates (id int); TRUNCATE bronze.rates; INSERT INTO bronze.rates SELECT id FROM silver.orders;";
    let steps = [
        ("tables", ONCE, &*tables),
        ("load", FROM, LOAD),
        ("rates", ", from: Bank", rates),
        ("early", "", early),
        ("silver", "", "TRUNCATE silver.orders; INSERT INTO silver.orders SELECT id, amount FROM bronze.orders;"),
        ("marts", "", "TRUNCATE marts.sales; INSERT INTO marts.sales SELECT id FROM silver.orders;"),
    ];
    let Some(lab) = files(&steps, "checks:\n  silver.orders:\n    amount: {not_null: {severity: warn}}\n") else { return };
    let runner = ready(&lab);
    run(&runner, all());
    let reports = raid(&runner, "table.bronze.orders", &["empty:amount", "wild:amount"]);
    // Whoever gets a warning has until the next run.
    same(verdicts(&runner.project(), &reports), &[("empty:amount", "Caught: not_null on silver.orders")]);
    let why = "This can get to silver.history, bronze.rates, where nobody can tell what it did. The notes say why.";
    assert_eq!(unclear(&runner, "table.bronze.orders"), [("wild:amount".to_string(), why.to_string())]);
    let notes = runner.reports("table.bronze.orders").1.join(" ");
    let wanted = "Not all broken data gets to silver.history here, so I can't tell what it does there. The step early works with silver.orders before";
    assert!(notes.contains(wanted), "{notes}");
}

/// When the raw data itself is only there once, so is everything else that comes with it.
#[test]
fn a_new_database_gets_everything_that_only_comes_once() {
    let tables = "CREATE SCHEMA bronze; CREATE SCHEMA marts; CREATE TABLE bronze.shops AS SELECT generate_series(1, 100) AS id;
        CREATE TABLE marts.first AS SELECT id FROM bronze.shops; CREATE TABLE marts.count (n int);";
    let count = "TRUNCATE marts.count; INSERT INTO marts.count SELECT count(*) FROM bronze.shops;";
    let Some(lab) = files(&[("tables", ONCE, tables), ("count", "", count)], "") else { return };
    let runner = ready(&lab);
    let reports = raid(&runner, "table.bronze.shops", &["lost", "empty:id"]);
    same(verdicts(&runner.project(), &reports), &[("lost", "Missed: > marts.count")]);
    let why = "This can get to marts.first, where nobody can tell what it did. The notes say why.";
    assert_eq!(unclear(&runner, "table.bronze.shops"), [("empty:id".to_string(), why.to_string())]);
}

/// Many loads look up what they already have, and only fetch the rest. That makes no table out of another.
#[test]
fn a_load_that_looks_up_what_it_has_makes_nothing_of_it() {
    let load = format!("SELECT max(id) FROM bronze.orders; SELECT max(id) FROM bronze.shops; {LOAD}");
    let marts = "TRUNCATE marts.sales; INSERT INTO marts.sales SELECT o.id FROM silver.orders o, silver.shops;";
    let steps = [("tables", ONCE, TABLES), ("load", FROM, &*load), ("silver", "", SILVER), ("marts", "", marts)];
    let Some(lab) = files(&steps, "") else { return };
    let runner = ready(&lab);
    let web = web(&runner.project());
    for wanted in ["bronze.orders < SQL Server", "bronze.shops < SQL Server"] {
        assert!(web.iter().any(|line| line == wanted), "{web:?}");
    }
    let reports = raid(&runner, "table.bronze.orders", &["lost", "empty:amount"]);
    let wanted = [("lost", "Missed: > marts.sales"), ("empty:amount", "Harmless:")];
    same(verdicts(&runner.project(), &reports), &wanted);
    assert_eq!(runner.reports("table.bronze.orders").1, Vec::<String>::new());
}

/// It can also look at what the last run left in silver, or at tables that are kept up to date for that. And it can have rows
/// wait in a table that looks like another one.
#[test]
fn a_load_can_look_up_how_far_it_got() {
    let tables = "CREATE SCHEMA meta; CREATE SCHEMA bronze; CREATE SCHEMA silver; CREATE TABLE meta.wanted AS SELECT 2 AS times;
        CREATE TABLE meta.next (id int); CREATE TABLE meta.newest AS SELECT 0 AS id; CREATE TABLE meta.runs (at timestamptz, waited int);
        CREATE TABLE bronze.orders (id int, amount int);
        CREATE TABLE silver.orders (id int, amount int); CREATE VIEW silver.last AS SELECT max(id) AS id FROM silver.orders;";
    let next = "TRUNCATE meta.next; INSERT INTO meta.next SELECT coalesce(id, 0) + 1 FROM silver.last;";
    let load = "SELECT max(id) AS known FROM silver.orders \\gset
        SELECT id AS newest FROM meta.newest \\gset
        SELECT max(at) AS before FROM meta.runs \\gset
        SELECT id AS next FROM meta.next \\gset
        SELECT times FROM meta.wanted \\gset
        CREATE TABLE IF NOT EXISTS bronze.waiting (LIKE bronze.orders);
        TRUNCATE bronze.waiting; INSERT INTO bronze.waiting SELECT i, i * :times FROM generate_series(:next, :next + 9) i;
        CREATE OR REPLACE VIEW bronze.fresh AS SELECT * FROM bronze.waiting; INSERT INTO bronze.orders SELECT * FROM bronze.fresh;";
    let silver = "INSERT INTO silver.orders SELECT id, amount FROM bronze.orders
        WHERE id > (SELECT coalesce(max(id), 0) FROM silver.orders);";
    let newest = "UPDATE meta.newest SET id = (SELECT max(id) FROM silver.orders); 
        INSERT INTO meta.runs SELECT now(), count(*) FROM bronze.waiting;";
    let steps = [("tables", ONCE, tables), ("next", "", next), ("load", FROM, load), ("silver", "", silver), ("newest", "", newest)];
    let Some(lab) = files(&steps, "") else { return };
    let runner = ready(&lab);
    let wanted = [
        "SQL Server < ",
        "bronze.fresh < bronze.waiting",
        "bronze.orders < SQL Server bronze.fresh",
        "bronze.waiting < SQL Server meta.next meta.wanted",
        "meta.newest < silver.orders",
        // This looks at silver.last, but that would make a circle.
        "meta.next < ",
        "meta.runs < bronze.waiting",
        "meta.wanted < ",
        "silver.last < silver.orders",
        "silver.orders < bronze.orders",
    ];
    for request in [all(), RunRequest { load: true, ..all() }] {
        run(&runner, request);
        let mut web = web(&runner.project());
        web.sort();
        assert_eq!(web, wanted);
    }
    // Only the load itself works with the other two.
    drop(runner);
    let (_, text) = says(&lab, &["attack"]);
    let left = "Left out, because nothing uses it once the data is in: meta.wanted, bronze.waiting.";
    assert!(text.contains(left) && text.contains("\nbronze.orders\n") && !text.contains("can't tell"), "{text}");
    // Silver only takes what's new, and the gremlin only has rows that came in before.
    assert!(text.contains("When nothing came in, everything after bronze.orders stayed the same."), "{text}");
}

/// What comes between two loads of the same table runs in every ordinary run too.
#[test]
fn everything_after_the_first_load_runs_again() {
    let steps = [
        ("tables", ONCE, TABLES),
        ("load", FROM, LOAD),
        ("silver", "", SILVER),
        ("corrections", ", from: Office", "INSERT INTO bronze.orders VALUES (101, 5);"),
        ("marts", "", MARTS),
        (
            "forecast",
            ", from: Weather",
            "CREATE TABLE marts.forecast AS SELECT s.id, o.amount FROM silver.shops s JOIN silver.orders o USING (id);",
        ),
    ];
    let Some(lab) = files(&steps, "checks:\n  silver.orders:\n    id: not_null\n") else { return };
    let runner = ready(&lab);
    let reports = raid(&runner, "table.bronze.orders", &["lost", "nothing", "empty:id", "wild:id"]);
    let missed = "Missed: > marts.sales";
    let wanted = [("lost", missed), ("nothing", missed), ("empty:id", "Caught: not_null on silver.orders")];
    same(verdicts(&runner.project(), &reports), &wanted);
    assert!(!reports[0].verdict.nodes.contains_key("table.marts.forecast"), "{:?}", reports[0]);
    // When a check stops everything, the forecast has to wait as well.
    assert_eq!(after(&reports, "empty:id").verdict.nodes["table.marts.forecast"].state, State::Held);
    let why = "This can get to marts.forecast, where nobody can tell what it did. The notes say why.";
    assert_eq!(unclear(&runner, "table.bronze.orders"), [("wild:id".to_string(), why.to_string())]);
    let notes = runner.reports("table.bronze.orders").1.join(" ");
    let wanted =
        "Broken data doesn't get to marts.forecast here, so I can't tell what it does there. The step forecast makes marts.forecast, but";
    assert!(notes.contains(wanted), "{notes}");
    // Nothing else uses this one, so this is as far as anyone can see.
    let reports = raid(&runner, "table.bronze.shops", &["lost"]);
    same(verdicts(&runner.project(), &reports), &[("lost", "Missed: > silver.shops")]);
}

#[test]
fn a_table_that_a_later_step_empties_has_nothing_left_to_break() {
    let silver = format!("{SILVER} DELETE FROM bronze.orders WHERE id > 50; DELETE FROM bronze.shops;");
    let Some(lab) = files(&[("tables", ONCE, TABLES), ("load", FROM, LOAD), ("silver", "", &silver), ("marts", "", MARTS)], "") else {
        return;
    };
    let runner = ready(&lab);
    let refused = refused(&runner, "table.bronze.shops", &[]);
    let wanted = "bronze.shops is empty after every run, because the step silver also changes it";
    assert!(refused.contains(wanted) && refused.contains("let the step load take care of that"), "{refused}");
    let reports = raid(&runner, "table.bronze.orders", &["nothing"]);
    assert_eq!(after(&reports, "nothing").total, 50);
    let notes = runner.reports("table.bronze.orders").1.join(" ");
    assert!(notes.contains("The step silver also changes bronze.orders, so I break what that left there"), "{notes}");
}

/// A shop with a step that fails the times that these numbers say. The first one is the run before the raid.
fn unlucky(times: &str) -> Option<Lab> {
    let lab = neat()?;
    lab.write(
        "luck.sh",
        &format!("echo x >> runs.txt; case $(wc -l < runs.txt | tr -d ' ') in {times}) echo connection reset; exit 1;; esac"),
    );
    lab.change("gremlin.yml", &format!("{PSQL} -f silver.sql"), &format!("sh luck.sh; {PSQL} -f silver.sql"));
    Some(lab)
}

/// Otherwise everything after that step would count as something that never works, and so every attack as harmless.
#[test]
fn bad_luck_with_good_data_is_not_the_end() {
    for time in ["2", "3"] {
        let Some(lab) = unlucky(time) else { return };
        let runner = ready(&lab);
        let reports = raid(&runner, "table.bronze.orders", &["lost", "gone:amount"]);
        same(verdicts(&runner.project(), &reports), &[("lost", "Missed: > marts.sales")]);
        // It can have been bad luck again.
        let why = "The step silver stopped this one, but it also goes wrong now and then with good data.";
        assert_eq!(unclear(&runner, "table.bronze.orders"), [("gone:amount".to_string(), why.to_string())]);
        let notes = runner.reports("table.bronze.orders").1.join(" ");
        assert!(
            notes.contains("Something went wrong once, also without me. The step silver stops with an error: connection reset"),
            "{notes}"
        );
    }
    let Some(lab) = unlucky("3|4") else { return };
    let refused = refused(&ready(&lab), "table.bronze.orders", &["lost"]);
    assert!(refused.contains("Something goes wrong now and then, also without me") && refused.contains("connection reset"), "{refused}");
    assert_eq!(databases(&lab), [""]);
}

/// Without ON_ERROR_STOP, psql goes on after an error and says that all went well. Then the good rows are still there.
#[test]
fn an_error_that_nobody_hears_about_is_not_harmless() {
    let Some(lab) = neat() else { return };
    lab.change("gremlin.yml", &format!("{PSQL} -f silver.sql"), "psql -qX \"$TARGET_DB\" -f silver.sql");
    let runner = ready(&lab);
    let reports = raid(&runner, "table.bronze.orders", &["lost", "gone:amount", "wild:id"]);
    // This one really changes nothing.
    same(verdicts(&runner.project(), &reports), &[("lost", "Missed: > marts.sales"), ("wild:id", "Harmless:")]);
    let found = unclear(&runner, "table.bronze.orders");
    assert!(found.len() == 1 && found[0].0 == "gone:amount", "{found:?}");
    assert!(found[0].1.contains("The step silver ended as if all was well, but Postgres took back something that it did"), "{found:?}");
    let trials = &runner.snapshot()["trials"]["table.bronze.orders"];
    assert_eq!((trials["reports"].as_array().unwrap().len(), trials["unclear"][0]["id"].as_str()), (2, Some("gone:amount")));

    // This one never even asks Postgres.
    let there = "SELECT count(*) FROM information_schema.columns WHERE table_schema = 'bronze' AND table_name = 'orders' AND column_name = 'amount'";
    let script = format!("if [ \"$(psql -qXAt \"$TARGET_DB\" -c \"{there}\")\" = 1 ]; then {PSQL} -f silver.sql; else echo no amount; fi");
    lab.write("silver.sh", &script);
    lab.change("gremlin.yml", "psql -qX \"$TARGET_DB\" -f silver.sql", "sh silver.sh");
    run(&runner, all());
    assert_eq!(raid(&runner, "table.bronze.orders", &["gone:amount"]).len(), 2);
    let found = unclear(&runner, "table.bronze.orders");
    assert!(found.len() == 1 && found[0].1.contains("it left silver.customers, silver.orders alone"), "{found:?}");
    drop(runner);
    let (code, text) = says(&lab, &["attack", "--select", "bronze.orders"]);
    let line = "? The column amount is gone                 not clear. The step silver ended as if all was well";
    assert!(code == 1 && text.contains(line) && text.contains(", 1 not clear."), "{code} {text}");
}

/// When nothing arrives, a step that only touches what's new has nothing to do. That's no mistake.
#[test]
fn a_step_that_only_touches_what_arrives_may_do_nothing() {
    let tables = format!("{TABLES} ALTER TABLE silver.orders ADD UNIQUE (id);");
    let silver = "INSERT INTO silver.orders SELECT * FROM bronze.orders ON CONFLICT (id) DO UPDATE SET amount = excluded.amount;";
    let Some(lab) = files(&[("tables", ONCE, &tables), ("load", FROM, LOAD), ("silver", "", silver)], "") else { return };
    let runner = ready(&lab);
    let reports = raid(&runner, "table.bronze.orders", &["nothing", "lost", "wild:amount"]);
    let wanted = [("nothing", "Harmless:"), ("lost", "Harmless:"), ("wild:amount", "Missed: > silver.orders")];
    same(verdicts(&runner.project(), &reports), &wanted);
    assert!(unclear(&runner, "table.bronze.orders").is_empty());
}

/// A raid without a scratch says nothing about the checks.
#[test]
fn when_nothing_ever_changes_that_is_no_compliment() {
    let marts = "TRUNCATE marts.sales; INSERT INTO marts.sales SELECT least(count(*), 0) FROM bronze.orders;";
    let Some(lab) = files(&[("tables", ONCE, TABLES), ("load", FROM, LOAD), ("marts", "", marts)], "") else { return };
    let runner = ready(&lab);
    raid(&runner, "table.bronze.orders", &["lost"]);
    assert!(!runner.is_quiet("table.bronze.orders"));
    let reports = raid(&runner, "table.bronze.orders", &[]);
    assert!(reports.iter().all(|report| format!("{:?}", report.verdict.outcome) == "Harmless"), "{reports:?}");
    let notes = runner.reports("table.bronze.orders").1.join(" ");
    assert!(runner.is_quiet("table.bronze.orders") && notes.contains("Whatever I did, nothing after bronze.orders changed"), "{notes}");
    assert!(!notes.contains("When nothing came in"), "That says less: {notes}");
    // A raid that finds out nothing doesn't say so again.
    let late = runner.clone().plan_attack(&request("table.bronze.orders", &[]), Some(Instant::now())).unwrap();
    late().unwrap();
    assert!(!runner.is_quiet("table.bronze.orders"));
    // What the old version did says nothing about this one.
    lab.change("marts.sql", ", 0)", ", 1)");
    run(&runner, all());
    raid(&runner, "table.bronze.orders", &["lost"]);
    assert!(!runner.is_quiet("table.bronze.orders"));
    drop(runner);
    lab.change("marts.sql", ", 1)", ", 0)");
    let (code, text) = says(&lab, &["run"]);
    assert_eq!(code, 0, "{text}");
    let (code, text) = says(&lab, &["attack"]);
    assert!(
        code == 1 && text.contains("Nothing I did to bronze.orders changed anything, so that says nothing about your checks."),
        "{code} {text}"
    );

    // When it does get into silver, that's not nothing.
    let marts = "TRUNCATE marts.sales; INSERT INTO marts.sales SELECT id FROM silver.orders WHERE id < 0;";
    let silver = "TRUNCATE silver.orders; INSERT INTO silver.orders SELECT * FROM bronze.orders;";
    let steps = [("tables", ONCE, TABLES), ("load", FROM, LOAD), ("silver", "", silver), ("marts", "", marts)];
    let lab = files(&steps, "").unwrap();
    let runner = ready(&lab);
    let reports = raid(&runner, "table.bronze.orders", &[]);
    assert!(reports.iter().all(|report| report.verdict.far == ["table.silver.orders"]), "{reports:?}");
    assert_eq!((runner.is_quiet("table.bronze.orders"), runner.reports("table.bronze.orders").1), (false, vec![]));

    // Without any rows there, nobody kept the old ones.
    let problems = silver.replace("bronze.orders;", "bronze.orders WHERE amount IS NULL;");
    let steps = [("tables", ONCE, TABLES), ("load", FROM, LOAD), ("silver", "", &problems)];
    let lab = files(&steps, "").unwrap();
    let runner = ready(&lab);
    let reports = raid(&runner, "table.bronze.orders", &["nothing", "empty:amount"]);
    let wanted = [("nothing", "Harmless:"), ("empty:amount", "Missed: > silver.orders")];
    same(verdicts(&runner.project(), &reports), &wanted);
    assert_eq!(runner.reports("table.bronze.orders").1, Vec::<String>::new());
}

/// The number of rows that a table gets, different in every copy of the database.
const SOME: &str = "CASE WHEN current_database() LIKE '%\\_control' THEN 40 WHEN current_database() LIKE '%\\_trial' THEN 50 ELSE 60 END";

/// A table with another number of rows every time can still be exactly what it was, but only when nobody wrote in it.
#[test]
fn a_step_that_stops_halfway_leaves_something_behind() {
    let fill = format!("TRUNCATE silver.orders; INSERT INTO silver.orders SELECT id, amount FROM bronze.orders WHERE id <= {SOME};");
    let check = "SELECT 1 / count(*) FROM bronze.orders;";
    for (silver, wanted) in [(format!("{fill} {check}"), None), (format!("BEGIN; {fill} {check} COMMIT;"), Some((State::Held, Some(60))))] {
        let Some(lab) = files(&[("tables", ONCE, TABLES), ("load", FROM, LOAD), ("silver", "", &silver), ("marts", "", MARTS)], "") else {
            return;
        };
        let runner = ready(&lab);
        assert_eq!(state(&runner, "table.silver.orders").rows, Some(60));
        let reports = raid(&runner, "table.bronze.orders", &["nothing"]);
        same(verdicts(&runner.project(), &reports), &[("nothing", "Caught: step silver")]);
        let fate = reports[0].verdict.nodes.get("table.silver.orders");
        assert_eq!(fate.map(|fate| (fate.state, fate.rows)), wanted, "{silver}");
    }
}

/// What nobody can judge isn't harmless, and it doesn't hide what's before it either.
#[test]
fn the_line_ends_where_nobody_can_tell_any_more() {
    let marts = format!("TRUNCATE marts.sales; INSERT INTO marts.sales SELECT amount FROM silver.orders WHERE id <= {SOME};");
    let steps = [("tables", ONCE, TABLES), ("load", FROM, LOAD), ("silver", "", SILVER), ("marts", "", marts.as_str())];
    let Some(lab) = files(&steps, "") else { return };
    let runner = ready(&lab);
    let reports = raid(&runner, "table.bronze.orders", &["lost"]);
    same(verdicts(&runner.project(), &reports), &[("lost", "Missed: > silver.orders")]);

    // There's nothing in between here.
    let direct = marts.replace("silver.orders", "bronze.orders");
    let Some(lab) = files(&[("tables", ONCE, TABLES), ("load", FROM, LOAD), ("marts", "", &direct)], "") else { return };
    let runner = ready(&lab);
    assert!(raid(&runner, "table.bronze.orders", &["lost", "wild:amount"]).is_empty());
    let found = unclear(&runner, "table.bronze.orders");
    let wanted = "This can get to marts.sales, where nobody can tell what it did. The notes say why.";
    assert!(found.len() == 2 && found.iter().all(|(_, why)| why == wanted), "{found:?}");
    let notes = runner.reports("table.bronze.orders").1.join(" ");
    assert!(notes.contains("marts.sales has another number of rows after every run"), "{notes}");
    drop(runner);
    let (code, text) = says(&lab, &["attack", "--select", "bronze.orders"]);
    assert!(code == 1 && text.contains("0 missed") && text.contains(" not clear."), "{code} {text}");
}

/// Here a check stops everything after the first time, unless nothing arrives. Then marts gets its turn.
#[test]
fn a_step_that_never_ran_with_good_data_does_not_run_with_broken_data() {
    let silver = "INSERT INTO silver.orders SELECT id, amount FROM bronze.orders;";
    let steps = [("tables", ONCE, TABLES), ("load", FROM, LOAD), ("silver", "", silver), ("marts", "", MARTS)];
    // It makes no difference that something else only warns.
    for warning in ["", "  checks/any.sql: {table: bronze.orders, severity: warn}\n"] {
        let Some(lab) = files(&steps, &format!("checks:\n  silver.orders:\n    id: unique\n{warning}")) else { return };
        lab.write("checks/any.sql", "SELECT 'nothing came in' WHERE NOT EXISTS (SELECT FROM bronze.orders)");
        lab.change("gremlin.yml", &format!("{PSQL} -f marts.sql"), &format!("echo x >> runs.txt; {PSQL} -f marts.sql"));
        let runner = ready(&lab);
        assert!(raid(&runner, "table.bronze.orders", &["nothing"]).is_empty());
        let why = "The step marts never gets to the end with good data, so I didn't try it with this. Nobody knows what it would do.";
        assert_eq!(unclear(&runner, "table.bronze.orders"), [("nothing".to_string(), why.to_string())]);
        assert_eq!(fs::read_to_string(lab.dir.path().join("runs.txt")).unwrap(), "x\n");
    }
}

/// Someone noticed it, but only after a step had done something with the broken data that nobody can see.
#[test]
fn noticing_it_can_be_too_late_for_a_step_without_a_table() {
    let marts = "BEGIN; TRUNCATE marts.sales; INSERT INTO marts.sales SELECT id FROM silver.orders;
        INSERT INTO marts.sales SELECT 1 / count(*) FROM silver.orders; COMMIT;";
    let export = "SELECT * FROM silver.orders;";
    let steps = [("tables", ONCE, TABLES), ("load", FROM, LOAD), ("silver", "", SILVER), ("export", "", export), ("marts", "", marts)];
    let Some(lab) = files(&steps, "checks:\n  silver.orders:\n    id: not_null\n") else { return };
    let runner = ready(&lab);
    // The check stops everything before the export.
    let reports = raid(&runner, "table.bronze.orders", &["nothing", "empty:amount", "empty:id"]);
    same(verdicts(&runner.project(), &reports), &[("empty:id", "Caught: not_null on silver.orders")]);
    let mut found = unclear(&runner, "table.bronze.orders");
    found.sort();
    let there = "get to export, where nobody can tell what it did. The notes say why.";
    let wanted = [
        ("empty:amount".to_string(), format!("This can {there}")),
        ("nothing".to_string(), format!("The step marts noticed this, but it can also {there}")),
    ];
    assert_eq!(found, wanted);
}

/// It says that all is well while it isn't. That's worth knowing, also when it's clear how far the broken data got.
#[test]
fn an_error_that_nobody_hears_about_is_always_worth_a_note() {
    let Some(lab) = neat() else { return };
    lab.change("gremlin.yml", &format!("{PSQL} -f silver.sql"), "psql -qX \"$TARGET_DB\" -f silver.sql");
    let marts = fs::read_to_string(lab.dir.path().join("marts.sql")).unwrap();
    lab.write("marts.sql", &format!("{marts} CREATE OR REPLACE VIEW marts.amounts AS SELECT amount FROM bronze.orders;"));
    let runner = ready(&lab);
    // Not a number, so silver keeps its old rows and marts.sales doesn't change.
    let reports = raid(&runner, "table.bronze.orders", &["strange:amount"]);
    same(verdicts(&runner.project(), &reports), &[("strange:amount", "Missed: > marts.amounts")]);
    let notes = runner.reports("table.bronze.orders").1.join(" ");
    assert!(notes.contains("The step silver ended as if all was well, but Postgres took back something that it did"), "{notes}");
}

/// Postgres can only object to the rows when it gets to see them.
#[test]
fn a_connection_that_breaks_is_nobodys_merit() {
    let tables = format!(
        "{TABLES} CREATE FUNCTION tell() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
            IF (SELECT count(*) FROM bronze.orders) < 100 THEN
                RAISE EXCEPTION 'the other side is gone' USING ERRCODE = 'connection_failure';
            END IF;
            RETURN NULL;
         END $$;
         CREATE TRIGGER tell AFTER INSERT ON bronze.orders FOR EACH STATEMENT EXECUTE FUNCTION tell();"
    );
    let steps = [("tables", ONCE, tables.as_str()), ("load", FROM, LOAD), ("silver", "", SILVER), ("marts", "", MARTS)];
    let Some(lab) = files(&steps, "") else { return };
    let runner = ready(&lab);
    let refused = refused(&runner, "table.bronze.orders", &["lost"]);
    assert!(refused.contains("Can't fill bronze.orders again") && refused.contains("the other side is gone"), "{refused}");
    assert!(runner.reports("table.bronze.orders").0.is_empty());
}

/// When a step stops halfway, nobody looks any more at what it did until then.
#[test]
fn checks_that_never_got_their_turn_say_so() {
    for neatly in [false, true] {
        let Some(lab) = (if neatly { neat() } else { shop() }) else { return };
        let runner = ready(&lab);
        let reports = raid(&runner, "table.bronze.orders", &["gone:amount", "lost"]);
        let waiting = |attack: &str| {
            let waiting = &after(&reports, attack).verdict.waiting;
            waiting.iter().map(|(node, _)| node.as_str()).collect::<Vec<_>>()
        };
        // Everything in silver.orders was thrown away, before the step found out that there's nothing to put there. The
        // view in marts shows that right away.
        let wanted = ["table.marts.sales", "table.silver.orders", "table.silver.orders", "table.silver.orders"];
        assert_eq!((waiting("gone:amount"), waiting("lost")), (if neatly { &[][..] } else { &wanted }.to_vec(), Vec::new()));
    }
}

/// Whether the numbers in a column arrive with the rows makes all the difference when rows arrive twice.
#[test]
fn postgres_only_gives_out_what_does_not_arrive() {
    let tables = "CREATE SCHEMA raw; CREATE SEQUENCE raw.numbers;
        CREATE TABLE raw.named (id uuid PRIMARY KEY DEFAULT gen_random_uuid(), amount int);
        CREATE TABLE raw.brought (id serial PRIMARY KEY, amount int);
        CREATE TABLE raw.counted (amount int, id int PRIMARY KEY DEFAULT nextval('raw.numbers'));
        CREATE TABLE raw.stamped (amount int, at timestamptz DEFAULT now());";
    let load = "TRUNCATE raw.named, raw.brought, raw.counted, raw.stamped;
        INSERT INTO raw.named (amount) SELECT generate_series(1, 100);
        INSERT INTO raw.brought SELECT i, i FROM generate_series(1, 100) i; SELECT setval('raw.brought_id_seq', 100);
        INSERT INTO raw.counted SELECT generate_series(1, 100);
        INSERT INTO raw.stamped SELECT generate_series(1, 100);";
    let marts = ["named", "brought", "counted", "stamped"]
        .map(|name| format!("CREATE OR REPLACE VIEW {name} AS SELECT sum(amount) AS n FROM raw.{name};"));
    let Some(lab) = files(&[("tables", ONCE, tables), ("load", FROM, load), ("marts", "", &marts.concat())], "") else { return };
    let runner = ready(&lab);
    let columns = |table: &str| {
        let attacks = runner.attacks(&format!("table.raw.{table}")).unwrap();
        attacks.into_iter().filter(|attack| attack.id.starts_with("empty:")).map(|attack| attack.id).collect::<Vec<_>>().join(" ")
    };
    assert_eq!(
        ["named", "brought", "counted", "stamped"].map(columns),
        ["empty:amount", "empty:id empty:amount", "empty:amount", "empty:amount empty:at"]
    );
    for (table, verdict) in [
        ("named", "Missed: > named"),
        ("brought", "Caught: Postgres on raw.brought"),
        ("counted", "Missed: > counted"),
        ("stamped", "Missed: > stamped"),
    ] {
        let node = format!("table.raw.{table}");
        same(verdicts(&runner.project(), &raid(&runner, &node, &["twice"])), &[("twice", verdict)]);
        let notes = runner.reports(&node).1.join(" ");
        assert_eq!(notes.contains("Postgres can fill raw.stamped.at by itself"), table == "stamped", "{notes}");
    }
}

/// Postgres only stands in the way when it also does that with the real load.
#[test]
fn a_rule_that_the_load_gets_around_stops_nobody() {
    let tables = "CREATE SCHEMA raw; CREATE TABLE raw.shops (id int PRIMARY KEY); CREATE TABLE facts (shop int REFERENCES raw.shops);";
    let fill = "INSERT INTO raw.shops SELECT generate_series(1, 100);";
    let loads = [
        format!("TRUNCATE raw.shops CASCADE; {fill}"),
        // The first time, there's nothing in it yet that it could take out.
        format!("DELETE FROM facts; DELETE FROM raw.shops; {fill}"),
        format!("SET session_replication_role = replica; DELETE FROM raw.shops; {fill}"),
    ];
    for load in &loads {
        let marts = "TRUNCATE facts; INSERT INTO facts SELECT id FROM raw.shops;";
        let Some(lab) = files(&[("tables", ONCE, tables), ("load", FROM, load), ("marts", "", marts)], "") else { return };
        let runner = ready(&lab);
        let reports = raid(&runner, "table.raw.shops", &["lost", "nothing"]);
        same(verdicts(&runner.project(), &reports), &[("lost", "Missed: > facts"), ("nothing", "Missed: > facts")]);
    }
    // This one also brings in what points at it, and then Postgres does stand in the way.
    let load = format!("TRUNCATE raw.shops CASCADE; {fill} INSERT INTO facts SELECT generate_series(1, 100);");
    let marts = "CREATE OR REPLACE VIEW sales AS SELECT count(*) AS n FROM facts JOIN raw.shops ON id = shop;";
    let Some(lab) = files(&[("tables", ONCE, tables), ("load", FROM, &load), ("marts", "", marts)], "") else { return };
    let runner = ready(&lab);
    same(verdicts(&runner.project(), &raid(&runner, "table.raw.shops", &["lost"])), &[("lost", "Caught: Postgres on raw.shops")]);
}

/// Postgres finishes a copy by itself, also when Gremlin is gone by then.
#[test]
fn a_copy_that_was_never_finished_is_still_ours() {
    let Some(mut lab) = neat() else { return };
    let runner = ready(&lab);
    let base = lab.database().unwrap();
    lab.admin().batch_execute(&format!("CREATE DATABASE \"{base}_good\" ALLOW_CONNECTIONS false CONNECTION LIMIT 1747474747")).unwrap();
    assert_eq!(raid(&runner, "table.bronze.orders", &["lost"]).len(), 1);
    assert_eq!(databases(&lab), [""]);
    // The next Gremlin cleans up as well.
    drop(runner);
    lab.admin().batch_execute(&format!("CREATE DATABASE \"{base}_control\" ALLOW_CONNECTIONS false CONNECTION LIMIT 1747474747")).unwrap();
    let runner = lab.open();
    assert_eq!(databases(&lab), [""]);
    // This one isn't ours.
    lab.extra.push(format!("{base}_trial"));
    lab.admin().batch_execute(&format!("CREATE DATABASE \"{base}_trial\"")).unwrap();
    let refused = refused(&runner, "table.bronze.orders", &["lost"]);
    assert!(refused.contains("Gremlin didn't make it"), "{refused}");
    assert_eq!(databases(&lab), ["", "_trial"]);
}

/// That's all that docs/custom-code.md asks for.
#[test]
fn a_login_that_can_only_make_databases_is_enough() {
    let Some(mut lab) = neat() else { return };
    let role = format!("gremlin_lab_{}", std::process::id());
    let mut boss = lab.admin();
    boss.batch_execute(&format!("DROP ROLE IF EXISTS {role}; CREATE ROLE {role} LOGIN CREATEDB PASSWORD 'lab'")).unwrap();
    let rest = lab.server.split_once('@').unwrap().1.to_string();
    lab.server = format!("postgresql://{role}:lab@{rest}");
    lab.write(".env", &format!("BUILD_DB={}\n", lab.server));
    lab.change("load.sql", "generate_series(1, 100)", "generate_series(1, 20000)");
    let runner = ready(&lab);
    let reports = raid(&runner, "table.bronze.orders", &[]);
    assert_eq!((reports.len(), databases(&lab)), (12, vec![String::new()]));
    drop((runner, lab));
    boss.batch_execute(&format!("DROP ROLE {role}")).unwrap();
}

/// A step can make several tables, and one of them can be one that nobody can ever read.
#[test]
fn a_step_that_stops_is_heard_whatever_it_makes() {
    let view = "VIEW silver.ahead AS SELECT 1 / (count(*) - 100) AS n FROM bronze.orders;";
    let (tables, silver) = (format!("{TABLES} CREATE {view}"), format!("BEGIN; CREATE OR REPLACE {view} {SILVER} COMMIT;"));
    let steps = [("tables", ONCE, tables.as_str()), ("load", FROM, LOAD), ("silver", "", silver.as_str()), ("marts", "", MARTS)];
    let Some(lab) = files(&steps, "") else { return };
    let runner = lab.open();
    run(&runner, all());
    let reports = raid(&runner, "table.bronze.orders", &["gone:amount"]);
    same(verdicts(&runner.project(), &reports), &[("gone:amount", "Caught: step silver")]);
    assert_eq!(reports[0].verdict.alarms[0].node, "table.silver.ahead");
}

/// The clock in a view goes on, but nobody made that table again.
#[test]
fn a_table_that_only_grows_stays_what_it_was() {
    let tables = format!(
        "{TABLES} CREATE TABLE marts.log (at timestamptz, total int);
         CREATE VIEW marts.latest AS SELECT total, at, now() AS seen FROM marts.log;"
    );
    let silver = format!("BEGIN; {SILVER} COMMIT;");
    let log = "INSERT INTO marts.log SELECT now(), sum(amount) FROM silver.orders;";
    let Some(lab) = files(&[("tables", ONCE, &tables), ("load", FROM, LOAD), ("silver", "", &silver), ("log", "", log)], "") else {
        return;
    };
    let runner = ready(&lab);
    let reports = raid(&runner, "table.bronze.orders", &["gone:amount", "lost"]);
    same(verdicts(&runner.project(), &reports), &[("gone:amount", "Caught: step silver"), ("lost", "Missed: > marts.latest")]);
}

/// Until there's something new about an attack, the old answer is the best one there is.
#[test]
fn what_an_earlier_raid_found_stays() {
    let Some(lab) = neat() else { return };
    let runner = ready(&lab);
    let node = "table.bronze.orders";
    raid(&runner, node, &["lost", "nothing"]);
    let late = runner.clone().plan_attack(&request(node, &["lost"]), Some(Instant::now())).unwrap();
    assert!(!late().unwrap().stopped);
    same(verdicts(&runner.project(), &runner.reports(node).0), &[("lost", "Missed: > marts.sales"), ("nothing", "Missed: > marts.sales")]);
    // Someone who's closing up isn't told that something went wrong.
    runner.close();
    let error = runner.clone().plan_attack(&request(node, &["lost"]), None).err().unwrap();
    assert!(error.is::<Stopped>() && error.to_string() == "Gremlin is closing", "{error:?}");
}

/// Saving a file takes a moment, and an editor can leave it half done.
#[test]
fn half_a_gremlin_yml_is_no_reason_to_stop() {
    let Some(lab) = neat() else { return };
    // In the first run of the raid. Before that one comes the run itself.
    lab.write("edit.sh", "echo x >> runs.txt; if [ $(wc -l < runs.txt) -eq 2 ]; then echo 'steps: [' >> gremlin.yml; fi");
    lab.change("gremlin.yml", &format!("{PSQL} -f marts.sql"), &format!("sh edit.sh; {PSQL} -f marts.sql"));
    let runner = ready(&lab);
    let yml = fs::read_to_string(lab.dir.path().join("gremlin.yml")).unwrap();
    let reports = raid(&runner, "table.bronze.orders", &["lost"]);
    same(verdicts(&runner.project(), &reports), &[("lost", "Missed: > marts.sales")]);
    assert_ne!(fs::read_to_string(lab.dir.path().join("gremlin.yml")).unwrap(), yml);
}

/// A check on another table can look at this one too.
#[test]
fn a_report_knows_every_check_that_it_is_about() {
    let Some(lab) = neat() else { return };
    let check = "  bronze.customers:\n    id: {relationships: bronze.orders.customer}\n";
    lab.change("gremlin.yml", "  silver.orders:\n", &format!("{check}  silver.orders:\n"));
    let runner = ready(&lab);
    raid(&runner, "table.bronze.orders", &["twice"]);
    let outdated = || runner.snapshot()["trials"]["table.bronze.orders"]["reports"][0]["outdated"].as_bool().unwrap();
    assert!(!outdated());
    let softer = check.replace("bronze.orders.customer}", "{to: bronze.orders, field: customer, severity: warn}}");
    lab.change("gremlin.yml", check, &softer);
    assert!(runner.reload().unwrap());
    assert!(outdated());
}

/// Some write their log through a connection of its own, so that it stays when the rest is taken back. In a copy, that has
/// to end up in the copy too.
#[test]
fn a_way_back_into_the_database_leads_to_the_copy() {
    let tables = format!(
        "{TABLES} CREATE TABLE marts.log (at timestamptz); CREATE EXTENSION dblink; DO $$ BEGIN
            EXECUTE format('CREATE SERVER \"way back\" FOREIGN DATA WRAPPER dblink_fdw OPTIONS (dbname %L)', current_database());
            CREATE USER MAPPING FOR CURRENT_USER SERVER \"way back\" OPTIONS (user 'postgres');
         END $$;"
    );
    let log = "SELECT dblink_exec('way back', 'INSERT INTO marts.log VALUES (now())');";
    let steps = [("tables", ONCE, tables.as_str()), ("load", FROM, LOAD), ("silver", "", SILVER), ("marts", "", MARTS), ("log", "", log)];
    let Some(lab) = files(&steps, "") else { return };
    let runner = ready(&lab);
    raid(&runner, "table.bronze.orders", &["lost", "twice"]);
    let lines: i64 = lab.inside().query_one("SELECT count(*) FROM marts.log", &[]).unwrap().get(0);
    assert_eq!(lines, 1, "The gremlin wrote in the database itself");
}

/// Part of a table can be in another system, by way of a foreign table that inherits from it or that's one of its pieces.
/// Whoever empties the table empties that too, unless they say ONLY. With pieces, they can't.
#[test]
fn what_others_keep_elsewhere_stays_there() {
    let Some(mut lab) = lab("steps: []", &[]) else { return };
    let archive = format!("archive_{}", lab.dir.path().file_name().unwrap().to_string_lossy().trim_start_matches('.').to_lowercase());
    lab.admin().batch_execute(&format!("CREATE DATABASE {archive}")).unwrap();
    lab.extra.push(archive.clone());
    let mut elsewhere = Address::parse(&lab.server).unwrap().connect(Some(&archive)).unwrap();
    let old = "CREATE TABLE orders AS SELECT i AS id, i AS amount FROM generate_series(101, 110) i;
        CREATE TABLE shops AS SELECT generate_series(11, 15) AS id; CREATE TABLE towns (id int);";
    elsewhere.batch_execute(old).unwrap();
    lab.write(
        "tables.sql",
        &format!(
            "{TABLES} CREATE EXTENSION postgres_fdw; CREATE SERVER archive FOREIGN DATA WRAPPER postgres_fdw OPTIONS (dbname '{archive}');
             CREATE USER MAPPING FOR CURRENT_USER SERVER archive OPTIONS (user 'postgres');
             CREATE FOREIGN TABLE bronze.old_orders () INHERITS (bronze.orders) SERVER archive OPTIONS (schema_name 'public', table_name 'orders');
             CREATE FOREIGN TABLE bronze.old_shops () INHERITS (bronze.shops) SERVER archive OPTIONS (schema_name 'public', table_name 'shops');
             CREATE TABLE bronze.towns (id int) PARTITION BY RANGE (id);
             CREATE TABLE bronze.new_towns PARTITION OF bronze.towns FOR VALUES FROM (1) TO (11);
             CREATE FOREIGN TABLE bronze.old_towns PARTITION OF bronze.towns FOR VALUES FROM (11) TO (99)
                SERVER archive OPTIONS (schema_name 'public', table_name 'towns');"
        ),
    );
    // A later step fills what the load empties, so the gremlin has to empty that as well.
    lab.write(
        "load.sql",
        "TRUNCATE ONLY bronze.orders, ONLY bronze.shops, bronze.new_towns;
         INSERT INTO bronze.orders SELECT i, i FROM generate_series(1, 100) i;",
    );
    let shops = "INSERT INTO bronze.shops SELECT id FROM ONLY bronze.orders WHERE id <= 10;";
    lab.write("shops.sql", &format!("{shops} {}", shops.replace("bronze.shops", "bronze.towns")));
    let marts = "TRUNCATE marts.sales; INSERT INTO marts.sales SELECT sum(amount) FROM bronze.orders;";
    lab.write("marts.sql", &format!("{marts} INSERT INTO marts.sales SELECT id FROM bronze.shops;"));
    let steps = ["{name: tables, once: true", "{name: load, from: SQL Server", "{name: shops", "{name: marts"];
    let steps = steps.map(|step| {
        let name = step.trim_start_matches("{name: ").split(',').next().unwrap();
        format!("  - {step}, run: '{PSQL} -f {name}.sql'}}\n")
    });
    lab.change("gremlin.yml", "steps: []", &format!("steps:\n{}", steps.concat()));
    let runner = ready(&lab);
    // These only came after the load.
    elsewhere.batch_execute("INSERT INTO towns SELECT * FROM shops").unwrap();
    let reports = raid(&runner, "table.bronze.orders", &["lost", "nothing"]);
    let missed = "Missed: > bronze.towns marts.sales";
    same(verdicts(&runner.project(), &reports), &[("lost", missed), ("nothing", missed)]);
    let left = "SELECT (SELECT count(*) FROM orders), (SELECT count(*) FROM shops), (SELECT count(*) FROM towns)";
    let left = elsewhere.query_one(left, &[]).unwrap();
    assert_eq!([0, 1, 2].map(|i| left.get::<_, i64>(i)), [10, 5, 5]);
}

/// When everything rests, nothing has to run to know that something is still wrong.
#[test]
fn what_is_wrong_with_raw_data_stays_wrong() {
    let load = "DROP TABLE IF EXISTS orders; CREATE TABLE orders AS SELECT nullif(i, 7) AS id FROM generate_series(1, 10) i;";
    let Some(lab) = files(&[("load", FROM, load)], "checks:\n  orders:\n    id: not_null\n") else { return };
    for _ in 0..2 {
        let (code, text) = says(&lab, &["run"]);
        assert!(code == 1 && text.contains("✗ orders: not_null on id found 1 bad rows") && text.contains("1 failed"), "{code} {text}");
    }
}

/// With nohup, a program goes on when the terminal closes.
#[test]
fn nohup_means_what_it_says() {
    for (trap, wanted) in [("trap '' HUP;", (Some(0), true)), ("", (Some(130), false))] {
        let Some(lab) = lab("steps:\n  - {name: wait, run: touch started; sleep 2; touch ended}\n", &[]) else { return };
        let script = format!("{trap} exec \"$0\" run \"$1\"");
        let mut command = Command::new("sh");
        command.args(["-c", &script, env!("CARGO_BIN_EXE_gremlin")]).arg(lab.dir.path()).stdout(Stdio::null()).stderr(Stdio::null());
        let mut child = command.spawn().unwrap();
        let start = Instant::now();
        while !lab.dir.path().join("started").exists() {
            assert!(start.elapsed() < Duration::from_secs(20), "It never started");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(Command::new("kill").args(["-HUP", &child.id().to_string()]).status().unwrap().success());
        let code = child.wait().unwrap().code();
        assert_eq!((code, lab.dir.path().join("ended").exists()), wanted, "{trap}");
    }
}

/// In a short column, all strange values would look the same. Then a check that nothing is repeated goes off.
#[test]
fn strange_values_in_a_short_column_do_not_repeat_themselves() {
    let load = "DROP TABLE IF EXISTS codes; CREATE TABLE codes AS SELECT ('a' || i)::varchar(4) AS code, (i % 2)::text::varchar(4) AS half,
        chr(97 + i % 26)::varchar(1) AS letter FROM generate_series(1, 200) i;";
    let marts = "DROP TABLE IF EXISTS used; CREATE TABLE used AS SELECT * FROM codes;";
    let Some(lab) = files(&[("load", FROM, load), ("marts", "", marts)], "checks:\n  used:\n    code: unique\n") else { return };
    let runner = ready(&lab);
    let reports = raid(&runner, "table.public.codes", &["strange:code", "strange:half", "strange:letter"]);
    let wanted = [("strange:code", "Missed: > used"), ("strange:half", "Missed: > used"), ("strange:letter", "Harmless:")];
    same(verdicts(&runner.project(), &reports), &wanted);
    // There's nothing strange about one more g.
    let letter = after(&reports, "strange:letter");
    assert!(letter.broken == 0 && letter.verdict.nodes.is_empty(), "{letter:?}");
    assert_eq!(after(&reports, "strange:code").broken, 1);
    assert!((1..=4).contains(&after(&reports, "strange:half").broken), "{reports:?}");
}

/// Otherwise the same attack on the same data could end in another way the next time.
#[test]
fn a_new_database_does_not_change_which_rows_break() {
    let tables = "CREATE TABLE orders (id int); CREATE TABLE days (id int) PARTITION BY LIST (id); DO $$ BEGIN
            FOR i IN 1..10 LOOP EXECUTE format('CREATE TABLE day_%s PARTITION OF days FOR VALUES IN (%s)', i, i); END LOOP;
        END $$;";
    let load = "TRUNCATE orders, days; INSERT INTO orders SELECT generate_series(1, 200); INSERT INTO days SELECT generate_series(1, 10);";
    let marts = "CREATE OR REPLACE VIEW sales AS SELECT count(*) AS n FROM orders UNION ALL SELECT count(*) FROM days;";
    let broken = || {
        let lab = files(&[("tables", ONCE, tables), ("load", FROM, load), ("marts", "", marts)], "")?;
        let runner = ready(&lab);
        Some([("table.public.orders", 20), ("table.public.days", 1)].map(|(node, wanted)| {
            // Every piece has a first row, but they don't all break.
            assert_eq!(raid(&runner, node, &["lost"])[0].broken, wanted, "{node}");
            let mut rows = runner.details(node, "lost").unwrap().sample.unwrap().rows;
            rows.sort();
            rows
        }))
    };
    let Some(first) = broken() else { return };
    assert_eq!(broken().unwrap(), first);
}

/// The advice is about what went wrong, and not about whoever happened to be there.
#[test]
fn the_advice_blames_the_right_one() {
    let load = "DROP TABLE IF EXISTS orders CASCADE; CREATE TABLE orders AS SELECT i AS id, date '2001-01-01' + i AS sold FROM generate_series(1, 100) i;";
    let marts =
        "CREATE OR REPLACE VIEW latest AS SELECT * FROM orders; CREATE OR REPLACE VIEW share AS SELECT 1; SELECT 1 / count(*) FROM orders;";
    let steps = [("load", FROM, load), ("marts", "", marts)];
    let Some(lab) = files(&steps, "checks:\n  orders:\n    id: not_null\n") else { return };
    let runner = ready(&lab);
    let node = "table.public.orders";
    let reports = raid(&runner, node, &["nothing", "empty:id", "ahead:sold"]);
    same(
        verdicts(&runner.project(), &reports),
        &[
            ("nothing", "TooLate: step marts > latest"),
            ("empty:id", "TooLate: not_null on orders > latest"),
            ("ahead:sold", "Missed: > latest"),
        ],
    );
    let advice = |attack: &str| runner.details(node, attack).unwrap().advice.unwrap().text;
    // That step made the view again, but what it shows is what came in.
    assert_eq!(advice("nothing"), "Check that something arrived.");
    assert!(advice("empty:id").contains("stopped everything after it, but latest shows that table itself"), "{}", advice("empty:id"));
    // Ten years after 2001 isn't in the future.
    assert!(advice("ahead:sold").contains("Pick the last date that makes sense for sold"), "{}", advice("ahead:sold"));
}

/// A type can be made from another one, or live in a schema of its own.
#[test]
fn types_of_your_own_break_like_any_other() {
    let tables =
        "CREATE SCHEMA ext; CREATE EXTENSION citext SCHEMA ext; CREATE DOMAIN price AS numeric(8, 2); CREATE DOMAIN discount AS price;
        CREATE TYPE pair AS (a int, b text); CREATE TABLE raw (name ext.citext, off discount, pair pair);";
    let load = "TRUNCATE raw; INSERT INTO raw SELECT 'n' || i, i, ROW(i, NULL)::pair FROM generate_series(1, 100) i;";
    let marts = "DROP TABLE IF EXISTS copy; CREATE TABLE copy AS SELECT * FROM raw;";
    let Some(lab) = files(&[("tables", ONCE, tables), ("load", FROM, load), ("marts", "", marts)], "") else { return };
    let runner = ready(&lab);
    let reports = raid(&runner, "table.public.raw", &["strange:name", "wild:off", "empty:pair"]);
    for report in &reports {
        assert_eq!((format!("{:?}", report.verdict.outcome).as_str(), report.broken), ("Missed", 2), "{report:?}");
    }
    assert_eq!(reports.len(), 3);
}
