import "@fontsource/barlow/latin-400.css";
import "@fontsource/barlow/latin-600.css";
import "@fontsource/barlow-condensed/latin-600.css";
import "@fontsource/ibm-plex-mono/latin-400.css";
import "./styles.css";
import { api, enter, listen, type Project, type Run, type ServerEvent, type States } from "./api";
import { healthOf, problems, remark } from "./health";
import { h } from "./ui/dom";
import { Finder } from "./ui/finder";
import { miniMap } from "./ui/map";
import { Panel } from "./ui/panel";
import { World } from "./world";

const app = document.querySelector<HTMLElement>("#app")!;

let project: Project | null = null;
let states: States = {};
let run: Run = { running: false, total: 0, done: 0, stopped: false, ms: 0 };
let near: string | null = null;
let turn = 0;

const stage = h("div", { class: "stage" });
const projectName = h("h1");
const summary = h("p", { class: "summary" });
const notices = h("details", { class: "notices" });
const runButton = h("button", { class: "primary", onclick: () => startOrStop() });
const findButton = h("button", { onclick: () => find() }, "Find ", h("kbd", {}, "/"));
const askButton = h("button", { onclick: () => ask() }, "Ask the gremlin ", h("kbd", {}, "G"));
const progress = h("progress", { "aria-label": "Progress of this run", hidden: true });
const prompt = h("button", { class: "prompt", onclick: () => near && lookInside(near) });
const trouble = h("div", { class: "trouble", role: "alert", hidden: true });
const lost = h("div", { class: "trouble", role: "alert", hidden: true }, "Lost contact with Gremlin. Is it still running in the terminal?");
const keys = h("p", { class: "keys" },
  ...([["W A S D", "walk"], ["Shift", "run"], ["E", "look inside"], ["Drag", "turn"], ["Scroll", "zoom"]] as const).flatMap(([key, what]) => [h("kbd", {}, key), `${what} `]));

const panel = new Panel({
  onRun: (node, options) => start({ node, ...options }),
  onTravel: (id) => {
    world.travel(id);
    lookInside(id);
  },
  onClose: () => cover(),
});
const finder = new Finder((id) => {
  world.travel(id);
  if (panel.open) panel.show(id);
});

const world = createWorld();

app.replaceChildren(
  stage,
  h("header", { class: "hud top" },
    h("div", { class: "plate project" }, projectName, summary, notices),
    h("div", { class: "buttons" }, progress, runButton, askButton, findButton),
  ),
  h("footer", { class: "hud bottom" }, keys, prompt, miniMap(world)),
  h("div", { class: "alerts" }, lost, trouble),
  panel.root,
  finder.root,
);

