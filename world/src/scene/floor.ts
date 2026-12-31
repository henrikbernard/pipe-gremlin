// The factory floor: every machine, gate, lamp and ore patch in the project.
import * as THREE from "three";
import { mergeGeometries } from "three/addons/utils/BufferGeometryUtils.js";
import type { Kind, Project, ProjectNode, Report, States } from "../api";
import { flowOf } from "../flow";
import { healthOf, type Health } from "../health";
import { DOCK, MACHINE, type Layout, type Spot } from "../layout";
import { beltIn, checkIn, healthIn } from "../trial";
import { Smoke, Sprites } from "./air";
import { modelOf, shapeOf, type Model, type Models } from "./assets";
import { Belts, makeBelt } from "./belts";
import { Crowd, type Copy } from "./crowd";
import { COLORS, LAMPS, ORES } from "./palette";
import { seeded } from "./random";
import { Zones } from "./zones";

/** From the middle of a machine to the gate behind it. */
export const GATE_X = MACHINE / 2 + 1.1;
/** How far apart belts come in at a loading dock. The dock has one piece for each of them. */
const LANE = 1.1;
/** How strong the glow around a lamp is. */
const GLOW = 0.6;

interface Placed extends Copy {
  node: ProjectNode;
  spot: Spot;
  model: Model;
  health: Health;
  angle: number;
  light: THREE.Color;
}

export class Floor {
  readonly group = new THREE.Group();
  readonly placed = new Map<string, Placed>();
  readonly belts: Belts;
  /** The colours of the raw data that every table is made from. */
  readonly ores: Map<string, THREE.Color[]>;
  private readonly crowds: Crowd<Placed>[] = [];
  /** Everything around the machines: foundations, docks and gates. */
  private readonly rest: Crowd[] = [];
  private readonly lamps: THREE.InstancedMesh;
  private readonly checkLamps: THREE.InstancedMesh;
  private readonly checks: { node: string; check: string }[] = [];
  private readonly glows: Sprites;
  private readonly smoke = new Smoke(180);
  private readonly zones: Zones;
  private smokeClock = 0;
  private readonly random = seeded(11);
  private readonly m = new THREE.Matrix4();
  private readonly q = new THREE.Quaternion();
  private readonly s = new THREE.Vector3();
  private readonly v = new THREE.Vector3();
  private readonly c = new THREE.Color();
  private readonly owned: { dispose(): void }[] = [];

  constructor(project: Project, readonly layout: Layout, models: Models) {
    for (const node of project.nodes) {
      const spot = layout.spots.get(node.id)!;
      this.placed.set(node.id, { node, spot, model: modelOf(models, node.kind), health: "idle", x: spot.x, z: spot.z, angle: 0, light: new THREE.Color(1, 1, 1) });
    }
    const all = [...this.placed.values()];
    for (const kind of new Set<Kind>(project.nodes.map((n) => n.kind))) {
      const crowd = new Crowd(modelOf(models, kind), all.filter((p) => p.node.kind === kind));
      this.crowds.push(crowd);
      this.group.add(crowd.group);
    }
    this.stand(models, "foundation", all.map(({ x, z }) => ({ x, z })), false);

    // Machines with many inputs get a loading dock, so every belt has its own place.
    const docked = all.filter((p) => p.spot.dock > 0);
    this.stand(models, "dock", docked.flatMap(({ spot }) => {
      const lanes = Math.round((2 * spot.dock) / LANE);
      return Array.from({ length: lanes }, (_, i) => ({ x: spot.x - DOCK.x, z: spot.z + (i - (lanes - 1) / 2) * LANE }));
    }));
    this.stand(models, "dock-end", docked.flatMap(({ spot }) => [-1, 1].map((side) => ({ x: spot.x - DOCK.x, z: spot.z + side * spot.dock }))));

    const gated = all.filter((p) => p.node.checks.length > 0);
    this.stand(models, "gate", gated.map(({ x, z, light }) => ({ x: x + GATE_X, z, light })));
    for (const p of gated) for (const check of p.node.checks) this.checks.push({ node: p.node.id, check: check.id });

    this.lamps = this.bulbs(0.25, all.length);
    this.checkLamps = this.bulbs(0.14, this.checks.length);
    this.glows = new Sprites(all.length + this.checks.length, "glow");
    all.forEach((p, i) => {
      const { x, y, z } = p.model.places.get("lamp")!;
      this.lamps.setMatrixAt(i, this.m.makeTranslation(p.x + x, y, p.z + z));
      this.glows.put(i, p.x + x, y, p.z + z, 1);
    });
    let n = 0;
    for (const p of gated) {
      const step = Math.min(0.4, 2 / p.node.checks.length);
      p.node.checks.forEach((_, i) => {
        const z = p.z + (i - (p.node.checks.length - 1) / 2) * step;
        this.checkLamps.setMatrixAt(n, this.m.makeTranslation(p.x + GATE_X, 2.64, z));
        this.glows.put(all.length + n++, p.x + GATE_X, 2.64, z, 0.34);
      });
    }

    this.ores = this.oreColors(project);
    this.addOre(all, models);
    // What comes out of another system is on its way to a table, so it looks like that table.
    const ore = ({ from, to }: { from: string; to: string }) => this.ores.get(this.placed.get(from)!.node.kind === "origin" ? to : from)!;
    this.belts = new Belts(layout.belts.map((path) => makeBelt(path, ore(path))), models);
    this.zones = new Zones(layout.zones);
    this.group.add(this.zones.group, this.belts.group, this.glows.mesh, this.smoke.sprites.mesh);
  }

