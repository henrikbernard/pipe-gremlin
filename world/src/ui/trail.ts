// Where a problem starts, how the gremlin got there, what it could do about it, and what to give to a coding agent.
import type { Found, Ideas, Kept, Stop, Trail } from "../api";
import { causeName, rowsAt } from "../fix";
import { isAbout, NO_IDEAS, QUICK, stepHead, stepOf, UP_TO_YOU } from "../idea";
import { h } from "./dom";
import { note, recipe, rowTable, swap } from "./parts";
import { Sheet } from "./sheet";

export interface TrailEvents {
  onMachine(node: string): void;
  /** Follows something else that's wrong. */
  onFollow(id: string): void;
  /** Takes you to one of the gremlin's ideas. */
  onIdea(id: string): void;
  /** Lets the gremlin try what it would do about this. */
  onThink(trail: Trail): void;
  onClose(): void;
}

export interface TrailView {
  ideas: Ideas;
  kept: Kept[];
  busy: boolean;
}

export class TrailPanel extends Sheet {
  private found: Found | null = null;
  private view: TrailView = { ideas: NO_IDEAS, kept: [], busy: false };

  constructor(private readonly events: TrailEvents) {
    super("Where a problem starts", () => events.onClose());
    this.foot.hidden = true;
  }

  about(found: Found): void {
    this.found = found;
    this.toTop();
    this.show();
  }

  update(view: TrailView): void {
    this.view = view;
    if (this.open) this.draw();
  }

  protected draw(): void {
    if (!this.found) return;
    const { trail, task } = this.found;
    swap(this.head,
      this.title(trail.found ? "It starts here" : "This is as far as the trail goes", causeName(trail)),
      h("p", { class: "state", "data-health": trail.warns ? "warning" : "bad" }, h("span", { class: "dot" }), h("strong", {}, trail.what), trail.warns ? h("span", {}, "only warns") : null),
      ...(trail.edited ? [h("p", { class: "hint" }, "Some files changed since the last run. This is about how they were then.")] : []),
    );
    const column = trail.stops.findLast((stop) => stop.name === trail.place)?.column;
    const parts = [
      h("div", { class: "story" }, ...trail.said.map((line) => h("p", {}, line))),
      // Always there, so that nothing around it moves when the gremlin gets an idea.
      h("section", { class: "ideas" }, ...this.ideas(this.found)),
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
    swap(this.body, ...parts.filter((part) => part !== null));
  }

  /** What the gremlin would do about it. Only what it tried is something to look at. */
  private ideas({ trail, prospects }: Found): HTMLElement[] {
    const { ideas, kept, busy } = this.view;
    const title = h("h3", {}, "What the gremlin would do");
    const more = (notes: string[]) => (notes.length ? [h("ul", { class: "lines hint" }, ...notes.map((text) => h("li", {}, text)))] : []);
    if (isAbout(ideas, trail)) {
      const going = ideas.stage === "trying";
      const list = ideas.ideas.map((idea) => {
        const step = stepOf(idea, kept);
        return h("li", {}, h("button", { class: "idea", "data-step": step, disabled: step === "trying", onclick: () => this.events.onIdea(idea.id) },
          h("span", { class: "dot" }), h("span", {}, idea.what), h("strong", {}, stepHead(idea, step))));
      });
      const isUntouched = ideas.ideas.every((idea) => stepOf(idea, kept) === "ready");
      const tried = `I tried ${list.length > 1 ? "each of these" : "this"} in a copy${isUntouched ? ". Your files are the way they were" : " first"}.`;
      const words = going ? "I'm trying this in a copy. Your files stay the way they are." : list.length ? tried : ideas.notes.length ? "I don't have a good idea for this." : UP_TO_YOU;
      return [title, ...(list.length ? [h("ul", { class: "idea-list" }, ...list)] : []), h("p", { class: "hint" }, words), ...more(ideas.notes)];
    }
    if (!prospects?.ideas.length) return prospects?.notes.length ? [title, ...more(prospects.notes)] : [];
    const long = prospects.seconds > QUICK ? ` That takes about ${prospects.seconds < 90 ? `${prospects.seconds} seconds` : `${Math.round(prospects.seconds / 60)} minutes`}.` : "";
    return [
      title,
      h("ul", { class: "lines" }, ...prospects.ideas.map(({ what, file }) => h("li", {}, what, h("span", { class: "hint" }, ` · ${file}`)))),
      h("div", { class: "actions" }, h("button", { disabled: busy, onclick: () => this.events.onThink(trail) }, prospects.ideas.length > 1 ? "Try these in a copy " : "Try this in a copy ", h("kbd", {}, "I"))),
      h("p", { class: "hint" }, `Then I know what else it changes. Your files stay the way they are.${long}`),
      ...more(prospects.notes),
    ];
  }

  private stops(stops: Stop[], words: (stop: Stop) => string): HTMLElement {
    return h("ol", { class: "stops" }, ...stops.map((stop) => h("li", {},
      h("button", { class: "link", title: `Go to ${stop.name}`, onclick: () => this.events.onMachine(stop.node) }, stop.name),
      h("span", {}, stop.column ?? ""), h("small", {}, words(stop)))));
  }
}
