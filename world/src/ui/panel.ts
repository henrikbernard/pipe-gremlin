// Looking inside a machine: its rows, code, columns, checks and what the gremlin did to it.
import { api, type Cargo, type Code, type Factory, type Kept, type Kind, type NodeState, type Place, type ProjectNode, type Report } from "../api";
import { leadsBack } from "../fix";
import { count, rowsText } from "../flow";
import { canFix, checkText, failureText, healthOf, healthText, isDbtOnPostgres, isHook, isInDbt, isLeftOut, isMissing, isOwnCode, makersText } from "../health";
import { attackable, fateText, fromReason } from "../trial";
import { AttackList, type AttackEvents } from "./attacks";
import { cargoParts, examplesOf } from "./cargo";
import { h } from "./dom";
import { note, rowTable, swap } from "./parts";
import { highlight, highlightPython } from "./sql";

export const KIND_TEXT: Record<Kind, string> = {
  source: "Raw data",
  seed: "CSV file",
  view: "View",
  table: "Table",
  incremental: "Incremental table",
  snapshot: "Snapshot",
  ephemeral: "Ephemeral model",
  exposure: "Used by",
  origin: "Another system",
  step: "Step",
};

const TABS = ["Changes", "Rows", "Checks", "Attacks", "Code", "Output", "Columns"] as const;
export type Tab = (typeof TABS)[number];

/** What's on the floor. */
export interface View extends Factory {
  /** Null for the workshop. */
  place: Place;
  /** Whether something is going on, here or anywhere else. */
  busy: boolean;
  /** What the release does to production, or what the change does that someone tries. */
  cargo: Cargo[];
  /** What's in the files because of the gremlin. */
  kept: Kept[];
}

export interface PanelEvents extends AttackEvents {
  onRun(node: string, options: { downstream?: boolean; full_refresh?: boolean }): void;
  onTravel(node: string): void;
  /** Finds out where the problem of this machine or check starts. */
  onFollow(id: string): void;
  /** Takes lines of the gremlin out of their file again. */
  onTakeOut(id: string): void;
  onClose(): void;
}

export class Panel {
  readonly root = h("aside", { class: "panel", "aria-label": "Machine", tabindex: "-1", hidden: true });
  private node: ProjectNode | null = null;
  private view: View | null = null;
  /** The attack that the floor is showing right now. */
  private watched: Report | null = null;
  private tab: Tab = "Rows";
  private shown = "";
  private request = 0;
  private readonly head = h("header", { class: "panel-head" });
  private readonly tabs = h("div", { class: "tabs", role: "tablist", "aria-label": "Machine details" });
  private readonly content = h("div", { class: "panel-content", role: "tabpanel", tabindex: "0" });

  private readonly attacks: AttackList;

  constructor(private readonly events: PanelEvents) {
    this.attacks = new AttackList(events);
    this.root.append(this.head, this.tabs, this.content);
    this.tabs.addEventListener("keydown", (e) => {
      const step = { ArrowRight: 1, ArrowLeft: -1 }[e.key];
      if (!step) return;
      e.preventDefault();
      const open = this.openTabs();
      this.select(open[(open.indexOf(this.tab) + step + open.length) % open.length]!);
      this.tabs.querySelector<HTMLElement>("[aria-selected=true]")?.focus();
    });
  }

  get open(): string | null {
    return this.node?.id ?? null;
  }

  show(id: string, tab?: Tab, attack?: string): void {
    const node = this.view?.project.nodes.find((n) => n.id === id);
    if (!node) return;
    const { states, run, trials } = this.view!;
    const other = this.node?.id !== id;
    this.node = node;
    if (other) {
      // Never someone else's rows under this name, not even for a moment.
      for (const part of [this.head, this.tabs, this.content]) part.replaceChildren();
      this.shown = "";
      const failing = ["bad", "warning"].includes(healthOf(node, states[id])) && !node.error && states[id]?.status === "built";
      const slipped = trials[id]?.reports.some((r) => r.outcome === "missed" || r.outcome === "too_late") || trials[id]?.unclear.length;
      const raided = run.running && run.raid === id;
      const crashed = states[id]?.status === "error" && this.openTabs().includes("Output");
      this.tab = raided ? "Attacks" : failing ? "Checks" : crashed ? "Output" : slipped && this.openTabs().includes("Attacks") ? "Attacks" : this.openTabs()[0]!;
      this.attacks.unfold(null);
    }
    if (tab && this.openTabs().includes(tab)) this.tab = tab;
    if (attack) this.attacks.unfold(attack);
    this.root.hidden = false;
    this.draw();
    this.root.focus({ preventScroll: true });
  }

