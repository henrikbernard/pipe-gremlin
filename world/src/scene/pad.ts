// The launch pad: where a release is put together, and where it leaves from.
import * as THREE from "three";
import { mergeGeometries } from "three/addons/utils/BufferGeometryUtils.js";
import type { Health } from "../health";
import type { Layout, Spot } from "../layout";
import { Smoke, Sprites } from "./air";
import { modelOf, shapeOf, type Models } from "./assets";
import { LAMPS } from "./palette";
import { seeded } from "./random";

// These have to agree with art/launch.py.
/** From the nozzle to the tip, and how high above the ground that begins. */
const HEIGHT = 7.7;
const STAND = 1.15;
const TOWER = -3.2;
const PALLET = { x: 4.2, z: -0.5 };
const TANKS = { x: 0.4, z: -5.2 };
const CRATE = 0.86;
/** More than this wouldn't fit on the pallet. */
const CRATES = 24;

export class LaunchPad {
  readonly group = new THREE.Group();
  /** The ground and everything that stays where it is. */
  private readonly ground: THREE.Object3D;
  private readonly arms: THREE.Object3D;
  private readonly rocket: THREE.Mesh;
  private readonly flame: THREE.Mesh;
  /** Goes up as the rocket grows. */
  private readonly printer: THREE.Object3D;
  private readonly lamp: THREE.Mesh<THREE.BufferGeometry, THREE.MeshBasicMaterial>;
  private readonly glows = new Sprites(2, "glow");
  private readonly crates: THREE.InstancedMesh;
  private readonly smoke = new Smoke(160);
  /** Hides whatever isn't built yet. */
  private readonly cut = new THREE.Plane(new THREE.Vector3(0, -1, 0), 0);
  private smokeClock = 0;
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

  constructor(models: Models) {
    const model = modelOf(models, "pad");
    const light = new THREE.MeshBasicMaterial({ vertexColors: true, toneMapped: false });
    const piece = (name: string) => {
      const part = model.parts.find((p) => p.name === name)!;
      const mesh = new THREE.Mesh(part.near, part.look === "glow" || name.endsWith("glow") ? light : model.paint);
      mesh.position.copy(part.at);
      mesh.castShadow = mesh.receiveShadow = mesh.material !== light;
      this.group.add(mesh);
      return mesh;
    };
    [this.ground, this.arms, this.printer] = [piece("body"), piece("arms"), piece("printer")];
    piece("glow");
    const nozzles = piece("printer glow");
    nozzles.position.set(0, 0, 0);
    this.printer.add(nozzles);

    const rocket = modelOf(models, "rocket");
    this.rocket = new THREE.Mesh(shapeOf(rocket), Object.assign(rocket.paint.clone(), { side: THREE.DoubleSide, clippingPlanes: [this.cut], clipShadows: true }));
    this.rocket.castShadow = this.rocket.receiveShadow = true;
    this.flame = new THREE.Mesh(flame(), new THREE.MeshBasicMaterial({ vertexColors: true, toneMapped: false }));
    this.rocket.add(this.flame);

    this.lamp = new THREE.Mesh(new THREE.SphereGeometry(0.3, 16, 12), new THREE.MeshBasicMaterial({ color: LAMPS.idle, toneMapped: false }));
    this.lamp.position.copy(model.places.get("lamp")!);
    const { x, y, z } = this.lamp.position;
    this.glows.put(0, x, y, z, 1.2);

    const crate = modelOf(models, "crate");
    this.crates = new THREE.InstancedMesh(shapeOf(crate), crate.paint, CRATES);
    this.crates.castShadow = this.crates.receiveShadow = true;
    this.crates.instanceColor = new THREE.InstancedBufferAttribute(new Float32Array(CRATES * 3).fill(1), 3);
    this.crates.frustumCulled = this.rocket.frustumCulled = false;
    this.group.add(this.rocket, this.lamp, this.glows.mesh, this.crates, this.smoke.sprites.mesh);
    this.draw(0, 0);
  }

  /** Nobody walks through these. */
  place({ pad }: Layout): Spot[] {
    this.group.position.set(pad.x, 0, pad.z);
    const solidAt = (x: number, z: number, width: number, depth: number): Spot => ({ id: "", x: pad.x + x, z: pad.z + z, layer: -1, dock: 0, size: [width, depth] });
    return [solidAt(0, 0, 1.6, 1.6), solidAt(TOWER, 0, 0.62, 0.62), solidAt(PALLET.x, PALLET.z, CRATE * 1.65, CRATE * 1.15), solidAt(TANKS.x, TANKS.z, 1.45, 0.72)];
  }

