// The factory floor: every machine, gate, lamp and ore patch in the project.
import * as THREE from "three";
import type { Kind, Project, ProjectNode, Report, States } from "../api";
import { flowOf } from "../flow";
import { healthOf, type Health } from "../health";
import { DOCK, MACHINE, type Layout, type Spot } from "../layout";
import { beltIn, checkIn, healthIn } from "../trial";
import { Belts, makeBelt } from "./belts";
import { gate, MODELS, type Model } from "./models";
import { COLORS, LAMPS, ORES } from "./palette";
import { ball, box, paint, part, seeded, solid } from "./shapes";

const GATE_X = MACHINE / 2 + 1.1;
const PUFFS = 140;

interface Placed {
  node: ProjectNode;
  spot: Spot;
  model: Model;
  /** Which copy of its kind this is. */
  index: number;
  health: Health;
  angle: number;
}

interface Line {
  model: Model;
  body: THREE.InstancedMesh;
  rotor: THREE.InstancedMesh;
  placed: Placed[];
}

export class Floor {
  readonly group = new THREE.Group();
  readonly placed = new Map<string, Placed>();
  readonly belts: Belts;
  /** The colours of the raw data that every table is made from. */
  readonly ores: Map<string, THREE.Color[]>;
  private readonly lines = new Map<Kind, Line>();
  private readonly lamps: THREE.InstancedMesh;
  private readonly halos: THREE.InstancedMesh;
  private readonly checkLamps: THREE.InstancedMesh;
  private readonly checks: { node: string; check: string }[] = [];
  private readonly puffs: THREE.InstancedMesh;
  private readonly puffLife = new Float32Array(PUFFS).fill(1);
  private readonly puffAt = Array.from({ length: PUFFS }, () => new THREE.Vector3());
  private nextPuff = 0;
  private puffClock = 0;
  private readonly random = seeded(11);
  private readonly m = new THREE.Matrix4();
  private readonly q = new THREE.Quaternion();
  private readonly s = new THREE.Vector3();
  private readonly v = new THREE.Vector3();
  private readonly c = new THREE.Color();

  constructor(project: Project, readonly layout: Layout) {
    for (const node of project.nodes) {
      const line = this.lines.get(node.kind) ?? this.addLine(node.kind, project.nodes.filter((n) => n.kind === node.kind).length);
      const placed: Placed = { node, spot: layout.spots.get(node.id)!, model: line.model, index: line.placed.length, health: "idle", angle: 0 };
      line.placed.push(placed);
      this.placed.set(node.id, placed);
      const at = this.m.makeTranslation(placed.spot.x, 0, placed.spot.z);
      line.body.setMatrixAt(placed.index, at);
      const [x, y, z] = line.model.rotorAt;
      line.rotor.setMatrixAt(placed.index, at.setPosition(placed.spot.x + x, y, placed.spot.z + z));
    }
    // Now, because the first click would otherwise measure machines that aren't there yet.
    for (const { body, rotor } of this.lines.values()) for (const mesh of [body, rotor]) mesh.computeBoundingSphere();

    const all = [...this.placed.values()];
    const pads = this.instanced(solid(part(box(6.1, 0.12, 6.1, 0.05), COLORS.concreteEdge, { at: [0, 0.04, 0] }), part(box(5.6, 0.12, 5.6, 0.05), COLORS.concrete, { at: [0, 0.08, 0] })), paint({ roughness: 0.95 }), all.length);
    pads.castShadow = false;
    all.forEach((p, i) => pads.setMatrixAt(i, this.m.makeTranslation(p.spot.x, 0, p.spot.z)));

    // Machines with many inputs get a loading dock, so every belt has its own place.
    const docked = all.filter((p) => p.spot.dock > 0);
    const docks = this.instanced(solid(part(box(DOCK.width, 0.95, 1, 0.04), COLORS.steel)), paint(), docked.length);
    docked.forEach((p, i) => docks.setMatrixAt(i, this.m.makeScale(1, 1, p.spot.dock * 2).setPosition(p.spot.x - DOCK.x, 0.475, p.spot.z)));

    const glow = (opacity: number) => new THREE.MeshBasicMaterial({ toneMapped: false, transparent: opacity < 1, opacity, depthWrite: opacity === 1 });
    this.lamps = this.instanced(ball(0.26), glow(1), all.length);
    this.halos = this.instanced(ball(0.52), glow(0.28), all.length);
    all.forEach((p, i) => {
      const [x, y, z] = p.model.lamp;
      this.m.makeTranslation(p.spot.x + x, y, p.spot.z + z);
      this.lamps.setMatrixAt(i, this.m);
      this.halos.setMatrixAt(i, this.m);
    });
    this.lamps.castShadow = this.halos.castShadow = false;

    const gated = all.filter((p) => p.node.checks.length > 0);
    const gates = this.instanced(gate(), paint(), gated.length);
    gated.forEach((p, i) => gates.setMatrixAt(i, this.m.makeTranslation(p.spot.x + GATE_X, 0, p.spot.z)));
    for (const p of gated) for (const check of p.node.checks) this.checks.push({ node: p.node.id, check: check.id });
    this.checkLamps = this.instanced(ball(0.15, 10), glow(1), this.checks.length);
    let n = 0;
    for (const p of gated) {
      const step = Math.min(0.4, 2 / p.node.checks.length);
      p.node.checks.forEach((_, i) => {
        const z = p.spot.z + (i - (p.node.checks.length - 1) / 2) * step;
        this.m.makeTranslation(p.spot.x + GATE_X, 2.68, z);
        this.checkLamps.setMatrixAt(n++, this.m);
      });
    }

    this.ores = this.oreColors(project);
    this.addOre(all, this.ores);
    this.belts = new Belts(layout.belts.map((path) => makeBelt(path, this.ores.get(path.from)!)));
    this.group.add(this.belts.group);

    const puff = new THREE.MeshStandardMaterial({ transparent: true, opacity: 0.5, roughness: 1, depthWrite: false });
    this.puffs = this.instanced(new THREE.IcosahedronGeometry(0.5, 1), puff, PUFFS);
    this.puffs.castShadow = false;
    this.puffs.frustumCulled = false;
    for (let i = 0; i < PUFFS; i++) this.puffs.setMatrixAt(i, this.m.makeScale(0, 0, 0));
  }

