//! Lets the gremlin look for ideas in small real projects with a mistake in them. Whatever it promises also happens in a real run.

mod common;

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::Duration,
};

use common::{cells, project, run, write};
use gremlin::{
    engine::Engine,
    floor::{Factory, NodeState, RaidRequest, RunRequest},
    idea::{About, Idea, Ideas, Kind, Mark, Stage, State, keep},
    rig::{Rig, Turn, Verdict, Wish},
};
use serde_json::Value;
use tempfile::TempDir;

struct Lab {
    engine: Arc<Engine>,
    rig: Arc<Rig>,
    ideas: Ideas,
}

/// A project that was run once, and the gremlin next to it.
fn ran(root: &Path) -> Lab {
    let engine = Arc::new(Engine::open(root).unwrap());
    run(&engine, RunRequest::default());
    let rig = Arc::new(Rig::beside(&engine));
    let ideas = Ideas::beside(&engine, &rig);
    Lab { engine, rig, ideas }
}

impl Lab {
    /// Asks for ideas. Each of them does in a real run what it promises, and nothing in the project or the workshop is different.
    fn think(&self, name: Option<&str>) -> State {
        self.think_about(&About::Trail(name.map(String::from)))
    }

    fn think_about(&self, about: &About) -> State {
        let (before, files) = (results(&self.engine.states()), files(&self.engine.root));
        let state = self.ideas.think(self.rig.start().unwrap(), about, None).unwrap();
        assert_eq!(state.stage, Stage::Done);
        assert_eq!(results(&self.engine.states()), before, "It did something to the workshop");
        assert_eq!(self::files(&self.engine.root), files, "It did something to the project");
        state.ideas.iter().filter(|idea| idea.blanks.is_empty()).for_each(|idea| self.proves(idea));
        state
    }

    /// In another workshop, because this one still has to be the way it was.
    fn proves(&self, idea: &Idea) {
        let result = idea.result.as_ref().unwrap();
        let promised = results(&self.rig.this_attempt(&result.id).unwrap().engine.states());
        let copy = tempfile::tempdir().unwrap();
        copy_all(&self.engine.root, copy.path());
        idea.keep(copy.path(), &[]).unwrap();
        let real = Engine::open(copy.path()).unwrap();
        run(&real, RunRequest { full_refresh: result.full_refresh, ..RunRequest::default() });
        assert_eq!(results(&real.states()), promised, "{} did something else", idea.what);
        drop(real);
        keep::take_out(copy.path(), &idea.id).unwrap();
        assert_eq!(files(copy.path()), files(&self.engine.root), "{} left something behind", idea.what);
    }

    fn text(&self, path: &str) -> String {
        fs::read_to_string(self.engine.root.join(path)).unwrap()
    }
}

/// What happens in a run, without the time that it took.
fn results(states: &BTreeMap<String, NodeState>) -> Vec<String> {
    let checks = |state: &NodeState| state.checks.iter().map(|(id, c)| format!("{id} {:?} {:?}", c.status, c.failures)).collect::<Vec<_>>();
    states.iter().map(|(id, s)| format!("{id} {:?} {:?} {:?}", s.status, s.rows, checks(s))).collect()
}

/// Every file of a project, apart from what Gremlin has for itself.
fn files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut all = BTreeMap::new();
    for entry in fs::read_dir(root).unwrap().flatten().filter(|entry| entry.file_name() != ".gremlin") {
        let path = entry.path();
        if path.is_dir() {
            all.extend(files(&path).into_iter().map(|(name, text)| (Path::new(&entry.file_name()).join(name), text)));
        } else {
            all.insert(entry.file_name().into(), fs::read(&path).unwrap());
        }
    }
    all
}

fn copy_all(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap().flatten() {
        let (path, copy) = (entry.path(), to.join(entry.file_name()));
        if path.is_dir() { copy_all(&path, &copy) } else { fs::copy(&path, &copy).map(drop).unwrap() }
    }
}

/// A copy of the example, which has a mistake in its data.
fn harbour() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("harbour-bikes");
    gremlin::example::unpack(&root).unwrap();
    (dir, root)
}

/// The new lines of an idea.
fn new(idea: &Idea) -> Vec<&str> {
    idea.lines.iter().filter(|line| line.mark == Mark::New).map(|line| line.text.as_str()).collect()
}

/// What it has in mind, in a few words.
fn kinds(state: &State) -> Vec<Kind> {
    state.ideas.iter().map(|idea| idea.kind).collect()
}

/// How many rows there are of something before and after, in the tries of an idea.
fn moves(result: &gremlin::rig::State, name: &str) -> (Option<u64>, Option<u64>) {
    let item = result.items.iter().find(|item| item.cargo.name == name);
    item.map(|item| (item.cargo.before, item.cargo.after)).unwrap_or_default()
}

fn typed(texts: &[&str]) -> Vec<String> {
    texts.iter().map(|text| text.to_string()).collect()
}

const RAW: &str = "sources:\n  - name: raw\n    meta: {external_location: \"raw/{name}.csv\"}\n    tables: [{name: orders}]\n";
const ORDERS: &str = "id,shop,status,amount\n1,A,paid,10\n2,B,paid,20\n3,A,open,30\n4,B,paid,40\n";

/// A shop with these files instead of the good ones.
fn shop(changed: &[(&str, &str)]) -> TempDir {
    let mut files = vec![
        ("raw/orders.csv", ORDERS),
        ("models/sources.yml", RAW),
        ("seeds/shops.csv", "shop,city\nA,Lund\nB,Oslo\n"),
        ("models/stg_orders.sql", "select id as order_id, shop, status, amount\nfrom {{ source('raw', 'orders') }}\n"),
        (
            "models/totals.sql",
            "{{ config(materialized='table') }}\nselect shop, sum(amount) as amount from {{ ref('stg_orders') }} group by 1\n",
        ),
        ("models/schema.yml", SCHEMA),
    ];
    for change in changed {
        files.retain(|(path, _)| path != &change.0);
        files.push(*change);
    }
    project(&files)
}

