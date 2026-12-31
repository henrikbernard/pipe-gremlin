use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{BufRead, ErrorKind, IsTerminal, Write},
    iter,
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Parser, Subcommand};
use serde_json::Value as Json;
use tokio::sync::broadcast::{Receiver, error::RecvError};

use gremlin::{
    attack::{Outcome, Report, State as Fate},
    dbt::is_hook,
    desk::{self, Answer, Ask, Reached},
    engine::Engine,
    example,
    floor::{CheckState, CheckStatus, Factory, Floor, Job, RaidRequest, RunRequest, RunState, Status, Stopped},
    idea::{self, About, Idea, Ideas, Mark, keep},
    pipeline,
    production::{Entry, What},
    project::{Check, Kind, Node, Project, Way},
    release::{Cargo, Change, Line, NO_TARGETS, Pad, Stage, State, Wish, shell_word},
    rig::{self, News, Rig, Tally, Turn},
    runner::Runner,
    server::{self, App},
    trail::{self, Stop, Trail, group},
    warehouse::Rows,
};

/// Walk around inside your data pipeline: a dbt project, or code of your own that's described in gremlin.yml.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Open a project as a world in your browser
    Open {
        /// The folder with dbt_project.yml or gremlin.yml
        #[arg(default_value = ".")]
        project: PathBuf,
        #[command(flatten)]
        window: Window,
    },
    /// Make a small project with a mistake in its data, and open that
    Example {
        /// The folder to put it in
        #[arg(default_value = "harbour-bikes")]
        folder: PathBuf,
        #[command(flatten)]
        window: Window,
    },
    /// Build a project and check its data, without the world
    Run(RunArgs),
    /// Show what the changes you made since the last run do to your checks and tables, without doing it
    Try {
        /// The folder with dbt_project.yml. Build it first with "gremlin run"
        #[arg(default_value = ".")]
        project: PathBuf,
        /// Build incremental models from scratch
        #[arg(long)]
        full_refresh: bool,
    },
    /// Find out where a problem starts, from the check that failed back to the data or the code that's behind it. When a few lines are
    /// enough, this also tries what the gremlin would do about it
    Fix(FixArgs),
    /// Let the gremlin break copies of your raw data, and see what your checks notice
    Attack {
        /// The folder with dbt_project.yml or gremlin.yml. Build it first with "gremlin run"
        #[arg(default_value = ".")]
        project: PathBuf,
        /// Only this source, seed or raw table
        #[arg(long, value_name = "NAME")]
        select: Option<String>,
        /// Don't start another attack after this many minutes
        #[arg(long, value_name = "NUMBER")]
        minutes: Option<u32>,
    },
    /// Build the project next to production, show what would change, and change it all at once if you agree
    Deploy(DeployArgs),
    /// Put back what was in production before the last release
    Undo(TargetArgs),
    /// Build production again from today's raw data, with the version you deployed last. Asks nothing
    Refresh(TargetArgs),
    /// List everything that was released
    Releases(TargetArgs),
}

#[derive(Args)]
struct Window {
    #[arg(long, default_value_t = 4747)]
    port: u16,
    /// Only print the link
    #[arg(long)]
    no_browser: bool,
}

#[derive(Args)]
struct TargetArgs {
    /// The folder with dbt_project.yml or gremlin.yml
    #[arg(default_value = ".")]
    project: PathBuf,
    /// The name of an output in profiles.yml, or of a target in gremlin.yml
    #[arg(long, value_name = "NAME")]
    target: Option<String>,
}

#[derive(Args)]
struct DeployArgs {
    #[command(flatten)]
    place: TargetArgs,
    /// Only show what would change
    #[arg(long)]
    dry_run: bool,
    /// Go back to the version of this release instead of using the files on disk
    #[arg(long, value_name = "NUMBER")]
    from: Option<u64>,
    /// Build incremental models and seeds from scratch. Without any dbt: start with an empty database instead of production's tables
    #[arg(long)]
    full_refresh: bool,
    /// Don't let the gremlin attack it first
    #[arg(long)]
    no_attacks: bool,
}

#[derive(Args)]
struct FixArgs {
    /// The folder with dbt_project.yml. Build it first with "gremlin run"
    #[arg(default_value = ".")]
    project: PathBuf,
    /// Only this model, seed, source or check. Without this, it's about the first thing that's wrong
    #[arg(long, value_name = "NAME")]
    select: Option<String>,
    /// Only print a task for your coding agent
    #[arg(long, conflicts_with_all = ["use", "undo"])]
    task: bool,
    /// Put this idea of the gremlin in the file that it's for: row, value, skip or once
    #[arg(long, value_name = "IDEA")]
    r#use: Option<String>,
    /// What belongs in a new row, for what the gremlin can't know. For a cell that stays empty, leave out the value
    #[arg(long, value_name = "COLUMN=VALUE", requires = "use")]
    set: Vec<String>,
    /// Take out the last lines that the gremlin put in a file. With --select, the last ones about that model, seed or source, or in that
    /// file
    #[arg(long, conflicts_with = "use")]
    undo: bool,
}

#[derive(Args)]
struct RunArgs {
    /// The folder with dbt_project.yml or gremlin.yml
    #[arg(default_value = ".")]
    project: PathBuf,
    /// Only this model, seed, source, table or step, plus whatever it still needs
    #[arg(long, value_name = "NAME")]
    select: Option<String>,
    /// Also rebuild everything that depends on the selected one
    #[arg(long, requires = "select")]
    downstream: bool,
    /// Rebuild incremental models and seeds from scratch. With gremlin.yml and without --select: start with an empty database
    #[arg(long)]
    full_refresh: bool,
    /// Also bring in new raw data: the steps that do that in gremlin.yml, or the sources of a dbt project on Postgres
    #[arg(long, conflicts_with = "select")]
    load: bool,
}

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Action::Open { project, window } => open(project, window),
        Action::Example { folder, window } => example(folder, window),
        Action::Run(args) => run(args),
        Action::Try { project, full_refresh } => attempt(project, full_refresh),
        Action::Fix(args) => fix(args),
        Action::Attack { project, select, minutes } => attack(project, select, minutes),
        Action::Deploy(args) => deploy(args),
        Action::Undo(args) => undo(args),
        Action::Refresh(args) => refresh(args),
        Action::Releases(args) => releases(args),
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) if error.is::<Stopped>() => {
            eprintln!("\nStopped. Production stays the way it is.");
            ExitCode::from(130)
        }
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::from(2)
        }
    }
}

fn example(folder: PathBuf, window: Window) -> Result<bool> {
    let fresh = example::unpack(&folder)?;
    let folder = folder.canonicalize()?;
    if fresh {
        println!(
            "The example is in {}. Something is wrong with its data, so you have something to fix. README.md says more.\n",
            folder.display()
        );
    } else {
        println!("The example was already in {}, so this is how you left it.\n", folder.display());
    }
    open(folder, window)
}

