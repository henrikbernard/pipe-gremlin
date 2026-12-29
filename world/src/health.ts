// What the state of a machine means, and what the gremlin has to say about it.

import type { Check, CheckState, Kind, NodeState, Project, ProjectNode, Run, States } from "./api";
import { count, rowsText } from "./flow";

export type Health = "idle" | "working" | "good" | "unchecked" | "warning" | "bad" | "blocked" | "changed" | "tainted";

export const HEALTH_TEXT: Record<Health, string> = {
  idle: "Not built yet",
  working: "Working",
  good: "Built",
  unchecked: "Built, not checked yet",
  warning: "Built, with warnings",
  bad: "Broken",
  blocked: "Waiting for another machine",
  changed: "Changed since it was built",
  /** Only while you watch what an attack did. */
  tainted: "Has broken data in this trial",
};

/** The same in a few words, for this machine. Another system isn't built, and neither is a step that makes no table. */
export function healthText({ kind, makers }: ProjectNode, health: Health): string {
  const words: Partial<Record<Health, string>> = kind === "origin" ? { idle: "Not loaded yet", good: "Loaded", changed: "Changed since it was loaded" }
    : kind === "step" ? { idle: "Hasn't run yet", good: "Done", changed: "Changed since it ran" }
    : kind === "source" && makers.length ? { idle: "Not copied yet", good: "Copied", unchecked: "Copied, not checked yet", warning: "Copied, with warnings" } : {};
  return words[health] ?? HEALTH_TEXT[health];
}

/** Whether the project has steps of someone's own. One of them can still be dbt. */
export function isOwnCode(project: Project): boolean {
  return project.way === "own";
}

/** Whether Gremlin can follow a problem back to where it starts, and try a change. */
export const canFix = (project: Project) => project.way === "dbt";

/** On Postgres, the dbt that someone has does the work. This is for when that's all there is. */
export function isDbtOnPostgres(project: Project): boolean {
  return project.way === "dbt-on-postgres";
}

/** Whether that dbt makes this machine, whatever else is in the project. */
export function isInDbt(project: Project, node: ProjectNode): boolean {
  return node.makers.some((maker) => maker.step === project.dbt);
}

/** A raw table that dbt needs, in a project where no step makes it. In a release, it's production's own. */
export function isMissing(project: Project, node: ProjectNode): boolean {
  return node.kind === "source" && !node.makers.length && isOwnCode(project);
}

/** What only starts over when someone asks for that. */
export function lastsText(project: Project): string {
  const has = (kind: Kind) => project.nodes.some((node) => node.lasts && node.kind === kind);
  return [has("incremental") ? "incremental tables" : null, has("seed") ? "seeds" : null].filter((part) => part !== null).join(" and ");
}

/** Which steps make this table. When dbt does everything, that goes without saying. */
export function makersText(project: Project, node: ProjectNode): string | null {
  const steps = node.makers.map((maker) => maker.step);
  if (!steps.length || node.kind === "step" || node.kind === "exposure" || isDbtOnPostgres(project)) return null;
  return `Made by ${steps.length > 1 ? "the steps" : isInDbt(project, node) ? "dbt in the step" : "the step"} ${steps.join(" and ")}`;
}

/** What dbt does before or after everything else. */
export function isHook(node: ProjectNode): boolean {
  return node.id.startsWith("operation.");
}

/** A raw table that nothing uses stays where it is, so there's nothing to see in it. */
export function isLeftOut(project: Project, node: ProjectNode): boolean {
  return node.kind === "source" && !node.makers.length && isDbtOnPostgres(project);
}

export function failedChecks(node: ProjectNode, state?: NodeState): { check: Check; result: CheckState }[] {
  return node.checks.flatMap((check) => {
    const result = state?.checks[check.id];
    return result?.status === "failed" ? [{ check, result }] : [];
  });
}

export function healthOf(node: ProjectNode, state?: NodeState): Health {
  if (state?.status === "queued" || state?.status === "running") return "working";
  if (node.error || state?.status === "error") return "bad";
  if (state?.status === "skipped") return "blocked";
  if (state?.status === "changed") return "changed";
  if (state?.status !== "built") return "idle";
  const results = node.checks.map((c) => state.checks[c.id]);
  if (results.some((r) => r?.stops)) return "bad";
  if (results.some((r) => r?.status === "running")) return "working";
  if (results.some((r) => r?.status === "failed" || r?.status === "error")) return "warning";
  return results.every((r) => r?.status === "passed") ? "good" : "unchecked";
}

