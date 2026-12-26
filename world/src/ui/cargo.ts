// What a release does to one table, with some of the rows that show it.
import { api, type Cargo, type Rows } from "../api";
import { differences } from "../launch";
import { h } from "./dom";
import { note, rowTable } from "./parts";

export interface Examples {
  before: Rows | null;
  now: Rows | null;
}

export async function examplesOf(item: Cargo, release: string): Promise<Examples> {
  if (item.change === "new") return { before: null, now: await api.rows(item.node, release) };
  return ["changed", "gone"].includes(item.change) ? api.changes(item.node, release) : { before: null, now: null };
}

/** While the examples aren't there yet, `found` says why not. */
export function cargoParts(item: Cargo, found: Examples | string): HTMLElement[] {
  const lines = differences(item);
  const words = lines.length > 1 ? h("ul", { class: "lines" }, ...lines.map((line) => h("li", {}, line))) : h("p", {}, lines[0]!);
  if (item.change === "same" || item.change === "shuffled") return [words];
  if (typeof found === "string") return [words, note(found)];
  const table = (rows: Rows | null, caption: string) => (rows?.rows.length ? rowTable(rows, caption) : null);
  const tables = item.change === "new" ? [table(found.now, "The first rows")] : item.change === "gone" ? [table(found.before, "The first rows")]
    : [table(found.before, "Only in production now"), table(found.now, "Only in this release")];
  const shown = tables.filter((part) => part !== null);
  if (!shown.length && item.change === "changed") shown.push(note(item.tiny ? "Up to a millionth, the rows are the same." : "In the columns that both have, the rows are the same."));
  return [words, ...shown];
}
