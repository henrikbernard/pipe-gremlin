//! Tries changes in small real projects, and looks at what Gremlin says about them.

mod common;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use common::{cells, project, run, state, write};
use gremlin::{
    engine::Engine,
    floor::{Factory, NodeState, RunRequest, Status, Stopped},
    release::Change,
    rig::{Item, Light, News, Rig, Stage, State, Turn, Verdict, Wish},
};
use tempfile::TempDir;

/// A project that was run once, and a place to try changes.
fn ran(dir: &Path) -> (Arc<Engine>, Rig) {
    let engine = Arc::new(Engine::open(dir).unwrap());
    run(&engine, RunRequest::default());
    let rig = Rig::beside(&engine);
    (engine, rig)
}

/// What happens in a run, without the time that it took.
fn results(states: &BTreeMap<String, NodeState>) -> Vec<String> {
    let checks = |state: &NodeState| state.checks.iter().map(|(id, c)| format!("{id} {:?} {:?}", c.status, c.failures)).collect::<Vec<_>>();
    states.iter().map(|(id, s)| format!("{id} {:?} {:?} {:?}", s.status, s.rows, checks(s))).collect()
}

/// Tries the files as they are now. Doesn't touch anything, and the next run does exactly what this says.
fn attempt(engine: &Arc<Engine>, rig: &Rig) -> State {
    attempt_with(engine, rig, &Wish::default())
}

fn attempt_with(engine: &Arc<Engine>, rig: &Rig, wish: &Wish) -> State {
    let before = results(&engine.states());
    let state = rig.work(rig.start().unwrap(), wish).unwrap();
    assert_eq!(state.stage, Stage::Done);
    assert_eq!(results(&engine.states()), before, "It did something to the workshop");
    let promised = results(&rig.this_attempt(&state.id).unwrap().engine.states());

    // In another workshop, because this one still has to be the way it was.
    let copy = tempfile::tempdir().unwrap();
    copy_all(&engine.root, copy.path());
    let real = Engine::open(copy.path()).unwrap();
    run(&real, RunRequest { full_refresh: wish.full_refresh, ..RunRequest::default() });
    assert_eq!(results(&real.states()), promised, "The next run did something else");
    state
}

fn copy_all(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap().flatten() {
        let (path, copy) = (entry.path(), to.join(entry.file_name()));
        if path.is_dir() { copy_all(&path, &copy) } else { fs::copy(&path, &copy).map(drop).unwrap() }
    }
}

fn light<'a>(state: &'a State, name: &str) -> &'a Light {
    state.lights.iter().find(|light| light.name == name).unwrap_or_else(|| panic!("Nothing about {name}: {:#?}", state.lights))
}

fn item<'a>(state: &'a State, name: &str) -> &'a Item {
    state.items.iter().find(|item| item.cargo.name == name).unwrap_or_else(|| panic!("Nothing about {name}: {:#?}", state.items))
}

fn names(state: &State) -> Vec<&str> {
    state.items.iter().map(|item| item.cargo.name.as_str()).collect()
}

fn edit(root: &Path, path: &str, old: &str, new: &str) {
    let text = fs::read_to_string(root.join(path)).unwrap();
    assert!(text.contains(old), "{path} has no {old}");
    fs::write(root.join(path), text.replacen(old, new, 1)).unwrap();
}

/// A copy of the example, which has a mistake in its data.
fn harbour() -> (TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("harbour-bikes");
    gremlin::example::unpack(&root).unwrap();
    (dir, root)
}

const LOST: &str = "relationships on station_visits.station_id";

#[test]
fn it_shows_what_a_fix_does() {
    let (_dir, root) = harbour();
    let (engine, rig) = ran(&root);
    let error = rig.work(rig.start().unwrap(), &Wish::default()).unwrap_err().to_string();
    assert!(error.starts_with("Nothing in the project changed since the last run, so there's nothing to try."), "{error}");
    assert!(rig.attempt().is_none() && rig.state().stage == Stage::Empty);

    edit(&root, "seeds/stations.csv", "\nST-24", "\nST-25,Lighthouse Pier,55.70120,12.60510,18\nST-24");
    let state = attempt(&engine, &rig);
    assert_eq!((state.verdict, state.good()), (Some(Verdict::Fixed), true));
    assert_eq!(state.said, ["This fixes it. Nothing fails any more."]);
    assert_eq!(
        state.edits.iter().map(|edit| (edit.path.as_str(), edit.change)).collect::<Vec<_>>(),
        [("seeds/stations.csv", Change::Changed)]
    );
    let fixed = light(&state, LOST);
    assert_eq!((fixed.turn, fixed.was.as_ref().unwrap().failures), (Turn::Fixed, Some(51)));
    assert_eq!(names(&state), ["stations", "station_balance"]);
    assert_eq!((item(&state, "stations").cargo.before, item(&state, "stations").cargo.after), (Some(24), Some(25)));
    assert!(item(&state, "station_balance").back);
    assert_eq!(
        state.outlets.iter().map(|outlet| (outlet.name.as_str(), outlet.news)).collect::<Vec<_>>(),
        [("Morning van route", News::Back)]
    );
    let rows = rig.examples(&state.id, "seed.stations").unwrap();
    assert_eq!((rows.before.rows.len(), rows.now.rows.len()), (0, 1));
    assert_eq!(rows.now.rows[0][1].as_deref(), Some("Lighthouse Pier"));
    assert_eq!(state.tally.failed + state.tally.open, 0);

    // The other way to make the lights green.
    edit(&root, "seeds/stations.csv", "\nST-25,Lighthouse Pier,55.70120,12.60510,18", "");
    edit(
        &root,
        "models/staging/stg_trips.sql",
        "from {{ source('operations', 'trips') }}",
        "from {{ source('operations', 'trips') }}\nwhere end_station_id <> 'ST-25'",
    );
    rig.project_changed();
    assert!(rig.state().outdated);
    let state = attempt(&engine, &rig);
    assert_eq!(state.verdict, Some(Verdict::Fixed));
    assert_eq!(
        state.said[1],
        "These have fewer rows than before: stg_trips (51), station_visits (102). Make sure that nobody misses them."
    );
    assert_eq!(names(&state), ["stg_trips", "daily_trips", "station_visits", "station_balance"]);
    assert!(state.outlets.iter().any(|outlet| outlet.name == "City dashboard" && outlet.news == News::Other));
    assert!(state.notes[0].starts_with("trip_history keeps the rows it has"), "{:?}", state.notes);
    let state = attempt_with(&engine, &rig, &Wish { full_refresh: true });
    assert!(names(&state).contains(&"trip_history") && state.notes.is_empty(), "{:?}", state.notes);
    let bikes = &item(&state, "bikes_due_for_service").cargo;
    assert_eq!((bikes.before, bikes.after), (Some(29), Some(27)));

    rig.discard();
    assert_eq!(fs::read_dir(root.join(".gremlin/rehearsals")).unwrap().flatten().filter(|entry| entry.path().is_dir()).count(), 0);
}

