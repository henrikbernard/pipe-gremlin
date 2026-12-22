//! The local web server behind the world. Only this computer, and only with the key, gets in.

use std::{
    convert::Infallible,
    net::SocketAddr,
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use anyhow::Result;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Query, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post},
};
use rust_embed::RustEmbed;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::json;
use tokio_stream::{Stream, StreamExt, wrappers::BroadcastStream};
use walkdir::WalkDir;

use crate::{
    engine::{Engine, RaidRequest, RunRequest},
    warehouse::lock,
};

const ROWS: usize = 100;

#[derive(RustEmbed)]
#[folder = "../world/dist"]
#[allow_missing = true]
struct World;

pub struct App {
    pub engine: Arc<Engine>,
    pub key: String,
    /// Can be swapped for the key once, by the browser that Gremlin starts itself. Other users of
    /// this computer can see the arguments of a program, so the real key must not be among them.
    pub ticket: Mutex<Option<String>>,
    pub address: SocketAddr,
}

pub fn new_key() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("No secure random numbers: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/api/events", get(events))
        .route("/api/sql", get(sql))
        .route("/api/rows", get(rows))
        .route("/api/columns", get(columns))
        .route("/api/failures", get(failures))
        .route("/api/attacks", get(attacks))
        .route("/api/evidence", get(evidence))
        .route("/api/run", post(run))
        .route("/api/attack", post(attack))
        .route("/api/stop", post(stop))
        .route("/api/enter", post(enter))
        .fallback(world)
        .layer(DefaultBodyLimit::max(64 * 1024))
        .layer(middleware::from_fn_with_state(app.clone(), guard))
        .with_state(app)
}

async fn guard(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    let refused = admit(&app, request.method(), request.uri(), request.headers()).err();
    secure(match refused {
        Some(response) => *response,
        None => next.run(request).await,
    })
}

/// Keeps out other websites, other computers and other users of this one.
fn admit(app: &App, method: &Method, uri: &Uri, headers: &HeaderMap) -> Result<(), Box<Response>> {
    let refuse = |status, message| Err(Box::new(problem(status, message)));
    let port = app.address.port();
    let hosts = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    let head = |name| headers.get(name).and_then(|v: &HeaderValue| v.to_str().ok());

    // Another name for this address means a website is posing as us (DNS rebinding).
    let host = head(header::HOST).unwrap_or_default();
    if !hosts.iter().any(|h| h == host) {
        return refuse(StatusCode::FORBIDDEN, "Open Gremlin at the address it printed.");
    }
    let origin = head(header::ORIGIN);
    let foreign = origin.is_some_and(|o| o != format!("http://{host}"));
    if foreign || (method != Method::GET && origin.is_none()) {
        return refuse(StatusCode::FORBIDDEN, "This request came from another website.");
    }

    // The page itself holds no data, and swapping a ticket needs the ticket.
    if !uri.path().starts_with("/api/") || uri.path() == "/api/enter" {
        return Ok(());
    }
    // Not a cookie: browsers send those to every port, so also to servers of other users.
    let given = head(header::AUTHORIZATION).and_then(|value| value.strip_prefix("Bearer "));
    if !given.is_some_and(|key| same(key, &app.key)) {
        return refuse(StatusCode::UNAUTHORIZED, "Open the full link that Gremlin printed in the terminal.");
    }
    Ok(())
}

/// Compares every byte, so timing says nothing about the key.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

fn secure(mut response: Response) -> Response {
    let headers = response.headers_mut();
    for (name, value) in [
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; img-src 'self' data: blob:; \
             connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        ),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CACHE_CONTROL, "no-store"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

fn problem(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

async fn world(uri: Uri) -> Response {
    let path = match uri.path().trim_start_matches('/') {
        "" => "index.html",
        path => path,
    };
    match World::get(path) {
        Some(file) => ([(header::CONTENT_TYPE, content_type(path))], file.data).into_response(),
        None if path == "index.html" => problem(StatusCode::NOT_FOUND, "The world isn't built. Run 'make' in the Gremlin folder."),
        None => problem(StatusCode::NOT_FOUND, "Not found"),
    }
}

fn content_type(path: &str) -> &'static str {
    match Path::new(path).extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("svg") => "image/svg+xml",
        Some("glb") => "model/gltf-binary",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

async fn events(State(app): State<Arc<App>>) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    // Subscribe first: anything that happens while the snapshot is made still arrives.
    let live = BroadcastStream::new(app.engine.subscribe());
    let first = tokio_stream::once(app.engine.snapshot().to_string());
    let engine = app.engine.clone();
    let rest = live.map(move |event| match event {
        Ok(text) => text.to_string(),
        // Too slow to keep up, so start again from the current state.
        Err(_) => engine.snapshot().to_string(),
    });
    Sse::new(first.chain(rest).map(|text| Ok(Event::default().data(text)))).keep_alive(KeepAlive::default())
}

#[derive(Deserialize)]
struct NodeQuery {
    node: String,
}

#[derive(Deserialize)]
struct CheckQuery {
    node: String,
    check: String,
}

#[derive(Deserialize)]
struct AttackQuery {
    node: String,
    attack: String,
}

/// Database work happens off the async threads, and errors become a readable message.
async fn answer<T: serde::Serialize + Send + 'static>(app: Arc<App>, work: impl FnOnce(&Engine) -> Result<T> + Send + 'static) -> Response {
    match tokio::task::spawn_blocking(move || work(&app.engine)).await {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(error)) => problem(StatusCode::UNPROCESSABLE_ENTITY, &error.to_string()),
        Err(_) => problem(StatusCode::INTERNAL_SERVER_ERROR, "Gremlin hit a bug while doing this. The terminal has the details."),
    }
}

