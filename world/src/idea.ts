// What the gremlin would do about a problem itself: its ideas, what came of trying them, and how to say that.

import type { Blank, Form, Idea, Ideas, Item, Kept, Line, Rig, Trail } from "./api";
import { isGood, itemLines, trying, tryRemark } from "./fix";
import type { Remark } from "./health";
import { rowsOf } from "./launch";

export const NO_IDEAS: Ideas = { stage: "empty", about: null, problem: "", what: "", ideas: [], notes: [] };

/** With more seconds than this to go, the gremlin asks first. */
export const QUICK = 10;

/** What a trail is about: the check that isn't right, or else the machine. */
export const problemOf = (trail: Trail) => trail.check ?? trail.node;

/** Whether the gremlin's ideas are about this problem. */
export function isAbout({ stage, about, problem }: Ideas, trail: Trail): boolean {
  return stage !== "empty" && about !== null && "trail" in about && [about.trail, problem].includes(problemOf(trail));
}

const isNumber = (text: string) => /^[+-]?(\d+\.?\d*|\.\d+)(e[+-]?\d+)?$/i.test(text) && Number.isFinite(Number(text));

/** A cell of a CSV file with this text in it, the way the gremlin writes it. */
export function cellText(text: string, { delimiter, is_quoted }: Pick<Form, "delimiter" | "is_quoted">): string {
  const needs = /["\n\r]|^\p{White_Space}|\p{White_Space}$/u.test(text) || text.includes(delimiter);
  return needs || (is_quoted && text !== "" && !isNumber(text)) ? `"${text.replaceAll('"', '""')}"` : text;
}

/** A part of a line in a file. What's missing in there has the name of what belongs in it. */
export interface Piece {
  text: string;
  kind: "given" | "typed" | "missing";
}

/** The new rows for a seed, with what someone typed in them so far. */
export function rowPieces(form: Form, blanks: Blank[], typed: string[]): Piece[][] {
  return form.cells.map((cells, row) => cells.flatMap((cell, at): Piece[] => {
    const text = cell ?? typed[blanks.findIndex((blank) => blank.row === row && blank.cell === at)] ?? "";
    const piece: Piece = cell === null && !text ? { text: `‹${form.names[at]}›`, kind: "missing" } : { text: cellText(text, form), kind: cell === null ? "typed" : "given" };
    return at ? [{ text: form.delimiter, kind: "given" }, piece] : [piece];
  }));
}

/** The part of the file where an idea goes. Once it's in there, that's what the file has. */
export function fileLines({ lines, form, blanks }: Idea, typed: string[], kept: Kept | null): (Omit<Line, "text"> & { pieces: Piece[] })[] {
  const given = (text: string): Piece[] => [{ text, kind: "given" }];
  const rows = !form ? null : kept ? kept.text.split(/\r?\n/).filter(Boolean).map(given) : rowPieces(form, blanks, typed);
  let row = 0;
  return lines.map(({ number, text, mark }) => ({ number, mark, pieces: (mark === "new" && rows?.[row++]) || given(text) }));
}

/** How far an idea is. It's `old` when the files have changed since it was tried, and `edited` when that's so for the file that it's in. */
export type Step = "trying" | "ready" | "kept" | "old" | "edited";

/** What someone put in a file because of this idea, for as long as the gremlin can take it out again. */
export const keptOf = (idea: Idea, kept: Kept[]) => kept.findLast((one) => one.id === idea.id && one.stands) ?? null;

export function stepOf(idea: Idea, kept: Kept[]): Step {
  if (keptOf(idea, kept)) return "kept";
  if (!idea.result) return "trying";
  // Someone can also have put it there by hand.
  if (!idea.result.outdated) return idea.result.idea === null ? "kept" : "ready";
  return kept.some((one) => one.id === idea.id) ? "edited" : "old";
}

/** What an idea comes to, in a few words. */
export function stepHead(idea: Idea, step: Step): string {
  // Only people know whether a value belongs in a list.
  if (step === "ready") return idea.kind === "check" ? "Would notice it" : idea.kind === "value" ? "Fixes it, if it's right" : "Fixes it";
  return { trying: "Trying it", kept: "In your files", old: "Files changed since", edited: "File edited since" }[step];
}

/** The same in a sentence. */
export function stepText(idea: Idea, step: Step): string {
  const { file } = idea.patch;
  switch (step) {
    case "trying":
      return "I'm trying this in a copy";
    case "ready":
      return `${idea.kind === "check" ? "This would have noticed it" : idea.kind === "value" ? "This fixes it if that's right" : "This fixes it"}, and it isn't in your files yet`;
    case "kept":
      return `This is in ${file} now`;
    case "old":
      return "Your files have changed since I tried this";
    case "edited":
      return `Someone edited ${file} since this went in, so I leave it alone`;
  }
}

/** Whether it takes another try to know what an idea does now that it's in the file: someone filled in the rest, or other files changed. */
const isAnother = (idea: Idea, step: Step) => step === "kept" && (idea.blanks.length > 0 || idea.result?.outdated === true);

/** What came of an idea. When it takes another try, that's what came of trying the files, and until then nobody knows. */
export function outcomeOf(idea: Idea, step: Step, rig: Rig): Rig | null {
  if (!isAnother(idea, step)) return idea.result;
  return rig.idea !== null || rig.outdated || rig.stage === "empty" ? null : rig;
}

/** Whether the last try is the one of this idea, so that people can walk through it right away. */
export const isLast = (idea: Idea, step: Step, rig: Rig) => rig.stage === "done" && !rig.outdated && rig.id === outcomeOf(idea, step, rig)?.id;

/** What of that is about the idea. A check doesn't solve anything, so what's wrong anyway is no news. */
export const newsOf = (idea: Idea, rig: Rig): Rig => (idea.kind === "check" ? { ...rig, said: [], lights: rig.lights.filter((light) => light.turn !== "still") } : rig);

/** Everything that goes wrong in a try: checks that fail, and machines that can't be built. */
const wrongs = ({ lights, faults }: Rig) => [...lights.filter(({ now }) => now?.stops).map(({ check }) => check), ...faults.map(({ node }) => node)];

/** Whether it takes away the problem that it's about. Something else can still be wrong then, but that takes another idea. Unless that only goes
 * wrong with what someone filled in. */
export function solves(idea: Idea, rig: Rig, problem: string): boolean {
  if (isGood(rig)) return true;
  const known = wrongs(idea.result ?? rig);
  return rig.verdict === "red" && rig.lights.some(({ check, turn }) => check === problem && turn === "fixed") && wrongs(rig).every((one) => known.includes(one));
}

/** Whether a run can make it real, now that it's in the file. With what someone filled in, it can still turn out wrong. */
export const isFine = (idea: Idea, rig: Rig, problem: string) => !rig.outdated && (idea.kind === "check" || solves(idea, rig, problem));

/** What the gremlin says when you walk through the factory as it is with an idea. */
export function walkRemark(idea: Idea | null, rig: Rig): Remark {
  if (idea?.kind === "check") {
    // A check changes nothing in a table, so that's because of something else.
    const isMore = rig.items.length > 0 || rig.faults.some((fault) => fault.new || fault.waited) || rig.lights.filter(({ turn }) => turn !== "still").length > 1;
    return { node: idea.node, text: `This is how it would be with my idea. There's one more check${isMore ? ". What else is different comes from other changes since the last run" : ", and nothing else is different"}.` };
  }
  const { text, ...rest } = tryRemark(rig);
  return { ...rest, text: `This is how it would be with my idea. ${text}` };
}

/** Whether the files are being tried with an idea in them. */
export const isChecking = (idea: Idea, step: Step, rig: Rig) => isAnother(idea, step) && trying(rig);

/** A see-through machine, or only the gate behind it: what an idea would change. */
export interface Ghost {
  id: string;
  node: string;
  part: "machine" | "gate";
  name: string;
  more: string;
}

/** The ideas that stand on the floor: the ones that nobody put in a file yet, and that are still about the files as they are now. */
export function ghostsOf({ ideas }: Ideas, kept: Kept[]): Ghost[] {
  return ideas.filter((idea) => stepOf(idea, kept) === "ready").map((idea) => {
    const item = idea.result!.items.find((item) => item.node === idea.node);
    const part = idea.kind === "value" || idea.kind === "check" ? "gate" : "machine";
    return { id: idea.id, node: idea.node, part, name: idea.what, more: ["idea", item && rowsOf(item)].filter(Boolean).join(" · ") };
  });
}

/** What happens to one table, in a line. */
const itemText = (item: Item) => `${item.name}: ${itemLines(item).map((line) => line.replace(/\.$/, "")).join(". ")}.`;

/** What's different when incremental tables start over, one thing per line. */
export function laterLines(result: Rig, later: Rig): string[] {
  const isSame = (item: Item) => result.items.some((other) => JSON.stringify(other) === JSON.stringify(item));
  const stays = result.items.filter((item) => !later.items.some((other) => other.node === item.node));
  const turns = ({ verdict, lights, faults }: Rig) => JSON.stringify([verdict, lights.map(({ check, turn }) => [check, turn]), faults.map(({ node }) => node)]);
  return [
    ...(turns(later) === turns(result) ? [] : later.said),
    ...later.items.filter((item) => !isSame(item)).map(itemText), ...stays.map((item) => `${item.name}: It stays the way it is.`),
  ];
}

/** When the gremlin can't do anything about it. */
export const UP_TO_YOU = "This takes more than a few lines, so it's up to you or your coding agent.";

/** What the gremlin says once it knows what its ideas do. */
export function ideasText({ ideas, notes }: Ideas): string {
  if (ideas.length > 1) return `I have ${ideas.length} ideas for this, and I tried each of them in a copy. Press I to look at them.`;
  if (ideas[0]) return `I have an idea, and I tried it in a copy: ${ideas[0].what}. Press I to look at it.`;
  return notes[0] ?? UP_TO_YOU;
}
