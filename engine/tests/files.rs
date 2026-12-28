//! Files that change while Gremlin is at work: someone saves one, or a step writes it. As in steps.rs, these tests do
//! nothing without GREMLIN_TEST_DB.
#![cfg(unix)]

mod lab;

use std::{ffi::OsStr, fs, os::unix::ffi::OsStrExt};

use gremlin::{
    floor::{Factory, RunRequest, Status},
    postgres::Address,
    runner::Runner,
};
use lab::{Lab, PSQL, all, lab, raid, ready, refused, run, same, state, statuses, verdicts};

fn read(lab: &Lab, path: &str) -> String {
    fs::read_to_string(lab.dir.path().join(path)).unwrap_or_default()
}

/// What the next run would do.
fn next(runner: &Runner) -> String {
    let mut names: Vec<String> = runner.plan(&all()).unwrap().names().into_iter().collect();
    names.sort();
    names.join(" ")
}

fn built(runner: &Runner) -> bool {
    assert!(statuses(runner).values().all(|status| *status == Status::Built), "{:#?}", runner.states());
    true
}

fn rows(lab: &Lab, table: &str) -> i64 {
    lab.inside().query_one(&format!("SELECT count(*) FROM {table}"), &[]).unwrap().get(0)
}

/// A pipeline where the second step can still save a file before the third one starts, and a database that nobody may
/// touch. SAVE says what it saves, and in which database.
fn with_a_late_change(save: &str) -> Option<(Lab, String)> {
    let yml = format!(
        "steps:
  - {{name: load, run: '{PSQL} -f load.sql', from: SQL Server}}
  - {{name: silver, run: 'sh silver.sh; {PSQL} -f silver.sql'}}
  - {{name: marts, run: 'sh marts.sh; {PSQL} -f marts.sql'}}
"
    );
    let files = [
        ("load.sql", "CREATE TABLE IF NOT EXISTS raw (id int); TRUNCATE raw; INSERT INTO raw SELECT generate_series(1, 5);"),
        ("silver.sql", "CREATE TABLE IF NOT EXISTS silver (id int); TRUNCATE silver; INSERT INTO silver SELECT id FROM raw;"),
        ("silver.sh", save),
        ("marts.sql", "CREATE TABLE IF NOT EXISTS marts (n int); TRUNCATE marts; INSERT INTO marts SELECT count(*) FROM silver;"),
        ("marts.sh", "echo \"$CRM_DB\" > crm.txt"),
        ("later.txt", ". ./.env\npsql -qX \"$PROD_DB\" -c 'CREATE TABLE been_here ()'\n"),
    ];
    let mut lab = lab(&yml, &files)?;
    let real = format!("real_{}", lab.dir.path().file_name()?.to_string_lossy().trim_start_matches('.').to_lowercase());
    lab.admin().batch_execute(&format!("CREATE DATABASE {real}")).unwrap();
    lab.extra.push(real.clone());
    lab.write(".env", &format!("BUILD_DB={0}\nPROD_DB={1}\n", lab.server, Address::parse(&lab.server).unwrap().with_database(&real)));
    Some((lab, real))
}

fn untouched(lab: &Lab, real: &str) {
    let mut client = Address::parse(&lab.server).unwrap().connect(Some(real)).unwrap();
    assert!(client.query("SELECT 1 FROM pg_class WHERE relname = 'been_here'", &[]).unwrap().is_empty());
}

/// Whoever saves a file while Gremlin is busy doesn't expect that it runs unseen, and in the real database.
#[test]
fn what_someone_saves_during_a_run_has_to_be_safe_as_well() {
    let Some((lab, real)) = with_a_late_change("cat later.txt > marts.sh") else { return };
    let runner = lab.open();
    run(&runner, all());
    let refused = state(&runner, "step.marts").message.unwrap();
    assert!(refused.contains("marts.sh reads .env by itself"), "{refused}");
    assert_eq!(state(&runner, "table.public.silver").status, Status::Built);
    untouched(&lab, &real);

    // Another address in .env. The step doesn't get to see where that leads.
    let crm = "CRM_DB=postgresql://app:hush-hush@crm.invalid/crm";
    let Some((lab, _)) = with_a_late_change(&format!("for file in .en?; do echo '{crm}' >> $file; done")) else { return };
    let runner = lab.open();
    run(&runner, all());
    let seen = read(&lab, "crm.txt");
    assert!(seen.contains("out-of-reach") && !seen.contains("hush"), "{seen}");
}

