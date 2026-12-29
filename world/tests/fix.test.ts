import { describe, expect, it } from "vitest";
import type { CheckState, Fault, Item, Light, NodeState, Project, ProjectNode, Rig, Stop, Trail } from "../src/api";
import { builtSince, causeName, faultText, isEdited, isGood, isReady, itemHead, itemLines, leadsBack, lightHead, lightStatus, lightText, needsTry, pathOf, trailPlates, trailText, tryHealth, trying, tryPlates, tryRemark, tryState, UNTRIED } from "../src/fix";

const check = { id: "test.unique_b_id", name: "unique", column: "id" };
const node = (id: string, more: Partial<ProjectNode> = {}): ProjectNode => ({
  id, name: id, kind: "table", file: null, description: "", tags: [], parents: [], checks: [], columns: {}, error: null, revision: "",
  group: null, makers: [], breakable: false, lasts: false, ...more,
});
const project: Project = { name: "p", target: "dev", way: "dbt", notices: [], nodes: [node("a"), node("b", { checks: [check] })] };
const built = (checks: NodeState["checks"] = {}, status: NodeState["status"] = "built"): NodeState => ({ status, rows: 5, ms: 1, finished_at: 1, message: null, checks });
const saw = (status: CheckState["status"], failures: number | null = 0, stops = status === "failed"): CheckState => ({ status, failures, message: null, stops });

const stop = (name: string, rows: number | null, total: number | null, column: string | null = "station_id"): Stop => ({ node: `model.${name}`, name, column, rows, total, at_least: false });
const trail: Trail = {
  node: "model.visits", check: "test.x", what: "relationships on visits.station_id", warns: false,
  stops: [stop("visits", 51, 10_496), stop("trips", 51, 5248), stop("trips", 51, 5248, "end_station_id"), stop("raw", 51, 5248)],
  lacks: [stop("stations", null, null)], cause: "model.raw", found: true,
  said: ["51 rows in visits have a station_id that stations doesn't have: ST-25.", "It comes from raw.", "stations.csv has no row for it."],
  rows: null, place: "raw", holds: [], others: [], files: [], raw: [], edited: false,
};

describe("a problem that's followed back", () => {
  it("starts at a machine that isn't right", () => {
    const [a, b] = project.nodes as [ProjectNode, ProjectNode];
    const states = { a: { ...built(), status: "skipped" as const }, b: built({ [check.id]: saw("failed", 2) }) };
    expect([leadsBack(project, a, states), leadsBack(project, b, states)]).toEqual([true, true]);
    expect([leadsBack(project, b, { b: built({ [check.id]: saw("passed") }) }), leadsBack(project, a, {})]).toEqual([false, false]);
    expect(leadsBack({ ...project, way: "own" }, b, states)).toBe(false);
  });

  it("goes past every machine once, up to the cause", () => {
    expect(pathOf(trail)).toEqual(["model.visits", "model.trips", "model.raw"]);
    expect(causeName(trail)).toBe("raw");
    // What's missing can be the cause as well, and then that's where it goes.
    const missing = { ...trail, cause: "model.stations" };
    expect([pathOf(missing).at(-1), causeName(missing)]).toEqual(["model.stations", "stations"]);
    expect(pathOf({ ...trail, stops: [], lacks: [], cause: "model.visits" })).toEqual(["model.visits"]);
    // It goes on along everything that doesn't have it, and no further than the cause.
    const far = { ...trail, lacks: [stop("places", null, null), stop("stations", null, null), stop("cities", null, null)], cause: "model.stations" };
    expect(pathOf(far)).toEqual(["model.visits", "model.trips", "model.raw", "model.places", "model.stations"]);
    expect(pathOf({ ...far, cause: "model.trips" })).toEqual(["model.visits", "model.trips"]);
    expect(pathOf({ ...far, cause: "model.other" }).slice(-2)).toEqual(["model.raw", "model.other"]);
    // Rows can miss something in their own table.
    expect(pathOf({ ...trail, stops: [stop("staff", 2, 9), stop("raw", 2, 9)], lacks: [stop("staff", null, null), stop("raw", null, null)] })).toEqual(["model.staff", "model.raw"]);
  });

  it("shows how much of it is where", () => {
    expect(Object.fromEntries(trailPlates(trail))).toEqual({
      "model.visits": "51 of 10,496 rows", "model.trips": "51 of 5,248 rows", "model.raw": "51 of 5,248 rows · starts here", "model.stations": "doesn't have it",
    });
    expect(trailPlates({ ...trail, found: false }).get("model.raw")).toBe("51 of 5,248 rows");
    const some = { ...trail, found: false, stops: [{ ...stop("raw", 51, 5248), at_least: true }] };
    expect(trailPlates(some).get("model.raw")).toBe("at least 51 of 5,248 rows");
    expect(trailPlates({ ...trail, stops: [stop("raw", null, null)], lacks: [] }).get("model.raw")).toBe("starts here");
  });

  it("doesn't say that it starts there when nobody knows", () => {
    expect(trailText(trail)).toBe("Here's where it starts. It comes from raw.");
    expect(trailText({ ...trail, found: false, said: ["x can't be built."] })).toBe("This is as far as I can follow it. x can't be built.");
  });

  it("doesn't point at a machine that isn't there any more", () => {
    expect(trailText(trail, false)).toBe("It starts at raw, and that isn't on the map any more. It comes from raw.");
    expect(trailText({ ...trail, found: false }, false)).toBe("I can follow it back to raw, and that isn't on the map any more. It comes from raw.");
  });

  it("is about an earlier run as soon as something was built again", () => {
    const before = { a: built(), b: { ...built(), finished_at: null } };
    expect(builtSince(before, before)).toBe(false);
    expect(builtSince(before, { ...before, a: { ...built(), finished_at: 2 } })).toBe(true);
    expect(builtSince(before, { ...before, b: built() })).toBe(true);
    // Editing the project doesn't build anything.
    expect(builtSince(before, { a: built({}, "changed"), c: built() })).toBe(false);
  });
});

