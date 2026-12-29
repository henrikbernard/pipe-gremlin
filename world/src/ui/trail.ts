// Where a problem starts, how the gremlin got there, and what to give to a coding agent.
import type { Stop, Trail } from "../api";
import { causeName, rowsAt } from "../fix";
import { h } from "./dom";
import { note, recipe, rowTable } from "./parts";
import { Sheet } from "./sheet";

export interface TrailEvents {
  onMachine(node: string): void;
  /** Follows something else that's wrong. */
  onFollow(id: string): void;
  onClose(): void;
}

export interface Found {
  trail: Trail;
  /** The same for a coding agent. */
  task: string;
}

export class TrailPanel extends Sheet {
  private found: Found | null = null;

  constructor(private readonly events: TrailEvents) {
    super("Where a problem starts", () => events.onClose());
    this.foot.hidden = true;
  }

  about(found: Found): void {
    this.found = found;
    this.body.scrollTop = 0;
    this.show();
  }

  protected draw(): void {
    if (!this.found) return;
    const { trail, task } = this.found;
    this.head.replaceChildren(
      this.title(trail.found ? "It starts here" : "This is as far as the trail goes", causeName(trail)),
      h("p", { class: "state", "data-health": trail.warns ? "warning" : "bad" }, h("span", { class: "dot" }), h("strong", {}, trail.what), trail.warns ? h("span", {}, "only warns") : null),
      trail.edited ? h("p", { class: "hint" }, "Some files changed since the last run. This is about how they were then.") : "",
    );
    const column = trail.stops.findLast((stop) => stop.name === trail.place)?.column;
    const parts = [
      h("div", { class: "story" }, ...trail.said.map((line) => h("p", {}, line))),
      trail.stops.length > 1 ? h("h3", {}, "The way back") : null,
      trail.stops.length > 1 ? this.stops(trail.stops, rowsAt) : null,
      trail.lacks.length ? h("h3", {}, "Where it's missing") : null,
      trail.lacks.length ? this.stops(trail.lacks, () => "") : null,
      trail.rows?.rows.length ? h("h3", {}, `Rows in ${trail.place}`) : null,
      trail.rows?.rows.length ? h("div", { class: "evidence" }, rowTable(trail.rows, "", column)) : null,
      trail.holds.length ? h("p", { class: "hint" }, `Waiting for this: ${trail.holds.join(", ")}`) : null,
      h("h3", {}, "Let your coding agent fix it"),
      note("Paste this into Claude Code, Codex or another agent that works in this folder. When it tries a change, you see here what that does."),
      h("div", { class: "task" }, recipe(task, "It has no rows in it, but it does have the values that are wrong")),
      trail.files.length ? h("h3", {}, "Files to look at") : null,
      trail.files.length ? h("ul", { class: "lines" }, ...trail.files.map((file) => h("li", {}, file, trail.raw.includes(file) ? h("span", { class: "hint" }, " · raw data") : null))) : null,
      trail.others.length ? h("h3", {}, "Also wrong") : null,
      trail.others.length ? h("ul", { class: "others" }, ...trail.others.map((other) => h("li", {}, h("button", { class: "link", title: "Find out where this starts", onclick: () => this.events.onFollow(other.id) }, other.what)))) : null,
    ];
    this.body.replaceChildren(...parts.filter((part) => part !== null));
  }

  private stops(stops: Stop[], words: (stop: Stop) => string): HTMLElement {
    return h("ol", { class: "stops" }, ...stops.map((stop) => h("li", {},
      h("button", { class: "link", title: `Go to ${stop.name}`, onclick: () => this.events.onMachine(stop.node) }, stop.name),
      h("span", {}, stop.column ?? ""), h("small", {}, words(stop)))));
  }
}