const SCHEMA: &str = "models:
  - name: stg_orders
    columns:
      - name: order_id
        data_tests: [unique, not_null]
      - name: status
        data_tests:
          - accepted_values:
              arguments:
                values: [paid, open]
      - name: shop
        data_tests:
          - not_null
          - relationships:
              arguments: {to: ref('shops'), field: shop}
";

#[test]
fn it_can_fix_the_example() {
    let (_dir, root) = harbour();
    let lab = ran(&root);
    let before = files(&root);
    let state = lab.think(None);
    assert_eq!((state.what.as_str(), kinds(&state)), ("relationships on station_visits.station_id", vec![Kind::Row, Kind::Skip]));
    assert!(state.notes.is_empty(), "{:?}", state.notes);
    let [row, skip] = &state.ideas[..] else { panic!() };

    // A row, with room for what only people know.
    assert_eq!(
        (row.what.as_str(), row.patch.file.as_str(), row.name.as_str()),
        ("Add ST-25 to stations", "seeds/stations.csv", "stations")
    );
    assert_eq!((new(row), row.lines.last().unwrap().number), (vec!["ST-25,,,,"], 26));
    let blanks: Vec<_> = row.blanks.iter().map(|b| (b.column.as_str(), b.kind.as_str(), b.like.as_str(), b.needed)).collect();
    assert_eq!(
        blanks,
        [
            ("station_name", "text", "Beacon Park", false),
            ("latitude", "a number", "55.70348", false),
            ("longitude", "a number", "12.58260", false),
            ("docks", "a whole number", "14", false)
        ]
    );
    let result = row.result.as_ref().unwrap();
    assert_eq!((result.verdict, moves(result, "stations")), (Some(Verdict::Fixed), (Some(24), Some(25))));
    assert!(row.later.is_none() && result.items.iter().any(|item| item.cargo.name == "station_balance" && item.back));

    // Or without those trips. Nothing fails then either, so it has to say what else that changes.
    assert_eq!((skip.what.as_str(), skip.patch.file.as_str()), ("Leave 51 rows out of stg_trips", "models/staging/stg_trips.sql"));
    assert_eq!(new(skip), ["where end_station_id is distinct from 'ST-25'"]);
    let (result, later) = (skip.result.as_ref().unwrap(), skip.later.as_ref().unwrap());
    assert_eq!((result.verdict, result.full_refresh, moves(result, "stg_trips")), (Some(Verdict::Fixed), false, (Some(5248), Some(5197))));
    assert!(result.said[1].starts_with("These have fewer rows than before: stg_trips (51), station_visits (102)."), "{:?}", result.said);
    assert!(result.outlets.iter().any(|outlet| outlet.name == "City dashboard"));
    assert_eq!((result.lasting.clone(), moves(result, "bikes_due_for_service")), (vec!["trip_history".into()], (None, None)));
    assert_eq!((later.full_refresh, moves(later, "bikes_due_for_service")), (true, (Some(29), Some(27))));

    // Whatever someone types only becomes cells, and only when it fits.
    let keep = |cells: &[&str]| lab.ideas.keep(&row.id, &typed(cells)).map(|kept| kept.patch.text).map_err(|why| why.to_string());
    assert_eq!(keep(&["Pier", "55.7", "12.6", "many"]).unwrap_err(), "docks needs a whole number, and \"many\" would turn it into text.");
    assert_eq!(keep(&["Pier", "55.7", "12.6", "1.5"]).unwrap_err(), "docks needs a whole number, and \"1.5\" would turn it into a number.");
    assert!(keep(&["Pier\nST-26,x,1,1,1", "55.7", "12.6", "1"]).unwrap_err().contains("has to fit on one line"));
    assert!(keep(&["Pier"]).unwrap_err().starts_with("Something is missing"));
    assert_eq!(files(&root), before);
    assert_eq!(keep(&["The \"Old\" Pier, north", "55.7", "12.6", ""]).unwrap(), "ST-25,\"The \"\"Old\"\" Pier, north\",55.7,12.6,\n");
    let kept = lab.ideas.kept();
    assert_eq!((kept.len(), kept[0].what.as_str(), kept[0].stands), (1, "Add ST-25 to stations", true));
    // That's not what it tried, so it looks again.
    lab.ideas.follow_up(lab.rig.start().unwrap(), &row.id).unwrap();
    let now = lab.rig.state();
    assert_eq!((now.verdict, now.outdated, now.idea), (Some(Verdict::Fixed), false, None));
    assert!(lab.rig.still_fits(&now.id).is_ok());
    let rows = lab.rig.examples(&now.id, "seed.stations").unwrap();
    assert_eq!(rows.now.rows[0][1].as_deref(), Some("The \"Old\" Pier, north"));

    lab.engine.reload().unwrap();
    assert!(run(&lab.engine, RunRequest::default()).done > 0 && lab.engine.trail(None).unwrap().is_some_and(|trail| trail.warns));
    lab.ideas.take_out(&row.id).unwrap();
    assert_eq!(files(&root), before);
    assert!(lab.ideas.kept().is_empty());
}

