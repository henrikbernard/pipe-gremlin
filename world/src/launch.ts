// What a release would do to production, in words, and what the launch pad shows of it.

import type { Cargo, Entry, Pad, Project, Run, Stage } from "./api";
import { count, rowsText } from "./flow";
import { isDbtOnPostgres, isOwnCode, progressIn, type Health, type Remark } from "./health";

/** Stands for the launch pad wherever a machine's id could be. Those always have a dot in them. */
export const LAUNCH_PAD = "launch pad";

export const EMPTY: Pad = {
  stage: "empty", id: "", target: "", from: null, full_refresh: false, no_attacks: false, file: "", fresh: false, live: null, problems: [], notes: [],
  cargo: [], also: [], others: [], attacks: 0, holes: [], until: null, waiting: null, last: null,
};

export const STAGE_TEXT: Record<Stage, string> = {
  empty: "Nothing on the launch pad",
  building: "Building it next to production",
  comparing: "Comparing it with production",
  attacking: "The gremlin is attacking it",
  ready: "Ready to go",
  settled: "Nothing new to send",
  blocked: "This can't go out",
  leaving: "On its way to production",
};

/** While one of these goes on, nothing else can start. */
export const working = (pad: Pad) => ["building", "comparing", "attacking", "leaving"].includes(pad.stage);

export function padHealth(pad: Pad): Health {
  if (working(pad)) return "working";
  if (pad.stage === "blocked") return "bad";
  return pad.stage === "ready" || pad.stage === "settled" ? "good" : "idle";
}

/** Tables are in "main" unless a project says otherwise, so that doesn't have to be said. */
export const shortName = (name: string) => name.replace(/^main\./, "");

/** Everything that isn't the same as in production. */
export const changed = (pad: Pad) => pad.cargo.filter((item) => item.change !== "same");

export const CHANGE_TEXT: Record<Cargo["change"], string> = { new: "New", changed: "Changes", shuffled: "Other order", same: "Stays the same", gone: "Goes away" };

/** How many rows there are, and how many there were when that's different. */
export function rowsOf({ change, before, after }: Cargo): string {
  if (change === "gone" && before !== null) return rowsText(before);
  if (after === null) return "";
  return before === null || before === after ? rowsText(after) : `${count(before)} → ${rowsText(after)}`;
}

export const inWords = (names: string[]) => (names.length < 2 ? names.join("") : `${names.slice(0, -1).join(", ")} and ${names.at(-1)}`);

/** The names of tables, or the first few of them. */
export function namesText(tables: string[]): string {
  const names = tables.map(shortName);
  return inWords(names.length > 4 ? [...names.slice(0, 3), `${count(names.length - 3)} more`] : names);
}

/** A name as one word in a shell, whatever is in it. */
export const shellWord = (text: string) => (/^[\p{L}\p{N}_.,:=@%+/-]+$/u.test(text) ? text : `'${text.replaceAll("'", "'\\''")}'`);

/** What gives a project a target for production, and where that goes. */
export function targetRecipe(project: Project): { code: string; where: string } {
  if (isOwnCode(project)) return { code: "targets:\n  prod: PROD_DB", where: "Add this to gremlin.yml, with the name of the setting that leads to production" };
  const name = project.name.replace(/[^A-Za-z0-9_]/g, "_");
  const setting = (what: string) => `"{{ env_var('PROD_${what}') }}"`;
  const output = (lines: string[]) => ["    prod:", ...lines.map((line) => `      ${line}`)].join("\n");
  if (!isDbtOnPostgres(project)) return { code: output(["type: duckdb", `path: ${name}_prod.duckdb`]), where: "Add this under \"outputs\" in profiles.yml, and come back" };
  return {
    code: output(["type: postgres", `host: ${setting("HOST")}`, "port: 5432", `user: ${setting("USER")}`, `password: ${setting("PASSWORD")}`, `dbname: ${name}`, "schema: analytics"]),
    where: "Add this under \"outputs\" in profiles.yml, with your own database and schema. The settings can go in .env",
  };
}

/** What's different about one table or view, one thing per line. */
export function differences(item: Cargo): string[] {
  const { before, after } = item;
  if (item.change === "same") {
    if (item.kind !== "view") return ["Production has exactly this already."];
    // Its rows come from somewhere else, and those can change.
    const rows = before !== null && after !== null && before !== after ? `It goes from ${count(before)} to ${rowsText(after)}, because of what it reads.` : "What it shows comes from what it reads.";
    return ["The query behind it stays the same.", rows];
  }
  if (item.change === "new") return [after === null ? "Production doesn't have this yet." : `Production doesn't have this yet. It gets ${rowsText(after)}.`];
  if (item.change === "shuffled") return ["The same rows, in another order."];
  if (item.change === "gone") return [`The new version throws this away${before === null ? "" : `, with ${rowsText(before)}`}. An undo brings it back.`];
  return changesIn(item);
}

/** What's different between two versions of the same table or view. */
export function changesIn(item: Cargo): string[] {
  const { before, after, arriving, leaving } = item;
  const columns = (list: { name: string }[]) => `${list.length === 1 ? "the column" : "the columns"} ${inWords(list.map((c) => c.name))}`;
  const lines: (string | false)[] = [
    before !== null && after !== null && before !== after && `It goes from ${count(before)} to ${rowsText(after)}.`,
    arriving !== null && leaving !== null && comings(arriving, leaving),
    item.added.length > 0 && `It gets ${columns(item.added)}.`,
    item.gone.length > 0 && `It loses ${columns(item.gone)}. Whatever reads that breaks.`,
    ...item.retyped.map(([name, was, becomes]) => `${name} was ${was} and becomes ${becomes}.`),
    item.values.length > 0 && `There are other values in ${inWords(item.values)}.`,
    item.lost.length > 0 && `It loses ${inWords(item.lost)}.`,
    item.tiny && "Nothing differs by more than a millionth.",
  ];
  const found = lines.filter((line) => line !== false);
  return found.length ? found : ["The query behind it is different."];
}

