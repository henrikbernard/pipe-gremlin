// Turns a project into a factory floor: where each machine stands and how the belts run.

export interface GraphNode {
  id: string;
  parents: string[];
}

export interface Spot {
  id: string;
  x: number;
  z: number;
  layer: number;
  /** Half the length of the loading dock, for a machine with more inputs than fit on its side. */
  dock: number;
  /** Half the width and depth of something that isn't as big as a machine. */
  size?: [x: number, z: number];
}

export type Point = [x: number, z: number];

export interface BeltPath {
  from: string;
  to: string;
  points: Point[];
}

export interface Layout {
  spots: Map<string, Spot>;
  belts: BeltPath[];
  /** The middle of the launch pad, past the end of the factory. */
  pad: { x: number; z: number };
  bounds: { minX: number; maxX: number; minZ: number; maxZ: number };
}

/** Machines are this wide and deep. */
export const MACHINE = 4.4;
/** Where a loading dock stands, seen from the middle of its machine. */
export const DOCK = { x: MACHINE / 2 - 0.35, width: 1.3 };
export const BELT = 1;
/** From the middle of the launch pad to its edge. */
export const PAD = 7;

const GATE = 3.2; // Room for the check gate behind a machine.
const TRACK = 1.45; // Distance between belts that run side by side.
const APPROACH = 1.6;
const PORT = 1.1; // Distance between belts going into one machine.

/** A machine, or the place where a belt passes through a column on its way to a later one. */
interface Cell {
  owner: string;
  layer: number;
  real: boolean;
  z: number;
  into: Cell[];
  out: Cell[];
}

export function arrange(nodes: GraphNode[]): Layout {
  const columns = buildColumns(nodes);
  order(columns);
  place(columns);
  return route(nodes, columns);
}

function buildColumns(nodes: GraphNode[]): Cell[][] {
  const known = new Set(nodes.map((n) => n.id));
  const children = new Map<string, string[]>(nodes.map((n) => [n.id, []]));
  const layer = new Map<string, number>();
  // Nodes arrive parents first.
  for (const node of nodes) {
    const parents = node.parents.filter((p) => known.has(p));
    parents.forEach((p) => children.get(p)!.push(node.id));
    layer.set(node.id, Math.max(-1, ...parents.map((p) => layer.get(p) ?? 0)) + 1);
  }
  // Raw data stands right in front of the first machine that uses it.
  for (const node of nodes) {
    const users = children.get(node.id)!;
    if (node.parents.length === 0 && users.length > 0) {
      layer.set(node.id, Math.min(...users.map((c) => layer.get(c)!)) - 1);
    }
  }

  const columns: Cell[][] = [];
  const add = (owner: string, at: number, real: boolean): Cell => {
    const cell: Cell = { owner, layer: at, real, z: 0, into: [], out: [] };
    (columns[at] ??= []).push(cell);
    return cell;
  };
  const cells = new Map(nodes.map((n) => [n.id, add(n.id, layer.get(n.id)!, true)]));
  const link = (a: Cell, b: Cell) => {
    a.out.push(b);
    b.into.push(a);
  };
  for (const node of nodes) {
    const users = [...new Set(children.get(node.id)!)];
    const last = Math.max(-1, ...users.map((c) => layer.get(c)!));
    let at = cells.get(node.id)!;
    for (let l = at.layer + 1; l <= last; l++) {
      for (const user of users) if (layer.get(user) === l) link(at, cells.get(user)!);
      if (l < last) {
        const next = add(node.id, l, false);
        link(at, next);
        at = next;
      }
    }
  }
  return Array.from(columns, (c) => c ?? []);
}

/** Sorts every column so that as few belts as possible cross. */
function order(columns: Cell[][]): void {
  let best = columns.map((c) => [...c]);
  let fewest = crossings(columns);
  for (let round = 0; round < 24 && fewest > 0; round++) {
    const forward = round % 2 === 0;
    const range = forward ? columns.keys() : [...columns.keys()].reverse();
    for (const l of range) {
      const column = columns[l]!;
      const neighbours = columns[l + (forward ? -1 : 1)];
      if (!neighbours) continue;
      const index = new Map(neighbours.map((c, i) => [c, i]));
      const wish = new Map(
        column.map((cell, i) => {
          const near = forward ? cell.into : cell.out;
          return [cell, near.length ? mean(near.map((c) => index.get(c)!)) : (i / column.length) * neighbours.length];
        }),
      );
      column.sort((a, b) => wish.get(a)! - wish.get(b)!);
    }
    const now = crossings(columns);
    if (now < fewest) {
      fewest = now;
      best = columns.map((c) => [...c]);
    }
  }
  best.forEach((column, l) => (columns[l] = column));
}

