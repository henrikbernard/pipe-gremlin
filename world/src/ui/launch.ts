// The launch pad's panel: where a release goes, what it would change, and the word that lets it go.
import { api, type Entry, type Pad, type Project, type ProjectNode, type Release, type Run, type Target, type Wish } from "../api";
import { count } from "../flow";
import { isOwnCode, lastsText } from "../health";
import { changed, CHANGE_TEXT, EMPTY, lastText, namesText, padHealth, progressText, rowsOf, shellWord, shortName, STAGE_TEXT, summary, targetRecipe, waitingText, working } from "../launch";
import { cargoParts, examplesOf, type Examples } from "./cargo";
import { h } from "./dom";
import { note, recipe, swap } from "./parts";

export interface LaunchEvents {
  onRehearse(wish: Wish): void;
  onStop(): void;
  onClear(): void;
  /** These two reject with the reason when it doesn't work out. */
  onLaunch(id: string, name: string): Promise<unknown>;
  onUndo(target: string, id: string, name: string): Promise<unknown>;
  /** Shows a machine of the release, or what an attack did to the release. */
  onMachine(node: string): void;
  onHole(node: string, attack: string): void;
  /** Puts the release on the factory floor, or the workshop. */
  onFloor(release: boolean): void;
  onClose(): void;
}

export interface LaunchView {
  pad: Pad;
  /** What the release is doing right now. */
  run: Run | null;
  /** The project in the workshop. */
  project: Project | null;
  /** Whether something is going on, here or in the workshop. */
  busy: boolean;
  /** Whether the release is on the floor. */
  shown: boolean;
  /** The machines that keep the release from going out. */
  broken: ProjectNode[];
}

const HOLES = 5;

export class LaunchPanel {
  readonly root = h("aside", { class: "panel", "aria-label": "Launch pad", tabindex: "-1", hidden: true });
  private readonly head = h("header", { class: "panel-head" });
  private readonly body = h("div", { class: "panel-content", tabindex: "0" });
  private readonly foot = h("footer", { class: "panel-foot" });
  private view: LaunchView = { pad: EMPTY, run: null, project: null, busy: false, shown: false, broken: [] };
  private targets: Target[] | string = "Looking for targets…";
  private chosen: string | null = null;
  /** What was released to a target, or why that isn't known. */
  private readonly releases = new Map<string, Release[] | string>();
  private readonly wish = { full_refresh: false, no_attacks: false };
  /** The table that's unfolded, and what's known about the rows in it. */
  private opened: string | null = null;
  private readonly examples = new Map<string, Examples | string>();
  private allHoles = false;
  /** The release that you're about to undo, and why the last try didn't work out. */
  private undoing: Release | null = null;
  private refused: string | null = null;
  /** Counts the questions about earlier releases, because only the answer to the last one counts. */
  private asked = 0;
  /** Stays the same element for as long as it asks the same thing, so nothing you typed gets lost. */
  private question: { key: string; root: HTMLElement } | null = null;

  constructor(private readonly events: LaunchEvents) {
    this.root.append(this.head, this.body, this.foot);
  }

  get open(): boolean {
    return !this.root.hidden;
  }

  show(): void {
    this.root.hidden = false;
    this.draw();
    this.root.focus({ preventScroll: true });
    void this.look();
  }

  close(): void {
    if (!this.open) return;
    this.root.hidden = true;
    this.reconsider();
    this.events.onClose();
  }

  /** Whoever changes their mind has to type the name again. */
  private reconsider(): void {
    this.undoing = this.question = this.refused = null;
  }

  /** Whether starting from scratch takes an empty database. With any dbt in there, it's only about what dbt doesn't make anew by itself. */
  private get startsEmpty(): boolean {
    const { project } = this.view;
    return project !== null && isOwnCode(project) && !project.dbt;
  }

  /** Whether a release can start from scratch, and that makes a difference. Nobody can tell what someone's own code adds up. */
  private get hasHistory(): boolean {
    return this.startsEmpty || this.lasts !== "";
  }

  private get lasts(): string {
    return this.view.project ? lastsText(this.view.project) : "";
  }

  /** What's ticked. That doesn't count for something that you can't see. */
  private get options(): { full_refresh: boolean; no_attacks: boolean } {
    return { ...this.wish, full_refresh: this.wish.full_refresh && this.hasHistory };
  }

