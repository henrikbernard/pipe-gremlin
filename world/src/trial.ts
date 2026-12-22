// What the factory looks like while a copy of its raw data is broken, and what the gremlin says about it.

import type { Alarm, Attack, CheckState, Fate, Outcome, Project, ProjectNode, Report, Trial, Trials } from "./api";
import { count, flowOf, rowsText, type Flow } from "./flow";
import { checkText, type Health, type Remark } from "./health";

/** The worst first. */
export const OUTCOMES: Outcome[] = ["missed", "too_late", "caught", "harmless"];

export const OUTCOME_TEXT: Record<Outcome, string> = {
  missed: "Nobody noticed",
  too_late: "Noticed too late",
  caught: "Caught",
  harmless: "Harmless",
};

/** Only raw data comes from outside, and breaking it only shows something if it's used. */
export function attackable(project: Project, node: ProjectNode): boolean {
  return (node.kind === "source" || node.kind === "seed") && !node.error && project.nodes.some((n) => n.parents.includes(node.id));
}

/** How a machine is doing in this trial. Null when the attack doesn't change anything about it. */
export function healthIn(node: ProjectNode, report: Report): Health | null {
  if (report.alarms.some((a) => a.node === node.id && a.stops)) return "bad";
  const state = report.nodes[node.id]?.state;
  return state === "broken" ? "tainted" : state === "held" ? "blocked" : null;
}

/** What a check says in this trial, or null when it says the same as always. */
export function checkIn(node: string, check: string, report: Report): Pick<CheckState, "status" | "stops"> | null {
  const alarm = report.alarms.find((a) => a.node === node && a.check === check);
  if (alarm) return { status: "failed", stops: alarm.stops };
  return report.nodes[node]?.state === "held" ? { status: "waiting", stops: false } : null;
}

/** What a belt carries in this trial, or null when that's the same as always. */
export function beltIn(from: string, to: string, report: Report): { flow: Flow | null } | null {
  const [fate, next] = [report.nodes[from], report.nodes[to]];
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
  const alarm = report.alarms.find((a) => a.node === node.id && a.stops) ?? report.alarms.find((a) => a.node === node.id);
  if (alarm && !alarm.check) return "it can't be built any more, so nothing after it was rebuilt.";
  if (alarm) return `${alarmText(project, alarm)} went off${alarm.stops ? ", so nothing after it was rebuilt." : ", but only as a warning."}`;
  const fate = report.nodes[node.id];
  if (!fate) return null;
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

const nameOf = (project: Project, id: string) => project.nodes.find((n) => n.id === id)?.name ?? id;

const inWords = (names: string[]) => (names.length < 2 ? names.join("") : `${names.slice(0, -1).join(", ")} and ${names.at(-1)}`);
export const listNames = (project: Project, ids: string[]) => inWords(ids.map((id) => nameOf(project, id)));

export function alarmText(project: Project, alarm: Alarm): string {
  const check = project.nodes.find((n) => n.id === alarm.node)?.checks.find((c) => c.id === alarm.check);
  const name = nameOf(project, alarm.node);
  if (!alarm.check) return `${name} can't be built`;
  return `"${check ? checkText(check) : alarm.check}" on ${name}`;
}

export function verdictText(project: Project, report: Report): string {
  const [first] = report.alarms;
  const more = report.alarms.length - 1;
  const who = first ? `${alarmText(project, first)}${more > 0 ? ` and ${more} more` : ""}` : "";
  const where = listNames(project, report.reached);
  switch (report.outcome) {
    case "caught":
      return first?.check ? `Noticed by ${who}.` : `Noticed, because ${who}.`;
    case "too_late":
      return `${first?.check ? "Noticed by" : "Noticed, because"} ${who}. By then it was already in ${where}.`;
    case "missed":
      return `No check noticed, and it's in ${where}.`;
    case "harmless":
      return happened(report) ? "Nothing at the end of the line changed." : "There was nothing to break.";
  }
}

export function tally(reports: Report[]): Record<Outcome, number> {
  const total = { missed: 0, too_late: 0, caught: 0, harmless: 0 };
  for (const report of reports) total[report.outcome]++;
  return total;
}

/** Everything the gremlin could do, with what came of it. The worst first. */
export function sorted(attacks: Attack[], trial?: Trial): { attack: Attack; report: Report | null }[] {
  const all = attacks.map((attack) => ({ attack, report: trial?.reports.find((r) => r.id === attack.id) ?? null }));
  const rank = (report: Report | null) => (report ? OUTCOMES.indexOf(report.outcome) : OUTCOMES.length);
  return all.sort((a, b) => rank(a.report) - rank(b.report));
}

/** What the gremlin has to say when it's done with a table. */
export function raidRemark(project: Project, node: string, reports: Report[]): Remark {
  const name = nameOf(project, node);
  const [only] = reports;
  if (!only) return { text: "I didn't get to break anything.", node };
  if (reports.length === 1) return { text: `${only.text}. ${verdictText(project, only)}`, node };
  const { missed, too_late, caught } = tally(reports);
  const broke = `I broke a copy of ${name} in ${count(reports.length)} ways.`;
  if (missed) return { text: `${broke} ${missed === reports.length ? "Nobody noticed." : `${count(missed)} went unnoticed.`}`, node };
  if (too_late) return { text: `${broke} Your checks saw it all, but ${count(too_late)} too late.`, node };
  if (caught) return { text: `${broke} Your checks caught everything that matters. Well done.`, node };
  return { text: `${broke} Nobody at the end of the line would notice the difference.`, node };
}

/** What's still open from earlier attacks, for when nothing else is wrong. */
export function openAttacks(project: Project, trials: Trials): Remark | null {
  const raw = project.nodes.filter((n) => attackable(project, n));
  for (const node of raw) {
    const missed = (trials[node.id]?.reports ?? []).filter((r) => r.outcome === "missed");
    if (!missed.length) continue;
    if (missed.some((r) => r.outdated)) return { node: node.id, text: `You've changed something since I broke ${node.name}. Press X and I'll try again.` };
    return { node: node.id, text: `${node.name}: ${missed.length === 1 ? "1 attack" : `${count(missed.length)} attacks`} went unnoticed. The first was "${missed[0]!.text}".` };
  }
  const next = raw.find((n) => !trials[n.id]?.reports.length);
  return next ? { node: next.id, text: `Would your checks notice if ${next.name} arrived broken? Press X and I'll break a copy.` } : null;
}
