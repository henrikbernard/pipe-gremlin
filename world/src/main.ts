import "@fontsource/barlow/latin-400.css";
import "@fontsource/barlow/latin-600.css";
import "@fontsource/barlow-condensed/latin-600.css";
import "@fontsource/ibm-plex-mono/latin-400.css";
import "./styles.css";
import { api, enter, listen, type Factory, type Pad, type Report, type Run, type ServerEvent, type Wish } from "./api";
import { count } from "./flow";
import { healthOf, isDbtOnPostgres, isLeftOut, isOwnCode, problems, remark, type Remark } from "./health";
import { EMPTY, LAUNCH_PAD, lastText, padHealth, padRemark, platesOf, rocketOn, STAGE_TEXT, waitingText, working } from "./launch";
import { attackable, openAttacks, raidOf, raidRemark, rawFor, verdictText } from "./trial";
import { loadArt } from "./scene/assets";
import { h, isTyping } from "./ui/dom";
import { Finder } from "./ui/finder";
import { LaunchPanel } from "./ui/launch";
import { miniMap } from "./ui/map";
import { swap } from "./ui/parts";
import { Panel, type Tab, type View } from "./ui/panel";
import { World } from "./world";

const app = document.querySelector<HTMLElement>("#app")!;

let workshop: Factory | null = null;
/** The release on the launch pad, which is a whole factory of its own. */
let release: Factory | null = null;
let pad: Pad = EMPTY;
/** Whether you want to see the release instead of the workshop. */
let inRelease = false;
/** Whether you just asked for a release. Whoever does that wants to see it. */
let expecting = false;
/** Whether another version of the files can solve the trouble on screen. */
let solvable = false;
/** The attack that you're looking at on the floor. */
let watched: { node: string; attack: string } | null = null;
let near: string | null = null;
let turn = 0;

/** What's on the floor right now. */
const floor = (): Factory | null => (inRelease ? release : null) ?? workshop;
const seesRelease = () => release !== null && floor() === release;
const active = (): Run | null => [workshop, release].find((factory) => factory?.run.running)?.run ?? null;
/** Only one thing happens at a time. */
const busy = () => active() !== null || working(pad);

const stage = h("div", { class: "stage" });
const projectName = h("h1");
const summary = h("p", { class: "summary" });
const notices = h("details", { class: "notices" });
const runButton = h("button", { class: "primary", onclick: () => startOrStop() });
const padButton = h("button", { onclick: () => goToPad() }, h("span", { class: "dot" }), "Launch pad ", h("kbd", {}, "L"));
const findButton = h("button", { onclick: () => find() }, "Find ", h("kbd", {}, "/"));
const askButton = h("button", { onclick: () => ask() }, "Ask the gremlin ", h("kbd", {}, "G"));
const progress = h("progress", { "aria-label": "Progress", hidden: true });
const prompts = h("div", { class: "prompts" });
const banner = h("div", { class: "plate banner", role: "status", hidden: true });
const trouble = h("div", { class: "trouble", role: "alert", hidden: true });
const lost = h("div", { class: "trouble", role: "alert", hidden: true }, "Lost contact with Gremlin. Is it still running in the terminal?");
const keys = h("p", { class: "keys" },
  ...([["W A S D", "walk"], ["Shift", "run"], ["E", "look inside"], ["Drag", "turn"], ["Scroll", "zoom"]] as const).flatMap(([key, what]) => [h("kbd", {}, key), `${what} `]));

const panel = new Panel({
  onRun: (node, options) => start({ node, ...options }),
  onAttack: (node, attacks) => begin(() => api.attack(node, attacks), true),
  onWatch: (node, attack) => watch({ node, attack }),
  onTravel: (id) => {
    world.travel(id);
    lookInside(id);
  },
  onClose: () => cover(),
});
const launchPanel = new LaunchPanel({
  onRehearse: (wish) => rehearse(wish),
  onStop: () => stop(),
  onClear: () => begin(() => api.clear()),
  onLaunch: (id, name) => api.launch(id, name),
  onUndo: api.undo,
  onMachine: (id) => {
    showFloor(true);
    world.travel(id);
    lookInside(id);
  },
  onHole: (node, attack) => {
    showFloor(true);
    watch({ node, attack });
  },
  onFloor: (wanted) => showFloor(wanted),
  onClose: () => cover(),
});
const finder = new Finder((id) => {
  world.travel(id);
  if (panel.open || launchPanel.open) lookInside(id);
});

const art = await loadArt().catch((error: Error) => {
  app.replaceChildren(h("p", { class: "opening" }, "The world's models didn't load. Is Gremlin still running in the terminal? Then reload this page."));
  throw error;
});
const world = createWorld();

