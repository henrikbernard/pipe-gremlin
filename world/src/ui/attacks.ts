// What the gremlin did to a copy of a raw table, and whether anybody noticed.
import { api, type Attack, type Evidence, type Project, type ProjectNode, type Report, type Run, type Trial } from "../api";
import { count } from "../flow";
import { progressIn } from "../health";
import { happened, OUTCOME_TEXT, sorted, verdictText } from "../trial";
import { h } from "./dom";
import { note, recipe, rowTable, swap } from "./parts";

export interface AttackEvents {
  /** Everything there is when no attacks are named. */
  onAttack(node: string, attacks?: string[]): void;
  /** Shows on the factory floor what this attack did. */
  onWatch(node: string, attack: string): void;
}

export interface AttackView {
  project: Project;
  node: ProjectNode;
  trial: Trial | undefined;
  run: Run;
  /** The id of the release that this is about, and whatever happened to that is over. Null for the workshop. */
  release: string | null;
  /** While something is going on, nothing else can start. */
  busy: boolean;
  /** Changes when the table could have other columns, or when it's another table altogether. */
  version: string;
}

export class AttackList {
  readonly root = h("div", { class: "attacks" });
  private readonly intro = h("div", { class: "attack-intro" });
  private readonly list = h("div", { class: "attack-list" });
  private readonly notes = h("ul", { class: "hint attack-notes" });
  private view: AttackView | null = null;
  private attacks: Attack[] = [];
  private trouble: string | null = null;
  private asked = "";
  private opened: string | null = null;
  private readonly evidence = new Map<string, Evidence | string>();

  constructor(private readonly events: AttackEvents) {
    this.root.append(this.intro, this.list, this.notes);
  }

  /** Opens one attack and folds up the others. */
  unfold(id: string | null): void {
    this.opened = id;
  }

  draw(view: AttackView): void {
    const other = this.view?.node.id !== view.node.id;
    this.view = view;
    const asked = `${view.node.id} ${view.version}`;
    if (other) this.attacks = [];
    if (asked !== this.asked) {
      this.asked = asked;
      void this.fetch(view, asked);
    }
    this.redraw();
    if (other && this.opened) this.find(this.opened)?.scrollIntoView({ block: "nearest" });
  }

  private find(id: string): HTMLElement | null {
    return this.list.querySelector(`[data-attack="${CSS.escape(id)}"]`);
  }

  private async fetch({ node, release }: AttackView, asked: string): Promise<void> {
    let [attacks, trouble]: [Attack[], string | null] = [[], null];
    try {
      attacks = await api.attacks(node.id, release);
    } catch (error) {
      trouble = (error as Error).message;
    }
    if (asked !== this.asked) return;
    const first = this.attacks.length === 0;
    [this.attacks, this.trouble] = [attacks, trouble];
    this.redraw();
    if (first && this.opened) this.find(this.opened)?.scrollIntoView({ block: "nearest" });
  }

  private redraw(): void {
    const { node, trial, run, release, busy } = this.view!;
    const here = run.running && run.raid === node.id;
    const reports = trial?.reports ?? [];
    const stale = reports.some((r) => r.outdated);
    // After you stopped it halfway, it can pick up where it was.
    const left = this.attacks.filter((attack) => !reports.some((r) => r.id === attack.id)).map((attack) => attack.id);
    const some = reports.length > 0 && left.length > 0 && !stale;
    const label = here ? progressIn(run) : some ? `Try the other ${count(left.length)}` : reports.length ? "Try everything again" : `Break a copy in ${count(left.length)} ways`;
    const intro = [
      reports.length || here ? null : release ? note("The gremlin didn't attack this one.") : note(`Would your checks notice if ${node.name} arrived broken? The gremlin breaks a copy, builds everything after it in a throwaway database and looks at what comes out. Your data and your factory stay as they are.`),
      stale && !busy ? h("p", { class: "stale" }, "The project has changed since the gremlin was here. Try again to see what your checks notice now.") : null,
      this.trouble ? note(this.trouble) : null,
      this.attacks.length && !release ? h("div", { class: "actions" }, h("button", { class: left.length || stale ? "primary" : null, disabled: busy, onclick: () => this.events.onAttack(node.id, some ? left : []) }, label)) : null,
    ];
    swap(this.intro, ...intro.filter((part) => part !== null));

    // While the gremlin is busy everything stays in its place. Afterwards the worst comes first.
    const all = here ? this.attacks.map((attack) => ({ attack, report: reports.find((r) => r.id === attack.id) ?? null })) : sorted(this.attacks, trial);
    const items: HTMLElement[] = [];
    let group = "";
    for (const { attack, report } of all) {
      const title = report ? OUTCOME_TEXT[report.outcome] : "Not tried yet";
      if (!here && reports.length && title !== group) {
        const size = all.filter((other) => (other.report?.outcome ?? null) === (report?.outcome ?? null)).length;
        items.push(h("h3", {}, title, h("span", { class: "badge" }, String(size))));
        group = title;
      }
      // Under a heading, the verdict would say the same thing twice.
      items.push(this.card(attack, report, here ? title : ""));
    }
    swap(this.list, ...items);
    swap(this.notes, ...(trial?.notes ?? []).map((text) => h("li", {}, text)));
  }

