import "@fontsource/barlow/latin-400.css";
import "@fontsource/barlow/latin-600.css";
import "@fontsource/barlow-condensed/latin-600.css";
import "@fontsource/ibm-plex-mono/latin-400.css";
import "./styles.css";
import { api, enter, listen, type About, type Factory, type Found, type Ideas, type Kept, type Pad, type Place, type ProjectNode, type Report, type Rig, type Run, type ServerEvent, type Where, type Wish } from "./api";
import { builtSince, isEdited, isReady, leadsBack, needsTry, pathOf, trailPlates, trailText, tryHealth, trying, tryPlates, tryRemark, tryState, UNTRIED } from "./fix";
import { count } from "./flow";
import { canFix, healthOf, isDbtOnPostgres, isLeftOut, isOwnCode, problems, remark, type Remark } from "./health";
import { ghostsOf, ideasText, isAbout, isLast, keptOf, NO_IDEAS, problemOf, QUICK, stepOf, UP_TO_YOU, walkRemark } from "./idea";
import { EMPTY, LAUNCH_PAD, lastText, padHealth, padRemark, platesOf, rocketOn, STAGE_TEXT, waitingText, working } from "./launch";
import { attackable, openAttacks, raidOf, raidRemark, rawFor, verdictText } from "./trial";
import { loadArt } from "./scene/assets";
import { TryPanel } from "./ui/attempt";
import { h, isTyping } from "./ui/dom";
import { Finder } from "./ui/finder";
import { IdeaPanel } from "./ui/idea";
import { LaunchPanel } from "./ui/launch";
import { miniMap } from "./ui/map";
import { swap } from "./ui/parts";
import { Panel, type Tab, type View } from "./ui/panel";
import { TrailPanel } from "./ui/trail";
import { World } from "./world";

const app = document.querySelector<HTMLElement>("#app")!;

let workshop: Factory | null = null;
/** The release on the launch pad, which is a whole factory of its own. */
let release: Factory | null = null;
let pad: Pad = EMPTY;
/** The change that someone tries, and how the factory looks after that. */
let rig: Rig = UNTRIED;
let attempt: Factory | null = null;
/** What you want to see. Without a release or a try, that's the workshop all the same. */
let wanted: Where = "workshop";
/** What you just asked for. Whoever does that wants to see it. */
let expecting: Where | null = null;
/** The last try that you asked for here. Someone in a terminal can try something as well. */
let yours = "";
/** Whether the next one that starts is yours. */
let asking = false;
/** The problem that you followed back on this floor. */
let found: Found | null = null;
/** What the gremlin would do about a problem, and what's in the files because of that. */
let ideas: Ideas = NO_IDEAS;
let kept: Kept[] = [];
/** Whether you asked for those ideas, and want to see them right away. */
let curious: "now" | "later" | null = null;
/** When the gremlin last changed a file for you. It says so itself, so for a moment there's nothing else to say about that. */
let wrote = 0;
const justWrote = () => Date.now() - wrote < 3000;
/** What the gremlin is looking for right now. Whoever does something else doesn't wait for the answer any more. */
let question: symbol | null = null;
/** Whether another version of the files can solve the trouble on screen. */
let solvable = false;
/** The attack that you're looking at on the floor. */
let watched: { node: string; attack: string } | null = null;
let near: string | null = null;
let turn = 0;

const factoryAt = (where: Where): Factory | null => ({ workshop, release, try: attempt })[where];
/** What's on the floor right now. */
const seen = (): Where => (factoryAt(wanted) ? wanted : "workshop");
const floor = (): Factory | null => factoryAt(seen());
const seesRelease = () => seen() === "release";
const seesTry = () => seen() === "try";
const place = (): Place => ({ workshop: null, release: { release: pad.id }, try: { attempt: rig.id } })[seen()];
const active = (): Run | null => [workshop, release, attempt].find((factory) => factory?.run.running)?.run ?? null;
/** Only one thing happens at a time. */
const busy = () => active() !== null || working(pad) || trying(rig) || ideas.stage === "trying";
/** The last try of the files. An idea that you're looking at isn't one, because it isn't in there yet. */
const own = (): Rig => (rig.idea === null ? rig : UNTRIED);
/** The idea that's on the floor. */
const walked = () => (seesTry() && rig.idea !== null ? (ideas.ideas.find((idea) => idea.id === rig.idea) ?? null) : null);

