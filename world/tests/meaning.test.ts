import { describe, expect, it } from "vitest";
import type { NodeState, Project, ProjectNode, Run } from "../src/api";
import { flowOf } from "../src/flow";
import { healthOf, healthText, isDbtOnPostgres, isInDbt, isLeftOut, isMissing, isOwnCode, lastsText, makersText, problems, remark } from "../src/health";

const check = (name: string) => ({ id: name, name, column: "bike_id" });
const node = (id: string, more: Partial<ProjectNode> = {}): ProjectNode => ({
  id, name: id, kind: "table", file: null, description: "", tags: [], parents: [], checks: [], columns: {}, error: null, revision: "",
  group: null, makers: [], breakable: false, lasts: false, ...more,
});
const built = (checks: NodeState["checks"] = {}): NodeState => ({ status: "built", rows: 5, ms: 1, finished_at: 1, message: null, checks });
const failed = (failures: number, stops = true) => ({ status: "failed" as const, failures, message: null, stops });
const passed = { status: "passed" as const, failures: 0, message: null, stops: false };
const broke = (stops: boolean) => ({ status: "error" as const, failures: null, message: "x", stops });
const idle: Run = { running: false, total: 0, done: 0, stopped: false, ms: 0, raid: null, raid_number: 0, now: null };

describe("belts", () => {
  it("shows more rows as faster, fuller belts at every size", () => {
    const sizes = [50, 5e3, 5e5, 5e7].map(flowOf);
    for (let i = 1; i < sizes.length; i++) {
      expect(sizes[i]!.speed).toBeGreaterThan(sizes[i - 1]!.speed);
      expect(sizes[i]!.spacing).toBeLessThan(sizes[i - 1]!.spacing);
    }
  });
  it("sends exactly as many items as there are rows when there are only a few", () => {
    expect(flowOf(3)).toMatchObject({ filled: 3, cycle: 14 });
    expect(flowOf(0).filled).toBe(0);
  });
});

describe("health", () => {
  it("is only good when nothing is wrong", () => {
    const n = node("trips", { checks: [check("unique"), check("not_null")] });
    expect(healthOf(n, undefined)).toBe("idle");
    expect(healthOf(n, built({}))).toBe("unchecked");
    expect(healthOf(n, built({ unique: passed, not_null: passed }))).toBe("good");
    expect(healthOf(node("no checks"), built())).toBe("good");
    expect(healthOf(n, built({ unique: failed(2) }))).toBe("bad");
    expect(healthOf(n, built({ not_null: failed(2, false) }))).toBe("warning");
    // A check Gremlin can't do yet says nothing. One that breaks holds up the factory.
    expect(healthOf(n, built({ unique: broke(false) }))).toBe("warning");
    expect(healthOf(n, built({ unique: broke(true) }))).toBe("bad");
    expect(healthOf(node("x", { error: "Line 1" }), undefined)).toBe("bad");
  });
});