  private instanced(geometry: THREE.BufferGeometry, material: THREE.Material, count: number): THREE.InstancedMesh {
    const mesh = new THREE.InstancedMesh(geometry, material, Math.max(1, count));
    mesh.count = count;
    mesh.castShadow = mesh.receiveShadow = true;
    if (material instanceof THREE.MeshBasicMaterial || count === PUFFS) {
      mesh.instanceColor = new THREE.InstancedBufferAttribute(new Float32Array(Math.max(1, count) * 3).fill(1), 3);
    }
    this.group.add(mesh);
    return mesh;
  }

  private addLine(kind: Kind, count: number): Line {
    const model = MODELS[kind]();
    const look = model.ghost ? { transparent: true, opacity: 0.55 } : {};
    const line: Line = { model, body: this.instanced(model.body, paint(look), count), rotor: this.instanced(model.rotor, paint({ metalness: 0.35, roughness: 0.45, ...look }), count), placed: [] };
    line.rotor.frustumCulled = false;
    this.lines.set(kind, line);
    return line;
  }

  /** Every raw table gets a colour. Whatever is made from it carries that colour along. */
  private oreColors(project: Project): Map<string, THREE.Color[]> {
    const colors = new Map<string, THREE.Color[]>();
    let next = 0;
    for (const node of project.nodes) {
      const mixed = new Set(node.parents.flatMap((p) => colors.get(p) ?? []));
      if (mixed.size === 0) mixed.add(new THREE.Color(ORES[next++ % ORES.length]!));
      colors.set(node.id, [...mixed]);
    }
    return colors;
  }