const stage = h("div", { class: "stage" });
const projectName = h("h1");
const summary = h("p", { class: "summary" });
const notices = h("details", { class: "notices" });
const runButton = h("button", { class: "primary", onclick: () => startOrStop() });
const padButton = h("button", { onclick: () => goToPad() }, h("span", { class: "dot" }), "Launch pad ", h("kbd", {}, "L"));
const tryButton = h("button", { hidden: true, onclick: () => goToTry() });
const ideaButton = h("button", { hidden: true, onclick: () => goToIdea() });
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
    go(id);
    lookInside(id);
  },
  onFollow: (id) => follow(id),
  onCheck: (node, attack) => think({ attack: { node, attack } }, "now"),
  onTakeOut: (id) => begin(() => takeOut(id)),
  onClose: () => closed(),
});
const trailPanel = new TrailPanel({
  onMachine: (id) => go(id),
  onFollow: (id) => follow(id),
  onIdea: (id) => openIdea(id),
  onThink: (trail) => think({ trail: problemOf(trail) }, "later"),
  onClose: () => closed(),
});
const ideaPanel = new IdeaPanel({
  onPick: (id) => openIdea(id),
  onBack: () => goBack(),
  onWalk: (id) => walkThrough(id),
  onLeave: () => showFloor("workshop"),
  onKeep: (id, cells) => keep(id, cells),
  onTakeOut: (id) => takeOut(id),
  onRun: ({ full_refresh }) => runTry(full_refresh),
  onAgain: () => ideas.about && think(ideas.about, "now"),
  onForget: () => begin(() => api.forget()),
  onStop: () => stop(),
  onMachine: (id) => {
    go(id);
    lookInside(id);
  },
  onClose: () => closed(),
});
const tryPanel = new TryPanel({
  onTry: (options) => tryChange(options),
  onRun: ({ full_refresh }) => runTry(full_refresh),
  onStop: () => stop(),
  onDiscard: () => begin(() => api.discard()),
  onMachine: (id) => {
    showFloor("try");
    go(id);
    lookInside(id);
  },
  onFollow: (id) => {
    showFloor("try");
    void follow(id);
  },
  onFloor: (shown) => showFloor(shown ? "try" : "workshop"),
  onClose: () => {
    leaveTry();
    closed();
  },
});
const launchPanel = new LaunchPanel({
  onRehearse: (wish) => rehearse(wish),
  onStop: () => stop(),
  onClear: () => begin(() => api.clear()),
  onLaunch: (id, name) => api.launch(id, name),
  onUndo: api.undo,
  onMachine: (id) => {
    showFloor("release");
    go(id);
    lookInside(id);
  },
  onHole: (node, attack) => {
    showFloor("release");
    watch({ node, attack });
  },
  onFloor: (shown) => showFloor(shown ? "release" : "workshop"),
  onClose: () => closed(),
});
/** Only one of these is open at a time. */
const panels = [panel, launchPanel, trailPanel, tryPanel, ideaPanel];
const finder = new Finder((id) => {
  go(id);
  if (panels.some((one) => one.open)) lookInside(id);
});

const art = await loadArt().catch((error: Error) => {
  app.replaceChildren(h("p", { class: "opening" }, "The world's models didn't load. Is Gremlin still running in the terminal? Then reload this page."));
  throw error;
});
const world = createWorld();

const header = h("header", { class: "hud top" },
  h("div", { class: "plate project" }, projectName, summary, notices),
  banner,
  h("div", { class: "buttons" }, progress, runButton, ideaButton, tryButton, padButton, askButton, findButton),
);

app.replaceChildren(
  stage,
  header,
  h("footer", { class: "hud bottom" }, keys, prompts, miniMap(world, go)),
  h("div", { class: "alerts" }, lost, trouble),
  ...panels.map((one) => one.root),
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
      onGhost: (id) => openIdea(id),
    });
  } catch (error) {
    app.replaceChildren(h("p", { class: "opening" }, "This browser can't draw 3D graphics (WebGL 2). Try another browser, or use \"gremlin run\" in the terminal."));
    throw error;
  }
}

/** Takes you to a machine. */
function go(id: string): void {
  stopAsking();
  world.travel(id);
}