  update(view: LaunchView): void {
    const before = this.view.pad;
    this.view = view;
    const { pad } = view;
    if (pad.id !== before.id) {
      this.opened = null;
      this.allHoles = false;
      this.examples.clear();
    }
    if (pad.target) this.chosen = pad.target;
    // This may also have happened in another tab.
    const latest = pad.last && pad.last.id !== before.last?.id ? pad.last : null;
    if ((this.undoing || this.refused) && (latest || pad.stage !== "empty")) this.reconsider();
    if (latest) {
      this.chosen = latest.target;
      if (this.open) void this.recall(this.chosen);
    }
    if (this.open) this.draw();
  }

  /** The file with the targets can change at any moment, so this looks every time you come here. */
  private async look(): Promise<void> {
    try {
      this.targets = await api.targets();
    } catch (error) {
      this.targets = (error as Error).message;
    }
    if (typeof this.targets !== "string") {
      // What can be used comes first.
      this.targets.sort((a, b) => Number(a.problem !== null) - Number(b.problem !== null));
      const others = this.targets.filter((target) => !target.usual && !target.problem);
      if (!this.targets.some((target) => target.name === this.chosen)) this.chosen = others.length === 1 ? others[0]!.name : null;
    }
    this.draw();
    if (this.chosen) await this.recall(this.chosen);
  }

  /** Reads the list of releases from production. */
  private async recall(target: string): Promise<void> {
    if (typeof this.targets !== "string" && this.targets.find((other) => other.name === target)?.problem) return;
    const question = ++this.asked;
    const found = await api.releases(target).catch((error: Error) => error.message);
    if (question !== this.asked) return;
    this.releases.set(target, found);
    // Someone else can have undone it already.
    if (this.undoing && this.refused && typeof found !== "string" && !found.some((release) => release.id === this.undoing!.id && release.undo)) {
      const why = this.refused;
      this.reconsider();
      this.refused = why;
    }
    this.draw();
  }

  private choose(target: string): void {
    this.chosen = target;
    this.reconsider();
    this.draw();
    void this.recall(target);
  }

  private draw(): void {
    const { pad } = this.view;
    this.drawHead();
    const body = working(pad) ? this.steps() : pad.stage === "ready" ? this.manifest() : pad.stage === "empty" ? [...this.outcome(), ...this.departures()] : this.outcome();
    const waiting = waitingText(pad);
    swap(this.body, ...(waiting ? [h("p", { class: "result", "data-status": "running" }, waiting)] : []), ...body);
    const foot = this.footer();
    this.foot.hidden = foot === null;
    swap(this.foot, ...(foot ? [foot] : []));
  }

  private drawHead(): void {
    const { pad, shown } = this.view;
    const going = pad.stage !== "empty";
    const facts = [
      going && pad.file ? `${pad.file}${pad.fresh ? ", a new database" : ""}` : null,
      pad.live ? `release ${pad.live.number} is there now` : null,
      pad.from !== null ? `with the project files of release ${pad.from}` : null,
      pad.full_refresh ? (this.startsEmpty ? "with every table from scratch" : `with ${this.lasts || "incremental tables"} from scratch`) : null,
    ].filter((fact) => fact !== null);
    swap(this.head,
      h("div", { class: "panel-title" },
        h("div", {}, h("p", { class: "kind" }, "Launch pad"), h("h2", {}, going ? `Release for ${pad.target}` : "Take it to production")),
        h("button", { class: "plain close", "aria-label": "Close", title: "Close (Esc)", onclick: () => this.close() }, "✕"),
      ),
      h("p", { class: "state", "data-health": padHealth(pad) }, h("span", { class: "dot" }), h("strong", {}, STAGE_TEXT[pad.stage])),
      ...(facts.length ? [h("p", { class: "hint" }, facts.join(" · "))] : []),
      ...(pad.id ? [h("div", { class: "actions" }, h("button", { onclick: () => this.events.onFloor(!shown) }, shown ? "Back to the workshop" : "Show this release on the map"))] : []),
    );
  }

  /** What's going on, step by step. */
  private steps(): HTMLElement[] {
    const { pad, run } = this.view;
    if (pad.stage === "leaving") return [note(`Gremlin saves what's in ${pad.target} now and puts everything in place at once. If anything goes wrong on the way, ${pad.target} stays the way it is.`)];
    const all = ["building", "comparing", "attacking"] as const;
    const at = all.indexOf(pad.stage as (typeof all)[number]);
    const words = { building: "Build everything next to production", comparing: "Compare it with what's there now", attacking: "Let the gremlin attack the raw data" };
    return [
      h("ol", { class: "steps" }, ...all.map((stage, i) => h("li", { "data-status": i < at ? "passed" : i === at ? "running" : "waiting" },
        h("span", { class: "dot" }), h("span", {}, words[stage]), i === at ? h("small", {}, progressText(pad, run)) : null))),
      note(`This uses the raw data and the settings of ${pad.target}. Nothing in ${pad.target} changes.`),
    ];
  }