#[test]
fn people_look_at_an_idea_before_it_is_in_a_file() {
    let (_dir, root) = harbour();
    let lab = ran(&root);
    let state = lab.think(None);
    let skip = &state.ideas[1];
    let id = &skip.result.as_ref().unwrap().id;
    // They're all there at once, next to a change of someone's own.
    write(&root, "models/extra.sql", "select 1 as n");
    let own = lab.rig.work(lab.rig.start().unwrap(), &Wish::default()).unwrap();
    assert_eq!((own.verdict, lab.rig.state().id == own.id), (Some(Verdict::Red), true));
    lab.ideas.project_changed();
    assert!(lab.ideas.state().ideas.iter().all(|idea| idea.result.as_ref().unwrap().outdated));
    assert!(lab.ideas.keep(&skip.id, &[]).unwrap_err().to_string().contains("The files have changed since I tried this"));
    fs::remove_file(root.join("models/extra.sql")).unwrap();
    lab.ideas.project_changed();
    assert!(lab.ideas.state().ideas.iter().all(|idea| !idea.result.as_ref().unwrap().outdated));

    let mut events = lab.rig.subscribe();
    lab.ideas.show(&skip.id).unwrap();
    // Whoever watches gets to see that factory too, once it's clear which one it is.
    let heard: Vec<Value> = std::iter::from_fn(|| events.try_recv().ok()).map(|event| serde_json::from_str(&event).unwrap()).collect();
    let is_it = |event: &Value| event["type"] == "rig" && event["rig"]["id"] == **id;
    let is_there =
        |event: &Value| event["type"] == "snapshot" && event["floor"] == "try" && event["states"]["model.stg_trips"]["rows"] == 5197;
    let order = (heard.iter().position(is_it), heard.iter().position(is_there));
    assert!(order.0.is_some() && order.0 < order.1, "{order:?}");
    let shown = lab.rig.state();
    assert_eq!((&shown.id, shown.idea.as_ref(), shown.outdated), (id, Some(&skip.id), false));
    assert_eq!(lab.rig.examples(id, "model.stg_trips").unwrap().before.rows.len(), 5);
    // It isn't in the file, so a run wouldn't do that.
    assert_eq!(lab.rig.still_fits(id).unwrap_err().to_string(), "That's only an idea so far. Put it in the file first.");
    // It's still only an idea when something else changes, and nobody's own try.
    write(&root, "models/extra.sql", "select 1 as n");
    lab.rig.project_changed();
    assert_eq!((lab.rig.state().idea.as_ref(), lab.rig.state().outdated), (Some(&skip.id), true));
    fs::remove_file(root.join("models/extra.sql")).unwrap();
    lab.rig.project_changed();
    assert!(!lab.rig.state().outdated);
    lab.ideas.keep(&skip.id, &[]).unwrap();
    assert_eq!((lab.rig.state().idea, lab.rig.state().outdated), (None, false));
    assert!(lab.rig.still_fits(id).is_ok());
    lab.ideas.take_out(&skip.id).unwrap();
    assert_eq!(lab.rig.state().idea.as_ref(), Some(&skip.id));

    // Someone else edits that file, so it stays the way it is.
    lab.ideas.keep(&skip.id, &[]).unwrap();
    let text = lab.text("models/staging/stg_trips.sql");
    write(&root, "models/staging/stg_trips.sql", &format!("{text}-- why\n"));
    lab.rig.project_changed();
    lab.ideas.project_changed();
    assert!(lab.rig.state().outdated && lab.rig.state().idea.is_none() && !lab.ideas.kept()[0].stands);
    assert!(lab.ideas.take_out(&skip.id).unwrap_err().to_string().contains("Someone edited models/staging/stg_trips.sql since then"));

    // Nothing of it is left when they're gone.
    lab.ideas.discard();
    assert_eq!((lab.ideas.state().stage, lab.rig.state().stage), (Stage::Empty, gremlin::rig::Stage::Empty));
    let rooms = fs::read_dir(root.join(".gremlin/rehearsals")).unwrap().flatten().filter(|entry| entry.path().is_dir());
    assert_eq!(rooms.count(), 0);
    assert!(lab.ideas.keep(&skip.id, &[]).unwrap_err().to_string().contains("I don't have that idea any more"));
}

#[test]
fn a_new_value_can_be_right() {
    let dir = shop(&[("raw/orders.csv", &format!("{ORDERS}5,A,lost,50\n6,A,lost,60\n"))]);
    let lab = ran(dir.path());
    let state = lab.think(None);
    assert_eq!(kinds(&state), [Kind::Value, Kind::Skip], "{:?}", state.notes);
    let [value, skip] = &state.ideas[..] else { panic!() };
    assert_eq!((value.what.as_str(), value.patch.file.as_str()), ("Allow lost in stg_orders.status", "models/schema.yml"));
    assert_eq!(new(value), ["                values: [paid, open, lost]"]);
    assert_eq!(value.lines.iter().find(|line| line.mark == Mark::Old).unwrap().text, "                values: [paid, open]");
    assert!(value.result.as_ref().unwrap().said[1].contains("also allows lost now. Make sure that's right."));
    assert_eq!(new(skip), ["where status is distinct from 'lost'"]);
    lab.ideas.keep(&value.id, &[]).unwrap();
    assert!(lab.text("models/schema.yml").contains("values: [paid, open, lost]\n"));
    lab.ideas.take_out(&value.id).unwrap();
    assert_eq!(lab.text("models/schema.yml"), SCHEMA);
}

#[test]
fn a_row_is_written_like_the_others() {
    let staged =
        ("models/stg_orders.sql", "select id as order_id, lower(shop) as shop, status, amount\nfrom {{ source('raw', 'orders') }}\n");
    let schema = SCHEMA.replace("ref('shops')", "ref('stg_shops')");
    let new_shop = format!("{ORDERS}5,C,paid,40\n");
    let shops = |sql, orders| {
        let dir = shop(&[staged, ("models/schema.yml", &schema), ("models/stg_shops.sql", sql), ("raw/orders.csv", orders)]);
        let state = ran(dir.path()).think(None);
        assert_eq!(kinds(&state)[0], Kind::Row, "{:?}", state.notes);
        new(&state.ideas[0]).iter().map(|line| line.to_string()).collect::<Vec<_>>()
    };
    assert_eq!(shops("select lower(shop) as shop, city from {{ ref('shops') }}", new_shop.as_str()), ["C,"]);
    // When nothing makes small letters of it, a capital wouldn't help.
    let only = "id,shop,status,amount\n1,C,paid,10\n2,D,paid,20\n";
    assert_eq!(shops("select shop, city from {{ ref('shops') }}", only), ["c,", "d,"]);
}