function lookInside(id: string, tab?: Tab, attack?: string): void {
  if (id === LAUNCH_PAD) openPanel(launchPanel, () => launchPanel.show());
  else openPanel(panel, () => panel.show(id, tab, attack));
}

function openPanel(which: (typeof panels)[number], show: () => void): void {
  stopAsking();
  if (which !== tryPanel) leaveTry();
  for (const other of panels) if (other !== which) other.close();
  show();
  cover();
}

function closePanels(): void {
  for (const one of panels) one.close();
}

function closed(): void {
  stopAsking();
  cover();
}

/** Whoever looks at something else doesn't want a try to come in between. The gremlin still says what came of it. */
function leaveTry(): void {
  if (expecting === "try") expecting = null;
  // It can have started already, without anything to see yet.
  if (wanted === "try" && seen() !== "try") wanted = "workshop";
}

function cover(): void {
  document.body.classList.toggle("panel-open", panels.some((one) => one.open));
  fit();
  if (floor()) drawTrial();
}

/** Tells the world how much of the screen it has for itself. */
function fit(): void {
  const open = panels.find((one) => one.open)?.root ?? null;
  // On a narrow screen, panels come up from the bottom.
  const [right, bottom] = !open ? [0, 0] : open.offsetLeft > 0 ? [innerWidth - open.offsetLeft, 0] : [0, innerHeight - open.offsetTop];
  world.setCovered(header.offsetTop + header.offsetHeight, right, bottom);
}

function goToPad(): void {
  if (!workshop) return;
  go(LAUNCH_PAD);
  lookInside(LAUNCH_PAD);
}

/** Shows what the last try did. Without one that's still about the files on disk, this tries them. */
function goToTry(): void {
  if (!workshop) return;
  if (!canFix(workshop.project)) return world.say({ text: "Trying a change only works for dbt on DuckDB so far." });
  if (needsTry(own())) {
    // It hasn't started yet, but it's on its way.
    if (asking) return void (expecting = "try");
    if (expecting || busy()) return world.say({ text: "One thing at a time. Press T again when this is done." });
    return void tryChange({ full_refresh: own().full_refresh });
  }
  const news = !seesTry();
  showFloor("try");
  openPanel(tryPanel, () => tryPanel.show());
  if (news) world.say(tryRemark(rig));
}

function tryChange(options: { full_refresh: boolean }): Promise<void> {
  asking = true;
  return expect("try", () => api.attempt(options).catch((error: Error) => {
    asking = false;
    throw error;
  }));
}

/** Does what you tried for real. Nobody throws rows away because of files that changed since then. */
const runTry = (full_refresh: boolean) => start(full_refresh ? { full_refresh, tried: rig.id } : {});

/** Runs back along the belts to where a problem starts, and takes you along. */
async function follow(id: string | null): Promise<void> {
  const here = floor();
  if (!here) return;
  if (!canFix(here.project)) return world.say({ text: "Finding out where a problem starts only works for dbt on DuckDB so far." });
  hideTrouble();
  const mine = (question = Symbol());
  const slow = setTimeout(() => {
    if (question === mine) world.say({ text: "Give me a moment. I'm looking where it comes from." }, 60, true);
  }, 700);
  const answer = await api.trail(id, place()).catch((error: Error) => error);
  clearTimeout(slow);
  // There can be something else on the floor by now, or on your mind.
  if (question !== mine) return;
  stopAsking();
  if (answer instanceof Error) return showTrouble(answer.message, false);
  if (!answer.trail) return world.say({ text: "Nothing is wrong here, as far as the last run knows." });
  const { trail } = answer;
  // You can't look at an attack at the same time.
  [found, watched] = [answer, null];
  openPanel(trailPanel, () => trailPanel.about(answer));
  const { project, states } = floor()!;
  world.setStates(states, plates());
  world.follow(pathOf(trail), trailText(trail, project.nodes.some((node) => node.id === trail.cause)));
  // What it would do about it is part of the answer, unless that takes long or someone is changing things already.
  const { prospects } = answer;
  if (prospects?.ideas.length && prospects.seconds <= QUICK && !trail.edited && !busy() && !isAbout(ideas, trail)) void think({ trail: problemOf(trail) }, "later");
}

/** Lets the gremlin try what it would do about something. */
function think(about: About, when: "now" | "later"): Promise<void> {
  return begin(async () => {
    curious = when;
    try {
      await api.think(about);
    } catch (error) {
      curious = null;
      throw error;
    }
  }, true);
}