describe("the gremlin", () => {
  const project: Project = {
    name: "p", target: "dev", way: "dbt", notices: [],
    nodes: [node("a"), node("b", { checks: [check("unique")] }), node("c", { checks: [check("not_null")] })],
  };
  it("asks for a first run", () => expect(remark(project, {}, idle).text).toContain("Press R"));
  it("leads to the first real problem and says what's wrong", () => {
    const states = { a: built(), b: built({ unique: failed(3) }), c: built({ not_null: failed(1, false) }) };
    expect(problems(project, states).map((n) => n.id)).toEqual(["b", "c"]);
    const more = "Press F and I'll show you where it starts.";
    expect(remark(project, states, idle)).toEqual({ node: "b", text: `b: 3 values of bike_id appear more than once. (1 of 2) ${more}` });
    expect(remark(project, states, idle, 1).text).toBe(`c: 1 row has no bike_id. (2 of 2) ${more}`);
    // The same about a release that isn't on the floor, or a project where Gremlin can't do that.
    expect(remark(project, states, idle, 0, false).text).toBe("b: 3 values of bike_id appear more than once. (1 of 2)");
    expect(remark({ ...project, way: "dbt-on-postgres" }, states, idle).text).not.toContain("Press F");
  });
  it("offers to try a change first, where that's possible", () => {
    const states = { a: built(), b: { ...built({ unique: passed }), status: "changed" as const }, c: built({ not_null: passed }) };
    expect(remark(project, states, idle)).toEqual({ node: "b", text: "b has changed since it was built. Press T to see what that does, or R to rebuild." });
    expect(remark({ ...project, way: "own" }, states, idle).text).toBe("b has changed since it was built. Press R to rebuild.");
  });
  it("puts the check that holds everything up before a warning", () => {
    const both = { ...project, nodes: [node("a", { checks: [check("not_null"), check("unique")] })] };
    expect(remark(both, { a: built({ not_null: failed(1, false), unique: broke(true) }) }, idle, 0, false).text).toBe("a: a check couldn't run.");
  });
  it("never claims checks passed that didn't run", () => {
    expect(remark(project, { a: built(), b: built(), c: built() }, idle).text).toContain("2 checks haven't run");
    const bare = { ...project, nodes: [node("a")] };
    expect(remark(bare, { a: built() }, idle).text).toContain("no checks");
    expect(remark(bare, { a: { ...built(), status: "skipped" } }, idle).text).toContain("1 machine hasn't been built");
  });
});

describe("a pipeline of someone's own code", () => {
  const makers = [{ step: "load", run: "python load.py" }];
  const project = (nodes: ProjectNode[]): Project => ({ name: "p", target: "workshop", way: "own", notices: [], nodes });

  it("is told apart from a dbt project", () => {
    expect(isOwnCode({ ...project([node("a")]), way: "dbt" })).toBe(false);
    expect(isOwnCode(project([node("origin.till", { kind: "origin", makers }), node("a", { makers })]))).toBe(true);
  });

  it("doesn't say that another system was built", () => {
    expect(healthText(node("a", { kind: "origin" }), "good")).toBe("Loaded");
    expect(healthText(node("a", { kind: "step" }), "idle")).toBe("Hasn't run yet");
    expect(healthText(node("a", { kind: "origin" }), "bad")).toBe("Broken");
    expect(healthText(node("a"), "good")).toBe("Built");
  });

  it("says that a step stopped, and not that a table can't be built", () => {
    const wrong: NodeState = { ...built(), status: "error", message: "boom" };
    expect(remark(project([node("a", { makers })]), { a: wrong }, idle).text).toBe("a: the step that makes it stopped with an error.");
    expect(remark(project([node("a", { makers, kind: "step" })]), { a: wrong }, idle).text).toBe("a: it stopped with an error.");
    expect(remark(project([node("a")]), { a: wrong }, idle).text).toBe("a: it can't be built.");
  });

  it("says which step is running", () => {
    const run: Run = { ...idle, running: true, total: 4, done: 1, now: "silver" };
    expect(remark(project([node("a", { makers })]), {}, run).text).toBe("Running silver. 1 of 4 done.");
  });
});

