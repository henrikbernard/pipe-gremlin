//! Who gets in, and who doesn't.

use std::{
    fs,
    sync::{Arc, Mutex},
};

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use gremlin::{
    engine::Engine,
    release::{Pad, Stage},
    rig::Rig,
    server::{App, router},
};
use http_body_util::BodyExt;
use tower::ServiceExt;

const HOST: &str = "127.0.0.1:4747";

/// The server for a workshop, with everything next to it.
fn serve(engine: Arc<Engine>, pad: Arc<Pad>, ticket: Option<String>) -> Router {
    let rig = Some(Arc::new(Rig::beside(&engine)));
    let (key, ticket) = ("secret".into(), Mutex::new(ticket));
    router(Arc::new(App { workshop: engine, pad, rig, key, ticket, address: HOST.parse().unwrap() }))
}

fn app() -> (tempfile::TempDir, Router) {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("models")).unwrap();
    fs::write(dir.path().join("dbt_project.yml"), "name: p\n").unwrap();
    fs::write(dir.path().join("models/a.sql"), "select 1 as x").unwrap();
    let engine = Arc::new(Engine::open(dir.path()).unwrap());
    let pad = Arc::new(Pad::beside(&engine));
    (dir, serve(engine, pad, Some("ticket".into())))
}

async fn send(app: &Router, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> (StatusCode, axum::http::HeaderMap, String) {
    let mut request = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = app.clone().oneshot(request.body(Body::from(body.to_string())).unwrap()).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = body.collect().await.unwrap().to_bytes();
    (parts.status, parts.headers, String::from_utf8_lossy(&bytes).into_owned())
}

/// The test program may only end when nothing is running any more. DuckDB is gone by then.
async fn stop(app: &Router) {
    let headers = [HERE, KEY, JSON, ("origin", "http://127.0.0.1:4747")];
    assert_eq!(send(app, "POST", "/api/stop", &headers, "{}").await.0, StatusCode::OK);
}

const KEY: (&str, &str) = ("authorization", "Bearer secret");
const HERE: (&str, &str) = ("host", HOST);
const JSON: (&str, &str) = ("content-type", "application/json");

#[tokio::test]
async fn only_the_key_opens_the_door() {
    let (_dir, app) = app();
    let sql = "/api/code?node=model.a";
    assert_eq!(send(&app, "GET", sql, &[HERE, KEY], "").await.0, StatusCode::OK);
    for wrong in ["Bearer secre", "Bearer secret2", "Bearer ", "secret", "Bearer ticket"] {
        assert_eq!(send(&app, "GET", sql, &[HERE, ("authorization", wrong)], "").await.0, StatusCode::UNAUTHORIZED);
    }
    // Never by cookie or address: browsers share cookies between ports, and addresses end up in histories.
    assert_eq!(send(&app, "GET", sql, &[HERE, ("cookie", "key=secret; gremlin_4747=secret")], "").await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(send(&app, "GET", "/api/code?node=model.a&key=secret", &[HERE], "").await.0, StatusCode::UNAUTHORIZED);
    for path in [
        "/api/events",
        "/api/rows?node=model.a",
        "/api/columns?node=model.a",
        "/api/failures?node=model.a&check=x",
        "/api/attacks?node=model.a",
        "/api/evidence?node=model.a&attack=x",
        "/api/targets",
        "/api/releases?target=prod",
        "/api/changes?node=model.a",
        "/api/trail",
        "/api/differences?node=model.a&attempt=x",
    ] {
        assert_eq!(send(&app, "GET", path, &[HERE], "").await.0, StatusCode::UNAUTHORIZED, "{path}");
    }
}

#[tokio::test]
async fn a_ticket_works_once() {
    let (_dir, app) = app();
    let here = ("origin", "http://127.0.0.1:4747");
    let enter = |headers: Vec<(&'static str, &'static str)>, ticket: &'static str| {
        let app = app.clone();
        async move { send(&app, "POST", "/api/enter", &headers, &format!("{{\"ticket\":\"{ticket}\"}}")).await }
    };
    assert_eq!(enter(vec![HERE, JSON, here], "guess").await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(enter(vec![HERE, JSON, ("origin", "https://evil.example")], "ticket").await.0, StatusCode::FORBIDDEN);
    let (status, headers, body) = enter(vec![HERE, JSON, here], "ticket").await;
    assert_eq!((status, body.as_str()), (StatusCode::OK, "{\"key\":\"secret\"}"));
    assert!(!headers.contains_key("set-cookie"));
    assert_eq!(enter(vec![HERE, JSON, here], "ticket").await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn other_websites_are_kept_out() {
    let (_dir, app) = app();
    let here = ("origin", "http://127.0.0.1:4747");
    let cases = [
        // DNS rebinding: a website that points its own name at this computer.
        ("GET", "/api/code?node=model.a", vec![("host", "evil.example:4747"), KEY]),
        ("GET", "/api/code?node=model.a", vec![KEY]),
        // Another page, also one on a different local port.
        ("POST", "/api/run", vec![HERE, KEY, JSON, ("origin", "https://evil.example")]),
        ("POST", "/api/run", vec![HERE, KEY, JSON, ("origin", "http://127.0.0.1:3000")]),
        ("POST", "/api/run", vec![HERE, KEY, JSON, ("origin", "null")]),
        ("POST", "/api/run", vec![HERE, KEY, JSON]),
    ];
    for (method, path, headers) in cases {
        assert_eq!(send(&app, method, path, &headers, "{}").await.0, StatusCode::FORBIDDEN, "{headers:?}");
    }
    assert_eq!(send(&app, "POST", "/api/run", &[HERE, JSON, here], "{}").await.0, StatusCode::UNAUTHORIZED);
    let plain = [HERE, KEY, here, ("content-type", "text/plain")];
    assert_eq!(send(&app, "POST", "/api/run", &plain, "{}").await.0, StatusCode::BAD_REQUEST);
    assert_eq!(send(&app, "POST", "/api/run", &[HERE, KEY, JSON, here], "{\"nod\": 1}").await.0, StatusCode::BAD_REQUEST);
    assert_eq!(send(&app, "POST", "/api/run", &[HERE, KEY, JSON, here], "{}").await.0, StatusCode::ACCEPTED);
    stop(&app).await;
}

#[tokio::test]
async fn a_run_uses_what_is_on_disk_right_now() {
    let (dir, app) = app();
    let headers = [HERE, KEY, JSON, ("origin", "http://127.0.0.1:4747")];
    fs::write(dir.path().join("models/bad.yml"), "models: [").unwrap();
    let (status, _, body) = send(&app, "POST", "/api/run", &headers, "{}").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body.contains("bad.yml"));
    fs::remove_file(dir.path().join("models/bad.yml")).unwrap();
    fs::write(dir.path().join("models/a.sql"), "select 2 as x").unwrap();
    assert_eq!(send(&app, "POST", "/api/run", &headers, "{}").await.0, StatusCode::ACCEPTED);
    assert!(send(&app, "GET", "/api/code?node=model.a", &[HERE, KEY], "").await.2.contains("select 2 as x"));
    stop(&app).await;
}

#[tokio::test]
async fn only_the_key_lets_the_gremlin_loose() {
    let (dir, app) = app();
    let here = ("origin", "http://127.0.0.1:4747");
    fs::create_dir_all(dir.path().join("seeds")).unwrap();
    fs::write(dir.path().join("seeds/s.csv"), "x\n1\n").unwrap();
    fs::write(dir.path().join("models/a.sql"), "select * from {{ ref('s') }}").unwrap();
    let attack = "{\"node\": \"seed.s\", \"attacks\": [\"twice\"]}";
    assert_eq!(send(&app, "POST", "/api/attack", &[HERE, JSON, here], attack).await.0, StatusCode::UNAUTHORIZED);
    let foreign = [HERE, KEY, JSON, ("origin", "https://evil.example")];
    assert_eq!(send(&app, "POST", "/api/attack", &foreign, attack).await.0, StatusCode::FORBIDDEN);
    let headers = [HERE, KEY, JSON, here];
    assert_eq!(send(&app, "POST", "/api/attack", &headers, "{}").await.0, StatusCode::BAD_REQUEST);
    let (status, _, body) = send(&app, "POST", "/api/attack", &headers, attack).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body.contains("Run the factory first"));

    let get = async |path: &str| send(&app, "GET", path, &[HERE, KEY], "").await;
    let post = async |path: &str, body: &str| {
        // The last one may still be finishing.
        for _ in 0..200 {
            if send(&app, "POST", path, &headers, body).await.0 == StatusCode::ACCEPTED {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("{path} never started");
    };
    post("/api/run", "{}").await;
    post("/api/attack", attack).await;
    assert!(get("/api/attacks?node=seed.s").await.2.contains("Some rows arrive twice"));
    for _ in 0..200 {
        if get("/api/evidence?node=seed.s&attack=twice").await.0 == StatusCode::OK {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    stop(&app).await;
    assert!(get("/api/evidence?node=seed.s&attack=twice").await.2.contains("- unique"));
}

#[tokio::test]
async fn a_try_needs_the_key_and_goes_when_the_factory_runs() {
    let (dir, app) = app();
    let here = ("origin", "http://127.0.0.1:4747");
    let headers = [HERE, KEY, JSON, here];
    for path in ["/api/try", "/api/discard"] {
        assert_eq!(send(&app, "POST", path, &[HERE, JSON, here], "{}").await.0, StatusCode::UNAUTHORIZED, "{path}");
        assert_eq!(
            send(&app, "POST", path, &[HERE, KEY, JSON, ("origin", "https://evil.example")], "{}").await.0,
            StatusCode::FORBIDDEN,
            "{path}"
        );
    }
    assert_eq!(send(&app, "POST", "/api/try", &[HERE, KEY, here, ("content-type", "text/plain")], "{}").await.0, StatusCode::BAD_REQUEST);
    assert_eq!(send(&app, "POST", "/api/try", &headers, "{\"run\": true}").await.0, StatusCode::BAD_REQUEST);

    let get = async |path: &str| send(&app, "GET", path, &[HERE, KEY], "").await;
    let post = async |path: &str| {
        // The last one may still be finishing.
        while send(&app, "POST", path, &headers, "{}").await.0 != StatusCode::ACCEPTED {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    let (status, _, body) = get("/api/trail").await;
    assert_eq!((status, body.contains("Run the factory first")), (StatusCode::UNPROCESSABLE_ENTITY, true), "{body}");
    // What a browser hears when it comes in.
    let state = async || {
        let request = Request::builder().uri("/api/events").header(HERE.0, HERE.1).header(KEY.0, KEY.1).body(Body::empty()).unwrap();
        let mut body = app.clone().oneshot(request).await.unwrap().into_body();
        let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
        let text = String::from_utf8(first.to_vec()).unwrap();
        serde_json::from_str::<serde_json::Value>(text.trim().strip_prefix("data: ").unwrap()).unwrap()
    };
    post("/api/run").await;
    loop {
        let workshop = &state().await["workshop"];
        if workshop["states"]["model.a"]["status"] == "built" && workshop["run"]["running"] == false {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(get("/api/trail?about=model.a").await.2, "{\"task\":null,\"trail\":null}");

    fs::write(dir.path().join("models/a.sql"), "select 2 as x").unwrap();
    post("/api/try").await;
    while state().await["rig"]["stage"] != "done" {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let all = state().await;
    assert_eq!(
        (&all["rig"]["verdict"], &all["try"]["floor"], &all["workshop"]["floor"]),
        (&"fine".into(), &"try".into(), &"workshop".into())
    );
    let id = all["rig"]["id"].as_str().unwrap().to_string();
    let rows = async |place: &str| get(&format!("/api/rows?node=model.a{place}")).await;
    assert!(rows("").await.2.contains("[[\"1\"]]"));
    assert!(rows(&format!("&attempt={id}")).await.2.contains("[[\"2\"]]"));
    assert_eq!(rows("&attempt=0123456789abcdef").await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _, body) = get(&format!("/api/differences?node=model.a&attempt={id}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(get(&format!("/api/trail?attempt={id}")).await.2, "{\"task\":null,\"trail\":null}");

    // Someone wants to do that for real, but by now the files say something else.
    let order = format!("{{\"full_refresh\": true, \"tried\": \"{id}\"}}");
    let edit = |sql: &str| fs::write(dir.path().join("models/a.sql"), sql).unwrap();
    edit("select 3 as x");
    let (status, _, body) = send(&app, "POST", "/api/run", &headers, &order).await;
    assert!(!status.is_success() && body.contains("The files have changed since that try. Try it again."), "{status} {body}");
    assert_eq!(state().await["rig"]["outdated"], true);
    edit("select 2 as x");
    // Now it isn't a try any more.
    while send(&app, "POST", "/api/run", &headers, &order).await.0 != StatusCode::ACCEPTED {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    while state().await["rig"]["stage"] != "empty" {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(rows(&format!("&attempt={id}")).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    stop(&app).await;
}

#[tokio::test]
async fn production_only_opens_for_the_key_and_the_right_name() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("models")).unwrap();
    fs::write(dir.path().join("dbt_project.yml"), "name: p\n").unwrap();
    let profiles =
        "p: {target: dev, outputs: {dev: {type: duckdb, path: dev.duckdb}, prod: {type: duckdb, path: live.duckdb, token: hidden}}}\n";
    fs::write(dir.path().join("profiles.yml"), profiles).unwrap();
    fs::write(dir.path().join("models/a.sql"), "select 1 as x").unwrap();
    let engine = Arc::new(Engine::open(dir.path()).unwrap());
    let pad = Arc::new(Pad::beside(&engine));
    let app = serve(engine, pad.clone(), None);
    let here = ("origin", "http://127.0.0.1:4747");
    let live = dir.path().join("live.duckdb");

    let asks = [
        ("/api/rehearse", "{\"target\": \"prod\"}"),
        ("/api/launch", "{\"id\": \"x\", \"name\": \"prod\"}"),
        ("/api/undo", "{\"target\": \"prod\", \"id\": \"x\", \"name\": \"prod\"}"),
        ("/api/clear", "{}"),
    ];
    for (path, body) in asks {
        let status = async |headers: &[(&str, &str)]| send(&app, "POST", path, headers, body).await.0;
        assert_eq!(status(&[HERE, JSON, here]).await, StatusCode::UNAUTHORIZED, "{path}");
        assert_eq!(status(&[HERE, KEY, JSON, ("origin", "https://evil.example")]).await, StatusCode::FORBIDDEN, "{path}");
        assert_eq!(status(&[HERE, KEY, JSON]).await, StatusCode::FORBIDDEN, "{path}");
        if path != "/api/clear" {
            assert_eq!(status(&[HERE, KEY, here, ("content-type", "text/plain")]).await, StatusCode::BAD_REQUEST, "{path}");
            assert_eq!(send(&app, "POST", path, &[HERE, KEY, JSON, here], "{\"targt\": 1}").await.0, StatusCode::BAD_REQUEST, "{path}");
        }
    }
    // Nothing from profiles.yml but the names and the files.
    let targets = send(&app, "GET", "/api/targets", &[HERE, KEY], "").await.2;
    assert!(targets.contains("live.duckdb") && !targets.contains("hidden"), "{targets}");

    let post = async |path: &str, body: String| send(&app, "POST", path, &[HERE, KEY, JSON, here], &body).await;
    assert_eq!(post("/api/rehearse", asks[0].1.into()).await.0, StatusCode::ACCEPTED);
    while !matches!(pad.state().stage, Stage::Ready | Stage::Blocked) {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let state = pad.state();
    let rows = async |release: &str| send(&app, "GET", &format!("/api/rows?node=model.a&release={release}"), &[HERE, KEY], "").await;
    let (status, _, body) = rows(&state.id).await;
    assert_eq!((status, body.contains("[[\"1\"]]")), (StatusCode::OK, true), "{body}");
    assert_eq!(rows("0123456789abcdef").await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let launch = |name: &str| post("/api/launch", format!("{{\"id\": \"{}\", \"name\": \"{name}\"}}", state.id));
    let (status, _, body) = launch("dev").await;
    assert_eq!((status, live.exists()), (StatusCode::UNPROCESSABLE_ENTITY, false), "{body}");
    let (status, _, body) = launch("prod").await;
    assert_eq!((status, live.exists()), (StatusCode::OK, true), "{body}");
    assert_eq!(launch("prod").await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(rows(&state.id).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(send(&app, "GET", "/api/releases?target=prod", &[HERE, KEY], "").await.2.contains("\"live\":true"));
    // The release that went out has the id of its rehearsal.
    let undo = |id: &str, name: &str| post("/api/undo", format!("{{\"target\": \"prod\", \"id\": \"{id}\", \"name\": \"{name}\"}}"));
    assert_eq!(undo(&state.id, "").await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(undo("x", "prod").await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(undo(&state.id, "prod").await.0, StatusCode::OK);
    stop(&app).await;
}

#[tokio::test]
async fn a_browser_that_leaves_early_does_not_block_the_factory() {
    let (_dir, app) = app();
    let headers = [HERE, KEY, JSON, ("origin", "http://127.0.0.1:4747")];
    // Long enough to get going, far too short for an answer.
    let _ = tokio::time::timeout(std::time::Duration::ZERO, send(&app, "POST", "/api/run", &headers, "{}")).await;
    for _ in 0..200 {
        if send(&app, "GET", "/api/rows?node=model.a", &[HERE, KEY], "").await.0 == StatusCode::OK
            && send(&app, "POST", "/api/run", &headers, "{}").await.0 == StatusCode::ACCEPTED
        {
            return stop(&app).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the factory is stuck");
}

#[tokio::test]
async fn answers_carry_no_way_to_run_foreign_code() {
    let (_dir, app) = app();
    let (status, headers, body) = send(&app, "GET", "/api/code?node=model.a", &[HERE, KEY], "").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("select 1 as x"));
    let policy = headers["content-security-policy"].to_str().unwrap();
    assert!(policy.contains("default-src 'none'") && !policy.contains("unsafe"));
    assert!(!headers.contains_key("access-control-allow-origin"));
    let (status, _, body) = send(&app, "GET", "/api/rows?node=model.nope", &[HERE, KEY], "").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("isn't in the project"));
    assert_eq!(send(&app, "GET", "/../Cargo.toml", &[HERE, KEY], "").await.0, StatusCode::NOT_FOUND);
}
