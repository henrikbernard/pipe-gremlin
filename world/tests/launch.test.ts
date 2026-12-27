import { describe, expect, it } from "vitest";
import type { Cargo, Column, Entry, Pad, Project, Run, Stage } from "../src/api";
import { changed, differences, EMPTY, LAUNCH_PAD, namesText, padRemark, platesOf, progressText, rocketOn, rowsOf, shellWord, summary, targetRecipe, waitingText, working } from "../src/launch";

const column = (name: string): Column => ({ name, type: "INTEGER" });
const cargo = (node: string, change: Cargo["change"], more: Partial<Cargo> = {}): Cargo => ({
  node: `model.${node}`, name: `main.${node}`, kind: "table", change, before: change === "new" ? null : 10, after: 10,
  arriving: null, leaving: null, added: [], gone: [], retyped: [], values: [], tiny: false, lost: [], ...more,
});
const pad = (stage: Stage, more: Partial<Pad> = {}): Pad => ({ ...EMPTY, stage, id: "1", target: "prod", ...more });
const run = (done: number, total: number, more: Partial<Run> = {}): Run => ({ running: true, total, done, stopped: false, ms: 0, raid: null, raid_number: 0, now: null, ...more });

describe("what a release changes", () => {
  it("gives the numbers from production and from the release", () => {
    expect(rowsOf(cargo("a", "changed", { before: 1200, after: 1 }))).toBe("1,200 → 1 row");
    expect(rowsOf(cargo("a", "changed"))).toBe("10 rows");
    expect(rowsOf(cargo("a", "new"))).toBe("10 rows");
    // Nobody counts the rows of a view.
    expect(rowsOf(cargo("a", "changed", { before: null, after: null }))).toBe("");
  });
  it("names everything that's different, and what breaks", () => {
    const item = cargo("a", "changed", {
      before: 10, after: 12, arriving: 3, leaving: 1, added: [column("size")], gone: [column("kind"), column("twice")],
      retyped: [["amount", "DOUBLE", "INTEGER"]], values: ["day"], lost: ["the index by_day"],
    });
    expect(differences(item)).toEqual([
      "It goes from 10 to 12 rows.",
      "3 rows are new, and 1 row goes. A row that changes counts as both.",
      "It gets the column size.",
      "It loses the columns kind and twice. Whatever reads that breaks.",
      "amount was DOUBLE and becomes INTEGER.",
      "There are other values in day.",
      "It loses the index by_day.",
    ]);
  });
  it("always has something to say", () => {
    for (const change of ["new", "changed", "shuffled", "same", "gone"] as const) {
      expect(differences(cargo("a", change)).join("")).not.toBe("");
      expect(differences(cargo("a", change, { before: null, after: null })).join("")).not.toMatch(/null|undefined|NaN/);
    }
    expect(differences(cargo("a", "changed", { tiny: true }))).toEqual(["Nothing differs by more than a millionth."]);
  });
  it("never says that a view shows the same when only its query is", () => {
    expect(differences(cargo("a", "same"))).toEqual(["Production has exactly this already."]);
    expect(differences(cargo("a", "same", { kind: "view", after: 12 }))).toEqual(["The query behind it stays the same.", "It goes from 10 to 12 rows, because of what it reads."]);
    expect(differences(cargo("a", "same", { kind: "view" })).join(" ")).not.toContain("exactly");
  });
  it("gives a command that means one target", () => {
    expect(["prod", "prod-eu.west", "productie_ü"].map(shellWord)).toEqual(["prod", "prod-eu.west", "productie_ü"]);
    expect(shellWord("prod west")).toBe("'prod west'");
    expect(shellWord("it's; rm -rf ~")).toBe("'it'\\''s; rm -rf ~'");
  });
  it("shows what a target for production looks like", () => {
    const project = (way: Project["way"]): Project => ({ name: "my shop", target: "dev", way, notices: [], nodes: [] });
    expect(targetRecipe(project("dbt")).code).toBe("    prod:\n      type: duckdb\n      path: my_shop_prod.duckdb");
    expect(targetRecipe(project("own")).code).toBe("targets:\n  prod: PROD_DB");
    const { code, where } = targetRecipe(project("dbt-on-postgres"));
    expect(code.split("\n").slice(0, 3)).toEqual(["    prod:", "      type: postgres", "      host: \"{{ env_var('PROD_HOST') }}\""]);
    expect(code).toContain("dbname: my_shop\n");
    expect(where).toContain("profiles.yml");
  });
  it("sums it up", () => {
    const items = [cargo("a", "new"), cargo("b", "changed"), cargo("c", "shuffled"), cargo("d", "same")];
    expect(summary(pad("ready", { cargo: [...items, cargo("e", "gone", { after: null })] }))).toBe("Of 5 tables and views, 1 is new, 2 change, 1 goes away and 1 stays the same.");
    expect(summary(pad("ready", { cargo: items }))).toBe("Of 4 tables and views, 1 is new, 2 change and 1 stays the same.");
    expect(summary(pad("ready", { cargo: [cargo("a", "changed")] }))).toBe("Of 1 table or view, 1 changes.");
    expect(summary(pad("ready", { cargo: [cargo("d", "same")] }))).toBe("No table or view changes.");
    expect(changed(pad("ready", { cargo: items })).map((item) => item.node)).toEqual(["model.a", "model.b", "model.c"]);
  });
  it("leaves out a long list, but never the schema that matters", () => {
    expect(namesText(["main.a"])).toBe("a");
    expect(namesText(["main.a", "extra.main.b"])).toBe("a and extra.main.b");
    expect(namesText(["a", "b", "c", "d"])).toBe("a, b, c and d");
    expect(namesText(["a", "b", "c", "d", "e"])).toBe("a, b, c and 2 more");
  });
});

