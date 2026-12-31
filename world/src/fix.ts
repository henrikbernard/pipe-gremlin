// Fixing something: where a problem starts, what came of trying a change, and how to say that.

import type { Fault, Item, Light, Project, ProjectNode, Rig, States, Stop, Trail } from "./api";
import { count, rowsText } from "./flow";
import { canFix, healthOf, type Health, type Remark } from "./health";
import { CHANGE_TEXT, changesIn, inWords, plateOf, rowsOf } from "./launch";

export const UNTRIED: Rig = {
  stage: "empty", id: "", full_refresh: false, edits: [], verdict: null, said: [], faults: [], lights: [], items: [], same: 0, outlets: [],
  tally: { passed: 0, failed: 0, warned: 0, open: 0 }, notes: [], outdated: false, until: null, lasting: [], idea: null,
};

/** Whether a problem at this machine can be followed back to where it starts. */
export function leadsBack(project: Project, node: ProjectNode, states: States): boolean {
  return canFix(project) && ["bad", "warning", "blocked"].includes(healthOf(node, states[node.id]));
}

/** Whether the next run does something new, for as far as the machines show it. Someone edited the project, or the last run left something out. */
export function isEdited({ nodes }: Project, states: States): boolean {
  const isFresh = (node: ProjectNode) => {
    const state = states[node.id];
    const waits = state?.status === "built" && node.checks.some((check) => (state.checks[check.id]?.status ?? "waiting") === "waiting");
    return waits || ["new", "changed"].includes(state?.status ?? "new");
  };
  return nodes.some((node) => states[node.id]?.rows != null) && nodes.some(isFresh);
}

/** Whether something was built in the meantime. Then a trail is about an earlier run. */
export function builtSince(before: States, now: States): boolean {
  return Object.entries(now).some(([id, { finished_at }]) => before[id] !== undefined && finished_at !== null && finished_at !== before[id].finished_at);
}

/** How much of what's wrong is in this machine. */
export function rowsAt({ rows, total, at_least }: Stop): string {
  if (rows === null) return "";
  return (at_least ? "at least " : "") + (total === null ? rowsText(rows) : `${count(rows)} of ${rowsText(total)}`);
}

/** The name of the machine where a trail ends. */
export const causeName = ({ stops, lacks, cause }: Trail) => [...stops, ...lacks].find((stop) => stop.node === cause)?.name ?? cause;

/** The machines on the way back, up to the cause. When that's something that's missing, the way goes on along the machines that don't have it. */
export function pathOf({ stops, lacks, cause }: Trail): string[] {
  const [came, missing] = [stops, lacks].map((way) => way.map((stop) => stop.node)) as [string[], string[]];
  const upTo = (way: string[]) => way.slice(0, way.lastIndexOf(cause) + 1);
  const ids = came.includes(cause) ? upTo(came) : missing.includes(cause) ? [...came, ...upTo(missing)] : [...came, cause];
  return ids.filter((id, i) => id !== ids[i - 1]);
}

/** What the name plates along a trail say. */
export function trailPlates(trail: Trail): Map<string, string> {
  const here = (node: string) => (trail.found && node === trail.cause ? "starts here" : "");
  const plate = (stop: Stop, words: string) => [stop.node, [words, here(stop.node)].filter(Boolean).join(" · ")] as const;
  // A machine can be on the way twice, with different columns. The one closest to the cause counts.
  return new Map([...trail.lacks.map((stop) => plate(stop, "doesn't have it")), ...trail.stops.map((stop) => plate(stop, rowsAt(stop)))]);
}

/** What the gremlin says at the end of the trail. The rest is in the panel. Someone can have taken out the cause since the last run. */
export function trailText(trail: Trail, isThere = true): string {
  const { found, said } = trail;
  const end = isThere ? (found ? "Here's where it starts." : "This is as far as I can follow it.")
    : `${found ? "It starts at" : "I can follow it back to"} ${causeName(trail)}, and that isn't on the map any more.`;
  return [end, said[1] ?? said[0]].filter(Boolean).join(" ");
}

