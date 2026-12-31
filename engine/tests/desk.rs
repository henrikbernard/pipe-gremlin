//! What a terminal can do while the world has the project open.

mod common;

use std::{
    fs,
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use common::{project, run, write};
use gremlin::{
    engine::Engine,
    floor::{Purpose, RunRequest},
    idea::Ideas,
    release::Pad,
    rig::{Rig, Stage},
    server::{App, watch},
};

/// Runs Gremlin in another process, because two of them in one process don't see each other's lock.
fn gremlin(root: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_gremlin")).args(args).current_dir(root).output().unwrap();
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
    (out.status.code().unwrap(), text(out.stdout), text(out.stderr))
}

/// Nobody leaves anything behind.
fn is_clean(root: &Path) -> bool {
    let names = fs::read_dir(root.join(".gremlin")).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap());
    !names.into_iter().any(|name| ["ask-", "work-", "answer-"].iter().any(|start| name.starts_with(start)))
}

const FILES: [(&str, &str); 3] = [
    ("seeds/orders.csv", "id,status\n1,paid\n2,lost\n"),
    ("models/orders.sql", "select id as order_id, status from {{ ref('orders_raw') }}"),
    (
        "models/schema.yml",
        "models:\n  - name: orders\n    columns:\n      - {name: status, data_tests: [{accepted_values: {arguments: {values: [paid]}}}]}\n",
    ),
];

#[test]
fn a_terminal_asks_the_world_that_is_open() {
    let [(_, seed), model, schema] = FILES;
    let dir = project(&[("seeds/orders_raw.csv", seed), model, schema]);
    let root = dir.path();
    let engine = Arc::new(Engine::open(root).unwrap());
    run(&engine, RunRequest::default());
    let (pad, rig) = (Arc::new(Pad::beside(&engine)), Arc::new(Rig::beside(&engine)));
    let ideas = Some(Arc::new(Ideas::beside(&engine, &rig)));
    // This came with the project, so nobody asked for it.
    write(root, ".gremlin/ask-0123456789abcdef.json", "{\"try\":{}}");
    let app = App {
        workshop: engine.clone(),
        pad,
        rig: Some(rig.clone()),
        ideas,
        key: String::new(),
        ticket: Mutex::default(),
        address: "127.0.0.1:0".parse().unwrap(),
    };
    watch(Arc::new(app));

    let (code, said, _) = gremlin(root, &["fix"]);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("1 row in orders has a status that isn't in the list: lost"), "{said}");
    assert!(gremlin(root, &["fix", "--task", "--select", "orders"]).1.contains("Run `gremlin try`"));
    let (code, _, why) = gremlin(root, &["fix", "--select", "nothing"]);
    assert_eq!((code, why.trim()), (2, "There is no 'nothing' in shop"));
    let (code, _, why) = gremlin(root, &["try"]);
    assert_eq!((code, why.contains("Nothing in the project changed since the last run")), (2, true), "{why}");
    assert_eq!(rig.state().stage, Stage::Empty);

    write(root, "seeds/orders_raw.csv", "id,status\n1,paid\n2,paid\n");
    let (code, said, why) = gremlin(root, &["try"]);
    assert_eq!(code, 0, "{said}{why}");
    for part in ["The world is open", "Changed since the last run: seeds/orders_raw.csv", "This fixes it.", "This was only a try."] {
        assert!(said.contains(part), "{part} isn't in there:\n{said}");
    }
    // The world has it as well, so people can walk around in it.
    assert_eq!((rig.state().stage, rig.attempt().is_some()), (Stage::Done, true));

    // That's all it can ask for.
    let (code, _, why) = gremlin(root, &["run"]);
    assert_eq!((code, why.trim()), (2, "Another Gremlin already has this project open. Close it first."));
    let shift = engine.shared().1.start(Purpose::Workshop).unwrap();
    let (code, _, why) = gremlin(root, &["try"]);
    assert_eq!((code, why.trim()), (2, "The factory is already running"));
    drop(shift);
    assert!(is_clean(root));
}