  close(): void {
    if (!this.node) return;
    this.node = null;
    this.shown = "";
    this.root.hidden = true;
    this.events.onClose();
  }

  update(view: View): void {
    this.view = view;
    if (!this.node) return;
    const node = view.project.nodes.find((n) => n.id === this.node!.id);
    if (!node) return this.close();
    this.node = node;
    if (!this.openTabs().includes(this.tab)) this.tab = this.openTabs()[0]!;
    this.draw();
  }

  watch(report: Report | null): void {
    this.watched = report;
    if (this.node) this.draw();
  }

  private openTabs(): Tab[] {
    const node = this.node!;
    if (node.kind === "exposure") return ["Checks"];
    // There's no table to look into.
    if (node.kind === "origin" || node.kind === "step") return ["Output", "Code"];
    const has: Partial<Record<Tab, boolean>> = {
      Changes: this.cargo() !== undefined,
      Code: node.kind !== "source" && node.kind !== "seed",
      Output: node.makers.length > 0,
      // The gremlin only attacks what's real, or what's about to be.
      Attacks: attackable(this.view!.project, node) && !(this.view!.place && "attempt" in this.view!.place),
    };
    return TABS.filter((tab) => has[tab] ?? true);
  }

  private cargo(): Cargo | undefined {
    return this.view!.cargo.find((item) => item.node === this.node!.id);
  }

  private select(tab: Tab): void {
    this.tab = tab;
    this.draw();
  }

  private draw(): void {
    const node = this.node!;
    const { project, states, run, trials, place, busy } = this.view!;
    const state = states[node.id];
    this.drawHead(node, state);
    const failed = node.checks.filter((c) => ["failed", "error"].includes(state?.checks[c.id]?.status ?? "")).length;
    const missed = (trials[node.id]?.reports ?? []).filter((r) => r.outcome === "missed").length;
    const tabs = this.openTabs();
    this.tabs.hidden = node.kind === "exposure";
    swap(this.tabs,
      ...tabs.map((tab) => {
        const badge = tab === "Checks" && node.checks.length ? h("span", { class: failed ? "badge badge-bad" : "badge" }, String(failed || node.checks.length))
          : tab === "Attacks" && missed ? h("span", { class: "badge badge-trial", title: "Nobody noticed" }, String(missed)) : null;
        return h("button", { role: "tab", "aria-selected": String(tab === this.tab), tabindex: tab === this.tab ? 0 : -1, onclick: () => this.select(tab) }, tab, badge);
      }),
    );
    if (this.tab === "Attacks") {
      this.shown = "";
      this.request++;
      if (this.content.firstChild !== this.attacks.root) this.content.replaceChildren(this.attacks.root);
      return this.attacks.draw({ project, node, trial: trials[node.id], run, place, busy, version: `${JSON.stringify(place)} ${node.revision} ${state?.finished_at}` });
    }
    // Only fetch again when what's on screen could have changed.
    const key = JSON.stringify([place, this.tab === "Changes" && this.cargo(), node.id, node.revision, node.file, node.checks, node.columns, this.tab, state?.finished_at, state?.ms, state?.status, state?.checks, node.error]);
    if (key === this.shown) return;
    this.shown = key;
    void this.fill(node, state);
  }

