import { describe, expect, it } from "vitest";
import { arrange, BELT, MACHINE, PAD, type GraphNode, type Layout } from "../src/layout";

const graph = (edges: Record<string, string[]>): GraphNode[] => Object.entries(edges).map(([id, parents]) => ({ id, parents }));

/** A repeatable made-up project with the shape of a real one: many joins, some long-distance. */
function madeUp(seed: number, size: number): GraphNode[] {
  let s = seed;
  const random = () => ((s = (s * 1103515245 + 12345) % 2147483648) / 2147483648);
  return Array.from({ length: size }, (_, i) => {
    const parents = new Set<string>();
    if (i > size * 0.2) for (let n = 0; n < 1 + Math.floor(random() * 3); n++) parents.add(`n${Math.floor(i * (1 - random() ** 2 * 0.7) * 0.999)}`);
    parents.delete(`n${i}`);
    return { id: `n${i}`, parents: [...parents] };
  });
}

function machinesOverlap({ spots }: Layout): number {
  const all = [...spots.values()];
  return all.filter((a, i) => all.slice(i + 1).some((b) => Math.abs(a.x - b.x) < MACHINE && Math.abs(a.z - b.z) < MACHINE + 1)).length;
}

function beltsThroughMachines({ spots, belts }: Layout): string[] {
  const hits: string[] = [];
  for (const belt of belts) {
    for (let i = 0; i + 1 < belt.points.length; i++) {
      const [[ax, az], [bx, bz]] = [belt.points[i]!, belt.points[i + 1]!];
      for (const spot of spots.values()) {
        if (spot.id === belt.from || spot.id === belt.to) continue;
        const reach = MACHINE / 2 + BELT / 2 - 0.05;
        if (Math.min(ax, bx) < spot.x + reach && Math.max(ax, bx) > spot.x - reach && Math.min(az, bz) < spot.z + reach && Math.max(az, bz) > spot.z - reach) {
          hits.push(`${belt.from}→${belt.to} through ${spot.id}`);
        }
      }
    }
  }
  return hits;
}

/** Length over which two belts from different machines lie on top of each other. */
function sharedLength({ belts }: Layout): number {
  let shared = 0;
  const pieces = belts.flatMap((b) => b.points.slice(1).map((p, i) => ({ from: b.from, a: b.points[i]!, b: p })));
  pieces.forEach((p, i) => {
    for (const q of pieces.slice(i + 1)) {
      if (p.from === q.from) continue;
      for (const [along, across] of [[0, 1], [1, 0]] as const) {
        const flat = p.a[across] === p.b[across] && q.a[across] === q.b[across];
        if (!flat || Math.abs(p.a[across] - q.a[across]) >= BELT * 0.9) continue;
        const start = Math.max(Math.min(p.a[along], p.b[along]), Math.min(q.a[along], q.b[along]));
        const end = Math.min(Math.max(p.a[along], p.b[along]), Math.max(q.a[along], q.b[along]));
        shared += Math.max(0, end - start - BELT);
      }
    }
  });
  return shared;
}

