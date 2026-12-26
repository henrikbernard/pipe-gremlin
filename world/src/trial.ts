// What the factory looks like while a copy of its raw data is broken, and what the gremlin says about it.

import type { Alarm, Attack, CheckState, Fate, Outcome, Project, ProjectNode, Report, Trial, Trials, Unclear } from "./api";
import { count, flowOf, rowsText, type Flow } from "./flow";
import { checkText, isOwnCode, type Health, type Remark } from "./health";

/** What came of an attack, also when nobody can say. */
export type Result = Outcome | "unclear" | "untried";

/** The worst first. */
const RESULTS: Result[] = ["missed", "too_late", "unclear", "caught", "harmless", "untried"];

export const RESULT_TEXT: Record<Result, string> = {
  missed: "Nobody noticed",
  too_late: "Noticed too late",
  unclear: "Not clear",
  caught: "Caught",
  harmless: "Harmless",
  untried: "Not tried yet",
};

/** Only raw data comes from outside, and breaking it only shows something if it's used. */
export function attackable(project: Project, node: ProjectNode): boolean {
  return node.breakable && !node.error && project.nodes.some((n) => n.parents.includes(node.id));
}

/** What went off at this machine. A step that stops with an error goes for everything that it makes. */
function alarmAt(node: ProjectNode, report: Report): Alarm | undefined {
  const mine = report.alarms.filter((a) => a.node === node.id || (a.step !== null && node.makers.some((maker) => maker.step === a.step)));
  return mine.find((a) => a.stops) ?? mine[0];
}

/** The machines after the raw table that this trial can't say anything about. The notes say why. */
export function unseenIn(nodes: ProjectNode[], report: Report): Set<string> {
  const after = new Set([report.node]);
  // Parents come first.
  for (const node of nodes) if (node.parents.some((id) => after.has(id))) after.add(node.id);
  // An ephemeral model is only a piece of SQL inside the others, and one with an error doesn't work in a trial either.
  return new Set(nodes.filter((n) => after.has(n.id) && !report.nodes[n.id] && n.kind !== "ephemeral" && !n.error).map((n) => n.id));
}

const NONE: ReadonlySet<string> = new Set();

/** How a machine is doing in this trial. Null when the attack doesn't change anything about it. */
export function healthIn(node: ProjectNode, report: Report, unseen = NONE): Health | null {
  if (alarmAt(node, report)?.stops) return "bad";
  if (unseen.has(node.id)) return "idle";
  const state = report.nodes[node.id]?.state;
  return state === "broken" ? "tainted" : state === "held" ? "blocked" : null;
}

/** What a check says in this trial, or null when it says the same as always. */
export function checkIn(node: string, check: string, report: Report): Pick<CheckState, "status" | "stops"> | null {
  const alarm = report.alarms.find((a) => a.node === node && a.check === check);
  if (alarm) return { status: "failed", stops: alarm.stops };
  const waits = report.nodes[node]?.state === "held" || report.waiting.some(([where, what]) => where === node && what === check);
  return waits ? { status: "waiting", stops: false } : null;
}

/** What a belt carries in this trial, or null when that's the same as always. */
export function beltIn(from: string, to: string, report: Report, unseen = NONE): { flow: Flow | null } | null {
  const [fate, next] = [report.nodes[from], report.nodes[to]];
  if (unseen.has(from) || unseen.has(to)) return { flow: null };
  // Nothing passes to a machine that wasn't rebuilt. A dashboard reads the table all the same.
  if (next?.state === "held") return { flow: null };
  // Whatever wasn't part of the trial goes on as it was.
  if (!next || fate?.state !== "broken") return null;
  return { flow: fate.readable ? flowOf(fate.rows) : null };
}

/** False when there was nothing to break, so the trial never happened. */
export const happened = (report: Report) => Object.keys(report.nodes).length > 0;

/** How many rows a machine has in this trial, and had before if that's different. */
export function rowsIn(fate: Fate): string {
  if (!fate.readable) return "only errors";
  if (fate.rows === null) return "";
  return fate.before === null || fate.before === fate.rows ? rowsText(fate.rows) : `${count(fate.before)} → ${rowsText(fate.rows)}`;
}