  /** How the last one ended. */
  private outcome(): HTMLElement[] {
    const { pad } = this.view;
    if (pad.stage === "settled") return [h("p", { class: "result", "data-status": "passed" }, `${pad.target} already has this version of the project and everything in it.`)];
    if (pad.stage === "blocked") {
      const { broken } = this.view;
      return [
        h("div", { class: "result", "data-status": "failed" }, h("strong", {}, `This can't go to ${pad.target} the way it is`), h("ul", { class: "lines" }, ...pad.problems.map((why) => h("li", {}, why)))),
        broken.length ? h("p", { class: "links" }, h("span", {}, "Have a look at"), ...broken.map((node) =>
          h("button", { class: "link", "data-health": "bad", onclick: () => this.events.onMachine(node.id) }, h("span", { class: "dot" }), node.name))) : null,
        ...this.notes(),
      ].filter((part) => part !== null);
    }
    if (!pad.last) return [];
    // The release is out, whatever a step did after that.
    return [
      h("p", { class: "result", "data-status": "passed" }, h("strong", {}, lastText(pad.last)), ` ${tablesText(pad.last)}`),
      ...pad.problems.map((why) => h("p", { class: "result", "data-status": "failed" }, why)),
      ...this.notes(),
    ];
  }

  private notes(): HTMLElement[] {
    const { notes } = this.view.pad;
    return notes.length ? [h("h3", {}, "Good to know"), h("ul", { class: "lines" }, ...notes.map((text) => h("li", {}, text)))] : [];
  }

  /** Choosing where to go, and what went there before. */
  private departures(): HTMLElement[] {
    const { project, busy } = this.view;
    if (typeof this.targets === "string") return [note(this.targets)];
    const others = this.targets.filter((target) => !target.usual);
    const parts: HTMLElement[] = [];
    if (this.targets.length) {
      parts.push(h("h3", {}, "Where to"), h("div", { class: "targets", role: "group", "aria-label": "Where to" }, ...this.targets.map((target) =>
        h("button", { class: "target", "aria-pressed": String(target.name === this.chosen), disabled: target.problem !== null, onclick: () => this.choose(target.name) },
          h("strong", {}, target.name), h("small", {}, target.problem ?? `${target.file}${target.usual ? ", the one you build in now" : ""}`)))));
    }
    if (!others.length && project) {
      const { code, where } = targetRecipe(project);
      parts.push(
        note(`${this.targets.length ? "This project only has the target you build in now." : "This project has no target yet."} Production needs one of its own, so you can try things without anybody noticing.`),
        recipe(code, where),
      );
    }
    const target = this.targets.find((other) => other.name === this.chosen && !other.problem);
    if (!target) return parts;
    const option = (key: "full_refresh" | "no_attacks", on: boolean, words: string) => h("label", { class: "option" },
      h("input", { type: "checkbox", checked: on, onchange: () => {
        this.wish[key] = !this.wish[key];
        this.draw();
      } }), words);
    parts.push(
      h("div", { class: "options" },
        option("no_attacks", !this.wish.no_attacks, "Let the gremlin attack it, to see what the checks miss"),
        this.hasHistory ? option("full_refresh", this.wish.full_refresh, this.startsEmpty ? "Make every table from scratch, without what production has collected" : `Build ${this.lasts} from scratch`) : null),
      h("div", { class: "actions" }, h("button", { class: "primary", disabled: busy, onclick: () => this.events.onRehearse({ target: target.name, ...this.options }) }, `Rehearse a release for ${target.name}`)),
      note(`Gremlin first builds everything next to ${target.name} and shows you what would change. ${target.name} stays the way it is until you say so.`),
    );
    const past = this.releases.get(target.name);
    if (typeof past === "string") parts.push(h("h3", {}, `Releases in ${target.name}`), note(past));
    else if (past?.length) {
      parts.push(h("h3", {}, `Releases in ${target.name}`),
        ...(this.refused && !this.undoing ? [h("p", { class: "result", "data-status": "failed", role: "alert" }, this.refused)] : []),
        h("ul", { class: "releases" }, ...past.map((release) => this.past(release, busy))),
        ...(past.some((release) => release.live) ? [
          h("h3", {}, "New data, every day"),
          note(`This builds the version that's live with today's raw data. It puts that in ${target.name} if every check passes, and never asks anything.`),
          recipe(`gremlin refresh --target ${shellWord(target.name)}`, `Let a scheduler like cron run this in the project folder${target.name.includes("%") ? ". To cron, % means something else, so write \\% there" : ""}`),
          project?.dbt ? note("A scheduler doesn't know the virtual environment that dbt is in. Give it GREMLIN_DBT, with the whole path to dbt.") : null,
        ].filter((part) => part !== null) : []));
    }
    return parts;
  }