fn open(project: PathBuf, Window { port, no_browser }: Window) -> Result<bool> {
    let (workshop, pad, rig, ideas): (Arc<dyn Factory>, _, _, _) = if pipeline::exists(&project) {
        let runner = Arc::new(Runner::open(&project)?);
        let pad = Arc::new(Pad::beside_own(&runner));
        (runner, pad, None, None)
    } else {
        let engine = Arc::new(Engine::open(&project)?);
        let (pad, rig) = (Arc::new(Pad::beside(&engine)), Arc::new(Rig::beside(&engine)));
        let ideas = Arc::new(Ideas::beside(&engine, &rig));
        (engine, pad, Some(rig), Some(ideas))
    };
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(async {
        let home = |port| SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let listener = match tokio::net::TcpListener::bind(home(port)).await {
            Ok(listener) => listener,
            // Someone else has the port. Any free one will do.
            Err(_) => tokio::net::TcpListener::bind(home(0)).await.context("Can't open a local port")?,
        };
        let ticket = server::new_key()?;
        let app = Arc::new(App {
            workshop: workshop.clone(),
            pad: pad.clone(),
            rig,
            ideas,
            key: server::new_key()?,
            ticket: Mutex::new((!no_browser).then(|| ticket.clone())),
            address: listener.local_addr()?,
        });
        // What follows the # stays in the browser and is never sent along.
        let link = format!("http://{}/#key={}", app.address, app.key);
        println!("{} is open at\n\n  {link}\n\nPress Ctrl+C to close it.", workshop.project().name);
        let door = workshop.root.join(".gremlin/open.html");
        if !no_browser && !open_door(&door, &format!("http://{}/#ticket={ticket}", app.address)).is_ok_and(|()| browse(&door)) {
            println!("No browser opened by itself, so open the link yourself.");
        }
        server::watch(app.clone());
        tokio::select! {
            result = axum::serve(listener, server::router(app.clone())) => result?,
            _ = asked_to_stop() => {}
        }
        if !no_browser {
            let _ = fs::remove_file(door);
        }
        // The workshop shares its shifts with the launch pad, so this stops both.
        tokio::task::spawn_blocking(move || pad.close()).await?;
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

/// Whether Gremlin was told to go on when the terminal closes, for example with nohup. Listening for that would undo it.
#[cfg(unix)]
fn outlives_terminal() -> bool {
    static OUTLIVES: LazyLock<bool> = LazyLock::new(|| {
        let mut now = std::mem::MaybeUninit::<libc::sigaction>::uninit();
        // SAFETY: Without a new action it only writes down what happens now, and it returns 0 when it did.
        unsafe { libc::sigaction(libc::SIGHUP, std::ptr::null(), now.as_mut_ptr()) == 0 && now.assume_init().sa_sigaction == libc::SIG_IGN }
    });
    *OUTLIVES
}

/// Waits until someone presses Ctrl+C, closes the terminal or ends the program. A step has to stop with it.
async fn asked_to_stop() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let closed = async {
            // In this order, because listening already changes what it looks at.
            if !outlives_terminal()
                && let Ok(mut gone) = signal(SignalKind::hangup())
            {
                gone.recv().await;
                return;
            }
            std::future::pending().await
        };
        if let Ok(mut end) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = end.recv() => {}
                _ = closed => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

/// The machine with this name. A step can have several, and then any of them stands for it. Except for dbt, because that can also
/// make just one.
fn find(project: &Project, name: &str) -> Result<String> {
    let named = project.nodes.iter().find(|n| n.name == name || n.id == name);
    // A model can have the same name, and then this is how to say that it's about the step.
    let step = name.strip_prefix("step.").unwrap_or(name);
    let whole = || (project.dbt.as_deref() == Some(step)).then(|| format!("step.{step}"));
    let made = || project.nodes.iter().find(|n| n.makers.iter().any(|maker| maker.step == name)).map(|node| node.id.clone());
    let found = named.map(|node| node.id.clone()).or_else(whole).or_else(made);
    found.with_context(|| format!("There is no '{name}' in {}", project.name))
}

fn run(args: RunArgs) -> Result<bool> {
    if pipeline::exists(&args.project) {
        return run_steps(args);
    }
    let engine = Engine::open(&args.project)?;
    let project = engine.project();
    let node = args.select.as_deref().map(|name| find(&project, name)).transpose()?;
    for notice in &project.notices {
        eprintln!("Note: {notice}");
    }
    let request = RunRequest { node, downstream: args.downstream, full_refresh: args.full_refresh, load: args.load, tried: None };
    let plan = engine.plan(&request)?;
    let planned = plan.ids();
    let run = followed(&engine, || engine.execute(plan))?;
    Ok(summary(&engine, &run, |node| planned.contains(&node.id), |_, _| false))
}

/// Runs a pipeline of someone's own code, or dbt on Postgres.
fn run_steps(args: RunArgs) -> Result<bool> {
    let runner = Arc::new(Runner::open(&args.project)?);
    let node = args.select.as_deref().map(|name| find(&runner.project(), name)).transpose()?;
    let request = RunRequest { node, downstream: args.downstream, full_refresh: args.full_refresh, load: args.load, tried: None };
    let plan = runner.plan(&request)?;
    let (scope, whole) = (plan.scope(), args.select.is_none());
    stop_when_asked(runner.clone())?;
    let run = followed(&runner, || runner.execute(plan))?;
    for notice in &runner.project().notices {
        eprintln!("Note: {notice}");
    }
    if run.stopped {
        return Err(Stopped.into());
    }
    let mine = |node: &Node| node.error.is_some() || scope.has(node);
    // What nothing made this time is still part of it, and so is what's wrong with that.
    let (project, states) = (runner.project(), runner.states());
    let bad = |node: &Node| {
        let checks = states.get(&node.id).into_iter().flat_map(|state| state.checks.values());
        checks.into_iter().any(|check| matches!(check.status, CheckStatus::Failed | CheckStatus::Error))
    };
    let rest: HashSet<&str> = project.nodes.iter().filter(|node| whole && !mine(node) && bad(node)).map(|node| node.id.as_str()).collect();
    Ok(summary(&runner, &run, |node| mine(node) || rest.contains(node.id.as_str()), |node, check| scope.leaves(node, check)))
}

/// Whoever asks twice doesn't want to wait for it.
fn stop_when_asked(factory: Arc<dyn Factory>) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    thread::spawn(move || {
        runtime.block_on(async {
            asked_to_stop().await;
            tokio::task::spawn_blocking(move || factory.close());
            asked_to_stop().await;
            std::process::exit(130);
        });
    });
    Ok(())
}

/// Does the work and prints every machine as soon as it's done.
fn followed(floor: &Floor, work: impl FnOnce() -> Result<RunState>) -> Result<RunState> {
    let mut events = floor.subscribe();

    thread::scope(|scope| {
        scope.spawn(|| {
            let mut lines = Lines::default();
            while let Some(event) = next(&mut events) {
                lines.show(&event);
                if event["type"] == "snapshot" && event["run"]["running"] == false {
                    return;
                }
            }
        });
        work()
    })
}

/// Prints what the checks found. Returns false when something isn't right. `left` says which ones are for a later run.
fn summary(floor: &Floor, run: &RunState, planned: impl Fn(&Node) -> bool, left: impl Fn(&Node, &Check) -> bool) -> bool {
    let (project, states, mut good) = (floor.project(), floor.states(), true);
    let (mut passed, mut failed, mut warned, mut broken, mut open, mut later) = (0, 0, 0, 0, 0, 0);
    for node in project.nodes.iter().filter(|n| planned(n)) {
        let state = &states[&node.id];
        good &= !matches!(state.status, Status::Error | Status::Skipped);
        for check in &node.checks {
            let result = &state.checks[&check.id];
            let column = check.column.as_ref().map(|c| format!(" on {c}")).unwrap_or_default();
            match result.status {
                CheckStatus::Passed => passed += 1,
                CheckStatus::Failed => {
                    *(if check.blocking { &mut failed } else { &mut warned }) += 1;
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
                CheckStatus::Waiting if state.status == Status::Built && left(node, check) => later += 1,
                CheckStatus::Waiting if state.status == Status::Built && !run.stopped => {
                    open += 1;
                    good = false;
                    println!("✗ {}: {}{column} was not checked, because it needs something that isn't built", node.name, check.name);
                }
                CheckStatus::Waiting | CheckStatus::Running => {}
            }
        }
    }
    let warned = match warned {
        0 => String::new(),
        1 => ", 1 only warns".into(),
        n => format!(", {n} only warn"),
    };
    let broken = if broken > 0 { format!(", {broken} couldn't run") } else { String::new() };
    let open = if open > 0 { format!(", {open} not checked") } else { String::new() };
    let later = match (later, &project.dbt) {
        (0, _) | (_, None) => String::new(),
        (1, Some(step)) => format!(", 1 waits for the step {step}"),
        (n, Some(step)) => format!(", {n} wait for the step {step}"),
    };
    println!("\nFinished in {:.1} s. {passed} checks passed, {failed} failed{warned}{broken}{open}{later}.", run.ms as f64 / 1000.0);
    good && !run.stopped
}

/// The next thing that happens. A slow terminal can miss some of it, but never the end.
fn next(events: &mut Receiver<Arc<str>>) -> Option<Json> {
    loop {
        match events.blocking_recv() {
            Ok(event) => return serde_json::from_str(&event).ok(),
            Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => return None,
        }
    }
}

/// Prints a line for every machine that's done.
#[derive(Default)]
struct Lines {
    names: BTreeMap<String, String>,
    /// The step where dbt does its work, and what it makes there. It only checks the raw tables.
    dbt: Option<String>,
    models: HashSet<String>,
    width: usize,
    shown: HashSet<String>,
    /// The step that's running, in a pipeline of someone's own code.
    step: Option<String>,
    /// What went wrong in it. That goes for every table that it makes.
    said: String,
}

impl Lines {
    fn show(&mut self, event: &Json) {
        // New tables can turn up with every step.
        if let Some(nodes) = event["project"]["nodes"].as_array() {
            self.names = nodes.iter().filter_map(|n| Some((n["id"].as_str()?.into(), n["name"].as_str()?.into()))).collect();
            self.dbt = event["project"]["dbt"].as_str().map(String::from);
            let by_dbt =
                |n: &&Json| n["makers"].as_array().is_some_and(|all| all.iter().any(|maker| maker["step"].as_str() == self.dbt.as_deref()));
            self.models = nodes.iter().filter(by_dbt).filter_map(|n| Some(n["id"].as_str()?.into())).collect();
            self.width = self.width.max(self.names.values().map(|name| name.chars().count()).max().unwrap_or(0));
        }
        if let Some(step) = event["run"]["now"].as_str().filter(|step| self.step.as_deref() != Some(step)) {
            println!("{step}");
            self.step = Some(step.into());
            self.shown.clear();
        }
        let (id, state) = (event["id"].as_str().unwrap_or_default(), &event["state"]);
        let (mark, line) = match state["status"].as_str() {
            Some("built") => {
                let rows = state["rows"].as_u64().map(|r| format!("{} rows", group(r))).unwrap_or_default();
                // What was there already took no time.
                let time = state["ms"].as_u64().map(|ms| format!("  {ms:>6} ms")).unwrap_or_default();
                ("✓", format!("{rows:>16}{time}"))
            }
            Some("skipped") => ("-", state["message"].as_str().unwrap_or_default().into()),
            Some("error") => ("✗", state["message"].as_str().unwrap_or_default().to_string()),
            _ => return,
        };
        // Why something failed in dbt only comes when it's done, and what it only checks was there already.
        let early = matches!(state["status"].as_str(), Some("error" | "skipped")) && state["message"].is_null();
        let only_checks = !self.models.contains(id) && state["status"] != "skipped";
        if self.step.is_some() && self.step == self.dbt && (early || only_checks) {
            return;
        }
        if self.shown.insert(id.into()) {
            let (edge, name) = (if self.step.is_some() { "  " } else { "" }, self.names.get(id).map_or(id, String::as_str));
            if self.step.is_some() && line.contains('\n') && line == self.said {
                println!("{edge}{mark} {name:<0$}  the same error", self.width);
            } else if line.contains('\n') {
                self.said.clone_from(&line);
                println!("{edge}{mark} {name}\n{}", line.lines().map(|line| format!("{edge}    {line}")).collect::<Vec<_>>().join("\n"));
            } else {
                println!("{edge}{mark} {name:<0$}  {line}", self.width);
            }
        }
    }
}

/// Tries the files as they are now. Returns false when that doesn't end well.
fn attempt(folder: PathBuf, full_refresh: bool) -> Result<bool> {
    if pipeline::exists(&folder) {
        bail!("{}", rig::NOT_YET);
    }
    let wish = rig::Wish { full_refresh };
    let engine = match desk::reach(&folder, &Ask::Try(wish.clone()), || println!("The world is open, so that's where this happens…"))? {
        Reached::Open(engine) => Arc::new(*engine),
        Reached::Told(answer) => {
            let Answer::Try(state) = said(answer)? else { bail!("That's no answer to this") };
            tell_edits(&state.edits);
            tried(&state);
            return ends_well(&state);
        }
    };
    stop_when_asked(engine.clone())?;
    attempt_in(&engine, &wish)
}

/// The same for whoever has the project open already.
fn attempt_in(engine: &Arc<Engine>, wish: &rig::Wish) -> Result<bool> {
    let rig = Rig::beside(engine);
    let mut events = rig.subscribe();
    let state = thread::scope(|scope| {
        scope.spawn(|| {
            let (mut lines, mut stage) = (Lines::default(), String::new());
            while let Some(event) = next(&mut events) {
                lines.show(&event);
                if event["type"] == "rig" {
                    let rig = &event["rig"];
                    let now = rig["stage"].as_str().unwrap_or_default();
                    match now {
                        "building" if !rig["id"].is_null() && rig["edits"].as_array().is_some_and(|edits| !edits.is_empty()) => {
                            tell_edits(&serde_json::from_value::<Vec<rig::Edit>>(rig["edits"].clone()).unwrap_or_default());
                            println!("Building what that touches, next to the workshop…");
                        }
                        "comparing" if stage != now => println!("Comparing it with the last run…"),
                        "done" | "empty" => return,
                        _ => {}
                    }
                    stage = now.into();
                }
            }
        });
        let _ending = Ending(|| if thread::panicking() { rig.discard() } else { rig.announce() });
        rig.work(rig.start()?, wish)
    })?;
    tried(&state);
    ends_well(&state)
}

/// Shows where a problem starts and what the gremlin would do about it, or writes that as a task for a coding agent.
fn fix(args: FixArgs) -> Result<bool> {
    let FixArgs { project: folder, select, task, r#use: wanted, set, undo } = args;
    if pipeline::exists(&folder) {
        bail!("{}", trail::NOT_YET);
    }
    if undo {
        return take_out(&folder, select.as_deref());
    }
    let find = |name: String| {
        // The one for a check comes from an attack, and not from here.
        let mut kinds = idea::Kind::ALL.into_iter().filter(|kind| *kind != idea::Kind::Check);
        let names = kinds.clone().map(idea::Kind::name).collect::<Vec<_>>().join(", ");
        kinds.find(|kind| kind.name() == name).with_context(|| format!("There's no idea called '{name}'. It can be one of these: {names}"))
    };
    let wanted = wanted.map(find).transpose()?;
    let beside = |engine: Box<Engine>| {
        let engine = Arc::new(*engine);
        let rig = Arc::new(Rig::beside(&engine));
        let ideas = Ideas::beside(&engine, &rig);
        (engine, rig, ideas)
    };
    let (mine, trail) = match desk::reach(&folder, &Ask::Trail(select.clone()), || ())? {
        Reached::Open(engine) => {
            let mine = beside(engine);
            let trail = mine.2.follow(select.as_deref())?.map(Box::new);
            (Some(mine), trail)
        }
        Reached::Told(answer) => {
            let Answer::Trail(trail) = said(answer)? else { bail!("That's no answer to this") };
            (None, trail)
        }
    };
    let Some(trail) = trail else {
        // A script that only wants the task gets nothing then.
        eprintln!("Nothing is wrong{}, as far as the last run knows.", select.map(|name| format!(" with {name}")).unwrap_or_default());
        return Ok(true);
    };
    if task {
        print!("{}", trail.task(None));
        return Ok(true);
    }
    if wanted.is_none() {
        followed_back(&trail);
        println!("\nLooking for what I could do about it myself…");
    }
    // About the same problem, also when something else goes wrong in the meantime.
    let about = Some(trail.check.clone().unwrap_or_else(|| trail.node.clone()));
    let ask = Ask::Ideas(about.clone(), wanted);
    let reached = match mine {
        Some(mine) => Ok(mine),
        // Whoever has it open can also have closed it since then.
        None => match desk::reach(&folder, &ask, || ())? {
            Reached::Open(engine) => Ok(beside(engine)),
            Reached::Told(answer) => Err(answer),
        },
    };
    let (engine, state) = match reached {
        Ok((engine, rig, ideas)) => {
            stop_when_asked(engine.clone())?;
            let state = ideas.think(rig.start()?, &About::Trail(about), wanted)?;
            (Some(engine), state)
        }
        Err(answer) => {
            let Answer::Ideas(state) = said(answer)? else { bail!("That's no answer to this") };
            (None, *state)
        }
    };
    // Without this, the next command would be about the first thing that's wrong.
    let fix = format!("{}{}", command("fix", &folder), select.map(|name| format!(" --select {}", shell_word(&name))).unwrap_or_default());
    let out = format!("{} --undo", command("fix", &folder));
    let Some(wanted) = wanted else {
        thought_of(&state, &fix, &out);
        let attempt = command("try", &folder);
        println!("\n\"{fix} --task\" writes this as a task for your coding agent. \"{attempt}\" shows what a change does.");
        return Ok(true);
    };
    let Some(idea) = state.ideas.iter().find(|idea| idea.kind == wanted) else {
        let notes: String = state.notes.iter().map(|note| format!("\n{note}")).collect();
        bail!("I have no idea like that for this. \"{fix}\" shows the ones that I have.{notes}");
    };
    let kept = idea.keep(&folder.canonicalize()?, &filled_in(idea, &set)?)?;
    println!("{} has this now:", kept.patch.file);
    kept.patch.text.trim_matches(['\r', '\n']).lines().for_each(|line| println!("  {}", code(line)));
    println!("\"{out}\" takes that out again.");
    let full_refresh = idea.result.as_ref().is_some_and(|result| result.full_refresh);
    match &engine {
        Some(engine) => attempt_in(engine, &rig::Wish { full_refresh }),
        None => attempt(folder, full_refresh),
    }
}

/// How to start another command for the same project. From another folder, it could be about another project.
fn command(what: &str, folder: &Path) -> String {
    let place = if folder == Path::new(".") { String::new() } else { format!(" {}", shell_word(&folder.to_string_lossy())) };
    format!("gremlin {what}{place}")
}

/// Takes the last lines of the gremlin out of the file that they're in, or the last ones that are about this machine or in this file.
fn take_out(folder: &Path, select: Option<&str>) -> Result<bool> {
    let root = folder.canonicalize().with_context(|| format!("There is no folder {}", folder.display()))?;
    Project::expect(&root)?;
    let all = keep::kept(&root);
    let is_it =
        |kept: &&keep::Kept| select.is_none_or(|name| [&kept.name, &kept.node, &kept.patch.file].iter().any(|other| *other == name));
    let Some(last) = all.iter().rfind(is_it) else {
        bail!("There's nothing of mine in any file{}.", select.map(|name| format!(" that's about {name}")).unwrap_or_default());
    };
    // Taking out something else instead would be a surprise.
    if !last.stands {
        let before = all.iter().filter(is_it).rfind(|kept| kept.stands).map(|kept| &kept.patch.file);
        let other = |file: &String| {
            let out = format!("{} --undo --select {}", command("fix", folder), shell_word(file));
            format!(" \"{out}\" takes out what I put in {file} before that.")
        };
        bail!("Someone edited {} since then, so take those lines out yourself.{}", last.patch.file, before.map(other).unwrap_or_default());
    }
    let gone = keep::take_out(&root, &last.id)?;
    println!("{} is what it was before \"{}\".", gone.patch.file, gone.what);
    Ok(true)
}

/// What goes in the blanks of an idea: what's in the command, or else what someone types now.
fn filled_in(idea: &Idea, set: &[String]) -> Result<Vec<String>> {
    let names = idea.names();
    let mut typed: Vec<Option<String>> = vec![None; names.len()];
    for part in set {
        let (name, _) = part.split_once('=').with_context(|| format!("--set {part} has to be a column, an = and a value"))?;
        // The value of a new row is in its name, and that can have an = in it as well.
        let splits = || part.match_indices('=').map(|(at, _)| (part[..at].trim(), &part[at + 1..]));
        let all = |is_it: fn(&str, &str) -> bool| -> Vec<(usize, &str)> {
            let blanks = names.iter().enumerate();
            blanks.flat_map(|(i, other)| splits().filter(move |(name, _)| is_it(other, name)).map(move |(_, value)| (i, value))).collect()
        };
        // Two of those can be the same apart from their capitals. Then it has to be exactly one of them.
        let same = all(|other, name| other == name);
        let same = if same.is_empty() { all(|other, name| other.eq_ignore_ascii_case(name)) } else { same };
        let [(blank, value)] = same[..] else {
            if !same.is_empty() {
                let which: Vec<&str> = same.iter().map(|(i, _)| names[*i].as_str()).collect();
                bail!("--set {part} can be about more than one of these: {}.", which.join(", "));
            }
            let there = if names.is_empty() { "there's nothing to fill in".into() } else { format!("it can be {}", names.join(", ")) };
            bail!("--set {} doesn't belong to this: {there}.", name.trim());
        };
        typed[blank] = Some(value.into());
    }
    if typed.iter().any(Option::is_none) && !std::io::stdin().is_terminal() {
        let missing = names.iter().zip(&typed).filter(|(_, typed)| typed.is_none());
        let missing: Vec<String> = missing.map(|(name, _)| format!("--set {}=…", shell_word(name))).collect();
        bail!("I can't know this, so say what belongs there. Leave out the value for what stays empty:\n  {}", missing.join(" "));
    }
    let ask = |((name, blank), typed): ((&String, &idea::Blank), Option<String>)| {
        if let Some(typed) = typed {
            return Ok(typed);
        }
        let like = if blank.like.is_empty() { String::new() } else { format!(", such as {}", trail::tame(&blank.like)) };
        let about = if blank.about.is_empty() { String::new() } else { format!(": {}", trail::tame(blank.about.trim())) };
        print!("{name}{about} ({}{like}): ", blank.kind);
        std::io::stdout().flush()?;
        let mut answer = String::new();
        ensure!(std::io::stdin().lock().read_line(&mut answer)? > 0, "Nothing was changed.");
        Ok(answer.trim().to_string())
    };
    names.iter().zip(&idea.blanks).zip(typed).map(ask).collect()
}

/// Prints what the gremlin would do about a problem, and what comes of that. `fix` is the command that's about the same problem, and `out`
/// takes something out of a file again.
fn thought_of(state: &idea::State, fix: &str, out: &str) {
    println!(
        "{}",
        match (state.ideas.len(), state.notes.is_empty()) {
            (0, true) => "This takes more than a few lines, so it's up to you or your coding agent.",
            (0, false) => "I don't have a good idea.",
            (1, _) => "I have an idea. I tried it in a copy:",
            _ => "I have a few ideas. I tried each of them in a copy:",
        }
    );
    for idea in &state.ideas {
        println!("\n{:<6} {}", idea.kind.name(), idea.what);
        println!("       in {}{}", idea.patch.file, if idea.patch.was.is_none() { ", which is new" } else { "" });
        let width = idea.lines.iter().map(|line| line.number.to_string().len()).max().unwrap_or(0);
        let mut row = 0;
        for line in &idea.lines {
            let mark = match line.mark {
                Mark::Same => " ",
                Mark::New => "+",
                Mark::Old => "-",
            };
            let text = match &idea.form {
                // With the names of what's still missing.
                Some(form) if line.mark == Mark::New => {
                    let blanks = idea.blanks.iter().filter(|blank| blank.row == row);
                    let names: Vec<String> = blanks.map(|blank| format!("‹{}›", blank.column)).collect();
                    let mut names = names.into_iter();
                    let cells = form.cells[row].iter().map(|cell| match cell {
                        Some(cell) => form.row.cell(cell),
                        None => names.next().unwrap_or_default(),
                    });
                    row += 1;
                    cells.collect::<Vec<_>>().join(&form.row.delimiter)
                }
                _ => line.text.clone(),
            };
            println!("       {:>width$} {mark} {}", line.number, code(&text));
        }
        idea.said.iter().for_each(|line| println!("       {line}"));
        let Some(result) = &idea.result else { continue };
        if result.outdated {
            println!("       Some files changed since I tried this, so it can be different by now.");
        }
        result.said.iter().for_each(|line| println!("       {line}"));
        let items: Vec<_> = result.items.iter().map(|item| line_of(result, item)).collect();
        table(&items).iter().for_each(|line| println!("         {line}"));
        outlets(result).iter().for_each(|line| println!("         {line}"));
        if let Some(later) = &idea.later {
            println!("       With a full refresh, this is different as well:");
            let turns = |state: &rig::State| {
                let lights: Vec<_> = state.lights.iter().map(|light| light.turn).collect();
                (state.verdict, lights, state.faults.iter().map(|fault| fault.node.clone()).collect::<Vec<_>>())
            };
            if turns(later) != turns(result) {
                later.said.iter().for_each(|line| println!("       {line}"));
            }
            let says = |state: &rig::State, item: &rig::Item| {
                let (cargo, news, what) = line_of(state, item);
                (cargo.node.clone(), news, what)
            };
            let is_same = |item: &rig::Item| result.items.iter().any(|other| says(result, other) == says(later, item));
            let stays = |item: &&rig::Item| !later.items.iter().any(|other| other.cargo.node == item.cargo.node);
            let mut items: Vec<_> = later.items.iter().filter(|item| !is_same(item)).map(|item| line_of(later, item)).collect();
            items.extend(result.items.iter().filter(stays).map(|item| (&item.cargo, "", "stays the way it is".into())));
            table(&items).iter().for_each(|line| println!("         {line}"));
        }
    }
    if !state.notes.is_empty() {
        println!();
    }
    state.notes.iter().for_each(|note| println!("! {note}"));
    if let Some(first) = state.ideas.first() {
        println!("\n\"{fix} --use {}\" puts that one in the file. \"{out}\" takes it out again.", first.kind.name());
    }
}

/// A line of a file, for in a terminal.
fn code(line: &str) -> String {
    trail::tame(&line.replace('\t', "    "))
}

/// What the Gremlin that has the project open said.
fn said(answer: Answer) -> Result<Answer> {
    match answer {
        Answer::No(why) => bail!("{why}"),
        answer => Ok(answer),
    }
}

fn followed_back(trail: &Trail) {
    println!("{}{}\n", trail.what, if trail.warns { ", which only warns" } else { "" });
    if trail.edited {
        println!("  Some files changed since the last run. This is about how they were then.");
    }
    trail.said.iter().for_each(|line| println!("  {line}"));
    let place = |stop: &Stop| stop.column.as_ref().map_or(stop.name.clone(), |column| format!("{}.{column}", stop.name));
    if trail.stops.len() > 1 {
        println!("\nThe way back");
        let width = trail.stops.iter().map(|stop| place(stop).chars().count()).max().unwrap_or(0);
        for stop in &trail.stops {
            let least = if stop.at_least { "at least " } else { "" };
            let rows = stop.rows.zip(stop.total).map(|(rows, total)| format!("{least}{} of {} rows", group(rows), group(total)));
            println!("{}", format!("  {:<width$}  {}", place(stop), rows.unwrap_or_default()).trim_end());
        }
    }
    if let Some(rows) = trail.rows.as_ref().filter(|rows| !rows.rows.is_empty()) {
        println!("\nRows in {}", trail.place);
        let column = trail.stops.iter().rfind(|stop| stop.name == trail.place).and_then(|stop| stop.column.as_deref());
        grid(rows, column).iter().for_each(|line| println!("  {line}"));
    }
    println!("\nFiles: {}", trail.files.join(", "));
    if !trail.holds.is_empty() {
        println!("Waiting for this: {}", some(&trail.holds, 12));
    }
    for other in trail.others.iter().take(8) {
        println!("Also wrong: {} (--select {})", other.what, shell_word(&other.id));
    }
    if trail.others.len() > 8 {
        println!("… and {} more.", trail.others.len() - 8);
    }
}

/// Some rows in columns, as many as there's room for. The column that it's about is always there.
fn grid(rows: &Rows, about: Option<&str>) -> Vec<String> {
    const CELL: usize = 24;
    const ROOM: usize = 100;
    let short = |text: &str| {
        let start: String = text.chars().take(CELL + 1).collect();
        trail::tame(&if start.chars().count() > CELL { start.chars().take(CELL - 1).collect::<String>() + "…" } else { start })
    };
    let columns: Vec<Vec<String>> = (0..rows.columns.len())
        .map(|i| {
            iter::once(short(&rows.columns[i].name))
                .chain(rows.rows.iter().map(|row| row[i].as_deref().map_or("-".into(), short)))
                .collect()
        })
        .collect();
    let width = |i: usize| columns[i].iter().map(|cell| cell.chars().count()).max().unwrap_or(0);
    let is_it = |i: &usize| about.is_some_and(|about| about.split(", ").any(|name| name == rows.columns[*i].name));
    let mut left = ROOM.saturating_sub((0..columns.len()).filter(is_it).map(|i| width(i) + 2).sum());
    let fits: Vec<usize> = (0..columns.len())
        .filter(|i| {
            let fits = is_it(i) || width(*i) + 2 <= left;
            left = if is_it(i) { left } else { left.saturating_sub(width(*i) + 2) };
            fits
        })
        .collect();
    let line =
        |n: usize| fits.iter().map(|i| format!("{:<1$}", columns[*i][n], width(*i))).collect::<Vec<_>>().join("  ").trim_end().to_string();
    let more = if fits.len() < columns.len() { "  …" } else { "" };
    (0..=rows.rows.len()).map(|n| line(n) + if n == 0 { more } else { "" }).collect()
}

fn tell_edits(edits: &[rig::Edit]) {
    let edited = |edit: &rig::Edit| {
        let how = match edit.change {
            Change::New => " (new)",
            Change::Gone => " (gone)",
            _ => "",
        };
        format!("{}{how}", edit.path)
    };
    println!("Changed since the last run: {}", some(&edits.iter().map(edited).collect::<Vec<_>>(), 12));
}

/// Prints what a change does.
fn tried(state: &rig::State) {
    let rows = |n: u64| if n == 1 { "1 bad row".into() } else { format!("{} bad rows", group(n)) };
    let mut lines: Vec<(&str, &str, String)> = Vec::new();
    for fault in &state.faults {
        let how = match () {
            () if fault.elsewhere => " now, also without your change",
            () if fault.new || fault.waited => "",
            () => " either",
        };
        lines.push(("✗", &fault.name, format!("can't be built{how}.{}", indented(&fault.message))));
    }
    for light in &state.lights {
        let found = |state: &Option<CheckState>| state.as_ref().and_then(|state| state.failures).map(rows);
        let now = light.now.as_ref();
        let is = |status: CheckStatus| now.is_some_and(|now| now.status == status);
        let trouble = now.filter(|_| is(CheckStatus::Error)).map(|now| indented(now.message.as_deref().unwrap_or_default()));
        let finds = match (trouble, found(&light.now)) {
            (Some(why), _) => format!("can't run.{why}"),
            _ if is(CheckStatus::Passed) => "finds nothing".into(),
            (None, Some(rows)) => format!("finds {rows}"),
            (None, None) => "can't look".into(),
        };
        let warns = if now.is_some_and(|now| now.status == CheckStatus::Failed && !now.stops) { ", but only warns" } else { "" };
        let what = match light.turn {
            Turn::Fixed => format!("found {}, and now it's fine", found(&light.was).unwrap_or("something wrong".into())),
            Turn::Back => "couldn't look, and now it's fine".into(),
            Turn::New if is(CheckStatus::Passed) => "is new, and it's fine".into(),
            Turn::New => format!("is new, and {finds}{warns}"),
            Turn::Broken => format!("was fine, and now it {finds}{warns}"),
            Turn::Still if light.elsewhere => format!("{finds} now{warns}, also without your change"),
            Turn::Still if light.waited() => format!("couldn't look before, and now it {finds}{warns}"),
            Turn::Still => format!("still {finds}{warns}"),
            Turn::Gone => match light.missed {
                Some(missed) if missed > 0 => format!("is gone. It would still find {}", rows(missed)),
                _ => "is gone".into(),
            },
            Turn::Weaker => match light.missed {
                Some(missed) if light.overlooks() => format!("{finds}{warns}. Before your change, it would find {}", rows(missed)),
                _ if is(CheckStatus::Error) => finds,
                _ if is(CheckStatus::Failed) => format!("{finds}, but only warns now"),
                _ => "would only warn now".into(),
            },
            Turn::Changed if is(CheckStatus::Passed) => "isn't the same check any more, and it's fine".into(),
            Turn::Changed => format!("isn't the same check any more, and {finds}"),
        };
        let doubt = if light.unsure { ". But I can't tell whether it finds as much as before" } else { "" };
        let mark = match light.turn {
            Turn::Fixed | Turn::Back => "✓",
            _ if light.fails() || matches!(light.turn, Turn::Gone | Turn::Weaker) => "✗",
            _ if is(CheckStatus::Passed) => "✓",
            _ => "!",
        };
        lines.push((mark, &light.name, what + doubt));
    }
    if !lines.is_empty() {
        println!("\nChecks");
        let width = lines.iter().map(|(_, name, _)| name.chars().count()).max().unwrap_or(0);
        lines.iter().for_each(|(mark, name, what)| println!("{mark} {name:<width$}  {what}"));
    }
    if !state.items.is_empty() {
        println!("\nTables");
        let items: Vec<_> = state.items.iter().map(|item| line_of(state, item)).collect();
        table(&items).iter().for_each(|line| println!("{line}"));
        if state.same > 0 {
            println!("  {} more stay the same.", state.same);
        }
    }
    let outlets = outlets(state);
    if !outlets.is_empty() {
        println!("\nOutside the project");
        outlets.iter().for_each(|line| println!("  {line}"));
    }
    println!();
    for note in &state.notes {
        println!("! {note}");
    }
    let Tally { passed, failed, warned, open } = state.tally;
    let warned = if warned > 0 { format!(", {warned} only warn{}", if warned == 1 { "s" } else { "" }) } else { String::new() };
    let open = if open > 0 { format!(", {open} couldn't look") } else { String::new() };
    let check = if passed == 1 { "check passes" } else { "checks pass" };
    println!("{passed} {check}, {failed} fail{warned}{open}.");
    state.said.iter().for_each(|line| println!("{line}"));
    if state.good() && !state.outdated {
        println!("This was only a try. \"gremlin run\" makes it real.");
    }
}

/// What a try does to a table, for in a list of them.
fn line_of<'a>(state: &'a rig::State, item: &'a rig::Item) -> (&'a Cargo, &'static str, String) {
    let what = match &item.stuck {
        // Why it can't be built is above. The others wait for something.
        Some(_) if state.faults.iter().any(|fault| fault.node == item.cargo.node) => "can't be built any more".into(),
        Some(why) => format!("isn't built any more.{}", indented(why)),
        None => what_changes(&item.cargo),
    };
    (&item.cargo, if item.back { "built again" } else { news(item.cargo.change) }, what)
}

/// What a try does to whatever uses the data outside the project.
fn outlets(state: &rig::State) -> Vec<String> {
    let line = |outlet: &rig::Outlet| {
        let what = match outlet.news {
            News::Other => "gets other data",
            News::Back => "gets new data again",
            News::Stuck => "doesn't get any new data",
        };
        format!("{} {what}", outlet.name)
    };
    state.outlets.iter().map(line).collect()
}

/// Whether the next run ends well with the files that are there now.
fn ends_well(state: &rig::State) -> Result<bool> {
    if state.outdated {
        bail!("Some files changed while I was trying this, so that's not what the next run does. Try it again.");
    }
    Ok(state.good())
}

/// A message that follows a sentence. With more than one line, it goes under that.
fn indented(text: &str) -> String {
    if text.contains('\n') { format!("\n    {}", text.lines().collect::<Vec<_>>().join("\n    ")) } else { format!(" {text}") }
}

/// Whether anything is made from this, apart from other raw data. A view makes nothing, but people can look at one that nothing
/// else is made from.
fn is_used(project: &Project, node: &Node) -> bool {
    let users = |node: &Node| -> Vec<&Node> {
        project.nodes.iter().filter(|user| user.parents.contains(&node.id) && !user.counts.contains(&node.id)).collect()
    };
    let mut all = users(node).into_iter().filter(|user| !user.breakable);
    all.any(|user| user.kind != Kind::View || users(user).is_empty() || is_used(project, user))
}

/// On Postgres, nobody can see what an ephemeral model does as long as nothing uses it, or what a hook does.
fn is_hidden(project: &Project, node: &Node) -> bool {
    project.dbt.is_some() && (node.kind == Kind::Ephemeral || is_hook(node))
}

/// Attacks every raw table that something uses. Returns false when broken data got through without anyone noticing, or when nobody can tell.
fn attack(folder: PathBuf, select: Option<String>, minutes: Option<u32>) -> Result<bool> {
    let until = minutes.map(|minutes| Instant::now() + Duration::from_secs(60 * u64::from(minutes)));
    let factory: Arc<dyn Factory> =
        if pipeline::exists(&folder) { Arc::new(Runner::open(&folder)?) } else { Arc::new(Engine::open(&folder)?) };
    let project = factory.project();
    let (used, unused): (Vec<&Node>, Vec<&Node>) = project.nodes.iter().filter(|n| n.breakable).partition(|n| {
        let after: Vec<&Node> = project.after(&n.id).into_iter().map(|i| &project.nodes[i]).collect();
        // Breaking something that only helps to bring other raw data in shows nothing, such as a list of tables to fetch.
        let helps = !is_used(&project, n) && after.iter().any(|other| other.breakable && is_used(&project, other));
        after.iter().any(|other| !is_hidden(&project, other)) && !helps
    });
    let tables: Vec<&Node> = match &select {
        None => used,
        Some(name) => match project.nodes.iter().find(|n| n.name == *name || n.id == *name) {
            Some(node) => vec![node],
            None => bail!("There is no '{name}' in {}", project.name),
        },
    };
    if select.is_none() && project.way != Way::Dbt {
        let (hidden, idle): (Vec<&Node>, Vec<&Node>) =
            unused.iter().partition(|node| project.after(&node.id).into_iter().any(|i| is_hidden(&project, &project.nodes[i])));
        let names = |nodes: &[&Node]| nodes.iter().map(|node| node.name.as_str()).collect::<Vec<_>>().join(", ");
        if !hidden.is_empty() {
            println!("Left out, because no table shows what dbt does with it: {}.", names(&hidden));
        }
        if !idle.is_empty() {
            println!("Left out, because nothing seems to use it once the data is in: {}.", names(&idle));
        }
    }
    if tables.is_empty() {
        let waits = |node: &&Node| node.kind == Kind::Source && !node.breakable && !project.after(&node.id).is_empty();
        match project.way {
            Way::Own => bail!(
                "There's no raw data that anything uses, so there's nothing to break. That's what the steps with \"from\" in gremlin.yml bring in, \
                 and what's only made once. Gremlin only knows which tables those are after \"gremlin run\"."
            ),
            Way::DbtOnPostgres if project.nodes.iter().any(|node| waits(&node)) => {
                bail!("The raw data isn't here yet, so there's nothing to break. \"gremlin run\" copies it.")
            }
            Way::DbtOnPostgres if !unused.is_empty() => println!("So there's nothing to break."),
            _ => println!("There's no raw data that anything uses, so there's nothing to break."),
        }
    }
    stop_when_asked(factory.clone())?;
    if project.way == Way::DbtOnPostgres && !tables.is_empty() {
        println!("For every attack, dbt builds everything after the broken table again, in a copy of the database. Ctrl+C stops it.");
    }
    if project.way == Way::Own && !tables.is_empty() {
        let (steps, they) = if project.dbt.is_some() { ("your own steps and dbt", "your steps") } else { ("your own steps", "they") };
        println!("Every attack runs {steps} again, in a copy of the database. What {they} do outside it is real. Ctrl+C stops it.");
    }
    let (mut totals, mut unclear, mut unsure, mut late, mut quiet) = ([0; 4], 0, 0, 0, Vec::new());
    let any = !tables.is_empty();
    for table in tables {
        if until.is_some_and(|until| Instant::now() > until) {
            late += 1;
            continue;
        }
        println!("\n{}", table.name);
        let request = RaidRequest { node: table.id.clone(), attacks: Vec::new() };
        let run = factory.clone().plan_attack(&request, until).and_then(|raid| watched(&factory, raid));
        let ((reports, notes), unknown) = (factory.reports(&table.id), factory.unclear(&table.id));
        let texts = reports.iter().map(|r| &r.attack.text).chain(unknown.iter().map(|u| &u.attack.text));
        let width = texts.map(|text| text.chars().count()).max().unwrap_or(0);
        for report in reports {
            let names = |ids: &[String]| list(&project, ids);
            let (mark, slot, what) = match report.verdict.outcome {
                Outcome::Caught => {
                    let far = if report.verdict.far.is_empty() {
                        String::new()
                    } else {
                        format!(", but it did get to {}", names(&report.verdict.far))
                    };
                    ("✓", 0, format!("noticed by {}{far}", alarms(&project, &report)))
                }
                Outcome::TooLate => {
                    ("!", 1, format!("noticed by {}, but {}", alarms(&project, &report), ends(&project, &report, "already in")))
                }
                Outcome::Missed => ("✗", 2, format!("nothing noticed, and {}", ends(&project, &report, "it's in"))),
                Outcome::Harmless if report.verdict.nodes.is_empty() => ("-", 3, "there was nothing to break".into()),
                Outcome::Harmless if report.verdict.far.is_empty() => ("-", 3, "nothing made from it changed".into()),
                Outcome::Harmless => ("-", 3, format!("it got no further than {}", names(&report.verdict.far))),
            };
            totals[slot] += 1;
            println!("{mark} {:<width$}  {what}{}", report.attack.text, unseen(&project, &report));
        }
        for attack in unknown {
            unclear += 1;
            println!("? {:<width$}  not clear. {}", attack.attack.text, attack.why);
        }
        if factory.is_quiet(&table.id) {
            quiet.push(table.name.as_str());
        }
        for note in notes {
            println!("  Note: {note}");
        }
        match run {
            Ok(run) if run.stopped => return Err(Stopped.into()),
            Ok(_) => {}
            // Someone was in time, just before this one.
            Err(error) if error.is::<Stopped>() => return Err(error),
            Err(error) => {
                println!("  {error:#}");
                unsure += 1;
            }
        }
    }
    let [caught, too_late, missed, harmless] = totals;
    if totals != [0; 4] || unclear > 0 {
        let unclear = if unclear > 0 { format!(", {unclear} not clear") } else { String::new() };
        println!("\n{caught} caught, {too_late} noticed too late, {missed} missed, {harmless} harmless{unclear}.");
    }
    if late > 0 {
        println!("There was no time for {late} more raw table{}.", if late == 1 { "" } else { "s" });
    }
    if missed + too_late > 0 {
        println!("Open the project with \"gremlin open\" to see what got through, and which check would have noticed.");
    }
    let nothing = any && totals == [0; 4] && unclear + unsure == 0;
    if nothing {
        println!("Nothing was tried to the end, so this says nothing about your checks.");
    }
    if !quiet.is_empty() {
        println!("Nothing I did to {} changed anything, so that says nothing about your checks.", quiet.join(", "));
    }
    Ok(missed + unclear + unsure == 0 && quiet.is_empty() && !nothing)
}

/// Shows how far it is, unless the output goes to a file or to another program.
fn watched(floor: &Floor, raid: Job) -> Result<RunState> {
    let mut events = floor.subscribe();
    thread::scope(|scope| {
        if std::io::stderr().is_terminal() {
            scope.spawn(move || {
                while let Ok(event) = events.blocking_recv() {
                    let Ok(event) = serde_json::from_str::<serde_json::Value>(&event) else { continue };
                    let run = &event["run"];
                    if run["running"] == false {
                        break;
                    }
                    if event["type"] == "run" {
                        eprint!("\r  {} of {} ", run["done"], run["total"]);
                    }
                }
                eprint!("\r{:20}\r", "");
            });
        }
        raid()
    })
}

/// The name of the target, or an overview of what there is to choose from.
fn target(args: &TargetArgs, pad: &Pad) -> Result<String> {
    if let Some(name) = &args.target {
        return Ok(name.clone());
    }
    let targets = pad.targets()?;
    if targets.is_empty() {
        bail!("{}", if pipeline::exists(&args.project) { NO_TARGETS } else { "There is no profiles.yml with a target for this project." });
    }
    let width = targets.iter().map(|t| t.name.len()).max().unwrap_or(0);
    let lines = targets.iter().map(|t| {
        let about = t.file.as_ref().or(t.problem.as_ref()).cloned().unwrap_or_default();
        format!("  {:<width$}  {about}{}", t.name, if t.usual { "  (what dbt uses when you don't say)" } else { "" })
    });
    bail!("Which target? Gremlin never guesses. Add --target with one of these:\n{}", lines.collect::<Vec<_>>().join("\n"))
}

/// Cleans up, however this ends.
struct Closing(Arc<Pad>);

impl Drop for Closing {
    fn drop(&mut self) {
        self.0.close();
    }
}

fn deploy(args: DeployArgs) -> Result<bool> {
    let pad = Arc::new(Pad::alone(&args.place.project)?);
    let target = target(&args.place, &pad)?;
    let _closing = Closing(pad.clone());
    let wish = Wish { target: target.clone(), from: args.from, full_refresh: args.full_refresh, no_attacks: args.no_attacks };
    let shift = pad.start()?;
    let state = rehearsal(&pad, || pad.rehearse(shift, &wish, What::Deploy))?;
    show(&state);
    match state.stage {
        Stage::Ready => {}
        Stage::Settled => {
            println!("\n{target} already has this version and everything in it.");
            return Ok(true);
        }
        _ => {
            println!("\nThis can't go to {target}. Production stays the way it is.");
            return Ok(false);
        }
    }
    if args.dry_run {
        return Ok(true);
    }
    if !confirmed(&target, "put this in production")? {
        println!("Nothing was released.");
        return Ok(false);
    }
    let shift = pad.start()?;
    let entry = patiently(&pad, || pad.launch(shift, &state.id, &target))?;
    released(&entry);
    Ok(afterwards(&pad))
}

/// Tells whoever listens that it's over. Otherwise nobody would hear about something that ended before it began.
struct Ending<F: Fn()>(F);

impl<F: Fn()> Drop for Ending<F> {
    fn drop(&mut self) {
        self.0();
    }
}

/// Shows how far it is until there's something to look at.
fn rehearsal<T>(pad: &Arc<Pad>, work: impl FnOnce() -> Result<T>) -> Result<T> {
    let mut events = pad.subscribe();
    on_ctrl_c(pad.clone())?;
    thread::scope(|scope| {
        scope.spawn(move || {
            let (mut lines, mut stage) = (Lines::default(), String::new());
            let live = std::io::stderr().is_terminal();
            while let Some(event) = next(&mut events) {
                if lines.names.is_empty() && event["type"] == "snapshot" {
                    println!("Building next to production…");
                }
                lines.show(&event);
                if event["type"] == "pad" {
                    let now = event["pad"]["stage"].as_str().unwrap_or_default();
                    match now {
                        "comparing" if stage != now => println!("Comparing it with production…"),
                        "attacking" if stage != now => println!("Letting the gremlin loose on it. Ctrl+C skips the rest…"),
                        _ => {}
                    }
                    if live && stage == "attacking" {
                        eprint!("\r{:60}\r", "");
                    }
                    stage = now.into();
                    if ["ready", "blocked", "settled", "empty"].contains(&now) {
                        return;
                    }
                }
                if live && stage == "attacking" && event["type"] == "run" {
                    let run = &event["run"];
                    eprint!("\r  {} of {} on {} ", run["done"], run["total"], run["raid"].as_str().unwrap_or_default());
                }
            }
        });
        let _ending = Ending(|| if thread::panicking() { pad.discard() } else { pad.announce() });
        patiently(pad, work)
    })
}

/// Does something with production, and says so when another program is in the way.
fn patiently<T>(pad: &Pad, work: impl FnOnce() -> T) -> T {
    /// Also when the work ends in a panic.
    struct Done<'a>(&'a AtomicBool);
    impl Drop for Done<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| {
            let mut last = None;
            while !done.load(Ordering::Relaxed) {
                let waiting = pad.state().waiting;
                if waiting != last {
                    if let Some(program) = &waiting {
                        println!("Waiting for {program}…");
                    }
                    last = waiting;
                }
                thread::sleep(Duration::from_millis(100));
            }
        });
        let _done = Done(&done);
        work()
    })
}

