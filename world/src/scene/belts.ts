// Belts and the data on them. Items keep the colours of the raw tables they came from.
import * as THREE from "three";
import type { Flow } from "../flow";
import { BELT, type BeltPath, type Point } from "../layout";
import { mergeGeometries } from "three/addons/utils/BufferGeometryUtils.js";
import { modelOf, shapeOf, type Models } from "./assets";
import { Crowd } from "./crowd";
import { BELTS, TAINTED } from "./palette";

const BROKEN = TAINTED.map((color) => new THREE.Color(color));
const TOP = 0.3;
const MAX_ITEMS = 7000;
/** Items further away than this are too small to see. */
const VIEW = 75;
/** How far before and after a corner a belt starts to turn. */
const TURN = 0.62;
/** The same for a step to the side that's too small for two of those corners. */
const SWAY = 1.05;

interface Leg {
  from: Point;
  dir: Point;
  start: number;
  length: number;
  y: number;
  /** How much of its start and its end belongs to a corner. */
  turns: [number, number];
  /** Whether this is only a small step to the side, that the belt takes in one smooth curve. */
  jog: boolean;
}

export interface Belt {
  path: BeltPath;
  legs: Leg[];
  length: number;
  colors: THREE.Color[];
  /** Null while there's nothing to carry. */
  flow: Flow | null;
  /** Whether what it carries was broken by the gremlin. */
  tainted: boolean;
  surface: THREE.BufferGeometry;
}

export function makeBelt(path: BeltPath, colors: THREE.Color[]): Belt {
  const legs: Leg[] = [];
  let start = 0;
  path.points.slice(1).forEach((to, i) => {
    const from = path.points[i]!;
    const [dx, dz] = [to[0] - from[0], to[1] - from[1]];
    const length = Math.hypot(dx, dz);
    // Belts running front to back sit a little higher, so crossings look like a flyover. The two
    // directions differ by a hair, so that arrows never mix where a belt splits both ways.
    const y = dz === 0 ? TOP : dz > 0 ? TOP + 0.07 : TOP + 0.078;
    legs.push({ from, dir: [dx / length, dz / length], start, length, y, turns: [0, 0], jog: false });
    start += length;
  });
  legs.forEach((leg, i) => {
    const [before, after] = [legs[i - 1], legs[i + 1]];
    if (!before || !after || leg.length >= 2 * TURN || before.jog) return;
    if (before.dir[0] !== after.dir[0] || before.dir[1] !== after.dir[1]) return;
    leg.jog = true;
    before.turns[1] = after.turns[0] = Math.min(SWAY, before.length / 2, after.length / 2);
  });
  legs.slice(1).forEach((leg, i) => {
    const before = legs[i]!;
    if (!leg.jog && !before.jog) before.turns[1] = leg.turns[0] = Math.min(TURN, before.length / 2, leg.length / 2);
  });
  return { path, legs, length: start, colors, flow: null, tainted: false, surface: ribbon(slices(legs), [[-BELT / 2, 0], [BELT / 2, 0]]) };
}

/** Where something is after it has gone this far along a leg. Corners are round. */
export function along(legs: Leg[], i: number, d: number): { x: number; z: number; y: number; dir: Point } {
  const { from, dir, length, y, turns, jog } = legs[i]!;
  const [before, after] = [legs[i - 1], legs[i + 1]];
  if (jog) return sway(legs, i, d);
  if (before?.jog && d < turns[0]) return sway(legs, i - 1, before.length + d);
  if (after?.jog && d > length - turns[1]) return sway(legs, i + 1, d - length);
  if (before && d < turns[0]) return corner(before, legs[i]!, 0.5 + d / turns[0] / 2);
  if (after && d > length - turns[1]) return corner(legs[i]!, after, (1 - (length - d) / turns[1]) / 2);
  return { x: from[0] + dir[0] * d, z: from[1] + dir[1] * d, y, dir };
}

/** `t` goes from 0 to 1 while the belt turns. */
function corner(a: Leg, b: Leg, t: number): { x: number; z: number; y: number; dir: Point } {
  const r = b.turns[0];
  const [sin, cos] = [Math.sin((t * Math.PI) / 2), Math.cos((t * Math.PI) / 2)];
  // Around the middle of the bend, which is this far before the corner and this far after it.
  const at = (n: 0 | 1) => b.from[n] - a.dir[n] * r * (1 - sin) + b.dir[n] * r * (1 - cos);
  return { x: at(0), z: at(1), y: a.y + (b.y - a.y) * t, dir: [a.dir[0] * cos + b.dir[0] * sin, a.dir[1] * cos + b.dir[1] * sin] };
}