#[test]
fn a_terminal_can_do_what_the_gremlin_would_do() {
    let [(_, seed), model, schema] = FILES;
    let dir = project(&[("seeds/orders_raw.csv", seed), model, schema]);
    let root = dir.path();
    let text = |path: &str| fs::read_to_string(root.join(path)).unwrap();
    let does = |is_open: bool| {
        let (code, said, why) = gremlin(root, &["fix"]);
        assert_eq!(code, 0, "{said}{why}");
        for part in [
            "\nvalue  Allow lost in orders.status\n       in models/schema.yml\n",
            "{values: [paid, lost]}",
            "\nskip   Leave 1 row out of orders\n",
            "       1   select id as order_id, status from {{ ref('orders_raw') }}\n       2 + where status is distinct from 'lost'\n",
            "~ orders  view  changed      2 → 1 rows, +0 −1",
            "\"gremlin fix --use value\" puts that one in the file.",
        ] {
            assert!(said.contains(part), "{part} isn't in there:\n{said}");
        }
        assert_eq!([text("models/schema.yml"), text("models/orders.sql")], [schema.1, model.1]);

        let (code, said, why) = gremlin(root, &["fix", "--use", "skip"]);
        assert_eq!(
            (code, said.contains("models/orders.sql has this now:"), said.contains("This fixes it.")),
            (0, true, true),
            "{said}{why}"
        );
        assert_eq!(said.contains("The world is open"), is_open, "{said}");
        assert!(text("models/orders.sql").ends_with("where status is distinct from 'lost'"));
        // It isn't in the last run yet, so there's still something to have an idea about, but not in that file.
        let (code, _, why) = gremlin(root, &["fix", "--use", "skip"]);
        assert_eq!((code, why.contains("models/orders.sql isn't what it was in the last run")), (2, true), "{why}");
        let (code, said, _) = gremlin(root, &["fix", "--undo"]);
        assert_eq!((code, said.trim()), (0, "models/orders.sql is what it was before \"Leave 1 row out of orders\"."));
        assert_eq!(text("models/orders.sql"), model.1);
        assert_eq!(gremlin(root, &["fix", "--undo"]).2.trim(), "There's nothing of mine in any file.");
        assert!(is_clean(root));
    };
    let engine = Arc::new(Engine::open(root).unwrap());
    run(&engine, RunRequest::default());
    drop(engine);
    does(false);
    let engine = Arc::new(Engine::open(root).unwrap());
    let (pad, rig) = (Arc::new(Pad::beside(&engine)), Arc::new(Rig::beside(&engine)));
    let ideas = Arc::new(Ideas::beside(&engine, &rig));
    let address = "127.0.0.1:0".parse().unwrap();
    let (key, ticket) = (String::new(), Mutex::default());
    watch(Arc::new(App { workshop: engine, pad, rig: Some(rig.clone()), ideas: Some(ideas.clone()), key, ticket, address }));
    does(true);
    // The world shows what the terminal asked for.
    assert_eq!(ideas.state().what, "accepted_values on orders.status");
}

#[test]
fn a_terminal_stays_with_the_problem_that_someone_chose() {
    let dir = project(&[
        ("seeds/sales.csv", "id,shop,status\n1,A,paid\n2,B,paid\n3,A,lost\n"),
        ("seeds/shops.csv", "shop\nA\n"),
        ("models/sale_shops.sql", "select id, shop from {{ ref('sales') }}"),
        ("models/sale_states.sql", "select id,\n\tstatus\nfrom {{ ref('sales') }}"),
        (
            "models/schema.yml",
            "models:
  - name: sale_shops
    columns: [{name: shop, data_tests: [{relationships: {arguments: {to: ref('shops'), field: shop}}}]}]
  - name: sale_states
    columns: [{name: status, data_tests: [{accepted_values: {arguments: {values: [paid]}}}]}]
",
        ),
    ]);
    let root = dir.path();
    let text = |path: &str| fs::read_to_string(root.join(path)).unwrap();
    run(&Engine::open(root).unwrap(), RunRequest::default());
    // The first thing that's wrong is something else, so without its name the next command would be about that.
    let (_, said, _) = gremlin(root, &["fix", "--select", "sale_states"]);
    for part in
        ["\"gremlin fix --select sale_states --use value\" puts that one", "\"gremlin fix --select sale_states --task\" writes this"]
    {
        assert!(said.contains(part), "{part} isn't in there:\n{said}");
    }
    assert!(said.contains("2       status\n") && !said.contains('\u{fffd}'), "{said}");
    assert_eq!(gremlin(root, &["fix", "--select", "sale_states", "--use", "value"]).0, 1);
    assert_eq!(gremlin(root, &["fix", "--use", "row"]).0, 0);
    assert_eq!((text("seeds/shops.csv").as_str(), text("models/schema.yml").contains("[paid, lost]")), ("shop\nA\nB\n", true));

    // Someone edits the last one. Taking out something else instead would be a surprise.
    fs::write(root.join("seeds/shops.csv"), "shop\nA\nB\nC\n").unwrap();
    let (code, _, why) = gremlin(root, &["fix", "--undo"]);
    let other = "\"gremlin fix --undo --select models/schema.yml\" takes out what I put in models/schema.yml before that.";
    let edited = "Someone edited seeds/shops.csv since then, so take those lines out yourself.";
    assert_eq!((code, why.trim()), (2, format!("{edited} {other}").as_str()));
    for name in ["shops", "seeds/shops.csv"] {
        assert_eq!(gremlin(root, &["fix", "--undo", "--select", name]).2.trim(), edited);
    }
    assert!(text("models/schema.yml").contains("[paid, lost]"));
    // From somewhere else, the command still has to be about this project.
    let (away, here) = (tempfile::tempdir().unwrap(), root.to_str().unwrap());
    let (_, said, _) = gremlin(away.path(), &["fix", here]);
    for part in ["--use skip\"", "--undo\"", "--task\""] {
        assert!(said.contains(&format!("\"gremlin fix {here} {part}")), "{part} isn't in there:\n{said}");
    }
    assert!(said.contains(&format!("\"gremlin try {here}\"")), "{said}");
    assert_eq!(gremlin(root, &["fix", "--undo", "--select", "sale_states"]).0, 0);
    assert!(text("models/schema.yml").contains("[paid]"));
    let (code, _, why) = gremlin(root, &["fix", "--undo", "--select", "sale_states"]);
    assert_eq!((code, why.trim()), (2, "There's nothing of mine in any file that's about sale_states."));
    // Once someone took it out themselves, there's nothing left.
    fs::write(root.join("seeds/shops.csv"), "shop\nA\n").unwrap();
    assert_eq!(gremlin(root, &["fix", "--undo"]).2.trim(), "There's nothing of mine in any file.");
}