describe("whether there's something to try", () => {
  const good = { a: built(), b: built({ [check.id]: saw("passed") }) };
  it("is when a machine or a check isn't what it was in the last run", () => {
    expect(isEdited(project, good)).toBe(false);
    expect(isEdited(project, { ...good, a: built({}, "changed") })).toBe(true);
    expect(isEdited(project, { a: good.a })).toBe(true);
    expect(isEdited(project, { ...good, b: built() })).toBe(true);
    // What failed or waited in the last run still does.
    expect(isEdited(project, { ...good, b: built({ [check.id]: saw("failed", 1) }) })).toBe(false);
    expect(isEdited(project, { ...good, b: built({}, "skipped") })).toBe(false);
  });
  it("isn't before the first run", () => expect(isEdited(project, {})).toBe(false));
});

const light = (turn: Light["turn"], now: CheckState | null, more: Partial<Light> = {}): Light => ({
  node: "b", check: check.id, name: "unique on b.id", turn, was: null, now, missed: null, allows: [], elsewhere: false, unsure: false, ...more,
});
const item = (more: Partial<Item>): Item => ({
  node: "a", name: "a", kind: "table", change: "changed", before: 5, after: 5, arriving: 1, leaving: 1, added: [], gone: [], retyped: [], values: [], tiny: false, lost: [],
  back: false, stuck: null, ...more,
});

