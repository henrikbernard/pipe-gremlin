// Pieces that more than one part of the panel uses.
import type { Rows } from "../api";
import { h, takeOver } from "./dom";

export function rowTable(rows: Rows, caption: string, marked?: string | null): HTMLElement {
  // DuckDB writes its types in capitals, and Postgres doesn't.
  const numeric = rows.columns.map((c) => /INT|DECIMAL|DOUBLE|FLOAT|NUMERIC|^(smallint|integer|bigint|numeric|real|double precision|money)/.test(c.type) && !c.type.includes("["));
  const style = (i: number) => [numeric[i] ? "number" : "", rows.columns[i]!.name === marked ? "marked" : ""].filter(Boolean).join(" ") || null;
  return h("div", { class: "rows" },
    caption ? h("p", { class: "hint" }, caption) : null,
    h("div", { class: "scroll", tabindex: "0" },
      h("table", {},
        h("thead", {}, h("tr", {}, ...rows.columns.map((c, i) => h("th", { class: style(i), scope: "col" }, c.name, h("small", {}, c.type.toLowerCase()))))),
        h("tbody", {}, ...rows.rows.map((row) => h("tr", {}, ...row.map((cell, i) => h("td", { class: style(i) }, cell === null ? h("i", {}, "empty") : cell))))),
      ),
    ),
  );
}

/**
 * Only touches the parts that changed, so updates during a run don't swallow clicks or the focus. What looks the same stays, and
 * does from then on what the new one would. So whatever a button does has to find the elements around it from its event.
 */
export function swap(parent: HTMLElement, ...children: HTMLElement[]): void {
  if (parent.children.length !== children.length) return parent.replaceChildren(...children);
  children.forEach((child, i) => {
    const old = parent.children[i]!;
    if (child.isEqualNode(old)) return takeOver(old, child);
    const buttons = (element: Element) => (element instanceof HTMLButtonElement ? [element] : [...element.querySelectorAll("button")]);
    const focused = buttons(old).findIndex((button) => button === document.activeElement);
    old.replaceWith(child);
    if (focused >= 0) buttons(child)[focused]?.focus({ preventScroll: true });
  });
}

export const note = (text: string) => h("p", { class: "note" }, text);

/** Something to paste into a file or a terminal. */
export function recipe(code: string, where: string): HTMLElement {
  const copy = async (e: MouseEvent) => {
    const button = e.currentTarget as HTMLButtonElement;
    try {
      await navigator.clipboard.writeText(code);
      button.textContent = "Copied";
    } catch {
      getSelection()?.selectAllChildren(button.closest(".recipe")!.querySelector("pre")!);
      button.textContent = "Selected, now press Ctrl+C";
    }
    setTimeout(() => (button.textContent = "Copy"), 2000);
  };
  return h("div", { class: "recipe" },
    h("div", { class: "recipe-line" }, h("span", { class: "hint" }, where), h("button", { onclick: copy }, "Copy")),
    h("pre", { class: "sql", tabindex: "0" }, code));
}