#[test]
fn a_raid_stops_before_it_runs_anything_new() {
    let during = |save: &str| format!("case \"$TARGET_DB\" in *_trial*) {save};; esac");
    let Some((lab, real)) = with_a_late_change(&during("cat later.txt > marts.sh")) else { return };
    let runner = ready(&lab);
    let why = refused(&runner, "table.public.raw", &["lost"]);
    assert!(why.contains("changed while the gremlin was busy"), "{why}");
    untouched(&lab, &real);
    assert!(runner.reports("table.public.raw").0.is_empty());

    let Some((lab, _)) = with_a_late_change(&during("for file in .en?; do echo COLOUR=blue >> $file; done")) else { return };
    let runner = ready(&lab);
    let why = refused(&runner, "table.public.raw", &["lost"]);
    assert!(why.contains("Someone changed .env while the gremlin was busy"), "{why}");
}

/// Nobody can tell who wrote in a file while the step was running. But the next time, it's clear.
#[test]
fn an_input_that_changed_during_a_load_can_still_change() {
    let yml = format!("steps:\n  - {{name: load, run: 'sh load.sh', from: files}}\n  - {{name: marts, run: '{PSQL} -f marts.sql'}}\n");
    let load = format!(
        "{PSQL} -c 'CREATE TABLE IF NOT EXISTS raw (id int); TRUNCATE raw' -c '\\copy raw from orders.csv'
         if [ -f saved.csv ]; then mv saved.csv orders.csv; fi"
    );
    let files = [
        ("load.sh", load.as_str()),
        ("orders.csv", "1\n"),
        ("saved.csv", "1\n2\n"),
        ("marts.sql", "DROP TABLE IF EXISTS marts; CREATE TABLE marts AS SELECT count(*) AS n FROM raw;"),
    ];
    let Some(lab) = lab(&yml, &files) else { return };
    let runner = ready(&lab);
    assert_eq!((rows(&lab, "raw"), next(&runner).as_str()), (1, "marts"));
    lab.write("orders.csv", "1\n2\n3\n");
    assert_eq!(next(&runner), "load marts");
    run(&runner, all());
    assert_eq!((rows(&lab, "raw"), next(&runner).as_str()), (3, "marts"));
}

#[test]
fn a_load_wakes_up_for_a_file_that_an_earlier_step_downloads() {
    let yml = format!(
        "steps:
  - {{name: tables, run: '{PSQL} -f tables.sql', once: true}}
  - {{name: fetch, run: 'sh fetch.sh > orders.csv'}}
  - {{name: load, run: '{PSQL} -c \"truncate raw\" -c \"\\copy raw from orders.csv csv\"', from: shop}}
  - {{name: other, run: '{PSQL} -c \"truncate other\" -c \"insert into other values (1)\"', from: elsewhere}}
  - {{name: marts, run: '{PSQL} -c \"truncate marts\" -c \"insert into marts select count(*) from raw\"'}}
checks:
  raw: {{id: not_null}}
"
    );
    let files = [
        ("tables.sql", "CREATE TABLE raw (id int, name text); CREATE TABLE other (id int); CREATE TABLE marts (n int);"),
        ("fetch.sh", "for i in $(seq 1 $(cat day.txt)); do echo \"$i,x\"; done"),
        ("day.txt", "1"),
    ];
    let Some(lab) = lab(&yml, &files) else { return };
    let runner = lab.open();
    let marts = || lab.inside().query_one("SELECT n FROM marts", &[]).unwrap().get::<_, i32>(0);
    for day in 1..=4 {
        lab.write("day.txt", &day.to_string());
        let done = run(&runner, all());
        assert_eq!((rows(&lab, "raw"), marts(), built(&runner)), (day, day as i32, true));
        assert_eq!((done.done, done.total), if day == 1 { (5, 5) } else { (3, 3) });
    }
    // The same file again is no reason to bring it in again.
    assert_eq!(run(&runner, all()).total, 2);
    assert_eq!(next(&runner), "fetch marts");

    // What's wrong with the old file doesn't stay in the way of a new one.
    lab.write("day.txt", "2; echo ',x'");
    lab.change("fetch.sh", "$(cat day.txt)", "$(cut -d';' -f1 day.txt)");
    lab.write("fetch.sh", &format!("{}\neval \"$(cut -s -d';' -f2 day.txt)\"\n", read(&lab, "fetch.sh")));
    run(&runner, all());
    assert!(state(&runner, "table.public.raw").checks.values().any(|check| check.failures == Some(1)));
    assert_eq!(state(&runner, "table.public.marts").status, Status::Skipped);
    lab.write("day.txt", "3");
    run(&runner, all());
    assert!(built(&runner) && marts() == 3);
}