/// An idea can take a few tries before it's clear, and there's only room for a few at once. Someone's own try is one of them.
#[test]
fn it_never_runs_out_of_room() {
    let history = "{{ config(materialized='incremental') }}
select order_id, shop from {{ ref('stg_orders') }}
{% if is_incremental() %} where order_id not in (select order_id from {{ this }}) {% endif %}
";
    let staged =
        ("models/stg_orders.sql", "select id as order_id, lower(shop) as shop, status, amount\nfrom {{ source('raw', 'orders') }}\n");
    let schema = SCHEMA.replace("ref('shops')", "ref('stg_shops')");
    let dir = shop(&[
        staged,
        ("models/schema.yml", &schema),
        ("models/stg_shops.sql", "select shop, city from {{ ref('shops') }}"),
        ("models/history.sql", history),
        (
            "models/shop_history.sql",
            &history.replace("order_id, shop", "city, shop").replace("order_id", "city").replace("stg_orders", "stg_shops"),
        ),
        ("raw/orders.csv", "id,shop,status,amount\n1,C,paid,10\n2,D,paid,20\n"),
    ]);
    let lab = ran(dir.path());
    write(dir.path(), "models/mine.sql", "select 1 as one");
    let own = lab.rig.work(lab.rig.start().unwrap(), &Wish::default()).unwrap();
    let state = lab.think(None);
    assert_eq!(kinds(&state), [Kind::Row, Kind::Skip], "{:?}", state.notes);
    assert_eq!(new(&state.ideas[0]), ["c,", "d,"]);
    // Nobody's own try had to go for that.
    assert!(lab.rig.this_attempt(&own.id).is_ok());
}

#[test]
fn the_name_of_a_column_can_need_quotes() {
    // The way SQL has it, and the way a seed has it. The second one has a quote in it.
    for (name, cell) in [("\"Shop No\"", "Shop No"), ("\"no\"\"\"", "\"no\"\"\"")] {
        let check = format!(
            "models:\n  - name: stg_orders\n    columns:\n      - name: '{name}'\n        data_tests:\n          \
             - relationships: {{arguments: {{to: ref('shops'), field: '{name}'}}}}\n"
        );
        let dir = shop(&[
            ("raw/orders.csv", &format!("id,{cell},order\n1,A,1\n2,C,2\n")),
            ("seeds/shops.csv", &format!("{cell},city\nA,Lund\n")),
            ("models/stg_orders.sql", &format!("select id, {name}, \"order\" from {{{{ source('raw', 'orders') }}}}\n")),
            ("models/totals.sql", "select count(*) as n from {{ ref('stg_orders') }}"),
            ("models/schema.yml", &check),
        ]);
        let state = ran(dir.path()).think(None);
        assert_eq!(kinds(&state), [Kind::Row, Kind::Skip], "{:?}", state.notes);
        assert_eq!((new(&state.ideas[0]), new(&state.ideas[1])), (vec!["C,"], vec![format!("where {name} is distinct from 'C'").as_str()]));
    }
}

#[test]
fn what_is_missing_is_missing_wherever_it_comes_from() {
    let raw = RAW.replace("{name: orders}", "{name: orders}, {name: returns}");
    let both = "select id as order_id, shop, status, amount from {{ source('raw', 'orders') }}
union all
select id, shop, status, amount from {{ source('raw', 'returns') }}
";
    let files = |orders, returns| {
        let models = [("models/sources.yml", raw.as_str()), ("models/stg_orders.sql", both)];
        let dir = shop(&[models[0], models[1], ("raw/orders.csv", orders), ("raw/returns.csv", returns)]);
        let state = ran(dir.path()).think(None);
        state.ideas.iter().map(|idea| idea.what.clone()).collect::<Vec<_>>()
    };
    let orders = format!("{ORDERS}5,C,paid,40\n");
    let names = files(&orders, "id,shop,status,amount\n11,C,paid,10\n12,D,paid,20\n13,A,paid,20\n");
    assert_eq!(names, ["Add C and D to shops"]);
    let orders = format!("{ORDERS}5,A,lost,40\n");
    let names = files(&orders, "id,shop,status,amount\n11,A,lost,10\n12,A,sold,20\n13,A,paid,20\n");
    assert_eq!(names, ["Allow lost and sold in stg_orders.status"]);
}

#[test]
fn problems_can_be_solved_one_by_one() {
    let dir = shop(&[("raw/orders.csv", &format!("{ORDERS}5,C,paid,40\n6,A,lost,40\n"))]);
    let lab = ran(dir.path());
    let (known, there) = ("accepted_values on stg_orders.status", "relationships on stg_orders.shop");
    let state = lab.think(Some(there));
    assert_eq!(kinds(&state), [Kind::Row, Kind::Skip], "{:?}", state.notes);
    let said = |idea: &Idea| idea.result.as_ref().unwrap().said[0].clone();
    assert_eq!(said(&state.ideas[0]), format!("This fixes {there}, but {known} still fails."));
    lab.ideas.keep(&state.ideas[0].id, &typed(&["Rome"])).unwrap();

    // The next one doesn't have to wait for a run, and it says so.
    let state = lab.think(Some(known));
    assert_eq!(kinds(&state), [Kind::Value, Kind::Skip], "{:?}", state.notes);
    assert_eq!(said(&state.ideas[0]), "This fixes it. Nothing fails any more.");
    assert_eq!(state.notes, ["That's together with what else changed since the last run: seeds/shops.csv."]);
    lab.ideas.keep(&state.ideas[0].id, &[]).unwrap();
    lab.engine.reload().unwrap();
    run(&lab.engine, RunRequest::default());
    assert!(lab.engine.trail(None).unwrap().is_none());
    // They go out in any order.
    let kept = lab.ideas.kept();
    assert_eq!((kept.len(), kept.iter().all(|one| one.stands)), (2, true));
    kept.iter().for_each(|one| drop(lab.ideas.take_out(&one.id).unwrap()));
    assert_eq!((lab.text("seeds/shops.csv"), lab.text("models/schema.yml")), ("shop,city\nA,Lund\nB,Oslo\n".into(), SCHEMA.into()));
}

#[test]
fn it_remembers_a_problem_until_the_next_run() {
    let dir = shop(&[("raw/orders.csv", &format!("{ORDERS}5,C,paid,40\n"))]);
    let lab = ran(dir.path());
    let trail = lab.ideas.follow(None).unwrap().unwrap();
    let first = lab.think(trail.check.as_deref());
    assert_eq!(first.ideas[0].what, "Add C to shops");
    write(dir.path(), "raw/orders.csv", &format!("{ORDERS}5,C,paid,40\n6,D,paid,40\n"));
    run(&lab.engine, RunRequest::default());
    assert_eq!(lab.think(trail.check.as_deref()).ideas[0].what, "Add C and D to shops");
}

