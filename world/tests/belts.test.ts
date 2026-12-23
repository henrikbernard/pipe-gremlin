import { describe, expect, it } from "vitest";
import type { Point } from "../src/layout";
import { along, junctions, makeBelt } from "../src/scene/belts";

const belt = (...points: Point[]) => makeBelt({ from: "a", to: "b", points }, []);

/** Where data is, in small steps from the start of a belt to its end. */
function journey(points: Point[]) {
  const { legs, length } = belt(...points);
  return Array.from({ length: Math.floor(length / 0.05) }, (_, n) => {
    const i = legs.findIndex((leg) => n * 0.05 < leg.start + leg.length);
    return along(legs, i, n * 0.05 - legs[i]!.start);
  });
}

describe("data on a belt", () => {
  const steps = journey([[0, 0], [4, 0], [4, 3], [9, 3]]);

  it("never jumps, not even where the belt turns or climbs", () => {
    steps.slice(1).forEach((to, i) => {
      const from = steps[i]!;
      expect(Math.hypot(to.x - from.x, to.z - from.z)).toBeLessThan(0.051);
      expect(Math.abs(to.y - from.y)).toBeLessThan(0.01);
    });
  });

  it("cuts corners a little, and follows the belt everywhere else", () => {
    const closest = Math.min(...steps.map(({ x, z }) => Math.hypot(x - 4, z)));
    expect(closest).toBeGreaterThan(0.2);
    expect(closest).toBeLessThan(0.3);
    expect(steps[20]).toMatchObject({ x: 1, z: 0, dir: [1, 0] });
  });

  it("also gets around two corners that are close to each other", () => {
    const close = journey([[0, 0], [2, 0], [2, 0.6], [5, 0.6]]);
    close.slice(1).forEach((to, i) => expect(Math.hypot(to.x - close[i]!.x, to.z - close[i]!.z)).toBeLessThan(0.051));
  });

  it("never makes the belt fold over itself", () => {
    for (const aside of [0.25, 0.55, -0.75, 1, -1.2, 1.3, 3]) {
      const path = journey([[0, 0], [2, 0], [2, aside], [5, aside]]);
      for (const edge of [-0.5, 0.5]) {
        const side = path.map(({ x, z, dir }) => [x - dir[1] * edge, z + dir[0] * edge] as const);
        // Both edges of the belt always go the same way as what's on it.
        side.slice(1).forEach(([x, z], i) => expect((x - side[i]![0]) * path[i]!.dir[0] + (z - side[i]![1]) * path[i]!.dir[1]).toBeGreaterThan(0));
      }
    }
  });
});

describe("hoods", () => {
  it("go over belts that cross", () => {
    expect(junctions([belt([0, 0], [8, 0]), belt([4, -3], [4, 3])])).toEqual([[4, 0]]);
  });

  it("go where a belt splits, straight on and to both sides", () => {
    expect(junctions([belt([0, 0], [8, 0]), belt([0, 0], [4, 0], [4, 5], [8, 5])])).toEqual([[4, 0]]);
    expect(junctions([belt([0, 0], [4, 0], [4, -5], [8, -5]), belt([0, 0], [4, 0], [4, 5], [8, 5])])).toEqual([[4, 0]]);
  });

  it("don't go over an ordinary corner, or belts that run side by side", () => {
    expect(junctions([belt([0, 0], [4, 0], [4, 5], [8, 5])])).toEqual([]);
    expect(junctions([belt([0, 0], [8, 0]), belt([0, 1.1], [8, 1.1])])).toEqual([]);
  });
});