/** A small step to the side. `d` is 0 where that leg would begin, and starts before that. */
function sway(legs: Leg[], i: number, d: number): { x: number; z: number; y: number; dir: Point } {
  const [{ dir: ahead, y, turns: [, reach] }, { from, dir: aside, length }] = [legs[i - 1]!, legs[i]!];
  const t = (d + reach) / (2 * reach + length);
  const [on, over] = [(2 * t - 1) * reach, t * t * (3 - 2 * t) * length];
  const [vx, vz] = [0, 1].map((n) => ahead[n]! * 2 * reach + aside[n]! * 6 * t * (1 - t) * length) as [number, number];
  const long = Math.hypot(vx, vz);
  return { x: from[0] + ahead[0] * on + aside[0] * over, z: from[1] + ahead[1] * on + aside[1] * over, y, dir: [vx / long, vz / long] };
}

interface Slice {
  x: number;
  z: number;
  y: number;
  dir: Point;
  along: number;
}

/** A belt cut across, at every place where it changes. It begins and ends inside a machine. */
function slices(legs: Leg[]): Slice[] {
  return legs.flatMap((leg, i) => {
    if (leg.jog) {
      const reach = legs[i - 1]!.turns[1];
      return Array.from({ length: 13 }, (_, n) => ((n + 1) / 14) * (2 * reach + leg.length) - reach).map((d) => ({ ...sway(legs, i, d), along: leg.start + d }));
    }
    const [first, last] = [i === 0, i === legs.length - 1];
    const straight = [first ? -BELT / 2 : leg.turns[0], last ? leg.length + BELT / 2 : leg.length - leg.turns[1]];
    const bend = last || legs[i + 1]!.jog ? [] : [1, 2, 3, 4, 5, 6, 7].map((n) => ({ ...corner(leg, legs[i + 1]!, n / 8), along: leg.start + leg.length + (n / 4 - 1) * leg.turns[1] }));
    return [...straight.map((d) => ({ x: leg.from[0] + leg.dir[0] * d, z: leg.from[1] + leg.dir[1] * d, y: leg.y, dir: leg.dir, along: leg.start + d })), ...bend];
  });
}

/** Pulls a line across the belt, of how far to the side and how high, along the whole belt. */
function ribbon(cuts: Slice[], line: [side: number, high: number][], ground = false): THREE.BufferGeometry {
  const [position, normal, uv, index] = [[] as number[], [] as number[], [] as number[], [] as number[]];
  line.slice(1).forEach(([s1, h1], k) => {
    const [s0, h0] = line[k]!;
    const long = Math.hypot(s1 - s0, h1 - h0);
    const [out, up] = [-(h1 - h0) / long, (s1 - s0) / long];
    cuts.forEach(({ x, z, y, dir, along }, i) => {
      for (const [s, high, v] of [[s0, h0, 0], [s1, h1, 1]] as const) {
        position.push(x - dir[1] * s, ground && high < -0.1 ? 0 : y + high, z + dir[0] * s);
        normal.push(-dir[1] * out, up, dir[0] * out);
        uv.push(along, v);
      }
      if (i === 0) return;
      const n = position.length / 3 - 4;
      index.push(n, n + 1, n + 2, n + 2, n + 1, n + 3);
    });
  });
  const geometry = new THREE.BufferGeometry();
  geometry.setAttribute("position", new THREE.Float32BufferAttribute(position, 3));
  geometry.setAttribute("normal", new THREE.Float32BufferAttribute(normal, 3));
  geometry.setAttribute("uv", new THREE.Float32BufferAttribute(uv, 2));
  geometry.setIndex(index);
  return geometry;
}

const RAIL = 0.1;
/** Seen from the end of a belt: up the outside, over the top and down to the belt. */
const RAILS: [number, number][][] = [
  [[BELT / 2 - 0.01, -0.02], [BELT / 2 - 0.01, 0.055], [BELT / 2 + RAIL - 0.025, 0.055], [BELT / 2 + RAIL, 0.02], [BELT / 2 + RAIL, -1]],
  [[-BELT / 2 - RAIL, -1], [-BELT / 2 - RAIL, 0.02], [-BELT / 2 - RAIL + 0.025, 0.055], [-BELT / 2 + 0.01, 0.055], [-BELT / 2 + 0.01, -0.02]],
];