#[test]
fn double_and_empty_rows_can_stay_out() {
    let lab_of = |orders: &str| {
        let dir = shop(&[("raw/orders.csv", orders)]);
        let lab = ran(dir.path());
        (dir, lab)
    };
    let (_dir, lab) = lab_of(&format!("{ORDERS}4,B,paid,40\n4,B,paid,40\n2,B,paid,20\n"));
    let state = lab.think(None);
    assert_eq!(kinds(&state), [Kind::Once], "{:?}", state.notes);
    assert_eq!(new(&state.ideas[0]), ["select distinct id as order_id, shop, status, amount"]);
    assert_eq!(moves(state.ideas[0].result.as_ref().unwrap(), "stg_orders"), (Some(7), Some(4)));
    assert_eq!(
        state.ideas[0].said,
        ["Later rows of raw.orders also come in once when they're the same in everything that stg_orders takes from there."]
    );

    // Rows with the same id that are something else aren't the same row.
    let (_dir, lab) = lab_of(&format!("{ORDERS}4,B,paid,41\n"));
    assert_eq!(kinds(&lab.think(None)), []);

    let (_dir, lab) = lab_of(&format!("{ORDERS}5,,paid,40\n"));
    let state = lab.think(None);
    assert_eq!(kinds(&state), [Kind::Skip], "{:?}", state.notes);
    assert_eq!((state.ideas[0].what.as_str(), new(&state.ideas[0])), ("Leave 1 row out of stg_orders", vec!["where shop is not null"]));
    assert!(state.ideas[0].said[1].contains("nobody hears about those"));

    // A seed is someone's own file, so they can also do something about it there.
    let better = "Take the double ones out of seeds/shops.csv if you can. I only add lines, so that's up to you.";
    let names = "select shop as name, city from {{ ref('shops') }}\n";
    let schema = "models:\n  - name: names\n    columns:\n      - {name: name, data_tests: [unique]}\n";
    for (sql, is_simple) in
        [(names, true), ("select s.shop as name, t.city from {{ ref('shops') }} s join {{ ref('shops') }} t using (shop)", false)]
    {
        let shops = ("seeds/shops.csv", "shop,city\nA,Lund\nB,Oslo\nB,Oslo\n");
        let dir = shop(&[shops, ("models/names.sql", sql), ("models/schema.yml", schema)]);
        let state = ran(dir.path()).think(None);
        let (ideas, notes) = (state.ideas.iter().map(|idea| idea.said.last().unwrap().as_str()).collect::<Vec<_>>(), &state.notes);
        assert_eq!(
            (ideas, notes.iter().map(String::as_str).collect()),
            if is_simple { (vec![better], vec![]) } else { (vec![], vec![better]) }
        );
    }
}

#[test]
fn it_knows_what_a_new_row_needs() {
    // Another check wants something in there, so it takes that from another row for the try.
    let seeds = "seeds:
  - name: shops
    columns:
      - {name: shop, description: Its letter, data_tests: [unique]}
      - {name: city, description: Where it is, data_tests: [not_null, unique]}
      - {name: opened, data_tests: [not_null]}
      - {name: number, data_tests: [unique, not_null]}
";
    let shops = "shop;city;opened;number;note\nA;Lund;2020-01-01;1;\nB;Oslo;2021-02-03;2;near the \"sea\"\n";
    let shops = shops.replace("near the \"sea\"", "\"near; the \"\"sea\"\"\"");
    let config = "name: shop\nprofile: shop\nseeds: {+delimiter: \";\"}\n";
    let dir = shop(&[
        ("raw/orders.csv", &format!("{ORDERS}5,C,paid,40\n6,D,paid,40\n7,C,paid,1\n")),
        ("seeds/shops.csv", &shops),
        ("seeds/shops.yml", seeds),
        ("dbt_project.yml", config),
    ]);
    let lab = ran(dir.path());
    let state = lab.think(None);
    assert_eq!(kinds(&state), [Kind::Row, Kind::Skip], "{:?}", state.notes);
    let row = &state.ideas[0];
    assert_eq!((row.what.as_str(), new(row)), ("Add C and D to shops", vec!["C;;;;", "D;;;;"]));
    assert!(row.said.iter().any(|line| line.contains("I took the rest from other rows")), "{:?}", row.said);
    assert_eq!(row.names(), ["C.city", "C.opened", "C.number", "C.note", "D.city", "D.opened", "D.number", "D.note"]);
    let first: Vec<_> = row.blanks[..4].iter().map(|b| (b.about.as_str(), b.kind.as_str(), b.like.as_str(), b.needed)).collect();
    assert_eq!(
        first,
        [
            ("Where it is", "text", "Oslo", true),
            ("", "a date, such as 2026-12-31", "2021-02-03", true),
            ("", "a whole number", "2", true),
            ("", "text", "near; the \"sea\"", false)
        ]
    );
    assert_eq!(moves(row.result.as_ref().unwrap(), "shops"), (Some(2), Some(4)));
    let keep = |cells: [&str; 8]| lab.ideas.keep(&row.id, &typed(&cells)).map_err(|why| why.to_string());
    let error = keep(["Bergen", "", "3", "", "Turku", "2023-01-01", "4", ""]).unwrap_err();
    assert_eq!(error, "C.opened can't stay empty, because a check wants something there.");
    let error = keep(["Bergen", "soon", "3", "", "Turku", "2023-01-01", "4", ""]).unwrap_err();
    assert_eq!(error, "opened needs a date, such as 2026-12-31, and \"soon\" would turn it into text.");
    let error = keep(["Bergen", "31/12/2022", "3", "", "Turku", "2023-01-01", "4", ""]).unwrap_err();
    // The other one is fine, so that isn't what it's about.
    assert_eq!(error, "opened needs a date, such as 2026-12-31, and \"31/12/2022\" would turn it into text.");
    let error = keep(["Bergen", "31/12/2022", "3", "", "Turku", "soon", "4", ""]).unwrap_err();
    assert_eq!(error, "opened needs a date, such as 2026-12-31, and \"31/12/2022\" and \"soon\" would turn it into text.");
    assert_eq!(lab.text("seeds/shops.csv"), shops);
    keep(["Bergen", "2022-01-01", "3", "a;b", "Turku", "2023-01-01", "4", ""]).unwrap();
    assert_eq!(lab.text("seeds/shops.csv"), format!("{shops}C;Bergen;2022-01-01;3;\"a;b\"\nD;Turku;2023-01-01;4;\n"));
    lab.ideas.follow_up(lab.rig.start().unwrap(), &row.id).unwrap();
    assert_eq!(lab.rig.state().verdict, Some(Verdict::Fixed));

    // A day without a time is fine in a column with times.
    let dir = shop(&[
        ("raw/orders.csv", &format!("{ORDERS}5,C,paid,40\n6,D,paid,40\n")),
        ("seeds/shops.csv", "shop,seen\nA,2020-01-01 10:00:00\nB,2021-02-03 11:30:00\n"),
    ]);
    let lab = ran(dir.path());
    let state = lab.think(None);
    let keep = |cells: [&str; 2]| lab.ideas.keep(&state.ideas[0].id, &typed(&cells)).map_err(|why| why.to_string());
    let error = keep(["2022-01-01", "soon"]).unwrap_err();
    assert_eq!(error, "seen needs a date and a time, such as 2026-12-31 18:30:00, and \"soon\" would turn it into text.");
    keep(["2022-01-01", ""]).unwrap();
    assert!(lab.text("seeds/shops.csv").ends_with("\nC,2022-01-01\nD,\n"));

    // A check further on that doesn't like it either. That only shows when it tries.
    let dir = shop(&[
        ("raw/orders.csv", &format!("{ORDERS}5,C,paid,40\n")),
        ("models/cities.sql", "select shop, upper(city) as city from {{ ref('shops') }}"),
        ("models/cities.yml", "models:\n  - name: cities\n    columns:\n      - {name: city, data_tests: [not_null]}\n"),
    ]);
    let lab = ran(dir.path());
    let state = lab.think(None);
    assert_eq!(kinds(&state), [Kind::Row, Kind::Skip], "{:?}", state.notes);
    assert!(state.ideas[0].said.contains(&"Fill in everything: with only what I know, not_null on cities.city fails.".into()));

    // The same behind the check that it's about. Nobody could get to that one before.
    let dir = shop(&[
        ("raw/orders.csv", &format!("{ORDERS}5,C,paid,40\n")),
        (
            "models/totals.sql",
            "select o.id, upper(s.city) as city from {{ ref('stg_orders') }} o left join {{ ref('shops') }} s using (shop)",
        ),
        ("models/stg_orders.sql", "select id, id as order_id, shop, status from {{ source('raw', 'orders') }}"),
        ("models/totals.yml", "models:\n  - name: totals\n    columns:\n      - {name: city, data_tests: [not_null]}\n"),
    ]);
    let state = ran(dir.path()).think(None);
    assert_eq!(kinds(&state), [Kind::Row, Kind::Skip], "{:?}", state.notes);
    assert!(state.ideas[0].said.contains(&"Fill in everything: with only what I know, not_null on totals.city fails.".into()));
    assert_eq!(state.ideas[0].result.as_ref().unwrap().verdict, Some(Verdict::Fixed));
}