app.replaceChildren(
  stage,
  h("header", { class: "hud top" },
    h("div", { class: "plate project" }, projectName, summary, notices),
    banner,
    h("div", { class: "buttons" }, progress, runButton, padButton, askButton, findButton),
  ),
  h("footer", { class: "hud bottom" }, keys, prompts, miniMap(world)),
  h("div", { class: "alerts" }, lost, trouble),
  panel.root,
  launchPanel.root,
  finder.root,
);

function createWorld(): World {
  try {
    return new World(stage, art, {
      onNear: (id) => {
        near = id;
        drawPrompt();
      },
      onPick: (id) => lookInside(id),
    });
  } catch (error) {
    app.replaceChildren(h("p", { class: "opening" }, "This browser can't draw 3D graphics (WebGL 2). Try another browser, or use \"gremlin run\" in the terminal."));
    throw error;
  }
}

function lookInside(id: string, tab?: Tab, attack?: string): void {
  if (id === LAUNCH_PAD) {
    panel.close();
    launchPanel.show();
  } else {
    launchPanel.close();
    panel.show(id, tab, attack);
  }
  cover();
}

function closePanels(): void {
  panel.close();
  launchPanel.close();
}

function cover(): void {
  const open = panel.open ? panel.root : launchPanel.open ? launchPanel.root : null;
  document.body.classList.toggle("panel-open", open !== null);
  // On a narrow screen, panels come up from the bottom.
  const [right, bottom] = !open ? [0, 0] : open.offsetLeft > 0 ? [innerWidth - open.offsetLeft, 0] : [0, innerHeight - open.offsetTop];
  world.setCovered(right, bottom);
  if (floor()) drawTrial();
}

function goToPad(): void {
  if (!workshop) return;
  world.travel(LAUNCH_PAD);
  lookInside(LAUNCH_PAD);
}

function find(): void {
  const here = floor();
  if (!here) return;
  world.letGoOfKeys();
  finder.show(here.project, here.states);
}

function ask(): void {
  const here = floor();
  if (!here) return;
  const { project, states, run, trials } = here;
  if (here === release) world.say(releaseRemark());
  else {
    // When the factory works, it also talks about what the checks would miss, and about production.
    const works = !run.running && project.nodes.length > 0 && project.nodes.every((n) => ["good", "warning"].includes(healthOf(n, states[n.id])));
    const idea = works ? [null, openAttacks(project, trials), padRemark(pad, release?.run ?? null)][turn % 3] : null;
    world.say(idea ?? remark(project, states, run, works ? Math.floor(turn / 3) : turn));
  }
  turn++;
}

/** The machines that keep the release from going out. */
const culprits = () => (release && pad.stage === "blocked" ? release.project.nodes.filter((n) => healthOf(n, release!.states[n.id]) === "bad") : []);

/** What's wrong with a release, where it's wrong, or else how it's doing. */
function releaseRemark(index = turn): Remark {
  const wrong = culprits();
  if (!wrong.length) return padRemark(pad, release?.run ?? null);
  const { text, node } = remark({ ...release!.project, nodes: wrong }, release!.states, release!.run, index);
  return { text: `This can't go to ${pad.target}. ${text}`, node: node && inRelease ? node : LAUNCH_PAD };
}

const start = (options: Parameters<typeof api.run>[0]) => begin(() => api.run(options), true);

/** `inFiles` says whether a change in the project's files can solve what goes wrong here. */
async function begin(what: () => Promise<unknown>, inFiles = false): Promise<void> {
  hideTrouble();
  try {
    await what();
  } catch (error) {
    showTrouble((error as Error).message, inFiles);
  }
}

function rehearse(wish: Wish): Promise<void> {
  expecting = true;
  return begin(async () => {
    try {
      await api.rehearse(wish);
    } catch (error) {
      expecting = false;
      throw error;
    }
  });
}

/** Puts the release on the floor, or the workshop. */
function showFloor(wanted: boolean): void {
  if (wanted === seesRelease()) return;
  inRelease = wanted;
  watched = null;
  drawFloor();
}

/** Whether the gremlin has been here and nothing has changed since. */
function known(id: string): boolean {
  const reports = floor()?.trials[id]?.reports ?? [];
  return reports.length > 0 && !reports.some((r) => r.outdated);
}

