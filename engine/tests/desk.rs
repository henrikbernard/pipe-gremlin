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
    // This came with the project, so nobody asked for it.
    write(root, ".gremlin/ask-0123456789abcdef.json", "{\"try\":{}}");
    let app = App {
        workshop: engine.clone(),
        pad,
        rig: Some(rig.clone()),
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
    let address = "127.0.0.1:0".parse().unwrap();
    watch(Arc::new(App { workshop: engine.clone(), pad, rig: Some(rig), key: String::new(), ticket: Mutex::default(), address }));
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