fn show(state: &State) {
    let from = state.from.map(|n| format!(", with the project files of release {n}")).unwrap_or_default();
    println!("\n{} ({}{}){from}", state.target, state.file, if state.fresh { ", a new database" } else { "" });
    match &state.live {
        Some(entry) => println!("Live now: release {} of {}", entry.number, entry.moment),
        // Without anything to compare, something was wrong before Gremlin had even looked.
        None if state.fresh || state.cargo.is_empty() => {}
        None => println!("Live now: nothing that was released with Gremlin"),
    }
    if matches!(state.stage, Stage::Ready | Stage::Settled) {
        println!();
        let changed: Vec<&Cargo> = state.cargo.iter().filter(|item| item.change != Change::Same).collect();
        let lines = table(&changed.iter().map(|item| (*item, news(item.change), what_changes(item))).collect::<Vec<_>>());
        lines.iter().for_each(|line| println!("{line}"));
        let same = state.cargo.len() - changed.len();
        match (changed.len(), same) {
            (0, _) if state.stage == Stage::Settled => println!("All {same} tables and views are the same as in production."),
            (0, _) => println!("No tables or views change. From now on, a refresh uses this version of the project."),
            (_, 0) => {}
            _ => println!("  {same} more stay the same."),
        }
        if !state.also.is_empty() {
            println!();
            state.also.iter().take(20).for_each(|also| println!("  {also}"));
            if state.also.len() > 20 {
                println!("  … and {} more.", state.also.len() - 20);
            }
        }
        if !state.others.is_empty() {
            println!("\nNot in this project, so these stay the way they are: {}", some(&state.others, 12));
        }
        if state.attacks > 0 {
            println!("\nThe gremlin tried {} attacks on the raw data. {} of them would get through.", state.attacks, state.holes.len());
            for hole in state.holes.iter().take(10) {
                println!("  {}", hole.text);
            }
            if state.holes.len() > 10 {
                println!("  … and {} more. \"gremlin attack\" shows all of them.", state.holes.len() - 10);
            }
        }
    }
    remarks(state);
}

