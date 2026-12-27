import { describe, expect, it } from "vitest";
import type { Alarm, Attack, Fate, Project, ProjectNode, Report, Trial, Unclear } from "../src/api";
import { attackable, beltIn, checkIn, fateText, healthIn, openAttacks, raidOf, raidRemark, rawFor, rowsIn, sorted, triesOf, troubleIn, unseenIn, verdictText } from "../src/trial";

const node = (id: string, parents: string[] = [], more: Partial<ProjectNode> = {}): ProjectNode => ({
  id, name: id, kind: parents.length ? "table" : "seed", file: null, description: "", tags: [], parents, checks: [], columns: {}, error: null, revision: "",
  group: null, makers: [], breakable: !parents.length, lasts: false, ...more,
});
const project: Project = {
  name: "p", target: "dev", way: "dbt", notices: [],
  nodes: [
    node("orders"), node("unused"), node("clean", ["orders"], { checks: [{ id: "c1", name: "not_null", column: "amount" }] }),
    node("report", ["clean"]), node("live", ["clean"], { kind: "view" }), node("board", ["clean"], { kind: "exposure" }),
  ],
};
const [orders, unused, clean, report, live, board] = project.nodes as [ProjectNode, ProjectNode, ProjectNode, ProjectNode, ProjectNode, ProjectNode];
const fate = (state: Fate["state"], more: Partial<Fate> = {}): Fate => ({ state, before: 100, rows: 100, columns: [], readable: true, ...more });
const attack = (id: string): Attack => ({ id, trick: "empty", column: "amount", text: `${id} is sometimes empty` });
const alarm: Alarm = { node: "clean", check: "c1", step: null, stops: true, failures: 2, message: null, changed: [] };
const made = (id: string, more: Partial<Report> = {}): Report => ({
  ...attack(id), node: "orders", outcome: "missed", broken: 2, total: 100, alarms: [], nodes: { orders: fate("broken") }, reached: ["report"], far: [], waiting: [], outdated: false, raid: 1, ...more,
});
const lost = (id: string, more: Partial<Unclear> = {}): Unclear => ({ ...attack(id), why: "It took too long.", raid: 1, ...more });
const trial = (reports: Report[], unclear: Unclear[] = []): Trial => ({ reports, unclear, notes: [] });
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
  it("only says that a check is fine when it had a look", () => {
    const waiting = { status: "waiting", stops: false };
    expect(checkIn("report", "any", late)).toEqual(waiting);
    // This one is new, but something else stopped before the check had its turn.
    const halfway = { ...late, waiting: [["live", "c2"]] as [string, string][] };
    expect(checkIn("live", "c2", halfway)).toEqual(waiting);
    expect(checkIn("live", "c3", halfway)).toBeNull();
    expect(checkIn("clean", "c1", halfway)!.status).toBe("failed");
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
  it("doesn't call a machine fine when it couldn't follow it", () => {
    const nodes = [...project.nodes, node("piece", ["clean"], { kind: "ephemeral" }), node("wrong", ["clean"], { error: "no such model" }), node("last", ["live"])];
    const blind = made("x", { nodes: { orders: fate("broken"), clean: fate("broken"), board: fate("broken") } });
    const unseen = unseenIn(nodes, blind);
    expect([...unseen]).toEqual(["report", "live", "last"]);
    expect(nodes.map((n) => healthIn(n, blind, unseen))).toEqual(["tainted", null, "tainted", "idle", "idle", "tainted", null, null, "idle"]);
    // Its own check can still say something.
    expect(healthIn(clean, { ...blind, nodes: {}, alarms: [alarm] }, new Set(["clean"]))).toBe("bad");
    expect(beltIn("clean", "live", blind, unseen)).toEqual({ flow: null });
    expect(beltIn("live", "last", blind, unseen)).toEqual({ flow: null });
    expect(beltIn("clean", "board", blind, unseen)!.flow).not.toBeNull();
    expect(fateText({ ...project, nodes }, live, blind)).toBe("the gremlin can't tell what happened here. The notes below the attacks on orders say why.");
    expect(fateText({ ...project, nodes }, unused, blind)).toBeNull();
    expect(unseenIn(project.nodes, late).size).toBe(0);
  });
});