/** Takes you to an idea: to the see-through machine, and to what it would do. */
function openIdea(id: string): void {
  const idea = ideas.ideas.find((one) => one.id === id);
  if (!idea) return;
  if (walked()?.id !== id) showFloor("workshop");
  go(idea.node);
  // From here on, the panel says it all.
  world.say({ text: "" }, 0);
  openPanel(ideaPanel, () => ideaPanel.about(id));
}

/** Shows the gremlin's ideas, one after another. The one at this machine comes first. */
function goToIdea(): void {
  if (!workshop) return;
  if (!canFix(workshop.project)) return world.say({ text: "I only have ideas for dbt on DuckDB so far." });
  if (ideas.stage === "trying") {
    curious = "now";
    return world.say({ text: "I'm still trying what I'd do. I'll show you as soon as I know what comes of it." });
  }
  const all = ideas.ideas;
  if (all.length) {
    const open = all.findIndex((idea) => idea === ideaPanel.idea);
    if (open >= 0 && all.length === 1) return ideaPanel.close();
    const here = open < 0 ? all.findIndex((idea) => idea.node === near) : open + 1;
    return openIdea(all[Math.max(0, here) % all.length]!.id);
  }
  if (found && seen() === "workshop") {
    if (isAbout(ideas, found.trail)) return world.say({ text: ideasText(ideas) });
    if (found.prospects?.ideas.length) return void think({ trail: problemOf(found.trail) }, "now");
    return world.say({ text: found.prospects?.notes[0] ?? UP_TO_YOU });
  }
  // Ideas are about the last run, so that's where this goes on, with the same problem. Without one on screen, that comes first.
  const problem = found && problemOf(found.trail);
  showFloor("workshop");
  if (problem) void follow(problem);
  else followHere();
}

/** Back from an idea to what it's about. */
function goBack(): void {
  const { about, problem } = ideas;
  if (!about) return;
  if ("attack" in about) {
    showFloor("workshop");
    go(about.attack.node);
    return lookInside(about.attack.node, "Attacks", about.attack.attack);
  }
  const known = found;
  if (known && seen() === "workshop" && isAbout(ideas, known.trail)) openPanel(trailPanel, () => trailPanel.about(known));
  else {
    showFloor("workshop");
    void follow(problem);
  }
}

/** Puts the factory as it is with this idea on the floor. */
function walkThrough(id: string): void {
  const idea = ideas.ideas.find((one) => one.id === id);
  if (!idea || !isLast(idea, stepOf(idea, kept), rig) || !attempt) return void expect("try", () => api.show(id));
  showFloor("try");
  world.say(floorRemark(), 14);
}

/** Puts an idea in the file that it's for. */
async function keep(id: string, cells: string[]): Promise<void> {
  const idea = ideas.ideas.find((one) => one.id === id);
  // What you filled in takes another try, and that one is yours.
  asking = cells.length > 0;
  try {
    await api.keep(id, cells);
  } catch (error) {
    asking = false;
    throw error;
  }
  wrote = Date.now();
  world.say({ text: `It's in ${idea?.patch.file ?? "the file"} now. ${cells.length ? "Let me see what that does." : "Run the factory to make it real."}` });
}

async function takeOut(id: string): Promise<void> {
  const file = kept.find((one) => one.id === id)?.file;
  wrote = Date.now();
  await api.takeOut(id);
  world.say({ text: `I took it out. ${file ?? "The file"} is what it was before.` });
}

function stopAsking(): void {
  if (!question) return;
  question = null;
  world.leaveTrail();
}

const canFollow = (here: Factory, node: ProjectNode) => leadsBack(here.project, node, here.states);
const canBreak = (here: Factory, node: ProjectNode) => attackable(here.project, node) && !busy() && (known(node.id) || seen() === "workshop");

/** What a key is about: the machine that you're at when the screen says so, or else the one that you're looking into. */
function meant(fits: (here: Factory, node: ProjectNode) => boolean): string | null {
  const here = floor();
  const node = here?.project.nodes.find((n) => n.id === near);
  return here && node && fits(here, node) ? node.id : (panel.open ?? near);
}

/** Follows the problem that you're at, or else whatever is wrong first. */
function followHere(): void {
  const here = floor();
  const id = meant(canFollow);
  const node = here?.project.nodes.find((n) => n.id === id);
  void follow(here && node && canFollow(here, node) ? node.id : null);
}