/** Where belts split or cross. A hood goes over those, so nobody sees data run through data. */
export function junctions(all: Belt[]): Point[] {
  const found = new Map<string, Point>();
  const mark = (x: number, z: number) => found.set(`${x.toFixed(1)},${z.toFixed(1)}`, [x, z]);
  const [across, down] = [0, 1].map((n) => all.flatMap((belt) => belt.legs.filter((leg) => leg.dir[n] !== 0).map((leg) => ({ belt, leg })))) as [{ belt: Belt; leg: Leg }[], { belt: Belt; leg: Leg }[]];
  // How far along a leg this is, or nothing when it's past one of its ends.
  const on = ({ from, dir, length }: Leg, x: number, z: number) => {
    const d = (x - from[0]) * dir[0] + (z - from[1]) * dir[1];
    return d > -0.01 && d < length + 0.01 ? { inside: d > 0.3 && d < length - 0.3 } : null;
  };
  // Belts that leave the same corner in different directions.
  const bends = new Map<string, string>();
  for (const { legs } of all) {
    legs.slice(1).forEach((leg, i) => {
      const [place, way] = [leg.from.map((v) => v.toFixed(1)).join(), [...legs[i]!.dir, ...leg.dir].join()];
      if ((bends.get(place) ?? way) !== way) mark(...leg.from);
      bends.set(place, way);
    });
  }
  for (const h of across) {
    for (const v of down) {
      const [x, z] = [v.leg.from[0], h.leg.from[1]];
      const [a, b] = [on(h.leg, x, z), on(v.leg, x, z)];
      // An ordinary corner is where two legs of the same belt end.
      if (a && b && (a.inside || b.inside)) mark(x, z);
    }
  }
  return [...found.values()];
}

export class Belts {
  readonly group = new THREE.Group();
  private readonly surfaces: THREE.Mesh[] = [];
  private readonly rails: THREE.Mesh<THREE.BufferGeometry, THREE.MeshStandardMaterial>;
  private readonly hoods: Crowd;
  private readonly items: THREE.InstancedMesh;
  private readonly materials: THREE.MeshStandardMaterial[];
  private readonly matrix = new THREE.Matrix4();
  private time = 0;

  constructor(readonly all: Belt[], models: Models) {
    this.materials = BELTS.map((color) => new THREE.MeshStandardMaterial({ map: chevrons(color), roughness: 0.82 }));
    this.surfaces = this.materials.map((material) => {
      const mesh = new THREE.Mesh(new THREE.BufferGeometry(), material);
      mesh.receiveShadow = true;
      this.group.add(mesh);
      return mesh;
    });
    const rails = all.flatMap(({ legs }) => RAILS.map((line) => ribbon(slices(legs), line, true)));
    this.rails = new THREE.Mesh(rails.length ? mergeGeometries(rails) : new THREE.BufferGeometry(), new THREE.MeshStandardMaterial({ color: 0x59615e, roughness: 0.55, metalness: 0.55 }));
    this.rails.castShadow = this.rails.receiveShadow = true;
    rails.forEach((r) => r.dispose());
    this.hoods = new Crowd(modelOf(models, "hood"), junctions(all).map(([x, z]) => ({ x, z })));
    this.group.add(this.rails, this.hoods.group);

    const ore = modelOf(models, "ore");
    this.items = new THREE.InstancedMesh(shapeOf(ore), ore.paint, MAX_ITEMS);
    this.items.instanceColor = new THREE.InstancedBufferAttribute(new Float32Array(MAX_ITEMS * 3), 3);
    this.items.castShadow = true;
    this.items.frustumCulled = false;
    this.group.add(this.items);
    this.refresh();
  }

  /** Call when what the belts carry has changed. */
  refresh(): void {
    this.surfaces.forEach((mesh, tier) => {
      const surfaces = this.all.filter((b) => (b.flow?.tier ?? 0) === tier).map((b) => b.surface);
      mesh.geometry.dispose();
      mesh.geometry = surfaces.length ? mergeGeometries(surfaces) : new THREE.BufferGeometry();
      mesh.visible = surfaces.length > 0;
    });
  }

