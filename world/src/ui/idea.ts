// One idea of the gremlin: the exact lines, what came of them in a copy, and room for what only you know.
import type { Idea, Ideas, Kept, Rig } from "../api";
import { tryState, UNTRIED } from "../fix";
import { fileLines, isChecking, isFine, keptOf, laterLines, newsOf, NO_IDEAS, outcomeOf, solves, stepOf, stepText, type Step } from "../idea";
import { inWords } from "../launch";
import { CargoList } from "./cargo";
import { h } from "./dom";
import { outcome } from "./outcome";
import { note, swap } from "./parts";
import { Sheet } from "./sheet";

export interface IdeaEvents {
  /** Takes you to another idea. */
  onPick(id: string): void;
  /** Back to what it's about: a problem, or an attack. */
  onBack(): void;
  /** Puts the factory as it is with this idea on the floor, or the workshop. */
  onWalk(id: string): void;
  onLeave(): void;
  /** These two reject with the reason when it doesn't work out. */
  onKeep(id: string, cells: string[]): Promise<unknown>;
  onTakeOut(id: string): Promise<unknown>;
  onRun(options: { full_refresh: boolean }): void;
  /** Lets the gremlin look again. */
  onAgain(): void;
  onForget(): void;
  onStop(): void;
  onMachine(node: string): void;
  onClose(): void;
}

export interface IdeaView {
  ideas: Ideas;
  kept: Kept[];
  /** The last try. */
  rig: Rig;
  busy: boolean;
  /** Whether the floor shows how it is with this idea. */
  shown: boolean;
}

export class IdeaPanel extends Sheet {
  private view: IdeaView = { ideas: NO_IDEAS, kept: [], rig: UNTRIED, busy: false, shown: false };
  private id = "";
  private readonly items: CargoList;
  /** What someone typed stays, also while everything around it changes and when the gremlin looks again. */
  private readonly forms = new Map<string, Blanks>();
  /** Why the last click didn't work out. */
  private refused: string | null = null;
  private sending = false;

  constructor(private readonly events: IdeaEvents) {
    super("An idea of the gremlin", () => events.onClose());
    this.items = new CargoList(() => this.draw(), (node) => events.onMachine(node));
  }

  /** The idea that's in here right now. */
  get idea(): Idea | null {
    return this.open ? (this.view.ideas.ideas.find((idea) => idea.id === this.id) ?? null) : null;
  }

  about(id: string): void {
    if (id !== this.id) {
      this.items.forget();
      this.refused = null;
      this.toTop();
    }
    this.id = id;
    this.show();
  }

  update(view: IdeaView): void {
    this.view = view;
    if (this.open) this.draw();
  }

  private blanks(idea: Idea): Blanks {
    const last = this.forms.get(idea.id);
    // What belongs in there can be another story by now, such as when a check wants something there.
    if (last?.fits(idea)) return last;
    const form = new Blanks(idea, last?.typed ?? [], () => this.draw(), () => void this.keep(idea));
    this.forms.set(idea.id, form);
    return form;
  }