  private past(release: Release, busy: boolean): HTMLElement {
    const what = release.what === "refresh" ? "New data" : release.what === "undo" ? `Took back release ${release.undoes}`
      : release.version === release.number ? "Deploy" : `Release ${release.version} again`;
    const status = release.live ? "Live" : release.undone ? "Undone" : "";
    const again = release.what === "deploy" && !release.live;
    return h("li", { "data-status": release.live ? "passed" : "waiting" },
      h("span", { class: "dot" }),
      h("div", {},
        h("p", {}, h("strong", {}, `${release.number}`), ` ${what}`, status ? h("span", { class: "badge" }, status) : null),
        h("p", { class: "hint" }, [release.moment, release.git_commit && `commit ${release.git_commit}`, tablesText(release)].filter(Boolean).join(" · ")),
      ),
      release.undo ? h("button", { disabled: busy, onclick: () => {
        this.reconsider();
        this.undoing = release;
        this.draw();
        this.foot.querySelector("input")?.focus();
      } }, "Undo") : null,
      again ? h("button", { disabled: busy, title: `Rehearse the project files of release ${release.number} again`, onclick: () => this.events.onRehearse({ target: release.target, from: release.number, ...this.options }) }, "Use again") : null,
    );
  }

  /** Everything that's on board. */
  private manifest(): HTMLElement[] {
    const { pad } = this.view;
    const cargo = changed(pad);
    const holes = this.allHoles ? pad.holes : pad.holes.slice(0, HOLES);
    const parts: (HTMLElement | null)[] = [
      h("p", { class: "summary-line" }, summary(pad)),
      cargo.length ? h("div", { class: "folds" }, ...cargo.map((item) => {
        const open = this.opened === item.node;
        return h("section", { class: "fold", "data-change": item.change },
          h("button", { class: "fold-head", "aria-expanded": String(open), onclick: () => this.unfold(open ? null : item.node) },
            h("span", { class: "dot" }), h("span", {}, shortName(item.name)), h("strong", {}, [item.change === "changed" ? "" : CHANGE_TEXT[item.change], rowsOf(item)].filter(Boolean).join(" · "))),
          open ? h("div", { class: "fold-body" }, ...cargoParts(item, this.examples.get(item.node) ?? "Looking at the rows…"),
            // What goes away isn't on the map any more.
            item.change === "gone" ? null : h("div", { class: "actions" }, h("button", { onclick: () => this.events.onMachine(item.node) }, "Go to this machine"))) : null);
      })) : note(`From now on, a refresh uses this version of the project.`),
      pad.also.length ? h("h3", {}, "Besides tables and views") : null,
      pad.also.length ? h("ul", { class: "lines" }, ...pad.also.map((text) => h("li", {}, text))) : null,
      pad.attacks ? h("h3", {}, "What the checks would miss", h("span", { class: pad.holes.length ? "badge badge-trial" : "badge" }, String(pad.holes.length))) : null,
      pad.attacks ? h("p", { class: "note" }, `The gremlin broke copies of the raw data in ${count(pad.attacks)} ${pad.attacks === 1 ? "way" : "ways"}. ${pad.holes.length ? `${count(pad.holes.length)} would get through. That doesn't stop this release, but more checks would help.` : "None would get through."}`) : null,
      holes.length ? h("ul", { class: "holes" }, ...holes.map((hole) => h("li", {}, h("button", { class: "link", title: "Show on the map", onclick: () => this.events.onHole(hole.node, hole.attack) }, hole.text)))) : null,
      pad.holes.length > HOLES ? h("div", { class: "actions" }, h("button", { onclick: () => {
        this.allHoles = !this.allHoles;
        this.draw();
      } }, this.allHoles ? "Show fewer" : `Show all ${count(pad.holes.length)}`)) : null,
      ...this.notes(),
      pad.others.length ? h("h3", {}, "Not part of this project") : null,
      pad.others.length ? note(`These are in the same place and stay the way they are: ${pad.others.map(shortName).join(", ")}.`) : null,
    ];
    return parts.filter((part) => part !== null);
  }

  private unfold(node: string | null): void {
    this.opened = node;
    const item = this.view.pad.cargo.find((other) => other.node === node);
    // What couldn't be fetched may work the next time.
    if (item && typeof this.examples.get(item.node) !== "object") {
      const { id } = this.view.pad;
      this.examples.delete(item.node);
      examplesOf(item, id)
        .catch((error: Error) => error.message)
        .then((found) => {
          if (this.view.pad.id !== id) return;
          this.examples.set(item.node, found);
          this.draw();
        });
    }
    this.draw();
  }

  private footer(): HTMLElement | null {
    const { pad, busy } = this.view;
    if (working(pad)) return h("div", { class: "actions" }, h("button", { onclick: () => this.events.onStop() }, pad.stage === "attacking" ? "Skip the rest of the attacks" : "Stop"));
    if (pad.stage === "ready") {
      const until = pad.until ? new Date(pad.until * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }) : "";
      return this.ask(`launch ${pad.id}`, pad.target, "to put this in production", "Launch", `Everything goes in at once, and you can undo it.${until ? ` You can confirm this until ${until}.` : ""}`,
        (name) => this.events.onLaunch(pad.id, name), h("button", { type: "button", onclick: () => this.events.onClear() }, "Throw it away"));
    }
    const undo = this.undoing;
    if (undo && !busy) {
      const blind = undo.blind ? "Careful: Gremlin has another version of DuckDB now, so it can't tell whether someone changed values or views in there since then. Undoing it would throw that away. " : "";
      return this.ask(`undo ${undo.id}`, undo.target, `to undo release ${undo.number}`, "Undo", `${blind}${undo.tables.length ? `This takes back what it did to ${namesText(undo.tables)}, all at once. ` : ""}After that, ${undo.target} is what it was before.`,
        async (name) => {
          try {
            await this.events.onUndo(undo.target, undo.id, name);
          } catch (error) {
            // It may be something else that's live now.
            this.refused = (error as Error).message;
            void this.recall(undo.target);
            throw error;
          }
        },
        h("button", { type: "button", onclick: () => {
          this.reconsider();
          this.draw();
        } }, "Cancel"));
    }
    if (pad.stage === "blocked" || pad.stage === "settled") {
      const again = { target: pad.target, from: pad.from, full_refresh: pad.full_refresh, no_attacks: pad.no_attacks };
      return h("div", { class: "actions" },
        h("button", { class: pad.stage === "blocked" ? "primary" : null, disabled: busy, onclick: () => this.events.onRehearse(again) }, "Rehearse it again"),
        h("button", { disabled: busy, onclick: () => this.events.onClear() }, "Clear the launch pad"));
    }
    return null;
  }