#[test]
fn hiding_the_problem_is_no_fix() {
    let (_dir, root) = harbour();
    let (engine, rig) = ran(&root);
    let yml = fs::read_to_string(root.join("models/schema.yml")).unwrap();
    let check = "- relationships:\n              arguments:\n                to: ref('stations')\n                field: station_id";
    assert!(yml.contains(check));
    let tried = |to: &str| {
        fs::write(root.join("models/schema.yml"), yml.replace(check, to)).unwrap();
        attempt(&engine, &rig)
    };
    let state = tried("- not_null");
    assert_eq!((state.verdict, state.good()), (Some(Verdict::Weaker), false), "{:#?}", state.said);
    let gone = light(&state, LOST);
    assert_eq!((gone.turn, gone.missed), (Turn::Gone, Some(51)));
    assert_eq!(
        state.said[0],
        format!("Nothing fails, but {LOST} is gone. What was wrong is still there, but nobody hears about it any more.")
    );

    let state = tried("- relationships: {arguments: {to: ref('stations'), field: station_id}, config: {severity: warn}}");
    assert_eq!(state.verdict, Some(Verdict::Weaker));
    assert_eq!((light(&state, LOST).turn, light(&state, LOST).missed), (Turn::Weaker, Some(51)));
    assert_eq!(
        state.said[0],
        format!("Nothing fails, but {LOST} only warns now. What was wrong is still there, but it doesn't stop anything any more.")
    );

    let state = tried("- relationships: {arguments: {to: ref('stations'), field: station_id}, config: {where: \"station_id <> 'ST-25'\"}}");
    assert_eq!((state.verdict, light(&state, LOST).turn, light(&state, LOST).missed), (Some(Verdict::Weaker), Turn::Weaker, Some(51)));
    assert!(state.said[0].starts_with(&format!("Nothing fails, but {LOST} looks for less than before.")), "{:?}", state.said);

    // Written in another way, it's still the same check, and it still fails.
    let state = tried("- relationships: {field: station_id, to: ref('stations')}");
    assert_eq!((state.verdict, light(&state, LOST).turn), (Some(Verdict::Red), Turn::Still));
    assert_eq!(state.said, [format!("This isn't it yet: {LOST} still fails.")]);
}

#[test]
fn a_longer_list_can_be_right() {
    let yml = |values: &str, more: &str| {
        format!(
            "models:\n  - name: stg_orders\n    columns:\n      - {{name: status, data_tests: [{{accepted_values: {{arguments: {{values: [{values}]}}{more}}}}}]}}\n"
        )
    };
    let dir = shop(&[
        ("raw/orders.csv", "id,customer,amount,status\n1,ann,10,paid\n2,bob,20,lost\n3,ann,30,open\n"),
        ("models/schema.yml", &yml("paid, open", "")),
    ]);
    let (engine, rig) = ran(dir.path());
    write(dir.path(), "models/schema.yml", &yml("open, paid, lost", ""));
    let state = attempt(&engine, &rig);
    assert_eq!((state.verdict, state.good()), (Some(Verdict::Fixed), true), "{:#?}", state.said);
    let name = "accepted_values on stg_orders.status";
    assert_eq!(state.said[1], format!("{name} also allows lost now. Make sure that's right."));
    assert_eq!((light(&state, name).turn, &light(&state, name).allows[..]), (Turn::Fixed, &["lost".to_string()][..]));

    // It doesn't say what it leaves out.
    write(dir.path(), "models/schema.yml", &yml("open, paid, gone", ", config: {where: \"status <> 'lost'\"}"));
    let state = attempt(&engine, &rig);
    assert_eq!((state.verdict, light(&state, name).missed), (Some(Verdict::Weaker), Some(1)), "{:#?}", state.said);
}

/// Orders from a shop, in a raw file. The file is older than the first run.
fn shop(more: &[(&str, &str)]) -> TempDir {
    let mut files = vec![
        ("raw/orders.csv", "id,customer,amount,status\n1,ann,10,paid\n2,bob,20,paid\n3,ann,30,open\n"),
        (
            "models/sources.yml",
            "sources:\n  - name: raw\n    meta: {external_location: \"raw/{name}.csv\"}\n    tables: [{name: orders}]\n",
        ),
        ("models/stg_orders.sql", "select * from {{ source('raw', 'orders') }}"),
        (
            "models/customers.sql",
            "{{ config(materialized='table') }} select customer, sum(amount) as total from {{ ref('stg_orders') }} group by 1",
        ),
        ("models/big.sql", "{{ config(materialized='table') }} select * from {{ ref('customers') }} where total > 15"),
        ("models/other.sql", "{{ config(materialized='table') }} select count(*) as orders from {{ ref('stg_orders') }}"),
        ("models/schema.yml", SCHEMA),
    ];
    files.extend(more);
    let dir = project(&files);
    thread::sleep(Duration::from_millis(1100));
    dir
}

const SCHEMA: &str = "models:
  - name: stg_orders
    columns:
      - {name: id, data_tests: [unique]}
      - {name: status, data_tests: [{accepted_values: {arguments: {values: [paid, open]}}}]}
  - name: customers
    columns:
      - {name: customer, data_tests: [unique]}
";

#[test]
fn only_what_the_change_touches_is_built() {
    let dir = shop(&[]);
    let (engine, rig) = ran(dir.path());
    write(
        dir.path(),
        "models/big.sql",
        "{{ config(materialized='table') }} select *, total * 2 as twice from {{ ref('customers') }} where total > 25",
    );
    let state = attempt(&engine, &rig);
    assert_eq!((state.verdict, names(&state), state.same), (Some(Verdict::Fine), vec!["big"], 3));
    let big = &item(&state, "big").cargo;
    assert_eq!((big.before, big.after, big.leaving, big.arriving), (Some(2), Some(1), Some(1), Some(0)));
    assert_eq!(big.added.iter().map(|column| column.name.as_str()).collect::<Vec<_>>(), ["twice"]);
    // Whoever holds on to a try keeps the next one waiting.
    let tried = rig.this_attempt(&state.id).unwrap().engine.clone();
    assert_eq!(cells(&tried, "model.big"), [["ann", "40", "80"].map(|cell| Some(cell.to_string()))]);
    assert_eq!(state.said[0], "Nothing fails, just like before.");

    // The same in other words.
    write(
        dir.path(),
        "models/big.sql",
        "{{ config(materialized='table') }} -- big spenders\nselect * from {{ ref('customers') }} where not total <= 15",
    );
    let state = attempt(&engine, &rig);
    assert_eq!((state.verdict, state.items.len(), state.good()), (Some(Verdict::Same), 0, true));
    assert_eq!(state.said, ["This changes nothing. Every table and every check stays the same."]);

    write(dir.path(), "models/big.sql", "{{ config(materialized='table') }} select nope from {{ ref('customers') }}");
    let state = attempt(&engine, &rig);
    assert_eq!((state.verdict, state.faults[0].new), (Some(Verdict::Broken), true));
    assert!(item(&state, "big").stuck.as_ref().unwrap().contains("nope"), "{:#?}", state.items);
    assert_eq!(state.said, ["This breaks something: big can't be built."]);
}