/// What happens to every one of these tables, in columns.
fn table(items: &[(&Cargo, &str, String)]) -> Vec<String> {
    let names = items.iter().map(|(item, ..)| item.name.chars().count()).max().unwrap_or(0);
    let kinds = items.iter().map(|(item, ..)| word(item.kind).len()).max().unwrap_or(0);
    let line = |(item, words, what): &(&Cargo, &str, String)| {
        let mark = match item.change {
            Change::New => "+",
            Change::Gone => "-",
            _ => "~",
        };
        format!("{mark} {:<names$}  {:<kinds$}  {words:<11}  {what}", item.name, word(item.kind))
    };
    items.iter().map(line).collect()
}

fn news(change: Change) -> &'static str {
    match change {
        Change::New => "new",
        Change::Shuffled => "other order",
        Change::Gone => "goes away",
        _ => "changed",
    }
}

fn word(kind: Kind) -> &'static str {
    match kind {
        Kind::Seed => "seed",
        Kind::View => "view",
        Kind::Incremental => "incremental",
        Kind::Snapshot => "snapshot",
        _ => "table",
    }
}

/// The first few, and how many more there are.
fn some(names: &[String], first: usize) -> String {
    let more = if names.len() > first { format!(" and {} more", names.len() - first) } else { String::new() };
    names.iter().take(first).cloned().collect::<Vec<_>>().join(", ") + &more
}