describe("what the gremlin says about it", () => {
  it("names who noticed and where it ended up", () => {
    expect(verdictText(project, late)).toBe('Noticed by "amount is never empty" on clean. By then it was already in live and board.');
    expect(verdictText(project, made("x"))).toBe("No check noticed, and it's in report.");
    expect(verdictText(project, made("x", { outcome: "caught", alarms: [{ ...alarm, check: null }], reached: [] }))).toBe("Noticed, because clean can't be built.");
    expect(verdictText(project, made("x", { outcome: "harmless", nodes: {} }))).toBe("There was nothing to break.");
    // A column can disappear from a table without rows.
    expect(verdictText(project, made("x", { outcome: "harmless", broken: 0 }))).toBe("Nothing that's made from it changed.");
    expect(verdictText(project, made("x", { outcome: "harmless", far: ["clean", "live"] }))).toBe("It got no further than clean and live.");
    expect(verdictText(project, made("x", { outcome: "caught", alarms: [alarm], reached: [], far: ["live"] }))).toBe('Noticed by "amount is never empty" on clean, but it did get to live.');
  });
  it("counts what slipped through", () => {
    const caught = made("c", { outcome: "caught" });
    const said = (...reports: Report[]) => raidRemark(project, "orders", trial(reports)).text;
    expect(said(made("a"), made("b"), caught)).toBe("I broke a copy of orders in 3 ways. 2 went unnoticed.");
    expect(said(made("a"), made("b"))).toContain("Nobody noticed.");
    expect(said(late, caught)).toContain("Your checks saw it all, but 1 too late.");
    expect(said(caught, caught)).toContain("Well done");
    expect(said(made("a"))).toBe("a is sometimes empty. No check noticed, and it's in report.");
    expect(said()).toContain("didn't get to");
  });
  it("never calls it well done when it isn't sure", () => {
    const [caught, harmless] = [made("c", { outcome: "caught" }), made("h", { outcome: "harmless" })];
    const said = (...reports: Report[]) => raidRemark(project, "orders", trial(reports, [lost("x"), lost("y")])).text;
    expect(said(made("a"), caught)).toBe("I broke a copy of orders in 4 ways. 1 went unnoticed. I can't tell what came of 2.");
    expect(said(late)).toBe("I broke a copy of orders in 3 ways. Your checks saw 1 too late. I can't tell what came of 2.");
    expect(said(caught, harmless)).toBe("I broke a copy of orders in 4 ways. I can't tell what came of 2. Your checks caught the rest.");
    expect(said(harmless)).toBe("I broke a copy of orders in 3 ways. I can't tell what came of 2. Nobody at the end of the line would notice the rest.");
    expect(said()).toBe("I broke a copy of orders in 2 ways. I can't tell what came of any of them.");
    expect(raidRemark(project, "orders", trial([], [lost("x")])).text).toBe("x is sometimes empty. I can't tell what came of that. It took too long.");
  });
  it("only talks about this time", () => {
    const before = trial([made("a"), made("b", { raid: 2 })], [lost("x"), lost("y", { raid: 2 })]);
    const now = raidOf(before, 2);
    expect([...now.reports, ...now.unclear].map(({ id }) => id)).toEqual(["b", "y"]);
    expect(raidOf(undefined, 2)).toEqual({ reports: [], unclear: [] });
  });
  it("only wants to break raw data that something uses", () => {
    expect(project.nodes.filter((n) => attackable(project, n))).toEqual([orders]);
    expect(rawFor(project, "report")).toBe(orders);
    expect(rawFor(project, "unused")).toBe(orders);
    expect(rawFor({ ...project, nodes: [unused] }, null)).toBeNull();
  });
  it("comes back to what's still open", () => {
    expect(openAttacks(project, {})!.text).toContain("Press X");
    expect(openAttacks(project, { orders: trial([made("a"), made("b")]) })!.text).toContain("2 attacks went unnoticed");
    expect(openAttacks(project, { orders: trial([made("a", { outdated: true })]) })!.text).toContain("Press X and I'll try again.");
    expect(openAttacks(project, { orders: trial([late], [lost("x")]) })!.text).toBe('orders: I couldn\'t tell what came of 1 attack. The first was "x is sometimes empty".');
    expect(openAttacks(project, { orders: trial([late]) })).toBeNull();
  });
  it("puts the worst first and what wasn't tried last", () => {
    const reports = [made("a", { outcome: "harmless" }), made("b", { outcome: "caught" }), made("c"), late];
    const tries = triesOf(["a", "b", "new", "x", "c", "amount"].map(attack), trial(reports, [lost("x")]));
    expect(tries.map(({ result }) => result)).toEqual(["harmless", "caught", "untried", "unclear", "missed", "too_late"]);
    expect(sorted(tries).map(({ attack }) => attack.id)).toEqual(["c", "amount", "x", "b", "a", "new"]);
  });
});