#[test]
fn new_raw_data_is_not_the_fault_of_a_change() {
    let dir = shop(&[]);
    let (engine, rig) = ran(dir.path());
    write(
        dir.path(),
        "raw/orders.csv",
        "id,customer,amount,status\n1,ann,10,paid\n2,bob,20,paid\n3,ann,30,open\n4,cat,40,lost\n5,cat,50,paid\n",
    );
    write(dir.path(), "models/big.sql", "{{ config(materialized='table') }} select * from {{ ref('customers') }} where total > 25");
    let state = attempt(&engine, &rig);
    let status = light(&state, "accepted_values on stg_orders.status");
    assert_eq!((status.turn, status.now.as_ref().unwrap().failures), (Turn::Still, Some(1)));
    assert!(status.elsewhere && !state.good());
    let name = "accepted_values on stg_orders.status";
    assert_eq!(state.said, [format!("This isn't because of your change, but something else is wrong now: {name} fails.")]);
    assert!(state.notes[0].starts_with("Something else changed since the last run too"), "{:?}", state.notes);
    assert!(state.items.is_empty() && state.edits.len() == 1, "{:#?}", state.items);
}

#[test]
fn what_changes_by_itself_is_left_out() {
    let dir = shop(&[(
        "models/customers.sql",
        "{{ config(materialized='table') }} select customer, sum(amount) as total, now() as built_at from {{ ref('stg_orders') }} group by 1",
    )]);
    let (engine, rig) = ran(dir.path());
    edit(dir.path(), "models/customers.sql", "sum(amount)", "sum(amount) + 0");
    let state = attempt(&engine, &rig);
    assert_eq!((state.verdict, names(&state)), (Some(Verdict::Same), vec![]), "{:#?}", state.items);
    assert_eq!(state.notes, ["big", "customers"].map(|name| format!("{name}.built_at changes on every run, so I don't compare it.")));
    edit(dir.path(), "models/customers.sql", "sum(amount)", "2 * sum(amount)");
    let state = attempt(&engine, &rig);
    assert_eq!(names(&state), ["customers", "big"]);
    assert_eq!(item(&state, "customers").cargo.values, ["total"]);
}

#[test]
fn what_was_removed_together_with_its_table_or_column_is_not_missed() {
    let dir = shop(&[]);
    let (engine, rig) = ran(dir.path());
    // Another name for the same table.
    fs::rename(dir.path().join("models/customers.sql"), dir.path().join("models/clients.sql")).unwrap();
    write(dir.path(), "models/big.sql", "{{ config(materialized='table') }} select * from {{ ref('clients') }} where total > 15");
    write(dir.path(), "models/schema.yml", &SCHEMA.replace("name: customers", "name: clients"));
    let state = attempt(&engine, &rig);
    assert_eq!((state.verdict, names(&state)), (Some(Verdict::Fine), vec!["clients", "customers"]), "{:#?}", state.lights);
    assert_eq!((item(&state, "clients").cargo.change, item(&state, "customers").cargo.change), (Change::New, Change::Gone));
    assert_eq!(
        state.lights.iter().map(|light| (light.name.as_str(), light.turn)).collect::<Vec<_>>(),
        [("unique on clients.customer", Turn::New)]
    );

    // Without the column there's nothing to check.
    let dir = shop(&[]);
    let (engine, rig) = ran(dir.path());
    let checks = SCHEMA.replace("      - {name: status, data_tests: [{accepted_values: {arguments: {values: [paid, open]}}}]}\n", "");
    assert_ne!(checks, SCHEMA);
    write(dir.path(), "models/schema.yml", &checks);
    write(dir.path(), "models/stg_orders.sql", "select id, customer, amount from {{ source('raw', 'orders') }}");
    let state = attempt(&engine, &rig);
    assert_eq!((state.verdict, state.lights.len(), names(&state)), (Some(Verdict::Fine), 0, vec!["stg_orders"]), "{:#?}", state.lights);
    assert_eq!(item(&state, "stg_orders").cargo.gone.iter().map(|column| column.name.as_str()).collect::<Vec<_>>(), ["status"]);
    // With the column, someone should hear about it.
    write(dir.path(), "models/stg_orders.sql", "select * from {{ source('raw', 'orders') }}");
    let state = attempt(&engine, &rig);
    assert_eq!((state.verdict, state.items.len()), (Some(Verdict::Weaker), 0));
    assert_eq!(state.said, ["Nothing fails, but accepted_values on stg_orders.status is gone. So less is checked than before."]);
}

#[test]
fn a_mistake_in_the_sql_can_be_fixed_too() {
    let dir = shop(&[("models/customers.sql", "select customer, sum(amounts) as total from {{ ref('stg_orders') }} group by 1")]);
    let (engine, rig) = ran(dir.path());
    assert_eq!(state(&engine, "model.customers").status, Status::Error);
    write(dir.path(), "models/customers.sql", "select customer, sum(total) as total from {{ ref('stg_orders') }} group by 1");
    let tried = attempt(&engine, &rig);
    assert_eq!((tried.verdict, tried.faults.len(), tried.faults[0].new), (Some(Verdict::Red), 1, false));
    assert_eq!(tried.said, ["This isn't it yet: customers still can't be built."]);
    write(dir.path(), "models/customers.sql", "select customer, sum(amount) as total from {{ ref('stg_orders') }} group by 1");
    let tried = attempt(&engine, &rig);
    assert_eq!((tried.verdict, names(&tried)), (Some(Verdict::Fixed), vec!["customers", "big"]));
    assert!(tried.items.iter().all(|item| item.back && item.cargo.change == Change::New));
    assert_eq!(light(&tried, "unique on customers.customer").turn, Turn::Back);

    // A new check that finds something isn't a fix either.
    write(
        dir.path(),
        "models/schema.yml",
        &SCHEMA.replace(
            "{name: customer, data_tests: [unique]}",
            "{name: total, data_tests: [{accepted_values: {arguments: {values: [40]}}}]}",
        ),
    );
    let tried = attempt(&engine, &rig);
    assert_eq!(tried.verdict, Some(Verdict::Red));
    assert_eq!(tried.said, ["This isn't it yet: the new check accepted_values on customers.total fails."]);
}

#[test]
fn without_the_old_files_there_are_still_the_old_tables() {
    let dir = shop(&[]);
    let (engine, rig) = ran(dir.path());
    fs::remove_dir_all(dir.path().join(".gremlin/last-run")).unwrap();
    let error = rig.work(rig.start().unwrap(), &Wish::default()).unwrap_err().to_string();
    assert!(error.starts_with("Nothing in the project changed"), "{error}");
    edit(dir.path(), "models/big.sql", "> 15", "> 25");
    write(dir.path(), "models/schema.yml", &SCHEMA.replace(", data_tests: [unique]", ""));
    let state = attempt(&engine, &rig);
    assert_eq!((names(&state), state.edits.len()), (vec!["big"], 3), "{:#?}", state.edits);
    assert_eq!((state.verdict, state.lights.len()), (Some(Verdict::Weaker), 2), "{:#?}", state.lights);
    assert!(state.notes[0].starts_with("Gremlin doesn't have all the files of the last run"), "{:?}", state.notes);
}