fn what_changes(item: &Cargo) -> String {
    let rows = match (item.before, item.after) {
        (Some(before), Some(after)) if before != after => format!("{} → {} rows", group(before), group(after)),
        (_, Some(after)) => format!("{} rows", group(after)),
        (Some(before), None) if item.change == Change::Gone => format!("had {} rows", group(before)),
        _ => String::new(),
    };
    let turnover = match (item.arriving, item.leaving) {
        (Some(0), Some(0)) | (None, _) | (_, None) => String::new(),
        (Some(new), Some(old)) => format!("+{} −{}", group(new), group(old)),
    };
    let names = |label: &str, columns: Vec<&str>| {
        if columns.is_empty() { String::new() } else { format!("{label} {}", columns.join(", ")) }
    };
    let retyped = item.retyped.iter().map(|[name, before, after]| format!("{name} was {before} and becomes {after}"));
    let parts = [
        rows,
        turnover,
        names("new column", item.added.iter().map(|c| c.name.as_str()).collect()),
        names("without column", item.gone.iter().map(|c| c.name.as_str()).collect()),
        retyped.collect::<Vec<_>>().join(", "),
        names("other values in", item.values.iter().map(String::as_str).collect()),
        names("loses", item.lost.iter().map(String::as_str).collect()),
        if item.tiny { "only differences smaller than a millionth".into() } else { String::new() },
    ];
    parts.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(", ")
}

