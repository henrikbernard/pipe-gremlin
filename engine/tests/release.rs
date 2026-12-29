//! Rehearses, releases and undoes small real projects, and looks at what ends up in production.

mod common;

use std::{
    cell::RefCell,
    collections::BTreeMap,
    env, fs,
    io::{BufRead, BufReader, Read},
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use common::{project, run, write};
use duckdb::Connection;
use gremlin::{
    engine::Engine,
    floor::{Factory, Purpose, RunRequest, Shifts, Stopped},
    jinja::Relation,
    production::{self, Entry, Goal, Step, Swap, What},
    project::{Project, Site},
    release::{Cargo, Change, Pad, Stage, State, Wish},
    warehouse::{OLD_FORMAT, Warehouse, columns, table},
};
use tempfile::TempDir;

const TARGETS: &str = "shop: {target: dev, outputs: {dev: {type: duckdb, path: shop.duckdb}, prod: {type: duckdb, path: live.duckdb}}}\n";

/// A project with a target called prod.
fn shop(files: &[(&str, &str)]) -> TempDir {
    let dir = project(files);
    write(dir.path(), "profiles.yml", TARGETS);
    dir
}

fn wish() -> Wish {
    Wish { target: "prod".into(), no_attacks: true, ..Wish::default() }
}

fn rehearse(pad: &Pad) -> State {
    pad.rehearse(pad.start().unwrap(), &wish(), What::Deploy).unwrap()
}

fn deploy(pad: &Pad) -> Entry {
    let state = rehearse(pad);
    assert_eq!((state.stage, &state.problems), (Stage::Ready, &Vec::new()));
    pad.launch(pad.start().unwrap(), &state.id, "prod").unwrap_or_else(|e| panic!("{e:#}"))
}

fn undo(pad: &Pad, number: u64) -> anyhow::Result<Entry> {
    let id = pad.history("prod")?.into_iter().find(|line| line.entry.number == number).map(|line| line.entry.id);
    pad.undo(pad.start().unwrap(), "prod", &id.unwrap_or_default(), "prod")
}

/// Does something in production, as if it's another program.
fn change(dir: &TempDir, sql: &str) {
    Connection::open(dir.path().join("live.duckdb")).unwrap().execute_batch(sql).unwrap();
}

/// What a query gives in production, every row as one text.
fn ask(dir: &TempDir, sql: &str) -> Vec<String> {
    let conn = Connection::open(dir.path().join("live.duckdb")).unwrap();
    let sql = if sql.starts_with("FROM") { format!("SELECT * {sql}") } else { sql.into() };
    let width = columns(&conn, &format!("({sql})")).unwrap().len();
    let rows = table(&conn, &format!("SELECT COLUMNS(*)::VARCHAR FROM ({sql})"), width).unwrap();
    rows.into_iter().map(|row| row.into_iter().map(|cell| cell.unwrap_or("-".into())).collect::<Vec<_>>().join("|")).collect()
}

/// Every definition in production, and one number for all the rows of every table.
fn everything(dir: &TempDir) -> BTreeMap<String, String> {
    let list = "SELECT schema_name, table_name, 'table', sql, comment FROM duckdb_tables()
        UNION ALL SELECT schema_name, view_name, 'view', sql, comment FROM duckdb_views() WHERE NOT internal
        UNION ALL SELECT schema_name, index_name, 'index', sql, comment FROM duckdb_indexes()
        UNION ALL SELECT schema_name, '', 'schema', '', '' FROM duckdb_schemas() WHERE NOT internal";
    let lines = ask(dir, &format!("SELECT * FROM ({list}) WHERE schema_name <> 'gremlin'"));
    let all = lines.into_iter().map(|line| {
        let parts: Vec<&str> = line.splitn(4, '|').collect();
        let name = format!("{}.{}", parts[0], parts[1]);
        let rows = format!("SELECT md5(string_agg(hash(t)::VARCHAR, ' ')) FROM {name} t");
        let rows = if parts[2] == "table" { ask(dir, &rows).remove(0) } else { String::new() };
        (name, format!("{} {rows}", parts[3]))
    });
    all.collect()
}

fn cargo<'a>(state: &'a State, name: &str) -> &'a Cargo {
    state.cargo.iter().find(|item| item.name == name).unwrap_or_else(|| panic!("{name} isn't in {:?}", state.cargo))
}

fn leftovers(dir: &TempDir) -> Vec<String> {
    let folder = fs::read_dir(dir.path().join(".gremlin/rehearsals")).into_iter().flatten().flatten();
    folder.map(|entry| entry.file_name().to_string_lossy().into_owned()).filter(|name| name != "door").collect()
}

const ORDERS: (&str, &str) = ("seeds/orders.csv", "id,amount\n1,10\n2,20\n3,30\n");
const TOTAL: (&str, &str) = ("models/total.sql", "{{ config(materialized='table') }} select sum(amount) as total from {{ ref('orders') }}");
const BIG: (&str, &str) = ("models/big.sql", "select * from {{ ref('orders') }} where amount > 15");

#[test]
fn nothing_changes_before_someone_types_the_name() {
    let dir = shop(&[ORDERS, TOTAL, BIG]);
    let pad = Pad::alone(dir.path()).unwrap();
    let state = rehearse(&pad);
    assert_eq!((state.stage, state.fresh, state.changes()), (Stage::Ready, true, true));
    assert_eq!((state.file.as_str(), state.target.as_str()), ("live.duckdb", "prod"));
    let new: Vec<_> = state.cargo.iter().map(|c| (c.name.as_str(), c.change, c.before, c.after)).collect();
    assert_eq!(
        new,
        [("main.orders", Change::New, None, Some(3)), ("main.big", Change::New, None, Some(2)), ("main.total", Change::New, None, Some(1))]
    );
    assert!(!dir.path().join("live.duckdb").exists());

    for name in ["", "dev", "PROD", "prod!"] {
        let error = pad.launch(pad.start().unwrap(), &state.id, name).unwrap_err().to_string();
        assert!(error.contains("type the name of the target: prod"), "{error}");
    }
    assert!(pad.launch(pad.start().unwrap(), "another", "prod").unwrap_err().to_string().contains("Rehearse it again"));
    assert!(!dir.path().join("live.duckdb").exists());

    let entry = pad.launch(pad.start().unwrap(), &state.id, " prod\n").unwrap();
    assert_eq!((entry.number, entry.version, entry.what), (1, 1, What::Deploy));
    assert_eq!(ask(&dir, "FROM total"), ["60"]);
    assert_eq!(ask(&dir, "FROM big ORDER BY id"), ["2|20", "3|30"]);
    // It worked once. That was it.
    assert!(pad.launch(pad.start().unwrap(), &state.id, "prod").is_err());
    assert_eq!(leftovers(&dir).len(), 1, "only the folder of this Gremlin itself");
    pad.close();
    assert_eq!(leftovers(&dir), [""; 0]);

    // Everything is there already, so there's nothing to send.
    let pad = Pad::alone(dir.path()).unwrap();
    let state = rehearse(&pad);
    assert_eq!((state.stage, state.changes(), state.live.as_ref().map(|entry| entry.number)), (Stage::Settled, false, Some(1)));
    assert!(pad.launch(pad.start().unwrap(), &state.id, "prod").is_err());
    // Another version of the project counts, even if it doesn't change a table: a refresh uses it.
    write(dir.path(), "models/s.yml", "models: [{name: total, columns: [{name: total, data_tests: [not_null]}]}]\n");
    let state = rehearse(&pad);
    assert_eq!((state.stage, state.changes()), (Stage::Ready, false));
    let entry = pad.launch(pad.start().unwrap(), &state.id, "prod").unwrap();
    assert_eq!((entry.number, entry.version, entry.tables.len()), (2, 2, 0));
    assert_eq!(pad.state().last.map(|entry| entry.number), Some(2));
    assert_eq!(rehearse(&pad).stage, Stage::Settled);
    pad.project_changed();
    assert_eq!(pad.state().stage, Stage::Settled, "nothing did");
    // As soon as someone edits the project, production doesn't have everything any more.
    write(dir.path(), "models/total.sql", "select sum(amount) + 1 as total from {{ ref('orders') }}");
    pad.project_changed();
    let state = pad.state();
    assert_eq!(state.stage, Stage::Blocked);
    assert!(state.problems[0].contains("The project changed after this rehearsal"), "{:?}", state.problems);
}

