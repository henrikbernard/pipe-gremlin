// Belts and the data on them. Items keep the colours of the raw tables they came from.
import * as THREE from "three";
import type { Flow } from "../flow";
import { BELT, type BeltPath, type Point } from "../layout";
import { BELTS, COLORS, TAINTED } from "./palette";
import { mergeGeometries } from "three/addons/utils/BufferGeometryUtils.js";

const BROKEN = TAINTED.map((color) => new THREE.Color(color));
const TOP = 0.3;
const MAX_ITEMS = 7000;
/** Items further away than this are too small to see. */
const VIEW = 75;

interface Leg {
  from: Point;
  dir: Point;
  start: number;
  length: number;
  y: number;
  /** Where the surface ends. The belt after a corner covers the corner itself. */
  end: number;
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
    const last = i === path.points.length - 2;
    legs.push({ from, dir: [dx / length, dz / length], start, length, y, end: last ? length + BELT / 2 : length - BELT / 2 });
    start += length;
  });
  return { path, legs, length: start, colors, flow: null, tainted: false };
}

export class Belts {
  readonly group = new THREE.Group();
  private readonly surfaces: THREE.Mesh[] = [];
  private readonly rails: THREE.Mesh;
  private readonly items: THREE.InstancedMesh;
  private readonly materials: THREE.MeshStandardMaterial[];
  private readonly matrix = new THREE.Matrix4();
  private time = 0;

  constructor(readonly all: Belt[]) {
    this.materials = BELTS.map((color) => new THREE.MeshStandardMaterial({ map: chevrons(color), roughness: 0.85 }));
    this.surfaces = this.materials.map((material) => {
      const mesh = new THREE.Mesh(new THREE.BufferGeometry(), material);
      mesh.receiveShadow = true;
      this.group.add(mesh);
      return mesh;
    });
    const rail = new THREE.MeshStandardMaterial({ color: COLORS.steelDark, roughness: 0.6, metalness: 0.3 });
    this.rails = new THREE.Mesh(railGeometry(all), rail);
    this.rails.castShadow = this.rails.receiveShadow = true;
    this.group.add(this.rails);

    const nugget = new THREE.DodecahedronGeometry(0.23, 0);
    this.items = new THREE.InstancedMesh(nugget, new THREE.MeshStandardMaterial({ roughness: 0.45, metalness: 0.05, flatShading: true }), MAX_ITEMS);
    this.items.instanceColor = new THREE.InstancedBufferAttribute(new Float32Array(MAX_ITEMS * 3), 3);
    this.items.castShadow = true;
    this.items.frustumCulled = false;
    this.group.add(this.items);
    this.refresh();
  }

  /** Call when what the belts carry has changed. */
  refresh(): void {
    this.surfaces.forEach((mesh, tier) => {
      const legs = this.all.filter((b) => (b.flow?.tier ?? 0) === tier).flatMap((b) => b.legs);
      mesh.geometry.dispose();
      mesh.geometry = legs.length ? mergeGeometries(legs.map(strip)) : new THREE.BufferGeometry();
      mesh.visible = legs.length > 0;
    });
  }

  update(dt: number, near: THREE.Vector3): void {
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
      for (const { from, dir, start, length, y } of belt.legs) {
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
          this.matrix.makeRotationY(id * 1.7).setPosition(from[0] + dir[0] * d + dir[1] * wobble, y + 0.21, from[1] + dir[1] * d + dir[0] * wobble);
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
    [...this.surfaces, this.rails, this.items].forEach((m) => m.geometry.dispose());
    this.materials.forEach((m) => (m.map?.dispose(), m.dispose()));
    (this.rails.material as THREE.Material).dispose();
    this.items.dispose();
  }
}

const SPEEDS = [0, 1.1, 1.7, 2.4, 3.2];
const mod = (a: number, b: number) => ((a % b) + b) % b;

function strip({ from, dir, start, end, y }: Leg): THREE.BufferGeometry {
  const h = BELT / 2;
  const [ax, az] = [from[0] - dir[0] * h, from[1] - dir[1] * h];
  const [bx, bz] = [from[0] + dir[0] * end, from[1] + dir[1] * end];
  const [sx, sz] = [-dir[1] * h, dir[0] * h];
  const geometry = new THREE.BufferGeometry();
  geometry.setAttribute("position", new THREE.Float32BufferAttribute([ax - sx, y, az - sz, ax + sx, y, az + sz, bx - sx, y, bz - sz, bx + sx, y, bz + sz], 3));
  geometry.setAttribute("normal", new THREE.Float32BufferAttribute([0, 1, 0, 0, 1, 0, 0, 1, 0, 0, 1, 0], 3));
  const [u0, u1] = [start - h, start + end];
  geometry.setAttribute("uv", new THREE.Float32BufferAttribute([u0, 0, u0, 1, u1, 0, u1, 1], 2));
  geometry.setIndex([0, 1, 2, 2, 1, 3]);
  return geometry;
}

function railGeometry(belts: Belt[]): THREE.BufferGeometry {
  const drawn = new Set<string>();
  const pieces: THREE.BufferGeometry[] = [];
  for (const { from, dir, end, y } of belts.flatMap((b) => b.legs)) {
    const key = [...from, ...dir, end].map((v) => v.toFixed(2)).join();
    if (drawn.has(key)) continue;
    drawn.add(key);
    // One slim bed that is slightly wider than the belt reads as two rails from above.
    const before = BELT * 0.6;
    const bed = new THREE.BoxGeometry(end + before, y - 0.04, BELT * 1.2);
    bed.rotateY(-Math.atan2(dir[1], dir[0]));
    const middle = (end - before) / 2;
    bed.translate(from[0] + dir[0] * middle, (y - 0.04) / 2, from[1] + dir[1] * middle);
    pieces.push(bed);
  }
  return pieces.length ? mergeGeometries(pieces) : new THREE.BufferGeometry();
}

function chevrons(color: number): THREE.CanvasTexture {
  const canvas = document.createElement("canvas");
  canvas.width = canvas.height = 128;
  const g = canvas.getContext("2d")!;
  g.fillStyle = "#33383a";
  g.fillRect(0, 0, 128, 128);
  g.strokeStyle = `#${color.toString(16).padStart(6, "0")}`;
  g.lineWidth = 15;
  g.lineJoin = "miter";
  g.beginPath();
  g.moveTo(44, 30);
  g.lineTo(80, 64);
  g.lineTo(44, 98);
  g.stroke();
  const texture = new THREE.CanvasTexture(canvas);
  texture.wrapS = THREE.RepeatWrapping;
  texture.colorSpace = THREE.SRGBColorSpace;
  texture.anisotropy = 8;
  return texture;
}
