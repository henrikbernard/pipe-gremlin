import { describe, expect, it } from "vitest";
import { arrange, DOCK, type Spot } from "../src/layout";
import { pushOut, step, wayBack, type Place } from "../src/walk";

const RADIUS = 0.35;

/** Many tables going into one machine, which gives it a loading dock, and two machines behind it. */
function factory(inputs: number) {
  const parents = Array.from({ length: inputs }, (_, i) => `p${i}`);
  const layout = arrange([...parents.map((id) => ({ id, parents: [] })), { id: "mart", parents }, { id: "after", parents: ["mart"] }, { id: "other", parents: ["p0"] }]);
  return { layout, spots: [...layout.spots.values()], mart: layout.spots.get("mart")! };
}

const { layout, spots, mart } = factory(9);

/** How long it takes to get there at 60 frames a second, or null if it doesn't. */
function walk(from: Place, to: Place, among: Spot[] = spots): number | null {
  const [me, velocity, goal] = [{ ...from }, { x: 0, z: 0 }, { ...to }];
  pushOut(among, me, RADIUS);
  pushOut(among, goal, RADIUS);
  for (let frame = 0; frame < 60 * 20; frame++) {
    const distance = Math.hypot(goal.x - me.x, goal.z - me.z);
    if (distance < 0.7) return frame / 60;
    step(among, me, velocity, goal, Math.min(17, 1.5 + distance * 3.2), 1 / 60, RADIUS);
  }
  return null;
}

describe("walking", () => {
  it("stops at a loading dock", () => {
    expect(mart.dock).toBeGreaterThan(3);
    const left = mart.x - DOCK.x - DOCK.width / 2;
    const you = { x: left - 2, z: mart.z + mart.dock - 0.5 };
    for (let i = 0; i < 100; i++) {
      you.x += 0.1;
      pushOut(spots, you, RADIUS);
    }
    expect(you.x).toBeCloseTo(left - RADIUS);
    // And past the end of it, the way is free.
    const free = { x: mart.x - DOCK.x, z: mart.z + mart.dock + RADIUS + 0.1 };
    expect(pushOut(spots, { ...free }, RADIUS)).toBeNull();
  });

  it("walks around small things too", () => {
    const small: Spot = { ...mart, id: "tower", x: 0, z: 0, dock: 0, size: [1, 1] };
    expect(pushOut([small], { x: 1 + RADIUS + 0.01, z: 0 }, RADIUS)).toBeNull();
    const you = { x: 0.8, z: 0.1 };
    pushOut([small], you, RADIUS);
    expect(you.x).toBeCloseTo(1 + RADIUS);
    expect(walk({ x: -3, z: 0 }, { x: 3, z: 0.1 }, [small])).toBeLessThan(5);
  });

  it("finds the way out of the corner between a dock and its machine", () => {
    for (const side of [1, -1]) {
      const corner = { x: mart.x - 0.5, z: mart.z + side * 2.6 };
      for (const goal of [
        { x: mart.x - 6, z: mart.z - side * 6 },
        { x: mart.x - 6, z: mart.z },
        { x: mart.x - 4, z: mart.z + side * 3 },
        { x: mart.x - 0.6, z: mart.z - side * 3 },
        { x: mart.x + 5, z: mart.z - side * 2 },
      ]) {
        expect(walk(corner, goal), JSON.stringify({ side, goal })).toBeLessThan(5);
      }
    }
  });

  it("gets anywhere from anywhere", () => {
    let s = 7;
    const random = () => (s = (s * 1103515245 + 12345) % 2147483648) / 2147483648;
    const { minX, maxX, minZ, maxZ } = layout.bounds;
    const anywhere = () => ({ x: minX - 3 + random() * (maxX - minX + 6), z: minZ - 3 + random() * (maxZ - minZ + 6) });
    const stuck = Array.from({ length: 2000 }, () => [anywhere(), anywhere()] as const).filter(([from, to]) => walk(from, to) === null);
    expect(stuck).toEqual([]);
  });

  it("goes back along the belts, from every machine to every one before it", () => {
    for (const inputs of [1, 9, 24]) {
      const { layout, spots, mart } = factory(inputs);
      const stand = (id: string) => ({ x: layout.spots.get(id)!.x + 2.4, z: layout.spots.get(id)!.z + 3.9 });
      for (const raw of layout.belts.filter((belt) => belt.to === mart.id).map((belt) => belt.from)) {
        const way = wayBack(layout, ["after", mart.id, raw]);
        // It starts behind the last machine and ends at the first, on the belts and never inside a machine.
        expect(way.length).toBeGreaterThanOrEqual(4);
        for (const place of way) expect(pushOut(spots, { ...place }, RADIUS)).toBeNull();
        const [me, velocity] = [{ ...stand("after") }, { x: 0, z: 0 }];
        let frames = 0;
        for (const place of [...way, stand(raw)]) {
          while (Math.hypot(place.x - me.x, place.z - me.z) >= 1 && frames < 60 * 30) {
            step(spots, me, velocity, place, 15, 1 / 60, RADIUS);
            frames++;
          }
        }
        // As fast as the way is long, with a little time for the corners.
        const long = [stand("after"), ...way, stand(raw)].reduce((sum, place, i, all) => sum + (i ? Math.hypot(place.x - all[i - 1]!.x, place.z - all[i - 1]!.z) : 0), 0);
        expect(frames / 60, `${inputs} belts, from ${raw}`).toBeLessThan(2 + (2 * long) / 15);
      }
    }
    // Without a belt in between, there's nothing to follow.
    expect([wayBack(layout, ["after"]), wayBack(layout, ["after", "p1"])]).toEqual([[], []]);
  });

  it.each([6, 24])("gets around a dock for %i belts", (inputs) => {
    const { spots, mart } = factory(inputs);
    expect(slowWalks(spots, mart, mart)).toEqual([]);
  });

  it("gets past several docks above each other", () => {
    const parents = Array.from({ length: 8 }, (_, i) => `p${i}`);
    const marts = ["a", "b", "c"].map((id) => ({ id, parents }));
    const { spots } = arrange([...parents.map((id) => ({ id, parents: [] })), ...marts]);
    const column = marts.map((m) => spots.get(m.id)!).sort((a, b) => a.z - b.z);
    expect(new Set(column.map((s) => s.x)).size).toBe(1);
    expect(slowWalks([...spots.values()], column[0]!, column[2]!)).toEqual([]);
  });
});

/** Walks around a column of machines that take more than eight seconds, or never end. */
function slowWalks(spots: Spot[], first: Spot, last: Spot): (readonly [Place, Place])[] {
  let s = 11;
  const random = () => (s = (s * 1103515245 + 12345) % 2147483648) / 2147483648;
  const [top, bottom] = [first.z - first.dock - 4, last.z + last.dock + 4];
  const near = () => ({ x: first.x - 9 + random() * 18, z: top + random() * (bottom - top) });
  return Array.from({ length: 3000 }, () => [near(), near()] as const).filter(([from, to]) => (walk(from, to, spots) ?? Infinity) > 8);
}
