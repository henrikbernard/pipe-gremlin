// What a release or a change does to one table, with some of the rows that show it.
import { api, type Cargo, type Item, type Place, type Rows } from "../api";
import { itemHead, itemLines } from "../fix";
import { CHANGE_TEXT, differences, rowsOf, shortName } from "../launch";
import { h } from "./dom";
import { note, rowTable } from "./parts";

export interface Examples {
  before: Rows | null;
  now: Rows | null;
}

const NOTHING: Examples = { before: null, now: null };

/** Whether this is about a change that someone tried, and not about production. */
const isTried = (item: Cargo): item is Item => "stuck" in item;
const isFresh = (item: Cargo) => item.change === "new" || (isTried(item) && item.back);
/** Whether there are rows to look at. What the change leaves out isn't kept anywhere. */
const hasRows = (item: Cargo) => (isTried(item) ? item.stuck === null && ["new", "changed"].includes(item.change) : ["new", "changed", "gone"].includes(item.change));

export async function examplesOf(item: Cargo, place: NonNullable<Place>): Promise<Examples> {
  if (!hasRows(item)) return NOTHING;
  return isFresh(item) ? { before: null, now: await api.rows(item.node, place) } : api.changes(item.node, place);
}

/** While the examples aren't there yet, `found` says why not. */
export function cargoParts(item: Cargo, found: Examples | string): HTMLElement[] {
  const tried = isTried(item);
  const lines = tried ? itemLines(item) : differences(item);
  const words = lines.length > 1 ? h("ul", { class: "lines" }, ...lines.map((line) => h("li", {}, line))) : h("p", {}, lines[0]!);
  if (tried && item.stuck !== null) return [words, h("pre", { class: "message" }, item.stuck)];
  if (!hasRows(item)) return [words];
  if (typeof found === "string") return [words, note(found)];
  const table = (rows: Rows | null, caption: string) => (rows?.rows.length ? rowTable(rows, caption) : null);
  const tables = isFresh(item) ? [table(found.now, "The first rows")] : item.change === "gone" ? [table(found.before, "The first rows")]
    : [table(found.before, tried ? "Only without the change" : "Only in production now"), table(found.now, tried ? "Only with the change" : "Only in this release")];
  const shown = tables.filter((part) => part !== null);
  if (!shown.length && !isFresh(item) && item.change === "changed") shown.push(note(item.tiny ? "Up to a millionth, the rows are the same." : "In the columns that both have, the rows are the same."));
  return [words, ...shown];
}

/** Tables and views to unfold, one at a time. */
export class CargoList {
  private opened: string | null = null;
  /** What's known about the rows in them. */
  private examples = new Map<string, Examples | string>();

  constructor(private readonly onChange: () => void, private readonly onMachine: (node: string) => void) {}

  /** This is about something else now. */
  forget(): void {
    this.opened = null;
    this.examples = new Map();
  }

  draw(items: Cargo[], place: NonNullable<Place>): HTMLElement {
    return h("div", { class: "folds" }, ...items.map((item) => {
      const open = this.opened === item.node;
      const [stuck, head] = isTried(item) ? [item.stuck !== null, itemHead(item)] : [false, [item.change === "changed" ? "" : CHANGE_TEXT[item.change], rowsOf(item)].filter(Boolean).join(" · ")];
      return h("section", { class: "fold", "data-change": stuck ? "gone" : isFresh(item) ? "new" : item.change },
        h("button", { class: "fold-head", "aria-expanded": String(open), onclick: () => this.unfold(open ? null : item, place) },
          h("span", { class: "dot" }), h("span", {}, shortName(item.name)), h("strong", {}, head)),
        open ? h("div", { class: "fold-body" }, ...cargoParts(item, this.examples.get(item.node) ?? "Looking at the rows…"),
          // What goes away isn't on the map any more.
          item.change === "gone" ? null : h("div", { class: "actions" }, h("button", { onclick: () => this.onMachine(item.node) }, "Go to this machine"))) : null);
    }));
  }

  private unfold(item: Cargo | null, place: NonNullable<Place>): void {
    this.opened = item?.node ?? null;
    const { examples } = this;
    // What couldn't be fetched may work the next time.
    if (item && typeof examples.get(item.node) !== "object") {
      examples.delete(item.node);
      examplesOf(item, place)
        .catch((error: Error) => error.message)
        .then((found) => {
          examples.set(item.node, found);
          if (examples === this.examples) this.onChange();
        });
    }
    this.onChange();
  }
}