#[test]
fn a_terminal_asks_for_what_only_people_know() {
    let dir = project(&[
        ("seeds/sales.csv", "id,shop\n1,A\n2,B\n3,b\n4,C=D\n"),
        ("seeds/shops.csv", "shop,city,docks\nA,Lund,3\n"),
        ("models/shop_sales.sql", "select id, shop from {{ ref('sales') }}"),
        (
            "models/schema.yml",
            "models:\n  - name: shop_sales\n    columns: [{name: shop, data_tests: [{relationships: {arguments: {to: ref('shops'), field: shop}}}]}]\n",
        ),
    ]);
    let root = dir.path();
    run(&Engine::open(root).unwrap(), RunRequest::default());
    let (_, said, _) = gremlin(root, &["fix"]);
    assert!(said.contains("3 + B,‹city›,‹docks›\n") && said.contains("5 + b,‹city›,‹docks›\n"), "{said}");
    let set = |parts: &[&str]| {
        let args: Vec<&str> = ["fix", "--use", "row"].into_iter().chain(parts.iter().flat_map(|part| ["--set", part])).collect();
        gremlin(root, &args)
    };
    let (code, _, why) = set(&["B.city=Oslo", "b.docks=4", "C=D.docks="]);
    assert_eq!((code, why.contains("--set B.docks=… --set C=D.city=… --set b.city=…")), (2, true), "{why}");
    let (code, _, why) = set(&["city=Oslo"]);
    let all = "B.city, B.docks, C=D.city, C=D.docks, b.city, b.docks";
    assert_eq!((code, why.trim()), (2, format!("--set city doesn't belong to this: it can be {all}.").as_str()));
    let (code, _, why) = set(&["B.City=Oslo"]);
    assert_eq!((code, why.trim()), (2, "--set B.City=Oslo can be about more than one of these: B.city, b.city."));
    let (code, said, why) = set(&["B.city=Oslo", "B.docks=", "b.city=Turku = Åbo", "b.docks=4", "C=D.city=Rome", "C=D.docks=1"]);
    assert_eq!((code, said.contains("This fixes it.")), (0, true), "{said}{why}");
    let rows = "B,Oslo,\nC=D,Rome,1\nb,Turku = Åbo,4\n";
    assert_eq!(fs::read_to_string(root.join("seeds/shops.csv")).unwrap(), format!("shop,city,docks\nA,Lund,3\n{rows}"));
    assert_eq!(gremlin(root, &["fix", "--undo"]).0, 0);
    assert_eq!(fs::read_to_string(root.join("seeds/shops.csv")).unwrap(), "shop,city,docks\nA,Lund,3\n");
}