/** Lets the gremlin loose on a raw table. */
function loose(id: string | null): void {
  const here = floor();
  if (!here || busy()) return;
  const node = here.project.nodes.find((n) => n.id === id);
  const own = isOwnCode(here.project);
  // Someone's own code really runs, so they first get to read what that means.
  if (node && attackable(here.project, node)) return known(node.id) || seesRelease() || own ? lookInside(node.id, "Attacks") : void begin(() => api.attack(node.id), true);
  const raw = rawFor(here.project, id);
  if (raw) return world.say({ node: raw.id, text: `I only break raw data, like ${raw.name}. Come along!` });
  const comes = isDbtOnPostgres(here.project) && here.project.nodes.some((n) => n.kind === "source" && !isLeftOut(here.project, n));
  world.say({ text: own ? 'I only break raw data: what the steps with "from" in gremlin.yml bring in, and what\'s only made once. After a run, I know which tables that is.'
    : comes ? "I only break raw data, and that isn't here yet. Run the factory first." : "There's no raw data here that I could break a copy of." });
}

function watch(what: { node: string; attack: string } | null): void {
  watched = what;
  const report = drawTrial();
  if (!what || !report) return;
  closePanels();
  world.travel(what.node);
  world.say({ node: report.reached[0] ?? report.alarms[0]?.node ?? report.far[0] ?? what.node, text: verdictText(floor()!.project, report) });
}

/** Puts what you're watching on the floor, or takes it off again when it's gone. The banner always says
 * what you see when that isn't the workshop. */
function drawTrial(): Report | null {
  const { project, trials } = floor()!;
  const report = (watched && trials[watched.node]?.reports.find((r) => r.id === watched!.attack)) ?? null;
  if (!report) watched = null;
  world.watch(report);
  panel.watch(report);
  // Next to the launch pad's panel, this would say the same thing twice.
  banner.hidden = !report && (!seesRelease() || launchPanel.open);
  banner.classList.toggle("of-release", !report);
  const back = (words: string, action: () => void) => h("button", { onclick: action }, words, h("kbd", {}, "Esc"));
  if (report) {
    const name = project.nodes.find((n) => n.id === report.node)?.name ?? report.node;
    swap(banner,
      h("p", {}, h("strong", {}, "This is only a trial."), ` ${name}: ${report.text}. Purple is broken data.`),
      h("div", { class: "actions" },
        h("button", { onclick: () => lookInside(report.node, "Attacks", report.id) }, "Details"),
        back(seesRelease() ? "Back to the release " : "Back to the real factory ", () => watch(null)),
      ),
    );
  } else if (seesRelease()) {
    swap(banner,
      h("p", {}, h("strong", {}, `This is the release for ${pad.target}.`), ` It's built next to ${pad.target}, with the same settings and raw data. Nothing in ${pad.target} has changed.`),
      h("div", { class: "actions" },
        h("button", { onclick: () => goToPad() }, "Launch pad ", h("kbd", {}, "L")),
        back("Back to the workshop ", () => showFloor(false)),
      ),
    );
  }
  return report;
}

async function startOrStop(): Promise<void> {
  if (busy()) return stop();
  if (!seesRelease()) return start({});
}

async function stop(): Promise<void> {
  runButton.disabled = true;
  await begin(() => api.stop());
  runButton.disabled = false;
}

function showTrouble(message: string, inFiles: boolean): void {
  solvable = inFiles;
  trouble.replaceChildren(h("span", {}, message), h("button", { class: "plain", "aria-label": "Close message", onclick: hideTrouble }, "✕"));
  trouble.hidden = false;
}

function hideTrouble(): void {
  trouble.hidden = true;
}

function drawPrompt(): void {
  const here = floor();
  const node = here?.project.nodes.find((n) => n.id === near);
  prompts.hidden = !here || (!node && near !== LAUNCH_PAD);
  if (prompts.hidden) return;
  const parts = [h("button", { class: "prompt", onclick: () => lookInside(near!) }, h("kbd", {}, "E"), node ? `Look inside ${node.name}` : "Open the launch pad")];
  if (node && attackable(here!.project, node) && !busy() && (known(node.id) || !seesRelease())) {
    parts.push(h("button", { class: "prompt mischief", onclick: () => loose(node.id) }, h("kbd", {}, "X"), known(node.id) ? "What got through" : isOwnCode(here!.project) ? "Ways to break it" : "Break a copy"));
  }
  swap(prompts, ...parts);
}