/** What the name plates say besides the number of rows. */
function plates(): Map<string, string> {
  if (found) return trailPlates(found.trail);
  return seesRelease() ? platesOf(pad) : seesTry() ? tryPlates(rig) : new Map();
}

/** Nobody is following anything any more. */
function forget(): void {
  question = found = null;
  trailPanel.close();
  world.leaveTrail();
}

function find(): void {
  const here = floor();
  if (!here) return;
  stopAsking();
  world.letGoOfKeys();
  finder.show(here.project, here.states);
}

function ask(): void {
  const here = floor();
  if (!here) return;
  const { project, states, run, trials } = here;
  if (seesRelease()) world.say(releaseRemark());
  else if (seesTry()) world.say(floorRemark());
  else {
    // When the factory works, it also talks about what the checks would miss, and about production.
    const works = !run.running && project.nodes.length > 0 && project.nodes.every((n) => ["good", "warning"].includes(healthOf(n, states[n.id])));
    const idea = works ? [null, openAttacks(project, trials), padRemark(pad, release?.run ?? null)][turn % 3] : null;
    world.say(idea ?? remark(project, states, run, works ? Math.floor(turn / 3) : turn));
  }
  turn++;
}

/** What came of a try, or of an idea. */
const floorRemark = (): Remark => (rig.idea === null ? tryRemark(rig) : walkRemark(ideas.ideas.find((idea) => idea.id === rig.idea) ?? null, rig));

/** The machines that keep the release from going out. */
const culprits = () => (release && pad.stage === "blocked" ? release.project.nodes.filter((n) => healthOf(n, release!.states[n.id]) === "bad") : []);

/** What's wrong with a release, where it's wrong, or else how it's doing. */
function releaseRemark(index = turn): Remark {
  const wrong = culprits();
  if (!wrong.length) return padRemark(pad, release?.run ?? null);
  const { text, node } = remark({ ...release!.project, nodes: wrong }, release!.states, release!.run, index, seesRelease());
  return { text: `This can't go to ${pad.target}. ${text}`, node: node && seesRelease() ? node : LAUNCH_PAD };
}

const start = (options: Parameters<typeof api.run>[0]) => begin(() => api.run(options), true);

/** `inFiles` says whether a change in the project's files can solve what goes wrong here. */
async function begin(what: () => Promise<unknown>, inFiles = false): Promise<void> {
  stopAsking();
  hideTrouble();
  try {
    await what();
  } catch (error) {
    showTrouble((error as Error).message, inFiles);
  }
}

const rehearse = (wish: Wish) => expect("release", () => api.rehearse(wish));

function expect(what: Where, ask: () => Promise<unknown>): Promise<void> {
  expecting = what;
  return begin(async () => {
    try {
      await ask();
    } catch (error) {
      expecting = null;
      throw error;
    }
  }, what === "try");
}

/** Puts the release on the floor, or the try, or the workshop. */
function showFloor(where: Where): void {
  // Whoever goes to look at something else doesn't want to be called back.
  if (where !== expecting) expecting = null;
  // What you wanted to see before can still be on its way.
  if (where === seen()) return void (wanted = where);
  changeFloor(() => (wanted = where));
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
  if (node && attackable(here.project, node)) return known(node.id) || seen() !== "workshop" || own ? lookInside(node.id, "Attacks") : void begin(() => api.attack(node.id), true);
  const raw = rawFor(here.project, id);
  if (raw) return world.say({ node: raw.id, text: `I only break raw data, like ${raw.name}. Come along!` });
  const comes = isDbtOnPostgres(here.project) && here.project.nodes.some((n) => n.kind === "source" && !isLeftOut(here.project, n));
  world.say({ text: own ? 'I only break raw data: what the steps with "from" in gremlin.yml bring in, and what\'s only made once. After a run, I know which tables that is.'
    : comes ? "I only break raw data, and that isn't here yet. Run the factory first." : "There's no raw data here that I could break a copy of." });
}