function crossings(columns: Cell[][]): number {
  let total = 0;
  for (let l = 0; l + 1 < columns.length; l++) {
    const right = new Map(columns[l + 1]!.map((c, i) => [c, i]));
    const ends = columns[l]!.flatMap((c) => c.out.map((o) => right.get(o)!).sort((a, b) => a - b));
    for (let i = 0; i < ends.length; i++) for (let j = i + 1; j < ends.length; j++) if (ends[i]! > ends[j]!) total++;
  }
  return total;
}

/** How far the inputs of a machine stick out on either side. */
function overhang(cell: Cell): number {
  return cell.real ? Math.max(0, ((cell.into.length - 1) * PORT - (MACHINE - BELT)) / 2) : 0;
}

function gap(a: Cell, b: Cell): number {
  const plain = a.real && b.real ? 10.4 : a.real || b.real ? 5.6 : 1.8;
  return plain + overhang(a) + overhang(b);
}

/** Pulls every machine level with its neighbours, without ever moving two too close together. */
function place(columns: Cell[][]): void {
  for (const column of columns) {
    let z = 0;
    column.forEach((cell, i) => {
      if (i > 0) z += gap(column[i - 1]!, cell);
      cell.z = z;
    });
    column.forEach((cell) => (cell.z -= z / 2));
  }
  for (let round = 0; round < 16; round++) {
    const forward = round % 2 === 0;
    for (const column of forward ? columns : [...columns].reverse()) {
      const wishes = column.map((cell) => {
        const near = forward ? cell.into : cell.out;
        return near.length ? mean(near.map((c) => c.z)) : cell.z;
      });
      settle(column, wishes);
    }
  }
  // A coarse grid, so two heights are either the same or clearly different.
  for (const cell of columns.flat()) cell.z = Math.round(cell.z * 4) / 4;
}

/** The closest positions to the wishes that keep the order and the gaps (isotonic regression). */
function settle(column: Cell[], wishes: number[]): void {
  const offsets: number[] = [];
  column.forEach((cell, i) => offsets.push(i === 0 ? 0 : offsets[i - 1]! + gap(column[i - 1]!, cell)));
  const blocks: { sum: number; weight: number; size: number }[] = [];
  column.forEach((cell, i) => {
    // Belts that pass through weigh more, so long belts stay straight.
    const weight = cell.real ? 1 : 3;
    blocks.push({ sum: (wishes[i]! - offsets[i]!) * weight, weight, size: 1 });
    while (blocks.length > 1) {
      const [a, b] = [blocks.at(-2)!, blocks.at(-1)!];
      if (a.sum / a.weight <= b.sum / b.weight) break;
      blocks.splice(-2, 2, { sum: a.sum + b.sum, weight: a.weight + b.weight, size: a.size + b.size });
    }
  });
  let i = 0;
  for (const block of blocks) {
    for (let n = 0; n < block.size; n++, i++) column[i]!.z = block.sum / block.weight + offsets[i]!;
  }
}

interface Trunk {
  cell: Cell;
  low: number;
  high: number;
  /** Heights at which belts leave this trunk. */
  exits: number[];
  track: number;
}