  protected draw(): void {
    const { ideas, kept, rig } = this.view;
    const idea = ideas.ideas.find((one) => one.id === this.id);
    if (!idea) {
      // It looks once more, and doesn't know yet what comes of that.
      const again = ideas.stage === "trying";
      swap(this.head, this.title("The gremlin's idea", again ? "I'm looking again" : "It's gone"));
      this.foot.hidden = !again;
      swap(this.foot, h("div", { class: "actions" }, h("button", { onclick: () => this.events.onStop() }, "Stop")));
      return swap(this.body, note(again ? "I'm trying it in a copy. Your files stay the way they are." : "I don't have this idea any more."));
    }
    const step = stepOf(idea, kept);
    const others = ideas.ideas.length > 1;
    swap(this.head,
      this.title("The gremlin's idea", idea.what),
      h("p", { class: "state", "data-step": step }, h("span", { class: "dot" }), h("strong", {}, stepText(idea, step))),
      h("p", { class: "links" }, h("span", {}, "About"), h("button", { class: "link", title: "Go back to that", onclick: () => this.events.onBack() }, ideas.what)),
      ...(others ? [h("div", { class: "switch", role: "group", "aria-label": "Ideas" }, ...ideas.ideas.map((one) => h("button", { "aria-pressed": String(one === idea), onclick: () => this.events.onPick(one.id) }, one.what)))] : []),
    );
    const mine = keptOf(idea, kept);
    const form = idea.blanks.length && step === "ready" ? this.blanks(idea) : null;
    const result = outcomeOf(idea, step, rig);
    const isBusy = isChecking(idea, step, rig);
    const later = step === "ready" && idea.later && result ? laterLines(result, idea.later) : [];
    const parts = [
      h("h3", {}, `${idea.patch.was === null ? "A new file: " : "In "}${idea.patch.file}`),
      this.file(idea, form?.typed ?? [], mine),
      // What's in there now is no question any more.
      ...(step === "kept" && idea.blanks.length ? [] : idea.said.map((line) => h("p", {}, line))),
      form?.root ?? null,
      isBusy ? note(`${idea.blanks.length ? "Now with what you filled in. " : ""}${tryState(rig)}…`) : null,
      step === "kept" && !result ? note("I haven't tried your files the way they are now. Press T, and I'll show you what they do.") : null,
      result && !isBusy ? h("h3", {}, step === "kept" ? "What it does" : "What it did in a copy") : null,
      ...(result && !isBusy ? outcome(newsOf(idea, result), this.items, { onMachine: (node) => this.events.onMachine(node) }, solves(idea, result, ideas.problem)) : []),
      later.length ? h("h3", {}, "With a full refresh") : null,
      later.length ? h("p", {}, `${inWords(result!.lasting)} ${result!.lasting.length === 1 ? "keeps the rows it has" : "keep the rows they have"}. From scratch, this is different as well:`) : null,
      later.length ? h("ul", { class: "lines" }, ...later.map((line) => h("li", {}, line))) : null,
      ideas.notes.length ? h("h3", {}, "Good to know about my ideas") : null,
      ideas.notes.length ? h("ul", { class: "lines" }, ...ideas.notes.map((text) => h("li", {}, text))) : null,
    ];
    swap(this.body, ...parts.filter((part) => part !== null));
    this.foot.hidden = false;
    swap(this.foot, ...this.next(idea, step, result));
  }

  /** The place in the file, with the new lines in it. */
  private file(idea: Idea, typed: string[], kept: Kept | null): HTMLElement {
    const mark = { same: " ", new: "+", old: "−" };
    return h("div", { class: "file", tabindex: "0", role: "group", "aria-label": `Lines in ${idea.patch.file}` }, h("div", { class: "file-lines" },
      ...fileLines(idea, typed, kept).map((line) => h("div", { class: "file-line", "data-mark": line.mark },
        h("span", { class: "file-number" }, String(line.number)), h("span", { class: "file-mark" }, mark[line.mark]),
        h("code", {}, ...line.pieces.map(({ text, kind }) => (kind === "given" ? text : h("span", { "data-kind": kind }, text))))))));
  }

  /** What you can do now. */
  private next(idea: Idea, step: Step, result: Rig | null): HTMLElement[] {
    const { ideas, kept, busy, shown, rig } = this.view;
    const button = (words: string, action: () => void, main = false, off = busy || this.sending) => h("button", { class: main ? "primary" : null, disabled: off, onclick: action }, words);
    const walk = shown ? button("Back to the workshop", () => this.events.onLeave(), false, false) : button("Walk through it", () => this.events.onWalk(idea.id));
    const refresh = result?.full_refresh ? " with a full refresh" : "";
    const isThere = step === "kept" && result !== null && !result.outdated && !isChecking(idea, step, rig);
    const isReal = isThere && isFine(idea, result, ideas.problem);
    const again = button("Look again", () => this.events.onAgain(), true);
    const forget = button(ideas.ideas.length > 1 ? "Throw these ideas away" : "Throw this idea away", () => this.events.onForget());
    const buttons = {
      trying: () => [button("Stop", () => this.events.onStop(), false, false)],
      ready: () => [button("Put it in the file", () => void this.keep(idea), true), walk, forget],
      kept: () => [
        isReal ? button(`Run the factory${refresh}`, () => this.events.onRun({ full_refresh: result.full_refresh }), true) : null,
        keptOf(idea, kept) ? button("Take it out again", () => void this.takeOut(idea), isThere && !isReal) : null,
        isThere ? walk : null,
      ],
      old: () => [again, shown ? walk : null, forget],
      edited: () => [again, shown ? walk : null, forget],
    }[step]();
    const hint = step === "ready" ? "This only adds what you see here, to that one file. I can take it out again for as long as nobody edits the file." : isReal ? "It's in your files, and a run makes it real." : "";
    return [
      ...(this.refused ? [h("p", { class: "message", role: "alert" }, this.refused)] : []),
      ...(hint ? [h("p", { class: "hint" }, hint)] : []),
      h("div", { class: "actions" }, ...buttons),
    ];
  }