#[test]
fn a_terminal_does_it_by_itself_once_nobody_has_the_project_open() {
    let [(_, seed), model, schema] = FILES;
    let dir = project(&[("seeds/orders_raw.csv", seed), model, schema]);
    let engine = Engine::open(dir.path()).unwrap();
    run(&engine, RunRequest::default());
    // This one doesn't look at notes, just like a run in another terminal.
    let root = dir.path().to_path_buf();
    let asked = thread::spawn(move || gremlin(&root, &["fix"]));
    thread::sleep(Duration::from_secs(2));
    assert!(!asked.is_finished());
    drop(engine);
    let start = Instant::now();
    let (code, said, why) = asked.join().unwrap();
    assert_eq!((code, said.contains("isn't in the list: lost")), (0, true), "{said}{why}");
    assert!(start.elapsed() < Duration::from_secs(8));
    assert!(is_clean(dir.path()));

    let _engine = Engine::open(dir.path()).unwrap();
    let (code, _, why) = gremlin(dir.path(), &["try"]);
    assert_eq!((code, why.trim()), (2, "Another Gremlin already has this project open. Close it first."));
    assert!(is_clean(dir.path()));
}

/// Someone who has the project open and does something with every note.
fn with_notes(root: &Path, act: impl Fn(&Path) + Send + 'static) -> Engine {
    let (engine, folder) = (Engine::open(root).unwrap(), root.join(".gremlin"));
    thread::spawn(move || {
        while let Ok(entries) = fs::read_dir(&folder) {
            let asks = entries.flatten().map(|entry| entry.path());
            asks.filter(|path| path.file_name().is_some_and(|name| name.to_string_lossy().starts_with("ask-"))).for_each(|path| act(&path));
            thread::sleep(Duration::from_millis(50));
        }
    });
    engine
}

#[test]
fn a_terminal_does_not_wait_for_nothing() {
    // Throws every note away.
    let dir = project(&[]);
    let engine = with_notes(dir.path(), |ask| drop(fs::remove_file(ask)));
    let (code, _, why) = gremlin(dir.path(), &["try"]);
    assert_eq!((code, why.trim()), (2, "The Gremlin that has this project open doesn't answer. Its own terminal may say why."));
    assert!(is_clean(dir.path()));
    drop(engine);

    // Is done before the terminal even looks. It still says who did it.
    let dir = project(&[]);
    let engine = with_notes(dir.path(), |ask| {
        let name = ask.file_name().unwrap().to_string_lossy().replace("ask-", "answer-");
        write(ask.parent().unwrap(), "answer", "{\"no\":\"Not now.\"}");
        let _ = fs::rename(ask.with_file_name("answer"), ask.with_file_name(name)).and_then(|()| fs::remove_file(ask));
    });
    let (code, said, why) = gremlin(dir.path(), &["try"]);
    assert_eq!((code, said.trim(), why.trim()), (2, "The world is open, so that's where this happens…", "Not now."));
    assert!(is_clean(dir.path()));
    drop(engine);

    // Picks it up and never gets anywhere, like a world that crashed.
    let dir = project(&[]);
    let engine = with_notes(dir.path(), |ask| {
        let name = ask.file_name().unwrap().to_string_lossy().replace("ask-", "work-");
        let _ = fs::rename(ask, ask.with_file_name(name));
    });
    let start = Instant::now();
    let (code, _, why) = gremlin(dir.path(), &["fix"]);
    assert_eq!((code, why.trim()), (2, "Another Gremlin already has this project open. Close it first."));
    assert!(start.elapsed() < Duration::from_secs(20) && is_clean(dir.path()));
    drop(engine);
}

#[test]
fn a_terminal_waits_for_as_long_as_it_takes() {
    let slow = "{{ config(materialized='table') }} select count(*) as n from range(100000000000) as t(i) where i % 7 = 3";
    let dir = project(&[("models/big.sql", "select 1 as n")]);
    let engine = Arc::new(Engine::open(dir.path()).unwrap());
    run(&engine, RunRequest::default());
    write(dir.path(), "models/big.sql", slow);
    let (pad, rig) = (Arc::new(Pad::beside(&engine)), Arc::new(Rig::beside(&engine)));
    let ideas = Some(Arc::new(Ideas::beside(&engine, &rig)));
    let address = "127.0.0.1:0".parse().unwrap();
    watch(Arc::new(App { workshop: engine.clone(), pad, rig: Some(rig), ideas, key: String::new(), ticket: Mutex::default(), address }));
    let stop = thread::spawn(move || {
        thread::sleep(Duration::from_secs(14));
        engine.stop();
    });
    let start = Instant::now();
    let (code, _, why) = gremlin(dir.path(), &["try"]);
    assert_eq!((code, why.trim()), (2, "Someone stopped it."));
    assert!(start.elapsed() > Duration::from_secs(12));
    stop.join().unwrap();
}