#[test]
fn production_remembers_its_releases_itself() {
    let dir = shop(&[ORDERS, TOTAL]);
    let pad = Pad::alone(dir.path()).unwrap();
    let wish = Wish { no_attacks: false, ..wish() };
    let state = pad.rehearse(pad.start().unwrap(), &wish, What::Deploy).unwrap();
    assert!(state.attacks > 3 && !state.holes.is_empty(), "{state:?}");
    assert!(state.holes.iter().any(|hole| hole.text == "orders: Nothing arrives at all"), "{:?}", state.holes);
    pad.launch(pad.start().unwrap(), &state.id, "prod").unwrap();

    let list = "SELECT number, project, target, what, version, undoes, tables, git_commit, attacks FROM gremlin.releases ORDER BY number";
    let first = format!(r#"1|shop|prod|deploy|1|-|["main.orders","main.total"]|-|{}"#, state.attacks);
    assert_eq!(ask(&dir, list), [first.as_str()]);
    assert_eq!(
        ask(&dir, "SELECT json_array_length(got_through), released_at BETWEEN now() - INTERVAL 1 MINUTE AND now() FROM gremlin.releases"),
        [format!("{}|true", state.holes.len())]
    );

    write(dir.path(), "seeds/orders.csv", "id,amount\n1,11\n");
    deploy(&pad);
    undo(&pad, 2).unwrap();
    let lines = ask(&dir, list);
    let both = r#"["main.orders","main.total"]|-|0"#;
    assert_eq!(lines[1..], [format!("2|shop|prod|deploy|2|-|{both}"), format!("3|shop|prod|undo|3|2|{both}")]);
    let history: Vec<_> =
        pad.history("prod").unwrap().into_iter().map(|line| (line.entry.number, line.live, line.undone, line.undo)).collect();
    assert_eq!(history, [(3, false, false, false), (2, false, true, false), (1, true, false, true)]);

    // DuckDB 1.0 crashes on a list column with nothing but empty lists, also when all it does is add raw data to this file.
    let kinds = ask(&dir, "SELECT DISTINCT data_type FROM duckdb_columns() WHERE schema_name = 'gremlin' ORDER BY 1");
    assert_eq!(kinds, ["BIGINT", "TIMESTAMP WITH TIME ZONE", "VARCHAR"]);
}

/// Someone who decides about a release has to know about these too.
#[test]
fn attacks_that_nobody_can_judge_are_no_secret() {
    let dir = shop(&[
        ("seeds/orders.csv", "id,amount,note\n1,10,a\n2,20,b\n3,30,c\n"),
        ("models/clean.sql", "{{ config(materialized='table') }} select id, amount from {{ ref('orders') }}"),
        ("models/some.sql", "{{ config(materialized='table') }} select note from {{ ref('orders') }}, range(100000) where random() < 0.5"),
        ("models/s.yml", "models: [{name: clean, columns: [{name: amount, data_tests: [not_null]}]}]\n"),
    ]);
    let pad = Pad::alone(dir.path()).unwrap();
    let state = pad.rehearse(pad.start().unwrap(), &Wish { no_attacks: false, ..wish() }, What::Deploy).unwrap();
    assert_eq!(state.stage, Stage::Ready, "{:?}", state.problems);
    // Without the amounts, a red light keeps all of it in, also what nobody can judge.
    let wanted = "The gremlin can't tell what these attacks on orders would do: note is sometimes empty, note has values nobody has seen \
                  before. \"gremlin attack\" says why.";
    assert!(state.notes.iter().any(|note| note == wanted), "{:?}", state.notes);
}

/// Production as other programs could have left it.
const BEFORE: &str = "
    CREATE TABLE orders (id INTEGER PRIMARY KEY, amount DOUBLE DEFAULT 0 NOT NULL, twice DOUBLE GENERATED ALWAYS AS (amount * 2),
        kind ENUM('a', 'b'), CHECK (amount >= 0));
    INSERT INTO orders (id, amount, kind) VALUES (3, 1.5, 'b'), (1, 2.5, NULL), (2, 0, 'a');
    CREATE INDEX by_amount ON orders (amount); CREATE UNIQUE INDEX \"odd \"\"name\" ON orders (id, amount);
    COMMENT ON TABLE orders IS 'it''s ours'; COMMENT ON COLUMN orders.id IS 'the key'; COMMENT ON INDEX by_amount IS 'quick';
    CREATE VIEW total AS SELECT sum(amount) AS total FROM orders; COMMENT ON VIEW total IS 'all of it';
    CREATE VIEW a_first AS SELECT * FROM total; COMMENT ON COLUMN a_first.total IS 'euros';
    CREATE TABLE big AS SELECT i AS id FROM range(3000) r(i);
    CREATE SCHEMA other; CREATE TABLE other.mine AS SELECT 1 AS x; CREATE VIEW other.reads AS SELECT count(*) AS n FROM main.orders;";

#[test]
fn undoing_puts_back_exactly_what_was_there() {
    let dir = shop(&[
        ORDERS,
        TOTAL,
        BIG,
        ("models/a_first.sql", "select total + 1 as total from {{ ref('total') }}"),
        ("models/new.sql", "{{ config(schema='extra') }} select 1 as x"),
    ]);
    change(&dir, BEFORE);
    let before = everything(&dir);
    assert_eq!(before.len(), 9, "{before:#?}");
    let pad = Pad::alone(dir.path()).unwrap();
    let state = rehearse(&pad);
    assert_eq!(state.problems, [""; 0]);
    assert_eq!(state.others, ["main.gone"; 0]);
    let orders = cargo(&state, "main.orders");
    assert_eq!((orders.change, orders.before, orders.after), (Change::Changed, Some(3), Some(3)));
    assert_eq!(orders.gone.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["twice", "kind"]);
    assert_eq!(orders.retyped, [["amount", "DOUBLE", "INTEGER"].map(String::from)]);
    assert_eq!(orders.lost, ["its comment", "the comment on id", "the index by_amount", "the index \"odd \"\"name\""]);

    pad.launch(pad.start().unwrap(), &state.id, "prod").unwrap();
    assert_eq!(ask(&dir, "FROM a_first"), ["61"]);
    assert_eq!(ask(&dir, "FROM other.reads"), ["3"]);
    assert_eq!(ask(&dir, "FROM main_extra.new"), ["1"]);
    assert_eq!(ask(&dir, "SELECT comment FROM duckdb_tables() WHERE table_name = 'orders'"), ["-"]);

    undo(&pad, 1).unwrap();
    assert_eq!(everything(&dir), before);
    assert!(undo(&pad, 1).unwrap_err().to_string().contains("no release"));

    // The schema that came with it stays when someone else has put something in there.
    for sql in ["MACRO main_extra.m(a) AS a", "SEQUENCE main_extra.s", "TYPE main_extra.t AS ENUM ('a')"] {
        let number = deploy(&pad).number;
        change(&dir, &format!("CREATE {sql}"));
        undo(&pad, number).unwrap();
        assert_eq!(ask(&dir, "SELECT count(*) FROM duckdb_schemas() WHERE schema_name = 'main_extra'"), ["1"], "{sql}");
        change(&dir, "DROP SCHEMA main_extra CASCADE");
        assert_eq!(everything(&dir), before);
    }
}

#[test]
fn a_column_with_another_type_is_compared_as_well() {
    let table = |sql: &str| format!("{{{{ config(materialized='table') }}}} {sql} from {{{{ ref('orders') }}}}");
    let dir = shop(&[ORDERS, ("models/t.sql", &table("select id, amount / 3 as part, id as code, amount as day"))]);
    let pad = Pad::alone(dir.path()).unwrap();
    deploy(&pad);
    // The same numbers, but one of them as text. And a date, which can't be compared with a number.
    write(
        dir.path(),
        "models/t.sql",
        &table("select id, (amount / 3)::varchar as part, id::hugeint as code, if(id = 1, date '2026-01-01', null) as day"),
    );
    let state = rehearse(&pad);
    let t = cargo(&state, "main.t");
    assert_eq!(t.retyped.iter().map(|[name, ..]| name.as_str()).collect::<Vec<_>>(), ["part", "code", "day"]);
    assert_eq!((t.arriving, t.leaving, t.values.len()), (Some(3), Some(3), 0), "{t:?}");
    let rows = pad.examples(&state.id, &t.node).unwrap();
    assert_eq!((rows.before.rows.len(), rows.now.rows.len()), (3, 3));

    write(dir.path(), "models/t.sql", &table("select id, (amount / 3)::varchar as part, id::hugeint as code, amount as day"));
    let state = rehearse(&pad);
    let t = cargo(&state, "main.t");
    assert_eq!((t.change, t.arriving, t.leaving), (Change::Changed, Some(0), Some(0)), "{t:?}");
}

#[test]
fn whoever_hears_that_it_is_ready_can_go_on() {
    let dir = shop(&[ORDERS]);
    let pad = Arc::new(Pad::alone(dir.path()).unwrap());
    let mut events = pad.subscribe();
    let listener = pad.clone();
    let next = thread::spawn(move || {
        loop {
            let event: serde_json::Value = serde_json::from_str(&events.blocking_recv().unwrap()).unwrap();
            if event["pad"]["stage"] == "ready" {
                let shift = listener.start().expect("nobody is busy any more");
                return listener.launch(shift, event["pad"]["id"].as_str().unwrap(), "prod").unwrap();
            }
        }
    });
    let state = rehearse(&pad);
    // What someone else did by then doesn't change how this one ended.
    assert_eq!((state.stage, state.cargo.len()), (Stage::Ready, 1));
    assert_eq!(next.join().unwrap().id, state.id);
}

#[test]
fn a_release_that_never_arrived_is_not_mistaken_for_the_live_one() {
    let dir = shop(&[ORDERS, TOTAL]);
    let pad = Pad::alone(dir.path()).unwrap();
    let id = deploy(&pad).id;
    // The computer lost its power right before the end, and the next release got the same number.
    let releases = dir.path().join(".gremlin/releases");
    let another = "-- another version\n{{ config(materialized='table') }} select sum(amount) as total from {{ ref('orders') }}";
    for name in ["0000000000000000", "ffffffffffffffff"] {
        let (from, to) = (releases.join(&id), releases.join(name));
        for file in ["release.json", "project/dbt_project.yml", "project/seeds/orders.csv"] {
            fs::create_dir_all(to.join(file).parent().unwrap()).unwrap();
            fs::copy(from.join(file), to.join(file)).unwrap();
        }
        write(&to, "project/models/total.sql", another);
    }
    assert_eq!(rehearse(&pad).stage, Stage::Settled);
    write(dir.path(), "models/total.sql", another);
    let state = rehearse(&pad);
    assert_eq!((state.stage, state.changes()), (Stage::Ready, false));
}

#[test]
fn a_profile_can_get_another_name() {
    let dir = shop(&[ORDERS]);
    let pad = Pad::alone(dir.path()).unwrap();
    deploy(&pad);
    write(dir.path(), "dbt_project.yml", "name: shop\nprofile: store\n");
    write(dir.path(), "profiles.yml", &TARGETS.replace("shop: {", "store: {"));
    let refresh = pad.refresh(pad.start().unwrap(), "prod").unwrap_err().to_string();
    assert!(refresh.contains("shop") && refresh.contains("profile"), "{refresh}");
    assert_eq!(pad.history("prod").unwrap().len(), 1);
    undo(&pad, 1).unwrap();
    assert!(everything(&dir).is_empty());
}

#[test]
fn someone_elses_changes_are_never_overwritten() {
    let dir = shop(&[ORDERS, TOTAL]);
    let pad = Pad::alone(dir.path()).unwrap();
    deploy(&pad);

    // Between looking and confirming.
    write(dir.path(), "seeds/orders.csv", "id,amount\n1,100\n");
    let state = rehearse(&pad);
    assert_eq!(cargo(&state, "main.total").values, ["total"]);
    change(&dir, "UPDATE total SET total = 61");
    let error = format!("{:#}", pad.launch(pad.start().unwrap(), &state.id, "prod").unwrap_err());
    assert!(error.contains("main.total changed after this rehearsal"), "{error}");
    assert_eq!((ask(&dir, "FROM total"), pad.state().stage), (vec!["61".to_string()], Stage::Blocked));

    // The same rows in another order, or only a comment, is a change as well.
    for sql in ["CREATE OR REPLACE TABLE orders AS FROM orders ORDER BY id DESC", "COMMENT ON TABLE orders IS 'x'", "DROP TABLE orders"] {
        let state = rehearse(&pad);
        change(&dir, sql);
        let error = format!("{:#}", pad.launch(pad.start().unwrap(), &state.id, "prod").unwrap_err());
        assert!(error.contains("main.orders changed after this rehearsal"), "{sql}: {error}");
    }

    // After the release.
    deploy(&pad);
    change(&dir, "INSERT INTO orders VALUES (9, 9)");
    let error = undo(&pad, 2).unwrap_err().to_string();
    assert!(error.contains("Something else changed main.orders since release 2"), "{error}");
    assert_eq!(ask(&dir, "SELECT count(*) FROM orders"), ["2"]);
    change(&dir, "DELETE FROM orders WHERE id = 9");
    undo(&pad, 2).unwrap();
    assert_eq!(ask(&dir, "FROM total"), ["61"]);
    // Whoever looked at the list before that sees another number.
    assert!(undo(&pad, 2).unwrap_err().to_string().contains("isn't the last one any more"));

    // A view can also give its columns names before its query starts.
    write(dir.path(), BIG.0, BIG.1);
    let number = deploy(&pad).number;
    let sql = ask(&dir, "SELECT sql FROM duckdb_views() WHERE view_name = 'big'").remove(0);
    let theirs = sql.replacen("VIEW big AS", "VIEW big (nr, price) AS", 1).replacen("CREATE", "CREATE OR REPLACE", 1);
    change(&dir, &theirs);
    assert_eq!(ask(&dir, "SELECT price FROM big"), ["100"]);
    let error = undo(&pad, number).unwrap_err().to_string();
    assert!(error.contains("Something else changed main.big"), "{error}");
}

#[test]
fn the_project_has_to_be_the_one_that_was_rehearsed() {
    let dir = shop(&[ORDERS, TOTAL]);
    let pad = Pad::alone(dir.path()).unwrap();
    let launch = |state: &State| format!("{:#}", pad.launch(pad.start().unwrap(), &state.id, "prod").unwrap_err());
    let state = rehearse(&pad);
    write(dir.path(), "seeds/orders.csv", "id,amount\n1,10\n2,20\n3,31\n");
    assert!(launch(&state).contains("The project changed after this rehearsal"));
    let state = rehearse(&pad);
    pad.project_changed();
    assert_eq!(pad.state().stage, Stage::Ready, "nothing did");
    write(dir.path(), "models/more.sql", "select 1 as x");
    pad.project_changed();
    assert_eq!(pad.state().stage, Stage::Blocked);
    assert!(pad.state().problems[0].contains("The project changed after this rehearsal"));
    assert!(launch(&state).contains("isn't there any more"));
    let state = rehearse(&pad);
    write(dir.path(), "profiles.yml", &TARGETS.replace("live.duckdb", "other.duckdb"));
    assert!(launch(&state).contains("The project changed after this rehearsal"));
    assert!(!dir.path().join("live.duckdb").exists() && !dir.path().join("other.duckdb").exists());
}

#[test]
fn a_red_light_keeps_a_release_in() {
    let checks = |severity: &str| {
        format!("models: [{{name: big, columns: [{{name: amount, data_tests: [{{unique: {{config: {{severity: {severity}}}}}}}]}}]}}]\n")
    };
    let dir = shop(&[("seeds/orders.csv", "id,amount\n1,20\n2,20\n"), TOTAL, BIG, ("models/s.yml", &checks("error"))]);
    let pad = Pad::alone(dir.path()).unwrap();
    let state = rehearse(&pad);
    assert_eq!((state.stage, state.problems.as_slice()), (Stage::Blocked, &["big: unique on amount found 1 bad rows.".to_string()][..]));
    assert!(pad.launch(pad.start().unwrap(), &state.id, "prod").is_err());

    write(dir.path(), "models/s.yml", &checks("warn"));
    let state = rehearse(&pad);
    assert_eq!((state.stage, state.notes.as_slice()), (Stage::Ready, &["big: unique on amount found 1 bad rows.".to_string()][..]));

    write(dir.path(), "models/broken.sql", "select nope from {{ ref('orders') }}");
    let state = rehearse(&pad);
    assert_eq!(state.stage, Stage::Blocked);
    assert!(state.problems[0].starts_with("broken can't be built."), "{:?}", state.problems);

    // Only the one next to dbt_project.yml has passwords in it. To dbt, this is a file like any other.
    fs::remove_file(dir.path().join("models/broken.sql")).unwrap();
    write(
        dir.path(),
        "models/profiles.yml",
        "models: [{name: total, columns: [{name: total, data_tests: [{accepted_values: {values: [1]}}]}]}]\n",
    );
    let state = rehearse(&pad);
    assert_eq!(
        (state.stage, state.problems.as_slice()),
        (Stage::Blocked, &["total: accepted_values on total found 1 bad rows.".to_string()][..])
    );
    assert!(!dir.path().join("live.duckdb").exists());
}

#[test]
fn what_keeps_a_release_in_can_be_followed_back() {
    // The raw data of production isn't what's in the workshop.
    let site = "version: 2\nsources: [{name: raw, schema: main, tables: [{name: orders}]}]\nmodels:\n  - name: paid\n    columns:\n      \
                - {name: amount, data_tests: [not_null]}\n";
    let dir = shop(&[("models/paid.sql", "select id, amount from {{ source('raw', 'orders') }}"), ("models/schema.yml", site)]);
    let orders = "create table orders (id int, amount int); insert into orders values (1, 5)";
    change(&dir, &format!("{orders}, (2, null)"));
    Connection::open(dir.path().join("shop.duckdb")).unwrap().execute_batch(orders).unwrap();
    let engine = Arc::new(Engine::open(dir.path()).unwrap());
    run(&engine, RunRequest::default());
    let pad = Pad::beside(&engine);
    assert_eq!(rehearse(&pad).stage, Stage::Blocked);

    assert!(engine.trail(None).unwrap().is_none());
    let release = pad.release().unwrap();
    let trail = release.engine.trail(None).unwrap().unwrap();
    assert_eq!((trail.what.as_str(), trail.place.as_str(), trail.edited), ("not_null on paid.amount", "raw.orders", false));
    assert_eq!(trail.rows.as_ref().unwrap().rows, [[Some("2".to_string()), None]]);
    // Whoever tries to fix that has other raw data.
    assert!(trail.task(Some("prod")).contains("That's in a release for prod, so with the raw data there."));
    assert!(!trail.task(None).contains("release for"));
}

#[test]
fn what_gremlin_cannot_do_keeps_a_release_in() {
    let cases = [
        ("snapshots/s.sql", "{% snapshot s %} select 1 as id {% endsnapshot %}", "snapshot"),
        ("models/py.py", "def model(dbt, session): return None", "py"),
        ("packages.yml", "packages: [{package: dbt-labs/dbt_utils, version: 1.0.0}]", "packages"),
        ("models/hook.sql", "{{ config(post_hook='grant select on {{ this }} to someone') }} select 1 as x", "hook"),
        (
            "models/c.yml",
            "models: [{name: total, config: {contract: {enforced: true}}, columns: [{name: total, data_type: hugeint}]}]",
            "contract",
        ),
        ("models/i.sql", "{{ config(materialized='table', indexes=[{'columns': ['x']}]) }} select 1 as x", "indexes"),
        // Its database has another name in a rehearsal, and that may never end up in production.
        ("models/n.sql", "select '{{ this }}' as made_by", "uses the name of its database as text"),
        ("models/n.sql", "select current_database() as x", "uses the name of its database as text"),
        ("models/n.sql", "{% if target.database == 'live' %} select 1 as x {% else %} select 2 as x {% endif %}", "does something else"),
        ("models/n.sql", "select '{{ this | upper }}' as made_by", "does something else"),
        ("models/n.sql", "{{ config(alias='n_' ~ target.database) }} select 1 as x", "does something else"),
        ("models/n.sql", "{{ config(schema=target.database) }} select 1 as x", "does something else"),
        ("models/n.sql", "select count(*) as n from information_schema.tables", "looks up what's in its database"),
        ("models/n.sql", "select count(*) as n from duckdb_tables()", "looks up what's in its database"),
        ("models/n.sql", "select current_catalog as x", "uses the name of its database as text"),
        ("models/n.sql", "select * from query('select current_database() as x')", "makes a query out of text"),
        // Another target has this one, and someone may be looking at it right now.
        ("models/n.sql", "select * from shop.main.orders", "reads shop.main.orders, and a rehearsal can't tell where that is"),
        ("models/n.sql", "select (select max(id) from shop.orders) as x", "reads shop.orders, and a rehearsal can't tell where that is"),
        (
            "models/n.sql",
            "select * from {{ target.database }}.raw.visits",
            "reads live.raw.visits, and a rehearsal can't tell where that is",
        ),
        // dbt would find the new one there.
        ("models/n.sql", "select o.id from {{ ref('orders') }} o join live.main.orders l using (id)", "reads main.orders by its full name"),
        (
            "models/n.sql",
            "{{ config(materialized='table') }} select x.total from {{ ref('orders') }}, live.\"Total\" x",
            "reads main.total by its full name",
        ),
        (
            "tests/t.sql",
            "-- depends_on: {{ ref('orders') }}\nselect * from live.main.orders where id is null",
            "reads main.orders by its full name",
        ),
        ("models/v.yml", "models: [{name: old, versions: [{v: 1}, {v: 2}]}]", "versions of models"),
        // When DuckDB writes down a view, it leaves out the name of the database, and these are about something else.
        (
            "models/n.sql",
            "with live as (select {'a': 1} as s) select live.s.a from live, (select {'a': 2} as s) x",
            "says live.s.a. when duckdb writes down a view, it leaves out live",
        ),
        (
            "models/n.sql",
            "select {{ ref('orders') }}.id, live.a.b from {{ ref('orders') }}, (select {'a': {'b': 1}} as live, {'b': 2} as a)",
            "says live.a.b. when duckdb",
        ),
        ("models/n.sql", "select LIVE.a.abs() as x from (select {'a': -1} as live, -2 as a)", "says live.a.abs. when duckdb"),
        ("models/n.sql", "with visits as (select 1 as id) select * from live.visits", "make it live.main.visits."),
        ("models/n.sql", "select * from live.live.orders", "reads from the schema live, but there's a database with that name too"),
        (
            "models/n.sql",
            "{{ config(materialized='table') }} pivot (select id, '{{ this }}' as n from {{ ref('orders') }}) on id using max(n)",
            "uses the name of its database as text",
        ),
    ];
    for (file, text, word) in cases {
        let dir = shop(&[ORDERS, TOTAL, (file, text)]);
        let pad = Pad::alone(dir.path()).unwrap();
        match pad.rehearse(pad.start().unwrap(), &wish(), What::Deploy) {
            Ok(state) => {
                assert_eq!(state.stage, Stage::Blocked, "{file}");
                assert!(state.problems.iter().any(|problem| problem.to_lowercase().contains(word)), "{file}: {:?}", state.problems);
            }
            Err(error) => assert!(error.to_string().to_lowercase().contains(word), "{file}: {error}"),
        }
        assert!(!dir.path().join("live.duckdb").exists());
    }
    // As the name of a database it's fine, also in a comment.
    let pivot = "{{ config(materialized='table') }} pivot {{ ref('orders') }} on id using sum(amount)";
    let fine = "-- {{ this }}\nselect {{ ref('orders') }}.id as gremlin from {{ ref('orders') }} union all select x from (values (1)) t(x)";
    // While a table is being built, its own name still means the old one. In dbt too.
    let again = "{{ config(materialized='incremental') }} select 1 as x
        {% if is_incremental() %} union all select max(x) + 1 from live.main.again {% endif %}";
    let files = [ORDERS, ("models/pivot.sql", pivot), ("models/fine.sql", fine), ("models/again.sql", again)];
    let state = rehearse(&Pad::alone(shop(&files).path()).unwrap());
    assert_eq!((state.stage, state.problems), (Stage::Ready, Vec::new()));
    // A table that can't be saved can't be put back either.
    let dir = shop(&[ORDERS]);
    change(&dir, "CREATE TABLE k(id INTEGER PRIMARY KEY); CREATE TABLE orders(id INTEGER REFERENCES k(id))");
    let state = rehearse(&Pad::alone(dir.path()).unwrap());
    assert_eq!(state.stage, Stage::Blocked);
    assert!(state.problems[0].contains("couldn't be undone") && state.problems[0].contains("main.orders"), "{:?}", state.problems);
}

#[test]
fn a_full_name_is_fine_until_it_means_the_old_table() {
    let by_name = "{{ config(materialized='table') }} select count(*) as n from live.main.big -- {{ ref('orders') }}";
    let dir = shop(&[ORDERS, TOTAL, BIG]);
    let pad = Pad::alone(dir.path()).unwrap();
    deploy(&pad);
    write(dir.path(), "models/counted.sql", by_name);
    deploy(&pad);
    assert_eq!(ask(&dir, "FROM counted"), ["2"]);
    // The view stays the same, but it doesn't show the same any more.
    write(dir.path(), "seeds/orders.csv", "id,amount\n1,10\n2,20\n");
    let state = rehearse(&pad);
    assert_eq!((state.stage, cargo(&state, "main.big").change), (Stage::Blocked, Change::Same));
    assert_eq!(
        state.problems,
        [
            "counted reads main.big by its full name, so this rehearsal used the one from before this release. Use ref() for what this project makes."
        ]
    );
}

#[test]
fn a_release_is_made_from_production_and_not_from_the_workshop() {
    let dir = shop(&[
        ("models/sources.yml", "sources: [{name: raw, database: '{{ target.database }}', tables: [{name: visits}]}]\n"),
        ("models/seen.sql", "{{ config(materialized='table') }} select count(*) as n from {{ source('raw', 'visits') }}"),
        ("models/secret.sql", "{{ config(materialized='table') }} select 'from the workshop' as x"),
    ]);
    Connection::open(dir.path().join("shop.duckdb"))
        .unwrap()
        .execute_batch("CREATE SCHEMA raw; CREATE TABLE raw.visits AS FROM range(2)")
        .unwrap();
    change(&dir, "CREATE SCHEMA raw; CREATE TABLE raw.visits AS FROM range(5)");
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    assert_eq!(engine.rows("model.seen", 9).unwrap().rows, [[Some("2".to_string())]]);
    let pad = Pad::beside(&engine);
    let state = rehearse(&pad);
    assert_eq!(state.problems, [""; 0]);
    let release = pad.release().unwrap();
    assert_eq!(release.engine.rows("model.seen", 9).unwrap().rows, [[Some("5".to_string())]]);
    // Both are there at the same time, each with its own rows.
    assert_eq!(engine.rows("model.seen", 9).unwrap().rows, [[Some("2".to_string())]]);
    drop(release);

    // The workshop has this table. Production doesn't, so there it wouldn't work.
    fs::remove_file(dir.path().join("models/secret.sql")).unwrap();
    write(dir.path(), "models/cheat.sql", "{{ config(materialized='table') }} select * from main.secret");
    let state = rehearse(&pad);
    assert_eq!(state.stage, Stage::Blocked);
    assert!(state.problems[0].starts_with("cheat can't be built."), "{:?}", state.problems);
    // And the workshop can't run in the meantime.
    let shift = pad.start().unwrap();
    assert!(engine.plan(&RunRequest::default()).err().unwrap().to_string().contains("busy with a release"));
    drop(shift);
    run(&engine, RunRequest::default());
}

const HISTORY: &str = "{{ config(materialized='incremental', unique_key='id') }} select * from {{ source('raw', 'events') }}
    {% if is_incremental() %} where id > (select max(id) from {{ this }}) {% endif %}";

/// A project that reads raw data in production.
fn events() -> TempDir {
    let dir = shop(&[
        ("models/sources.yml", "sources: [{name: raw, database: live, tables: [{name: events}]}]\n"),
        ("models/history.sql", HISTORY),
        ("models/last.sql", "select max(id) as id from {{ ref('history') }}"),
    ]);
    change(&dir, "CREATE SCHEMA raw; CREATE TABLE raw.events AS SELECT i AS id, 'old' AS word FROM range(3) r(i)");
    dir
}

#[test]
fn a_refresh_goes_on_with_what_was_confirmed_last() {
    let dir = events();
    let pad = Pad::alone(dir.path()).unwrap();
    let refresh = |pad: &Pad| pad.refresh(pad.start().unwrap(), "prod");
    let error = refresh(&pad).unwrap_err().to_string();
    assert!(error.contains("Nothing was released to prod from here yet"), "{error}");
    deploy(&pad);

    // Rows that were already there keep what they had. New rows are added.
    change(&dir, "UPDATE raw.events SET word = 'new'; INSERT INTO raw.events VALUES (3, 'new')");
    // Nobody confirmed these, whatever they are.
    write(dir.path(), "models/history.sql", "this isn't even {{ sql");
    write(dir.path(), "dbt_project.yml", "name: [");
    let (state, entry) = refresh(&pad).unwrap();
    assert_eq!((state.stage, state.from, state.what), (Stage::Ready, Some(1), What::Refresh));
    let entry = entry.unwrap();
    assert_eq!(
        (entry.number, entry.version, entry.what, entry.tables.as_slice()),
        (2, 1, What::Refresh, &["main.history".to_string()][..])
    );
    assert_eq!(ask(&dir, "FROM history ORDER BY id"), ["0|old", "1|old", "2|old", "3|new"]);
    assert_eq!(ask(&dir, "FROM last"), ["3"]);
    // Nothing new, so nothing happens.
    assert!(refresh(&pad).unwrap().1.is_none());
    assert_eq!(ask(&dir, "SELECT count(*) FROM gremlin.releases"), ["2"]);

    // The next version, and then back to the one before it.
    write(dir.path(), "dbt_project.yml", "name: shop\nprofile: shop\n");
    write(dir.path(), "models/history.sql", &HISTORY.replace("select * from", "select id, upper(word) as word from"));
    assert_eq!(deploy(&pad).version, 3);
    change(&dir, "INSERT INTO raw.events VALUES (4, 'newer')");
    assert_eq!(refresh(&pad).unwrap().1.unwrap().version, 3);
    assert_eq!(ask(&dir, "FROM history WHERE id > 2 ORDER BY id"), ["3|new", "4|NEWER"]);
    undo(&pad, 4).unwrap();
    undo(&pad, 3).unwrap();
    let entry = refresh(&pad).unwrap().1.unwrap();
    assert_eq!((entry.version, ask(&dir, "FROM history WHERE id > 2 ORDER BY id")), (1, vec!["3|new".into(), "4|newer".into()]));

    // An older version by its number, even when that was a refresh.
    let from = Wish { from: Some(4), ..wish() };
    let state = pad.rehearse(pad.start().unwrap(), &from, What::Deploy).unwrap();
    assert_eq!((state.from, state.live.unwrap().number), (Some(3), 7));
    let from = Wish { from: Some(5), ..wish() };
    let error = pad.rehearse(pad.start().unwrap(), &from, What::Deploy).unwrap_err().to_string();
    assert!(error.contains("There is no release 5 of shop in prod"), "{error}");
}

#[test]
fn undoing_refreshes_leaves_one_to_go_on_with() {
    let dir = events();
    let pad = Pad::alone(dir.path()).unwrap();
    deploy(&pad);
    let refresh = || pad.refresh(pad.start().unwrap(), "prod").unwrap().1.unwrap();
    for id in 3..=6 {
        change(&dir, &format!("INSERT INTO raw.events VALUES ({id}, 'new')"));
        assert_eq!(refresh().number, id - 1);
    }
    // That's as many as Gremlin keeps the old tables of.
    for number in [5, 4, 3] {
        undo(&pad, number).unwrap();
    }
    assert_eq!(ask(&dir, "FROM last"), ["3"]);
    assert_eq!((refresh().version, ask(&dir, "FROM last")), (1, vec!["6".to_string()]));
}

#[test]
fn a_failing_check_stops_a_refresh() {
    let dir = events();
    write(dir.path(), "models/s.yml", "models: [{name: history, columns: [{name: word, data_tests: [not_null]}]}]\n");
    let pad = Pad::alone(dir.path()).unwrap();
    deploy(&pad);
    change(&dir, "INSERT INTO raw.events VALUES (3, NULL)");
    let (state, entry) = pad.refresh(pad.start().unwrap(), "prod").unwrap();
    assert_eq!((state.stage, entry.is_none()), (Stage::Blocked, true));
    assert_eq!(state.problems, ["history: not_null on word found 1 bad rows."]);
    assert_eq!(ask(&dir, "SELECT count(*) FROM history"), ["3"]);
}

#[test]
fn a_refresh_only_writes_where_the_release_did() {
    let dir = shop(&[ORDERS, TOTAL]);
    let pad = Pad::alone(dir.path()).unwrap();
    deploy(&pad);
    change(&dir, "CREATE SCHEMA other; CREATE TABLE other.total AS SELECT 'mine' AS x");
    write(dir.path(), "profiles.yml", &TARGETS.replace("path: live.duckdb", "path: live.duckdb, schema: other"));
    let (state, entry) = pad.refresh(pad.start().unwrap(), "prod").unwrap();
    assert_eq!((state.stage, entry.is_none()), (Stage::Blocked, true));
    assert!(state.problems[0].contains("other.orders, other.total instead of main.orders, main.total"), "{:?}", state.problems);
    assert_eq!(ask(&dir, "FROM other.total"), ["mine"]);
    // Someone who looks at it first can still do that.
    let from = Wish { from: Some(1), ..wish() };
    let state = pad.rehearse(pad.start().unwrap(), &from, What::Deploy).unwrap();
    assert_eq!(cargo(&state, "other.total").change, Change::Changed);
    pad.launch(pad.start().unwrap(), &state.id, "prod").unwrap();
    // From then on, that's where a refresh goes. The files are still those of the first release.
    let (state, entry) = pad.refresh(pad.start().unwrap(), "prod").unwrap();
    assert_eq!((state.stage, state.problems, entry.is_none()), (Stage::Settled, Vec::new(), true));
    write(dir.path(), "profiles.yml", TARGETS);
    let (state, _) = pad.refresh(pad.start().unwrap(), "prod").unwrap();
    assert_eq!(state.stage, Stage::Blocked);
    assert!(state.problems[0].contains("main.orders, main.total instead of other.orders, other.total"), "{:?}", state.problems);
    assert!(state.problems[0].contains("is different than in release 2"), "{:?}", state.problems);
    undo(&pad, 2).unwrap();

    // A copy of production has the same list of releases, but nobody ever released anything there.
    pad.discard();
    fs::copy(dir.path().join("live.duckdb"), dir.path().join("copy.duckdb")).unwrap();
    write(dir.path(), "profiles.yml", &TARGETS.replace("path: live.duckdb", "path: copy.duckdb"));
    let (state, entry) = pad.refresh(pad.start().unwrap(), "prod").unwrap();
    assert_eq!((state.stage, entry.is_none()), (Stage::Blocked, true));
    let problem = &state.problems[0];
    assert!(problem.contains("This would now go to") && problem.contains("copy.duckdb instead of"), "{problem}");
    // A dot in a name doesn't make it another table.
    let [one, other] = [("a.b", "c"), ("a", "b.c")].map(|(schema, name)| production::title(&Relation::table("live", schema, name)));
    assert_eq!((one.as_str(), other.as_str()), ("\"a.b\".c", "a.\"b.c\""));
}

#[test]
fn saved_tables_have_to_be_the_same_file_after_an_update_of_duckdb() {
    let dir = shop(&[ORDERS]);
    let pad = Pad::alone(dir.path()).unwrap();
    deploy(&pad);
    write(dir.path(), "seeds/orders.csv", "id,amount\n1,1\n");
    let saved = dir.path().join(".gremlin/releases").join(deploy(&pad).id);
    let mut record = production::Record::read(&saved).unwrap();
    record.duckdb = "v0.1".into();
    record.write(&saved).unwrap();
    change(&dir, &format!("UPDATE gremlin.releases SET undo_hash = '{}' WHERE number = 2", record.hash().unwrap()));

    let (file, copy) = (saved.join("before.duckdb"), dir.path().join("copy"));
    fs::copy(&file, &copy).unwrap();
    // As many rows and the same columns.
    Connection::open(&file).unwrap().execute_batch("UPDATE orders SET amount = 99; CHECKPOINT").unwrap();
    let error = format!("{:#}", undo(&pad, 2).unwrap_err());
    assert!(error.contains("Production stays the way it is") && error.contains("Something changed"), "{error}");
    assert_eq!(ask(&dir, "FROM orders"), ["1|1"]);
    fs::copy(&copy, &file).unwrap();
    undo(&pad, 2).unwrap();
    assert_eq!(ask(&dir, "FROM orders"), ["1|10", "2|20", "3|30"]);
}

#[test]
fn a_release_can_still_be_undone_after_an_update_of_gremlin() {
    // These may never change: they're in the production databases of others. The first record is from before
    // Gremlin knew about the file with saved tables, and the second one from a version that knows more.
    let cases = [
        (r#""file": "/shop/live.duckdb""#, "b7d704fc0b2fd88d3ec89e6b6aa141fa9c0864f2a9bfd6c20a4906dbd12bd2d7"),
        (
            r#""made in": {"later": true, "by": 2}, "saved": null, "file": "/shop/live.duckdb""#,
            "9ebb82398356e794d036161ae36e8f2d3cf75bd29a4d77caae000a59e3734278",
        ),
    ];
    let dir = TempDir::new().unwrap();
    for (parts, hash) in cases {
        let entry = Entry { undo_hash: Some(hash.into()), ..Entry::default() };
        let text = format!(
            r#"{{"entry": {}, {parts}, "duckdb": "v2.0.1", "makes": ["main.orders"], "changed": [], "schemas": ["extra"]}}"#,
            serde_json::to_string(&entry).unwrap()
        );
        write(dir.path(), "release.json", &text);
        let record = production::Record::of(&entry, dir.path()).unwrap();
        assert_eq!((record.makes, record.saved), (vec!["main.orders".to_string()], None));
        write(dir.path(), "release.json", &text.replace("extra", "other"));
        assert!(production::Record::of(&entry, dir.path()).unwrap_err().to_string().contains("can't trust it"));
    }
}

#[test]
fn a_view_that_stopped_working_is_no_part_of_a_release() {
    let dir = events();
    write(dir.path(), "models/words.sql", "select word from {{ source('raw', 'events') }}");
    write(dir.path(), "seeds/orders.csv", "id\n1\n");
    write(dir.path(), "models/zoo.sql", "{{ config(materialized='table') }} select 1 as animals");
    let pad = Pad::alone(dir.path()).unwrap();
    deploy(&pad);
    // While it works, it can be another one, and then this one again.
    let before = everything(&dir);
    write(dir.path(), "models/words.sql", "select upper(word) as word from {{ source('raw', 'events') }}");
    deploy(&pad);
    undo(&pad, 2).unwrap();
    assert_eq!(everything(&dir), before);
    write(dir.path(), "models/words.sql", "select word from {{ source('raw', 'events') }}");
    write(dir.path(), "seeds/orders.csv", "id\n2\n");
    let state = rehearse(&pad);
    assert_eq!(cargo(&state, "main.words").change, Change::Same);
    change(&dir, "ALTER TABLE raw.events RENAME TO gone");
    let error = format!("{:#}", pad.launch(pad.start().unwrap(), &state.id, "prod").unwrap_err());
    assert!(error.contains("main.words changed after this rehearsal"), "{error}");
    assert_eq!((ask(&dir, "FROM orders"), pad.state().stage), (vec!["1".to_string()], Stage::Blocked));

    // The same for a file that's gone, but for that kind of error, DuckDB also ends the transaction.
    change(&dir, "ALTER TABLE raw.gone RENAME TO events");
    write(dir.path(), "words.csv", "word\nhello\n");
    let query = format!("select word from read_csv('{}')", dir.path().join("words.csv").display());
    write(dir.path(), "models/words.sql", &query);
    deploy(&pad);
    write(dir.path(), "seeds/orders.csv", "id\n3\n");
    let state = rehearse(&pad);
    fs::remove_file(dir.path().join("words.csv")).unwrap();
    let error = format!("{:#}", pad.launch(pad.start().unwrap(), &state.id, "prod").unwrap_err());
    assert!(error.contains("main.words changed after this rehearsal"), "{error}");
    assert_eq!(ask(&dir, "FROM orders"), ["2"]);
}

#[test]
fn a_view_is_the_same_however_the_file_remembers_it() {
    // An older file remembers "text" as VARCHAR, "1e3" as a cast, and "materialized" not at all.
    let view = "with o as materialized (select id::text as id, amount::numeric(9, 1) * 1e3 as amount from {{ ref('orders') }})
        select *, ('2026-01-0' || id)::date as day, list_transform([1, 2], lambda x: x + 1) as l from o";
    for new_file in [true, false] {
        let dir = shop(&[ORDERS, ("models/v.sql", view), ("models/w.sql", "select id::int4 as id, day from {{ ref('v') }}")]);
        if !new_file {
            change(&dir, "CREATE TABLE mine (i INT)");
        }
        let pad = Pad::alone(dir.path()).unwrap();
        deploy(&pad);
        let format = ask(&dir, "SELECT tags['storage_version'] FROM duckdb_databases() WHERE database_name = 'live'");
        assert_eq!(format[0].starts_with(OLD_FORMAT), new_file, "{format:?}");
        // The version is the same, and so is everything in it.
        assert_eq!(rehearse(&pad).stage, Stage::Settled);
        let before = everything(&dir);

        write(dir.path(), "models/v.sql", &view.replace("::text", "::varchar").replace("x + 1", "x + 2"));
        let state = rehearse(&pad);
        assert_eq!((cargo(&state, "main.v").change, cargo(&state, "main.w").change), (Change::Changed, Change::Same));
        deploy(&pad);
        assert_eq!(rehearse(&pad).stage, Stage::Settled);
        undo(&pad, 2).unwrap();
        assert_eq!(everything(&dir), before);
        // What someone else did is still something else.
        change(&dir, "CREATE OR REPLACE VIEW w AS SELECT id::int8 AS id, day FROM live.main.v");
        let error = undo(&pad, 1).unwrap_err().to_string();
        assert!(error.contains("Something else changed main.w since release 1"), "{error}");
        change(&dir, "CREATE OR REPLACE VIEW w AS SELECT id::int4 AS id, day FROM live.main.v");
        undo(&pad, 1).unwrap();
        assert_eq!(ask(&dir, "SELECT count(*) FROM duckdb_views() WHERE NOT internal"), ["0"]);
    }
}

#[test]
fn a_view_can_use_full_names_everywhere() {
    let views = [
        ("deep", "select {{ source('raw', 'events') }}.body.what, {{ source('raw', 'events') }}.id from {{ source('raw', 'events') }}"),
        ("own", "select {{ ref('facts') }}.body.at.day, {{ ref('facts') }}.id from {{ ref('facts') }}"),
        ("hand", "select live.visits.id, live.main.visits.id as again from live.main.visits"),
        ("rest", "select * exclude ({{ ref('facts') }}.id) from {{ ref('facts') }}"),
        ("nom", "select * rename ({{ source('raw', 'events') }}.id as nr) from {{ source('raw', 'events') }}"),
        ("tools", "select live.main.plus(id) as x, 'a'::live.main.mood as y from {{ ref('facts') }}"),
        (
            "inner",
            "select id, (select max(live.raw.events.id) from live.raw.events where live.raw.events.id = f.id) as m from {{ ref('facts') }} f",
        ),
        ("called", "with live as (select id, body from {{ ref('facts') }}) select live.id, live.body.what, live.id.abs() as pos from live"),
        // DuckDB calls these after what they ask for, and in a view it leaves out the name of the database there too.
        ("nameless", "select max({{ ref('facts') }}.id), (select min(id) from {{ ref('facts') }}) from {{ ref('facts') }}"),
        ("largest", "{{ config(materialized='table') }} select max({{ source('raw', 'events') }}.id) from {{ source('raw', 'events') }}"),
        ("brief", "select id from {{ target.database }}.facts -- {{ ref('facts') }}"),
        // It keeps its rows, so nobody writes down this query.
        ("short", "{{ config(materialized='table') }} select id from {{ target.database }}.facts -- {{ ref('facts') }}"),
    ];
    for format in ["v1.0.0", "v1.4.0", "v2.0.0"] {
        let dir = shop(&[
            ("models/sources.yml", "sources: [{name: raw, tables: [{name: events}]}]\n"),
            ("models/facts.sql", "{{ config(materialized='table') }} select * from {{ source('raw', 'events') }}"),
        ]);
        views.iter().for_each(|(name, sql)| write(dir.path(), &format!("models/{name}.sql"), sql));
        let make = format!("ATTACH '{}' AS live (STORAGE_VERSION '{format}'); USE live", dir.path().join("live.duckdb").display());
        let raw = "CREATE SCHEMA raw; CREATE TABLE raw.events AS SELECT 1 AS id, {'what': 'push', 'at': {'day': 'monday'}} AS body;
            CREATE TABLE visits AS SELECT 5 AS id; CREATE MACRO plus(x) AS x + 1; CREATE TYPE mood AS ENUM ('a', 'b')";
        Connection::open_in_memory().unwrap().execute_batch(&format!("{make}; {raw}")).unwrap();
        let before = everything(&dir);
        let pad = Pad::alone(dir.path()).unwrap();
        assert_eq!(deploy(&pad).tables.len(), views.len() + 1);
        assert_eq!(ask(&dir, "SELECT x, y, day, again, short.id FROM tools, own, hand, short"), ["2|a|monday|5|1"]);
        let state = rehearse(&pad);
        let other: Vec<&str> = state.cargo.iter().filter(|c| c.change != Change::Same).map(|c| c.name.as_str()).collect();
        assert_eq!((state.stage, other), (Stage::Settled, vec![]), "{format}");
        undo(&pad, 1).unwrap();
        assert_eq!(everything(&dir), before, "{format}");
    }
}

#[test]
fn a_column_is_not_called_after_the_rehearsal() {
    let dir = events();
    let pad = Pad::alone(dir.path()).unwrap();
    let cases = [
        ("{{ config(materialized='table') }} select max({{ ref('history') }}.id) from {{ ref('history') }}", "max(live.main.history.id)"),
        // Here it would only show in the rows.
        (
            "{{ config(materialized='incremental') }} select to_json(r) as x from (select min({{ ref('history') }}.id) from {{ ref('history') }}) r",
            "min(live.main.history.id)",
        ),
        (
            "{{ config(materialized='incremental') }} select 1 as x {% if is_incremental() %}, count({{ this }}.x) from {{ this }} {% endif %}",
            "count(live.main.n.x)",
        ),
        ("select (select max(id) from {{ source('raw', 'events') }}), 1 as x", "(SELECT max(id) FROM live.raw.events)"),
    ];
    for (sql, name) in cases {
        write(dir.path(), "models/n.sql", sql);
        let state = rehearse(&pad);
        assert_eq!(state.stage, Stage::Blocked, "{sql}");
        assert_eq!(state.problems.len(), 1);
        assert!(state.problems[0].contains(&format!("so DuckDB calls it {name}.")), "{:?}", state.problems);
    }
}

#[test]
fn releases_can_be_undone_one_after_the_other() {
    // Every time this view is made again from what DuckDB wrote down, that becomes a bit longer.
    let view = |last: u64| format!("select * from (values (1, 'a'), (2, 'b'), (3, 'c')) as v(id, word) where id <= {last}");
    let dir = shop(&[]);
    let pad = Pad::alone(dir.path()).unwrap();
    for number in 1..=3 {
        write(dir.path(), "models/v.sql", &view(number));
        assert_eq!(deploy(&pad).number, number);
    }
    for number in [2, 1] {
        undo(&pad, number + 1).unwrap();
        assert_eq!(ask(&dir, "SELECT max(id) FROM v"), [number.to_string()]);
        write(dir.path(), "models/v.sql", &view(number));
        assert_eq!(rehearse(&pad).cargo[0].change, Change::Same);
    }
    undo(&pad, 1).unwrap();
    assert_eq!(ask(&dir, "SELECT count(*) FROM duckdb_views() WHERE NOT internal"), ["0"]);
}

#[test]
fn an_old_file_cannot_have_everything() {
    let new = ("models/n.sql", "{{ config(materialized='table') }} select 1::variant as x");
    // DuckDB can make a new file for it.
    let dir = shop(&[ORDERS, new]);
    let pad = Pad::alone(dir.path()).unwrap();
    deploy(&pad);
    assert_eq!(ask(&dir, "FROM n"), ["1"]);
    // One that's already there is what it is.
    let dir = shop(&[ORDERS]);
    let pad = Pad::alone(dir.path()).unwrap();
    deploy(&pad);
    write(dir.path(), new.0, new.1);
    let state = rehearse(&pad);
    assert_eq!(state.stage, Stage::Blocked);
    assert!(state.problems[0].starts_with("main.n doesn't fit in the database file of production: "), "{:?}", state.problems);
}

#[test]
fn a_file_can_be_opened_again_right_away() {
    let dir = shop(&[]);
    let warehouse = Arc::new(Warehouse::without_workshop(dir.path(), dir.path()).unwrap());
    let file = dir.path().join("some.duckdb");
    let first = warehouse.annex("gremlin_draft", &file, "").unwrap();
    // Someone who lists every table looks in this file as well, and only lets go of it later.
    let other = warehouse.connect().unwrap();
    other.execute_batch("BEGIN; FROM duckdb_tables()").unwrap();
    drop(first);
    let done = thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        other.execute_batch("COMMIT").unwrap();
    });
    let start = Instant::now();
    warehouse.annex("gremlin_draft", &file, " (READ_ONLY)").unwrap();
    assert!(start.elapsed() > Duration::from_millis(200));
    done.join().unwrap();
}