#[test]
fn it_only_has_an_idea_when_that_is_simple_and_clear() {
    let bad = format!("{ORDERS}5,A,lost,50\n");
    let model =
        |sql: &'static str| [("raw/orders.csv", bad.as_str()), ("models/stg_orders.sql", sql)].map(|(path, text)| (path, text.to_string()));
    let ideas = |changed: &[(&str, String)]| {
        let changed: Vec<(&str, &str)> = changed.iter().map(|(path, text)| (*path, text.as_str())).collect();
        let dir = shop(&changed);
        let lab = ran(dir.path());
        let state = lab.think(None);
        (kinds(&state), state.notes.join("\n"))
    };
    // A join, two places that read it, and something else that decides what's in there.
    for sql in [
        "select o.id as order_id, o.shop, o.status, o.amount from {{ source('raw', 'orders') }} as o join {{ ref('shops') }} using (shop)",
        "select id as order_id, shop, status, amount from {{ source('raw', 'orders') }} where id in (select id from {{ source('raw', 'orders') }})",
        "select id as order_id, shop, status, amount from {{ source('raw', 'orders') }} {% if true %}where id > 0{% endif %}",
    ] {
        let (kinds, notes) = ideas(&model(sql));
        assert_eq!((kinds, notes.contains("isn't simple enough for me")), (vec![Kind::Value], true), "{sql}: {notes}");
    }
    // Leaving rows out also gives other rows another number.
    let sql = "select row_number() over (order by status, id) as order_id, shop, status, amount from {{ source('raw', 'orders') }}";
    let (kinds, notes) = ideas(&model(sql));
    assert_eq!(kinds, [Kind::Value]);
    assert!(
        notes.contains("I also thought of this: Leave 1 row out of stg_orders. But then it changes something else in stg_orders as well."),
        "{notes}"
    );

    // Too many values to look at one by one, or one that dbt would run.
    let many: String = (10..20).map(|i| format!("{i},A,s{i},50\n")).collect();
    assert_eq!(ideas(&[("raw/orders.csv", format!("{ORDERS}{many}"))]).0, []);
    assert_eq!(ideas(&[("raw/orders.csv", format!("{ORDERS}5,A,{{{{ var('x') }}}},50\n"))]).0, []);
    assert_eq!(ideas(&[("raw/orders.csv", format!("{ORDERS}5,A,var('x'),50\n"))]).0, [Kind::Skip]);
    // A check that only warns is no reason to leave anything out.
    let warns = SCHEMA.replace("values: [paid, open]\n", "values: [paid, open]\n              config: {severity: warn}\n");
    assert_eq!(ideas(&[("raw/orders.csv", bad.clone()), ("models/schema.yml", warns)]).0, [Kind::Value]);
    // Nothing is wrong, or it's something that takes more than a line.
    let dir = shop(&[("models/totals.sql", "select nope from {{ ref('stg_orders') }}")]);
    let state = ran(dir.path()).think(None);
    assert!(state.ideas.is_empty() && state.notes.is_empty() && state.what == "totals can't be built");
    let dir = shop(&[]);
    let lab = ran(dir.path());
    let error = lab.ideas.think(lab.rig.start().unwrap(), &About::Trail(None), None).unwrap_err();
    assert_eq!((error.to_string().as_str(), lab.ideas.state().stage), ("Nothing is wrong there.", Stage::Empty));
}