function drawHud(): void {
  const here = floor();
  if (!here) return;
  const { project, states, run } = here;
  document.title = `${project.name} · Pipe Gremlin`;
  projectName.textContent = project.name;
  const broken = problems(project, states).length;
  const machines = project.nodes.length === 1 ? "1 machine" : `${count(project.nodes.length)} machines`;
  const used = project.nodes.filter((n) => !isLeftOut(project, n));
  const left = used.filter((n) => states[n.id]?.status !== "built").length;
  const unchecked = project.nodes.filter((n) => healthOf(n, states[n.id]) === "unchecked").length;
  const mood = broken ? `${broken} need${broken === 1 ? "s" : ""} attention`
    : left === used.length ? "nothing built yet"
    : left ? `${left} to build`
    : unchecked ? `${unchecked} not checked yet` : "all working";
  const raided = run.running && project.nodes.find((n) => n.id === run.raid);
  summary.textContent = raided ? `The gremlin is breaking a copy of ${raided.name}`
    : run.running && run.now ? `Running ${run.now}`
    : seesRelease() || working(pad) ? `Release for ${pad.target} · ${STAGE_TEXT[pad.stage].toLowerCase()}` : `${machines} · ${mood}`;
  runButton.hidden = seesRelease() && !busy();
  runButton.replaceChildren(busy() ? "Stop " : "Run the factory ", h("kbd", {}, "R"));
  padButton.dataset.health = padHealth(pad);
  const going = active();
  progress.hidden = !busy();
  // Without a number, the bar only shows that something is going on.
  if (going) [progress.max, progress.value] = [Math.max(1, going.total), going.done];
  else progress.removeAttribute("value");
  notices.hidden = project.notices.length === 0;
  if (!notices.hidden) {
    const many = project.notices.length;
    swap(notices, h("summary", {}, `${many} thing${many === 1 ? "" : "s"} to know about this project`), h("ul", {}, ...project.notices.map((n) => h("li", {}, n))));
  }
  drawPrompt();
}

/** The launch pad stands in the workshop and in the release, and always shows the same rocket. */
function drawPad(): void {
  const run = release?.run ?? null;
  world.setRocket(rocketOn(pad, run), pad.stage === "leaving");
  launchPanel.update({ pad, run, project: workshop?.project ?? null, busy: busy(), shown: seesRelease(), broken: culprits() });
}

function view(): View {
  const mine = seesRelease();
  return { ...floor()!, release: mine ? pad.id : null, busy: busy(), cargo: mine ? pad.cargo : [] };
}

/** Everything, from the start. */
function drawFloor(): void {
  const here = floor();
  if (!here) return;
  const { project, states, run } = here;
  world.setMood(seesRelease());
  world.setProject(project, states, seesRelease() ? platesOf(pad) : new Map());
  world.raid(run.running ? run.raid : null);
  if (run.running) watched = null;
  panel.update(view());
  drawTrial();
  drawPad();
  drawHud();
}

/** Many machines can change in the same moment. Drawing once per frame is enough. */
let scheduled = false;
function scheduleStates(): void {
  if (scheduled) return;
  scheduled = true;
  requestAnimationFrame(() => {
    scheduled = false;
    const here = floor();
    if (!here) return;
    world.setStates(here.states);
    panel.update(view());
    drawPad();
    drawHud();
  });
}

const refused = (message: string) => app.replaceChildren(h("p", { class: "opening" }, message));
// Pasting a new link into this tab only changes what's after the #, which doesn't reload the page.
addEventListener("hashchange", () => location.reload());
enter()
  .then(() => listen(onEvent, (connected) => (lost.hidden = connected)))
  .then(() => refused("Open the full link that Gremlin printed in the terminal. It changes every time Gremlin starts."))
  .catch((error: Error) => refused(error.message));

function onEvent(event: ServerEvent): void {
  if (event.type === "trouble") return showTrouble(event.message, event.files ?? false);
  if (event.type === "files") return solvable ? hideTrouble() : undefined;
  if (event.type === "all") {
    const first = workshop === null;
    changeFloor(() => {
      ({ release, pad } = event);
      inRelease &&= release !== null;
    });
    onWorkshop(event.workshop);
    if (first && !["empty", "settled"].includes(pad.stage)) world.say(releaseRemark(0), 14);
    return;
  }
  if (event.type === "pad") return onPad(event.pad);
  if (event.type === "snapshot") {
    const { project, states, run, trials } = event;
    if (!event.release) return onWorkshop({ project, states, run, trials });
    release = { project, states, run, trials };
    return drawFloor();
  }
  const factory = event.release ? release : workshop;
  if (!factory) return;
  if (event.type === "run") factory.run = event.run;
  else if (event.type === "node") factory.states = { ...factory.states, [event.id]: event.state };
  else {
    const { report, notes } = event;
    const { reports = [], unclear = [] } = factory.trials[report.node] ?? {};
    const other = ({ id }: { id: string }) => id !== report.id;
    factory.trials = { ...factory.trials, [report.node]: { reports: [...reports.filter(other), report], unclear: unclear.filter(other), notes } };
  }
  scheduleStates();
}