/** What this trial did to one machine, in words. Null when it has nothing to do with it. */
export function fateText(project: Project, node: ProjectNode, report: Report): string | null {
  const alarm = alarmAt(node, report);
  const left = report.nodes[node.id]?.state;
  if (alarm?.step) {
    const then = left === "held" && node.kind !== "step" ? ", so this still has its last good data"
      : left !== "broken" ? "" : alarm.changed.includes(node.id) ? ". By then it had already changed this" : ", but this shows broken data all the same";
    return `the step ${alarm.step} stopped with an error${then}.`;
  }
  if (alarm && refused(node, alarm)) return "Postgres wouldn't take it, so nothing after it ran.";
  if (alarm && !alarm.check) return node.kind === "step" ? "it stopped with an error." : "it can't be built any more, so nothing after it was rebuilt.";
  if (alarm) return `${alarmText(project, alarm)} went off${alarm.stops ? ", so nothing after it was rebuilt." : ", but only as a warning."}`;
  const fate = report.nodes[node.id];
  if (!fate && unseenIn(project.nodes, report).has(node.id)) return `the gremlin can't tell what happened here. The notes below the attacks on ${nameOf(project, report.node)} say why.`;
  if (!fate) return null;
  if (node.kind === "step") return UNSEEN[fate.state];
  if (node.id === report.node) return `the gremlin broke ${count(report.broken)} of its ${rowsText(report.total)}.`;
  if (fate.state === "clean") return "nothing changed here.";
  if (fate.state === "held") return "it wasn't rebuilt, so it still has its last good data.";
  if (node.kind === "exposure") return `it shows broken data from ${listNames(project, node.parents.filter((p) => report.nodes[p]?.state === "broken"))}.`;
  if (!fate.readable) return "it only gives errors now.";
  if (fate.before !== fate.rows) return `it has ${rowsText(fate.rows ?? 0)} instead of ${count(fate.before ?? 0)}, and nobody stopped it.`;
  const columns = fate.columns.length > 3 ? [...fate.columns.slice(0, 2), "more"] : fate.columns;
  return `${columns.length ? inWords(columns) : "its rows"} changed, and nobody stopped it.`;
}

/** The raw data that a machine is made from, or any raw data when it isn't made from anything. */
export function rawFor(project: Project, id: string | null): ProjectNode | null {
  const byId = new Map(project.nodes.map((n) => [n.id, n]));
  const line = id ? [id] : [];
  for (const next of line) {
    const node = byId.get(next);
    if (node && attackable(project, node)) return node;
    for (const parent of node?.parents ?? []) if (!line.includes(parent)) line.push(parent);
  }
  return project.nodes.find((n) => attackable(project, n)) ?? null;
}

/** What there is to say about a step that makes no table. */
const UNSEEN: Record<Fate["state"], string> = {
  clean: "it ran, and nothing was different for it.",
  broken: "it worked with broken data. It makes no table, so nobody can see what it did with that.",
  held: "it didn't run.",
};

/** Whether Postgres itself said no to the raw data. On DuckDB, the gremlin never delivers any. */
const refused = (node: ProjectNode, alarm: Alarm) => !alarm.check && !alarm.step && node.breakable && node.makers.length > 0;

const nameOf = (project: Project, id: string) => project.nodes.find((n) => n.id === id)?.name ?? id;

const inWords = (names: string[]) => (names.length < 2 ? names.join("") : `${names.slice(0, -1).join(", ")} and ${names.at(-1)}`);
export const listNames = (project: Project, ids: string[]) => inWords(ids.map((id) => nameOf(project, id)));

export function alarmText(project: Project, alarm: Alarm): string {
  const node = project.nodes.find((n) => n.id === alarm.node);
  const check = node?.checks.find((c) => c.id === alarm.check);
  const name = nameOf(project, alarm.node);
  if (alarm.step) return `the step ${alarm.step} stopped with an error`;
  if (node && refused(node, alarm)) return "Postgres wouldn't take it";
  if (!alarm.check) return `${name} ${node?.kind === "step" ? "stopped with an error" : "can't be built"}`;
  return `"${check ? checkText(check) : alarm.check}" on ${name}`;
}

/** What went wrong, in the words of whatever stopped. */
export function troubleIn(report: Report): string | null {
  const said = (report.alarms.find((a) => a.stops && a.message) ?? report.alarms.find((a) => a.message))?.message;
  return said ? fromReason(said) : null;
}

/** What a program said, from the line with the reason on. */
export function fromReason(said: string): string {
  const lines = said.split("\n");
  // Postgres says it first, and then what else goes wrong because of it. Python says it after everything that led to it.
  const first = lines.findIndex((line) => /\b(ERROR|FATAL|PANIC): /.test(line));
  const start = first >= 0 ? first : lines.findLastIndex((line) => /^[\w.]*(Error|Exception|errors\.\w+)(:|$)/.test(line));
  return lines.slice(Math.max(0, start)).join("\n");
}

export function verdictText(project: Project, report: Report): string {
  const unseen = project.nodes.filter((n) => n.kind === "step" && report.nodes[n.id]?.state === "broken").map((n) => n.name);
  const also = unseen.length ? ` ${inWords(unseen)} worked with the broken data as well, and nobody can see what came of that.` : "";
  return outcomeText(project, report) + also;
}

