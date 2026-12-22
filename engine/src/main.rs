use std::{
    collections::HashSet,
    fs,
    io::{ErrorKind, Write},
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    sync::{Arc, Mutex},
    thread,
};

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};

use gremlin::{
    engine::{CheckStatus, Engine, RunRequest, Status},
    server::{self, App},
};

/// Walk around inside your dbt project.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Open a dbt project as a world in your browser
    Open {
        /// The folder with dbt_project.yml
        #[arg(default_value = ".")]
        project: PathBuf,
        #[arg(long, default_value_t = 4747)]
        port: u16,
        /// Only print the link
        #[arg(long)]
        no_browser: bool,
    },
    /// Build a dbt project and check its data, without the world
    Run(RunArgs),
}

#[derive(Args)]
struct RunArgs {
    /// The folder with dbt_project.yml
    #[arg(default_value = ".")]
    project: PathBuf,
    /// Only this model, seed or source, plus whatever it still needs
    #[arg(long, value_name = "NAME")]
    select: Option<String>,
    /// Also rebuild everything that depends on the selected one
    #[arg(long, requires = "select")]
    downstream: bool,
    /// Rebuild incremental models from scratch
    #[arg(long)]
    full_refresh: bool,
}

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Action::Open { project, port, no_browser } => open(project, port, no_browser),
        Action::Run(args) => run(args),
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::from(2)
        }
    }
}

fn open(project: PathBuf, port: u16, no_browser: bool) -> Result<bool> {
    let engine = Arc::new(Engine::open(&project)?);
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(async {
        let home = |port| SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let listener = match tokio::net::TcpListener::bind(home(port)).await {
            Ok(listener) => listener,
            // Someone else has the port. Any free one will do.
            Err(_) => tokio::net::TcpListener::bind(home(0)).await.context("Can't open a local port")?,
        };
        let ticket = server::new_key()?;
        let app = Arc::new(App {
            engine: engine.clone(),
            key: server::new_key()?,
            ticket: Mutex::new((!no_browser).then(|| ticket.clone())),
            address: listener.local_addr()?,
        });
        // What follows the # stays in the browser and is never sent along.
        let link = format!("http://{}/#key={}", app.address, app.key);
        println!("{} is open at\n\n  {link}\n\nPress Ctrl+C to close it.", engine.project().name);
        let door = engine.root.join(".gremlin/open.html");
        if !no_browser && !open_door(&door, &format!("http://{}/#ticket={ticket}", app.address)).is_ok_and(|()| browse(&door)) {
            println!("No browser opened by itself, so open the link yourself.");
        }
        server::watch(engine.clone());
        tokio::select! {
            result = axum::serve(listener, server::router(app)) => result?,
            _ = tokio::signal::ctrl_c() => {}
        }
        if !no_browser {
            let _ = fs::remove_file(door);
        }
        tokio::task::spawn_blocking(move || engine.stop()).await?;
        Ok(true)
    })
}

/// Writes a private page that sends the browser on to the world. The link itself would show up in
/// the list of running programs, where other users of this computer could be quicker with it.
fn open_door(door: &Path, link: &str) -> Result<()> {
    // Gone first, so this never writes through a link that a downloaded project put here.
    if let Err(error) = fs::remove_file(door)
        && error.kind() != ErrorKind::NotFound
    {
        return Err(error.into());
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let page = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>Gremlin</title><meta http-equiv=\"refresh\" content=\"0; url={link}\"><a href=\"{link}\">Open the factory</a>\n"
    );
    Ok(options.open(door)?.write_all(page.as_bytes())?)
}

fn browse(link: &Path) -> bool {
    let program = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    Command::new(program).arg(link).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().is_ok()
}

fn run(args: RunArgs) -> Result<bool> {
    let engine = Engine::open(&args.project)?;
    let project = engine.project();
    let node = match &args.select {
        None => None,
        Some(name) => match project.nodes.iter().find(|n| n.name == *name || n.id == *name) {
            Some(node) => Some(node.id.clone()),
            None => bail!("There is no '{name}' in {}", project.name),
        },
    };
    for notice in &project.notices {
        eprintln!("Note: {notice}");
    }
    let width = project.nodes.iter().map(|n| n.name.len()).max().unwrap_or(0);
    let mut events = engine.subscribe();
    let plan = engine.plan(&RunRequest { node, downstream: args.downstream, full_refresh: args.full_refresh })?;
    let planned = plan.ids();

    let result = thread::scope(|scope| {
        scope.spawn(|| {
            let mut shown = HashSet::new();
            while let Ok(event) = events.blocking_recv() {
                let Ok(event) = serde_json::from_str::<serde_json::Value>(&event) else { continue };
                if event["type"] == "snapshot" && event["run"]["running"] == false {
                    return;
                }
                let (id, state) = (event["id"].as_str().unwrap_or_default(), &event["state"]);
                let line = match state["status"].as_str() {
                    Some("built") => {
                        let rows = state["rows"].as_u64().map(|r| format!("{} rows", group(r))).unwrap_or_default();
                        format!("{rows:>16}  {:>6} ms", state["ms"].as_u64().unwrap_or(0))
                    }
                    Some("error" | "skipped") => state["message"].as_str().unwrap_or_default().to_string(),
                    _ => continue,
                };
                if shown.insert(id.to_string()) {
                    let mark = match state["status"].as_str() {
                        Some("built") => "✓",
                        Some("skipped") => "-",
                        _ => "✗",
                    };
                    let name = project.node(id).map_or(id, |n| n.name.as_str());
                    println!("{mark} {name:<width$}  {line}");
                }
            }
        });
        engine.execute(plan)
    });
    let run = result?;

    let (states, mut good) = (engine.states(), true);
    let (mut passed, mut failed, mut broken, mut open) = (0, 0, 0, 0);
    for node in project.nodes.iter().filter(|n| planned.contains(&n.id)) {
        let state = &states[&node.id];
        good &= !matches!(state.status, Status::Error | Status::Skipped);
        for check in &node.checks {
            let result = &state.checks[&check.id];
            let column = check.column.as_ref().map(|c| format!(" on {c}")).unwrap_or_default();
            match result.status {
                CheckStatus::Passed => passed += 1,
                CheckStatus::Failed => {
                    failed += 1;
                    good &= !check.blocking;
                    let mark = if check.blocking { "✗" } else { "!" };
                    let rows = group(result.failures.unwrap_or(0));
                    println!("{mark} {}: {}{column} found {rows} bad rows", node.name, check.name);
                }
                CheckStatus::Error => {
                    broken += 1;
                    good = false;
                    let why = result.message.as_deref().unwrap_or_default();
                    println!("✗ {}: {}{column} couldn't run. {why}", node.name, check.name);
                }
                CheckStatus::Waiting if state.status == Status::Built && !run.stopped => {
                    open += 1;
                    good = false;
                    println!("✗ {}: {}{column} was not checked, because it needs something that isn't built", node.name, check.name);
                }
                CheckStatus::Waiting | CheckStatus::Running => {}
            }
        }
    }
    let broken = if broken > 0 { format!(", {broken} couldn't run") } else { String::new() };
    let open = if open > 0 { format!(", {open} not checked") } else { String::new() };
    println!("\nFinished in {:.1} s. {passed} checks passed, {failed} failed{broken}{open}.", run.ms as f64 / 1000.0);
    Ok(good && !run.stopped)
}

fn group(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}