#[test]
fn odd_values_and_names_do_no_harm() {
    let odd = "x' or 1=1 --";
    let sources = "sources:\n  - name: raw\n    meta: {external_location: \"raw/{name}.csv\"}\n    tables: [{name: orders}]\n";
    let dir = shop(&[
        ("raw/orders.csv", &format!("id,\"the \"\"shop\"\" order\",status,amount\n1,A,paid,10\n2,B,paid,20\n5,\"{odd}\",open,50\n")),
        ("models/sources.yml", sources),
        (
            "models/stg_orders.sql",
            "select id as order_id, \"the \"\"shop\"\" order\" as shop, status, amount from {{ source('raw', 'orders') }}",
        ),
    ]);
    let lab = ran(dir.path());
    let state = lab.think(None);
    assert_eq!(kinds(&state), [Kind::Row, Kind::Skip], "{:?}", state.notes);
    assert_eq!(new(&state.ideas[0]), ["x' or 1=1 --,"]);
    assert!(
        new(&state.ideas[1])[0].ends_with("where \"the \"\"shop\"\" order\" is distinct from 'x'' or 1=1 --'"),
        "{:?}",
        new(&state.ideas[1])
    );
    assert_eq!(moves(state.ideas[1].result.as_ref().unwrap(), "stg_orders"), (Some(3), Some(2)));

    // Nobody sees this one, so nobody can say yes to it.
    let name = "sh\u{202e}op";
    let dir = shop(&[
        ("raw/orders.csv", &format!("id,{name},status,amount\n1,A,paid,10\n5,C,open,50\n")),
        ("models/stg_orders.sql", &format!("select id as order_id, {name} as shop, status, amount from {{{{ source('raw', 'orders') }}}}")),
    ]);
    let state = ran(dir.path()).think(None);
    assert_eq!((kinds(&state), state.notes.len()), (vec![Kind::Row], 0), "{:?}", state.notes);

    // A list knows how to write a value that means something else in YAML.
    for (value, expected) in
        [("no", "values: [paid, open, \"no\"]"), ("a: b", "values: [paid, open, \"a: b\"]"), ("7", "values: [paid, open, \"7\"]")]
    {
        let dir = shop(&[("raw/orders.csv", &format!("{ORDERS}5,A,{value},50\n"))]);
        let state = ran(dir.path()).think(None);
        assert_eq!((kinds(&state), new(&state.ideas[0])[0].trim()), (vec![Kind::Value, Kind::Skip], expected));
    }
}

#[test]
fn a_table_with_a_history_may_have_to_start_over() {
    let dir = shop(&[
        ("raw/orders.csv", &format!("{ORDERS}5,C,paid,50\n")),
        (
            "models/stg_orders.sql",
            "{{ config(materialized='incremental', unique_key='order_id') }}\nselect id as order_id, shop, status, amount\nfrom {{ source('raw', 'orders') }}\n",
        ),
    ]);
    let lab = ran(dir.path());
    let state = lab.think(None);
    assert_eq!(kinds(&state), [Kind::Row, Kind::Skip], "{:?}", state.notes);
    let skip = &state.ideas[1];
    assert!(skip.result.as_ref().unwrap().full_refresh);
    assert!(skip.said.contains(&"It takes a full refresh, because stg_orders keeps the rows it has.".into()), "{:?}", skip.said);

    // It can also take everything that's in the new row, and still a full refresh.
    let schema = "models:\n  - name: order_cities\n    columns: [{name: city, data_tests: [not_null]}]\n";
    let cities = "{{ config(materialized='incremental') }}
select order_id, city from {{ ref('stg_orders') }} left join {{ ref('shops') }} using (shop)
{% if is_incremental() %} where order_id not in (select order_id from {{ this }}) {% endif %}
";
    let orders = format!("{ORDERS}5,C,paid,50\n");
    let dir = shop(&[("raw/orders.csv", &orders), ("models/schema.yml", schema), ("models/order_cities.sql", cities)]);
    let state = ran(dir.path()).think(None);
    assert_eq!((kinds(&state)[0], new(&state.ideas[0])), (Kind::Row, vec!["C,"]), "{:?}", state.notes);
    let row = &state.ideas[0];
    assert_eq!((row.result.as_ref().unwrap().full_refresh, row.result.as_ref().unwrap().verdict), (true, Some(Verdict::Fixed)));
    for line in [
        "Fill in everything: with only what I know, that isn't enough.",
        "It takes a full refresh, because order_cities keeps the rows it has.",
        "To try it, I took the rest from other rows. So it can still turn out different with what you fill in.",
    ] {
        assert!(row.said.contains(&line.into()), "{line} isn't in {:?}", row.said);
    }

    // A row that went away by accident. The table with the history still knows what was in it, until it starts over.
    let schema = format!("{SCHEMA}  - name: order_cities\n    columns: [{{name: city, data_tests: [not_null]}}]\n");
    let dir = shop(&[("models/schema.yml", &schema), ("models/order_cities.sql", cities)]);
    drop(ran(dir.path()));
    write(dir.path(), "seeds/shops.csv", "shop,city\nA,Lund\n");
    let state = ran(dir.path()).think(None);
    let row = &state.ideas[0];
    assert_eq!((row.kind, row.result.as_ref().unwrap().full_refresh), (Kind::Row, false), "{:?}", state.notes);
    assert_eq!(row.later.as_ref().unwrap().verdict, Some(Verdict::Red));
    let line = "Fill in everything: with only what I know, not_null on order_cities.city fails with a full refresh.";
    assert_eq!(row.said.last().unwrap(), line);
}