#[test]
fn views_are_put_back_in_the_right_order() {
    // The names inside a query often are those of other models.
    let customers = "select amount from {{ ref('sales') }} where amount > 10";
    let sales = "with customers as (select * from {{ ref('orders') }}) select id, amount from customers";
    let days = "select id, ('2026-01-0' || id)::date as day from {{ ref('orders') }}";
    let dir = shop(&[ORDERS, ("models/customers.sql", customers), ("models/sales.sql", sales), ("models/days.sql", days)]);
    // So are those of types.
    write(dir.path(), "models/date.sql", "select day from {{ ref('days') }}");
    let pad = Pad::alone(dir.path()).unwrap();
    deploy(&pad);
    let before = everything(&dir);
    write(dir.path(), "models/date.sql", "select id from {{ ref('orders') }}");
    write(dir.path(), "models/days.sql", &days.replace("select id,", "select id + 1 as id,"));
    // In the next version, the first one doesn't need the second one any more.
    write(dir.path(), "models/customers.sql", "select amount from {{ ref('orders') }}");
    write(dir.path(), "models/sales.sql", &sales.replace("select id,", "select id + 1 as id,"));
    deploy(&pad);
    undo(&pad, 2).unwrap();
    assert_eq!(everything(&dir), before);
}

#[test]
fn questions_are_about_one_release_and_what_it_makes() {
    let dir = events();
    write(dir.path(), "models/words.sql", "{{ config(materialized='table') }} select word from {{ source('raw', 'events') }}");
    change(&dir, "CREATE TABLE events AS SELECT 'nobody asked for this' AS x");
    let pad = Pad::alone(dir.path()).unwrap();
    let old = rehearse(&pad).id;
    let id = rehearse(&pad).id;
    assert!(pad.examples(&old, "model.words").err().unwrap().to_string().contains("isn't on the launch pad any more"));
    assert!(pad.examples(&id, "source.raw.events").err().unwrap().to_string().contains("doesn't make that"));
}