function watch(what: { node: string; attack: string } | null): void {
  if (what && found) {
    forget();
    world.setStates(floor()!.states, plates());
  }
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
  // Next to the panel about it, this would say the same thing twice.
  const idea = walked();
  banner.hidden = !report && (seesRelease() ? launchPanel.open : !seesTry() || (idea ? ideaPanel.open : tryPanel.open));
  banner.classList.toggle("of-release", !report && seesRelease());
  banner.classList.toggle("of-try", !report && seesTry() && !idea);
  banner.classList.toggle("of-idea", !report && idea !== null);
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
        back("Back to the workshop ", () => showFloor("workshop")),
      ),
    );
  } else if (idea) {
    swap(banner,
      h("p", {}, h("strong", {}, "This is only an idea."), rig.outdated ? ` It shows the factory with this: ${idea.what}. The files have changed since, so it can be different by now.` : ` It shows the factory after the next run with this: ${idea.what}. In the real one and in your files, nothing has changed.`),
      h("div", { class: "actions" },
        h("button", { onclick: () => openIdea(idea.id) }, "What it does ", h("kbd", {}, "I")),
        back("Back to the workshop ", () => showFloor("workshop")),
      ),
    );
  } else if (seesTry()) {
    swap(banner,
      h("p", {}, h("strong", {}, "This is only a try."), ` It shows the factory after the next run, with ${rig.outdated ? "the files as they were a moment ago" : "the files as they are now"}. In the real one, nothing has changed.`),
      h("div", { class: "actions" },
        h("button", { onclick: () => goToTry() }, rig.outdated ? "Try again " : "What it does ", h("kbd", {}, "T")),
        back("Back to the workshop ", () => showFloor("workshop")),
      ),
    );
  }
  return report;
}