function route(nodes: GraphNode[], columns: Cell[][]): Layout {
  const ports = new Map<Cell, Map<Cell, number>>();
  for (const cell of columns.flat()) {
    const into = [...cell.into].sort((a, b) => a.z - b.z);
    const heights = into.map((_, i) => (cell.real ? cell.z + (i - (into.length - 1) / 2) * PORT : cell.z));
    // A belt that is almost level with its port goes straight in, instead of making a tiny jog.
    into.forEach((from, i) => {
      const room = Math.min(from.z - (heights[i - 1] ?? -Infinity), (heights[i + 1] ?? Infinity) - from.z) >= BELT + 0.05;
      const onFace = Math.abs(from.z - cell.z) <= (MACHINE - BELT) / 2 + overhang(cell);
      if (cell.real && room && onFace && Math.abs(from.z - heights[i]!) < 0.8) heights[i] = from.z;
    });
    ports.set(cell, new Map(into.map((from, i) => [from, heights[i]!])));
  }
  const portOf = (from: Cell, to: Cell) => ports.get(to)!.get(from)!;

  const left: number[] = [];
  const trackX = new Map<Cell, number>();
  let x = 0;
  columns.forEach((column, l) => {
    left[l] = x;
    const start = x + MACHINE + GATE;
    const trunks = assignTracks(column, portOf);
    for (const trunk of trunks) trackX.set(trunk.cell, start + trunk.track * TRACK);
    const tracks = trunks.length ? Math.max(...trunks.map((t) => t.track)) + 1 : 1;
    x = start + tracks * TRACK + APPROACH;
  });

  const spots = new Map<string, Spot>();
  const belts: BeltPath[] = [];
  for (const cell of columns.flat()) {
    const dock = overhang(cell) > 0 ? MACHINE / 2 + overhang(cell) + 0.1 : 0;
    if (cell.real) spots.set(cell.owner, { id: cell.owner, x: left[cell.layer]! + MACHINE / 2, z: cell.z, layer: cell.layer, dock });
  }
  for (const start of columns.flat().filter((c) => c.real)) {
    const walk = (cell: Cell, trail: Point[]) => {
      for (const next of cell.out) {
        const port = portOf(cell, next);
        const track = trackX.get(cell);
        const points: Point[] = [...trail];
        const level = Math.abs(port - cell.z) < 0.01;
        const z = level ? cell.z : port;
        if (track !== undefined && !level) points.push([track, cell.z], [track, z]);
        if (next.real) {
          points.push([left[next.layer]! + 0.5, z]);
          belts.push({ from: start.owner, to: next.owner, points: simplify(points) });
        } else walk(next, points);
      }
    };
    walk(start, [[left[start.layer]! + MACHINE - 0.5, start.z]]);
  }

  // Centre the factory around the origin, front to back.
  const all = [...spots.values()];
  const rank = new Map(nodes.map((n, i) => [n.id, i]));
  belts.sort((a, b) => rank.get(a.from)! - rank.get(b.from)! || rank.get(a.to)! - rank.get(b.to)!);
  const span = (values: number[]) => (values.length ? [Math.min(...values), Math.max(...values)] : [0, 0]);
  const [minX, maxX] = span(all.map((s) => s.x));
  const [minZ, maxZ] = span([...all.map((s) => s.z), ...belts.flatMap((b) => b.points.map((p) => p[1]))]);
  // Level with the end of the line, and far enough away for a rocket.
  const last = all.filter((s) => s.x === maxX).map((s) => s.z);
  const pad = { x: maxX! + PAD + 10, z: last.length ? mean(last) : 0 };
  return { spots, belts, pad, bounds: { minX: minX!, maxX: pad.x + PAD, minZ: Math.min(minZ!, pad.z - PAD), maxZ: Math.max(maxZ!, pad.z + PAD) } };
}

/** Gives every belt that changes height its own lane, so belts from different machines never share one. */
function assignTracks(column: Cell[], portOf: (from: Cell, to: Cell) => number): Trunk[] {
  const trunks: Trunk[] = [];
  for (const cell of column) {
    const exits = cell.out.map((next) => portOf(cell, next));
    if (exits.some((z) => Math.abs(z - cell.z) > 0.01)) {
      trunks.push({ cell, exits, low: Math.min(cell.z, ...exits), high: Math.max(cell.z, ...exits), track: -1 });
    }
  }
  // If A enters at the height where B leaves, A must turn off before B does.
  const before = new Map(trunks.map((t) => [t, new Set<Trunk>()]));
  for (const a of trunks) {
    for (const b of trunks) {
      if (a !== b && b.exits.some((z) => Math.abs(z - a.cell.z) < BELT + 0.05)) before.get(b)!.add(a);
    }
  }
  const waiting = new Set(trunks);
  const done: Trunk[] = [];
  while (waiting.size) {
    const list = [...waiting];
    // Two belts can block each other. Then the one with the fewest conflicts goes first.
    const open = (t: Trunk) => [...before.get(t)!].filter((o) => waiting.has(o)).length;
    const next = list.reduce((a, b) => (open(b) < open(a) ? b : a));
    let track = Math.max(-1, ...[...before.get(next)!].map((t) => t.track)) + 1;
    while (done.some((t) => t.track === track && t.low - BELT < next.high && next.low - BELT < t.high)) track++;
    next.track = track;
    waiting.delete(next);
    done.push(next);
  }
  return trunks;
}

function simplify(points: Point[]): Point[] {
  const out: Point[] = [];
  for (const point of points) {
    const [a, b] = [out.at(-2), out.at(-1)];
    if (b && b[0] === point[0] && b[1] === point[1]) continue;
    if (a && b && ((a[0] === b[0] && b[0] === point[0]) || (a[1] === b[1] && b[1] === point[1]))) out.pop();
    out.push(point);
  }
  return out;
}

function mean(values: number[]): number {
  return values.reduce((a, b) => a + b, 0) / values.length;
}