#[test]
fn what_gremlin_saved_only_counts_while_nobody_touches_it() {
    let dir = shop(&[ORDERS, TOTAL]);
    let pad = Pad::alone(dir.path()).unwrap();
    let saved = dir.path().join(".gremlin/releases").join(deploy(&pad).id);
    let refresh = || pad.refresh(pad.start().unwrap(), "prod").map(|(_, entry)| entry.is_none()).map_err(|error| format!("{error:#}"));
    assert_eq!(refresh(), Ok(true));

    // Someone replaces a word in every file they can find.
    let model = saved.join("project/models/total.sql");
    let text = fs::read_to_string(&model).unwrap();
    fs::write(&model, text.replace("sum", "max")).unwrap();
    assert!(refresh().unwrap_err().contains("that's not the version that went out"));
    fs::write(&model, &text).unwrap();
    write(&saved, "project/models/extra.sql", "select 1 as x");
    assert!(refresh().unwrap_err().contains("that's not the version that went out"));
    fs::remove_file(saved.join("project/models/extra.sql")).unwrap();
    assert_eq!(refresh(), Ok(true));

    let file = saved.join("release.json");
    let text = fs::read_to_string(&file).unwrap();
    fs::write(&file, text.replace("main", "mine")).unwrap();
    assert!(refresh().unwrap_err().contains("can't trust it"));
    assert!(undo(&pad, 1).unwrap_err().to_string().contains("can't trust it"));
    fs::write(&file, &text).unwrap();
    let line = |pad: &Pad| pad.history("prod").unwrap().remove(0);
    assert!(line(&pad).undo && !line(&pad).blind);

    // Then nobody can tell whether the rows are still the same, but that doesn't have to stop anyone.
    let mut record = production::Record::read(&saved).unwrap();
    record.duckdb = "v0.1".into();
    record.write(&saved).unwrap();
    change(&dir, &format!("UPDATE gremlin.releases SET undo_hash = '{}'", record.hash().unwrap()));
    assert!(line(&pad).undo && line(&pad).blind);

    // The list is in a database that others can write in.
    write(dir.path(), "seeds/orders.csv", "id,amount\n1,1\n");
    deploy(&pad);
    change(&dir, "UPDATE gremlin.releases SET id = '/somewhere/else' WHERE number = 2");
    assert!(refresh().unwrap_err().contains("an id that isn't from Gremlin"));
    assert!(!line(&pad).undo);
}