#[test]
fn growing_tables_go_on_from_the_last_run() {
    let history = "{{ config(materialized='incremental', unique_key='id') }} select id, amount from {{ ref('stg_orders') }}
        {% if is_incremental() %} where id > (select max(id) from {{ this }}) {% endif %}";
    let dir = shop(&[("models/history.sql", history), ("models/total.sql", "select sum(amount) as total from {{ ref('history') }}")]);
    let (engine, rig) = ran(dir.path());
    write(dir.path(), "raw/orders.csv", "id,customer,amount,status\n1,ann,10,paid\n2,bob,20,paid\n3,ann,30,open\n4,cat,40,paid\n");
    edit(dir.path(), "models/history.sql", "id, amount from", "id, amount * 100 as amount from");
    let state = attempt(&engine, &rig);
    assert_eq!(names(&state), ["history", "total"]);
    let history = &item(&state, "history").cargo;
    assert_eq!((history.before, history.after, history.leaving, history.arriving), (Some(4), Some(4), Some(1), Some(1)));
    let tried = rig.this_attempt(&state.id).unwrap().engine.clone();
    assert_eq!(cells(&tried, "model.total"), [[Some("4060".to_string())]]);
    drop(tried);
    let state = attempt_with(&engine, &rig, &Wish { full_refresh: true });
    let tried = rig.this_attempt(&state.id).unwrap().engine.clone();
    assert_eq!(cells(&tried, "model.total"), [[Some("10000".to_string())]]);
}

#[test]
fn it_says_so_when_something_goes_around_ref() {
    let dir = shop(&[
        (
            "models/sly.sql",
            "{{ config(materialized='table') }} -- depends_on: {{ ref('customers') }}\nselect count(*) as n from {{ target.schema }}.customers",
        ),
        ("models/view.sql", "-- depends_on: {{ ref('customers') }}\nselect count(*) as n from {{ target.schema }}.customers"),
        ("models/secret.sql", "select count(*) as n from customers"),
        ("tests/two.sql", "select 1 from {{ ref('other') }} where (select count(*) from customers) <> 2"),
    ]);
    let (engine, rig) = ran(dir.path());
    // Nobody knows what has to be built first here, so only after another run everything is there.
    run(&engine, RunRequest::default());
    edit(dir.path(), "models/customers.sql", "group by 1", "where customer <> 'bob' group by 1");
    let state = rig.work(rig.start().unwrap(), &Wish::default()).unwrap();
    // A view finds the new table by itself, but the others don't.
    assert_eq!(names(&state), ["customers", "big", "view"]);
    let blind = |what: &str| format!("{what} reads customers without ref(), so I can't tell what this change does to it.");
    assert_eq!(state.notes.iter().cloned().collect::<BTreeSet<_>>(), BTreeSet::from(["two on other", "secret", "sly"].map(blind)));
    drop(engine);
}

#[test]
fn a_new_check_holds_back_what_follows() {
    let board = "exposures: [{name: board, type: dashboard, owner: {name: Ann}, depends_on: [ref('big')]}]\n";
    let dir = shop(&[("models/board.yml", board)]);
    let (engine, rig) = ran(dir.path());
    let ids = |values: &str| format!("{{name: id, data_tests: [unique, {{accepted_values: {{arguments: {{values: [{values}]}}}}}}]}}");
    write(dir.path(), "models/schema.yml", &SCHEMA.replace("{name: id, data_tests: [unique]}", &ids("1, 2")));
    let state = attempt(&engine, &rig);
    let name = "accepted_values on stg_orders.id";
    assert_eq!((state.verdict, light(&state, name).turn, state.lights.len()), (Some(Verdict::Red), Turn::New, 1));
    assert_eq!(state.said, [format!("This isn't it yet: the new check {name} fails.")]);
    assert_eq!(names(&state).into_iter().collect::<BTreeSet<_>>(), BTreeSet::from(["big", "customers", "other"]));
    assert!(state.items.iter().all(|item| item.stuck.as_deref() == Some("Waiting for stg_orders")), "{:#?}", state.items);
    assert_eq!(state.outlets.iter().map(|outlet| outlet.news).collect::<Vec<_>>(), [News::Stuck]);
    // The check on a table that waits doesn't get to look either.
    assert_eq!((state.tally.passed, state.tally.failed, state.tally.open), (2, 1, 1));

    // One that finds nothing leaves all of that alone.
    write(dir.path(), "models/schema.yml", &SCHEMA.replace("{name: id, data_tests: [unique]}", &ids("1, 2, 3")));
    let state = attempt(&engine, &rig);
    assert_eq!((state.verdict, state.items.len(), light(&state, name).turn), (Some(Verdict::Fine), 0, Turn::New));
    assert_eq!((state.tally.passed, state.tally.failed, state.tally.open), (4, 0, 0));
}

/// Orders with a check on their status.
fn checked(check: &str) -> String {
    format!("models:\n  - name: stg_orders\n    columns:\n      - {{name: status, data_tests: [{check}]}}\n")
}

#[test]
fn a_check_that_is_another_one_now_is_mentioned() {
    let (listed, name) = (
        |values: &str| checked(&format!("{{accepted_values: {{arguments: {{values: [{values}]}}}}}}")),
        "accepted_values on stg_orders.status",
    );
    let dir = shop(&[("models/schema.yml", &listed("paid, open"))]);
    let (engine, rig) = ran(dir.path());
    write(dir.path(), "models/schema.yml", &listed("paid, open, lost"));
    let state = attempt(&engine, &rig);
    assert_eq!((state.verdict, state.good(), light(&state, name).turn), (Some(Verdict::Fine), true, Turn::Changed));
    assert_eq!(state.said, ["Nothing fails, just like before.", &format!("{name} also allows lost now. Make sure that's right.")]);

    // Without the old files, nobody knows what it was.
    fs::remove_dir_all(dir.path().join(".gremlin/last-run")).unwrap();
    let state = attempt(&engine, &rig);
    assert!(light(&state, name).unsure && state.good());
    assert_eq!(state.said[1], format!("I can't tell whether {name} still finds as much as before. Make sure that it does."));
}

#[test]
fn a_check_that_only_warns_now_is_weaker_without_the_old_files_too() {
    let one = |more: &str| checked(&format!("{{accepted_values: {{arguments: {{values: [paid]}}{more}}}}}"));
    let dir = shop(&[("models/schema.yml", &one(""))]);
    let (engine, rig) = ran(dir.path());
    fs::remove_dir_all(dir.path().join(".gremlin/last-run")).unwrap();
    write(dir.path(), "models/schema.yml", &one(", config: {severity: warn}"));
    let state = attempt(&engine, &rig);
    assert_eq!((state.verdict, state.good()), (Some(Verdict::Weaker), false), "{:#?}", state.lights);
    let said = "Nothing fails, but accepted_values on stg_orders.status only warns now. What was wrong is still there, but it doesn't stop anything any more.";
    assert_eq!(state.said[0], said);
}