  private stand(models: Models, name: string, copies: Copy[], shadows = true): void {
    const crowd = new Crowd(modelOf(models, name), copies, shadows);
    this.rest.push(crowd);
    this.group.add(crowd.group);
  }

  private bulbs(radius: number, count: number): THREE.InstancedMesh {
    const [shape, paint] = [new THREE.SphereGeometry(radius, 14, 10), new THREE.MeshBasicMaterial({ toneMapped: false })];
    const mesh = new THREE.InstancedMesh(shape, paint, Math.max(1, count));
    mesh.count = count;
    mesh.frustumCulled = false;
    this.owned.push(shape, paint, mesh);
    this.group.add(mesh);
    return mesh;
  }

  /** Every raw table gets a colour. Whatever is made from it carries that colour along. */
  private oreColors(project: Project): Map<string, THREE.Color[]> {
    const colors = new Map<string, THREE.Color[]>();
    let next = 0;
    // Another system can fill many tables, and each of those is raw data of its own.
    for (const node of project.nodes) {
      const mixed = new Set(node.parents.flatMap((p) => colors.get(p) ?? []));
      if (mixed.size === 0 && node.kind !== "origin") mixed.add(new THREE.Color(ORES[next++ % ORES.length]!));
      colors.set(node.id, [...mixed]);
    }
    return colors;
  }

  private addOre(all: Placed[], models: Models): void {
    const roots = all.filter((p) => p.node.kind === "source" || p.node.kind === "seed");
    const each = 64;
    const ore = modelOf(models, "ore");
    const nuggets = new THREE.InstancedMesh(shapeOf(ore), ore.paint, Math.max(1, roots.length * each));
    nuggets.count = roots.length * each;
    nuggets.castShadow = nuggets.receiveShadow = true;
    this.owned.push(nuggets);
    this.group.add(nuggets);
    let n = 0;
    for (const p of roots) {
      const color = this.ores.get(p.node.id)![0]!;
      const mined = p.node.kind === "source";
      for (let i = 0; i < each; i++) {
        // An open patch around a drill, a neat heap next to a hopper.
        const angle = mined ? 0.75 + this.random() * (Math.PI * 2 - 1.5) : this.random() * Math.PI * 2;
        const distance = mined ? 2.2 + this.random() ** 0.8 * 2.6 : Math.sqrt(this.random()) * 1.05;
        const x = p.spot.x + (mined ? Math.cos(angle) * distance : -1.5 + Math.cos(angle) * distance);
        const z = p.spot.z + (mined ? Math.sin(angle) * distance : 2.95 + Math.sin(angle) * distance * 0.7);
        const size = mined ? 0.9 + this.random() * 1.5 : 0.8 + this.random() * 0.55;
        const y = mined ? 0.08 : 0.15 + (1.05 - distance) * 0.75 * this.random();
        this.q.setFromEuler(new THREE.Euler(this.random() * 6, this.random() * 6, 0));
        nuggets.setMatrixAt(n, this.m.compose(this.v.set(x, y, z), this.q, this.s.setScalar(size)));
        nuggets.setColorAt(n++, this.c.copy(color).multiplyScalar(0.75 + this.random() * 0.4));
      }
    }
  }

  /** Takes over errors and descriptions that changed without moving anything. */
  refresh(project: Project): void {
    for (const node of project.nodes) this.placed.get(node.id)!.node = node;
  }

