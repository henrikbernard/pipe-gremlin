// The launch pad: where a release is put together, and where it leaves from.
import * as THREE from "three";
import type { Health } from "../health";
import { MACHINE, PAD, type Layout, type Spot } from "../layout";
import { COLORS as C, LAMPS } from "./palette";
import { ball, box, paint, part, ring, seeded, solid, tube } from "./shapes";

/** From the nozzle to the tip, and how high above the ground that begins. */
const HEIGHT = 7.7;
const STAND = 1.15;
const TOWER = -3.2;
const PALLET = { x: 4.2, z: -0.5 };
const CRATE = 0.86;
/** More than this wouldn't fit on the pallet. */
const CRATES = 24;
const PUFFS = 120;
const HALF = Math.PI / 2;

interface Puff {
  life: number;
  size: number;
  at: THREE.Vector3;
  speed: THREE.Vector3;
}

export class LaunchPad {
  readonly group = new THREE.Group();
  private readonly ground: THREE.Mesh;
  private readonly tower: THREE.Mesh;
  private readonly arms: THREE.Mesh;
  private readonly rocket: THREE.Mesh;
  private readonly flame: THREE.Mesh;
  /** Goes up as the rocket grows, like the head of a printer. */
  private readonly printer: THREE.Mesh;
  private readonly lamp: THREE.Mesh<THREE.BufferGeometry, THREE.MeshBasicMaterial>;
  private readonly halo: THREE.Mesh<THREE.BufferGeometry, THREE.MeshBasicMaterial>;
  private readonly crates: THREE.InstancedMesh;
  private readonly smoke: THREE.InstancedMesh;
  /** Hides whatever isn't built yet. */
  private readonly cut = new THREE.Plane(new THREE.Vector3(0, -1, 0), 0);
  private readonly puffs: Puff[] = Array.from({ length: PUFFS }, () => ({ life: 1, size: 0, at: new THREE.Vector3(), speed: new THREE.Vector3() }));
  private nextPuff = 0;
  private puffClock = 0;
  private readonly random = seeded(23);
  private readonly m = new THREE.Matrix4();
  private readonly c = new THREE.Color();
  private built = 0;
  private shown = 0;
  private health: Health = "idle";
  private leaving = false;
  private load = 0;
  private loaded = 0;
  /** Seconds since it took off. */
  private flight: number | null = null;

  constructor() {
    const mesh = (geometry: THREE.BufferGeometry, material: THREE.Material = paint()) => {
      const made = new THREE.Mesh(geometry, material);
      made.castShadow = made.receiveShadow = true;
      this.group.add(made);
      return made;
    };
    this.ground = mesh(ground(), paint({ roughness: 0.95 }));
    this.ground.castShadow = false;
    this.tower = mesh(tower());
    this.arms = mesh(arms());
    this.arms.position.set(TOWER, 0, 0);
    this.rocket = mesh(rocket(), paint({ roughness: 0.45, side: THREE.DoubleSide, clippingPlanes: [this.cut], clipShadows: true }));
    this.printer = mesh(printer(), paint({ metalness: 0.35, roughness: 0.45 }));
    const glow = (color: number, opacity = 1) => new THREE.MeshBasicMaterial({ color, toneMapped: false, transparent: opacity < 1, opacity, depthWrite: opacity === 1 });
    this.flame = new THREE.Mesh(solid(part(new THREE.ConeGeometry(0.62, 3, 16, 1, true).rotateX(Math.PI), 0xff9a3d, { at: [0, -1.4, 0] }), part(new THREE.ConeGeometry(0.36, 1.9, 12, 1, true).rotateX(Math.PI), 0xfff3c4, { at: [0, -0.9, 0] })), new THREE.MeshBasicMaterial({ vertexColors: true, toneMapped: false }));
    this.rocket.add(this.flame);
    this.lamp = new THREE.Mesh(ball(0.3), glow(LAMPS.idle));
    this.halo = new THREE.Mesh(ball(0.6), glow(LAMPS.idle, 0.28));
    for (const light of [this.lamp, this.halo]) {
      light.position.set(TOWER, 9.95, 0);
      this.group.add(light);
    }
    this.crates = new THREE.InstancedMesh(crate(), paint({ roughness: 0.8 }), CRATES);
    this.crates.castShadow = this.crates.receiveShadow = true;
    this.crates.instanceColor = new THREE.InstancedBufferAttribute(new Float32Array(CRATES * 3).fill(1), 3);
    this.smoke = new THREE.InstancedMesh(new THREE.IcosahedronGeometry(0.6, 1), new THREE.MeshStandardMaterial({ color: 0xf6f2e8, transparent: true, opacity: 0.62, roughness: 1, depthWrite: false }), PUFFS);
    this.smoke.frustumCulled = this.crates.frustumCulled = this.rocket.frustumCulled = false;
    this.group.add(this.crates, this.smoke);
    this.draw(0, 0);
  }