#[test]
fn it_says_when_nobody_can_ask_the_old_check() {
    let sql = |column: &str, more: &str| format!("select {column} from {{{{ ref('stg_orders') }}}} where {column} <> 'paid'{more}");
    let dir = shop(&[("tests/known.sql", &sql("status", "")), ("models/schema.yml", "")]);
    let (engine, rig) = ran(dir.path());
    // It asks for another column now, and the old one is gone.
    write(dir.path(), "tests/known.sql", &sql("state", " and id > 5"));
    write(dir.path(), "models/stg_orders.sql", "select id, customer, amount, status as state from {{ source('raw', 'orders') }}");
    let state = attempt(&engine, &rig);
    assert_eq!((state.verdict, light(&state, "known on stg_orders").turn), (Some(Verdict::Fixed), Turn::Fixed));
    let doubt = "I can't tell whether known on stg_orders still finds as much as before. Make sure that it does.";
    assert_eq!(state.said, ["This fixes it. Nothing fails any more.", doubt]);

    // Only dbt can still do this one, so nobody knows whether that fixes anything.
    write(dir.path(), "models/stg_orders.sql", "select * from {{ source('raw', 'orders') }}");
    write(dir.path(), "tests/known.sql", &sql("status", " and {{ graph.nodes | length }} > 0"));
    let state = attempt(&engine, &rig);
    assert_eq!((state.verdict, light(&state, "known on stg_orders").turn), (Some(Verdict::Weaker), Turn::Weaker), "{:#?}", state.lights);
    assert_eq!(state.said, ["Nothing fails, but I can't do known on stg_orders any more. So less is checked than before."]);

    // Without anything wrong, it's only something to keep in mind.
    write(dir.path(), "tests/known.sql", &sql("status", " and id > 5"));
    engine.reload().unwrap();
    run(&engine, RunRequest::default());
    write(dir.path(), "tests/known.sql", &sql("status", " and {{ graph.nodes | length }} > 0"));
    let state = attempt(&engine, &rig);
    assert_eq!((state.verdict, light(&state, "known on stg_orders").turn), (Some(Verdict::Fine), Turn::Changed), "{:#?}", state.lights);
    assert_eq!((state.said[1].as_str(), state.tally.open), (doubt, 1));

    // And when it's one that Gremlin can do again, it isn't still wrong.
    engine.reload().unwrap();
    run(&engine, RunRequest::default());
    write(dir.path(), "tests/known.sql", &sql("status", ""));
    let state = attempt(&engine, &rig);
    let known = light(&state, "known on stg_orders");
    assert_eq!((state.verdict, known.turn, known.waited()), (Some(Verdict::Red), Turn::Still, true), "{:#?}", state.lights);
    assert_eq!(state.said, ["This isn't it yet: known on stg_orders fails."]);

    // One that only warns can also find less than before.
    let warns = |sql: String| format!("{{{{ config(severity='warn') }}}} {sql}");
    let dir = shop(&[("tests/known.sql", &warns(sql("status", " or id = 1"))), ("models/schema.yml", "")]);
    let (engine, rig) = ran(dir.path());
    write(dir.path(), "tests/known.sql", &warns(sql("state", "")));
    write(dir.path(), "models/stg_orders.sql", "select id, customer, amount, status as state from {{ source('raw', 'orders') }}");
    let state = attempt(&engine, &rig);
    let known = light(&state, "known on stg_orders");
    assert_eq!((state.verdict, known.turn, known.unsure), (Some(Verdict::Fine), Turn::Still, true), "{:#?}", state.lights);
    assert_eq!(state.said, ["Nothing fails, just like before.", doubt]);
}

#[test]
fn a_weaker_check_that_fails_anyway_still_breaks_something() {
    let dir = shop(&[("models/schema.yml", &checked("not_null"))]);
    let (engine, rig) = ran(dir.path());
    write(dir.path(), "models/schema.yml", &checked("{not_null: {config: {where: \"id <> 1\"}}}"));
    write(
        dir.path(),
        "models/stg_orders.sql",
        "select id, customer, amount, case when id = 3 then status end as status from {{ source('raw', 'orders') }}",
    );
    let state = attempt(&engine, &rig);
    assert_eq!((state.verdict, light(&state, "not_null on stg_orders.status").turn), (Some(Verdict::Broken), Turn::Broken));
    assert_eq!(state.said[0], "This breaks something: not_null on stg_orders.status fails.");
}

#[test]
fn a_check_is_still_the_same_when_its_model_gets_another_name_or_place() {
    let dir = shop(&[
        ("raw/orders.csv", "id,customer,amount,status\n1,ann,10,paid\n2,bob,20,paid\n3,,30,open\n"),
        ("models/people.sql", "{{ config(materialized='ephemeral') }} select customer, amount from {{ ref('stg_orders') }}"),
        ("models/rich.sql", "{{ config(materialized='table') }} select * from {{ ref('people') }}"),
        (
            "models/schema.yml",
            "models:\n  - {name: people, columns: [{name: customer, data_tests: [not_null]}]}\n  - {name: customers, columns: [{name: total, data_tests: [not_null]}]}\n",
        ),
    ]);
    let (engine, rig) = ran(dir.path());
    assert_eq!(state(&engine, "model.rich").status, Status::Skipped);
    // This is a real fix, although the SQL of the model is in that of the check.
    edit(dir.path(), "models/people.sql", "customer, amount", "coalesce(customer, 'nobody') as customer, amount");
    let state = attempt(&engine, &rig);
    assert_eq!(
        (state.verdict, light(&state, "not_null on people.customer").turn),
        (Some(Verdict::Fixed), Turn::Fixed),
        "{:#?}",
        state.said
    );
    assert_eq!(state.said, ["This fixes it. Nothing fails any more."]);
    engine.reload().unwrap();
    run(&engine, RunRequest::default());

    edit(dir.path(), "models/customers.sql", "materialized='table'", "materialized='view', alias='clients'");
    let state = attempt(&engine, &rig);
    assert_eq!((state.verdict, state.items.len(), state.lights.len()), (Some(Verdict::Fine), 0, 0), "{:#?}", state.lights);
    assert_eq!(
        state.notes,
        [
            "These get another name in the database: customers (main.clients, was main.customers).",
            "These are stored in another way: customers (a view, was a table)."
        ]
    );

    // Without a table of its own, whoever looks at that finds nothing new.
    write(
        dir.path(),
        "models/customers.sql",
        "{{ config(materialized='ephemeral') }} select customer, sum(amount) as total from {{ ref('stg_orders') }} group by 1",
    );
    let state = attempt(&engine, &rig);
    assert_eq!((state.verdict, names(&state), state.lights.len()), (Some(Verdict::Fine), vec!["customers"], 0), "{:#?}", state.lights);
    assert_eq!(item(&state, "customers").cargo.change, Change::Gone);
}