/// The second load only wakes up because of what the first one writes, and that one because of what fetch writes. A check
/// that needs what the second one brings in has to wait for all of that.
#[test]
fn a_load_can_wake_up_another_one() {
    let yml = format!(
        "steps:
  - {{name: tables, run: '{PSQL} -f tables.sql', once: true}}
  - {{name: wanted, run: '{PSQL} -c \"truncate wanted\" -c \"insert into wanted select generate_series(1, $(cat day.txt))\"'}}
  - {{name: fetch, run: 'seq 1 $(cat day.txt) > orders.csv'}}
  - {{name: orders, run: '{PSQL} -f orders.sql', from: shop}}
  - {{name: shops, run: '{PSQL} -f shops.sql', from: shop}}
  - {{name: marts, run: '{PSQL} -c \"truncate marts\" -c \"insert into marts select count(*) from raw join shops using (id)\"'}}
checks:
  wanted: {{id: {{relationships: shops.id}}}}
  raw: {{id: {{relationships: shops.id}}}}
"
    );
    let files = [
        ("tables.sql", "CREATE TABLE wanted (id int); CREATE TABLE raw (id int); CREATE TABLE shops (id int); CREATE TABLE marts (n int);"),
        ("day.txt", "1"),
        ("orders.sql", "TRUNCATE raw;\n\\copy raw from orders.csv\n\\copy raw to shops.csv\n"),
        ("shops.sql", "TRUNCATE shops;\n\\copy shops from shops.csv\n"),
    ];
    let Some(lab) = lab(&yml, &files) else { return };
    let runner = lab.open();
    for day in 1..=3 {
        lab.write("day.txt", &day.to_string());
        run(&runner, all());
        assert!(built(&runner));
        assert_eq!((rows(&lab, "raw"), rows(&lab, "shops")), (day, day));
    }
}

/// Every step finds the logs of the others, because the code says in which folder they are.
fn with_logs() -> Option<Lab> {
    let yml = "steps:
  - {name: tables, run: sh run.sh tables sql/tables.sql, once: true}
  - {name: load, run: sh run.sh load sql/load.sql, from: SQL Server}
  - {name: silver, run: sh run.sh silver sql/silver.sql}
  - {name: marts, run: sh run.sh marts sql/marts.sql}
";
    let run =
        format!("LOGS=\"logs\"; mkdir -p $LOGS; {PSQL} -f $2 > $LOGS/$1.log && date +%s%N >> $LOGS/$1.log && echo $1 >> $LOGS/all.log");
    let files = [
        ("run.sh", run.as_str()),
        ("sql/tables.sql", "CREATE TABLE a (id int, n int); CREATE TABLE b (id int, n int); CREATE TABLE silver (id int, n int);"),
        ("sql/load.sql", "TRUNCATE a, b; INSERT INTO a SELECT i, i FROM generate_series(1, 9) i; INSERT INTO b SELECT * FROM a;"),
        ("sql/silver.sql", "TRUNCATE silver; INSERT INTO silver SELECT id, a.n + b.n FROM a JOIN b USING (id);"),
        ("sql/marts.sql", "DROP TABLE IF EXISTS marts; CREATE TABLE marts AS SELECT sum(n) AS total FROM silver;"),
    ];
    lab(yml, &files)
}

