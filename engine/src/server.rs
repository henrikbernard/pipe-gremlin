//! The local web server behind the world. Only this computer, and only with the key, gets in.

use std::{
    convert::Infallible,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use anyhow::{Context, Result};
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
    desk::Desk,
    floor::{Factory, Job, RaidRequest, RunRequest, Stopped},
    idea::{About, Ideas},
    production::{What, hex},
    release::{Pad, Wish},
    rig::{self, Rig},
    warehouse::lock,
};

const ROWS: usize = 100;

#[derive(RustEmbed)]
#[folder = "../world/dist"]
#[allow_missing = true]
struct World;

pub struct App {
    pub workshop: Arc<dyn Factory>,
    pub pad: Arc<Pad>,
    /// Where changes are tried. Nothing for a project where Gremlin can't do that yet.
    pub rig: Option<Arc<Rig>>,
    /// What the gremlin would do about a problem. Also only there when it can try that.
    pub ideas: Option<Arc<Ideas>>,
    pub key: String,
    /// Can be swapped for the key once, by the browser that Gremlin starts itself. Other users of
    /// this computer can see the arguments of a program, so the real key must not be among them.
    pub ticket: Mutex<Option<String>>,
    pub address: SocketAddr,
}

pub fn new_key() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("No secure random numbers: {e}"))?;
    Ok(hex(&bytes))
}

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/api/events", get(events))
        .route("/api/code", get(code))
        .route("/api/output", get(output))
        .route("/api/rows", get(rows))
        .route("/api/columns", get(columns))
        .route("/api/failures", get(failures))
        .route("/api/attacks", get(attacks))
        .route("/api/evidence", get(evidence))
        .route("/api/targets", get(targets))
        .route("/api/releases", get(releases))
        .route("/api/changes", get(changes))
        .route("/api/trail", get(trail))
        .route("/api/differences", get(differences))
        .route("/api/run", post(run))
        .route("/api/try", post(attempt))
        .route("/api/discard", post(discard))
        .route("/api/ideas", post(think))
        .route("/api/show", post(show))
        .route("/api/keep", post(keep))
        .route("/api/takeout", post(take_out))
        .route("/api/forget", post(forget))
        .route("/api/attack", post(attack))
        .route("/api/rehearse", post(rehearse))
        .route("/api/launch", post(launch))
        .route("/api/clear", post(clear))
        .route("/api/undo", post(undo))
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
        Some("webp") => "image/webp",
        Some("glb") => "model/gltf-binary",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// The workshop, the launch pad with the release that's on it, the change that someone tried, and what the gremlin has in mind.
fn everything(app: &App) -> String {
    let release = app.pad.release().map(|release| release.engine.snapshot());
    let attempt = app.rig.as_ref().and_then(|rig| rig.attempt()).map(|attempt| attempt.engine.snapshot());
    let rig = app.rig.as_ref().map(|rig| rig.state());
    json!({
        "type": "all",
        "workshop": app.workshop.snapshot(),
        "pad": app.pad.state(),
        "release": release,
        "rig": rig,
        "try": attempt,
        "ideas": app.ideas.as_ref().map(|ideas| ideas.state()),
        "kept": app.ideas.as_ref().map(|ideas| ideas.kept()),
    })
    .to_string()
}

async fn events(State(app): State<Arc<App>>) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    // Subscribe first: anything that happens while the first message is made still arrives.
    let live = BroadcastStream::new(app.workshop.subscribe());
    let first = tokio_stream::once(everything(&app));
    let rest = live.map(move |event| match event {
        Ok(text) => text.to_string(),
        // Too slow to keep up, so start again from the current state.
        Err(_) => everything(&app),
    });
    Sse::new(first.chain(rest).map(|text| Ok(Event::default().data(text)))).keep_alive(KeepAlive::default())
}

