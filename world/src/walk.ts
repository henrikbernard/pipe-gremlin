// Walking: around the machines, not through them. No drawing in here, so that it can be tested.

import { DOCK, MACHINE, type Spot } from "./layout";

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
    push(spot.x, spot.z, HALF, HALF);
    if (spot.dock) push(spot.x - DOCK.x, spot.z, DOCK.width / 2, spot.dock);
  }
  return wall;
}

/**
 * Where to head first. A loading dock sticks out past its machine. From the corner between the two,
 * the straight way and the way along the wall both lead back into that corner.
 */
export function headFor(spots: Iterable<Spot>, from: Place, goal: Place, radius: number): Place {
  for (const spot of spots) {
    if (!spot.dock) continue;
    const side = Math.sign(from.z - spot.z) || 1;
    const dock = { x: spot.x - DOCK.x, z: spot.z, width: DOCK.width / 2 + radius, depth: spot.dock + radius };
    const body = { x: spot.x, z: spot.z, width: HALF + radius, depth: HALF + radius };
    const beside = from.x > dock.x - dock.width && from.x < body.x + body.width && (from.z - spot.z) * side > HALF;
    if (!beside) continue;
    if (goal.x < dock.x + dock.width) {
      if (crosses(from, goal, dock)) return { x: dock.x - dock.width - 0.1, z: spot.z + side * (dock.depth + 0.1) };
    } else if (goal.x < body.x + body.width && crosses(from, goal, body)) {
      return { x: body.x + body.width + 0.1, z: spot.z + side * (body.depth + 0.1) };
    }
  }
  return goal;
}

/** Whether the straight way runs through a box. */
function crosses(a: Place, b: Place, box: Place & { width: number; depth: number }): boolean {
  let [enter, leave] = [0, 1];
  for (const [axis, half] of [["x", box.width], ["z", box.depth]] as const) {
    const [start, way] = [a[axis] - box[axis], b[axis] - a[axis]];
    // Touching a wall isn't running through it.
    const reach = half - 0.001;
    if (way === 0) {
      if (Math.abs(start) >= reach) return false;
      continue;
    }
    const [one, two] = [(-reach - start) / way, (reach - start) / way];
    enter = Math.max(enter, Math.min(one, two));
    leave = Math.min(leave, Math.max(one, two));
  }
  return enter < leave;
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