/** The rows that come and go. */
function comings(arriving: number, leaving: number): string | false {
  if (!leaving) return arriving > 0 && `It gets ${count(arriving)} new ${arriving === 1 ? "row" : "rows"}.`;
  if (!arriving) return `It loses ${rowsText(leaving)}.`;
  return `${rowsText(arriving)} ${arriving === 1 ? "is" : "are"} new, and ${rowsText(leaving)} ${leaving === 1 ? "goes" : "go"}. A row that changes counts as both.`;
}

/** What production gets, in one sentence. */
export function summary(pad: Pad): string {
  const many = (change: Cargo["change"][]) => pad.cargo.filter((item) => change.includes(item.change)).length;
  const [fresh, other, same, gone] = [many(["new"]), many(["changed", "shuffled"]), many(["same"]), many(["gone"])];
  if (!fresh && !other && !gone) return "No table or view changes.";
  const parts = [
    fresh ? `${count(fresh)} ${fresh === 1 ? "is" : "are"} new` : "",
    other ? `${count(other)} ${other === 1 ? "changes" : "change"}` : "",
    gone ? `${count(gone)} ${gone === 1 ? "goes" : "go"} away` : "",
    same ? `${count(same)} ${same === 1 ? "stays" : "stay"} the same` : "",
  ].filter(Boolean);
  return `Of ${count(pad.cargo.length)} ${pad.cargo.length === 1 ? "table or view" : "tables and views"}, ${inWords(parts)}.`;
}

/** Which program is in the way, if there is one. */
export const waitingText = (pad: Pad) => pad.waiting && `Waiting for ${pad.waiting}. If that takes too long, this stops and nothing changes.`;

/** How far a rehearsal is, in words. */
export function progressText(pad: Pad, run: Run | null): string {
  if (pad.stage === "building" && run?.running) return `${count(run.done)} of ${count(run.total)} steps`;
  if (pad.stage === "attacking" && run?.running) return progressIn(run);
  return "";
}

/** What stands on the launch pad. */
export interface Rocket {
  /** How much of the rocket there is, from 0 to 1. */
  built: number;
  health: Health;
  /** The machines whose tables go along. */
  cargo: string[];
  /** What it says on the name plate. */
  plate: string;
}

/** The rocket grows while the release is built. One that can't go out stays the way it got. */
export function rocketOn(pad: Pad, run: Run | null): Rocket {
  const done = run?.total ? run.done / run.total : 0;
  const reached = { empty: 0, building: 0.04 + done * 0.66, comparing: 0.76, attacking: 0.88, ready: 1, settled: 1, blocked: 0, leaving: 1 }[pad.stage];
  const stopped = pad.cargo.length ? 0.76 : 0.04 + (run && !run.raid ? done * 0.66 : 0);
  const words = {
    empty: "", building: progressText(pad, run) || "building", comparing: "comparing", attacking: "under attack",
    ready: "ready to go", settled: "nothing new", blocked: "can't go out", leaving: "on its way",
  }[pad.stage];
  return {
    built: pad.stage === "blocked" ? stopped : reached,
    health: padHealth(pad),
    cargo: changed(pad).map((item) => item.node),
    plate: words && `${pad.target} · ${words}`,
  };
}

/** What the name plates of the machines that change something say while you look at a release. */
export const platesOf = (pad: Pad) => new Map(changed(pad).map((item) => [item.node, plateOf(item)]));

export function plateOf(item: Cargo): string {
  const word = item.change === "changed" && item.before !== item.after ? "" : CHANGE_TEXT[item.change].toLowerCase();
  return [rowsOf(item), word].filter(Boolean).join(" · ");
}

/** What Gremlin did to production. */
export function lastText({ what, number, undoes, target }: Entry): string {
  return what === "undo" ? `Release ${undoes} is undone. ${target} is what it was before it.` : `Release ${number} is in ${target}.`;
}

/** What the gremlin has to say about the release. */
export function padRemark(pad: Pad, run: Run | null): Remark {
  const node = LAUNCH_PAD;
  const { target } = pad;
  switch (pad.stage) {
    case "empty":
      if (!pad.last) return { text: "Nothing is on the launch pad. Press L to take this factory to production.", node };
      return { text: `${lastText(pad.last)}${pad.last.what === "undo" ? "" : " If you don't like it, you can undo it here."}`, node };
    case "building":
    case "comparing": {
      const progress = progressText(pad, run);
      return { text: `${STAGE_TEXT[pad.stage]}. ${progress && `${progress} done. `}Nothing in ${target} changes yet.`, node };
    }
    case "attacking":
      return { text: `I'm trying to break it before anybody else does. ${progressText(pad, run)}.`, node };
    case "leaving":
      return { text: `It's on its way to ${target}.`, node };
    case "settled":
      return { text: `${target} already has this version and everything in it.`, node };
    case "blocked":
      return { text: `This can't go to ${target}. ${pad.problems[0] ?? ""}`.trim(), node };
    case "ready": {
      const holes = pad.holes.length;
      const broke = !pad.attacks ? "" : holes ? ` ${count(holes)} of my ${count(pad.attacks)} attacks got through.` : ` None of my ${count(pad.attacks)} attacks got through.`;
      return { text: `${summary(pad)}${broke} Look at it before you let it go.`, node };
    }
  }
}