/// Which factory a question is about: the one of this release, the one of this try, or else the workshop.
#[derive(Default, Deserialize)]
struct Place {
    release: Option<String>,
    attempt: Option<String>,
}

#[derive(Deserialize)]
struct NodeQuery {
    node: String,
    #[serde(flatten)]
    place: Place,
}

#[derive(Deserialize)]
struct CheckQuery {
    node: String,
    check: String,
    #[serde(flatten)]
    place: Place,
}

#[derive(Deserialize)]
struct AttackQuery {
    node: String,
    attack: String,
    #[serde(flatten)]
    place: Place,
}

#[derive(Deserialize)]
struct TrailQuery {
    /// The id of a machine or a check. Without one, it's about the first thing that's wrong.
    about: Option<String>,
    #[serde(flatten)]
    place: Place,
}

#[derive(Deserialize)]
struct TargetQuery {
    target: String,
}

impl App {
    fn rig(&self) -> Result<&Arc<Rig>> {
        self.rig.as_ref().context(rig::NOT_YET)
    }

    fn ideas(&self) -> Result<&Arc<Ideas>> {
        self.ideas.as_ref().context(rig::NOT_YET)
    }
}

/// Asks the factory that a question is about.
fn ask<T>(app: &App, place: &Place, question: impl FnOnce(&dyn Factory) -> Result<T>) -> Result<T> {
    match (&place.release, &place.attempt) {
        (Some(id), _) => question(&*app.pad.this_release(id)?.engine),
        (None, Some(id)) => question(&*app.rig()?.this_attempt(id)?.engine),
        (None, None) => question(&*app.workshop),
    }
}

/// Database work happens off the async threads, and errors become a readable message.
async fn answer<T: serde::Serialize + Send + 'static>(app: Arc<App>, work: impl FnOnce(&App) -> Result<T> + Send + 'static) -> Response {
    match tokio::task::spawn_blocking(move || work(&app)).await {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(error)) => problem(StatusCode::UNPROCESSABLE_ENTITY, &format!("{error:#}")),
        Err(_) => problem(StatusCode::INTERNAL_SERVER_ERROR, "Gremlin hit a bug while doing this. The terminal has the details."),
    }
}

async fn code(State(app): State<Arc<App>>, Query(q): Query<NodeQuery>) -> Response {
    answer(app, move |app| ask(app, &q.place, |factory| factory.code(&q.node))).await
}

async fn output(State(app): State<Arc<App>>, Query(q): Query<NodeQuery>) -> Response {
    answer(app, move |app| ask(app, &q.place, |factory| factory.output(&q.node))).await
}

async fn rows(State(app): State<Arc<App>>, Query(q): Query<NodeQuery>) -> Response {
    answer(app, move |app| ask(app, &q.place, |factory| factory.rows(&q.node, ROWS))).await
}

async fn columns(State(app): State<Arc<App>>, Query(q): Query<NodeQuery>) -> Response {
    answer(app, move |app| ask(app, &q.place, |factory| factory.columns(&q.node))).await
}

async fn failures(State(app): State<Arc<App>>, Query(q): Query<CheckQuery>) -> Response {
    answer(app, move |app| ask(app, &q.place, |factory| factory.failing_rows(&q.node, &q.check, ROWS))).await
}

async fn attacks(State(app): State<Arc<App>>, Query(q): Query<NodeQuery>) -> Response {
    answer(app, move |app| ask(app, &q.place, |factory| factory.attacks(&q.node))).await
}

async fn evidence(State(app): State<Arc<App>>, Query(q): Query<AttackQuery>) -> Response {
    answer(app, move |app| ask(app, &q.place, |factory| factory.details(&q.node, &q.attack))).await
}

async fn targets(State(app): State<Arc<App>>) -> Response {
    answer(app, |app| app.pad.targets()).await
}

async fn releases(State(app): State<Arc<App>>, Query(q): Query<TargetQuery>) -> Response {
    answer(app, move |app| app.pad.history(&q.target)).await
}

