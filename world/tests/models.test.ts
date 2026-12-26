// What the world expects from the models that Blender makes. See docs/models.md.
import { describe, expect, it } from "vitest";
import type { Kind } from "../src/api";
import { DOCK, MACHINE, PAD } from "../src/layout";

interface Shape {
  nodes: { name: string; mesh?: number; translation?: [number, number, number]; extras?: Record<string, unknown> }[];
  meshes: { primitives: { attributes: Record<string, number>; indices: number }[] }[];
  accessors: { count: number; min?: number[]; max?: number[] }[];
}

const shapes = import.meta.glob<string>("../src/models/*.glb", { query: "?url&inline", import: "default", eager: true });
const pictures = Object.keys(import.meta.glob("../src/models/*.webp", { query: "?url" })).map(nameOf);
const models = new Map(Object.entries(shapes).map(([path, data]) => [nameOf(path), read(data)]));

function nameOf(path: string): string {
  return /([^/]+)\.\w+$/.exec(path)![1]!;
}

function read(data: string): Shape & { bytes: number } {
  const bytes = Uint8Array.from(atob(data.slice(data.indexOf(",") + 1)), (c) => c.charCodeAt(0));
  // A .glb starts with 12 bytes about the file and 8 about its first part, which is JSON.
  const length = new DataView(bytes.buffer).getUint32(12, true);
  return { ...JSON.parse(new TextDecoder().decode(bytes.slice(20, 20 + length))), bytes: bytes.length };
}

const solids = (shape: Shape) => shape.nodes.filter((n) => n.mesh !== undefined);
const near = (shape: Shape) => solids(shape).filter((n) => !n.name.endsWith("-far"));
const far = (shape: Shape) => solids(shape).filter((n) => n.name.endsWith("-far"));
const triangles = (shape: Shape, nodes: Shape["nodes"]) => nodes.reduce((sum, n) => sum + shape.meshes[n.mesh!]!.primitives.reduce((s, p) => s + shape.accessors[p.indices]!.count / 3, 0), 0);
const at = (shape: Shape, place: string) => shape.nodes.find((n) => n.name === `at ${place}`)?.translation;

/** From its lowest to its highest x, y and z. */
function reach(shape: Shape): { low: number[]; high: number[] } {
  const [low, high] = [[Infinity, Infinity, Infinity], [-Infinity, -Infinity, -Infinity]];
  for (const { mesh, translation = [0, 0, 0] } of near(shape)) {
    for (const { attributes } of shape.meshes[mesh!]!.primitives) {
      const { min, max } = shape.accessors[attributes["POSITION"]!]!;
      for (const i of [0, 1, 2]) {
        low[i] = Math.min(low[i]!, min![i]! + translation[i]!);
        high[i] = Math.max(high[i]!, max![i]! + translation[i]!);
      }
    }
  }
  return { low, high };
}

const model = (name: string) => {
  const found = models.get(name);
  if (!found) throw new Error(`There's no model called ${name}`);
  return found;
};

// So that a new kind can't be forgotten here.
// A snapshot looks like an incremental table.
const KINDS = Object.keys({ source: 0, seed: 0, view: 0, table: 0, incremental: 0, ephemeral: 0, exposure: 0, origin: 0, step: 0 } satisfies Record<Exclude<Kind, "snapshot">, 0>);
const PLACES = ["foundation", "gate", "hood", "dock", "dock-end"];
const NATURE = ["tree", "pine", "bush", "rock", "tuft", "flower", "ore"];
const PEOPLE = ["gremlin", "engineer"];

