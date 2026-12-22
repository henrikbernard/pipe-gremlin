// The machines. Belts come in from the left (-x) and leave to the right (+x).
import * as THREE from "three";
import type { Kind } from "../api";
import { COLORS as C } from "./palette";
import { ball, box, gear, part, ring, solid, tube } from "./shapes";

export interface Model {
  body: THREE.BufferGeometry;
  /** The part that turns while there's work, around its own centre. */
  rotor: THREE.BufferGeometry;
  rotorAt: [number, number, number];
  axis: "x" | "y" | "z";
  lamp: [number, number, number];
  smoke: [number, number, number];
  ghost?: boolean;
}

const HALF = Math.PI / 2;
const slab = (color: number = C.steelDark) => part(box(4.2, 0.5, 4.2, 0.12), color, { at: [0, 0.4, 0] });
const mouths = () => [
  part(box(0.8, 0.95, 3.6), C.steelDark, { at: [-1.75, 0.95, 0] }),
  part(box(0.8, 0.95, 1.7), C.steelDark, { at: [1.75, 0.95, 0] }),
  part(box(0.86, 0.12, 1.76), C.hiVis, { at: [1.75, 1.4, 0] }),
];
const lampPost = (x: number, z: number, y: number) => part(tube(0.07, 0.07, 0.6, 8), C.steelDark, { at: [x, y, z] });

function table(): Model {
  return {
    body: solid(
      slab(),
      ...mouths(),
      part(box(3.3, 2, 3.4, 0.22), C.bottle, { at: [0, 1.6, 0] }),
      part(box(3.36, 0.32, 3.46, 0.06), C.cream, { at: [0, 2.05, 0] }),
      part(box(1.7, 0.75, 0.1), C.rubber, { at: [-0.4, 1.25, 1.72] }),
      ...[-0.95, -0.4, 0.15].map((x) => part(box(0.36, 0.5, 0.06, 0.04), 0xf6cf7a, { at: [x, 1.25, 1.77] })),
      part(tube(1.35, 1.45, 0.35, 28), C.steel, { at: [-0.15, 2.72, -0.1] }),
      part(tube(0.34, 0.34, 2.1, 14), C.steel, { at: [1.15, 3.1, -1.15] }),
      part(tube(0.44, 0.44, 0.18, 14), C.steelDark, { at: [1.15, 4.1, -1.15] }),
      part(tube(0.24, 0.24, 1.5, 12), C.steel, { at: [1.2, 2.9, -0.4] }),
      part(tube(0.42, 0.42, 1.9, 16), C.cream, { at: [0.2, 1.2, -1.95], turn: [0, 0, HALF] }),
      lampPost(1.2, 1.3, 2.8),
    ),
    rotor: solid(part(gear(1.2, 11, 0.26), C.mustard), part(tube(0.4, 0.4, 0.5, 14), C.steelDark, { at: [0, 0.18, 0] })),
    rotorAt: [-0.15, 2.93, -0.1],
    axis: "y",
    lamp: [1.2, 3.25, 1.3],
    smoke: [1.15, 4.3, -1.15],
  };
}

function incremental(): Model {
  const crates = [0, 1, 2, 3].map((i) => part(box(1.15, 0.72, 1.15, 0.07), i % 2 ? C.cream : C.brass, { at: [0.75, 2.98 + i * 0.76, -0.85], turn: [0, i * 0.09 - 0.1, 0] }));
  return {
    body: solid(
      slab(),
      ...mouths(),
      part(box(3.3, 2, 3.4, 0.22), C.mustard, { at: [0, 1.6, 0] }),
      part(box(3.36, 0.3, 3.46, 0.06), C.steelDark, { at: [0, 2.1, 0] }),
      ...[0.05, 1.45].map((x) => part(box(0.12, 3.6, 0.12, 0.03), C.steelDark, { at: [x, 4.2, -1.6] })),
      part(box(1.6, 0.12, 0.12, 0.03), C.steelDark, { at: [0.75, 5.95, -1.6] }),
      ...crates,
      part(tube(0.5, 0.62, 0.5, 18), C.steel, { at: [-0.9, 2.8, -0.8] }),
      lampPost(1.2, 1.3, 2.8),
    ),
    rotor: solid(part(gear(0.95, 9, 0.22), C.cream, { turn: [HALF, 0, 0] }), part(tube(0.24, 0.24, 0.5, 12), C.steelDark, { turn: [HALF, 0, 0] })),
    rotorAt: [-0.5, 1.5, 1.72],
    axis: "z",
    lamp: [1.2, 3.25, 1.3],
    smoke: [-0.9, 3.2, -0.8],
  };
}