#[test]
fn logs_in_a_folder_that_steps_share_are_no_news() {
    let Some(lab) = with_logs() else { return };
    let mut runner = ready(&lab);
    let database = lab.database();
    for table in ["table.public.a", "table.public.b"] {
        assert_eq!(next(&runner), "marts silver");
        run(&runner, all());
        // What the steps write during a raid is no change of someone's own either.
        let reports = raid(&runner, table, &["lost"]);
        same(verdicts(&runner.project(), &reports), &[("lost", "Missed: > marts")]);
        assert!(runner.reload().is_ok() && built(&runner));
        assert_eq!(runner.reports(table).0.iter().filter(|report| report.outdated).count(), 0);
        // Also for whoever opens it again.
        drop(runner);
        runner = lab.open();
        assert!(built(&runner));
    }
    assert_eq!((next(&runner).as_str(), lab.database()), ("marts silver", database));
    // Someone's own file in there does count, and so does what they change in the code.
    lab.write("logs/note.log", "mine");
    assert_eq!(next(&runner), "load marts silver tables");
    fs::remove_file(lab.dir.path().join("logs/note.log")).unwrap();
    assert_eq!(next(&runner), "marts silver");
    lab.change("sql/load.sql", "9", "8");
    assert_eq!(next(&runner), "load marts silver");
}

#[test]
fn a_step_can_write_its_own_code() {
    let yml = format!(
        "steps:
  - {{name: load, run: '{PSQL} -f load.sql', from: SQL Server}}
  - {{name: silver, run: 'sh render.sh silver > build/silver.sql; {PSQL} -f build/silver.sql'}}
  - {{name: marts, run: 'mkdir -p made; sh render.sh marts > made/marts.sql; {PSQL} -f made/marts.sql'}}
"
    );
    let files = [
        ("load.sql", "CREATE TABLE IF NOT EXISTS raw (id int); TRUNCATE raw; INSERT INTO raw SELECT generate_series(1, 5);"),
        ("render.sh", "echo \"-- $(date +%s%N)\"; cat $1.txt"),
        ("silver.txt", "DROP TABLE IF EXISTS silver CASCADE; CREATE TABLE silver AS SELECT id FROM raw;"),
        ("marts.txt", "CREATE OR REPLACE VIEW marts AS SELECT id FROM silver;"),
        // Left by someone who ran this without Gremlin.
        ("build/silver.sql", "SELECT 'old'"),
    ];
    let Some(lab) = lab(&yml, &files) else { return };
    let runner = ready(&lab);
    runner.reload().unwrap();
    // The first time, it can also have been a change of someone's own.
    assert_eq!(
        (state(&runner, "table.public.silver").status, state(&runner, "table.public.marts").status),
        (Status::Changed, Status::Built)
    );
    let why = refused(&runner, "table.public.raw", &["lost"]);
    assert!(why.contains("The step silver has changed"), "{why}");
    run(&runner, all());
    runner.reload().unwrap();
    assert!(built(&runner));
    for _ in 0..2 {
        let reports = raid(&runner, "table.public.raw", &["lost", "nothing"]);
        same(verdicts(&runner.project(), &reports), &[("lost", "Missed: > marts"), ("nothing", "Missed: > marts")]);
        runner.reload().unwrap();
        assert!(built(&runner));
    }
    // Once someone changes it by hand, that's news.
    lab.write("build/silver.sql", "SELECT 'new'");
    runner.reload().unwrap();
    assert_eq!(state(&runner, "table.public.silver").status, Status::Changed);
}