describe("a pipeline with dbt as one of its steps", () => {
  const by = (...steps: string[]) => ({ makers: steps.map((step) => ({ step, run: step })) });
  const [raw, shops, sales, daily] = [
    node("raw.orders", by("load")), node("raw.shops", { kind: "source" }), node("sales", by("models")), node("reports.daily", by("tables", "report")),
  ];
  const project: Project = { name: "p", target: "workshop", way: "own", dbt: "models", notices: [], nodes: [raw, shops, sales, daily] };
  const duck: Project = { name: "p", target: "dev", way: "dbt", notices: [], nodes: [shops, sales] };
  const wrong: NodeState = { ...built(), status: "error", message: "boom" };

  it("knows who makes what", () => {
    expect(project.nodes.map((n) => isInDbt(project, n))).toEqual([false, false, true, false]);
    expect(project.nodes.map((n) => makersText(project, n))).toEqual([
      "Made by the step load", null, "Made by dbt in the step models", "Made by the steps tables and report",
    ]);
    // dbt can have a model for a table that a script writes in as well.
    expect(makersText(project, node("a", by("models", "report")))).toBe("Made by the steps models and report");
    // Something outside the project that uses the data.
    expect(makersText(project, node("dashboard", { kind: "exposure", ...by("models") }))).toBeNull();
    expect(makersText({ ...project, way: "dbt-on-postgres", dbt: "dbt" }, node("a", by("dbt")))).toBeNull();
    expect([isInDbt(duck, node("a")), makersText(duck, node("a"))]).toEqual([false, null]);
  });

  it("only blames a step for what it makes itself", () => {
    expect(remark(project, { "raw.orders": wrong }, idle).text).toBe("raw.orders: the step that makes it stopped with an error.");
    expect(remark(project, { sales: wrong }, idle).text).toBe("sales: it can't be built.");
  });

  it("waits for a raw table that no step brings in", () => {
    expect(project.nodes.map((n) => [isMissing(project, n), isLeftOut(project, n)])).toEqual([[false, false], [true, false], [false, false], [false, false]]);
    expect(isMissing(duck, shops)).toBe(false);
    const rest = { "raw.orders": built(), sales: built(), "reports.daily": built() };
    expect(remark(project, rest, idle).text).toContain("1 machine hasn't been built yet");
    expect(remark({ ...project, nodes: [raw, { ...shops, error: "no step makes it" }, sales, daily] }, rest, idle).text).toBe("raw.shops: it can't be built.");
  });
});

describe("a dbt project on Postgres", () => {
  const makers = [{ step: "sources", run: "Copy raw.a" }];
  const raw = node("raw.a", { kind: "source", makers });
  const unused = node("raw.b", { kind: "source" });
  const project: Project = { name: "p", target: "workshop", way: "dbt-on-postgres", notices: [], nodes: [raw, unused, node("a", { makers: [{ step: "dbt", run: "dbt build" }] })] };

  it("is told apart from someone's own code, and from dbt on DuckDB", () => {
    expect([isOwnCode(project), isDbtOnPostgres(project)]).toEqual([false, true]);
    expect(isDbtOnPostgres({ ...project, way: "dbt" })).toBe(false);
    expect(isOwnCode({ ...project, way: "own" })).toBe(true);
    expect(remark({ ...project, nodes: [unused] }, {}, idle).text).not.toContain("hasn't");
  });

  it("only makes some of its tables from scratch when someone asks for that", () => {
    const text = (...nodes: ProjectNode[]) => lastsText({ ...project, nodes });
    const [seed, table] = [node("s", { kind: "seed", lasts: true }), node("i", { kind: "incremental", lasts: true })];
    expect([text(node("t"), seed, table), text(table), text(seed)]).toEqual(["incremental tables and seeds", "incremental tables", "seeds"]);
    // On DuckDB, a seed is new every time. And some models never start over.
    expect(text(node("s", { kind: "seed" }), node("i", { kind: "incremental" }))).toBe("");
  });

  it("doesn't wait for a raw table that nothing uses", () => {
    expect([isLeftOut(project, unused), isLeftOut(project, raw)]).toEqual([true, false]);
    expect(remark(project, { "raw.a": built(), a: built() }, idle).text).toContain("Everything is built.");
    expect(remark(project, { "raw.a": built() }, idle).text).toContain("1 machine hasn't");
  });

  it("says that raw data is copied, and what dbt couldn't build", () => {
    expect([healthText(raw, "idle"), healthText(raw, "good"), healthText(node("a", { kind: "source" }), "good")]).toEqual(["Not copied yet", "Copied", "Built"]);
    const wrong: NodeState = { ...built(), status: "error", message: "boom" };
    expect(remark(project, { "raw.a": built(), a: wrong }, idle).text).toBe("a: it can't be built.");
  });
});