  /** Nobody walks through these. */
  place({ pad }: Layout): Spot[] {
    this.group.position.set(pad.x, 0, pad.z);
    const solidAt = (x: number, z: number, width: number, depth: number): Spot => ({ id: "", x: pad.x + x, z: pad.z + z, layer: -1, dock: 0, size: [width, depth] });
    return [solidAt(0, 0, 1.6, 1.6), solidAt(TOWER, 0, 0.62, 0.62), solidAt(PALLET.x, PALLET.z, CRATE * 1.65, CRATE * 1.15)];
  }

  /** `cargo` has the colour of every table that goes along. */
  set(built: number, health: Health, leaving: boolean, cargo: THREE.Color[]): void {
    [this.built, this.health, this.leaving] = [built, health, leaving];
    // A new one needs the place of the one that's still in the air.
    if (built > 0 && this.flight !== null) [this.flight, this.shown] = [null, 0];
    // What's already on board stays there until the rocket is gone.
    this.load = leaving || this.flight !== null ? 0 : Math.min(CRATES, cargo.length);
    cargo.slice(0, CRATES).forEach((color, i) => this.crates.setColorAt(i, this.c.copy(color).lerp(new THREE.Color(1, 1, 1), 0.12)));
    this.crates.instanceColor!.needsUpdate = true;
    this.lamp.material.color.setHex(LAMPS[health]);
    this.halo.material.color.setHex(LAMPS[health]);
  }

  /** Everything is in production, so off it goes. */
  launch(): void {
    this.flight = 0;
    this.shown = 1;
    this.load = 0;
  }

  /** How high the rocket is above its stand. */
  get altitude(): number {
    return this.flight === null ? 0 : this.rocket.position.y - STAND;
  }

  /** `ambient` is 0 for people who asked their system for less motion. */
  update(dt: number, time: number, ambient: number): void {
    if (this.flight !== null) {
      this.flight += dt;
      if (this.flight > 6 || !ambient) {
        this.flight = null;
        this.shown = 0;
      }
    }
    if (this.flight === null) {
      // Quick at first, and never so slow that it doesn't get there.
      const left = this.built - this.shown;
      const pace = Math.max(Math.abs(left) * (1 - Math.exp(-dt * 2.6)), dt * 0.09);
      this.shown = ambient && Math.abs(left) > pace ? this.shown + Math.sign(left) * pace : this.built;
    }
    this.loaded += Math.sign(this.load - this.loaded) * Math.min(Math.abs(this.load - this.loaded), ambient ? dt * 14 : CRATES);
    this.draw(time, dt * ambient);
    this.blow(dt * ambient);
  }