  update(dt: number, near: THREE.Vector3, sight: THREE.Frustum, eye: THREE.Vector3): void {
    this.hoods.update(sight, eye);
    this.time += dt;
    let n = 0;
    this.materials.forEach((m, tier) => {
      const speed = SPEEDS[tier]!;
      if (m.map) m.map.offset.x = -((this.time * speed) % 1);
    });
    for (const belt of this.all) {
      const { flow } = belt;
      if (!flow || flow.filled === 0) continue;
      const colors = belt.tainted ? BROKEN : belt.colors;
      const travelled = this.time * flow.speed;
      const shift = Math.floor(travelled / flow.spacing);
      const first = travelled - shift * flow.spacing;
      for (const [i, { from, dir, start, length }] of belt.legs.entries()) {
        // Only the stretch of this leg that is close enough to see.
        const across = dir[0] ? from[1] - near.z : from[0] - near.x;
        if (Math.abs(across) > VIEW) continue;
        const middle = dir[0] ? (near.x - from[0]) * dir[0] : (near.z - from[1]) * dir[1];
        const [low, high] = [Math.max(0, middle - VIEW), Math.min(length, middle + VIEW)];
        for (let k = Math.max(0, Math.ceil((start + low - first) / flow.spacing)); n < MAX_ITEMS; k++) {
          const d = first + k * flow.spacing - start;
          if (d >= high) break;
          // The same item keeps its number while it moves, also where belts from one machine split.
          const id = k - shift;
          if (mod(id, flow.cycle) >= flow.filled) continue;
          const wobble = Math.sin(id * 12.9898) * 0.16;
          const at = along(belt.legs, i, d);
          this.matrix.makeRotationY(id * 1.7).setPosition(at.x - at.dir[1] * wobble, at.y + 0.19, at.z + at.dir[0] * wobble);
          this.items.setMatrixAt(n, this.matrix);
          this.items.setColorAt(n, colors[mod(id, colors.length)]!);
          n++;
        }
      }
    }
    this.items.count = n;
    this.items.instanceMatrix.needsUpdate = true;
    this.items.instanceColor!.needsUpdate = true;
  }

  /** How a belt carries whoever stands on it. */
  push(x: number, z: number): Point | null {
    const found = this.under(x, z, BELT / 2, (belt) => belt.flow !== null);
    if (!found) return null;
    const speed = found.belt.flow!.speed;
    return [found.leg.dir[0] * speed, found.leg.dir[1] * speed];
  }

  /** How high you stand when you stand here. */
  height(x: number, z: number): number {
    return this.under(x, z, BELT / 2 + RAIL)?.leg.y ?? 0;
  }

  under(x: number, z: number, reach: number, wanted: (belt: Belt) => boolean = () => true): { belt: Belt; leg: Leg } | null {
    for (const belt of this.all) {
      if (!wanted(belt)) continue;
      for (const leg of belt.legs) {
        const [dx, dz] = [x - leg.from[0], z - leg.from[1]];
        const along = dx * leg.dir[0] + dz * leg.dir[1];
        if (along > -0.01 && along < leg.length && Math.abs(dx * leg.dir[1] - dz * leg.dir[0]) < reach) return { belt, leg };
      }
    }
    return null;
  }

  dispose(): void {
    [...this.surfaces, this.rails].forEach((m) => m.geometry.dispose());
    this.all.forEach((b) => b.surface.dispose());
    this.hoods.dispose();
    this.materials.forEach((m) => (m.map?.dispose(), m.dispose()));
    this.rails.material.dispose();
    this.items.dispose();
  }
}

const SPEEDS = [0, 1.1, 1.7, 2.4, 3.2];
const mod = (a: number, b: number) => ((a % b) + b) % b;

function chevrons(color: number): THREE.CanvasTexture {
  const size = 256;
  const canvas = document.createElement("canvas");
  canvas.width = canvas.height = size;
  const g = canvas.getContext("2d")!;
  g.fillStyle = "#3a3f40";
  g.fillRect(0, 0, size, size);
  // Grooves across, an arrow, and the shade of the rails.
  for (let i = 0; i < 8; i++) {
    g.fillStyle = "rgba(0, 0, 0, 0.34)";
    g.fillRect(i * 32, 0, 5, size);
    g.fillStyle = "rgba(255, 255, 255, 0.07)";
    g.fillRect(i * 32 + 5, 0, 3, size);
  }
  g.strokeStyle = `#${color.toString(16).padStart(6, "0")}`;
  g.lineWidth = 30;
  g.lineJoin = "miter";
  g.beginPath();
  g.moveTo(88, 60);
  g.lineTo(160, 128);
  g.lineTo(88, 196);
  g.stroke();
  g.globalCompositeOperation = "multiply";
  for (let i = 0; i < 8; i++) {
    g.fillStyle = "rgba(0, 0, 0, 0.16)";
    g.fillRect(i * 32, 0, 5, size);
  }
  const shade = g.createLinearGradient(0, 0, 0, size);
  for (const [at, dark] of [[0, 0.62], [0.13, 0.12], [0.3, 0], [0.7, 0], [0.87, 0.12], [1, 0.62]] as const) shade.addColorStop(at, `rgba(0, 0, 0, ${dark})`);
  g.fillStyle = shade;
  g.fillRect(0, 0, size, size);
  const texture = new THREE.CanvasTexture(canvas);
  texture.wrapS = THREE.RepeatWrapping;
  texture.colorSpace = THREE.SRGBColorSpace;
  texture.anisotropy = 8;
  return texture;
}