/** Broken machines first in the order data flows, so the cause comes before its consequences. */
export function problems(project: Project, states: States): ProjectNode[] {
  const of = (health: Health) => project.nodes.filter((n) => healthOf(n, states[n.id]) === health);
  return [...of("bad"), ...of("warning")];
}

/** What a check is looking for, in words. */
export function checkText(check: Check): string {
  const column = check.column ?? "this table";
  switch (check.name) {
    case "not_null":
      return `${column} is never empty`;
    case "unique":
      return `${column} is never repeated`;
    case "accepted_values":
      return `${column} only has known values`;
    case "relationships":
      return `${column} always has a match`;
    default:
      return check.column ? `${check.name} on ${column}` : check.name;
  }
}

export function failureText(check: Check, failures: number): string {
  const column = check.column ?? "";
  const rows = rowsText(failures);
  const have = failures === 1 ? "has" : "have";
  switch (check.name) {
    case "not_null":
      return `${rows} ${have} no ${column}`;
    case "unique":
      return failures === 1 ? `1 ${column} appears more than once` : `${count(failures)} values of ${column} appear more than once`;
    case "accepted_values":
      return failures === 1 ? `${column} has 1 unknown value` : `${column} has ${count(failures)} unknown values`;
    case "relationships":
      return `${rows} ${have} a ${column} that matches nothing`;
    default:
      return `${check.name} found ${rows}`;
  }
}

/** How far the gremlin is. The two runs on good data that come first don't break anything yet. */
export function progressIn(run: Run): string {
  return run.done < 2 ? "Looking at the good data first" : `Tried ${count(run.done - 2)} of ${count(run.total - 2)}`;
}

export interface Remark {
  text: string;
  /** The machine this is about. */
  node?: string;
}

/** `follow` says whether pressing F is about this project right now. */
export function remark(project: Project, states: States, run: Run, index = 0, follow = true): Remark {
  const found = problems(project, states);
  const anything = project.nodes.some((n) => (states[n.id]?.status ?? "new") !== "new");
  if (run.running) return { text: run.raid ? `${progressIn(run)}.` : run.now ? `Running ${run.now}. ${run.done} of ${run.total} done.` : `${run.done} of ${run.total} steps done.` };
  if (project.nodes.length === 0) return { text: "This project has no models yet, so there's nothing to walk through." };
  if (!anything && !found.length) return { text: "Nothing has run yet. Press R to start the factory." };
  const node = found[index % Math.max(1, found.length)];
  if (node) {
    const state = states[node.id];
    const failed = failedChecks(node, state);
    const halted = node.checks.some((c) => state?.checks[c.id]?.status === "error" && state.checks[c.id]!.stops);
    const worst = failed.find((f) => f.result.stops) ?? (halted ? undefined : failed[0]);
    const more = found.length > 1 ? ` (${(index % found.length) + 1} of ${found.length})` : "";
    const crashed = node.kind === "step" || node.kind === "origin" ? "it stopped with an error" : node.makers.length && isOwnCode(project) && !isInDbt(project, node) ? "the step that makes it stopped with an error" : "it can't be built";
    const why = worst ? failureText(worst.check, worst.result.failures ?? 0) : node.error ? "it can't be built" : state?.status === "error" ? crashed : "a check couldn't run";
    return { node: node.id, text: `${node.name}: ${why}.${more}${follow && canFix(project) ? " Press F and I'll show you where it starts." : ""}` };
  }
  const changed = project.nodes.find((n) => states[n.id]?.status === "changed");
  if (changed) return { node: changed.id, text: `${changed.name} has changed since it was built. ${canFix(project) ? "Press T to see what that does, or R to rebuild." : "Press R to rebuild."}` };
  const waiting = project.nodes.filter((n) => states[n.id]?.status !== "built" && !isLeftOut(project, n)).length;
  if (waiting) return { text: `${waiting === 1 ? "1 machine hasn't" : `${count(waiting)} machines haven't`} been built yet. Press R to run the factory.` };
  const checks = project.nodes.flatMap((n) => n.checks.map((c) => states[n.id]?.checks[c.id]?.status));
  const passed = checks.filter((status) => status === "passed").length;
  const unchecked = checks.length - passed;
  if (unchecked) return { text: `Everything is built, but ${unchecked === 1 ? "1 check hasn't" : `${count(unchecked)} checks haven't`} run yet. Press R to run the factory.` };
  if (!passed) return { text: "Everything is built. This project has no checks, so I can't say if the data is right." };
  return { text: `Everything is built and ${passed === 1 ? "1 check" : `${count(passed)} checks`} passed.` };
}