  private draw(time: number, dt: number): void {
    const flying = this.flight !== null;
    const up = Math.max(0, (this.flight ?? 0) - 0.55);
    const shaking = flying || this.leaving;
    this.rocket.visible = flying || this.shown > 0.005;
    this.rocket.position.set(shaking ? Math.sin(time * 61) * 0.025 : 0, STAND + 5.5 * up * up, shaking ? Math.cos(time * 53) * 0.025 : 0);
    this.cut.constant = flying || this.shown === 1 ? 1e6 : STAND + this.shown * HEIGHT;
    this.flame.visible = flying;
    this.flame.scale.set(1, 1 + Math.sin(time * 47) * 0.12 + Math.sin(time * 31) * 0.1, 1);
    this.printer.visible = !flying && this.shown > 0.005 && this.shown < 0.995;
    this.printer.position.y = STAND + this.shown * HEIGHT;
    if (this.health === "working") this.printer.rotation.y += dt * 2.2;
    // They hold a rocket that's finished, and let go of one that leaves.
    const held = !flying && !this.leaving && this.shown > 0.995;
    this.arms.rotation.y += ((held ? 0 : 1.9) - this.arms.rotation.y) * (dt ? 1 - Math.exp(-dt * 4) : 1);
    const pulse = this.health === "bad" ? 1 + Math.sin(time * 6) * 0.35 : this.health === "working" ? 1 + Math.sin(time * 10) * 0.2 : 1;
    this.halo.scale.setScalar(pulse);
    for (let i = 0; i < CRATES; i++) {
      const size = THREE.MathUtils.clamp(this.loaded - i, 0, 1);
      const [column, row, level] = [i % 3, Math.floor(i / 3) % 2, Math.floor(i / 6)];
      const at = [PALLET.x + (column - 1) * CRATE * 1.06, 0.36 + (level + size / 2) * CRATE, PALLET.z + (row - 0.5) * CRATE * 1.06] as const;
      this.crates.setMatrixAt(i, this.m.makeScale(size, size, size).setPosition(...at));
    }
    this.crates.instanceMatrix.needsUpdate = true;
  }

  private blow(dt: number): void {
    this.puffClock += dt;
    const flying = this.flight !== null && this.flight < 3.4;
    const pause = flying ? 0.012 : this.leaving ? 0.09 : Infinity;
    while (this.puffClock > pause) {
      this.puffClock -= pause;
      const angle = this.random() * Math.PI * 2;
      // First all over the ground, later as a trail.
      const trail = this.altitude > 6 && this.random() < 0.7;
      const pace = trail ? 0.6 : flying ? 5 + this.random() * 5 : 1.2;
      const puff = this.puffs[this.nextPuff++ % PUFFS]!;
      puff.life = 0;
      puff.size = trail ? 1.5 : flying ? 1.4 + this.random() * 1.6 : 0.6;
      puff.at.set(Math.cos(angle) * 0.7, trail ? this.rocket.position.y - 2 - this.random() * 4 : 0.6, Math.sin(angle) * 0.7);
      puff.speed.set(Math.cos(angle) * pace, trail ? 0 : 0.5 + this.random() * 0.9, Math.sin(angle) * pace);
    }
    if (pause === Infinity) this.puffClock = 0;
    this.puffs.forEach((puff, i) => {
      puff.life = Math.min(1, puff.life + dt / 2.6);
      puff.at.addScaledVector(puff.speed, dt);
      puff.speed.multiplyScalar(Math.exp(-dt * 1.5));
      const size = puff.life >= 1 ? 0 : Math.sin(Math.sqrt(puff.life) * Math.PI) * puff.size;
      this.smoke.setMatrixAt(i, this.m.makeScale(size, size, size).setPosition(puff.at));
    });
    this.smoke.instanceMatrix.needsUpdate = true;
  }

  /** How far away the launch pad is, if it's under the mouse. */
  pick(ray: THREE.Raycaster): number | null {
    const parts = [this.ground, this.tower, this.arms, this.lamp, this.printer, this.rocket, this.crates].filter((part) => part.visible);
    // What isn't built yet isn't there to click on either.
    const there = ({ object, point }: THREE.Intersection) => object !== this.rocket || this.cut.distanceToPoint(point) >= 0;
    return ray.intersectObjects(parts, false).find(there)?.distance ?? null;
  }
}