#[test]
fn another_gremlin_can_be_first() {
    let dir = shop(&[ORDERS, TOTAL]);
    let root = dir.path().canonicalize().unwrap();
    let (one, two) = (Pad::alone(&root).unwrap(), Pad::alone(&root).unwrap());
    deploy(&one);
    // Only a check is different, so every table stays what it was.
    let check = |test: &str| {
        write(&root, "models/s.yml", &format!("models: [{{name: total, columns: [{{name: total, data_tests: [{test}]}}]}}]\n"));
    };
    check("not_null");
    let state = rehearse(&one);
    check("unique");
    assert_eq!(deploy(&two).tables.len(), 0);
    check("not_null");
    let error = format!("{:#}", one.launch(one.start().unwrap(), &state.id, "prod").unwrap_err());
    assert!(error.contains("The release that's live changed after this rehearsal"), "{error}");
    assert_eq!(one.state().stage, Stage::Blocked);

    // The first one is about to undo what it saw, and the second one puts another release on top.
    let profile = Project::profile(&Site { target: Some("prod".into()), ..Site::workshop(&root) }).unwrap();
    let entries = production::journal(&Connection::open(root.join("live.duckdb")).unwrap(), "live").unwrap();
    let releases = root.join(".gremlin/releases");
    let past = production::last(&releases, &entries, "shop", &profile).unwrap();
    write(&root, "seeds/orders.csv", "id,amount\n1,1\n");
    assert_eq!(deploy(&two).number, 3);
    let warehouse = Arc::new(Warehouse::without_workshop(&root, &root).unwrap());
    let shift = Shifts::default().start(Purpose::Release).unwrap();
    let error = production::undo(&warehouse, &profile, &past, "0123456789abcdef".into(), &shift, &|_| false).unwrap_err();
    assert!(error.to_string().contains("Release 2 isn't the last one any more"), "{error:#}");
    drop(warehouse);
    // Cleaning up with an old list leaves whatever is newer alone.
    production::forget(&releases, &entries, "shop", &profile);
    undo(&two, 3).unwrap();
    assert_eq!(ask(&dir, "FROM total"), ["60"]);
}

