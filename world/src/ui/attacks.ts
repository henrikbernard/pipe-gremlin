// What the gremlin did to a copy of a raw table, and whether anybody noticed.
import { api, type Advice, type Attack, type Evidence, type Place, type Project, type ProjectNode, type Report, type Run, type Trial } from "../api";
import { count } from "../flow";
import { canFix, isOwnCode, progressIn } from "../health";
import { happened, RESULT_TEXT, sorted, triesOf, troubleIn, verdictText, type Try } from "../trial";
import { h } from "./dom";
import { note, recipe, rowTable, swap } from "./parts";

export interface AttackEvents {
  /** Everything there is when no attacks are named. */
  onAttack(node: string, attacks?: string[]): void;
  /** Shows on the factory floor what this attack did. */
  onWatch(node: string, attack: string): void;
  /** Tries the check that would have noticed an attack. */
  onCheck(node: string, attack: string): void;
}

export interface AttackView {
  project: Project;
  node: ProjectNode;
  trial: Trial | undefined;
  run: Run;
  /** Null for the workshop. Whatever happened to a release is over. */
  place: Place;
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

  private async fetch({ node, place }: AttackView, asked: string): Promise<void> {
    let [attacks, trouble]: [Attack[], string | null] = [[], null];
    try {
      attacks = await api.attacks(node.id, place);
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
    const { project, node, trial, run, place, busy } = this.view!;
    const here = run.running && run.raid === node.id;
    const tries = triesOf(this.attacks, trial);
    const stale = trial?.reports.some((r) => r.outdated) ?? false;
    // After you stopped it halfway, it can pick up where it was.
    const left = tries.filter(({ result }) => result === "untried").map(({ attack }) => attack.id);
    const been = tries.length > left.length;
    const some = been && left.length > 0 && !stale;
    const label = here ? progressIn(run) : some ? `Try the other ${count(left.length)}` : been ? "Try everything again" : `Break a copy in ${count(left.length)} ways`;
    const intro = [
      been || here ? null : place ? note("The gremlin didn't attack this one.") : note(`Would your checks notice if ${node.name} arrived broken? ${isOwnCode(project) ? OWN_CODE : "The gremlin breaks a copy, builds everything after it in a throwaway database and looks at what comes out. Your data and your factory stay as they are."}`),
      stale && !busy ? h("p", { class: "stale" }, "The project has changed since the gremlin was here. Try again to see what your checks notice now.") : null,
      this.trouble ? note(this.trouble) : null,
      this.attacks.length && !place ? h("div", { class: "actions" }, h("button", { class: left.length || stale ? "primary" : null, disabled: busy, onclick: () => this.events.onAttack(node.id, some ? left : []) }, label)) : null,
    ];
    swap(this.intro, ...intro.filter((part) => part !== null));

    // While the gremlin is busy everything stays in its place. Afterwards the worst comes first.
    const items: HTMLElement[] = [];
    let group = "";
    for (const one of here ? tries : sorted(tries)) {
      const title = RESULT_TEXT[one.result];
      if (!here && been && title !== group) {
        const size = tries.filter(({ result }) => result === one.result).length;
        items.push(h("h3", {}, title, h("span", { class: "badge" }, String(size))));
        group = title;
      }
      // What an earlier raid found stays until this one gets there.
      const found = one.report ?? one.unclear;
      const old = here && found !== null && found.raid !== run.raid_number;
      // Under a heading, the verdict would say the same thing twice.
      items.push(this.card(one, here ? title + (old ? ", last time" : "") : "", old));
    }
    swap(this.list, ...items);
    swap(this.notes, ...(trial?.notes ?? []).map((text) => h("li", {}, text)));
  }

  private card({ attack, report, unclear, result }: Try, verdict: string, old: boolean): HTMLElement {
    const { project, node, place, busy } = this.view!;
    const open = this.opened === attack.id;
    const said = report && troubleIn(report);
    const toggle = () => {
      this.opened = this.opened === attack.id ? null : attack.id;
      // What couldn't be fetched may work the next time.
      for (const [key, found] of this.evidence) if (typeof found === "string") this.evidence.delete(key);
      this.redraw();
    };
    return h("section", { class: old ? "fold last-time" : "fold", "data-outcome": result, "data-attack": attack.id },
      h("button", { class: "fold-head", "aria-expanded": String(open), onclick: toggle }, h("span", { class: "dot" }), h("span", {}, attack.text), h("strong", {}, verdict)),
      open ? h("div", { class: "fold-body" },
        report ? h("p", {}, verdictText(project, report)) : unclear ? h("p", {}, unclear.why) : null,
        said ? h("pre", { class: "message" }, said) : null,
        h("div", { class: "actions" },
          report && happened(report) ? h("button", { disabled: busy, onclick: () => this.events.onWatch(node.id, attack.id) }, "Show on the map") : null,
          place ? null : h("button", { disabled: busy, onclick: () => this.events.onAttack(node.id, [attack.id]) }, report || unclear ? "Try again" : "Try only this one"),
        ),
        ...(report ? this.proof(project, attack, report) : []),
      ) : null,
    );
  }

  private proof(project: Project, attack: Attack, report: Report): HTMLElement[] {
    const { place, version, busy } = this.view!;
    const key = JSON.stringify({ ...report, outdated: false, version: place ? version : "" });
    const found = this.evidence.get(key);
    if (found === undefined) {
      this.evidence.set(key, "Looking at the evidence…");
      api.evidence(report.node, report.id, place)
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
    if (advice) {
      const canTry = advice.code !== null && !place && canFix(project);
      parts.push(h("h4", {}, "How your checks could notice"), h("p", {}, advice.text), ...advise(advice, nameOf(report.node)),
        canTry ? h("div", { class: "actions" }, h("button", { disabled: busy, title: "After that, the gremlin can put it in the file for you", onclick: () => this.events.onCheck(report.node, report.id) }, "Try this check in a copy")) : null);
    }
    return parts.filter((part) => part !== null);
  }
}

const OWN_CODE = "The gremlin breaks it in a copy of the database, runs every step after it again and looks at what comes out. Your database stays as it is. The steps do run for real: three times with good data, and once for every attack. So one that sends something out does that every time.";

/** Something to paste into the project. Gremlin tried it on the good and on the broken data. */
function advise({ code, file, listing }: Advice, name: string): HTMLElement[] {
  if (!code) return [];
  const missing = "Add only the lines that aren't there yet.";
  const where = file?.endsWith(".sql") ? `Save this as ${file}`
    : file === "gremlin.yml" ? `This goes in gremlin.yml. ${missing}`
    : file ? `${name} is already listed in ${file}. ${missing}`
    : "Add this to a .yml file in your models or seeds folder";
  return [recipe(code, where), ...(listing ? [recipe(listing, `And this goes in gremlin.yml. ${missing}`)] : [])];
}