function view(): Model {
  const posts = [[-1.3, -1.3], [-1.3, 1.3], [1.3, -1.3], [1.3, 1.3]] as const;
  return {
    body: solid(
      slab(),
      ...mouths(),
      part(tube(1.6, 1.75, 0.5, 28), C.teal, { at: [0, 0.9, 0] }),
      ...posts.map(([x, z]) => part(box(0.22, 2.5, 0.22, 0.05), C.teal, { at: [x, 1.8, z] })),
      ...[-1.3, 1.3].flatMap((o) => [
        part(box(2.8, 0.22, 0.22, 0.05), C.cream, { at: [0, 3.05, o] }),
        part(box(0.22, 0.22, 2.8, 0.05), C.cream, { at: [o, 3.05, 0] }),
      ]),
      part(tube(0.2, 0.3, 0.5, 14), C.steelDark, { at: [0, 1.3, 0] }),
      lampPost(1.3, 1.3, 3.4),
    ),
    // A lens: views only look at data, they don't keep any.
    rotor: solid(part(ring(0.86, 0.12), C.brass), part(tube(0.78, 0.78, 0.07, 28), 0xbfe3e6, { turn: [HALF, 0, 0] })),
    rotorAt: [0, 2.1, 0],
    axis: "y",
    lamp: [1.3, 3.85, 1.3],
    smoke: [0, 3.3, 0],
  };
}

function seed(): Model {
  return {
    body: solid(
      slab(),
      ...mouths().slice(1),
      ...[[-0.95, -0.95], [-0.95, 0.95], [0.95, -0.95], [0.95, 0.95]].map(([x, z]) => part(tube(0.13, 0.13, 1.4, 10), C.steelDark, { at: [x!, 1.3, z!] })),
      part(tube(1.45, 0.5, 1.1, 28), C.steel, { at: [0, 1.75, 0] }),
      part(tube(1.45, 1.45, 1.9, 28), C.cream, { at: [0, 3.2, 0] }),
      part(tube(1.48, 1.48, 0.28, 28), C.hiVis, { at: [0, 3.5, 0] }),
      part(tube(0.35, 1.5, 0.6, 28), C.steel, { at: [0, 4.4, 0] }),
      part(box(0.1, 3.6, 0.5, 0.03), C.steelDark, { at: [-1.5, 2.5, 0] }),
      lampPost(1.4, 1.4, 0.95),
    ),
    rotor: solid(...[0, 1, 2].map((i) => part(box(1.05, 0.07, 0.24, 0.03), C.steelDark, { turn: [0.35, (i * Math.PI * 2) / 3, 0], at: [Math.cos((i * Math.PI * 2) / 3) * 0.4, 0, -Math.sin((i * Math.PI * 2) / 3) * 0.4] })), part(ball(0.18), C.hiVis)),
    rotorAt: [0, 4.85, 0],
    axis: "y",
    lamp: [1.4, 1.4, 1.4],
    smoke: [0, 4.9, 0],
  };
}

function source(): Model {
  const legs = [[-1, -1], [-1, 1], [1, -1], [1, 1]] as const;
  return {
    body: solid(
      ...legs.map(([x, z]) => part(box(0.28, 4, 0.28, 0.06), C.rust, { at: [x * 1.15, 2, z * 1.15], turn: [z * -0.24, 0, x * 0.24] })),
      ...[1.2, 2.5].flatMap((y) => {
        const w = 3.3 - y * 0.5;
        return [-1, 1].flatMap((s) => [
          part(box(w, 0.14, 0.14, 0.03), C.steelDark, { at: [0, y, (s * w) / 2.1] }),
          part(box(0.14, 0.14, w, 0.03), C.steelDark, { at: [(s * w) / 2.1, y, 0] }),
        ]);
      }),
      part(box(1.7, 0.95, 1.7, 0.14), C.rust, { at: [0, 4.1, 0] }),
      part(box(1.76, 0.22, 1.76, 0.05), C.cream, { at: [0, 4.2, 0] }),
      part(tube(0.3, 0.3, 0.7, 12), C.steelDark, { at: [-0.4, 4.8, -0.3] }),
      part(box(1.6, 0.5, 1.5, 0.08), C.steelDark, { at: [1.7, 0.55, 0] }),
      lampPost(0.6, 0.6, 4.7),
    ),
    rotor: solid(
      part(tube(0.17, 0.17, 2.6, 12), C.steel, { at: [0, 0.5, 0] }),
      ...[0, 1, 2, 3, 4].map((i) => part(box(1.1 - i * 0.1, 0.09, 0.34, 0.03), C.steel, { at: [0, 0.6 - i * 0.34, 0], turn: [0.3, i * 0.75, 0] })),
      part(new THREE.ConeGeometry(0.34, 0.7, 12), C.steelDark, { at: [0, -1, 0], turn: [Math.PI, 0, 0] }),
    ),
    rotorAt: [0, 1.75, 0],
    axis: "y",
    lamp: [0.6, 5.1, 0.6],
    smoke: [-0.4, 5.2, -0.3],
  };
}