/// Someone can save a file while it's still trying the rest.
#[test]
fn what_it_tried_is_about_the_files_as_they_were() {
    let slow =
        "{{ config(materialized='table') }} select count(*) as n from range(1000000000) as t(i), {{ ref('stg_orders') }} where i % 7 = 3";
    let dir = shop(&[("raw/orders.csv", "id,shop,status,amount\n1,A,paid,10\n5,C,paid,50\n"), ("models/slow.sql", slow)]);
    let lab = ran(dir.path());
    let mut events = lab.rig.subscribe();
    let state = thread::scope(|scope| {
        let thinks = scope.spawn(|| lab.ideas.think(lab.rig.start().unwrap(), &About::Trail(None), None).unwrap());
        // The first one is done, and the second one takes a while.
        while !events.blocking_recv().unwrap().contains("\"verdict\":\"fixed\"") {}
        write(dir.path(), "models/extra.sql", "select 1 as n");
        thinks.join().unwrap()
    });
    let result = state.ideas[0].result.as_ref().unwrap();
    assert_eq!((state.ideas[0].kind, result.outdated, result.idea.as_ref()), (Kind::Row, true, Some(&state.ideas[0].id)));
}

#[test]
fn it_waits_for_a_run_when_the_file_is_another_one_now() {
    let dir = shop(&[("raw/orders.csv", &format!("{ORDERS}5,C,paid,50\n"))]);
    let lab = ran(dir.path());
    write(dir.path(), "seeds/shops.csv", "shop,city\nA,Lund\nB,Oslo\nC,Turku\n");
    let state = lab.think(None);
    assert_eq!(kinds(&state), [Kind::Skip]);
    assert_eq!(
        state.notes,
        [
            "seeds/shops.csv isn't what it was in the last run. Run the factory, and I may have an idea for it.",
            "That's together with what else changed since the last run: seeds/shops.csv."
        ]
    );
}

#[test]
fn a_check_would_have_noticed_an_attack() {
    let more = "seeds:\n  - name: shops\n    columns:\n      - name: city\n        tests:\n          - not_null\n";
    for (yml, file) in [(None, "seeds/shops.yml"), (Some(more), "seeds/more.yml")] {
        let cities = ("models/cities.sql", "{{ config(materialized='table') }} select city, shop from {{ ref('shops') }}");
        let yml = yml.map(|text| ("seeds/more.yml", text));
        let dir = shop(&yml.into_iter().chain([cities]).collect::<Vec<_>>());
        let lab = ran(dir.path());
        let raid = |node: &str| {
            lab.engine.execute_raid(lab.engine.plan_raid(&RaidRequest { node: node.into(), attacks: vec![] }).unwrap()).unwrap()
        };
        raid("seed.shops");
        raid("source.raw.orders");
        let about = |node: &str, attack: &str| About::Attack { node: node.into(), attack: attack.into() };
        let state = lab.think_about(&about("seed.shops", "twice"));
        assert_eq!((kinds(&state), state.notes.len()), (vec![Kind::Check], 0), "{:?}", state.notes);
        assert_eq!((state.problem.as_str(), state.what.as_str()), ("seed.shops", "shops: Some rows arrive twice"));
        let idea = &state.ideas[0];
        assert_eq!(
            (idea.what.as_str(), idea.patch.file.as_str(), idea.patch.was.is_none()),
            ("Check that shop is never repeated", file, file == "seeds/shops.yml")
        );
        let result = idea.result.as_ref().unwrap();
        assert_eq!(
            (result.verdict, result.items.len(), result.lights.len(), result.lights[0].turn),
            (Some(Verdict::Fine), 0, 1, Turn::New)
        );
        let expected = if file == "seeds/shops.yml" {
            "version: 2\n\nseeds:\n  - name: shops\n    columns:\n      - name: shop\n        data_tests:\n          - unique\n".to_string()
        } else {
            format!("{more}      - name: shop\n        tests:\n          - unique\n")
        };
        lab.ideas.keep(&idea.id, &[]).unwrap();
        assert_eq!(lab.text(file), expected);

        // One of its own, in a folder that isn't there yet. The first one is still new then.
        let state = lab.think_about(&about("source.raw.orders", "nothing"));
        assert_eq!(kinds(&state), [Kind::Check], "{:?}", state.notes);
        assert_eq!(state.notes, [format!("That's together with what else changed since the last run: {file}.")]);
        assert_eq!(state.ideas[0].result.as_ref().unwrap().lights.len(), 2);
        assert_eq!(state.ideas[0].patch.file, "tests/orders_arrived.sql");
        lab.ideas.keep(&state.ideas[0].id, &[]).unwrap();
        assert!(lab.text("tests/orders_arrived.sql").contains("{{ source('raw', 'orders') }}"));
        lab.ideas.take_out(&state.ideas[0].id).unwrap();
        assert!(!dir.path().join("tests").exists());
        lab.ideas.take_out(&idea.id).unwrap();
        // Something notices this already, and that one only has words.
        let error = lab.ideas.think(lab.rig.start().unwrap(), &about("source.raw.orders", "lost"), None);
        assert!(error.is_ok_and(|state| state.ideas.is_empty() && state.notes[0].contains("Compare the number of rows")));
    }
}

#[test]
fn someone_can_stop_it() {
    let slow =
        "{{ config(materialized='table') }} select count(*) as n from range(20000000000) as t(i), {{ ref('shops') }} where i % 7 = 3";
    let dir = shop(&[("raw/orders.csv", &format!("{ORDERS}5,C,paid,50\n"))]);
    let lab = ran(dir.path());
    write(dir.path(), "models/slow.sql", slow);
    let mut events = lab.rig.subscribe();
    let result = thread::scope(|scope| {
        let thinks = scope.spawn(|| lab.ideas.think(lab.rig.start().unwrap(), &About::Trail(None), None));
        // Once it's clear what the ideas are, it tries them.
        while !events.blocking_recv().unwrap().contains("Add C to shops") {}
        thread::sleep(Duration::from_millis(500));
        lab.engine.stop();
        thinks.join().unwrap()
    });
    assert!(result.unwrap_err().is::<gremlin::floor::Stopped>());
    assert_eq!((lab.ideas.state().stage, lab.ideas.state().ideas.len()), (Stage::Empty, 0));
    fs::remove_file(dir.path().join("models/slow.sql")).unwrap();
    // And it can start over.
    assert_eq!(kinds(&lab.think(None)), [Kind::Row, Kind::Skip]);
    assert_eq!(cells(&lab.engine, "seed.shops").len(), 2);
}