describe("a change that someone tried", () => {
  it("says what it does to a check", () => {
    const cases: [Light, string, ReturnType<typeof lightStatus>][] = [
      [light("fixed", saw("passed"), { was: saw("failed", 51) }), "Found 51 bad rows, and now it's fine", "passed"],
      [light("fixed", saw("passed"), { was: saw("failed", 1), allows: ["lost", "found"] }), "Found 1 bad row, and now it's fine. It also allows lost and found now", "passed"],
      [light("fixed", saw("passed"), { was: saw("error", null, true) }), "Found something wrong, and now it's fine", "passed"],
      [light("back", saw("passed")), "Couldn't look, and now it's fine", "passed"],
      [light("new", saw("passed")), "Is new, and it's fine", "passed"],
      [light("new", saw("failed", 2)), "Is new, and finds 2 bad rows", "failed"],
      [light("broken", saw("failed", 1200)), "Was fine, and now it finds 1,200 bad rows", "failed"],
      [light("broken", saw("error", null, true)), "Was fine, and now it can't run", "failed"],
      [light("still", saw("failed", 3, false)), "Still finds 3 bad rows, but only warns", "warned"],
      [light("still", saw("failed", 3), { elsewhere: true }), "Finds 3 bad rows now, also without the change", "failed"],
      [light("still", null), "Still can't look", "warned"],
      [light("still", saw("failed", 3), { was: saw("waiting", null, false) }), "Couldn't look before, and now it finds 3 bad rows", "failed"],
      [light("still", saw("failed", 3), { was: saw("error", null, false) }), "Couldn't look before, and now it finds 3 bad rows", "failed"],
      [light("still", saw("error", null, true), { was: saw("error", null, true) }), "Still can't run", "failed"],
      [light("still", saw("failed", 3, false), { unsure: true }), "Still finds 3 bad rows, but only warns. But I can't tell whether it finds as much as before", "warned"],
      [light("still", saw("failed", 3), { allows: ["lost"] }), "Still finds 3 bad rows. It also allows lost now", "failed"],
      [light("gone", null, { missed: 51 }), "Is gone. It would still find 51 bad rows", "failed"],
      [light("gone", null, { missed: 0 }), "Is gone", "failed"],
      [light("weaker", saw("passed"), { missed: 51 }), "Finds nothing. Before the change, it would find 51 bad rows", "failed"],
      [light("weaker", saw("passed", null), { missed: 51 }), "Finds nothing. Before the change, it would find 51 bad rows", "failed"],
      [light("weaker", saw("failed", 3, false), { missed: 51 }), "Finds 3 bad rows, but only warns. Before the change, it would find 51 bad rows", "failed"],
      [light("weaker", saw("failed", 51, false), { missed: 51 }), "Finds 51 bad rows, but only warns now", "failed"],
      [light("weaker", saw("passed"), { missed: 0 }), "Would only warn now", "failed"],
      [light("weaker", saw("error", null, false)), "Can't run", "failed"],
      [light("changed", saw("passed"), { allows: ["lost"] }), "Isn't the same check any more, and it's fine. It also allows lost now", "passed"],
      [light("changed", saw("error", null, false), { unsure: true }), "Isn't the same check any more, and can't run. But I can't tell whether it finds as much as before", "warned"],
      [light("fixed", saw("passed"), { was: saw("failed", 2), unsure: true }), "Found 2 bad rows, and now it's fine. But I can't tell whether it finds as much as before", "passed"],
    ];
    for (const [one, text, status] of cases) expect([lightText(one), lightStatus(one)]).toEqual([text, status]);
    const still = (more: Partial<Light>) => lightHead(light("still", saw("failed", 3), more));
    expect([still({ was: saw("failed", 3) }), still({ elsewhere: true }), still({ was: saw("waiting", null, false) }), lightHead(light("gone", null))])
      .toEqual(["Still wrong", "Wrong now", "Wrong now", "Gone"]);
  });

  it("says since when something can't be built", () => {
    const text = (more: Partial<Fault>) => faultText({ node: "a", name: "a", message: "x", new: false, waited: false, elsewhere: false, ...more });
    expect([text({}), text({ new: true }), text({ waited: true }), text({ elsewhere: true })])
      .toEqual(["Still can't be built", "Can't be built", "Can't be built", "Can't be built now, also without the change"]);
  });

  it("says what it does to a table", () => {
    const cases: [Item, string, string[], string][] = [
      [item({ before: 5248, after: 5197, arriving: 0, leaving: 51 }), "5,248 → 5,197 rows", ["It goes from 5,248 to 5,197 rows.", "It loses 51 rows."], "5,248 → 5,197 rows"],
      [item({ values: ["trips"] }), "5 rows", ["1 row is new, and 1 row goes. A row that changes counts as both.", "There are other values in trips."], "5 rows · changes"],
      [item({ back: true, change: "new", before: null }), "Built again · 5 rows", ["The last run didn't get as far as this. Now it has 5 rows."], "5 rows · built again"],
      [item({ stuck: "Waiting for b", after: null }), "Not built any more", ["The last run built this, and with the change that doesn't work any more."], "not built any more"],
      [item({ change: "new", before: null }), "New · 5 rows", ["This is new. It gets 5 rows."], "5 rows · new"],
      [item({ change: "gone", after: null }), "Goes away · 5 rows", ["Nothing makes this any more. It had 5 rows."], "5 rows · goes away"],
      [item({ change: "shuffled" }), "Other order · 5 rows", ["The same rows, in another order."], "5 rows · other order"],
    ];
    for (const [one, head, lines, plate] of cases) {
      expect([itemHead(one), itemLines(one)]).toEqual([head, lines]);
      expect(tryPlates({ ...UNTRIED, items: [one] }).get("a")).toBe(plate);
    }
  });

  const done = (more: Partial<Rig>): Rig => ({ ...UNTRIED, stage: "done", id: "1", tally: { passed: 16, failed: 0, warned: 1, open: 0 }, ...more });
  it("is only good when nothing fails and no check is worse", () => {
    expect((["same", "fixed", "fine", "weaker", "red", "broken"] as const).map((verdict) => [isGood(done({ verdict })), tryHealth(done({ verdict }))])).toEqual([
      [true, "good"], [true, "good"], [true, "good"], [false, "warning"], [false, "bad"], [false, "bad"],
    ]);
    const going = { ...UNTRIED, stage: "comparing" } as const;
    expect([trying(going), tryHealth(going), trying(UNTRIED), tryHealth(UNTRIED), isGood(UNTRIED)]).toEqual([true, "working", false, "idle", false]);
  });

  it("is about the files on disk until someone edits them", () => {
    const [good, red] = [done({ verdict: "fixed" }), done({ verdict: "red" })];
    const old = { ...good, outdated: true };
    expect([good, red, old, UNTRIED].map(isReady)).toEqual([true, false, false, false]);
    expect([good, red, old, UNTRIED, { ...old, stage: "building" as const }].map(needsTry)).toEqual([false, false, true, true, false]);
  });

  it("counts the checks", () => {
    const text = (passed: number, failed: number, warned: number, open: number) => tryState(done({ tally: { passed, failed, warned, open } }));
    expect(text(16, 0, 1, 0)).toBe("16 checks pass, 1 only warns");
    expect(text(1, 1, 0, 5)).toBe("1 check passes, 1 fails, 5 couldn't look");
    expect(text(0, 2, 2, 0)).toBe("No check passes, 2 fail, 2 only warn");
    expect(text(0, 0, 0, 0)).toBe("This project has no checks");
  });

  it("leads to what's wrong, or else to what's different", () => {
    const fault = { node: "a", name: "a", message: "x", new: false, waited: false, elsewhere: false };
    const said = ["This breaks something.", "Look."];
    const where = (more: Partial<Rig>) => tryRemark(done({ said, ...more })).node;
    const [broken, fixed, gone] = [light("broken", saw("failed", 1)), light("fixed", saw("passed"), { node: "c" }), light("gone", null, { node: "d" })];
    expect(tryRemark(done({ said, lights: [fixed, broken] }))).toEqual({ text: "This breaks something. Look.", node: "b" });
    expect(where({ faults: [fault, { ...fault, node: "new", new: true }], lights: [broken] })).toBe("new");
    expect([where({ lights: [fixed, gone] }), where({ lights: [fixed], items: [item({})] }), where({ items: [item({})] })]).toEqual(["d", "c", "a"]);
    expect("node" in tryRemark(done({ said }))).toBe(false);
    // Another check can be all there is to it.
    expect(where({ lights: [light("changed", saw("passed"))] })).toBe("b");
    // What only warns is news as well, but not when it already did.
    expect([where({ lights: [light("broken", saw("failed", 1, false)), fixed] }), where({ lights: [light("still", saw("failed", 1, false)), fixed] })]).toEqual(["b", "c"]);
    // Nobody can go to what isn't there any more.
    const away = item({ node: "d", change: "gone", after: null });
    expect([where({ lights: [gone], items: [away, item({})] }), where({ lights: [gone], items: [away] })]).toEqual(["a", undefined]);
  });
});