describe("the launch pad", () => {
  const cargoes = [cargo("a", "new"), cargo("b", "same")];
  it("has no rocket without a release, and a whole one only when it's ready", () => {
    expect(rocketOn(EMPTY, null)).toEqual({ built: 0, health: "idle", cargo: [], plate: "" });
    // What the last release left behind says nothing about this one.
    expect(rocketOn(EMPTY, run(5, 5, { running: false })).built).toBe(0);
    const steps = [
      rocketOn(pad("building"), null), rocketOn(pad("building"), run(0, 4)), rocketOn(pad("building"), run(3, 4)), rocketOn(pad("building"), run(4, 4)),
      rocketOn(pad("comparing"), run(4, 4, { running: false })), rocketOn(pad("attacking"), run(1, 9, { raid: "a" })), rocketOn(pad("ready"), null),
    ].map((rocket) => rocket.built);
    steps.slice(1).forEach((built, i) => expect(built).toBeGreaterThanOrEqual(steps[i]!));
    expect(steps.filter((built) => built === 1)).toHaveLength(1);
    expect(steps.at(-1)).toBe(1);
  });
  it("leaves a blocked one the way it got", () => {
    const early = rocketOn(pad("blocked", { problems: ["x"] }), null);
    const halfway = rocketOn(pad("blocked", { problems: ["x"] }), run(2, 4, { running: false }));
    const late = rocketOn(pad("blocked", { problems: ["x"], cargo: cargoes }), run(4, 4, { running: false }));
    expect(early.built).toBeLessThan(halfway.built);
    expect(halfway.built).toBeLessThan(late.built);
    expect(late.built).toBeLessThan(1);
    expect(late).toMatchObject({ health: "bad", plate: "prod · can't go out" });
  });
  it("only loads what changes", () => {
    expect(rocketOn(pad("ready", { cargo: cargoes }), null).cargo).toEqual(["model.a"]);
  });
  it("counts what's done", () => {
    expect(progressText(pad("building"), run(3, 20))).toBe("3 of 20 steps");
    expect(progressText(pad("comparing"), run(20, 20, { running: false }))).toBe("");
    expect(rocketOn(pad("building"), run(3, 20)).plate).toBe("prod · 3 of 20 steps");
    expect(rocketOn(pad("building"), null).plate).toBe("prod · building");
  });
  it("names the program that's in the way", () => {
    expect(waitingText(pad("building"))).toBeNull();
    expect(waitingText(pad("leaving", { waiting: "python3 (process 7), which has the database open" }))).toContain("Waiting for python3 (process 7), which has the database open.");
  });
  it("knows when nothing else can start", () => {
    const stages: Stage[] = ["empty", "building", "comparing", "attacking", "ready", "settled", "blocked", "leaving"];
    expect(stages.filter((stage) => working(pad(stage)))).toEqual(["building", "comparing", "attacking", "leaving"]);
  });
});

describe("the name plates in a release", () => {
  it("only speak up about what changes", () => {
    const items = [
      cargo("fresh", "new"), cargo("view", "new", { after: null }), cargo("more", "changed", { before: 10, after: 12 }), cargo("other", "changed"),
      cargo("swapped", "shuffled"), cargo("definition", "changed", { before: null, after: null }), cargo("still", "same"),
    ];
    expect(Object.fromEntries(platesOf(pad("ready", { cargo: items })))).toEqual({
      "model.fresh": "10 rows · new", "model.view": "new", "model.more": "10 → 12 rows", "model.other": "10 rows · changes",
      "model.swapped": "10 rows · other order", "model.definition": "changes",
    });
  });
});

describe("the gremlin at the launch pad", () => {
  const say = (now: Pad, going: Run | null = null) => padRemark(now, going).text;
  it("stays at the launch pad", () => expect(padRemark(EMPTY, null).node).toBe(LAUNCH_PAD));
  it("remembers what happened to production last", () => {
    const entry = { number: 4, target: "prod", what: "deploy", undoes: null } as Entry;
    expect(say({ ...EMPTY, last: entry })).toBe("Release 4 is in prod. If you don't like it, you can undo it here.");
    expect(say({ ...EMPTY, last: { ...entry, number: 5, what: "undo", undoes: 4 } })).toBe("Release 4 is undone. prod is what it was before it.");
  });
  it("says how far it is and that nothing changes yet", () => {
    expect(say(pad("building"), run(3, 20))).toBe("Building it next to production. 3 of 20 steps done. Nothing in prod changes yet.");
    expect(say(pad("comparing"), run(20, 20, { running: false }))).toBe("Comparing it with production. Nothing in prod changes yet.");
  });
  it("gives the first reason when it can't go", () => {
    expect(say(pad("blocked", { problems: ["A check failed.", "Another one failed."] }))).toBe("This can't go to prod. A check failed.");
  });
  it("only talks about attacks that happened", () => {
    const items = [cargo("a", "changed")];
    const hole = { node: "raw", attack: "x", text: "raw: x is sometimes empty" };
    expect(say(pad("ready", { cargo: items }))).toBe("Of 1 table or view, 1 changes. Look at it before you let it go.");
    expect(say(pad("ready", { cargo: items, attacks: 9 }))).toContain("None of my 9 attacks got through.");
    expect(say(pad("ready", { cargo: items, attacks: 9, holes: [hole] }))).toContain("1 of my 9 attacks got through.");
  });
});