describe("an attack on someone's own code", () => {
  const by = (...steps: string[]) => ({ makers: steps.map((step) => ({ step, run: step })) });
  const own: Project = {
    ...project,
    way: "own",
    nodes: [
      node("SQL Server", [], { kind: "origin", breakable: false, ...by("load") }), node("raw", ["SQL Server"], { breakable: true, ...by("load") }),
      node("silver", ["raw"], by("tables", "silver")), node("names", ["raw"], by("tables", "silver")), node("sales", ["silver"], { kind: "view", ...by("marts") }),
      node("mail", ["sales"], { kind: "step", ...by("mail") }),
    ],
  };
  const [server, raw, silver, names, sales, mail] = own.nodes as [ProjectNode, ProjectNode, ProjectNode, ProjectNode, ProjectNode, ProjectNode];
  const held = { raw: fate("held"), silver: fate("held"), names: fate("held"), sales: fate("held"), mail: fate("held") };
  const step: Alarm = { node: "silver", check: null, step: "silver", stops: true, failures: null, message: "no such column", changed: [] };

  it("blames the step for everything that it makes", () => {
    const report = made("x", { node: "raw", outcome: "caught", alarms: [step], reached: [], nodes: { ...held, raw: fate("broken") } });
    expect(own.nodes.map((n) => healthIn(n, report))).toEqual([null, "tainted", "bad", "bad", "blocked", "blocked"]);
    expect(verdictText(own, report)).toBe("Noticed, because the step silver stopped with an error.");
    expect(troubleIn(report)).toBe("no such column");
    expect(fateText(own, names, report)).toBe("the step silver stopped with an error, so this still has its last good data.");
    expect(fateText(own, sales, report)).toContain("wasn't rebuilt");
    expect(fateText(own, mail, report)).toBe("it didn't run.");
    expect(fateText(own, server, report)).toBeNull();
  });
  it("says when a step stopped halfway", () => {
    const nodes = { ...held, raw: fate("broken"), silver: fate("broken", { rows: 0 }), sales: fate("broken", { rows: 0 }) };
    const report = made("x", { node: "raw", outcome: "too_late", alarms: [{ ...step, changed: ["silver"] }], reached: ["sales"], nodes });
    expect(verdictText(own, report)).toBe("Noticed, because the step silver stopped with an error. By then it was already in sales.");
    expect(fateText(own, silver, report)).toBe("the step silver stopped with an error. By then it had already changed this.");
    expect(fateText(own, sales, report)).toContain("0 rows instead of 100");
    // It made this one too, but that only shows what's in another table.
    expect(fateText(own, { ...sales, ...by("silver") }, report)).toBe("the step silver stopped with an error, but this shows broken data all the same.");
  });
  it("starts with what went wrong, wherever that is", () => {
    const said = (...lines: string[]) => troubleIn(made("x", { alarms: [{ ...step, message: lines.join("\n") }] }));
    const psql = ['psql:silver.sql:1: ERROR:  column "amount" does not exist', "LINE 1: SELECT", "        ^", "CONTEXT:  SQL function", "  one", "  two", "ERROR:  current transaction is aborted"];
    expect(said("BEGIN", ...psql)).toBe(psql.join("\n"));
    const python = ["psycopg.errors.UndefinedColumn: column does not exist", "LINE 1: SELECT", "        ^", "The command ended with code 1."];
    const trace = ["Traceback (most recent call last):", '  File "silver.py", line 3, in <module>', "KeyError: 'amount'", "", "During handling of the above exception, another exception occurred:", ""];
    expect(said(...trace, ...python)).toBe(python.join("\n"));
    expect(said("no database here", "The command ended with code 2.")).toBe("no database here\nThe command ended with code 2.");
  });
  it("first says what it means to break something", () => {
    expect(openAttacks(own, {})!.text).toContain("Press X to see how I could break a copy.");
    expect(openAttacks(own, { raw: trial([made("a", { node: "raw", outdated: true })]) })!.text).toContain("Press X to let me try again.");
  });
  it("knows that Postgres can say no", () => {
    const report = made("x", { node: "raw", outcome: "caught", alarms: [{ ...step, node: "raw", step: null }], reached: [], nodes: held });
    expect(verdictText(own, report)).toBe("Noticed, because Postgres wouldn't take it.");
    expect(fateText(own, raw, report)).toBe("Postgres wouldn't take it, so nothing after it ran.");
    expect(healthIn(raw, report)).toBe("bad");
    expect(beltIn("SQL Server", "raw", report)).toEqual({ flow: null });
  });
  it("doesn't hide what nobody can see", () => {
    const nodes = { raw: fate("broken"), silver: fate("broken"), names: fate("clean"), sales: fate("broken"), mail: fate("broken") };
    const report = made("x", { node: "raw", reached: ["sales"], nodes });
    expect(verdictText(own, report)).toBe("No check noticed, and it's in sales. mail worked with the broken data as well, and nobody can see what came of that.");
    expect(fateText(own, mail, report)).toContain("nobody can see what it did");
    expect(troubleIn(report)).toBeNull();
  });
});