  private drawHead(node: ProjectNode, state?: NodeState): void {
    const { project, states, place, busy } = this.view!;
    const health = healthOf(node, state);
    const kept = place ? [] : this.view!.kept.filter((one) => one.node === node.id && one.stands);
    const facts = [
      state?.rows != null ? rowsText(state.rows) : null,
      state?.ms != null && state.status === "built" ? `took ${duration(state.ms)}` : null,
      state?.finished_at ? ago(state.finished_at) : null,
    ].filter((f) => f !== null);
    const children = project.nodes.filter((n) => n.parents.includes(node.id));
    const parents = node.parents.flatMap((p) => project.nodes.find((n) => n.id === p) ?? []);
    const all = node.error ?? state?.message;
    // The rest of what a step said is in its output.
    const message = all && node.makers.length && !node.error ? fromReason(all) : all;
    const inTrial = this.watched && fateText(project, node, this.watched);
    const steps = node.makers.map((maker) => maker.step).join(" and ");
    const [leftOut, missing, hook, inDbt] = [isLeftOut(project, node), isMissing(project, node), isHook(node), isInDbt(project, node)];
    const copied = node.kind === "source" && isDbtOnPostgres(project);
    const alone = node.kind === "step" && inDbt && !hook;
    const act = node.kind === "origin" || copied ? (health === "idle" ? "Load this" : "Load again") : node.kind === "step" ? "Run this" : node.kind === "source" ? "Look again" : "Build this";
    const hint = leftOut ? "Nothing uses this, so Gremlin doesn't copy it."
      : hook ? "dbt does this every time that it builds something."
      : node.kind === "origin" ? `Read by ${steps}. Gremlin keeps what that brought, so a normal run doesn't load it again.`
      : alone ? "This check isn't about any table, so it's a machine of its own."
      : (copied || missing) && place && "release" in place ? "This is a copy of what production had when the rehearsal began."
      : copied ? "Gremlin works with a copy of this, so a normal run doesn't bring in what's new. Loading copies all raw tables at the same moment, so they fit together."
      : missing ? (node.error ? null : "dbt needs this table. After a run, Gremlin knows which step makes it.")
      : makersText(project, node);
    const actions = [
      leadsBack(project, node, states) ? h("button", { class: "primary", onclick: () => this.events.onFollow(node.id) }, "Find the cause") : null,
      // A release and a try are built once, in one go.
      ...(place || leftOut || missing || hook ? [] : [
        h("button", { disabled: busy, title: steps && isOwnCode(project) && !inDbt ? `Runs ${steps}` : null, onclick: () => this.events.onRun(node.id, {}) }, act),
        children.length ? h("button", { disabled: busy, onclick: () => this.events.onRun(node.id, { downstream: true }) }, `${act === "Look again" ? "Build this" : act} and what follows`) : null,
        node.lasts
          ? h("button", { disabled: busy, title: node.kind === "seed" ? "Makes a new table for this file. It needs that when the file has other columns" : "Throws away the rows collected so far and builds the table again", onclick: () => this.events.onRun(node.id, { full_refresh: true }) }, "Rebuild from scratch")
          : null,
      ]),
    ].filter((button) => button !== null);
    const parts = [
      h("div", { class: "panel-title" },
        h("div", {}, h("p", { class: "kind" }, hook ? "Hook" : alone ? "Check" : KIND_TEXT[node.kind]), h("h2", {}, node.name)),
        h("button", { class: "plain close", "aria-label": "Close", title: "Close (Esc)", onclick: () => this.close() }, "✕"),
      ),
      h("p", { class: "state", "data-health": health }, h("span", { class: "dot" }), h("strong", {}, healthText(node, health)), facts.length ? ` · ${facts.join(" · ")}` : ""),
      inTrial ? h("p", { class: "in-trial" }, h("strong", {}, "In the trial: "), inTrial) : null,
      node.description ? h("p", { class: "description" }, node.description) : null,
      message ? h("pre", { class: "message" }, message) : null,
      parents.length ? this.links("Comes from", parents) : null,
      children.length ? this.links("Goes to", children) : null,
      hint ? h("p", { class: "hint" }, hint) : null,
      ...kept.map(({ id, what, file }) => h("div", { class: "kept" },
        h("p", {}, h("strong", {}, "From the gremlin: "), `${what}. That's in ${file}.`),
        h("button", { disabled: busy, onclick: () => this.events.onTakeOut(id) }, "Take it out again"))),
      actions.length ? h("div", { class: "actions" }, ...actions) : null,
    ];
    swap(this.head, ...parts.filter((p) => p !== null));
  }

  private links(label: string, nodes: ProjectNode[]): HTMLElement {
    return h("p", { class: "links" }, h("span", {}, label), ...nodes.map((n) => {
      const health = healthOf(n, this.view!.states[n.id]);
      return h("button", { class: "link", "data-health": health, title: `Go to ${n.name}`, "data-id": n.id, onclick: () => this.events.onTravel(n.id) }, h("span", { class: "dot" }), n.name);
    }));
  }