function ground(): THREE.BufferGeometry {
  const stripes = 28;
  const from = -(PAD + 10 - MACHINE / 2 - 2);
  const slabs = 3;
  const length = (-PAD - from) / slabs;
  return solid(
    part(tube(PAD, PAD + 0.1, 0.12, 56), C.concreteEdge, { at: [0, 0.05, 0] }),
    part(tube(PAD - 0.35, PAD - 0.35, 0.12, 56), C.concrete, { at: [0, 0.08, 0] }),
    ...Array.from({ length: stripes }, (_, i) => {
      const angle = (i / stripes) * Math.PI * 2;
      return part(box(1.02, 0.03, 0.5, 0.01), i % 2 ? C.hiVis : C.cream, { at: [Math.cos(angle) * (PAD - 0.95), 0.145, Math.sin(angle) * (PAD - 0.95)], turn: [0, HALF - angle, 0] });
    }),
    part(tube(2.7, 2.7, 0.03, 40), C.steelDark, { at: [0, 0.145, 0] }),
    // The road from the factory.
    ...Array.from({ length: slabs }, (_, i) => part(box(length - 0.14, 0.12, 3, 0.04), i % 2 ? C.concrete : C.concreteEdge, { at: [from + length * (i + 0.5), 0.05, 0] })),
    // The stand, open in the middle for the fire.
    part(ring(1.12, 0.17), C.steel, { at: [0, STAND - 0.1, 0], turn: [HALF, 0, 0] }),
    ...[0.79, 2.36, 3.93, 5.5].map((angle) => part(box(0.26, STAND, 0.26, 0.05), C.steelDark, { at: [Math.cos(angle) * 1.2, STAND / 2, Math.sin(angle) * 1.2], turn: [0, -angle, 0] })),
    part(new THREE.ConeGeometry(0.85, 0.6, 20), C.rubber, { at: [0, 0.4, 0] }),
    // Where the cargo waits.
    ...[-1, 0, 1].map((i) => part(box(CRATE * 3.3, 0.1, 0.42, 0.03), C.brass, { at: [PALLET.x, 0.29, PALLET.z + i * CRATE * 0.8] })),
    ...[-1, 1].map((i) => part(box(0.2, 0.14, CRATE * 2.1, 0.03), C.rust, { at: [PALLET.x + i * CRATE * 1.3, 0.19, PALLET.z] })),
  );
}

function tower(): THREE.BufferGeometry {
  const [half, top] = [0.42, 9.2];
  const floors = 6;
  const posts = [[-half, -half], [-half, half], [half, -half], [half, half]] as const;
  return solid(
    part(box(1.35, 0.4, 1.35, 0.08), C.steelDark, { at: [TOWER, 0.25, 0] }),
    ...posts.map(([x, z]) => part(box(0.15, top, 0.15, 0.03), C.rust, { at: [TOWER + x, top / 2, z] })),
    ...Array.from({ length: floors }, (_, i) => {
      const y = 0.9 + (i * (top - 1.1)) / (floors - 1);
      const step = (top - 1.1) / (floors - 1);
      const lean = Math.atan2(half * 2, step);
      const long = Math.hypot(half * 2, step);
      return [
        ...[-half, half].flatMap((o) => [
          part(box(half * 2, 0.1, 0.1, 0.02), C.rust, { at: [TOWER, y, o] }),
          part(box(0.1, 0.1, half * 2, 0.02), C.rust, { at: [TOWER + o, y, 0] }),
        ]),
        ...(i < floors - 1 ? [
          part(box(0.08, long, 0.08, 0.02), C.steel, { at: [TOWER, y + step / 2, half], turn: [0, 0, i % 2 ? lean : -lean] }),
          part(box(0.08, long, 0.08, 0.02), C.steel, { at: [TOWER + half, y + step / 2, 0], turn: [i % 2 ? lean : -lean, 0, 0] }),
        ] : []),
      ];
    }).flat(),
    part(box(1.25, 0.16, 1.25, 0.04), C.steelDark, { at: [TOWER, top, 0] }),
    part(tube(0.07, 0.07, 0.6, 8), C.steelDark, { at: [TOWER, top + 0.35, 0] }),
  );
}