/// Whether someone typed the name of the target. That only works in a terminal, so no script gets this far
/// by accident.
fn confirmed(target: &str, what: &str) -> Result<bool> {
    if !std::io::stdin().is_terminal() {
        bail!("Run this in a terminal, so you can confirm it. To only see what would change, add --dry-run to a deploy.");
    }
    print!("\nType {target} to {what}, or press Enter to leave everything the way it is: ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    Ok(!answer.trim().is_empty() && answer.trim() == target.trim())
}

fn released(entry: &Entry) {
    let tables = match entry.tables.len() {
        0 => "Nothing had to change.".into(),
        1 => "1 table or view changed.".to_string(),
        n => format!("{n} tables and views changed."),
    };
    println!("Release {} is in {}. {tables}", entry.number, entry.target);
    if entry.what == What::Deploy {
        println!("To go back: gremlin undo --target {}", shell_word(&entry.target));
    }
}

/// What there is to say once a release is in production. Returns false when a step that only runs then didn't work out.
fn afterwards(pad: &Pad) -> bool {
    let state = pad.state();
    remarks(&state);
    state.problems.is_empty()
}

fn remarks(state: &State) {
    for problem in &state.problems {
        println!("✗ {problem}");
    }
    for note in &state.notes {
        println!("! {note}");
    }
}

fn undo(args: TargetArgs) -> Result<bool> {
    let pad = Pad::alone(&args.project)?;
    let target = target(&args, &pad)?;
    let Line { entry, blind, .. } = {
        let shift = pad.start()?;
        patiently(&pad, || pad.undoable(&shift, &target))?
    };
    let what =
        if entry.tables.is_empty() { "didn't change any tables or views".into() } else { format!("changed {}", some(&entry.tables, 30)) };
    println!("Release {} of {} {what}.", entry.number, entry.moment);
    if blind {
        println!(
            "! Gremlin has another version of DuckDB now, so it can't tell whether someone changed values or views in there since then. \
             Undoing it would throw that away."
        );
    }
    if !confirmed(&target, "put back what was there before")? {
        println!("Nothing was undone.");
        return Ok(false);
    }
    let shift = pad.start()?;
    let undone = patiently(&pad, || pad.undo(shift, &target, &entry.id, &target))?;
    let what = match undone.tables.len() {
        0 => "Every table and view was still the same.".to_string(),
        1 => "1 table or view is what it was before it.".to_string(),
        n => format!("{n} tables and views are what they were before it."),
    };
    println!("Release {} is undone. {what}", entry.number);
    Ok(true)
}

fn refresh(args: TargetArgs) -> Result<bool> {
    let pad = Arc::new(Pad::alone(&args.project)?);
    let target = target(&args, &pad)?;
    let _closing = Closing(pad.clone());
    let shift = pad.start()?;
    let (state, entry) = rehearsal(&pad, || pad.refresh(shift, &target))?;
    show(&state);
    println!();
    match entry {
        Some(entry) => {
            released(&entry);
            return Ok(afterwards(&pad));
        }
        None if state.stage == Stage::Settled => println!("{target} already has everything."),
        None => println!("{target} stays the way it is."),
    }
    Ok(state.stage != Stage::Blocked)
}

fn releases(args: TargetArgs) -> Result<bool> {
    let pad = Pad::alone(&args.project)?;
    let target = target(&args, &pad)?;
    let lines = pad.history(&target)?;
    if lines.is_empty() {
        println!("Nothing was released to {target} yet.");
    }
    for Line { entry, live, undone, .. } in lines {
        let what = match entry.what {
            What::Deploy if entry.version != entry.number => format!("release {} again", entry.version),
            What::Deploy => "deploy".into(),
            What::Refresh => "refresh".into(),
            What::Undo => format!("undid {}", entry.undoes.unwrap_or(0)),
        };
        let mark = if live {
            "live"
        } else if undone {
            "undone"
        } else {
            ""
        };
        let commit = entry.git_commit.unwrap_or_default();
        println!("{:>5}  {}  {what:<28} {mark:<7} {commit:<13}  {}", entry.number, entry.moment, some(&entry.tables, 4));
    }
    Ok(true)
}

/// Ctrl+C first stops what's going on and cleans up. Pressing it again before that's done ends the program
/// right there, which is also safe for production.
fn on_ctrl_c(pad: Arc<Pad>) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    thread::spawn(move || {
        runtime.block_on(async {
            let mut stopping: Option<tokio::task::JoinHandle<()>> = None;
            while tokio::signal::ctrl_c().await.is_ok() {
                if stopping.as_ref().is_some_and(|work| !work.is_finished()) {
                    std::process::exit(130);
                }
                let pad = pad.clone();
                stopping = Some(tokio::task::spawn_blocking(move || {
                    if !pad.stop() {
                        pad.close();
                        std::process::exit(130);
                    }
                }));
            }
        });
    });
    Ok(())
}