#[test]
fn a_problem_that_was_there_already_is_not_the_fault_of_a_change() {
    // Nobody ever got to this one.
    let dir = shop(&[("models/broken.sql", "select nope from {{ ref('stg_orders') }}")]);
    let engine = Arc::new(Engine::open(dir.path()).unwrap());
    run(&engine, RunRequest { node: Some("model.big".into()), ..RunRequest::default() });
    let rig = Rig::beside(&engine);
    edit(dir.path(), "models/big.sql", "> 15", "> 25");
    let state = attempt(&engine, &rig);
    assert_eq!((state.verdict, state.faults.len(), state.faults[0].new), (Some(Verdict::Red), 1, false));
    assert_eq!(names(&state).into_iter().collect::<BTreeSet<_>>(), BTreeSet::from(["big", "other"]));
    assert_eq!((item(&state, "other").cargo.change, item(&state, "other").back), (Change::New, false));
    assert!(state.notes.is_empty(), "{:?}", state.notes);

    // Both versions of a check on raw data see what's there now.
    let sources = |values: &str| {
        format!(
            "sources:\n  - name: raw\n    meta: {{external_location: \"raw/{{name}}.csv\"}}\n    tables: [{{name: orders, columns: [{{name: status, data_tests: [{{accepted_values: {{arguments: {{values: [{values}]}}}}}}]}}]}}]\n"
        )
    };
    let dir = shop(&[("models/sources.yml", &sources("paid, open"))]);
    let (engine, rig) = ran(dir.path());
    write(dir.path(), "raw/orders.csv", "id,customer,amount,status\n1,ann,10,paid\n2,bob,20,lost\n3,ann,30,open\n");
    write(dir.path(), "models/sources.yml", &sources("paid, open, gone"));
    let state = attempt(&engine, &rig);
    let name = "accepted_values on raw.orders.status";
    assert_eq!((state.verdict, light(&state, name).turn, light(&state, name).elsewhere), (Some(Verdict::Red), Turn::Still, true));
    assert_eq!(state.said[0], format!("This isn't because of your change, but something else is wrong now: {name} fails."));
}

#[test]
fn what_the_change_no_longer_needs_does_not_count() {
    let names_yml =
        "sources:\n  - name: raw\n    meta: {external_location: \"raw/{name}.csv\"}\n    tables: [{name: orders}, {name: names}]\n";
    let dir = shop(&[
        ("raw/names.csv", "customer,city\nann,Oslo\nbob,Bergen\n"),
        ("models/sources.yml", names_yml),
        ("models/people.sql", "{{ config(materialized='table') }} select * from {{ source('raw', 'names') }}"),
        ("models/schema.yml", "models: [{name: people, columns: [{name: customer, data_tests: [unique]}]}]\n"),
        (
            "models/big.sql",
            "{{ config(materialized='table') }} select c.*, p.city from {{ ref('customers') }} as c left join {{ ref('people') }} as p using (customer)",
        ),
    ]);
    let (engine, rig) = ran(dir.path());
    // The old version would wait for people now, and the new one doesn't read that any more.
    write(dir.path(), "raw/names.csv", "customer,city\nann,Oslo\nann,Bergen\n");
    write(dir.path(), "models/big.sql", "{{ config(materialized='table') }} select * from {{ ref('customers') }}");
    let state = rig.work(rig.start().unwrap(), &Wish::default()).unwrap();
    assert_eq!((state.verdict, names(&state), state.lights.len()), (Some(Verdict::Fine), vec!["big"], 0), "{:#?}", state.lights);
    assert!(state.notes[0].starts_with("Something else changed since the last run too"), "{:?}", state.notes);
    drop(engine);
}

#[test]
fn a_table_that_goes_on_says_what_it_leaves_out() {
    let history = "{{ config(materialized='incremental', unique_key='id') }} select id, amount from {{ ref('stg_orders') }}
        {% if is_incremental() %} where id > (select max(id) from {{ this }}) {% endif %}";
    let dir = shop(&[("models/history.sql", history)]);
    let (engine, rig) = ran(dir.path());
    edit(dir.path(), "models/history.sql", "id, amount from", "id, amount * 100 as amount from");
    let state = attempt(&engine, &rig);
    assert_eq!((state.verdict, state.items.len()), (Some(Verdict::Same), 0), "{:#?}", state.items);
    assert_eq!(state.notes, ["history keeps the rows it has, so only new rows are different. With a full refresh, it starts over."]);
    // That's not worth mentioning when nothing it's made of is any different.
    edit(dir.path(), "models/history.sql", "id, amount * 100 as amount from", "id, amount from");
    edit(dir.path(), "models/big.sql", "> 15", "> 25");
    let state = attempt(&engine, &rig);
    assert_eq!((names(&state), state.notes.len()), (vec!["big"], 0), "{:?}", state.notes);
    // Even types that have nothing in common can be compared.
    edit(dir.path(), "models/big.sql", "select *", "select customer, date '2026-01-01' as total");
    let state = attempt(&engine, &rig);
    assert_eq!(item(&state, "big").cargo.retyped.len(), 1);
    assert!(!rig.examples(&state.id, "model.big").unwrap().now.rows.is_empty());
}

/// Does something as soon as a try is looking for differences.
fn meanwhile(rig: &Rig, act: impl FnOnce() + Send) -> anyhow::Result<State> {
    when(rig, "\"stage\":\"comparing\"", act)
}

/// Does something as soon as there's news with this in it.
fn when(rig: &Rig, news: &str, act: impl FnOnce() + Send) -> anyhow::Result<State> {
    let mut events = rig.subscribe();
    thread::scope(|scope| {
        scope.spawn(move || {
            while let Ok(event) = events.blocking_recv() {
                if event.contains(news) {
                    return act();
                }
            }
        });
        rig.work(rig.start().unwrap(), &Wish::default())
    })
}

#[test]
fn it_notices_what_happens_meanwhile() {
    let slow = "{{ config(materialized='table') }} select count(*) as n from range(200000000) as t(i) where i % 7 = 3
        union all select count(*) from {{ ref('stg_orders') }}";
    let dir = shop(&[("models/big.sql", slow)]);
    let (engine, rig) = ran(dir.path());
    edit(dir.path(), "models/big.sql", "count(*) from {{", "-count(*) from {{");
    let state = meanwhile(&rig, || write(dir.path(), "models/other.sql", "select 1 as orders")).unwrap();
    assert!(state.outdated && rig.state().outdated && state.good());
    let error =
        meanwhile(&rig, || write(dir.path(), "raw/orders.csv", "id,customer,amount,status\n1,ann,10,paid\n")).unwrap_err().to_string();
    assert_eq!(error, "The raw data changed while I was trying this, so I can't tell what your change does. Try it again.");
    assert!(rig.attempt().is_none() && rig.state().stage == Stage::Empty);
    drop(engine);
}