describe("arrange", () => {
  it("puts data to the left of what uses it", () => {
    const { spots, belts } = arrange(graph({ a: [], b: ["a"], c: ["a", "b"], late: [], d: ["c", "late"] }));
    for (const belt of belts) expect(spots.get(belt.from)!.x).toBeLessThan(spots.get(belt.to)!.x);
    expect(belts).toHaveLength(5);
    // A source only used at the end stands near the end, not at the far left.
    expect(spots.get("late")!.layer).toBe(2);
  });

  it("starts and ends belts at the right machines, and only turns square corners", () => {
    const { spots, belts } = arrange(madeUp(3, 40));
    for (const { from, to, points } of belts) {
      const [first, last] = [points[0]!, points.at(-1)!];
      expect(first[1]).toBeCloseTo(spots.get(from)!.z);
      expect(Math.abs(first[0] - spots.get(from)!.x)).toBeLessThan(MACHINE / 2);
      expect(Math.abs(last[0] - spots.get(to)!.x)).toBeLessThan(MACHINE / 2);
      expect(Math.abs(last[1] - spots.get(to)!.z)).toBeLessThan(MACHINE / 2);
      points.slice(1).forEach((p, i) => expect(p[0] === points[i]![0] || p[1] === points[i]![1]).toBe(true));
    }
  });

  it.each([1, 2, 3, 4, 5, 6, 7, 8])("keeps belts out of machines and off each other (project %i)", (seed) => {
    const layout = arrange(madeUp(seed, 60));
    expect(machinesOverlap(layout)).toBe(0);
    expect(beltsThroughMachines(layout)).toEqual([]);
    const total = layout.belts.reduce((sum, b) => sum + b.points.slice(1).reduce((s, p, i) => s + Math.abs(p[0] - b.points[i]![0]) + Math.abs(p[1] - b.points[i]![1]), 0), 0);
    expect(sharedLength(layout) / total).toBeLessThan(0.01);
  });

  it("gives every belt its own place, also at a machine with many inputs", () => {
    const parents = Array.from({ length: 12 }, (_, i) => `p${i}`);
    const layout = arrange(graph({ ...Object.fromEntries(parents.map((p) => [p, []])), a: ["p0"], mart: parents, b: ["p11"] }));
    const heights = layout.belts.filter((b) => b.to === "mart").map((b) => b.points.at(-1)![1]).sort((x, y) => x - y);
    heights.slice(1).forEach((z, i) => expect(z - heights[i]!).toBeGreaterThanOrEqual(BELT));
    const { z, dock } = layout.spots.get("mart")!;
    expect(Math.max(...heights.map((at) => Math.abs(at - z)))).toBeLessThan(dock);
    expect(beltsThroughMachines(layout)).toEqual([]);
  });

  it.each([0, 1, 12, 60])("has room for the launch pad behind %i machines", (size) => {
    const { spots, belts, bounds, pad } = arrange(madeUp(4, size));
    const edges = [...[...spots.values()].map((spot) => spot.x + MACHINE / 2), ...belts.flatMap((belt) => belt.points.map(([x]) => x + BELT / 2))];
    // You can also walk past it.
    for (const edge of edges) expect(pad.x - PAD - edge).toBeGreaterThan(3);
    expect(pad.x + PAD).toBeLessThanOrEqual(bounds.maxX);
    expect(pad.z - PAD).toBeGreaterThanOrEqual(bounds.minZ);
    expect(pad.z + PAD).toBeLessThanOrEqual(bounds.maxZ);
  });

  describe("with groups", () => {
    const grouped = (edges: Record<string, [string | null, ...string[]]>): GraphNode[] => Object.entries(edges).map(([id, [group, ...parents]]) => ({ id, group, parents }));
    // Till data goes to bronze, silver and gold. One silver table is made from another, and one gold view reads bronze.
    const shop = grouped({
      till: [null], b1: ["bronze", "till"], b2: ["bronze", "till"], b3: ["bronze", "till"], s1: ["silver", "b1"], s2: ["silver", "b2", "s1"],
      g1: ["gold", "b3"], g2: ["gold", "s2"], side: ["extra", "b3"], send: [null, "g2"],
    });

    it("gives every group an area of its own, in the order of the data", () => {
      const layout = arrange(shop);
      const { spots, zones } = layout;
      expect(zones.map((z) => z.name)).toEqual(["bronze", "silver, extra", "gold"]);
      zones.slice(1).forEach((zone, i) => expect(zone.minX).toBeGreaterThanOrEqual(zones[i]!.maxX));
      for (const { id, group } of shop) {
        const { x, z } = spots.get(id)!;
        const inside = zones.filter((zone) => x - MACHINE / 2 > zone.minX && x + MACHINE / 2 < zone.maxX && z - MACHINE / 2 > zone.minZ && z + MACHINE / 2 < zone.maxZ);
        expect(inside.map((zone) => zone.name.includes(group ?? "?"))).toEqual(group ? [true] : []);
      }
      for (const belt of layout.belts) expect(spots.get(belt.from)!.x).toBeLessThan(spots.get(belt.to)!.x);
      expect(beltsThroughMachines(layout)).toEqual([]);
      expect(machinesOverlap(layout)).toBe(0);
    });

    it("keeps a step without a group out of every area", () => {
      const layout = arrange(grouped({ till: [null], a: ["bronze", "till"], file: [null, "a"], mail: [null, "file"], b: ["silver", "a"], c: ["silver", "b"] }));
      const [bronze, silver] = layout.zones;
      expect(layout.spots.get("till")!.x).toBeLessThan(bronze!.minX);
      expect(layout.spots.get("file")!.x - MACHINE / 2).toBeGreaterThan(silver!.maxX);
      expect(layout.spots.get("mail")!.x).toBeGreaterThan(layout.spots.get("file")!.x);
      expect(beltsThroughMachines(layout)).toEqual([]);
    });

    it.each([3, 7])("stays tidy when there's a lot (project %i)", (seed) => {
      const layers = ["bronze", "silver", "gold", "marts"];
      const nodes = madeUp(seed, 400).map((node, i) => ({ ...node, group: layers[Math.floor(i / 100)]! }));
      const start = performance.now();
      const layout = arrange(nodes);
      expect(performance.now() - start).toBeLessThan(4000);
      expect(layout.zones.map((z) => z.name)).toEqual(layers);
      layout.zones.slice(1).forEach((zone, i) => expect(zone.minX).toBeGreaterThanOrEqual(layout.zones[i]!.maxX));
      expect(machinesOverlap(layout)).toBe(0);
      expect(beltsThroughMachines(layout)).toEqual([]);
    });

    it("does without areas when data goes back and forth, or when there's only one", () => {
      expect(arrange(grouped({ a: ["x"], b: ["y", "a"], c: ["x", "b"] })).zones).toEqual([]);
      expect(arrange(grouped({ a: ["x"], b: ["x", "a"] })).zones).toEqual([]);
      expect(arrange(madeUp(2, 30)).zones).toEqual([]);
    });
  });

  it("copes with nothing, loose machines and big projects", () => {
    expect(arrange([]).belts).toEqual([]);
    expect(arrange(graph({ a: [], b: [] })).spots.size).toBe(2);
    const start = performance.now();
    expect(arrange(madeUp(9, 600)).spots.size).toBe(600);
    expect(performance.now() - start).toBeLessThan(4000);
  });
});