  /** `cargo` has the colour of every table that goes along. */
  set(built: number, health: Health, leaving: boolean, cargo: THREE.Color[]): void {
    [this.built, this.health, this.leaving] = [built, health, leaving];
    // A new one needs the place of the one that's still in the air.
    if (built > 0 && this.flight !== null) [this.flight, this.shown] = [null, 0];
    // What's already on board stays there until the rocket is gone.
    this.load = leaving || this.flight !== null ? 0 : Math.min(CRATES, cargo.length);
    cargo.slice(0, CRATES).forEach((color, i) => this.crates.setColorAt(i, this.c.copy(color).lerp(new THREE.Color(1, 1, 1), 0.08)));
    this.crates.instanceColor!.needsUpdate = true;
    this.lamp.material.color.setHex(LAMPS[health]);
    this.glows.paint(0, this.lamp.material.color, health === "idle" ? 0 : 0.8);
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
    this.glows.resize(0, 1.2 * pulse);
    // The fire lights up everything around it.
    this.glows.put(1, 0, this.rocket.position.y - 0.7, 0, flying ? 5 + Math.sin(time * 41) * 0.4 : 0);
    this.glows.paint(1, this.c.setHex(0xffa040), 0.9);
    for (let i = 0; i < CRATES; i++) {
      const size = THREE.MathUtils.clamp(this.loaded - i, 0, 1);
      const [column, row, level] = [i % 3, Math.floor(i / 3) % 2, Math.floor(i / 6)];
      const at = [PALLET.x + (column - 1) * CRATE * 1.06, 0.36 + (level + size / 2) * CRATE, PALLET.z + (row - 0.5) * CRATE * 1.06] as const;
      this.crates.setMatrixAt(i, this.m.makeScale(size, size, size).setPosition(...at));
    }
    this.crates.instanceMatrix.needsUpdate = true;
  }

  private blow(dt: number): void {
    this.smokeClock += dt;
    const flying = this.flight !== null && this.flight < 3.4;
    const pause = flying ? 0.012 : this.leaving ? 0.09 : Infinity;
    while (this.smokeClock > pause) {
      this.smokeClock -= pause;
      const angle = this.random() * Math.PI * 2;
      // First all over the ground, later as a trail.
      const trail = this.altitude > 6 && this.random() < 0.7;
      const pace = trail ? 0.6 : flying ? 5 + this.random() * 5 : 1.2;
      this.smoke.puff(
        [Math.cos(angle) * 0.7, trail ? this.rocket.position.y - 2 - this.random() * 4 : 0.6, Math.sin(angle) * 0.7],
        [Math.cos(angle) * pace, trail ? 0 : 0.5 + this.random() * 0.9, Math.sin(angle) * pace],
        trail ? 1.6 : flying ? 1.6 + this.random() * 1.8 : 0.8, 2.6, 0xf6f2e8, 0.8,
      );
    }
    if (pause === Infinity) this.smokeClock = 0;
    this.smoke.update(dt, 1.5);
  }

  /** How far away the launch pad is, if it's under the mouse. */
  pick(ray: THREE.Raycaster): number | null {
    const parts = [this.ground, this.arms, this.lamp, this.printer, this.rocket, this.crates].filter((part) => part.visible);
    // What isn't built yet isn't there to click on either.
    const there = ({ object, point }: THREE.Intersection) => object !== this.rocket || this.cut.distanceToPoint(point) >= 0;
    return ray.intersectObjects(parts, false).find(there)?.distance ?? null;
  }
}

/** Hot in the middle, and gone at the end. */
function flame(): THREE.BufferGeometry {
  const cone = (radius: number, length: number, hot: number, end: number) => {
    const made = new THREE.ConeGeometry(radius, length, 18, 6, true).rotateX(Math.PI).translate(0, -length / 2 + 0.1, 0);
    const [at, a, b] = [made.getAttribute("position"), new THREE.Color(hot), new THREE.Color(end)];
    const colors = Array.from({ length: at.count }, (_, i) => a.clone().lerp(b, Math.min(1, (0.1 - at.getY(i)) / length)).toArray()).flat();
    made.setAttribute("color", new THREE.Float32BufferAttribute(colors, 3));
    return made;
  };
  return mergeGeometries([cone(0.62, 3.2, 0xffb347, 0xff5a1f), cone(0.36, 2, 0xffffff, 0xffe08a)]);
}