#[test]
fn another_profile_can_lead_to_other_data() {
    let output = |name: &str| {
        format!(
            "{name}: {{target: dev, outputs: {{dev: {{type: duckdb, path: {name}.duckdb, attach: [{{path: {name}/till.duckdb, alias: till}}]}}}}}}\n"
        )
    };
    let dir = project(&[
        ("dbt_project.yml", "name: shop\nprofile: one\n"),
        ("profiles.yml", &(output("one") + &output("two"))),
        ("models/sources.yml", "sources: [{name: till, database: till, schema: main, tables: [{name: sales}]}]\n"),
        ("models/total.sql", "{{ config(materialized='table') }} select sum(amount) as total from {{ source('till', 'sales') }}"),
        ("models/one.sql", "{{ config(materialized='table') }} select 1 as n"),
    ]);
    for (folder, amount) in [("two", 200), ("one", 100)] {
        fs::create_dir(dir.path().join(folder)).unwrap();
        let conn = duckdb::Connection::open(dir.path().join(folder).join("till.duckdb")).unwrap();
        conn.execute_batch(&format!("CREATE TABLE sales AS SELECT {amount} AS amount")).unwrap();
    }
    thread::sleep(Duration::from_millis(1100));
    let (engine, rig) = ran(dir.path());
    write(dir.path(), "dbt_project.yml", "name: shop\nprofile: two\n");
    let state = attempt(&engine, &rig);
    assert_eq!((state.verdict, names(&state), state.same), (Some(Verdict::Fine), vec!["total"], 1));
    assert!(state.notes[0].starts_with("The project reads other databases than in the last run"), "{:?}", state.notes);
    let rows = rig.examples(&state.id, "model.total").unwrap();
    assert_eq!([&rows.before.rows, &rows.now.rows], [&vec![vec![Some("100".to_string())]], &vec![vec![Some("200".to_string())]]]);
}

#[test]
fn a_try_can_be_stopped() {
    let slow = "{{ config(materialized='table') }} select count(*) as n from range(100000000000) as t(i) where i % 7 = 3";
    let dir = shop(&[]);
    let (engine, rig) = ran(dir.path());
    let before = results(&engine.states());
    write(dir.path(), "models/big.sql", slow);
    let shift = rig.start().unwrap();
    let stopper = engine.clone();
    let stop = thread::spawn(move || {
        thread::sleep(Duration::from_millis(1500));
        stopper.stop();
    });
    let start = Instant::now();
    let error = rig.work(shift, &Wish::default()).unwrap_err();
    stop.join().unwrap();
    assert!(error.is::<Stopped>() && start.elapsed() < Duration::from_secs(20), "{error:#}");
    assert_eq!((rig.state().stage, results(&engine.states())), (Stage::Empty, before));
    assert!(rig.attempt().is_none());
    // And there's room for the next one.
    write(dir.path(), "models/big.sql", "select 1 as n");
    assert_eq!(attempt(&engine, &rig).verdict, Some(Verdict::Fine));
}

#[test]
fn new_raw_data_counts_even_when_the_change_leaves_it_out() {
    let dir = shop(&[]);
    let (engine, rig) = ran(dir.path());
    // This order doesn't count, so every table stays the way it is. Without the change, none of them would.
    write(dir.path(), "raw/orders.csv", "id,customer,amount,status\n1,ann,10,paid\n2,bob,20,paid\n3,ann,30,open\n4,cat,-5,paid\n");
    write(dir.path(), "models/stg_orders.sql", "select * from {{ source('raw', 'orders') }} where amount > 0");
    let state = attempt(&engine, &rig);
    assert_eq!((state.verdict, names(&state)), (Some(Verdict::Fine), vec!["stg_orders", "customers", "other"]), "{:#?}", state.items);
    assert_eq!((item(&state, "stg_orders").cargo.before, item(&state, "stg_orders").cargo.after), (Some(4), Some(3)));
    assert!(state.notes[0].starts_with("Something else changed since the last run too"), "{:?}", state.notes);

    // Without the old files nobody can tell which of the two it is.
    let dir = shop(&[]);
    let (engine, rig) = ran(dir.path());
    fs::remove_dir_all(dir.path().join(".gremlin/last-run")).unwrap();
    write(dir.path(), "raw/orders.csv", "id,customer,amount,status\n1,ann,10,paid\n2,bob,20,lost\n3,ann,30,open\n");
    edit(dir.path(), "models/big.sql", "> 15", "> 25");
    let state = attempt(&engine, &rig);
    assert_eq!(state.verdict, Some(Verdict::Broken));
    let said = "Something is wrong that wasn't in the last run: accepted_values on stg_orders.status fails.";
    assert_eq!(state.said, [said]);
}

#[test]
fn another_check_sees_what_the_next_run_gives_it() {
    let known = |names: &str| {
        SCHEMA.replace(
            "{name: customer, data_tests: [unique]}",
            &format!("{{name: customer, data_tests: [{{accepted_values: {{arguments: {{values: [{names}]}}}}}}]}}"),
        )
    };
    let dir = shop(&[("models/schema.yml", &known("ann, bob"))]);
    let (engine, rig) = ran(dir.path());
    // The table that it looks at is older than this.
    write(dir.path(), "raw/orders.csv", "id,customer,amount,status\n1,ann,10,paid\n2,bob,20,paid\n3,ann,30,open\n4,cat,40,paid\n");
    write(dir.path(), "models/schema.yml", &known("ann, bob, dan"));
    let state = attempt(&engine, &rig);
    let name = "accepted_values on customers.customer";
    assert_eq!((state.verdict, light(&state, name).turn, light(&state, name).elsewhere), (Some(Verdict::Red), Turn::Still, true));
    write(dir.path(), "models/schema.yml", &known("ann, bob, cat"));
    let state = attempt(&engine, &rig);
    assert_eq!((state.verdict, light(&state, name).turn), (Some(Verdict::Fixed), Turn::Fixed));

    // Someone edited one of them before a run that left it out, so it never got to look.
    let dir = shop(&[]);
    let (engine, rig) = ran(dir.path());
    write(dir.path(), "models/schema.yml", &known("ann"));
    engine.reload().unwrap();
    run(&engine, RunRequest { node: Some("model.other".into()), ..RunRequest::default() });
    let state = attempt(&engine, &rig);
    assert_eq!(state.edits.iter().map(|edit| (edit.path.as_str(), edit.change)).collect::<Vec<_>>(), [("customers", Change::Changed)]);
    assert_eq!(state.said, [format!("This isn't it yet: {name} still fails.")]);
    // After a run that gets there, there's nothing left to try. Not even for what that check holds back.
    run(&engine, RunRequest::default());
    let error = rig.work(rig.start().unwrap(), &Wish::default()).unwrap_err().to_string();
    assert!(error.starts_with("Nothing in the project changed"), "{error}");
}

