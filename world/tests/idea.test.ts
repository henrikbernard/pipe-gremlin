import { describe, expect, it } from "vitest";
import type { Blank, Form, Idea, Ideas, Item, Kept, Light, Rig, Trail } from "../src/api";
import { UNTRIED } from "../src/fix";
import { cellText, fileLines, ghostsOf, ideasText, isAbout, isChecking, isFine, isLast, keptOf, laterLines, newsOf, NO_IDEAS, outcomeOf, problemOf, rowPieces, solves, stepHead, stepOf, stepText, UP_TO_YOU, walkRemark } from "../src/idea";
import cells from "./cells.json";

const form: Form = { names: ["station_id", "name", "docks"], cells: [["ST-25", null, null], ["ST-26", null, null]], delimiter: ",", is_quoted: false };
const blank = (row: number, cell: number, column: string): Blank => ({ row, cell, column, about: "", kind: "text", like: "", needed: false });
const blanks = [blank(0, 1, "name"), blank(0, 2, "docks"), blank(1, 1, "name"), blank(1, 2, "docks")];

const item = (name: string, before: number, after: number): Item => ({
  node: `model.${name}`, name, kind: "table", change: "changed", before, after, arriving: null, leaving: null, added: [], gone: [], retyped: [], values: [], tiny: false, lost: [],
  back: false, stuck: null,
});
const result: Rig = { ...UNTRIED, stage: "done", id: "try-1", verdict: "fixed", said: ["Every check passes."], items: [item("stations", 24, 25)], idea: "one" };
const idea: Idea = {
  id: "one", kind: "row", node: "model.stations", name: "stations", what: "Add ST-25 to stations", said: [], patch: { file: "seeds/stations.csv", was: "hash" },
  lines: [{ number: 25, text: "ST-24,Quay,12", mark: "same" }, { number: 26, text: "ST-25,,", mark: "new" }, { number: 27, text: "ST-26,,", mark: "new" }],
  form, blanks, result, later: null,
};
const kept: Kept = { id: "one", node: "model.stations", name: "stations", what: idea.what, file: "seeds/stations.csv", text: "ST-25,Dock,8\nST-26,Pier,9\n", stands: true };
const ideas = (more: Partial<Ideas> = {}): Ideas => ({ ...NO_IDEAS, stage: "done", about: { trail: "test.x" }, problem: "test.x", ideas: [idea], ...more });
const text = (line: { text: string }[]) => line.map((piece) => piece.text).join("");

describe("a new row for a seed", () => {
  // The engine reads the same file in its own test, so what you see is what ends up in there.
  it.each(cells)("writes $text the way the engine does", ({ delimiter, is_quoted, text, cell }) => {
    expect(cellText(text, { delimiter, is_quoted })).toBe(cell);
  });

  it("shows what's still missing by its name", () => {
    expect(rowPieces(form, blanks, []).map(text)).toEqual(["ST-25,‹name›,‹docks›", "ST-26,‹name›,‹docks›"]);
    const [first, second] = rowPieces(form, blanks, ["Dock, north", "", "", "9"]);
    expect([text(first!), text(second!)]).toEqual(['ST-25,"Dock, north",‹docks›', "ST-26,‹name›,9"]);
    expect(first!.filter((piece) => piece.text !== ",").map((piece) => piece.kind)).toEqual(["given", "typed", "missing"]);
  });

  it("stands between the lines that are there already", () => {
    const lines = fileLines(idea, ["Dock", "8"], null);
    expect(lines.map((line) => [line.number, line.mark, text(line.pieces)])).toEqual([[25, "same", "ST-24,Quay,12"], [26, "new", "ST-25,Dock,8"], [27, "new", "ST-26,‹name›,‹docks›"]]);
    // Once it's in there, it's what the file has, whatever someone types after that.
    expect(fileLines(idea, ["No", "1"], kept).slice(1).map((line) => text(line.pieces))).toEqual(["ST-25,Dock,8", "ST-26,Pier,9"]);
    expect(fileLines(idea, [], { ...kept, text: "\r\nST-25,Dock,8\r\nST-26,Pier,9" })[1]!.pieces[0]!.text).toBe("ST-25,Dock,8");
    // Other ideas have nothing to fill in.
    const skip: Idea = { ...idea, kind: "skip", form: null, blanks: [], lines: [{ number: 3, text: "from a", mark: "old" }, { number: 3, text: "from a where b", mark: "new" }] };
    expect(fileLines(skip, [], null).map((line) => text(line.pieces))).toEqual(["from a", "from a where b"]);
  });
});