function createWorld(): World {
  try {
    return new World(stage, {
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

function lookInside(id: string): void {
  panel.show(id);
  cover();
}

function cover(): void {
  document.body.classList.toggle("panel-open", panel.open !== null);
  world.setCovered(panel.open ? panel.root.offsetWidth : 0);
}

function find(): void {
  if (!project) return;
  world.release();
  finder.show(project, states);
}

function ask(): void {
  if (!project) return;
  world.say(remark(project, states, run, turn++));
}

async function start(options: Parameters<typeof api.run>[0]): Promise<void> {
  hideTrouble();
  try {
    await api.run(options);
  } catch (error) {
    showTrouble((error as Error).message);
  }
}

async function startOrStop(): Promise<void> {
  if (!run.running) return start({});
  runButton.disabled = true;
  try {
    await api.stop();
  } catch (error) {
    showTrouble((error as Error).message);
  }
  runButton.disabled = false;
}

function showTrouble(message: string): void {
  trouble.replaceChildren(h("span", {}, message), h("button", { class: "plain", "aria-label": "Close message", onclick: hideTrouble }, "✕"));
  trouble.hidden = false;
}

function hideTrouble(): void {
  trouble.hidden = true;
}

function drawPrompt(): void {
  const node = project?.nodes.find((n) => n.id === near);
  prompt.hidden = !node;
  if (node) prompt.replaceChildren(h("kbd", {}, "E"), `Look inside ${node.name}`);
}

function drawHud(): void {
  if (!project) return;
  document.title = `${project.name} · Pipe Gremlin`;
  projectName.textContent = project.name;
  const broken = problems(project, states).length;
  const machines = project.nodes.length === 1 ? "1 machine" : `${project.nodes.length} machines`;
  const left = project.nodes.filter((n) => states[n.id]?.status !== "built").length;
  const unchecked = project.nodes.filter((n) => healthOf(n, states[n.id]) === "unchecked").length;
  const mood = broken ? `${broken} need${broken === 1 ? "s" : ""} attention`
    : left === project.nodes.length ? "nothing built yet"
    : left ? `${left} to build`
    : unchecked ? `${unchecked} not checked yet` : "all working";
  summary.textContent = `${machines} · ${mood}`;
  runButton.replaceChildren(run.running ? "Stop " : "Run the factory ", h("kbd", {}, "R"));
  progress.hidden = !run.running;
  progress.max = Math.max(1, run.total);
  progress.value = run.done;
  notices.hidden = project.notices.length === 0;
  if (!notices.hidden) {
    const count = project.notices.length;
    notices.replaceChildren(h("summary", {}, `${count} thing${count === 1 ? "" : "s"} Gremlin can't use yet`), h("ul", {}, ...project.notices.map((n) => h("li", {}, n))));
  }
  drawPrompt();
}

const refused = (message: string) => app.replaceChildren(h("p", { class: "opening" }, message));
// Pasting a new link into this tab only changes what's after the #, which doesn't reload the page.
addEventListener("hashchange", () => location.reload());
enter()
  .then(() => listen(onEvent, (connected) => (lost.hidden = connected)))
  .then(() => refused("Open the full link that Gremlin printed in the terminal. It changes every time Gremlin starts."))
  .catch((error: Error) => refused(error.message));

function onEvent(event: ServerEvent): void {
  if (event.type === "trouble") return showTrouble(event.message);
  if (event.type === "run") {
    run = event.run;
    return drawHud();
  }
  if (event.type === "node") {
    states = { ...states, [event.id]: event.state };
    scheduleStates();
    return;
  }
  const first = project === null;
  const finished = run.running && !event.run.running;
  const edited = !first && !finished && !event.run.running;
  const started = !run.running && event.run.running;
  ({ project, states, run } = event);
  world.setProject(project, states);
  panel.update(project, states, run.running);
  drawHud();
  if (edited) hideTrouble();
  if (started) world.say({ text: "Here we go." }, 2.5);
  else if (finished && run.stopped) world.say({ text: "Stopped. Nothing half-built was left behind." });
  else if (first || finished || edited) {
    turn = 1;
    world.say(remark(project, states, run), first ? 14 : 8);
  }
}

/** Many machines can change in the same moment. Drawing once per frame is enough. */
let scheduled = false;
function scheduleStates(): void {
  if (scheduled) return;
  scheduled = true;
  requestAnimationFrame(() => {
    scheduled = false;
    world.setStates(states);
    panel.update(project!, states, run.running);
    drawHud();
  });
}

addEventListener("keydown", (e) => {
  if (e.target instanceof HTMLInputElement || finder.root.open) return;
  if ((e.ctrlKey || e.metaKey) && e.code === "KeyK") {
    e.preventDefault();
    return find();
  }
  if (e.ctrlKey || e.metaKey || e.altKey || e.repeat) return;
  if (e.key === "/") {
    e.preventDefault();
    find();
  } else if (e.code === "KeyE" && near) {
    if (panel.open === near) panel.close();
    else lookInside(near);
  } else if (e.code === "Escape") panel.close();
  else if (e.code === "KeyR") void startOrStop();
  else if (e.code === "KeyG") ask();
  else if (e.key === "+" || e.key === "=") world.zoomBy(0.8);
  else if (e.key === "-") world.zoomBy(1.25);
});
addEventListener("resize", cover);