/** While this goes on, nothing else can start. */
export const trying = (rig: Rig) => rig.stage === "building" || rig.stage === "comparing";

/** Whether the next run ends well with this change, with checks that are at least as good as before. */
export const isGood = (rig: Rig) => rig.verdict !== null && ["same", "fixed", "fine"].includes(rig.verdict);

/** Whether a run does now what the try did, and that's good. */
export const isReady = (rig: Rig) => isGood(rig) && !rig.outdated;

/** Whether it takes another try to know what the files on disk do. */
export const needsTry = (rig: Rig) => rig.stage === "empty" || (rig.stage === "done" && rig.outdated);

export function tryHealth(rig: Rig): Health {
  if (trying(rig)) return "working";
  return rig.verdict === null ? "idle" : isGood(rig) ? "good" : rig.verdict === "weaker" ? "warning" : "bad";
}

export function tryState(rig: Rig): string {
  return { empty: "Nobody has tried anything", building: "Building it next to the workshop", comparing: "Comparing it with the last run", done: tallyText(rig) }[rig.stage];
}

function tallyText({ tally: { passed, failed, warned, open } }: Rig): string {
  if (!passed && !failed && !warned && !open) return "This project has no checks";
  const part = (n: number, one: string, many: string) => (n ? `${count(n)} ${n === 1 ? one : many}` : "");
  return [
    part(passed, "check passes", "checks pass") || "No check passes", part(failed, "fails", "fail"),
    part(warned, "only warns", "only warn"), open ? `${count(open)} couldn't look` : "",
  ].filter(Boolean).join(", ");
}

const badRows = (n: number) => (n === 1 ? "1 bad row" : `${count(n)} bad rows`);
const capital = (text: string) => text.charAt(0).toUpperCase() + text.slice(1);

/** Whether a check couldn't look before, because something in front of it was wrong or because only dbt could do it. */
const waited = ({ was }: Light) => was?.status === "waiting" || was?.status === "running" || (was?.status === "error" && !was.stops);

/** What a change does to one check, in the same words as in the terminal. */
export function lightText(light: Light): string {
  const { turn, was, now, missed, allows, elsewhere, unsure } = light;
  const [passed, failed] = [now?.status === "passed", now?.status === "failed"];
  const finds = passed ? "finds nothing" : now?.status === "error" ? "can't run" : now?.failures != null ? `finds ${badRows(now.failures)}` : "can't look";
  const warns = failed && !now?.stops ? ", but only warns" : "";
  // Whether that's why it's fine now, nobody knows.
  const wider = allows.length ? `. It also allows ${inWords(allows)} now` : unsure ? ". But I can't tell whether it finds as much as before" : "";
  switch (turn) {
    case "fixed":
      return `Found ${was?.failures != null ? badRows(was.failures) : "something wrong"}, and now it's fine${wider}`;
    case "back":
      return "Couldn't look, and now it's fine";
    case "new":
      return `Is new, and ${passed ? "it's fine" : finds}${warns}`;
    case "changed":
      return `Isn't the same check any more, and ${passed ? "it's fine" : finds}${wider}`;
    case "broken":
      return `Was fine, and now it ${finds}${warns}`;
    case "still":
      if (elsewhere) return `${capital(finds)} now${warns}, also without the change${wider}`;
      return (waited(light) ? `Couldn't look before, and now it ${finds}${warns}` : `Still ${finds}${warns}`) + wider;
    case "gone":
      return missed ? `Is gone. It would still find ${badRows(missed)}` : "Is gone";
    case "weaker":
      if (missed && missed > (now?.failures ?? 0)) return `${capital(finds)}${warns}. Before the change, it would find ${badRows(missed)}`;
      return failed ? `${capital(finds)}, but only warns now` : passed ? "Would only warn now" : capital(finds);
  }
}