describe("how far an idea is", () => {
  const old: Idea = { ...idea, result: { ...result, outdated: true, idea: null } };

  it("goes from a try to a file, and back", () => {
    expect(stepOf({ ...idea, result: null }, [])).toBe("trying");
    expect(stepOf(idea, [])).toBe("ready");
    expect(stepOf(old, [kept])).toBe("kept");
    expect(stepOf(old, [])).toBe("old");
    // Someone edited the file after that, so it isn't the gremlin's to take out any more.
    expect(stepOf(old, [{ ...kept, stands: false }])).toBe("edited");
    // The same lines, but someone put them there by hand.
    expect(stepOf({ ...idea, result: { ...result, idea: null } }, [])).toBe("kept");
  });

  it("only takes out what still stands, and the last one of those", () => {
    expect(keptOf(idea, [{ ...kept, stands: false }])).toBeNull();
    expect(keptOf(idea, [{ ...kept, id: "two" }])).toBeNull();
    const again = { ...kept, text: "ST-25,Other,1\n" };
    expect(keptOf(idea, [kept, again, { ...kept, stands: false }])).toBe(again);
  });

  it("says whether it's in the file", () => {
    expect(stepText(idea, "ready")).toBe("This fixes it, and it isn't in your files yet");
    expect(stepText({ ...idea, kind: "check" }, "ready")).toBe("This would have noticed it, and it isn't in your files yet");
    expect([stepText(idea, "kept"), stepText(idea, "edited")]).toEqual(["This is in seeds/stations.csv now", "Someone edited seeds/stations.csv since this went in, so I leave it alone"]);
    expect([stepHead(idea, "ready"), stepHead({ ...idea, kind: "check" }, "ready"), stepHead(idea, "old")]).toEqual(["Fixes it", "Would notice it", "Files changed since"]);
    // Every check can pass because someone allows a mistake.
    expect([stepHead({ ...idea, kind: "value" }, "ready"), stepText({ ...idea, kind: "value" }, "ready")]).toEqual(["Fixes it, if it's right", "This fixes it if that's right, and it isn't in your files yet"]);
  });

  it("shows what came of what someone filled in", () => {
    const mine: Rig = { ...result, id: "try-2", idea: null, said: ["docks can't be 9."], verdict: "broken" };
    expect(outcomeOf(idea, "ready", mine)).toBe(result);
    expect(outcomeOf(idea, "kept", mine)).toBe(mine);
    // When that's about something else, or about files that have changed since, nobody knows. The first try had something else in there.
    for (const rig of [{ ...mine, idea: "two" }, { ...mine, outdated: true }, UNTRIED]) expect(outcomeOf(idea, "kept", rig)).toBeNull();
    // Without anything to fill in, the first try said it all. Until someone edits something else.
    expect(outcomeOf({ ...idea, blanks: [] }, "kept", mine)).toBe(result);
    const old: Idea = { ...idea, blanks: [], result: { ...result, idea: null, outdated: true } };
    expect([outcomeOf(old, "kept", UNTRIED), outcomeOf(old, "kept", mine), outcomeOf(old, "old", mine)]).toEqual([null, mine, old.result]);
    const going: Rig = { ...mine, stage: "building" };
    expect([isChecking(idea, "kept", going), isChecking(idea, "ready", going), isChecking({ ...idea, blanks: [] }, "kept", going), isChecking(idea, "kept", mine)]).toEqual([true, false, false, false]);
    expect(isChecking(old, "kept", going)).toBe(true);
  });

  it("walks through the try of this idea and no other", () => {
    const mine: Rig = { ...result, id: "try-2", idea: null };
    // Someone's own try is only the right one when they filled in the rest.
    expect([isLast(idea, "ready", mine), isLast(idea, "kept", mine), isLast({ ...idea, blanks: [] }, "kept", mine)]).toEqual([false, true, false]);
    expect([isLast(idea, "ready", result), isLast(idea, "ready", { ...result, outdated: true }), isLast(idea, "ready", UNTRIED)]).toEqual([true, false, false]);
  });
});