#[test]
fn nobody_reads_while_production_can_be_written() {
    let dir = shop(&[ORDERS]);
    change(&dir, "CREATE TABLE x (i INT)");
    let live = &[("live".to_string(), dir.path().join("live.duckdb"))];
    let warehouse = &Warehouse::without_workshop(dir.path(), dir.path()).unwrap();
    let ((opened, is_open), (enough, closing)) = (mpsc::channel(), mpsc::channel::<()>());
    // Not even someone who doesn't need production: every connection could write there now.
    let reader = warehouse.lease(&[]);
    thread::scope(|scope| {
        scope.spawn(move || {
            let lease = warehouse.unlock("live", live, OLD_FORMAT, &|_| false).unwrap();
            opened.send(()).unwrap();
            closing.recv().unwrap();
            drop(lease);
        });
        assert!(is_open.recv_timeout(Duration::from_millis(300)).is_err());
        drop(reader);
        is_open.recv_timeout(Duration::from_secs(20)).unwrap();
        assert!(warehouse.glance(&[]).err().unwrap().to_string().contains("busy with a release"));
        enough.send(()).unwrap();
        drop(warehouse.lease(live));
    });
    // Whoever waits for someone in here can stop as well. Then the others just go on.
    let reader = warehouse.glance(live).unwrap();
    let busy = |result: anyhow::Result<()>| assert!(result.unwrap_err().to_string().contains("still looking at this database"));
    busy(warehouse.unlock("live", live, OLD_FORMAT, &|_| true).map(drop));
    let other = [("live".to_string(), dir.path().join("other.duckdb"))];
    busy(warehouse.lease_patiently(&other, &|_| true).map(drop));
    let conn = warehouse.connect().unwrap();
    assert_eq!(table(&conn, "SELECT count(*)::VARCHAR FROM live.x", 1).unwrap(), [[Some("0".to_string())]]);
    drop((conn, reader));
    assert!(warehouse.glance(&other).is_ok());
}

#[test]
fn nobody_waits_for_something_that_went_wrong() {
    let dir = shop(&[ORDERS]);
    let live = [("live".to_string(), dir.path().join("live.duckdb"))];
    let warehouse = Warehouse::without_workshop(dir.path(), dir.path()).unwrap();
    let mut other = elsewhere("helper_keeps_production_open", &dir);
    assert!(BufReader::new(other.stdout.take().unwrap()).lines().any(|line| line.unwrap() == "open"));
    let heard = RefCell::new(Vec::new());
    let listen = |program: Option<&str>| {
        if program.is_some() && !heard.borrow().contains(&true) {
            // While Gremlin waits for the other program, the database becomes something else.
            fs::rename(&live[0].1, dir.path().join("moved.duckdb")).unwrap();
            write(dir.path(), "live.duckdb", "this isn't a database at all, but it's long enough to look at");
        }
        heard.borrow_mut().push(program.is_some());
        false
    };
    let error = warehouse.unlock("live", &live, OLD_FORMAT, &listen).err().unwrap().to_string();
    drop(other.stdin.take());
    other.wait().unwrap();
    assert!(error.contains("not a valid DuckDB database file"), "{error}");
    assert!(heard.borrow().contains(&true) && heard.borrow().last() == Some(&false), "{heard:?}");
    // And everyone else can go on.
    assert!(warehouse.glance(&[]).is_ok());
}

#[test]
#[cfg(unix)]
fn a_project_cannot_make_gremlin_empty_a_file() {
    let dir = shop(&[ORDERS, ("precious.txt", "text"), (".gremlin/rehearsals/x/y", "")]);
    std::os::unix::fs::symlink(dir.path().join("precious.txt"), dir.path().join(".gremlin/rehearsals/door")).unwrap();
    assert!(Pad::alone(dir.path()).err().unwrap().to_string().contains("is a link to somewhere else"));
    assert_eq!(fs::read_to_string(dir.path().join("precious.txt")).unwrap(), "text");
}

#[test]
fn only_the_last_three_can_be_undone() {
    let dir = shop(&[ORDERS]);
    let pad = Pad::alone(dir.path()).unwrap();
    for number in 1..=5 {
        write(dir.path(), "seeds/orders.csv", &format!("id,amount\n1,{number}\n"));
        assert_eq!(deploy(&pad).number, number);
    }
    let saved = |end: &str| {
        let releases = fs::read_dir(dir.path().join(".gremlin/releases")).unwrap().flatten();
        releases.filter(|entry| entry.path().join(end).exists()).count()
    };
    assert_eq!((saved("before.duckdb"), saved("project/seeds/orders.csv")), (3, 5));
    // Whatever it says in there, the list in production knows which ones are still needed.
    for folder in fs::read_dir(dir.path().join(".gremlin/releases")).unwrap().flatten().map(|entry| entry.path()) {
        let mut record = production::Record::read(&folder).unwrap();
        record.entry.id = "0123456789abcdef".into();
        record.write(&folder).unwrap();
    }
    pad.refresh(pad.start().unwrap(), "prod").unwrap();
    let profile = Project::profile(&Site { target: Some("prod".into()), ..Site::workshop(&dir.path().canonicalize().unwrap()) }).unwrap();
    let entries = production::journal(&Connection::open(dir.path().join("live.duckdb")).unwrap(), "live").unwrap();
    let releases = dir.path().join(".gremlin/releases");
    #[cfg(unix)]
    std::os::unix::fs::symlink(releases.join(&entries.last().unwrap().id), releases.join("fedcba9876543210")).unwrap();
    production::forget(&releases, &entries, "shop", &profile);
    let _ = fs::remove_file(releases.join("fedcba9876543210"));
    assert_eq!(saved("before.duckdb"), 3);
    for number in [5, 4, 3] {
        undo(&pad, number).unwrap();
        assert_eq!(ask(&dir, "SELECT amount FROM orders"), [(number - 1).to_string()]);
    }
    let error = undo(&pad, 2).unwrap_err().to_string();
    assert!(error.contains("are gone") && error.contains("--from"), "{error}");
    assert_eq!(pad.refresh(pad.start().unwrap(), "prod").unwrap().0.stage, Stage::Settled);
    let from = Wish { from: Some(1), ..wish() };
    let state = pad.rehearse(pad.start().unwrap(), &from, What::Deploy).unwrap();
    pad.launch(pad.start().unwrap(), &state.id, "prod").unwrap();
    assert_eq!(ask(&dir, "SELECT amount FROM orders"), ["1"]);
}

#[test]
fn releases_without_old_tables_can_all_be_undone() {
    let dir = shop(&[ORDERS, BIG]);
    let pad = Pad::alone(dir.path()).unwrap();
    deploy(&pad);
    write(dir.path(), BIG.0, &BIG.1.replace("15", "25"));
    deploy(&pad);
    for (number, from) in (3..=8).zip([1, 2].into_iter().cycle()) {
        let state = pad.rehearse(pad.start().unwrap(), &Wish { from: Some(from), ..wish() }, What::Deploy).unwrap();
        assert_eq!(pad.launch(pad.start().unwrap(), &state.id, "prod").unwrap().number, number);
    }
    for number in (4..=8).rev() {
        undo(&pad, number).unwrap();
    }
    assert_eq!(ask(&dir, "SELECT count(*) FROM big"), ["2"]);
    // The one that's live now is still known.
    assert_eq!(pad.refresh(pad.start().unwrap(), "prod").unwrap().0.stage, Stage::Settled);
}

#[test]
fn what_someone_can_undo_from_another_place_is_kept() {
    let dir = events();
    write(dir.path(), "models/seen.sql", "{{ config(materialized='table') }} select count(*) as n from {{ source('raw', 'events') }}");
    let pad = Pad::alone(dir.path()).unwrap();
    deploy(&pad);
    change(&dir, "INSERT INTO raw.events FROM raw.events LIMIT 1");
    assert_eq!(pad.refresh(pad.start().unwrap(), "prod").unwrap().1.unwrap().number, 2);
    let view = |number: u64| write(dir.path(), "models/v.sql", &format!("select {number} as nr"));
    view(3);
    let folder = dir.path().join(".gremlin/releases").join(deploy(&pad).id);
    // As if that one went out from another computer.
    let elsewhere = dir.path().join("elsewhere");
    fs::rename(&folder, &elsewhere).unwrap();
    for number in 4..=6 {
        view(number);
        assert_eq!(deploy(&pad).number, number);
    }
    fs::rename(&elsewhere, &folder).unwrap();
    for number in (3..=6).rev() {
        undo(&pad, number).unwrap();
    }
    // Now the refresh is the last one again, and that has to be known here.
    assert_eq!(pad.refresh(pad.start().unwrap(), "prod").unwrap().0.stage, Stage::Settled);
}

#[test]
fn a_very_long_query_goes_out_and_comes_back() {
    // To DuckDB, every part of this is inside the next one. It gets slow when there are many more.
    let long = |parts: usize, end: &str, from: &str| {
        format!("select id, amount, '-' || {}'{end}' as text from {{{{ ref('{from}') }}}}", "id || ".repeat(parts))
    };
    let table = |parts: usize, end: &str| format!("{{{{ config(materialized='table') }}}} {}", long(parts, end, "orders"));
    let dir = shop(&[ORDERS, ("models/a.sql", &long(60, "x", "b")), ("models/b.sql", &long(100, "x", "orders"))]);
    write(dir.path(), "models/c.sql", &table(300, "x"));
    let pad = Pad::alone(dir.path()).unwrap();
    deploy(&pad);
    let before = everything(&dir);
    assert_eq!(rehearse(&pad).stage, Stage::Settled);
    // The first one needed the second one, and now it's the other way around.
    write(dir.path(), "models/a.sql", &long(100, "live.x", "orders"));
    write(dir.path(), "models/b.sql", &long(60, "x", "a"));
    write(dir.path(), "models/c.sql", &table(300, "y"));
    assert_eq!(deploy(&pad).tables, ["main.a", "main.c", "main.b"]);
    assert_eq!(rehearse(&pad).stage, Stage::Settled);
    // Only a part of a value is different.
    write(dir.path(), "models/a.sql", &long(100, "x", "orders"));
    assert_eq!(deploy(&pad).tables, ["main.a"]);
    undo(&pad, 3).unwrap();
    undo(&pad, 2).unwrap();
    assert_eq!(everything(&dir), before);
}