  /** With a report, this shows what that attack did instead of how things really are, for as far as anyone could see. */
  setStates(states: States, report: Report | null, unseen: ReadonlySet<string>): void {
    const all = [...this.placed.values()];
    all.forEach((p, i) => {
      p.health = (report && healthIn(p.node, report, unseen)) ?? healthOf(p.node, states[p.node.id]);
      this.c.setHex(LAMPS[p.health]);
      this.lamps.setColorAt(i, this.c);
      this.glows.paint(i, this.c, p.health === "idle" ? 0 : GLOW);
    });
    this.checks.forEach(({ node, check }, i) => {
      const result = (report && checkIn(node, check, report)) ?? states[node]?.checks[check];
      const wrong = result?.stops ? LAMPS.bad : LAMPS.warning;
      const color = { waiting: LAMPS.idle, running: LAMPS.working, passed: LAMPS.good, failed: wrong, error: wrong }[result?.status ?? "waiting"];
      this.checkLamps.setColorAt(i, this.c.setHex(color));
      this.glows.paint(all.length + i, this.c, color === LAMPS.idle ? 0 : GLOW);
    });
    for (const mesh of [this.lamps, this.checkLamps]) if (mesh.instanceColor) mesh.instanceColor.needsUpdate = true;
    for (const belt of this.belts.all) {
      const trial = report && beltIn(belt.path.from, belt.path.to, report, unseen);
      belt.tainted = trial !== null;
      if (trial) {
        belt.flow = trial.flow;
        continue;
      }
      const state = states[belt.path.from];
      // Belts only move for data that really exists, and nothing passes a gate with a red light.
      const exists = state?.status === "built" || state?.status === "changed";
      const { node } = this.placed.get(belt.path.from)!;
      const stopped = healthOf(node, state) === "bad";
      // Nobody counts rows in another system, but what arrived is known. A step only has what's in its tables.
      const rows = node.kind === "origin" ? states[belt.path.to]?.rows : state?.rows;
      const counted = rows != null || (node.kind !== "origin" && node.kind !== "step");
      belt.flow = exists && !stopped && counted ? flowOf(rows ?? null) : null;
    }
    this.belts.refresh();
  }

  /** `ambient` is 0 for people who asked their system for less motion. */
  update(dt: number, time: number, near: THREE.Vector3, ambient: number, sight: THREE.Frustum, eye: THREE.Vector3): void {
    this.belts.update(dt * ambient, near, sight, eye);
    let i = 0;
    for (const p of this.placed.values()) {
      const pulse = p.health === "bad" ? 1 + Math.sin(time * 6) * 0.35 : p.health === "working" ? 1 + Math.sin(time * 10) * 0.2 : 1;
      this.glows.resize(i++, pulse);
      const speed = p.health === "working" ? 5 : ["good", "unchecked", "warning", "changed", "tainted"].includes(p.health) ? 0.5 : 0;
      p.angle += speed * dt * ambient;
      const dark = ["idle", "bad", "blocked"].includes(p.health);
      p.light.setScalar(dark ? 0.12 : p.health === "working" ? 1.15 + Math.sin(time * 9 + p.x) * 0.2 : 0.95);
    }
    for (const crowd of [...this.crowds, ...this.rest]) crowd.update(sight, eye);
    this.blow(dt * ambient, near);
  }

  private blow(dt: number, near: THREE.Vector3): void {
    this.smokeClock += dt;
    if (this.smokeClock > 0.16) {
      this.smokeClock = 0;
      for (const p of this.placed.values()) {
        const color = { bad: 0x3a3432, working: 0xf3efe2, tainted: LAMPS.tainted }[p.health as string];
        if (color === undefined || Math.abs(p.x - near.x) > 45 || this.random() < 0.35) continue;
        const { x, y, z } = p.model.places.get("smoke")!;
        const spread = () => (this.random() - 0.5) * 0.25;
        this.smoke.puff([p.x + x + spread(), y, p.z + z + spread()], [0.35 + spread(), 1.15 + spread(), -0.12], 0.85 + this.random() * 0.5, 2.6, color);
      }
    }
    this.smoke.update(dt);
  }

  /** The machine under the mouse, and how far away that is. */
  pick(ray: THREE.Raycaster): { id: string; distance: number } | null {
    const hits = this.crowds.flatMap((crowd) => crowd.pick(ray) ?? []);
    const first = hits.sort((a, b) => a.distance - b.distance)[0];
    return first ? { id: first.copy.node.id, distance: first.distance } : null;
  }

  dispose(): void {
    this.belts.dispose();
    [...this.crowds, ...this.rest, this.glows, this.smoke, this.zones, ...this.owned].forEach((thing) => thing.dispose());
    this.group.removeFromParent();
  }
}

/** Corner brackets around the machine you're at. */
export function brackets(): THREE.Mesh {
  const r = 3.15;
  const corners = [[-1, -1], [-1, 1], [1, -1], [1, 1]].flatMap(([x, z]) => [
    new THREE.BoxGeometry(1.1, 0.1, 0.2).translate(x! * (r - 0.45), 0.2, z! * r),
    new THREE.BoxGeometry(0.2, 0.1, 1.1).translate(x! * r, 0.2, z! * (r - 0.45)),
  ]);
  const mesh = new THREE.Mesh(mergeGeometries(corners), new THREE.MeshBasicMaterial({ color: COLORS.hiVis, toneMapped: false }));
  mesh.visible = false;
  return mesh;
}