  /** Someone has to type the name of the target, so nobody does this by accident or for them. */
  private ask(key: string, target: string, why: string, label: string, more: string, act: (name: string) => Promise<unknown>, other: HTMLElement): HTMLElement {
    if (this.question?.key === key) return this.question.root;
    const input = h("input", { type: "text", autocomplete: "off", spellcheck: "false", autocapitalize: "off" });
    const go = h("button", { class: "primary", type: "submit", disabled: true }, label);
    const wrong = h("p", { class: "message", role: "alert", hidden: true });
    const ready = () => (go.disabled = input.value.trim() !== target);
    input.addEventListener("input", ready);
    input.addEventListener("keydown", (e) => {
      if (e.key === "Escape") this.root.focus({ preventScroll: true });
    });
    const root = h("form", { class: "ask", onsubmit: async (e: Event) => {
      e.preventDefault();
      if (go.disabled) return;
      go.disabled = wrong.hidden = true;
      try {
        await act(input.value.trim());
      } catch (error) {
        wrong.textContent = (error as Error).message;
        wrong.hidden = false;
      }
      ready();
    } },
      h("label", {}, h("span", {}, "Type ", h("strong", {}, target), ` ${why}`), input), go, other, h("p", { class: "hint" }, more), wrong);
    this.question = { key, root };
    return root;
  }
}

function tablesText({ tables }: Entry): string {
  return tables.length ? `Changed ${namesText(tables)}.` : "No table or view changed.";
}