export function lightStatus({ turn, now }: Light): "passed" | "failed" | "warned" {
  if (turn === "fixed" || turn === "back") return "passed";
  if (now?.stops || turn === "gone" || turn === "weaker") return "failed";
  return now?.status === "passed" ? "passed" : "warned";
}

const LIGHT_TEXT: Record<Light["turn"], string> = {
  fixed: "Fixed", back: "Fine again", new: "New", broken: "Broken", still: "Still wrong", gone: "Gone", weaker: "Weaker", changed: "Changed",
};

/** The same in a word or two. */
export const lightHead = (light: Light) => (light.turn === "still" && (light.elsewhere || waited(light)) ? "Wrong now" : LIGHT_TEXT[light.turn]);

/** What's wrong with a machine that can't be built. */
export function faultText(fault: Fault): string {
  if (fault.elsewhere) return "Can't be built now, also without the change";
  return fault.new || fault.waited ? "Can't be built" : "Still can't be built";
}

/** What a change does to one table or view, one thing per line. */
export function itemLines(item: Item): string[] {
  const { before, after, change, back, stuck } = item;
  if (stuck !== null) return ["The last run built this, and with the change that doesn't work any more."];
  if (back) return [`The last run didn't get as far as this.${after === null ? "" : ` Now it has ${rowsText(after)}.`}`];
  if (change === "new") return [`This is new.${after === null ? "" : ` It gets ${rowsText(after)}.`}`];
  if (change === "gone") return [`Nothing makes this any more.${before === null ? "" : ` It had ${rowsText(before)}.`}`];
  if (change === "shuffled") return ["The same rows, in another order."];
  return changesIn(item);
}

/** The same in a few words. */
export function itemHead(item: Item): string {
  if (item.stuck !== null) return "Not built any more";
  const what = item.back ? "Built again" : item.change === "changed" ? "" : CHANGE_TEXT[item.change];
  return [what, rowsOf(item)].filter(Boolean).join(" · ");
}

/** What the name plates of the machines that change say while you look at a try. */
export function tryPlates(rig: Rig): Map<string, string> {
  const plate = (item: Item) => (item.stuck !== null ? "not built any more" : item.back ? [rowsOf(item), "built again"].filter(Boolean).join(" · ") : plateOf(item));
  return new Map(rig.items.map((item) => [item.node, plate(item)]));
}

export const NEWS_TEXT: Record<Rig["outlets"][number]["news"], string> = {
  other: "gets other data", back: "gets new data again", stuck: "doesn't get any new data",
};

/** What the gremlin says about a try. It goes to where something's wrong, or else to the first thing that's different. */
export function tryRemark(rig: Rig): Remark {
  if (rig.stage === "building") return { text: "I'm building it next to the workshop. In there, nothing changes." };
  if (rig.stage === "comparing") return { text: "Now I'm comparing it with the last run." };
  if (rig.stage === "empty") return { text: "Nobody has tried anything. Change a file, and press T to see what that does before you run it." };
  const { faults, lights, items } = rig;
  const places = [
    ...faults.filter((fault) => fault.new), ...faults,
    ...lights.filter(({ turn, now }) => turn === "broken" && now?.stops), ...lights.filter(({ turn, now }) => now?.stops || turn === "gone" || turn === "weaker"),
    // These only warn, but nobody has heard that yet.
    ...lights.filter(({ turn, now }) => (turn === "broken" || turn === "new") && now?.status !== "passed"),
    ...lights.filter(({ turn }) => turn === "fixed"), ...lights.filter(({ turn }) => turn === "changed"), ...items,
  ];
  // What goes away isn't on the map any more.
  const gone = new Set(items.filter((item) => item.change === "gone").map((item) => item.node));
  const node = places.find((place) => !gone.has(place.node))?.node;
  return node ? { text: rig.said.join(" "), node } : { text: rig.said.join(" ") };
}
