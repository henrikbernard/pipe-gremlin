import { describe, expect, it } from "vitest";
import type { Alarm, Attack, Fate, Project, ProjectNode, Report } from "../src/api";
import { attackable, beltIn, checkIn, fateText, healthIn, openAttacks, raidRemark, rawFor, rowsIn, sorted, verdictText } from "../src/trial";

const node = (id: string, parents: string[] = [], more: Partial<ProjectNode> = {}): ProjectNode => ({
  id, name: id, kind: parents.length ? "table" : "seed", file: null, description: "", tags: [], parents, checks: [], columns: {}, error: null, revision: "",
  group: null, makers: [], breakable: !parents.length, ...more,
});
const project: Project = {
  name: "p", target: "dev", notices: [],
  nodes: [
    node("orders"), node("unused"), node("clean", ["orders"], { checks: [{ id: "c1", name: "not_null", column: "amount" }] }),
    node("report", ["clean"]), node("live", ["clean"], { kind: "view" }), node("board", ["clean"], { kind: "exposure" }),
  ],
};
const [orders, unused, clean, report, live, board] = project.nodes as [ProjectNode, ProjectNode, ProjectNode, ProjectNode, ProjectNode, ProjectNode];
const fate = (state: Fate["state"], more: Partial<Fate> = {}): Fate => ({ state, before: 100, rows: 100, columns: [], readable: true, ...more });
const attack = (id: string): Attack => ({ id, trick: "empty", column: "amount", text: `${id} is sometimes empty` });
const alarm: Alarm = { node: "clean", check: "c1", stops: true, failures: 2, message: null };
const made = (id: string, more: Partial<Report> = {}): Report => ({
  ...attack(id), node: "orders", outcome: "missed", broken: 2, total: 100, alarms: [], nodes: { orders: fate("broken") }, reached: ["report"], outdated: false, raid: 1, ...more,
});
/** The check on clean goes off, but the view and the dashboard read clean all the same. */
const late = made("amount", {
  outcome: "too_late", alarms: [alarm], reached: ["live", "board"],
  nodes: {
    orders: fate("broken"), clean: fate("broken", { columns: ["amount"] }), report: fate("held"),
    live: fate("broken", { rows: 98 }), board: fate("broken", { before: null, rows: null }),
  },
});

describe("a trial on the floor", () => {
  it("shows where the broken data went and who stopped it", () => {
    expect(project.nodes.map((n) => healthIn(n, late))).toEqual(["tainted", null, "bad", "blocked", "tainted", "tainted"]);
    expect(checkIn("clean", "c1", late)).toEqual({ status: "failed", stops: true });
    expect(checkIn("clean", "other", late)).toBeNull();
  });
  it("only colours belts that carry broken data to someone who takes it", () => {
    expect(beltIn("orders", "clean", late)!.flow).not.toBeNull();
    expect(beltIn("clean", "report", late)).toEqual({ flow: null });
    expect(beltIn("clean", "board", late)!.flow).not.toBeNull();
    // A machine that wasn't rebuilt didn't take anything from its healthy neighbours either.
    expect(beltIn("unused", "report", late)).toEqual({ flow: null });
    // Nothing is wrong with these, so they go on as always.
    expect(beltIn("unused", "clean", late)).toBeNull();
    expect(beltIn("report", "x", late)).toBeNull();
    const gone = made("x", { nodes: { orders: fate("broken"), clean: fate("broken", { readable: false, rows: null }), live: fate("broken") } });
    expect(beltIn("clean", "live", gone)).toEqual({ flow: null });
  });
  it("says for every machine what happened to it", () => {
    expect(fateText(project, orders, late)).toBe("the gremlin broke 2 of its 100 rows.");
    expect(fateText(project, clean, late)).toContain('"amount is never empty" on clean went off');
    expect(fateText(project, report, late)).toContain("last good data");
    expect(fateText(project, live, late)).toBe("it has 98 rows instead of 100, and nobody stopped it.");
    expect(fateText(project, board, late)).toBe("it shows broken data from clean.");
    expect(fateText(project, unused, late)).toBeNull();
    const changed = (columns: string[]) => fateText(project, live, made("x", { nodes: { live: fate("broken", { columns }) } }));
    expect(changed(["a", "b"])).toBe("a and b changed, and nobody stopped it.");
    expect(changed(["a", "b", "c", "d"])).toBe("a, b and more changed, and nobody stopped it.");
    expect(changed([])).toBe("its rows changed, and nobody stopped it.");
    expect(rowsIn(fate("broken", { rows: 1 }))).toBe("100 → 1 row");
    expect(rowsIn(fate("held"))).toBe("100 rows");
    expect(rowsIn(fate("broken", { readable: false, rows: null }))).toBe("only errors");
  });
});

describe("what the gremlin says about it", () => {
  it("names who noticed and where it ended up", () => {
    expect(verdictText(project, late)).toBe('Noticed by "amount is never empty" on clean. By then it was already in live and board.');
    expect(verdictText(project, made("x"))).toBe("No check noticed, and it's in report.");
    expect(verdictText(project, made("x", { outcome: "caught", alarms: [{ ...alarm, check: null }], reached: [] }))).toBe("Noticed, because clean can't be built.");
    expect(verdictText(project, made("x", { outcome: "harmless", nodes: {} }))).toBe("There was nothing to break.");
    // A column can disappear from a table without rows.
    expect(verdictText(project, made("x", { outcome: "harmless", broken: 0 }))).toBe("Nothing at the end of the line changed.");
  });
  it("counts what slipped through", () => {
    const caught = made("c", { outcome: "caught" });
    expect(raidRemark(project, "orders", [made("a"), made("b"), caught]).text).toBe("I broke a copy of orders in 3 ways. 2 went unnoticed.");
    expect(raidRemark(project, "orders", [made("a"), made("b")]).text).toContain("Nobody noticed.");
    expect(raidRemark(project, "orders", [late, caught]).text).toContain("1 too late");
    expect(raidRemark(project, "orders", [caught, caught]).text).toContain("Well done");
    expect(raidRemark(project, "orders", [made("a")]).text).toBe("a is sometimes empty. No check noticed, and it's in report.");
    expect(raidRemark(project, "orders", []).text).toContain("didn't get to");
  });
  it("only wants to break raw data that something uses", () => {
    expect(project.nodes.filter((n) => attackable(project, n))).toEqual([orders]);
    expect(rawFor(project, "report")).toBe(orders);
    expect(rawFor(project, "unused")).toBe(orders);
    expect(rawFor({ ...project, nodes: [unused] }, null)).toBeNull();
  });
  it("comes back to what's still open", () => {
    expect(openAttacks(project, {})!.text).toContain("Press X");
    const trial = (reports: Report[]) => ({ orders: { reports, notes: [] } });
    expect(openAttacks(project, trial([made("a"), made("b")]))!.text).toContain("2 attacks went unnoticed");
    expect(openAttacks(project, trial([made("a", { outdated: true })]))!.text).toContain("try again");
    expect(openAttacks(project, trial([late]))).toBeNull();
  });
  it("puts the worst first and what wasn't tried last", () => {
    const reports = [made("a", { outcome: "harmless" }), made("b", { outcome: "caught" }), made("c"), late];
    const order = sorted(["a", "b", "new", "c", "amount"].map(attack), { reports, notes: [] }).map(({ attack }) => attack.id);
    expect(order).toEqual(["c", "amount", "b", "a", "new"]);
  });
});