describe("a check that would have noticed an attack", () => {
  const light = (check: string, turn: Light["turn"]): Light => ({ node: "source.trips", check, name: check, turn, was: null, now: null, missed: null, allows: [], elsewhere: false, unsure: false });
  const check: Idea = { ...idea, kind: "check", node: "source.trips", form: null, blanks: [] };
  const red: Rig = { ...result, verdict: "red", said: ["This isn't it yet: unique on id still fails."], items: [], lights: [light("arrived", "new"), light("unique", "still")] };

  it("doesn't have to solve anything", () => {
    expect(newsOf(check, red)).toMatchObject({ said: [], lights: [{ check: "arrived" }] });
    expect(newsOf(idea, red)).toBe(red);
    const fine = [[check, red], [idea, red], [idea, result], [check, { ...red, outdated: true }]] as [Idea, Rig][];
    expect(fine.map(([one, rig]) => isFine(one, rig, "arrived"))).toEqual([true, false, true, false]);
  });

  it("is all that's different when you walk through it", () => {
    expect(walkRemark(check, red)).toEqual({ node: "source.trips", text: "This is how it would be with my idea. There's one more check, and nothing else is different." });
    expect(walkRemark(idea, result)).toEqual({ node: "model.stations", text: "This is how it would be with my idea. Every check passes." });
    // Someone can also have changed something else.
    const more = "This is how it would be with my idea. There's one more check. What else is different comes from other changes since the last run.";
    const fault = { node: "model.a", name: "a", message: "", new: true, waited: false, elsewhere: false };
    const others: Partial<Rig>[] = [{ items: [item("trips", 9, 8)] }, { lights: [light("arrived", "new"), light("unique", "broken")] }, { faults: [fault] }];
    for (const other of others) expect(walkRemark(check, { ...red, ...other }).text).toBe(more);
    // That one didn't work before either.
    expect(walkRemark(check, { ...red, faults: [{ ...fault, new: false }] }).text).toContain("nothing else is different");
  });
});

describe("one problem out of several", () => {
  const light = (check: string, turn: Light["turn"]): Light => ({ node: "model.a", check, name: check, turn, was: null, now: null, missed: null, allows: [], elsewhere: false, unsure: false });
  const half: Rig = { ...result, verdict: "red", said: ["This fixes known, but unique still fails."], lights: [light("known", "fixed"), light("unique", "still")] };

  it("can be solved while something else is still wrong", () => {
    expect([solves(idea, half, "known"), solves(idea, half, "unique"), solves(idea, { ...half, verdict: "broken" }, "known")]).toEqual([true, false, false]);
    expect([isFine(idea, half, "known"), isFine(idea, half, "unique")]).toEqual([true, false]);
  });

  it("isn't solved when what someone filled in is wrong", () => {
    const now = { status: "failed", stops: true } as Light["now"];
    const [other, later] = [{ ...light("unique", "still"), now }, { ...light("filled", "still"), now }];
    const tried: Idea = { ...idea, result: { ...half, lights: [light("known", "fixed"), other] } };
    const mine = (lights: Light[], faults: string[] = []): Rig => ({ ...half, id: "try-2", idea: null, lights: [light("known", "fixed"), ...lights], faults: faults.map((node) => ({ node }) as Rig["faults"][0]) });
    // That was wrong with something else in there too, so it has nothing to do with this.
    expect(isFine(tried, mine([other]), "known")).toBe(true);
    // Nobody could get to this one before, and with something else in there it was fine.
    expect([isFine(tried, mine([other, later]), "known"), isFine(tried, mine([other], ["model.b"]), "known")]).toEqual([false, false]);
  });
});

