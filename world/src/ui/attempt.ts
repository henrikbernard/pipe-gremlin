// What a change does before it's real: to the checks, to the tables, and to whatever uses the data.
import type { Project, Rig, Run } from "../api";
import { count } from "../flow";
import { isReady, tryHealth, trying, tryState, UNTRIED } from "../fix";
import { lastsText } from "../health";
import { CargoList } from "./cargo";
import { h } from "./dom";
import { outcome, type OutcomeEvents } from "./outcome";
import { note, swap } from "./parts";
import { Sheet } from "./sheet";

export interface TryEvents extends Required<OutcomeEvents> {
  onTry(options: { full_refresh: boolean }): void;
  /** Does it for real. */
  onRun(options: { full_refresh: boolean }): void;
  onStop(): void;
  onDiscard(): void;
  /** Puts the try on the floor, or the workshop. */
  onFloor(shown: boolean): void;
  onClose(): void;
}

export interface TryView {
  rig: Rig;
  /** What the try is doing right now. */
  run: Run | null;
  /** The project in the workshop. */
  project: Project | null;
  busy: boolean;
  /** Whether the try is on the floor. */
  shown: boolean;
}

export class TryPanel extends Sheet {
  private view: TryView = { rig: UNTRIED, run: null, project: null, busy: false, shown: false };
  private readonly items: CargoList;

  constructor(private readonly events: TryEvents) {
    super("Trying a change", () => events.onClose());
    this.items = new CargoList(() => this.draw(), (node) => events.onMachine(node));
  }

  update(view: TryView): void {
    if (view.rig.id !== this.view.rig.id) this.items.forget();
    this.view = view;
    if (this.open) this.draw();
  }

  protected draw(): void {
    const { rig, shown } = this.view;
    const files = rig.edits.map(({ path, change }) => (change === "gone" ? `${path} (gone)` : change === "new" ? `${path} (new)` : path));
    swap(this.head,
      this.title("Try", "What the change does"),
      h("p", { class: "state", "data-health": tryHealth(rig) }, h("span", { class: "dot" }), h("strong", {}, tryState(rig))),
      ...(files.length ? [h("p", { class: "hint files" }, `Changed since the last run: ${files.join(", ")}${rig.full_refresh ? " · with incremental tables from scratch" : ""}`)] : []),
      ...(rig.id ? [h("div", { class: "actions" }, h("button", { onclick: () => this.events.onFloor(!shown) }, shown ? "Back to the workshop" : "Show this on the map"))] : []),
    );
    swap(this.body, ...(rig.stage === "done" ? outcome(rig, this.items, this.events) : trying(rig) ? this.steps() : [note("There's nothing to see here any more. Change a file, and press T to see what that does before you run it.")]));
    this.foot.hidden = rig.stage === "empty";
    swap(this.foot, ...this.next());
  }

  private steps(): HTMLElement[] {
    const { rig, run } = this.view;
    const building = rig.stage === "building";
    const step = (status: string, words: string, more = "") => h("li", { "data-status": status }, h("span", { class: "dot" }), h("span", {}, words), more ? h("small", {}, more) : null);
    return [
      h("ol", { class: "steps" },
        step(building ? "running" : "passed", "Build what it touches, next to the workshop", building && run?.running ? `${count(run.done)} of ${count(run.total)} steps` : ""),
        step(building ? "waiting" : "running", "Compare it with the last run")),
      note("Your data and the workshop stay the way they are."),
    ];
  }

  /** What you can do now. */
  private next(): HTMLElement[] {
    const { rig, project, busy } = this.view;
    const { full_refresh } = rig;
    if (trying(rig)) return [h("div", { class: "actions" }, h("button", { onclick: () => this.events.onStop() }, "Stop"))];
    if (rig.stage === "empty") return [];
    const ready = isReady(rig);
    const lasts = project ? lastsText(project) : "";
    const button = (words: string, action: () => void, main = false, key = "") => h("button", { class: main ? "primary" : null, disabled: busy, onclick: action }, words, key ? h("kbd", {}, key) : null);
    const why = rig.outdated ? "The files have changed since this try." : ready ? "This was only a try. The change is in your files, and a run makes it real." : "Change the files, and try again.";
    return [
      h("p", { class: "hint" }, why),
      h("div", { class: "actions" },
        ready ? button("Run the factory ", () => this.events.onRun({ full_refresh }), true) : button("Try again ", () => this.events.onTry({ full_refresh }), true),
        lasts && !full_refresh ? button(`Try with ${lasts} from scratch`, () => this.events.onTry({ full_refresh: true })) : null,
        button("Throw this try away", () => this.events.onDiscard())),
    ];
  }
}