function ephemeral(): Model {
  return {
    body: solid(
      part(box(4.1, 0.2, 4.1, 0.05), C.blueprint, { at: [0, 0.25, 0] }),
      part(box(2.9, 1.5, 2.9, 0.16), C.blueprint, { at: [0, 1.1, 0] }),
      part(tube(0.07, 0.07, 0.6, 8), C.blueprint, { at: [1.1, 2.1, 1.1] }),
    ),
    rotor: part(gear(0.9, 9, 0.2), C.cream),
    rotorAt: [0, 1.95, 0],
    axis: "y",
    lamp: [1.1, 2.5, 1.1],
    smoke: [0, 2.2, 0],
    ghost: true,
  };
}

function exposure(): Model {
  const bars = [0.7, 1.15, 0.9, 1.5];
  return {
    body: solid(
      part(box(4.3, 0.6, 4.3, 0.12), C.slate, { at: [0, 0.4, 0] }),
      part(box(4.36, 0.12, 4.36, 0.05), C.cream, { at: [0, 0.68, 0] }),
      ...[-1.4, 1.4].map((x) => part(box(0.24, 4.2, 0.24, 0.05), C.steelDark, { at: [x, 2.7, -1.2] })),
      part(box(3.9, 2.5, 0.3, 0.08), C.slate, { at: [0, 3.5, -1.05] }),
      part(box(3.6, 2.2, 0.1, 0.04), C.cream, { at: [0, 3.5, -0.88] }),
      ...bars.map((h, i) => part(box(0.5, h, 0.08, 0.02), i === 3 ? C.hiVis : C.slate, { at: [-1.15 + i * 0.77, 2.6 + h / 2, -0.8] })),
      part(box(1.3, 0.8, 1.1, 0.06), C.brass, { at: [-0.9, 1.1, 0.9], turn: [0, 0.2, 0] }),
      part(box(0.9, 0.6, 0.9, 0.06), C.cream, { at: [0.6, 1, 1.1], turn: [0, -0.3, 0] }),
      lampPost(1.8, 1.8, 0.95),
    ),
    rotor: solid(part(new THREE.SphereGeometry(0.62, 18, 8, 0, Math.PI * 2, 0, 1.1), C.cream, { turn: [1.9, 0, 0], at: [0, 0.25, -0.1] }), part(tube(0.06, 0.06, 0.6, 8), C.steelDark, { at: [0, 0, 0] })),
    rotorAt: [1.4, 5.1, -1.2],
    axis: "y",
    lamp: [1.8, 1.4, 1.8],
    smoke: [0, 5, -1],
  };
}

export const MODELS: Record<Kind, () => Model> = { source, seed, view, table, incremental, ephemeral, exposure };

/** Stands over the outgoing belt when a machine has checks. One light per check. */
export function gate(): THREE.BufferGeometry {
  return solid(
    ...[-0.95, 0.95].flatMap((z) => [
      part(box(0.3, 2.1, 0.26, 0.05), C.steelDark, { at: [0, 1.1, z] }),
      part(box(0.36, 0.3, 0.32, 0.05), C.hiVis, { at: [0, 0.35, z] }),
    ]),
    part(box(0.5, 0.55, 2.4, 0.08), C.cream, { at: [0, 2.25, 0] }),
    part(box(0.54, 0.1, 2.44, 0.03), C.steelDark, { at: [0, 2.56, 0] }),
  );
}