#[test]
fn rows_in_another_order_only_count_when_a_model_asks_for_one() {
    // What a model asks for, the order that production gets, and whether that's another one.
    let cases = [
        ("any", "select *, abs(amount) as size from o", "id DESC", false),
        // The orders 1 and 3 come first, one way or the other.
        ("tied", "select id, amount % 20 as rest from o order by 2 desc, abs(rest)", "rest DESC, id DESC", false),
        ("turned", "select id, amount % 20 as rest from o order by 2 desc, abs(rest)", "rest, id", true),
        ("named", "select * from o order by amount desc", "id", true),
        ("every", "select * from o order by all", "id DESC", true),
        // This is about the amount in the other table. The one in here doesn't show the difference.
        ("hidden", "select id, amount % 20 as amount from o order by amount + 0", "id DESC", true),
        ("dotted", "select id, amount % 20 as amount from o order by o.amount", "id DESC", true),
        ("counted", "select id, count(*) as n from o group by all order by count(*)", "id DESC", true),
        ("deep", "select * from (select * from o order by amount)", "id DESC", true),
    ];
    let dir = shop(&[ORDERS, ("dbt_project.yml", "name: shop\nmodels: {+materialized: table}\n")]);
    for (name, sql, ..) in cases {
        write(dir.path(), &format!("models/{name}.sql"), &sql.replace("from o", "from {{ ref('orders') }} as o"));
    }
    let pad = Pad::alone(dir.path()).unwrap();
    deploy(&pad);
    assert_eq!(rehearse(&pad).stage, Stage::Settled);
    for (name, _, order, _) in cases {
        change(&dir, &format!("CREATE OR REPLACE TABLE \"{name}\" AS FROM \"{name}\" ORDER BY {order}"));
    }
    let state = rehearse(&pad);
    for (name, _, _, other) in cases {
        let expected = if other { Change::Shuffled } else { Change::Same };
        assert_eq!(cargo(&state, &format!("main.{name}")).change, expected, "{name}");
    }
    write(dir.path(), "seeds/orders.csv", "id,amount\n3,30\n2,20\n1,10\n");
    assert_eq!(cargo(&rehearse(&pad), "main.orders").change, Change::Shuffled);
}

#[test]
fn targets_are_picked_by_name_and_never_guessed() {
    let dir = shop(&[ORDERS]);
    write(
        dir.path(),
        "profiles.yml",
        "shop: {target: dev, outputs: {dev: {type: duckdb, path: shop.duckdb}, snow: {type: snowflake}, memory: {type: duckdb}, away: {type: duckdb, path: no/such/folder.duckdb}, odd: {type: duckdb, path: odd.duckdb, threads: s3cret}}}\n",
    );
    let pad = Pad::alone(dir.path()).unwrap();
    let ask = |target: &str| {
        let wish = Wish { target: target.into(), ..wish() };
        match pad.rehearse(pad.start().unwrap(), &wish, What::Deploy) {
            Ok(state) => state.problems.join(" "),
            Err(error) => error.to_string(),
        }
    };
    assert!(ask("").contains("no target called ''. It has: away, dev, memory, odd, snow."), "{}", ask(""));
    assert!(ask("prod").contains("no target called 'prod'"));
    assert!(ask("snow").contains("only deploy to DuckDB files"));
    assert!(ask("memory").contains("no DuckDB file"));
    assert!(ask("away").contains("The folder of") && !dir.path().join("no").exists());
    assert_eq!(pad.state().stage, Stage::Blocked);
    // It could come from a variable that nobody should see.
    assert!(ask("odd").contains("threads has to be a number") && !ask("odd").contains("s3cret"));

    // Pressing Enter isn't the same as typing a name.
    write(dir.path(), "profiles.yml", "shop: {target: dev, outputs: {'': {type: duckdb, path: nameless.duckdb}}}\n");
    assert!(ask("").contains("Give this target a name"), "{}", ask(""));
    assert!(pad.undo(pad.start().unwrap(), "", "", "").unwrap_err().to_string().contains("type the name of the target"));
}

#[test]
fn the_terminal_only_says_what_it_knows() {
    let dir = shop(&[ORDERS]);
    let gremlin = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_gremlin")).args(args).args(["--target", "prod"]).arg(dir.path()).output().unwrap();
        (output.status.code().unwrap(), String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr))
    };
    let looking = ["deploy", "--dry-run", "--no-attacks"];
    let (code, text) = gremlin(&looking);
    assert!(
        code == 0 && text.contains("live.duckdb, a new database") && text.contains("main.orders") && !text.contains("Live now"),
        "{text}"
    );
    assert!(!dir.path().join("live.duckdb").exists());

    change(&dir, "CREATE TABLE mine (i INT)");
    let (code, text) = gremlin(&looking);
    assert!(code == 0 && text.contains("Live now: nothing that was released with Gremlin"), "{text}");
    // Without anyone who can type the name, nothing goes out.
    let (code, text) = gremlin(&["deploy", "--no-attacks"]);
    assert!(code != 0 && text.contains("main.orders"), "{text}");
    assert_eq!(ask(&dir, "SELECT count(*) FROM duckdb_tables()"), ["1"]);

    deploy(&Pad::alone(dir.path()).unwrap());
    let (code, text) = gremlin(&looking);
    assert!(code == 0 && text.contains("Live now: release 1 of ") && text.contains("are the same as in production"), "{text}");
    let (code, text) = gremlin(&["releases"]);
    assert!(code == 0 && text.contains("live") && text.contains("main.orders"), "{text}");
    // This is wrong before Gremlin has looked at production, so it can't say anything about that.
    write(dir.path(), "models/n.sql", "select '{{ this }}' as made_by");
    let (code, text) = gremlin(&looking);
    assert!(code == 1 && text.contains("n uses the name of its database as text") && !text.contains("Live now"), "{text}");
    assert_eq!(gremlin(&["refresh"]).0, 0);
}

/// Runs one of the helpers below in a program of its own.
fn elsewhere(helper: &str, dir: &TempDir) -> std::process::Child {
    let mut command = Command::new(env::current_exe().unwrap());
    command.args(["--exact", helper, "--ignored", "--nocapture"]).env("GREMLIN_TEST_FOLDER", dir.path());
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap()
}

fn folder() -> std::path::PathBuf {
    env::var_os("GREMLIN_TEST_FOLDER").expect("only for the other tests").into()
}

#[test]
#[ignore = "a helper"]
fn helper_keeps_production_open() {
    let _conn = Connection::open(folder().join("live.duckdb")).unwrap();
    println!("\nopen");
    let _ = std::io::stdin().read(&mut [0]);
}

#[test]
fn a_release_waits_until_another_program_is_done() {
    let dir = shop(&[ORDERS]);
    let pad = Arc::new(Pad::alone(dir.path()).unwrap());
    deploy(&pad);
    write(dir.path(), "seeds/orders.csv", "id,amount\n1,1\n");
    let state = rehearse(&pad);
    let mut other = elsewhere("helper_keeps_production_open", &dir);
    assert!(BufReader::new(other.stdout.take().unwrap()).lines().any(|line| line.unwrap() == "open"));

    let program = format!("(process {})", other.id());
    let error = format!("{:#}", pad.history("prod").unwrap_err());
    assert!(error.contains(&program), "{error}");

    // While it waits it says for whom, and anyone can stop it.
    let shift = pad.start().unwrap();
    let stopper = pad.clone();
    let stop = thread::spawn(move || {
        let waiting = (0..200).find_map(|_| {
            thread::sleep(Duration::from_millis(50));
            stopper.state().waiting
        });
        assert!(stopper.stop());
        waiting.unwrap_or_default()
    });
    let error = pad.launch(shift, &state.id, "prod").unwrap_err();
    assert!(error.is::<Stopped>(), "{error:#}");
    assert!(stop.join().unwrap().contains(&program));
    let now = pad.state();
    assert_eq!((now.stage, now.waiting), (Stage::Ready, None));

    let id = other.id();
    let wait = thread::spawn(move || {
        thread::sleep(Duration::from_millis(700));
        drop(other.stdin.take());
        other.wait().unwrap();
    });
    let started = Instant::now();
    pad.launch(pad.start().unwrap(), &state.id, "prod").unwrap_or_else(|error| panic!("process {id}: {error:#}"));
    assert!(started.elapsed() > Duration::from_millis(600));
    wait.join().unwrap();
    assert_eq!(ask(&dir, "FROM orders"), ["1|1"]);

    // So does whoever wants to go back.
    let mut other = elsewhere("helper_keeps_production_open", &dir);
    assert!(BufReader::new(other.stdout.take().unwrap()).lines().any(|line| line.unwrap() == "open"));
    let wait = thread::spawn(move || {
        thread::sleep(Duration::from_millis(700));
        drop(other.stdin.take());
        other.wait().unwrap();
    });
    let line = pad.undoable(&pad.start().unwrap(), "prod").unwrap();
    assert_eq!((line.entry.number, line.blind), (2, false));
    pad.undo(pad.start().unwrap(), "prod", &line.entry.id, "prod").unwrap();
    wait.join().unwrap();
    assert_eq!((ask(&dir, "SELECT count(*) FROM orders"), pad.state().waiting), (vec!["3".to_string()], None));
}

/// Ends this program at once, without any cleaning up. Unlike an abort, being killed leaves no core dump.
fn die() -> ! {
    #[cfg(unix)]
    if rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::KILL).is_ok() {
        // On a Mac, that takes a moment.
        thread::sleep(Duration::from_secs(10));
    }
    std::process::abort()
}

/// Changes production in a program that ends right before or right after everything is saved.
fn swap_and_crash(before_the_end: bool) {
    let root = folder();
    let site = Site { target: Some("prod".into()), home: None, ..Site::workshop(&root) };
    let (project, warehouse) = (Project::load(&site).unwrap(), Warehouse::without_workshop(&root, &root).unwrap());
    let shift = Shifts::default().start(Purpose::Release).unwrap();
    let conn = Connection::open(root.join("live.duckdb")).unwrap();
    let shape = production::shapes(&conn, "live", &[production::place("main", "orders")]).unwrap();
    let live = production::journal(&conn, "live").unwrap().pop().unwrap().id;
    drop(conn);
    let relation = project.node("seed.orders").unwrap().relation.clone().unwrap();
    let steps = [Step { relation, before: shape.into_values().next(), goal: Goal::Nothing }];
    let swap = Swap {
        warehouse: &warehouse,
        profile: &project.profile,
        shift: &shift,
        steps: &steps,
        live: Some(&live),
        leftovers: &[],
        exact: true,
        saved: None,
        format: OLD_FORMAT,
        enough: &|_| false,
    };
    let entry = Entry { id: "crash".into(), project: "shop".into(), target: "prod".into(), ..Entry::default() };
    let done = production::change(&swap, entry, |_| if before_the_end { die() } else { Ok(()) });
    assert_eq!(done.unwrap().len(), 2);
    die();
}

#[test]
#[ignore = "a helper"]
fn helper_crashes_before_the_end() {
    swap_and_crash(true);
}

#[test]
#[ignore = "a helper"]
fn helper_crashes_after_the_end() {
    swap_and_crash(false);
}

#[test]
fn a_crash_leaves_all_of_it_or_nothing() {
    let dir = shop(&[ORDERS]);
    let pad = Pad::alone(dir.path()).unwrap();
    deploy(&pad);
    let before = everything(&dir);
    // Only the helper itself can end like that. A test that fails has an exit code.
    let crash = |helper: &str| {
        let end = elsewhere(helper, &dir).wait().unwrap();
        #[cfg(unix)]
        assert_eq!(std::os::unix::process::ExitStatusExt::signal(&end), Some(9), "{end}");
        assert!(!end.success());
    };
    crash("helper_crashes_before_the_end");
    assert_eq!((everything(&dir), ask(&dir, "SELECT max(number) FROM gremlin.releases")), (before, vec!["1".to_string()]));
    crash("helper_crashes_after_the_end");
    assert_eq!(everything(&dir).keys().collect::<Vec<_>>(), [".main"; 0]);
    assert_eq!(ask(&dir, "SELECT number, id FROM gremlin.releases ORDER BY number").last().unwrap(), "2|crash");
}

#[test]
fn a_rehearsal_that_ended_badly_is_cleaned_up_later() {
    let dir = shop(&[ORDERS]);
    let old = dir.path().join(".gremlin/rehearsals/0123456789abcdef");
    write(&old, "release.duckdb", "a copy of real data");
    write(&old, "lock", "");
    let used = dir.path().join(".gremlin/rehearsals/fedcba9876543210");
    write(&used, "lock", "");
    let lock = fs::File::open(used.join("lock")).unwrap();
    lock.lock().unwrap();
    // These aren't from Gremlin. Whoever opens the second one would wait forever.
    let other = dir.path().join(".gremlin/rehearsals/notes");
    write(&other, "important.txt", "");
    #[cfg(unix)]
    {
        use rustix::fs::{CWD, FileType, Mode, mknodat};
        let trap = dir.path().join(".gremlin/rehearsals/00000000000000ff");
        fs::create_dir(&trap).unwrap();
        mknodat(CWD, trap.join("lock"), FileType::Fifo, Mode::RUSR | Mode::WUSR, 0).unwrap();
    }
    let pad = Pad::alone(dir.path()).unwrap();
    assert!(!old.exists() && used.exists() && other.exists());
    drop(lock);
    // A program that another test starts right now has a copy of that lock for a moment.
    let gone = |_| {
        rehearse(&pad);
        thread::sleep(Duration::from_millis(50));
        !used.exists()
    };
    assert!((0..20).any(gone));
}