  private addOre(all: Placed[], colors: Map<string, THREE.Color[]>): void {
    const roots = all.filter((p) => p.node.kind === "source" || p.node.kind === "seed");
    const each = 64;
    const nuggets = this.instanced(new THREE.DodecahedronGeometry(0.4, 0), new THREE.MeshStandardMaterial({ roughness: 0.55, flatShading: true }), roots.length * each);
    let n = 0;
    for (const p of roots) {
      const color = colors.get(p.node.id)![0]!;
      const mined = p.node.kind === "source";
      for (let i = 0; i < each; i++) {
        // An open patch around a drill, a neat heap next to a hopper.
        const angle = mined ? 0.75 + this.random() * (Math.PI * 2 - 1.5) : this.random() * Math.PI * 2;
        const distance = mined ? 2.2 + this.random() ** 0.8 * 2.6 : Math.sqrt(this.random()) * 1.05;
        const x = p.spot.x + (mined ? Math.cos(angle) * distance : -1.5 + Math.cos(angle) * distance);
        const z = p.spot.z + (mined ? Math.sin(angle) * distance : 3.1 + Math.sin(angle) * distance * 0.7);
        const size = mined ? 0.5 + this.random() * 0.75 : 0.45 + this.random() * 0.3;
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

  /** With a report, this shows what that attack did instead of how things really are. */
  setStates(states: States, report: Report | null = null): void {
    const all = [...this.placed.values()];
    all.forEach((p, i) => {
      p.health = (report && healthIn(p.node, report)) ?? healthOf(p.node, states[p.node.id]);
      this.c.setHex(LAMPS[p.health]);
      this.lamps.setColorAt(i, this.c);
      this.halos.setColorAt(i, this.c);
    });
    this.checks.forEach(({ node, check }, i) => {
      const result = (report && checkIn(node, check, report)) ?? states[node]?.checks[check];
      const wrong = result?.stops ? LAMPS.bad : LAMPS.warning;
      const color = { waiting: LAMPS.idle, running: LAMPS.working, passed: LAMPS.good, failed: wrong, error: wrong }[result?.status ?? "waiting"];
      this.checkLamps.setColorAt(i, this.c.setHex(color));
    });
    for (const mesh of [this.lamps, this.halos, this.checkLamps]) mesh.instanceColor!.needsUpdate = true;
    for (const belt of this.belts.all) {
      const trial = report && beltIn(belt.path.from, belt.path.to, report);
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
      belt.flow = exists && !stopped ? flowOf(state.rows) : null;
    }
    this.belts.refresh();
  }

  /** `ambient` is 0 for people who asked their system for less motion. */
  update(dt: number, time: number, near: THREE.Vector3, ambient: number): void {
    this.belts.update(dt * ambient, near);
    let i = 0;
    for (const p of this.placed.values()) {
      const pulse = p.health === "bad" ? 1 + Math.sin(time * 6) * 0.35 : p.health === "working" ? 1 + Math.sin(time * 10) * 0.2 : 1;
      const [x, y, z] = p.model.lamp;
      this.halos.setMatrixAt(i++, this.m.makeScale(pulse, pulse, pulse).setPosition(p.spot.x + x, y, p.spot.z + z));
    }
    this.halos.instanceMatrix.needsUpdate = true;

    for (const line of this.lines.values()) {
      for (const p of line.placed) {
        const speed = p.health === "working" ? 9 : ["good", "unchecked", "warning", "changed", "tainted"].includes(p.health) ? 0.7 : 0;
        p.angle += speed * dt * ambient;
        const [x, y, z] = line.model.rotorAt;
        this.m[line.model.axis === "x" ? "makeRotationX" : line.model.axis === "y" ? "makeRotationY" : "makeRotationZ"](p.angle);
        line.rotor.setMatrixAt(p.index, this.m.setPosition(p.spot.x + x, y, p.spot.z + z));
      }
      line.rotor.instanceMatrix.needsUpdate = true;
    }
    this.smoke(dt * ambient, near);
  }

  private smoke(dt: number, near: THREE.Vector3): void {
    this.puffClock += dt;
    if (this.puffClock > 0.16) {
      this.puffClock = 0;
      for (const p of this.placed.values()) {
        const smoke = { bad: 0x3a3432, working: 0xf3efe2, tainted: LAMPS.tainted }[p.health as string];
        if (smoke === undefined) continue;
        if (Math.abs(p.spot.x - near.x) > 45 || this.random() < 0.35) continue;
        const [x, y, z] = p.model.smoke;
        const i = this.nextPuff++ % PUFFS;
        this.puffLife[i] = 0;
        this.puffAt[i]!.set(p.spot.x + x + (this.random() - 0.5) * 0.3, y, p.spot.z + z);
        this.puffs.setColorAt(i, this.c.setHex(smoke));
        this.puffs.instanceColor!.needsUpdate = true;
      }
    }
    for (let i = 0; i < PUFFS; i++) {
      const life = Math.min(1, this.puffLife[i]! + dt / 2.4);
      this.puffLife[i] = life;
      const at = this.puffAt[i]!;
      const size = life >= 1 ? 0 : Math.sin(life * Math.PI) * (0.5 + life);
      this.puffs.setMatrixAt(i, this.m.makeScale(size, size, size).setPosition(at.x + life * 0.9, at.y + life * 2.6, at.z - life * 0.3));
    }
    this.puffs.instanceMatrix.needsUpdate = true;
  }

  /** The machine under the mouse, and how far away that is. */
  pick(ray: THREE.Raycaster): { id: string; distance: number } | null {
    const hits = [...this.lines.values()].flatMap((line) => ray.intersectObjects([line.body, line.rotor]).map((hit) => ({ hit, line })));
    const first = hits.sort((a, b) => a.hit.distance - b.hit.distance)[0];
    return first ? { id: first.line.placed[first.hit.instanceId!]!.node.id, distance: first.hit.distance } : null;
  }

  dispose(): void {
    this.belts.dispose();
    this.group.traverse((o) => {
      if (o instanceof THREE.InstancedMesh) {
        o.geometry.dispose();
        (o.material as THREE.Material).dispose();
        o.dispose();
      }
    });
    this.group.removeFromParent();
  }
}

/** Corner brackets around the machine you're at. */
export function brackets(): THREE.Mesh {
  const r = 3.15;
  const corners = [[-1, -1], [-1, 1], [1, -1], [1, 1]].flatMap(([x, z]) => [
    part(box(1.1, 0.1, 0.2, 0.03), COLORS.hiVis, { at: [x! * (r - 0.45), 0.2, z! * r] }),
    part(box(0.2, 0.1, 1.1, 0.03), COLORS.hiVis, { at: [x! * r, 0.2, z! * (r - 0.45)] }),
  ]);
  const mesh = new THREE.Mesh(solid(...corners), new THREE.MeshBasicMaterial({ vertexColors: true, toneMapped: false }));
  mesh.visible = false;
  return mesh;
}