describe("an attack on a dbt project on Postgres", () => {
  const by = (step: string, breakable = false) => ({ breakable, makers: [{ step, run: step }] });
  const shop: Project = {
    ...project,
    way: "dbt-on-postgres",
    nodes: [
      node("raw", [], { kind: "source", ...by("sources", true) }), node("staging", ["raw"], { kind: "view", ...by("dbt") }),
      node("sales", ["staging"], by("dbt")), node("recent", ["staging"], { kind: "view", ...by("dbt") }), node("on-run-end", [], { kind: "step", ...by("dbt") }),
    ],
  };
  const [raw, staging, sales, recent, hook] = shop.nodes as [ProjectNode, ProjectNode, ProjectNode, ProjectNode, ProjectNode];
  const gone = fate("broken", { readable: false, rows: null });
  const stopped: Alarm = { ...alarm, node: "staging", check: null, message: "column does not exist" };

  it("says that dbt couldn't build a model, and that a view is gone", () => {
    const report = made("x", { node: "raw", outcome: "too_late", alarms: [stopped], reached: ["recent"], nodes: { raw: fate("broken"), staging: gone, sales: fate("held"), recent: gone } });
    expect(verdictText(shop, report)).toBe("Noticed, because staging can't be built. But recent only gives errors now.");
    expect(fateText(shop, staging, report)).toBe("it can't be built any more, so nothing after it was rebuilt.");
    expect(fateText(shop, recent, report)).toBe("it only gives errors now.");
    expect(shop.nodes.map((n) => healthIn(n, report))).toEqual(["tainted", "bad", "blocked", "tainted", null]);
    const both = { ...report, reached: ["sales", "recent"] };
    expect(verdictText(shop, both)).toBe("Noticed, because staging can't be built. By then it was already in sales, and recent only gives errors now.");
    expect(verdictText(shop, { ...both, outcome: "missed", alarms: [] })).toBe("No check noticed, and it's in sales, and recent only gives errors now.");
    expect(verdictText(shop, { ...report, outcome: "missed", alarms: [], reached: ["staging", "recent"] })).toBe("No check noticed, and staging and recent only give errors now.");
    expect(rawFor(shop, sales.id)).toBe(raw);
  });
  it("knows what stopped", () => {
    const refused = made("x", { node: "raw", outcome: "caught", alarms: [{ ...stopped, node: "raw" }], reached: [], nodes: { raw: fate("held") } });
    expect(verdictText(shop, refused)).toBe("Noticed, because Postgres wouldn't take it.");
    const late = made("x", { node: "raw", outcome: "caught", alarms: [{ ...stopped, node: "on-run-end" }], reached: [], nodes: { raw: fate("broken") } });
    expect(verdictText(shop, late)).toBe("Noticed, because on-run-end stopped with an error.");
    const two = { ...late, alarms: [{ ...stopped, node: "sales" }, ...late.alarms] };
    expect(verdictText(shop, two)).toBe("Noticed, because sales can't be built, and 1 more thing went wrong.");
    expect(fateText(shop, hook, late)).toBe("it stopped with an error.");
    // Without anything from dbt about a model, all there is to say is that dbt itself stopped.
    const crashed = made("x", { node: "raw", outcome: "caught", alarms: [{ ...stopped, step: "dbt" }], reached: [], nodes: { raw: fate("broken"), sales: fate("held") } });
    expect(verdictText(shop, crashed)).toBe("Noticed, because the step dbt stopped with an error.");
    expect(fateText(shop, sales, crashed)).toBe("the step dbt stopped with an error, so this still has its last good data.");
  });
});