  private card(attack: Attack, report: Report | null, verdict: string): HTMLElement {
    const { project, node, release, busy } = this.view!;
    const open = this.opened === attack.id;
    const toggle = () => {
      this.opened = this.opened === attack.id ? null : attack.id;
      // What couldn't be fetched may work the next time.
      for (const [key, found] of this.evidence) if (typeof found === "string") this.evidence.delete(key);
      this.redraw();
    };
    return h("section", { class: "fold", "data-outcome": report?.outcome ?? "untried", "data-attack": attack.id },
      h("button", { class: "fold-head", "aria-expanded": String(open), onclick: toggle }, h("span", { class: "dot" }), h("span", {}, attack.text), h("strong", {}, verdict)),
      open ? h("div", { class: "fold-body" },
        report ? h("p", {}, verdictText(project, report)) : null,
        h("div", { class: "actions" },
          report && happened(report) ? h("button", { disabled: busy, onclick: () => this.events.onWatch(node.id, attack.id) }, "Show on the map") : null,
          release ? null : h("button", { disabled: busy, onclick: () => this.events.onAttack(node.id, [attack.id]) }, report ? "Try again" : "Try only this one"),
        ),
        ...(report ? this.proof(project, attack, report) : []),
      ) : null,
    );
  }

  private proof(project: Project, attack: Attack, report: Report): HTMLElement[] {
    const { release, version } = this.view!;
    const key = JSON.stringify({ ...report, outdated: false, version: release ? version : "" });
    const found = this.evidence.get(key);
    if (found === undefined) {
      this.evidence.set(key, "Looking at the evidence…");
      api.evidence(report.node, report.id, release)
        .then((evidence) => this.evidence.set(key, evidence), (error: Error) => this.evidence.set(key, error.message))
        .then(() => this.view && this.redraw());
    }
    if (!found || typeof found === "string") return [note(found ?? "Looking at the evidence…")];
    const nameOf = (id: string) => project.nodes.find((n) => n.id === id)?.name ?? id;
    const parts: (HTMLElement | null)[] = [];
    if (found.sample?.rows.length) parts.push(h("h4", {}, "What the gremlin did"), rowTable(found.sample, `${count(report.broken)} of ${count(report.total)} rows`, attack.column));
    for (const { node, before, now } of found.changes) {
      parts.push(h("h4", {}, `What changed in ${nameOf(node)}`),
        before.rows.length ? rowTable(before, "Only in the good version") : null,
        now.rows.length ? rowTable(now, "Only in the broken version") : null);
    }
    const { advice } = found;
    if (advice) parts.push(h("h4", {}, "How your checks could notice"), h("p", {}, advice.text), advice.code ? advise(advice.code, advice.file, nameOf(report.node)) : null);
    return parts.filter((part) => part !== null);
  }
}

/** Something to paste into the project. Gremlin tried it on the good and on the broken data. */
function advise(code: string, path: string | null, name: string): HTMLElement {
  return recipe(code, path?.endsWith(".sql") ? `Save this as ${path}`
    : path ? `${name} is already listed in ${path}. Add only the lines that aren't there yet.`
    : "Add this to a .yml file in your models or seeds folder");
}