function onWorkshop(now: Factory): void {
  const before = workshop;
  workshop = now;
  const { project, states, run, trials } = now;
  const finished = before?.run.running && !run.running;
  const edited = before && !finished && !run.running;
  const started = !before?.run.running && run.running;
  drawFloor();
  if (started) hideTrouble();
  // It only talks about what you see.
  if (seesRelease()) return;
  if (started) world.say(run.raid ? { node: run.raid, text: "Watch this." } : { text: "Here we go." }, 2.5);
  else if (finished && run.stopped) world.say({ text: run.raid ? "Stopped. The broken copy is gone." : "Stopped. Nothing half-built was left behind." });
  else if (finished && run.raid) world.say(raidRemark(project, run.raid, raidOf(trials[run.raid], run.raid_number)));
  else if (!before || finished || edited) {
    turn = 1;
    world.say(remark(project, states, run), before ? 8 : 14);
  }
}

/** An attack that you're watching belongs to the floor that you see it on. */
function changeFloor(change: () => void): void {
  const saw = seesRelease();
  change();
  if (seesRelease() !== saw) watched = null;
}

function onPad(now: Pad): void {
  const before = pad;
  const gone = now.stage === "empty" && before.stage !== "empty";
  changeFloor(() => {
    pad = now;
    // Whatever was on the launch pad before is gone.
    if (now.id !== before.id) release = null;
    if (gone) inRelease = expecting = false;
    else if (now.id && now.id !== before.id && expecting) [inRelease, expecting] = [true, false];
  });
  // What was done to production, here or in another tab.
  const news = now.last !== null && now.last.id !== before.last?.id ? now.last : null;
  const launched = gone && news !== null && news.what !== "undo";
  if (launched) world.launch();
  if (now.id !== before.id || gone) drawFloor();
  else {
    if (seesRelease()) {
      world.setStates(release!.states, platesOf(pad));
      panel.update(view());
      drawTrial();
    }
    drawPad();
    drawHud();
  }
  const waiting = waitingText(now);
  if (waiting && now.waiting !== before.waiting) return world.say({ text: waiting }, 30);
  if (news?.what === "undo") return world.say({ node: LAUNCH_PAD, text: lastText(news) });
  if (now.stage === before.stage) {
    if (before.waiting && !waiting) world.say({ text: "The way is free again." }, 3);
    return;
  }
  if (launched) world.say({ node: LAUNCH_PAD, text: `There it goes! ${lastText(news)}` });
  else if (gone && before.stage === "ready") {
    const old = before.until !== null && Date.now() / 1000 > before.until - 5;
    world.say({ node: LAUNCH_PAD, text: old ? `The release for ${before.target} was an hour old, so I took it apart. Rehearse it again when you're ready.` : `I took it apart again. Nothing in ${before.target} has changed.` });
  }
  else if (gone && working(before)) world.say({ text: `The rehearsal is over. Nothing in ${before.target} has changed.` });
  else if (now.stage === "building") world.say({ text: `I'll build it next to ${now.target} first. Nothing there changes.` }, 5);
  else if (now.stage === "attacking") world.say({ text: "My turn. I'll break copies of the raw data and see if the checks notice." }, 6);
  else if (["ready", "blocked", "settled"].includes(now.stage)) {
    turn = 1;
    world.say(releaseRemark(0));
  }
}

addEventListener("keydown", (e) => {
  if (isTyping(e) || finder.root.open) return;
  if ((e.ctrlKey || e.metaKey) && e.code === "KeyK") {
    e.preventDefault();
    return find();
  }
  if (e.ctrlKey || e.metaKey || e.altKey || e.repeat) return;
  if (e.key === "/") {
    e.preventDefault();
    find();
  } else if (e.code === "KeyE" && near) {
    if (panel.open === near || (launchPanel.open && near === LAUNCH_PAD)) closePanels();
    else lookInside(near);
  } else if (e.code === "Escape") {
    if (panel.open || launchPanel.open) closePanels();
    else if (watched) watch(null);
    else if (seesRelease()) showFloor(false);
  } else if (e.code === "KeyL") {
    if (launchPanel.open) launchPanel.close();
    else goToPad();
  } else if (e.code === "KeyX") loose(panel.open ?? near);
  else if (e.code === "KeyR") void startOrStop();
  else if (e.code === "KeyG") ask();
  else if (e.key === "+" || e.key === "=") world.zoomBy(0.8);
  else if (e.key === "-") world.zoomBy(1.25);
});
addEventListener("resize", cover);