function outcomeText(project: Project, report: Report): string {
  const [first] = report.alarms;
  const more = report.alarms.length - 1;
  const others = first?.check ? ` and ${more} more` : `, and ${more} more ${more === 1 ? "thing" : "things"} went wrong`;
  const who = first ? `${alarmText(project, first)}${more > 0 ? others : ""}` : "";
  // Where people get to see it, and where they don't get to see anything any more.
  const failing = report.reached.filter((id) => report.nodes[id]?.readable === false);
  const where = listNames(project, report.reached.filter((id) => !failing.includes(id)));
  const errors = failing.length ? `${listNames(project, failing)} only ${failing.length === 1 ? "gives" : "give"} errors now` : "";
  const and = where && errors ? ", and " : "";
  // People may look at something before the end of the line as well.
  const far = listNames(project, report.far);
  switch (report.outcome) {
    case "caught":
      return `${first?.check ? "Noticed by" : "Noticed, because"} ${who}${far && `, but it did get to ${far}`}.`;
    case "too_late":
      return `${first?.check ? "Noticed by" : "Noticed, because"} ${who}. ${where ? `By then it was already in ${where}` : "But "}${and}${errors}.`;
    case "missed":
      return `No check noticed, and ${where && `it's in ${where}`}${and}${errors}.`;
    case "harmless":
      if (!happened(report)) return "There was nothing to break.";
      return far ? `It got no further than ${far}.` : "Nothing that's made from it changed.";
  }
}

function tally(reports: Report[]): Record<Outcome, number> {
  const total = { missed: 0, too_late: 0, caught: 0, harmless: 0 };
  for (const report of reports) total[report.outcome]++;
  return total;
}

/** One thing that the gremlin could do, and what came of it. */
export interface Try {
  attack: Attack;
  result: Result;
  report: Report | null;
  unclear: Unclear | null;
}

export function triesOf(attacks: Attack[], trial?: Trial): Try[] {
  return attacks.map((attack) => {
    const report = trial?.reports.find((r) => r.id === attack.id) ?? null;
    const unclear = trial?.unclear.find((u) => u.id === attack.id) ?? null;
    return { attack, report, unclear, result: report?.outcome ?? (unclear ? "unclear" : "untried") };
  });
}

/** The worst first. */
export function sorted(tries: Try[]): Try[] {
  return [...tries].sort((a, b) => RESULTS.indexOf(a.result) - RESULTS.indexOf(b.result));
}

/** What came of one time that the gremlin was let loose. */
export type Raid = Pick<Trial, "reports" | "unclear">;

export function raidOf(trial: Trial | undefined, number: number): Raid {
  const mine = (one: { raid: number }) => one.raid === number;
  return { reports: (trial?.reports ?? []).filter(mine), unclear: (trial?.unclear ?? []).filter(mine) };
}

/** What the gremlin has to say when it's done with a table. */
export function raidRemark(project: Project, node: string, { reports, unclear }: Raid): Remark {
  const all = reports.length + unclear.length;
  const [only, lost] = [reports[0], unclear[0]];
  if (!all) return { text: "I didn't get to break anything.", node };
  if (all === 1) return { text: only ? `${only.text}. ${verdictText(project, only)}` : `${lost!.text}. I can't tell what came of that. ${lost!.why}`, node };
  const { missed, too_late, caught } = tally(reports);
  const broke = `I broke a copy of ${nameOf(project, node)} in ${count(all)} ways.`;
  const doubt = lost && `I can't tell what came of ${only ? count(unclear.length) : "any of them"}.`;
  const found = missed ? (missed === all ? "Nobody noticed." : `${count(missed)} went unnoticed.`)
    : too_late ? `Your checks saw ${doubt ? "" : "it all, but "}${count(too_late)} too late.`
    : caught ? (doubt ? "Your checks caught the rest." : "Your checks caught everything that matters. Well done.")
    : `Nobody at the end of the line would notice ${doubt ? "the rest" : "the difference"}.`;
  // What's wrong comes first, and otherwise what nobody knows.
  const said = !doubt ? [found] : !only ? [doubt] : missed || too_late ? [found, doubt] : [doubt, found];
  return { text: [broke, ...said].join(" "), node };
}

/** What's still open from earlier attacks, for when nothing else is wrong. */
export function openAttacks(project: Project, trials: Trials): Remark | null {
  const raw = project.nodes.filter((n) => attackable(project, n));
  // Someone's own code really runs, so there the key only shows what that means.
  const own = isOwnCode(project);
  const attacks = (n: number) => (n === 1 ? "1 attack" : `${count(n)} attacks`);
  for (const node of raw) {
    const { reports = [], unclear = [] } = trials[node.id] ?? {};
    const missed = reports.filter((r) => r.outcome === "missed");
    if (missed.some((r) => r.outdated)) return { node: node.id, text: `You've changed something since I broke ${node.name}. ${own ? "Press X to let me try again." : "Press X and I'll try again."}` };
    if (missed.length) return { node: node.id, text: `${node.name}: ${attacks(missed.length)} went unnoticed. The first was "${missed[0]!.text}".` };
    if (unclear.length) return { node: node.id, text: `${node.name}: I couldn't tell what came of ${attacks(unclear.length)}. The first was "${unclear[0]!.text}".` };
  }
  const next = raw.find((n) => !trials[n.id]?.reports.length && !trials[n.id]?.unclear.length);
  return next ? { node: next.id, text: `Would your checks notice if ${next.name} arrived broken? ${own ? "Press X to see how I could break a copy." : "Press X and I'll break a copy."}` } : null;
}