describe("what the gremlin has in mind", () => {
  it("is about one problem", () => {
    const trail = { node: "model.trips", check: "test.x" } as Trail;
    expect([problemOf(trail), problemOf({ ...trail, check: null })]).toEqual(["test.x", "model.trips"]);
    expect(isAbout(ideas(), trail)).toBe(true);
    expect(isAbout(ideas(), { ...trail, check: "test.y" })).toBe(false);
    // While it's still finding out what the problem is, and when nobody named one.
    expect(isAbout(ideas({ stage: "trying", problem: "" }), trail)).toBe(true);
    expect(isAbout(ideas({ about: { trail: null } }), trail)).toBe(true);
    expect(isAbout(ideas({ about: { attack: { node: "test.x", attack: "gone" } } }), trail)).toBe(false);
    expect(isAbout(NO_IDEAS, trail)).toBe(false);
  });

  it("stands on the floor until it's in a file", () => {
    const [ghost, ...rest] = ghostsOf(ideas(), []);
    expect(rest).toEqual([]);
    expect(ghost).toEqual({ id: "one", node: "model.stations", part: "machine", name: "Add ST-25 to stations", more: "idea · 24 → 25 rows" });
    expect(ghostsOf(ideas(), [kept])).toEqual([]);
    expect(ghostsOf(ideas({ ideas: [{ ...idea, result: null }] }), [])).toEqual([]);
    // The files can have changed so much that it isn't true any more.
    expect(ghostsOf(ideas({ ideas: [{ ...idea, result: { ...result, outdated: true } }] }), [])).toEqual([]);
    // A check doesn't change the machine, only the gate behind it.
    const check: Idea = { ...idea, kind: "check", result: { ...result, items: [] } };
    expect(ghostsOf(ideas({ ideas: [check] }), [])[0]).toMatchObject({ part: "gate", more: "idea" });
  });

  it("says what it has, or why there's nothing", () => {
    expect(ideasText(ideas())).toBe("I have an idea, and I tried it in a copy: Add ST-25 to stations. Press I to look at it.");
    expect(ideasText(ideas({ ideas: [idea, idea] }))).toContain("I have 2 ideas for this");
    expect(ideasText(ideas({ ideas: [], notes: ["a.sql isn't what it was."] }))).toBe("a.sql isn't what it was.");
    expect(ideasText(ideas({ ideas: [] }))).toBe(UP_TO_YOU);
  });

  it("says what else is different from scratch", () => {
    const later: Rig = { ...result, items: [...result.items, item("due", 29, 27)] };
    expect(laterLines(result, later)).toEqual(["due: It goes from 29 to 27 rows."]);
    expect(laterLines(result, result)).toEqual([]);
    expect(laterLines(result, { ...result, verdict: "broken", said: ["unique on id fails."], items: [] })).toEqual(["unique on id fails.", "stations: It stays the way it is."]);
    // When it's only about rows, the tables say so themselves.
    expect(laterLines(result, { ...later, said: ["Nothing fails.", "These have fewer rows than before: due (2)."] })).toEqual(["due: It goes from 29 to 27 rows."]);
    // A machine that can't be built any more says more than that.
    expect(laterLines(result, { ...result, said: ["due can't be built."], faults: [{ node: "due" } as Rig["faults"][0]] })).toEqual(["due can't be built."]);
  });
});