/// Their names, for as far as those fit on a line.
fn list(project: &Project, ids: &[String]) -> String {
    let names = ids.iter().take(5).map(|id| project.node(id).map_or(id.as_str(), |n| n.name.as_str())).collect::<Vec<_>>().join(", ");
    if ids.len() > 5 { format!("{names} and {} more", ids.len() - 5) } else { names }
}

/// What people get to see in the end: broken data, or only errors.
fn ends(project: &Project, report: &Report, there: &str) -> String {
    let shows = |id: &&String| report.verdict.nodes.get(*id).is_none_or(|fate| fate.readable);
    let (broken, gone): (Vec<&String>, Vec<&String>) = report.verdict.reached.iter().partition(shows);
    let give = if gone.len() == 1 { "gives" } else { "give" };
    let list = |ids: Vec<&String>| list(project, &ids.into_iter().cloned().collect::<Vec<_>>());
    match (broken.is_empty(), gone.is_empty()) {
        (_, true) => format!("{there} {}", list(broken)),
        (true, false) => format!("{} only {give} errors now", list(gone)),
        (false, false) => format!("{there} {}, and {} only {give} errors now", list(broken), list(gone)),
    }
}

/// The steps that make no table. Nobody can see what they did with the broken data.
fn unseen(project: &Project, report: &Report) -> String {
    let silent = |id: &&String| project.node(id).is_some_and(|node| node.kind == Kind::Step);
    let broken = report.verdict.nodes.iter().filter(|(_, fate)| fate.state == Fate::Broken).map(|(id, _)| id);
    let steps: Vec<String> = broken.filter(silent).cloned().collect();
    if steps.is_empty() { String::new() } else { format!(" ({} also worked with the broken data)", list(project, &steps)) }
}