#[test]
fn what_nobody_got_to_before_is_not_still_wrong() {
    // Without the change, the new raw data keeps everyone from getting to customers.
    let dir = shop(&[]);
    let (engine, rig) = ran(dir.path());
    write(dir.path(), "raw/orders.csv", "id,customer,amount,status\n1,ann,10,paid\n1,bob,20,paid\n3,ann,30,open\n");
    write(dir.path(), "models/stg_orders.sql", "select distinct on (id) * from {{ source('raw', 'orders') }}");
    write(dir.path(), "models/customers.sql", "{{ config(materialized='table') }} select nope from {{ ref('stg_orders') }}");
    let state = attempt(&engine, &rig);
    let fault = &state.faults[0];
    assert_eq!((state.faults.len(), fault.new, fault.waited, fault.elsewhere), (1, false, true, false));
    assert_eq!(
        (state.verdict, state.said[0].as_str()),
        (Some(Verdict::Red), "This fixes something, but not everything: customers can't be built.")
    );

    // The same for a check, which is also another one now that only dbt can do.
    let known = |more: &str| format!("select customer from {{{{ ref('customers') }}}} where total < 0{more}");
    let one = |values: &str| checked(&format!("{{accepted_values: {{arguments: {{values: [{values}]}}}}}}"));
    let dir = shop(&[("tests/known.sql", &known("")), ("models/schema.yml", &one("paid"))]);
    let (engine, rig) = ran(dir.path());
    write(dir.path(), "models/schema.yml", &one("paid, open"));
    write(dir.path(), "tests/known.sql", &known(" and {{ graph.nodes | length }} > 0"));
    let state = attempt(&engine, &rig);
    let known = light(&state, "known on customers");
    assert_eq!((state.verdict, known.turn, known.unsure), (Some(Verdict::Fixed), Turn::Changed, true), "{:#?}", state.lights);
    assert!(state.said.contains(&"I can't tell whether known on customers still finds as much as before. Make sure that it does.".into()));
}

#[test]
fn it_says_so_when_an_older_gremlin_did_the_last_run() {
    let one = |values: &str| checked(&format!("{{accepted_values: {{arguments: {{values: [{values}]}}}}}}"));
    let dir = shop(&[("models/schema.yml", &one("paid"))]);
    drop(ran(dir.path()));
    // That one didn't keep the files, and didn't write down which version of a check it was.
    fs::remove_dir_all(dir.path().join(".gremlin/last-run")).unwrap();
    let conn = duckdb::Connection::open(dir.path().join(".gremlin/workshop.duckdb")).unwrap();
    let forget = r#"UPDATE _gremlin.state SET json = regexp_replace(json, '"fingerprint":"[0-9a-f]+"\}', '"fingerprint":""}', 'g')"#;
    conn.execute_batch(forget).unwrap();
    drop(conn);
    let engine = Arc::new(Engine::open(dir.path()).unwrap());
    let rig = Rig::beside(&engine);
    write(dir.path(), "models/schema.yml", &one("paid, open"));
    edit(dir.path(), "models/big.sql", "> 15", "> 25");
    let state = attempt(&engine, &rig);
    let name = "accepted_values on stg_orders.status";
    assert_eq!((state.verdict, light(&state, name).turn, light(&state, name).unsure), (Some(Verdict::Fixed), Turn::Fixed, true));
    assert_eq!(state.said[1], format!("I can't tell whether {name} still finds as much as before. Make sure that it does."));
}

#[cfg(unix)]
#[test]
fn a_database_can_lead_somewhere_else_halfway() {
    let dir = project(&[
        ("dbt_project.yml", "name: shop\nprofile: shop\n"),
        (
            "profiles.yml",
            "shop: {target: dev, outputs: {dev: {type: duckdb, path: shop.duckdb, attach: [{path: now/till.duckdb, alias: till}]}}}\n",
        ),
        ("models/sources.yml", "sources: [{name: till, database: till, schema: main, tables: [{name: sales}]}]\n"),
        ("models/total.sql", "{{ config(materialized='table') }} select sum(amount) as total from {{ source('till', 'sales') }}"),
        ("models/one.sql", "{{ config(materialized='table') }} select 1 as n"),
    ]);
    for (folder, amount) in [("two", 200), ("one", 100)] {
        fs::create_dir(dir.path().join(folder)).unwrap();
        let conn = duckdb::Connection::open(dir.path().join(folder).join("till.duckdb")).unwrap();
        conn.execute_batch(&format!("CREATE TABLE sales AS SELECT {amount} AS amount")).unwrap();
    }
    let link = dir.path().join("now");
    std::os::unix::fs::symlink("one", &link).unwrap();
    thread::sleep(Duration::from_millis(1100));
    let (engine, rig) = ran(dir.path());
    let slow = "{{ config(materialized='table') }} select -sum(amount) + 0 * (select count(*) from range(1000000000) as t(i) where i % 7 = 3) as total from {{ source('till', 'sales') }}";
    write(dir.path(), "models/total.sql", slow);
    let start = Instant::now();
    let error = when(&rig, r#""status":"running""#, || {
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink("two", &link).unwrap();
    });
    let error = error.unwrap_err().to_string();
    assert_eq!(error, "One of the databases in profiles.yml leads to another file than a moment ago. Try it again.");
    assert!(start.elapsed() < Duration::from_secs(60) && rig.attempt().is_none());
    // The next one is about the new file.
    let state = attempt(&engine, &rig);
    assert_eq!(rig.examples(&state.id, "model.total").unwrap().now.rows, [[Some("-200".to_string())]]);
}

#[test]
fn an_edited_profile_can_change_more_than_that() {
    let dir = project(&[
        ("dbt_project.yml", "name: shop\nprofile: shop\n"),
        (
            "profiles.yml",
            "shop: {target: dev, outputs: {dev: {type: duckdb, path: shop.duckdb, attach: [{path: till.duckdb, alias: till}]}}}\n",
        ),
        ("models/sources.yml", "sources: [{name: till, database: till, schema: main, tables: [{name: sales}]}]\n"),
        ("models/total.sql", "{{ config(materialized='table') }} select sum(amount) as total from {{ source('till', 'sales') }}"),
        ("models/one.sql", "{{ config(materialized='table') }} select 1 as n"),
    ]);
    let conn = duckdb::Connection::open(dir.path().join("till.duckdb")).unwrap();
    conn.execute_batch("CREATE TABLE sales AS SELECT 100 AS amount").unwrap();
    drop(conn);
    thread::sleep(Duration::from_millis(1100));
    let (engine, rig) = ran(dir.path());
    write(dir.path(), "models/one.sql", "{{ config(materialized='table') }} select 2 as n");
    assert!(attempt(&engine, &rig).notes.is_empty());
    thread::sleep(Duration::from_millis(1100));
    let text = fs::read_to_string(dir.path().join("profiles.yml")).unwrap();
    write(dir.path(), "profiles.yml", &(text + "# Someone was here.\n"));
    let state = attempt(&engine, &rig);
    assert_eq!((names(&state), state.notes.len()), (vec!["one"], 1), "{:?}", state.notes);
    assert!(state.notes[0].starts_with("Someone edited profiles.yml since the last run."), "{:?}", state.notes);
}