  private async fill(node: ProjectNode, state?: NodeState): Promise<void> {
    const request = ++this.request;
    const { place } = this.view!;
    const cargo = this.cargo();
    const put = (...elements: HTMLElement[]) => {
      if (request === this.request) this.content.replaceChildren(...elements);
    };
    const built = state?.status === "built" || state?.status === "changed" || node.kind === "ephemeral" || state?.rows != null;
    try {
      if (this.tab === "Changes" && cargo && place) {
        put(...cargoParts(cargo, "Looking at the rows…"));
        return put(...cargoParts(cargo, await examplesOf(cargo, place).catch((error: Error) => error.message)));
      }
      if (this.tab === "Checks") return put(...(await this.checks(node, place, state)));
      if (this.tab === "Code") return put(...codeView(node, await api.code(node.id, place), place));
      if (this.tab === "Output") return await this.follow(node, place, request);
      if (!built && node.kind !== "source") return put(note("There are no rows yet. Build this machine first."));
      if (this.tab === "Rows") {
        const rows = await api.rows(node.id, place);
        const total = state?.rows;
        const caption = rows.more ? `The first ${rows.rows.length}${total != null ? ` of ${rowsText(total)}` : " rows"}` : rowsText(rows.rows.length);
        return put(rows.rows.length ? rowTable(rows, caption) : note("This table is empty."));
      }
      const columns = await api.columns(node.id, place);
      put(columnTable(columns, node));
    } catch (error) {
      put(h("pre", { class: "message" }, (error as Error).message));
    }
  }

  /** What the steps of this machine said, and what they say while they run. */
  private async follow(node: ProjectNode, place: Place, request: number): Promise<void> {
    let before = "";
    for (;;) {
      const said = await api.output(node.id, place);
      if (request !== this.request) return;
      const now = JSON.stringify(said);
      if (now !== before || !before) {
        const old = this.content.querySelector<HTMLElement>(".output:last-of-type");
        // Whoever scrolled up is reading something.
        const [reading, top] = [!!old && old.scrollTop + old.clientHeight < old.scrollHeight - 8, old?.scrollTop ?? 0];
        const parts = said.flatMap(({ label, text }) => [
          said.length > 1 ? h("h3", {}, label) : null,
          h("pre", { class: "sql output", tabindex: "0" }, text || "It hasn't said anything."),
        ]);
        this.content.replaceChildren(...(said.length ? parts.filter((part) => part !== null) : [note("What this prints shows up here the next time it runs. Gremlin doesn't keep it when you stop it.")]));
        const last = this.content.querySelector<HTMLElement>(".output:last-of-type");
        if (last) last.scrollTop = reading ? top : last.scrollHeight;
        before = now;
      }
      if (!["queued", "running"].includes(this.view?.states[node.id]?.status ?? "")) return;
      await new Promise((done) => setTimeout(done, 1000));
      if (request !== this.request || this.tab !== "Output" || this.node?.id !== node.id) return;
    }
  }

  private async checks(node: ProjectNode, place: Place, state?: NodeState): Promise<HTMLElement[]> {
    if (node.kind === "exposure") return [note("This is something outside the project that uses your data. Gremlin shows it so you can see who is affected when a machine breaks.")];
    const { project } = this.view!;
    const inYml = node.makers.length > 0 && isOwnCode(project) && !isInDbt(project, node);
    if (!node.checks.length) return [note(`Nothing checks this data. ${inYml ? "Add checks for it to gremlin.yml" : "Add tests for it in a .yml file"} and they show up here.`)];
    const order = { failed: 0, error: 1, running: 2, waiting: 3, passed: 4 };
    const list = node.checks.map((check) => ({ check, result: state?.checks[check.id] ?? { status: "waiting" as const, failures: null, message: null, stops: false } }));
    list.sort((a, b) => order[a.result.status] - order[b.result.status]);
    const cards = list.map(({ check, result }) => {
      const text = { failed: "Failed", error: "Couldn't run", running: "Checking", waiting: "Not checked yet", passed: "Passed" }[result.status];
      const failed = result.status === "failed";
      const label = failed && !result.stops ? "Warning" : text;
      return h("section", { class: "check", "data-status": failed && !result.stops ? "warned" : result.status },
        h("div", { class: "check-line" }, h("span", { class: "dot" }), h("span", {}, checkText(check)), h("strong", {}, label)),
        failed || result.status === "error" ? h("p", {}, `${failed ? `${failureText(check, result.failures ?? 0)}. ` : ""}${result.stops ? "Nothing after this machine is built until it's fixed." : failed ? "This is only a warning, so the factory keeps going." : "This doesn't stop the factory, but nobody checked this."}`) : null,
        result.message ? h("pre", { class: "message" }, result.message) : null,
        canFix(project) && (failed || result.stops) ? h("div", { class: "actions" }, h("button", { onclick: () => this.events.onFollow(check.id) }, "Find the cause")) : null,
      );
    });
    // Show the evidence right away: the rows that broke each rule.
    await Promise.all(list.map(async ({ check, result }, i) => {
      if (result.status !== "failed") return;
      try {
        const rows = await api.failures(node.id, check.id, place);
        cards[i]!.append(rowTable(rows, rows.more ? `The first ${rows.rows.length} of ${count(result.failures ?? 0)}` : "", check.column));
      } catch (error) {
        cards[i]!.append(h("pre", { class: "message" }, (error as Error).message));
      }
    }));
    return cards;
  }
}