async function startOrStop(): Promise<void> {
  if (busy()) return stop();
  if (walked()) return world.say({ text: "This is only an idea. Put it in the file first, and then a run makes it real." });
  // What you tried is also what you get, if that was good.
  if (!seesRelease()) return runTry(seesTry() && isReady(own()) && rig.full_refresh);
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
  if (node && canFollow(here!, node)) parts.push(h("button", { class: "prompt", onclick: () => follow(node.id) }, h("kbd", {}, "F"), "Find the cause"));
  if (node && ghosts().some((ghost) => ghost.node === node.id)) parts.push(h("button", { class: "prompt wonder", onclick: () => goToIdea() }, h("kbd", {}, "I"), "Look at the idea"));
  if (node && canBreak(here!, node)) {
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
    : seesRelease() || working(pad) ? `Release for ${pad.target} · ${STAGE_TEXT[pad.stage].toLowerCase()}`
    : ideas.stage === "trying" ? "The gremlin is trying an idea in a copy"
    : seesTry() || trying(rig) ? `${walked() ? "Idea" : "Try"} · ${trying(rig) ? tryState(rig).toLowerCase() : mood}` : `${machines} · ${mood}`;
  runButton.hidden = (seesRelease() || walked() !== null) && !busy();
  runButton.replaceChildren(busy() ? "Stop " : "Run the factory ", h("kbd", {}, "R"));
  padButton.dataset.health = padHealth(pad);
  const change = own();
  tryButton.hidden = !workshop || !canFix(workshop.project) || (change.stage === "empty" && !isEdited(workshop.project, workshop.states));
  tryButton.disabled = needsTry(change) && busy();
  tryButton.dataset.health = change.outdated ? "changed" : tryHealth(change);
  swap(tryButton, h("span", { class: "dot" }), h("span", {}, trying(change) ? "Trying the change " : needsTry(change) ? "Try the change " : "What the change does "), h("kbd", {}, "T"));
  const many = ideas.ideas.length;
  ideaButton.hidden = !many && ideas.stage !== "trying";
  const steps = ideas.ideas.map((idea) => stepOf(idea, kept));
  ideaButton.dataset.step = ideas.stage === "trying" ? "trying" : (["ready", "kept"] as const).find((step) => steps.includes(step)) ?? "old";
  swap(ideaButton, h("span", { class: "dot" }), h("span", {}, ideas.stage === "trying" ? "Trying an idea " : many === 1 ? "The gremlin's idea " : `${many} ideas `), h("kbd", {}, "I"));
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
  const project = workshop?.project ?? null;
  launchPanel.update({ pad, run, project, busy: busy(), shown: seesRelease(), broken: culprits() });
  tryPanel.update({ rig: own(), run: attempt?.run ?? null, project, busy: busy(), shown: seesTry() });
  drawIdeas();
}

/** The see-through machines. They're about the workshop, and an attack that you're watching isn't. */
const ghosts = () => (seen() === "workshop" && !watched ? ghostsOf(ideas, kept) : []);

function drawIdeas(): void {
  world.setGhosts(ghosts());
  trailPanel.update({ ideas, kept, busy: busy() });
  ideaPanel.update({ ideas, kept, rig, busy: busy(), shown: seesTry() });
}

function view(): View {
  return { ...floor()!, place: place(), busy: busy(), cargo: { workshop: [], release: pad.cargo, try: rig.items }[seen()], kept };
}

/** Everything, from the start. */
function drawFloor(): void {
  const here = floor();
  if (!here) return;
  const { project, states, run } = here;
  if (run.running) {
    watched = null;
    forget();
  }
  world.setMood(seen());
  world.setProject(project, states, plates());
  world.raid(run.running ? run.raid : null);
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
      ({ release, pad, try: attempt } = event);
      [rig, ideas, kept] = [event.rig ?? UNTRIED, event.ideas ?? NO_IDEAS, event.kept ?? []];
      if (!factoryAt(wanted)) wanted = "workshop";
    });
    // Whatever you asked for, this tab didn't hear how it went.
    if (expecting !== "try" || !trying(rig)) expecting = null;
    if (!trying(rig)) asking = false;
    else if (asking && rig.id) [yours, asking] = [rig.id, false];
    if (ideas.stage !== "trying") curious = null;
    onWorkshop(event.workshop);
    if (first && !["empty", "settled"].includes(pad.stage)) world.say(releaseRemark(0), 14);
    return;
  }
  if (event.type === "pad") return onPad(event.pad);
  if (event.type === "rig") return onRig(event.rig);
  if (event.type === "ideas") return onIdeas(event.ideas, event.kept);
  if (event.type === "snapshot") {
    const { floor: where, project, states, run, trials } = event;
    const now = { project, states, run, trials };
    if (where === "workshop") return onWorkshop(now);
    changeFloor(() => {
      if (where === "release") release = now;
      else if (rig.stage !== "empty") attempt = now;
    });
    return drawFloor();
  }
  const factory = factoryAt(event.floor);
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
  // Without contact, this tab can have missed a whole run.
  if (before && seen() === "workshop" && builtSince(before.states, states)) forget();
  drawFloor();
  if (started) hideTrouble();
  // It only talks about what you see.
  if (seen() !== "workshop") return;
  if (started) world.say(run.raid ? { node: run.raid, text: "Watch this." } : { text: "Here we go." }, 2.5);
  else if (finished && run.stopped) world.say({ text: run.raid ? "Stopped. The broken copy is gone." : "Stopped. Nothing half-built was left behind." });
  else if (finished && run.raid) world.say(raidRemark(project, run.raid, raidOf(trials[run.raid], run.raid_number)));
  else if (!before || finished || (edited && !justWrote())) {
    turn = 1;
    world.say(remark(project, states, run), before ? 8 : 14);
  }
}

/** An attack that you're watching belongs to the floor that you see it on, and so does a problem that you followed back. */
function changeFloor(change: () => void): void {
  const saw = floor() && [seen(), JSON.stringify(place())].join();
  change();
  if ((floor() && [seen(), JSON.stringify(place())].join()) === saw) return;
  watched = null;
  forget();
}