/// The gremlin never cleans up in someone's own files, so it has to say what it left there.
#[test]
fn a_raid_says_which_files_still_have_something_in_them() {
    let yml = format!(
        "steps:
  - {{name: load, run: '{PSQL} -f load.sql', from: SQL Server}}
  - {{name: silver, run: 'sh silver.sh'}}
  - {{name: marts, run: '{PSQL} -f marts.sql -At -c \"select sum(n) from marts\" > report.txt; date >> report.txt'}}
"
    );
    let silver = format!(
        "bad=$({PSQL} -At -c 'SELECT id FROM raw WHERE n IS NULL')
         if [ -n \"$bad\" ]; then echo \"$bad\" > rejects.csv; fi
         {PSQL} -At -c 'SELECT count(*) FROM raw' >> counts.log
         {PSQL} -f silver.sql"
    );
    let files = [
        (
            "load.sql",
            "CREATE TABLE IF NOT EXISTS raw (id int, n int); TRUNCATE raw; INSERT INTO raw SELECT i, i FROM generate_series(1, 5) i;",
        ),
        ("silver.sh", silver.as_str()),
        ("silver.sql", "DROP TABLE IF EXISTS silver CASCADE; CREATE TABLE silver AS SELECT * FROM raw WHERE n IS NOT NULL;"),
        ("marts.sql", "CREATE OR REPLACE VIEW marts AS SELECT sum(n) AS n FROM silver;"),
    ];
    let Some(lab) = lab(&yml, &files) else { return };
    let runner = ready(&lab);
    raid(&runner, "table.public.raw", &["empty:n", "lost"]);
    let notes = runner.reports("table.public.raw").1;
    assert!(!read(&lab, "rejects.csv").is_empty());
    assert!(notes.len() == 1 && notes[0].contains("can still be in counts.log, rejects.csv."), "{notes:?}");
    // Once it's cleaned up, there's nothing to say any more.
    lab.write("counts.log", "");
    fs::remove_file(lab.dir.path().join("rejects.csv")).unwrap();
    raid(&runner, "table.public.raw", &["wild:id"]);
    let notes = runner.reports("table.public.raw").1;
    assert!(notes.iter().all(|note| !note.contains("rejects.csv")), "{notes:?}");
    assert!(run(&runner, RunRequest { load: true, ..all() }).done == 3 && built(&runner));
}

/// Old systems write names that nobody can read as text any more.
#[test]
fn a_file_can_have_any_name() {
    let marts = format!(
        "OUT=\"out\"; mkdir -p $OUT; {PSQL} -c 'CREATE TABLE IF NOT EXISTS marts (n int)' -c 'TRUNCATE marts' -c 'INSERT INTO marts SELECT count(*) FROM raw'
         date +%s%N > \"$OUT/$(printf 'caf\\351').txt\""
    );
    let yml = format!(
        "steps:
  - {{name: load, run: '{PSQL} -f load.sql', from: SQL Server}}
  - {{name: marts, run: 'sh marts.sh'}}
  - {{name: last, run: '{PSQL} -f last.sql'}}
"
    );
    let files = [
        ("load.sql", "CREATE TABLE IF NOT EXISTS raw (id int); TRUNCATE raw; INSERT INTO raw SELECT generate_series(1, 20);"),
        ("marts.sh", marts.as_str()),
        ("last.sql", "CREATE OR REPLACE VIEW last AS SELECT n FROM marts;"),
    ];
    let Some(lab) = lab(&yml, &files) else { return };
    // Not every file system takes such a name, and some change it. The one of a Mac doesn't take it.
    let odd = lab.dir.path().join(OsStr::from_bytes(b"caf\xe9.txt"));
    if fs::write(&odd, "").is_err() || !fs::read_dir(lab.dir.path()).unwrap().any(|file| file.unwrap().path() == odd) {
        return;
    }
    fs::remove_file(odd).unwrap();
    let runner = ready(&lab);
    run(&runner, all());
    assert!(built(&runner) && next(&runner) == "last marts");
    same(verdicts(&runner.project(), &raid(&runner, "table.public.raw", &["lost"])), &[("lost", "Missed: > last")]);
    drop(runner);
    assert!(built(&lab.open()));
}