  private async keep(idea: Idea): Promise<void> {
    if (this.view.busy || this.sending) return;
    const form = idea.blanks.length ? this.blanks(idea) : null;
    const missing = form?.missing();
    if (missing) {
      this.refused = `${missing.column} can't stay empty, because a check wants something there.`;
      this.draw();
      return form!.focus(missing);
    }
    await this.send(() => this.events.onKeep(idea.id, form?.typed ?? []));
  }

  private takeOut(idea: Idea): Promise<void> {
    return this.send(() => this.events.onTakeOut(idea.id));
  }

  private async send(what: () => Promise<unknown>): Promise<void> {
    [this.sending, this.refused] = [true, null];
    this.draw();
    try {
      await what();
    } catch (error) {
      this.refused = (error as Error).message;
    }
    this.sending = false;
    if (this.open) this.draw();
  }
}

/** Room for what only people know about a new row. */
class Blanks {
  private static count = 0;
  readonly root: HTMLElement;
  private readonly inputs: HTMLInputElement[];

  constructor(private readonly idea: Idea, typed: string[], onType: () => void, onDone: () => void) {
    const { form, blanks } = idea;
    this.inputs = blanks.map((blank, i) => h("input", {
      type: "text", autocomplete: "off", spellcheck: "false", autocapitalize: "off", required: blank.needed, "aria-describedby": `blank-${i}`,
      oninput: onType,
      onkeydown: (e: KeyboardEvent) => {
        if (e.key === "Escape") (e.target as HTMLElement).blur();
        if (e.key !== "Enter" || e.isComposing) return;
        e.preventDefault();
        // On to the next one, and after the last one it's done.
        const next = this.inputs[i + 1];
        if (next) next.focus();
        else onDone();
      },
    }));
    this.inputs.forEach((input, i) => (input.value = typed[i] ?? ""));
    const field = (i: number) => {
      const { column, about, kind, like, needed } = blanks[i]!;
      const hint = [about, `${kind}${like ? `, such as ${like}` : ""}`, needed ? "" : "can stay empty"].filter(Boolean).join(" · ");
      return h("label", {}, h("span", {}, column), this.inputs[i]!, h("small", { id: `blank-${i}` }, hint));
    };
    const rows = form!.cells.map((cells, row) => {
      const fields = blanks.flatMap((blank, i) => (blank.row === row ? [field(i)] : []));
      return [...(form!.cells.length > 1 ? [h("h4", {}, cells.find((cell) => cell !== null) ?? "")] : []), ...fields];
    });
    // With a key in it, it never looks the same as another one. That one would stay on screen instead, with what someone types in it.
    this.root = h("div", { class: "blanks", role: "group", "aria-label": "What only you know", "data-key": String(++Blanks.count) }, ...rows.flat());
  }

  /** Whether it still asks for the same. */
  fits(idea: Idea): boolean {
    return JSON.stringify(idea.blanks) === JSON.stringify(this.idea.blanks);
  }

  get typed(): string[] {
    return this.inputs.map((input) => input.value.trim());
  }

  /** The first one that can't stay empty and still is. */
  missing(): Idea["blanks"][number] | null {
    return this.idea.blanks.find((blank, i) => blank.needed && !this.typed[i]) ?? null;
  }

  focus(blank: Idea["blanks"][number]): void {
    this.inputs[this.idea.blanks.indexOf(blank)]?.focus();
  }
}