function onPad(now: Pad): void {
  const before = pad;
  const gone = now.stage === "empty" && before.stage !== "empty";
  changeFloor(() => {
    pad = now;
    // Whatever was on the launch pad before is gone.
    if (now.id !== before.id) release = null;
    if (gone && wanted === "release") wanted = "workshop";
    if (gone && expecting === "release") expecting = null;
    else if (now.id && now.id !== before.id && expecting === "release") [wanted, expecting] = ["release", null];
  });
  // What was done to production, here or in another tab.
  const news = now.last !== null && now.last.id !== before.last?.id ? now.last : null;
  const launched = gone && news !== null && news.what !== "undo";
  if (launched) world.launch();
  if (now.id !== before.id || gone) drawFloor();
  else {
    if (seesRelease()) {
      world.setStates(release!.states, plates());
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

function onIdeas(now: Ideas, files: Kept[]): void {
  const before = ideas;
  [ideas, kept] = [now, files];
  // A run throws them away, and then there's nothing to see any more.
  if (now.stage === "empty" && ideaPanel.open) ideaPanel.close();
  const here = floor();
  if (!here) return;
  panel.update(view());
  drawTrial();
  drawPad();
  drawHud();
  if (now.stage === before.stage || now.stage === "trying") return;
  const when = curious;
  curious = null;
  // When someone stopped it, or it didn't work out, that speaks for itself.
  if (now.stage === "empty") return;
  if (ideaPanel.open && !ideaPanel.idea) ideaPanel.close();
  if (when === "now" && now.ideas[0]) return openIdea(now.ideas[0].id);
  if (when) world.sayNext(ideasText(now));
  // Someone in a terminal can want to know as well.
  else if (now.ideas.length) world.say({ text: `Someone asked me about ${now.what}. ${ideasText(now)}` }, 12);
}

function onRig(now: Rig): void {
  const before = rig;
  const asked = expecting === "try";
  // You can go and look at something else, and it's still the change that you wanted to try.
  if (asking && now.id && now.id !== before.id) [yours, asking] = [now.id, false];
  // Someone in a terminal can try something as well, such as a coding agent. That doesn't change what you see.
  const mine = asked || asking || (now.id !== "" && now.id === yours) || seesTry() || tryPanel.open;
  changeFloor(() => {
    rig = now;
    if (now.id !== before.id || now.stage === "empty") attempt = null;
    if (now.stage === "empty" && wanted === "try") wanted = "workshop";
    if (now.id && asked && (now.id !== before.id || now.idea !== null)) wanted = "try";
  });
  if (now.id !== before.id || now.stage !== before.stage) drawFloor();
  else {
    if (seesTry()) drawTrial();
    drawPad();
    drawHud();
  }
  // An idea was tried before, so there's nothing to wait for. And once it's in a file, whoever did that knows.
  if (now.stage === "done" && ideas.ideas.some((idea) => idea.result?.id === now.id)) {
    if (asked && now.idea !== null) {
      expecting = null;
      drawFloor();
      world.say(floorRemark(), 14);
    }
    return;
  }
  if (now.stage === before.stage) return;
  if (now.stage === "empty") {
    if (trying(before)) {
      asking = false;
      leaveTry();
    }
    // An old one that goes away says nothing about what you asked for.
    const next = expecting;
    if (tryPanel.open) tryPanel.close();
    expecting = next;
    // When it didn't work out, the reason is on screen already. And after a run it speaks for itself.
    if (trying(before)) world.say({ text: "" }, 0);
    else if (!active() && !justWrote() && before.idea === null) world.say({ text: "The try is gone. Your files are the way you left them." });
    return;
  }
  if (now.stage !== "done") {
    if (now.stage === "building") world.say(mine ? tryRemark(now) : { text: "Someone is trying a change. I'll tell you what comes of it." }, 5);
    return;
  }
  if (asked) {
    expecting = null;
    openPanel(tryPanel, () => tryPanel.show());
  }
  const { text, node } = tryRemark(now);
  if (seesTry() && node) return world.say({ text, node }, 14);
  // On another floor, it would run to a machine that looks fine there.
  const isHere = seesTry() || tryPanel.open || (ideaPanel.idea !== null && keptOf(ideaPanel.idea, kept) !== null);
  const more = isHere ? "" : " Press T to look at it.";
  world.say({ text: `${mine ? "" : "Someone tried a change. "}${text}${more}` }, 14);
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
    if (panels.some((one) => one.open)) closePanels();
    else if (question) stopAsking();
    else if (watched) watch(null);
    else if (found) {
      forget();
      drawFloor();
    } else showFloor("workshop");
  } else if (e.code === "KeyL") {
    if (launchPanel.open) launchPanel.close();
    else goToPad();
  } else if (e.code === "KeyT") {
    if (tryPanel.open && !needsTry(own())) tryPanel.close();
    else goToTry();
  } else if (e.code === "KeyI") goToIdea();
  else if (e.code === "KeyF") followHere();
  else if (e.code === "KeyX") loose(meant(canBreak));
  else if (e.code === "KeyR") void startOrStop();
  else if (e.code === "KeyG") ask();
  else if (e.key === "+" || e.key === "=") world.zoomBy(0.8);
  else if (e.key === "-") world.zoomBy(1.25);
});
addEventListener("resize", cover);
// The banner and the buttons take more room at one moment than at another.
new ResizeObserver(fit).observe(header);