/// Some of the rows that the release on the launch pad would change.
async fn changes(State(app): State<Arc<App>>, Query(q): Query<NodeQuery>) -> Response {
    answer(app, move |app| app.pad.examples(&q.place.release.unwrap_or_default(), &q.node)).await
}

/// Some of the rows that are different in a try.
async fn differences(State(app): State<Arc<App>>, Query(q): Query<NodeQuery>) -> Response {
    answer(app, move |app| app.rig()?.examples(&q.place.attempt.unwrap_or_default(), &q.node)).await
}

/// Where a problem starts, the same as a task for a coding agent, and what the gremlin could try itself.
async fn trail(State(app): State<Arc<App>>, Query(q): Query<TrailQuery>) -> Response {
    let work = move |app: &App| {
        // First, because there can be another release on the pad by the time it knows.
        let state = app.pad.state();
        let target = q.place.release.as_ref().filter(|id| **id == state.id).map(|_| state.target);
        let is_workshop = q.place.release.is_none() && q.place.attempt.is_none();
        let ideas = app.ideas.as_ref().filter(|_| is_workshop);
        let trail = match ideas {
            Some(ideas) => ideas.follow(q.about.as_deref())?,
            None => ask(app, &q.place, |factory| factory.trail(q.about.as_deref()))?,
        };
        let task = trail.as_ref().map(|trail| trail.task(target.as_deref()));
        let prospects = trail.as_ref().zip(ideas).map(|(trail, ideas)| ideas.prospects(trail));
        Ok(json!({"trail": trail, "task": task, "prospects": prospects}))
    };
    answer(app, work).await
}

async fn run(State(app): State<Arc<App>>, headers: HeaderMap, body: String) -> Response {
    let plan = |app: &App, request: RunRequest| {
        // What's on disk right now is what runs, also when it was saved a moment ago.
        app.workshop.reload()?;
        if let Some(id) = &request.tried {
            app.rig()?.still_fits(id)?;
        }
        app.workshop.clone().plan_run(&request)
    };
    // After this, a try has nothing new to say any more.
    let work = |app: &App, job: Job| {
        app.rig.iter().for_each(|rig| rig.discard());
        app.ideas.iter().for_each(|ideas| ideas.discard());
        job()
    };
    start(app, &headers, &body, plan, work).await
}

async fn attack(State(app): State<Arc<App>>, headers: HeaderMap, body: String) -> Response {
    let plan = |app: &App, request: RaidRequest| {
        app.workshop.reload()?;
        app.workshop.clone().plan_attack(&request, None)
    };
    start(app, &headers, &body, plan, |_, job| job()).await
}

/// Tries the files as they are now, next to the workshop.
async fn attempt(State(app): State<Arc<App>>, headers: HeaderMap, body: String) -> Response {
    let plan = |app: &App, wish: rig::Wish| Ok((app.rig()?.start()?, wish));
    start(app, &headers, &body, plan, |app, (shift, wish)| app.rig()?.work(shift, &wish)).await
}

/// Throws away the change that someone tried. The files stay the way they are.
async fn discard(State(app): State<Arc<App>>) -> Response {
    answer(app, |app| {
        let rig = app.rig()?;
        let _shift = rig.start()?;
        rig.discard();
        Ok(json!({"discarded": true}))
    })
    .await
}

/// Lets the gremlin look for ideas, and try each of them next to the workshop. That changes no file of the project.
async fn think(State(app): State<Arc<App>>, headers: HeaderMap, body: String) -> Response {
    let plan = |app: &App, about: About| {
        app.ideas()?;
        Ok((app.rig()?.start()?, about))
    };
    start(app, &headers, &body, plan, |app, (shift, about)| app.ideas()?.think(shift, &about, None)).await
}

/// Which idea it's about.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdeaRequest {
    id: String,
}