function codeView(node: ProjectNode, parts: Code[], place: Place): HTMLElement[] {
  if (!parts.length) return [note("No step makes this table, so there's no code to show.")];
  const isFile = (label: string) => /\.\w+$/.test(label);
  const code = h("pre", { class: "sql", tabindex: "0" });
  const hint = h("p", { class: "hint" });
  const pick = ({ label, text }: Code) => {
    const plain = label === "Command" || (isFile(label) && !/\.sql$/i.test(label));
    code.replaceChildren(!text ? "There's nothing to show, because this file has an error or is empty." : /\.py$/i.test(label) ? highlightPython(text) : plain ? h("code", {}, text) : highlight(text));
    code.scrollTop = 0;
    const where = label === "Command" ? "gremlin.yml" : isFile(label) ? label : node.file;
    hint.textContent = place ? `This is the copy that this ${"release" in place ? "release" : "try"} was made from. Your files can change in the meantime.`
      : where ? `Edit ${where} in your own editor. The factory follows as soon as you save.` : "";
  };
  pick(parts[0]!);
  // A step can run a whole folder of files.
  if (parts.length > 4) {
    const choose = h("select", { "aria-label": "File", onchange: () => pick(parts[choose.selectedIndex]!) }, ...parts.map(({ label }) => h("option", {}, label)));
    return [h("div", { class: "switch" }, choose), code, hint];
  }
  const buttons = parts.map((part, i) => h("button", { "aria-pressed": String(i === 0), onclick: () => {
    buttons.forEach((b, j) => b.setAttribute("aria-pressed", String(i === j)));
    pick(part);
  } }, part.label));
  return [h("div", { class: "switch" }, ...buttons), code, hint];
}

function columnTable(columns: (string | null)[][], node: ProjectNode): HTMLElement {
  return h("div", { class: "scroll", tabindex: "0" },
    h("table", {},
      h("thead", {}, h("tr", {}, ...["Column", "Empty", "Different values", "Lowest", "Highest"].map((t, i) => h("th", { scope: "col", class: i === 1 || i === 2 ? "number" : null }, t)))),
      h("tbody", {}, ...columns.map(([name, type, low, high, distinct, empty]) => {
        const share = Number(empty ?? 0);
        const about = Object.hasOwn(node.columns, name ?? "") ? node.columns[name ?? ""] : null;
        return h("tr", {},
          h("th", { scope: "row" }, name ?? "", h("small", {}, (type ?? "").toLowerCase()), about ? h("small", { class: "about" }, about) : null),
          h("td", { class: share > 0 ? "number marked" : "number" }, `${share === 0 ? 0 : share < 0.1 ? "<0.1" : share.toFixed(share < 10 ? 1 : 0)}%`),
          h("td", { class: "number" }, `~${count(Number(distinct ?? 0))}`),
          h("td", {}, low ?? h("i", {}, "empty")),
          h("td", {}, high ?? h("i", {}, "empty")),
        );
      })),
    ),
  );
}

export function duration(ms: number): string {
  if (ms < 1000) return `${ms} ms`;
  const seconds = Math.round(ms / 1000);
  return seconds < 60 ? `${(ms / 1000).toFixed(1)} s` : `${Math.floor(seconds / 60)} min ${seconds % 60} s`;
}

export function ago(seconds: number): string {
  const passed = Math.max(0, Date.now() / 1000 - seconds);
  if (passed < 60) return "just now";
  const [n, unit] = passed < 3600 ? [passed / 60, "minute"] : passed < 86_400 ? [passed / 3600, "hour"] : [passed / 86_400, "day"];
  const whole = Math.floor(n);
  return `${whole} ${unit}${whole === 1 ? "" : "s"} ago`;
}
