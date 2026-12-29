// Walking: around the machines, not through them. No drawing in here, so that it can be tested.

import { DOCK, MACHINE, type Layout, type Spot } from "./layout";

export interface Place {
  x: number;
  z: number;
}

/** Something solid that someone ran into, and the axis along which its wall runs. */
export interface Wall extends Place {
  along: "x" | "z";
}

/** Half a machine. You can stand a little closer than its foundation. */
const HALF = MACHINE / 2 - 0.1;

/** Moves someone out of the machines and docks, the shortest way. Returns what they ran into. */
export function pushOut(spots: Iterable<Spot>, position: Place, radius: number): Wall | null {
  let wall: Wall | null = null;
  const push = (x: number, z: number, width: number, depth: number) => {
    const [dx, dz] = [position.x - x, position.z - z];
    const [inX, inZ] = [width + radius - Math.abs(dx), depth + radius - Math.abs(dz)];
    if (inX <= 0 || inZ <= 0) return;
    const along = inX < inZ ? "z" : "x";
    if (along === "z") position.x += (Math.sign(dx) || 1) * inX;
    else position.z += (Math.sign(dz) || 1) * inZ;
    wall = { x, z, along };
  };
  for (const spot of spots) {
    if (Math.abs(position.x - spot.x) > MACHINE || Math.abs(position.z - spot.z) > MACHINE + spot.dock) continue;
    push(spot.x, spot.z, ...(spot.size ?? [HALF, HALF] as const));
    if (spot.dock) push(spot.x - DOCK.x, spot.z, DOCK.width / 2, spot.dock);
  }
  return wall;
}

/**
 * Where to head first. A loading dock sticks out past its machine. From the corner between the two,
 * the straight way and the way along the wall both lead back into that corner, and in front of a long
 * dock they can cancel each other out.
 */
export function headFor(spots: Iterable<Spot>, from: Place, goal: Place, radius: number): Place {
  // What's in the way first counts. The rest is for later.
  let [first, aim] = [Infinity, goal];
  for (const spot of spots) {
    if (!spot.dock) continue;
    const dock = { x: spot.x - DOCK.x, z: spot.z, width: DOCK.width / 2 + radius, depth: spot.dock + radius };
    const body = { x: spot.x, z: spot.z, width: HALF + radius, depth: HALF + radius };
    const [atDock, atBody] = [crosses(from, goal, dock), crosses(from, goal, body)];
    if (Math.min(atDock, atBody) >= first) continue;
    const side = Math.sign(from.z - spot.z) || 1;
    const out = (from.z - spot.z) * side;
    const [left, right] = [dock.x - dock.width - 0.1, dock.x + dock.width + 0.1];
    const end = (side: number) => spot.z + side * (dock.depth + 0.1);
    // In front of or behind the machine, or past an end of the dock.
    const beside = out > HALF && from.x > dock.x - dock.width && from.x < body.x + body.width;
    let next: Place | null = null;
    if (atDock < Infinity) {
      // Including right against its inner wall.
      const past = goal.x > dock.x + dock.width - 0.01;
      const detour = (side: number) => Math.abs(from.z - end(side)) + Math.abs(goal.z - end(side));
      if (past && out >= dock.depth) next = { x: right, z: end(side) };
      else if (beside) next = { x: left, z: end(side) };
      else if (from.x < dock.x) next = { x: left, z: end(past ? (detour(1) <= detour(-1) ? 1 : -1) : Math.sign(goal.z - spot.z) || 1) };
    } else if (beside && from.x > dock.x && goal.x < body.x + body.width && goal.x > dock.x) {
      next = { x: body.x + body.width + 0.1, z: spot.z + side * (body.depth + 0.1) };
    }
    if (next) [first, aim] = [Math.min(atDock, atBody), next];
  }
  return aim;
}

/** How far along the straight way a box begins, from 0 to 1, or Infinity if it isn't in the way. */
function crosses(a: Place, b: Place, box: Place & { width: number; depth: number }): number {
  let [enter, leave] = [0, 1];
  for (const [axis, half] of [["x", box.width], ["z", box.depth]] as const) {
    const [start, way] = [a[axis] - box[axis], b[axis] - a[axis]];
    // Touching a wall isn't running through it.
    const reach = half - 0.001;
    if (way === 0) {
      if (Math.abs(start) >= reach) return Infinity;
      continue;
    }
    const [one, two] = [(-reach - start) / way, (reach - start) / way];
    enter = Math.max(enter, Math.min(one, two));
    leave = Math.min(leave, Math.max(one, two));
  }
  return enter < leave ? enter : Infinity;
}

/** The way back from one machine to the next, on the belts between them and against their direction. */
export function wayBack({ belts, spots }: Pick<Layout, "belts" | "spots">, ids: string[]): Place[] {
  return ids.slice(1).flatMap((id, i) => {
    const belt = belts.find(({ from, to }) => from === id && to === ids[i]);
    const [start, end] = [spots.get(id), spots.get(ids[i]!)];
    if (!belt || !start || !end) return [];
    // It begins and ends inside a machine, and nobody gets in there.
    const outside = MACHINE / 2 + 0.8;
    const [first, last] = [belt.points[0]![1], belt.points.at(-1)![1]];
    const between = belt.points.slice(1, -1).map(([x, z]) => ({ x, z }));
    return [{ x: start.x + outside, z: first }, ...between, { x: end.x - outside, z: last }].reverse();
  });
}

/** One step towards a goal, around whatever is in the way. */
export function step(spots: Iterable<Spot>, position: Place, velocity: Place, goal: Place, speed: number, dt: number, radius: number): void {
  const aim = headFor(spots, position, goal, radius);
  const [dx, dz] = [aim.x - position.x, aim.z - position.z];
  const distance = Math.hypot(dx, dz) || 1;
  const change = 1 - Math.exp(-dt * 10);
  velocity.x += ((dx / distance) * speed - velocity.x) * change;
  velocity.z += ((dz / distance) * speed - velocity.z) * change;
  position.x += velocity.x * dt;
  position.z += velocity.z * dt;
  const wall = pushOut(spots, position, radius);
  if (!wall || speed === 0) return;
  // Along the wall, towards the corner on the side of the goal.
  position[wall.along] += (Math.sign(aim[wall.along] - wall[wall.along]) || 1) * speed * 0.8 * dt;
  pushOut(spots, position, radius);
}