/** Seen from the middle of the tower, where they turn. */
function arms(): THREE.BufferGeometry {
  return solid(...[STAND + 2.9, STAND + 5].flatMap((y, i) => {
    const reach = i ? 1.75 : 1.55;
    return [
      part(box(reach, 0.22, 0.4, 0.05), C.cream, { at: [reach / 2 + 0.1, y, 0] }),
      part(box(0.2, 0.44, 0.86, 0.06), C.steelDark, { at: [reach + 0.12, y, 0] }),
    ];
  }));
}

/** Points are a distance from the middle and a height, from the bottom up. */
const turned = (...points: [number, number][]) => new THREE.LatheGeometry(points.map(([x, y]) => new THREE.Vector2(x, y)), 32);

function rocket(): THREE.BufferGeometry {
  const outline = new THREE.Shape([[0.95, 0.75], [2.25, -0.35], [2.4, 0.75], [1.35, 2.7]].map(([x, y]) => new THREE.Vector2(x, y)));
  const fin = () => new THREE.ExtrudeGeometry(outline, { depth: 0.18, bevelEnabled: true, bevelSize: 0.05, bevelThickness: 0.05, bevelSegments: 1 }).translate(0, 0, -0.09);
  return solid(
    part(tube(0.55, 0.92, 0.75, 24), C.steelDark, { at: [0, 0.37, 0] }),
    part(turned([0.7, 0.62], [1.22, 1], [1.42, 1.6]), C.bottle),
    part(turned([1.42, 1.6], [1.53, 2.4], [1.55, 3.2], [1.49, 4.2], [1.34, 5.1]), C.cream),
    part(turned([1.34, 5.1], [1.13, 5.85], [0.8, 6.6], [0.42, 7.2], [0, 7.6]), C.hiVis),
    part(tube(1.57, 1.55, 0.26, 32), C.hiVis, { at: [0, 2.3, 0] }),
    part(ring(0.5, 0.11), C.brass, { at: [0, 3.85, 1.47] }),
    part(ball(0.46), 0x9fd8e0, { at: [0, 3.85, 1.34], scale: [1, 1, 0.5] }),
    part(ball(0.11), C.brass, { at: [0, 7.6, 0] }),
    ...[HALF, HALF + 2.094, HALF + 4.189].map((angle) => part(fin(), C.hiVis, { turn: [0, angle, 0] })),
  );
}

function printer(): THREE.BufferGeometry {
  return solid(
    part(ring(2.42, 0.13), C.mustard, { turn: [HALF, 0, 0] }),
    ...[0, 1, 2, 3].map((i) => part(box(0.5, 0.42, 0.5, 0.06), C.steelDark, { at: [Math.cos(i * HALF) * 2.42, 0, Math.sin(i * HALF) * 2.42], turn: [0, -i * HALF, 0] })),
    ...[0, 1, 2, 3].map((i) => part(new THREE.ConeGeometry(0.13, 0.7, 8), C.steel, { at: [Math.cos(i * HALF) * 1.95, 0, Math.sin(i * HALF) * 1.95], turn: [0, -i * HALF, HALF] })),
  );
}

/** White, because every crate gets the colour of the data in it. */
function crate(): THREE.BufferGeometry {
  const s = CRATE;
  return solid(
    part(box(s, s, s, 0.05), 0xffffff),
    ...[-1, 1].flatMap((y) => [-1, 1].map((z) => part(box(s * 1.03, s * 0.14, s * 0.05, 0.01), 0x8d8d86, { at: [0, y * s * 0.4, z * s * 0.5] }))),
    ...[-1, 1].flatMap((y) => [-1, 1].map((x) => part(box(s * 0.05, s * 0.14, s * 1.03, 0.01), 0x8d8d86, { at: [x * s * 0.5, y * s * 0.4, 0] }))),
  );
}