async fn sql(State(app): State<Arc<App>>, Query(q): Query<NodeQuery>) -> Response {
    let project = app.engine.project();
    let Some(node) = project.node(&q.node) else {
        return problem(StatusCode::NOT_FOUND, "That machine isn't in the project");
    };
    let seed = node.kind == crate::project::Kind::Seed;
    Json(json!({
        "written": if seed { "" } else { &node.raw },
        "compiled": node.compiled,
        "compiled_next": node.compiled_next.as_ref().and_then(|next| next.as_ref().ok()),
        "relation": node.relation.as_ref().map(|r| &r.sql),
    }))
    .into_response()
}

async fn rows(State(app): State<Arc<App>>, Query(q): Query<NodeQuery>) -> Response {
    answer(app, move |engine| engine.rows(&q.node, ROWS)).await
}

async fn columns(State(app): State<Arc<App>>, Query(q): Query<NodeQuery>) -> Response {
    answer(app, move |engine| engine.columns(&q.node)).await
}

async fn failures(State(app): State<Arc<App>>, Query(q): Query<CheckQuery>) -> Response {
    answer(app, move |engine| engine.failing_rows(&q.node, &q.check, ROWS)).await
}

async fn attacks(State(app): State<Arc<App>>, Query(q): Query<NodeQuery>) -> Response {
    answer(app, move |engine| engine.attacks(&q.node)).await
}

async fn evidence(State(app): State<Arc<App>>, Query(q): Query<AttackQuery>) -> Response {
    answer(app, move |engine| engine.details(&q.node, &q.attack)).await
}

async fn run(State(app): State<Arc<App>>, headers: HeaderMap, body: String) -> Response {
    start(app, headers, body, |engine: &Engine, request: RunRequest| engine.plan(&request), |engine, plan| engine.execute(plan)).await
}

async fn attack(State(app): State<Arc<App>>, headers: HeaderMap, body: String) -> Response {
    start(app, headers, body, |engine: &Engine, request: RaidRequest| engine.plan_raid(&request), |engine, raid| engine.execute_raid(raid))
        .await
}

/// Plans what was asked for and answers. The work itself goes on in the background.
async fn start<Asked: DeserializeOwned + Send + 'static, Plan: Send + 'static, Done>(
    app: Arc<App>,
    headers: HeaderMap,
    body: String,
    plan: impl FnOnce(&Engine, Asked) -> Result<Plan> + Send + 'static,
    execute: impl FnOnce(&Engine, Plan) -> Result<Done> + Send + 'static,
) -> Response {
    let json = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|t| t.starts_with("application/json"));
    let request: Asked = match serde_json::from_str(&body) {
        Ok(request) if json => request,
        _ => return problem(StatusCode::BAD_REQUEST, "The run request wasn't valid JSON"),
    };
    let engine = app.engine.clone();
    let started = tokio::task::spawn_blocking(move || {
        // What's on disk right now is what runs, also when it was saved a moment ago.
        engine.reload()?;
        let plan = plan(&engine, request)?;
        // Started right here: a plan that nobody runs would keep the factory occupied for good, and
        // whoever asked may be gone by the time this is answered.
        thread::spawn(move || {
            if let Err(error) = execute(&engine, plan) {
                eprintln!("The run failed: {error:#}");
                engine.publish(json!({"type": "trouble", "message": error.to_string()}));
            }
        });
        anyhow::Ok(())
    });
    match started.await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => return problem(StatusCode::CONFLICT, &format!("{error:#}")),
        Err(_) => return problem(StatusCode::INTERNAL_SERVER_ERROR, "Gremlin hit a bug while planning this run."),
    }
    (StatusCode::ACCEPTED, Json(json!({"started": true}))).into_response()
}

#[derive(Deserialize)]
struct Entry {
    ticket: String,
}

async fn enter(State(app): State<Arc<App>>, Json(entry): Json<Entry>) -> Response {
    match lock(&app.ticket).take_if(|ticket| same(&entry.ticket, ticket)) {
        Some(_) => Json(json!({"key": app.key})).into_response(),
        None => problem(StatusCode::UNAUTHORIZED, "This link was already used. Open the one that Gremlin printed in the terminal."),
    }
}

async fn stop(State(app): State<Arc<App>>) -> Response {
    answer(app, |engine| {
        engine.stop();
        Ok(json!({"stopped": true}))
    })
    .await
}

/// Rebuilds the world when files in the project change.
pub fn watch(engine: Arc<Engine>) {
    thread::spawn(move || {
        let mut known = signature(&engine.root);
        loop {
            thread::sleep(Duration::from_millis(700));
            let current = signature(&engine.root);
            if current == known {
                continue;
            }
            match engine.reload() {
                Ok(true) => known = current,
                // A run is using the old version. Try again when it's done.
                Ok(false) => {}
                Err(error) => {
                    known = current;
                    engine.publish(json!({"type": "trouble", "message": format!("{error:#}")}));
                }
            }
        }
    });
}

fn signature(root: &Path) -> Vec<(std::path::PathBuf, u64, Option<std::time::SystemTime>)> {
    let skip = ["target", "dbt_packages", "logs", "node_modules", "venv"];
    WalkDir::new(root)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            e.depth() == 0 || !(name.starts_with('.') || (e.file_type().is_dir() && skip.contains(&name.as_ref())))
        })
        .flatten()
        .filter(|e| matches!(e.path().extension().and_then(|x| x.to_str()), Some("sql" | "yml" | "yaml" | "csv" | "py")))
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            Some((e.into_path(), meta.len(), meta.modified().ok()))
        })
        .collect()
}