/// The first thing that noticed, and how many more did.
fn alarms(project: &Project, report: &Report) -> String {
    let alarms = &report.verdict.alarms;
    let Some(first) = alarms.first() else { return String::new() };
    let node = project.node(&first.node);
    let name = node.map_or(first.node.as_str(), |n| n.name.as_str());
    let check = node.and_then(|n| n.checks.iter().find(|c| Some(&c.id) == first.check.as_ref()));
    let what = match (check, &first.step) {
        (Some(check), _) => format!("{} on {name}", check.name),
        (None, Some(step)) => format!("the step {step}, which stopped with an error"),
        (None, None) if first.node == report.node => "Postgres, which refused it".into(),
        (None, None) if node.is_some_and(|node| node.kind == Kind::Step) => format!("{name}, which stopped with an error"),
        (None, None) => format!("{name}, which can't be built"),
    };
    let comma = if check.is_some() { "" } else { "," };
    if alarms.len() > 1 { format!("{what}{comma} and {} more", alarms.len() - 1) } else { what }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_terminal_still_hears_the_end() {
        let (events, mut slow) = tokio::sync::broadcast::channel::<Arc<str>>(2);
        for n in 0..5 {
            events.send(format!("{n}").into()).unwrap();
        }
        drop(events);
        assert_eq!([next(&mut slow), next(&mut slow), next(&mut slow)], [Some(3.into()), Some(4.into()), None]);
    }
}