#[test]
fn a_rehearsal_is_only_good_for_an_hour() {
    let dir = shop(&[ORDERS]);
    let mut pad = Pad::alone(dir.path()).unwrap();
    assert_eq!(pad.hold, Duration::from_secs(3600));
    assert_eq!(rehearse(&pad).stage, Stage::Ready);
    pad.tidy();
    assert_eq!((pad.state().stage, leftovers(&dir).len()), (Stage::Ready, 2));

    pad.hold = Duration::ZERO;
    let state = rehearse(&pad);
    let error = pad.launch(pad.start().unwrap(), &state.id, "prod").unwrap_err().to_string();
    assert!(error.contains("more than an hour old"), "{error}");
    assert!(!dir.path().join("live.duckdb").exists());
    assert_eq!(rehearse(&pad).stage, Stage::Ready);
    pad.tidy();
    // The one that's left is for whatever doesn't fit in memory.
    assert_eq!((pad.state().stage, leftovers(&dir).len()), (Stage::Empty, 1));
}

#[test]
fn undoing_blocks_a_release_that_was_made_from_what_was_there() {
    let dir = shop(&[ORDERS, TOTAL]);
    let pad = Pad::alone(dir.path()).unwrap();
    deploy(&pad);
    write(dir.path(), ORDERS.0, "id,amount\n1,10\n");
    let state = rehearse(&pad);
    assert_eq!(state.stage, Stage::Ready);
    undo(&pad, 1).unwrap();
    let after = pad.state();
    assert_eq!(after.stage, Stage::Blocked);
    assert!(after.problems[0].contains("main.orders"), "{:?}", after.problems);
    assert_eq!(after.last.map(|entry| (entry.what, entry.undoes)), Some((What::Undo, Some(1))));
    assert!(pad.launch(pad.start().unwrap(), &state.id, "prod").is_err());
}

#[test]
fn stopping_throws_a_rehearsal_away() {
    let dir = shop(&[ORDERS, ("models/slow.sql", "{{ config(materialized='table') }} select count(*) as n from range(100000000000) a")]);
    let pad = Arc::new(Pad::alone(dir.path()).unwrap());
    let stopper = pad.clone();
    let stop = thread::spawn(move || {
        while stopper.state().stage != Stage::Building || stopper.release().is_none() {
            thread::sleep(Duration::from_millis(10));
        }
        thread::sleep(Duration::from_millis(400));
        stopper.stop()
    });
    let error = pad.rehearse(pad.start().unwrap(), &wish(), What::Deploy).unwrap_err().to_string();
    assert!(error.contains("Stopped"), "{error}");
    assert!(stop.join().unwrap());
    assert_eq!((pad.state().stage, pad.release().is_none(), leftovers(&dir).len()), (Stage::Empty, true, 1));
}

#[test]
fn stopping_a_refresh_stops_all_of_it() {
    let dir = events();
    let engine = Engine::open(dir.path()).unwrap();
    let pad = Arc::new(Pad::beside(&engine));
    deploy(&pad);
    change(&dir, "INSERT INTO raw.events VALUES (3, 'new')");
    // Someone is looking at production, so nothing can go out yet.
    let (warehouse, ..) = engine.shared();
    let reader = warehouse.glance(&engine.project().profile.databases).unwrap();
    let (mut events, stopper) = (pad.subscribe(), pad.clone());
    let stop = thread::spawn(move || {
        // From here on, there's nothing left to do but look whether it fits.
        while !events.blocking_recv().unwrap().contains(r#""name":"main.history""#) {}
        stopper.stop()
    });
    let error = pad.refresh(pad.start().unwrap(), "prod").unwrap_err();
    assert!(error.is::<Stopped>(), "{error:#}");
    assert!(stop.join().unwrap());
    drop(reader);
    assert_eq!(ask(&dir, "SELECT max(number) FROM gremlin.releases"), ["1"]);

    // Nothing starts any more once Gremlin is on its way out.
    pad.close();
    assert_eq!(pad.start().err().unwrap().to_string(), "Gremlin is closing");
    assert_eq!(engine.plan(&RunRequest::default()).err().unwrap().to_string(), "Gremlin is closing");
}

#[test]
fn production_can_have_any_name() {
    // DuckDB has a database of its own with this name, unless it starts with a file.
    let dir = shop(&[ORDERS, TOTAL, BIG]);
    write(dir.path(), "profiles.yml", &TARGETS.replace("live.duckdb", "memory.duckdb"));
    let pad = Pad::alone(dir.path()).unwrap();
    assert_eq!(deploy(&pad).tables, ["main.orders", "main.big", "main.total"]);
    write(dir.path(), "seeds/orders.csv", "id,amount\n1,1\n");
    assert_eq!(deploy(&pad).number, 2);
    undo(&pad, 2).unwrap();
    let conn = Connection::open(dir.path().join("memory.duckdb")).unwrap();
    assert_eq!(table(&conn, "SELECT total::VARCHAR FROM total", 1).unwrap(), [[Some("60".to_string())]]);
}

#[test]
#[cfg(unix)]
fn a_link_does_not_bring_production_into_gremlins_folder() {
    let dir = shop(&[ORDERS]);
    fs::create_dir(dir.path().join(".gremlin")).unwrap();
    // There's nothing at the end of it yet.
    std::os::unix::fs::symlink(".gremlin/new.duckdb", dir.path().join("live.duckdb")).unwrap();
    let error =
        Pad::alone(dir.path()).unwrap().rehearse(Shifts::default().start(Purpose::Release).unwrap(), &wish(), What::Deploy).unwrap_err();
    assert!(error.to_string().contains("which is Gremlin's own folder"), "{error:#}");
}

#[test]
fn production_knows_the_commit_it_came_from() {
    let dir = shop(&[ORDERS]);
    let git = |args: &[&str]| {
        let about = ["-c", "user.name=a", "-c", "user.email=a@example.com", "-c", "commit.gpgsign=false"];
        let done = Command::new("git").arg("-C").arg(dir.path()).args(about).args(args).output().unwrap();
        assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
        String::from_utf8(done.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q"]);
    let pad = Pad::alone(dir.path()).unwrap();
    assert_eq!(deploy(&pad).git_commit, None);
    write(dir.path(), "seeds/orders.csv", "id,amount\n8,8\n");
    write(dir.path(), "models/gone.sql", "select 1 as x");
    git(&["add", "dbt_project.yml", "seeds", "models"]);
    git(&["commit", "-q", "-m", "first"]);
    let commit = git(&["rev-parse", "--short=12", "HEAD"]);
    assert_eq!(deploy(&pad).git_commit, Some(commit.clone()));
    write(dir.path(), "seeds/orders.csv", "id,amount\n7,7\n");
    assert_eq!(deploy(&pad).git_commit, Some(format!("{commit}+")));
    git(&["checkout", "-q", "seeds"]);
    assert_eq!(deploy(&pad).git_commit, Some(commit.clone()));
    fs::remove_file(dir.path().join("models/gone.sql")).unwrap();
    assert_eq!(deploy(&pad).git_commit, Some(commit + "+"));
}

#[test]
fn the_same_name_in_other_letters_is_the_same_table() {
    let dir = shop(&[("models/Total.sql", "{{ config(materialized='table') }} select 2 as x")]);
    change(&dir, "CREATE TABLE TOTAL AS SELECT 1 AS x");
    let pad = Pad::alone(dir.path()).unwrap();
    let state = rehearse(&pad);
    assert_eq!((state.cargo[0].change, state.cargo[0].before), (Change::Changed, Some(1)));
    pad.launch(pad.start().unwrap(), &state.id, "prod").unwrap();
    assert_eq!(ask(&dir, "FROM total"), ["2"]);
    undo(&pad, 1).unwrap();
    assert_eq!(ask(&dir, "SELECT x, (SELECT table_name FROM duckdb_tables() WHERE schema_name = 'main') FROM total"), ["1|TOTAL"]);

    // To DuckDB, that only goes for the letters from A to Z.
    change(&dir, "CREATE TABLE \"Ä\" AS SELECT 1 AS x");
    write(dir.path(), "models/other.sql", "{{ config(materialized='table', alias='ä') }} select 2 as x");
    let state = rehearse(&pad);
    assert_eq!((cargo(&state, "main.ä").change, state.others.as_slice()), (Change::New, &["main.Ä".to_string()][..]));
    pad.launch(pad.start().unwrap(), &state.id, "prod").unwrap();
    assert_eq!((ask(&dir, "FROM \"Ä\""), ask(&dir, "FROM \"ä\"")), (vec!["1".to_string()], vec!["2".to_string()]));
}

#[test]
fn a_table_can_become_a_view_and_back() {
    let dir = shop(&[ORDERS, TOTAL, ("models/after.sql", "select total * 2 as x from {{ ref('total') }}")]);
    let pad = Pad::alone(dir.path()).unwrap();
    deploy(&pad);
    write(dir.path(), "models/total.sql", "select sum(amount) + 1 as total from {{ ref('orders') }}");
    write(dir.path(), "models/after.sql", "{{ config(materialized='table') }} select total * 2 as x from {{ ref('total') }}");
    deploy(&pad);
    assert_eq!(
        ask(&dir, "SELECT table_name, table_type FROM information_schema.tables WHERE table_schema = 'main' ORDER BY 1"),
        ["after|BASE TABLE", "orders|BASE TABLE", "total|VIEW"]
    );
    assert_eq!(ask(&dir, "FROM after"), ["122"]);
    undo(&pad, 2).unwrap();
    assert_eq!(
        ask(&dir, "SELECT table_type FROM information_schema.tables WHERE table_name IN ('after', 'total') ORDER BY table_name"),
        ["VIEW", "BASE TABLE"]
    );
    assert_eq!(ask(&dir, "FROM after"), ["120"]);
}

#[test]
fn a_view_is_made_again_when_its_columns_change() {
    let dir = shop(&[ORDERS, ("models/all.sql", "select * from {{ ref('orders') }}")]);
    let pad = Pad::alone(dir.path()).unwrap();
    deploy(&pad);
    write(dir.path(), "seeds/orders.csv", "id,amount,extra\n1,10,x\n");
    let state = rehearse(&pad);
    let all = cargo(&state, "main.all");
    assert_eq!((all.change, all.added.len(), all.added[0].name.as_str()), (Change::Changed, 1, "extra"));
    let entry = pad.launch(pad.start().unwrap(), &state.id, "prod").unwrap();
    let width = "SELECT count(*) FROM duckdb_columns() WHERE table_name = 'all'";
    assert_eq!((entry.tables.len(), ask(&dir, width)), (2, vec!["3".to_string()]));
    undo(&pad, 2).unwrap();
    assert_eq!(ask(&dir, width), ["2"]);
}

#[test]
fn a_view_gets_the_columns_that_someone_looked_at() {
    let dir = events();
    write(dir.path(), "models/all.sql", "select * from {{ source('raw', 'events') }}");
    let pad = Pad::alone(dir.path()).unwrap();
    let state = rehearse(&pad);
    change(&dir, "ALTER TABLE raw.events ADD COLUMN secret VARCHAR");
    let error = format!("{:#}", pad.launch(pad.start().unwrap(), &state.id, "prod").unwrap_err());
    assert!(error.contains("main.all changed after this rehearsal"), "{error}");
    assert_eq!((everything(&dir).len(), pad.state().stage), (2, Stage::Blocked), "only the raw data and its schema");
    deploy(&pad);
    assert_eq!(ask(&dir, "SELECT count(*) FROM duckdb_columns() WHERE table_name = 'all'"), ["3"]);
}

#[test]
fn what_is_in_a_database_stays_out_of_reach_of_others() {
    let dir = shop(&[ORDERS]);
    #[cfg(unix)]
    {
        fs::create_dir_all(dir.path().join("models")).unwrap();
        std::os::unix::fs::symlink("../profiles.yml", dir.path().join("models/linked.yml")).unwrap();
    }
    let pad = Pad::alone(dir.path()).unwrap();
    deploy(&pad);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir.path().join(".gremlin")), 0o700);
    }
    let texts = walkdir::WalkDir::new(dir.path().join(".gremlin/releases")).into_iter().flatten().filter(|e| e.file_type().is_file());
    let texts: Vec<String> = texts.filter_map(|entry| fs::read_to_string(entry.path()).ok()).collect();
    assert!(texts.len() > 1 && !texts.iter().any(|text| text.contains("outputs:")), "{texts:#?}");
}