/// Lets someone walk through the factory as it is with an idea.
async fn show(State(app): State<Arc<App>>, headers: HeaderMap, body: String) -> Response {
    match asked::<IdeaRequest>(&headers, &body) {
        Ok(ask) => {
            let work = move |app: &App| {
                let _shift = app.rig()?.start()?;
                app.ideas()?.show(&ask.id)?;
                Ok(json!({"shown": true}))
            };
            answer(app, work).await
        }
        Err(refused) => *refused,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeepRequest {
    id: String,
    /// What a person typed in the blanks.
    #[serde(default)]
    cells: Vec<String>,
}

/// Puts an idea in the file that it's for. The page only says which one, and what someone typed in it. Never what else goes in there,
/// or where. After that, it shows what the project does now.
async fn keep(State(app): State<Arc<App>>, headers: HeaderMap, body: String) -> Response {
    let plan = |app: &App, ask: KeepRequest| {
        let shift = app.rig()?.start()?;
        app.ideas()?.keep(&ask.id, &ask.cells)?;
        Ok((shift, ask.id))
    };
    start(app, &headers, &body, plan, |app, (shift, id)| app.ideas()?.follow_up(shift, &id)).await
}

/// Takes an idea out of its file again.
async fn take_out(State(app): State<Arc<App>>, headers: HeaderMap, body: String) -> Response {
    match asked::<IdeaRequest>(&headers, &body) {
        Ok(ask) => {
            let work = move |app: &App| {
                let _shift = app.rig()?.start()?;
                app.ideas()?.take_out(&ask.id)?;
                Ok(json!({"gone": true}))
            };
            answer(app, work).await
        }
        Err(refused) => *refused,
    }
}

/// Throws away what the gremlin has in mind. What's in the files already stays there.
async fn forget(State(app): State<Arc<App>>) -> Response {
    answer(app, |app| {
        let ideas = app.ideas()?;
        let _shift = app.rig()?.start()?;
        ideas.discard();
        Ok(json!({"forgotten": true}))
    })
    .await
}

/// Builds a release and shows what it would change. This never writes in production.
async fn rehearse(State(app): State<Arc<App>>, headers: HeaderMap, body: String) -> Response {
    let plan = |app: &App, wish: Wish| Ok((app.pad.start()?, wish));
    start(app, &headers, &body, plan, |app, (shift, wish)| app.pad.rehearse(shift, &wish, What::Deploy)).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LaunchRequest {
    id: String,
    /// The name of the target, typed by a person.
    name: String,
}

/// Puts the release in production, and answers when it's there.
async fn launch(State(app): State<Arc<App>>, headers: HeaderMap, body: String) -> Response {
    match asked::<LaunchRequest>(&headers, &body) {
        Ok(ask) => answer(app, move |app| app.pad.launch(app.pad.start()?, &ask.id, &ask.name)).await,
        Err(refused) => *refused,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UndoRequest {
    target: String,
    /// The id of the release that someone wants to undo.
    id: String,
    /// The name of the target, typed by a person.
    name: String,
}

/// Takes back the last release, and answers when that's done.
async fn undo(State(app): State<Arc<App>>, headers: HeaderMap, body: String) -> Response {
    match asked::<UndoRequest>(&headers, &body) {
        Ok(ask) => answer(app, move |app| app.pad.undo(app.pad.start()?, &ask.target, &ask.id, &ask.name)).await,
        Err(refused) => *refused,
    }
}

/// Throws away the release that's on the launch pad.
async fn clear(State(app): State<Arc<App>>) -> Response {
    answer(app, |app| {
        let _shift = app.pad.start()?;
        app.pad.discard();
        Ok(json!({"cleared": true}))
    })
    .await
}

/// Reads what was asked for. Only from our own page: another website can't send this type.
fn asked<T: DeserializeOwned>(headers: &HeaderMap, body: &str) -> Result<T, Box<Response>> {
    let json = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|t| t.starts_with("application/json"));
    match serde_json::from_str(body) {
        Ok(asked) if json => Ok(asked),
        _ => Err(Box::new(problem(StatusCode::BAD_REQUEST, "The request wasn't valid JSON"))),
    }
}

/// Plans what was asked for and answers. The work itself goes on in the background.
async fn start<Asked: DeserializeOwned + Send + 'static, Plan: Send + 'static, Done>(
    app: Arc<App>,
    headers: &HeaderMap,
    body: &str,
    plan: impl FnOnce(&App, Asked) -> Result<Plan> + Send + 'static,
    execute: impl FnOnce(&App, Plan) -> Result<Done> + Send + 'static,
) -> Response {
    let request: Asked = match asked(headers, body) {
        Ok(request) => request,
        Err(refused) => return *refused,
    };
    let started = tokio::task::spawn_blocking(move || {
        let plan = plan(&app, request)?;
        // Started right here: a plan that nobody runs would keep the factory occupied for good, and
        // whoever asked may be gone by the time this is answered.
        thread::spawn(move || {
            if let Err(error) = execute(&app, plan)
                && !error.is::<Stopped>()
            {
                eprintln!("That didn't work: {error:#}");
                app.workshop.publish(json!({"type": "trouble", "message": format!("{error:#}")}));
            }
        });
        anyhow::Ok(())
    });
    match started.await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => return problem(StatusCode::CONFLICT, &format!("{error:#}")),
        Err(_) => {
            return problem(StatusCode::INTERNAL_SERVER_ERROR, "Gremlin hit a bug while planning this. The terminal has the details.");
        }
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
    answer(app, |app| {
        app.workshop.stop();
        Ok(json!({"stopped": true}))
    })
    .await
}

/// Rebuilds the world when files in the project change, and does what someone in a terminal asks for.
pub fn watch(app: Arc<App>) {
    if let (Some(rig), Some(ideas)) = (&app.rig, &app.ideas) {
        Desk::open(&app.workshop.root).tend(rig.clone(), ideas.clone());
    }
    thread::spawn(move || {
        let workshop = &app.workshop;
        let mut known = signature(&workshop.root, &workshop.sources());
        loop {
            thread::sleep(Duration::from_millis(700));
            app.pad.tidy();
            app.rig.iter().for_each(|rig| rig.tidy());
            app.ideas.iter().for_each(|ideas| ideas.tidy());
            let current = signature(&workshop.root, &workshop.sources());
            if current == known {
                continue;
            }
            app.pad.project_changed();
            app.rig.iter().for_each(|rig| rig.project_changed());
            app.ideas.iter().for_each(|ideas| ideas.project_changed());
            match workshop.reload() {
                Ok(true) => {
                    known = current;
                    // Whatever was wrong with the files isn't any more, also when the project is the way it was before that.
                    workshop.publish(json!({"type": "files"}));
                }
                // A run is using the old version. Try again when it's done.
                Ok(false) => {}
                Err(error) => {
                    known = current;
                    workshop.publish(json!({"type": "trouble", "message": format!("{error:#}"), "files": true}));
                }
            }
        }
    });
}

fn signature(root: &Path, more: &[PathBuf]) -> Vec<(PathBuf, u64, Option<std::time::SystemTime>)> {
    let skip = ["target", "dbt_packages", "logs", "node_modules", "venv"];
    let about = |path: PathBuf| {
        let meta = path.metadata().ok()?;
        Some((path, meta.len(), meta.modified().ok()))
    };
    let usual = WalkDir::new(root)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            e.depth() == 0 || !(name.starts_with('.') || (e.file_type().is_dir() && skip.contains(&name.as_ref())))
        })
        .flatten()
        .filter(|e| matches!(e.path().extension().and_then(|x| x.to_str()), Some("sql" | "yml" | "yaml" | "csv" | "py")))
        .map(walkdir::DirEntry::into_path);
    usual.chain(more.iter().cloned()).filter_map(about).collect()
}
