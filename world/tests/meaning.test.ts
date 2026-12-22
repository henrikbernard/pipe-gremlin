import { describe, expect, it } from "vitest";
import type { NodeState, Project, ProjectNode, Run } from "../src/api";
import { flowOf } from "../src/flow";
import { healthOf, problems, remark } from "../src/health";

const check = (name: string) => ({ id: name, name, column: "bike_id" });
const node = (id: string, more: Partial<ProjectNode> = {}): ProjectNode => ({
  id, name: id, kind: "table", file: null, description: "", tags: [], parents: [], checks: [], columns: {}, error: null, revision: "", ...more,
});
const built = (checks: NodeState["checks"] = {}): NodeState => ({ status: "built", rows: 5, ms: 1, finished_at: 1, message: null, checks });
const failed = (failures: number, stops = true) => ({ status: "failed" as const, failures, message: null, stops });
const passed = { status: "passed" as const, failures: 0, message: null, stops: false };
const broke = (stops: boolean) => ({ status: "error" as const, failures: null, message: "x", stops });
const idle: Run = { running: false, total: 0, done: 0, stopped: false, ms: 0, raid: null };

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
    name: "p", target: "dev", notices: [],
    nodes: [node("a"), node("b", { checks: [check("unique")] }), node("c", { checks: [check("not_null")] })],
  };
  it("asks for a first run", () => expect(remark(project, {}, idle).text).toContain("Press R"));
  it("leads to the first real problem and says what's wrong", () => {
    const states = { a: built(), b: built({ unique: failed(3) }), c: built({ not_null: failed(1, false) }) };
    expect(problems(project, states).map((n) => n.id)).toEqual(["b", "c"]);
    expect(remark(project, states, idle)).toEqual({ node: "b", text: "b: 3 values of bike_id appear more than once. (1 of 2)" });
    expect(remark(project, states, idle, 1).text).toBe("c: 1 row has no bike_id. (2 of 2)");
  });
  it("puts the check that holds everything up before a warning", () => {
    const both = { ...project, nodes: [node("a", { checks: [check("not_null"), check("unique")] })] };
    expect(remark(both, { a: built({ not_null: failed(1, false), unique: broke(true) }) }, idle).text).toBe("a: a check couldn't run.");
  });
  it("never claims checks passed that didn't run", () => {
    expect(remark(project, { a: built(), b: built(), c: built() }, idle).text).toContain("2 checks haven't run");
    const bare = { ...project, nodes: [node("a")] };
    expect(remark(bare, { a: built() }, idle).text).toContain("no checks");
    expect(remark(bare, { a: { ...built(), status: "skipped" } }, idle).text).toContain("1 machine hasn't been built");
  });
});