describe("every model", () => {
  it("is one that the world uses", () => {
    expect([...models.keys()].sort()).toEqual([...KINDS, ...PLACES, ...NATURE, ...PEOPLE, "pad", "rocket", "crate"].sort());
  });

  it("has its own pictures, and there are no others", () => {
    const wanted = [...models.keys()].flatMap((name) => ["color", "normal", "orm"].map((way) => `${name}-${way}`));
    expect(pictures.sort()).toEqual([...wanted, "ground-grass", "ground-earth"].sort());
  });

  it.each([...models])("%s has a body and stays small", (_, shape) => {
    expect(near(shape).map((n) => n.name)).toContain("body");
    expect(shape.bytes).toBeLessThan(800_000);
  });

  it.each([...models].filter(([name]) => !PEOPLE.includes(name)))("%s is simpler from far away", (_, shape) => {
    expect(far(shape).length).toBeGreaterThan(0);
    expect(triangles(shape, far(shape))).toBeLessThanOrEqual(triangles(shape, near(shape)));
    for (const { name } of far(shape)) expect(near(shape).map((n) => n.name)).toContain(name.slice(0, -"-far".length));
  });

  it.each([...models])("%s only moves in ways that the world knows", (_, shape) => {
    for (const { extras = {} } of solids(shape)) {
      for (const [what, value] of Object.entries(extras)) {
        if (what === "axis") expect(["x", "y", "z"]).toContain(value);
        else if (what === "turns" || what === "slides") expect(typeof value).toBe("number");
        else expect(what).toBe("hidden");
      }
    }
  });
});

describe("machines", () => {
  it.each(KINDS)("%s fits on its foundation, between its belts", (kind) => {
    const { low, high } = reach(model(kind));
    expect(Math.max(-low[0]!, high[0]!)).toBeLessThan(MACHINE / 2 + 0.45);
    // People walk along the front and the back.
    expect(Math.max(-low[2]!, high[2]!)).toBeLessThan(MACHINE / 2 + 0.1);
    expect(high[1]).toBeGreaterThan(1.5);
    expect(triangles(model(kind), near(model(kind)))).toBeLessThan(9000);
    expect(triangles(model(kind), far(model(kind)))).toBeLessThan(3000);
  });

  it.each(KINDS)("%s has a place for its lamp and its smoke", (kind) => {
    for (const place of ["lamp", "smoke"]) expect(at(model(kind), place), place).toHaveLength(3);
    const [x, y, z] = at(model(kind), "lamp")!;
    expect(Math.max(Math.abs(x), Math.abs(z))).toBeLessThan(MACHINE / 2);
    expect(y).toBeGreaterThan(0.5);
  });

  it("stand on something bigger than themselves", () => {
    const { low, high } = reach(model("foundation"));
    expect(high[0]).toBeCloseTo(3.05, 1);
    expect(low[2]).toBeCloseTo(-3.05, 1);
    expect(high[1]).toBeCloseTo(0.14, 1);
  });

  it("let data through their gates, below their hoods and into their docks", () => {
    const gate = reach(model("gate"));
    expect(gate.high[1]).toBeLessThan(2.64);
    expect(reach(model("hood")).high[1]).toBeGreaterThan(1);
    const dock = reach(model("dock"));
    // One lane wide, so that several stand next to each other without a gap.
    expect(dock.high[2]! - dock.low[2]!).toBeCloseTo(1.1, 1);
    expect(dock.high[0]! - dock.low[0]!).toBeGreaterThan(DOCK.width - 0.3);
  });
});

it("the launch pad has everything that moves", () => {
  const pad = model("pad");
  expect(near(pad).map((n) => n.name).sort()).toEqual(["arms", "body", "glow", "printer", "printer glow"]);
  expect(at(pad, "lamp")).toHaveLength(3);
  expect(reach(pad).high[0]).toBeCloseTo(PAD + 0.12, 1);
});

it("people have all their limbs", () => {
  const names = (who: string) => near(model(who)).map((n) => n.name);
  const both = (limb: string) => [`${limb} left`, `${limb} right`];
  expect(names("engineer").sort()).toEqual(["body", "head", ...both("arm"), ...both("hand"), ...both("leg"), ...both("shin")].sort());
  expect(names("gremlin").sort()).toEqual(["body", "head", "lids", "tail", "tool", ...both("arm"), ...both("ear"), ...both("hand"), ...both("leg")].sort());
});

it("what there's a lot of is cheap to draw", () => {
  expect(triangles(model("ore"), near(model("ore")))).toBeLessThanOrEqual(40);
  expect(triangles(model("tuft"), near(model("tuft")))).toBeLessThanOrEqual(60);
  expect([...models.values()].reduce((sum, { bytes }) => sum + bytes, 0)).toBeLessThan(6_000_000);
});
