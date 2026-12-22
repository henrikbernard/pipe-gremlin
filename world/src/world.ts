// The place itself: camera, light, walking around, and the gremlin at your side.
import * as THREE from "three";
import type { Project, States } from "./api";
import { rowsText } from "./flow";
import type { Remark } from "./health";
import { arrange, DOCK, MACHINE, type Layout } from "./layout";
import { brackets, Floor } from "./scene/floor";
import { land, releaseLand } from "./scene/land";
import { COLORS } from "./scene/palette";
import { Engineer, Gremlin } from "./scene/people";
import { h } from "./ui/dom";

const WALK = 8.5;
const RUN = 15;
const REACH = 5;
const LABELS = 70;

export interface WorldEvents {
  /** The machine you're standing at changed. */
  onNear(id: string | null): void;
  onPick(id: string): void;
}

interface Wall {
  x: number;
  z: number;
  along: "x" | "z";
}

export class World {
  private readonly renderer: THREE.WebGLRenderer;
  private readonly scene = new THREE.Scene();
  private readonly camera = new THREE.PerspectiveCamera(32, 1, 1, 420);
  private readonly sun = new THREE.DirectionalLight(0xffe3b8, 3.1);
  private readonly engineer = new Engineer();
  private readonly gremlin = new Gremlin();
  private readonly frame = brackets();
  private readonly calm = matchMedia("(prefers-reduced-motion: reduce)");
  private readonly labels = new Map<string, { root: HTMLElement; rows: HTMLElement }>();
  private readonly labelLayer = h("div", { class: "labels", "aria-hidden": "true" });
  private readonly bubble = h("div", { class: "bubble", role: "status" });
  private floor: Floor | null = null;
  private ground: THREE.Group | null = null;
  private layout: Layout | null = null;
  private shape = "";
  private project: Project | null = null;

  private readonly keys = new Set<string>();
  private yaw = 0.3;
  private pitch = 0.92;
  private zoom = 32;
  private wantedZoom = 32;
  private readonly focus = new THREE.Vector3();
  private near: string | null = null;
  /** Where the gremlin wants to take you. */
  private goal: string | null = null;
  private arrived = false;
  private bubbleUntil = 0;
  /** Just after you arrive, the gremlin stays with you for a moment. */
  private stayUntil = 0;
  private time = 0;
  private last = 0;
  private shiftX = 0;
  private readonly v = new THREE.Vector3();

  constructor(private readonly host: HTMLElement, private readonly events: WorldEvents) {
    this.renderer = new THREE.WebGLRenderer({ antialias: true, stencil: true, powerPreference: "high-performance" });
    this.renderer.setPixelRatio(Math.min(devicePixelRatio, 2));
    this.renderer.shadowMap.enabled = true;
    this.renderer.toneMapping = THREE.ACESFilmicToneMapping;
    this.renderer.toneMappingExposure = 1.02;
    const canvas = this.renderer.domElement;
    canvas.tabIndex = -1;
    host.append(canvas, this.labelLayer, this.bubble);

    this.scene.background = new THREE.Color(COLORS.sky);
    this.scene.fog = new THREE.Fog(COLORS.sky, 70, 260);
    this.scene.add(new THREE.HemisphereLight(0xe6ecf2, 0x8a7a55, 1.65), this.sun, this.sun.target);
    this.sun.castShadow = true;
    this.sun.shadow.mapSize.setScalar(2048);
    this.sun.shadow.bias = -0.0004;
    this.sun.shadow.normalBias = 0.05;
    this.scene.add(this.engineer.group, this.gremlin.group, this.frame);

    this.listen(canvas);
    new ResizeObserver(() => this.resize()).observe(host);
    this.resize();
    this.renderer.setAnimationLoop((now) => this.tick(now));
  }

  get drawCalls(): number {
    return this.renderer.info.render.calls;
  }

  setProject(project: Project, states: States): void {
    const shape = JSON.stringify(project.nodes.map((n) => [n.id, n.name, n.kind, n.parents, n.checks.map((c) => c.id)]));
    const first = this.project === null;
    this.project = project;
    if (shape !== this.shape) {
      this.shape = shape;
      this.floor?.dispose();
      if (this.ground) releaseLand(this.ground);
      this.layout = arrange(project.nodes);
      this.floor = new Floor(project, this.layout);
      this.ground = land(this.layout);
      this.scene.add(this.floor.group, this.ground);
      this.makeLabels(project);
      this.near = null;
      this.frame.visible = false;
      this.events.onNear(null);
      if (this.goal && !this.floor.placed.has(this.goal)) this.goal = null;
    }
    this.floor!.refresh(project);
    if (first) this.arrive();
    this.setStates(states);
  }

  setStates(states: States): void {
    this.floor?.setStates(states);
    for (const [id, label] of this.labels) {
      const state = states[id];
      const placed = this.floor!.placed.get(id)!;
      label.root.dataset.health = placed.health;
      const rows = state?.rows;
      label.rows.textContent = placed.health === "working" ? "working" : rows == null ? "" : rowsText(rows);
    }
  }

  /** The gremlin says something and, if it's about a machine, runs over to it. */
  say(remark: Remark, seconds = 7): void {
    this.bubble.textContent = remark.text;
    this.bubbleUntil = this.time + (remark.node ? 600 : seconds);
    this.goal = remark.node ?? null;
    this.arrived = false;
  }

  /** Keeps the action in view when a panel covers part of the screen. */
  setCovered(width: number): void {
    this.shiftX = width / 2;
  }

  travel(id: string): void {
    const spot = this.layout?.spots.get(id);
    if (!spot) return;
    // To the side, so the name plate stays readable.
    this.engineer.position.set(spot.x - (spot.dock ? 0.4 : 2.3), 0, spot.z + MACHINE / 2 + 1.6);
    this.engineer.velocity.set(0, 0, 0);
    this.engineer.group.rotation.y = Math.PI;
    this.gremlin.position.set(spot.x + 2.4, 0, spot.z + MACHINE / 2 + 1.7);
    if (this.calm.matches) this.focus.copy(this.engineer.position);
  }

  release(): void {
    this.keys.clear();
  }

  /** Everything the little map needs. */
  overview() {
    if (!this.layout || !this.floor) return null;
    const nodes = [...this.floor.placed.values()].map((p) => ({ id: p.node.id, x: p.spot.x, z: p.spot.z, health: p.health }));
    return { nodes, belts: this.layout.belts, bounds: this.layout.bounds, you: this.engineer.position, gremlin: this.gremlin.position };
  }

  private arrive(): void {
    const spots = [...this.layout!.spots.values()];
    const { minZ, maxZ } = this.layout!.bounds;
    const middle = (minZ + maxZ) / 2;
    const start = spots.filter((s) => s.layer === 0).sort((a, b) => Math.abs(a.z - middle) - Math.abs(b.z - middle))[0];
    // Between the raw data and the first machines, facing the factory.
    const places = [[7, 4.6], [1, 4.9], [-1.5, 4.9], [-4.8, 4]].map(([dx, dz]) => [(start?.x ?? 0) + dx!, (start?.z ?? 0) + dz!] as const);
    const [x, z] = places.find((p) => !this.floor!.belts.under(p[0], p[1], 2.2)) ?? places.at(-1)!;
    this.stayUntil = 4.5;
    this.engineer.position.set(x, 0, z);
    this.engineer.group.rotation.y = 0.9;
    this.gremlin.position.set(x + 1.9, 0, z + 0.9);
    this.focus.copy(this.engineer.position);
    if (!this.calm.matches) this.zoom = 68;
  }

  private makeLabels(project: Project): void {
    this.labels.clear();
    this.labelLayer.replaceChildren();
    for (const node of project.nodes) {
      const rows = h("span", { class: "label-rows" });
      const root = h("div", { class: "label" }, h("span", { class: "label-name" }, node.name), rows);
      root.style.display = "none";
      this.labels.set(node.id, { root, rows });
      this.labelLayer.append(root);
    }
  }

  private listen(canvas: HTMLCanvasElement): void {
    const typing = (e: KeyboardEvent) => e.target instanceof HTMLInputElement || e.ctrlKey || e.metaKey || e.altKey;
    addEventListener("keydown", (e) => {
      if (typing(e) || document.querySelector("dialog[open]")) return;
      if (/^(Key[WASD]|Arrow\w+|Shift\w+)$/.test(e.code)) {
        // Arrow keys still scroll a table that has the focus.
        if (e.code.startsWith("Arrow") && document.activeElement?.closest(".panel")) return;
        this.keys.add(e.code);
        if (e.code.startsWith("Arrow")) e.preventDefault();
      }
    });
    addEventListener("keyup", (e) => this.keys.delete(e.code));
    addEventListener("blur", () => this.keys.clear());

    let drag: { x: number; y: number; moved: boolean } | null = null;
    canvas.addEventListener("pointerdown", (e) => {
      drag = { x: e.clientX, y: e.clientY, moved: false };
      canvas.setPointerCapture(e.pointerId);
    });
    canvas.addEventListener("pointermove", (e) => {
      if (!drag) {
        canvas.style.cursor = this.under(e) ? "pointer" : "grab";
        return;
      }
      const [dx, dy] = [e.clientX - drag.x, e.clientY - drag.y];
      if (!drag.moved && Math.hypot(dx, dy) < 5) return;
      drag = { x: e.clientX, y: e.clientY, moved: true };
      canvas.style.cursor = "grabbing";
      this.yaw -= dx * 0.005;
      this.pitch = THREE.MathUtils.clamp(this.pitch + dy * 0.004, 0.35, 1.35);
    });
    canvas.addEventListener("pointerup", (e) => {
      const picked = drag && !drag.moved ? this.under(e) : null;
      drag = null;
      if (picked) this.events.onPick(picked);
    });
    canvas.addEventListener("pointercancel", () => (drag = null));
    canvas.addEventListener("contextmenu", (e) => e.preventDefault());
    canvas.addEventListener("wheel", (e) => {
      e.preventDefault();
      this.wantedZoom = THREE.MathUtils.clamp(this.wantedZoom * Math.exp(e.deltaY * 0.0011), 12, 130);
    }, { passive: false });
  }

  zoomBy(factor: number): void {
    this.wantedZoom = THREE.MathUtils.clamp(this.wantedZoom * factor, 12, 130);
  }

  private under(e: PointerEvent): string | null {
    const box = this.renderer.domElement.getBoundingClientRect();
    const ray = new THREE.Raycaster();
    ray.setFromCamera(new THREE.Vector2(((e.clientX - box.left) / box.width) * 2 - 1, 1 - ((e.clientY - box.top) / box.height) * 2), this.camera);
    return this.floor?.pick(ray) ?? null;
  }

  private resize(): void {
    const { clientWidth: w, clientHeight: height } = this.host;
    if (!w || !height) return;
    this.renderer.setSize(w, height);
    this.camera.aspect = w / height;
    this.camera.updateProjectionMatrix();
  }

  private tick(now: number): void {
    const dt = Math.min(0.05, (now - this.last) / 1000 || 0);
    this.last = now;
    this.time += dt;
    this.walk(dt);
    this.lead(dt);
    this.look(dt);
    this.floor?.update(dt, this.time, this.focus, this.calm.matches ? 0 : 1);
    this.engineer.animate(dt, this.time);
    this.gremlin.animate(dt, this.time);
    this.renderer.render(this.scene, this.camera);
    this.annotate();
  }

  private walk(dt: number): void {
    const held = (...codes: string[]) => (codes.some((c) => this.keys.has(c)) ? 1 : 0);
    const right = held("KeyD", "ArrowRight") - held("KeyA", "ArrowLeft");
    const ahead = held("KeyW", "ArrowUp") - held("KeyS", "ArrowDown");
    const speed = held("ShiftLeft", "ShiftRight") ? RUN : WALK;
    const [sin, cos] = [Math.sin(this.yaw), Math.cos(this.yaw)];
    this.v.set(right * cos - ahead * sin, 0, -right * sin - ahead * cos);
    if (this.v.lengthSq() > 0) this.v.normalize().multiplyScalar(speed);
    const { position, velocity } = this.engineer;
    velocity.lerp(this.v, 1 - Math.exp(-dt * 13));
    position.addScaledVector(velocity, dt);
    const carried = this.calm.matches ? null : this.floor?.belts.push(position.x, position.z);
    if (carried) {
      position.x += carried[0] * dt;
      position.z += carried[1] * dt;
    }
    if (this.layout) {
      const { minX, maxX, minZ, maxZ } = this.layout.bounds;
      position.x = THREE.MathUtils.clamp(position.x, minX - 30, maxX + 30);
      position.z = THREE.MathUtils.clamp(position.z, minZ - 30, maxZ + 30);
    }
    this.bump(position, 0.45);

    let nearest: string | null = null;
    let best = REACH;
    for (const { node, spot } of this.floor?.placed.values() ?? []) {
      const distance = Math.hypot(spot.x - position.x, spot.z - position.z);
      if (distance < best) [nearest, best] = [node.id, distance];
    }
    if (nearest !== this.near) {
      this.near = nearest;
      const spot = nearest ? this.layout!.spots.get(nearest)! : null;
      this.frame.visible = spot !== null;
      if (spot) this.frame.position.set(spot.x, 0, spot.z);
      this.events.onNear(nearest);
    }
  }

  /** Nobody walks through machines. */
  /** Pushes someone out of the machines. Returns what they ran into, and along which axis its wall runs. */
  private bump(position: THREE.Vector3, radius: number): Wall | null {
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
    for (const { spot } of this.floor?.placed.values() ?? []) {
      if (Math.abs(position.x - spot.x) > MACHINE || Math.abs(position.z - spot.z) > MACHINE + spot.dock) continue;
      push(spot.x, spot.z, MACHINE / 2 - 0.1, MACHINE / 2 - 0.1);
      if (spot.dock) push(spot.x - DOCK.x, spot.z, DOCK.width / 2, spot.dock);
    }
    return wall;
  }

  private lead(dt: number): void {
    const me = this.gremlin;
    const you = this.engineer.position;
    const spot = this.goal && this.time > this.stayUntil ? this.layout?.spots.get(this.goal) : null;
    const target = this.v;
    if (spot) target.set(spot.x + 2.4, 0, spot.z + MACHINE / 2 + 1.7);
    else {
      // A step behind you and to the side, like a dog that knows the way.
      const angle = this.engineer.group.rotation.y;
      target.set(you.x - Math.sin(angle) * 1.5 + Math.cos(angle) * 1.6, 0, you.z - Math.cos(angle) * 1.5 - Math.sin(angle) * 1.6);
    }
    // Beside you can be inside a machine. Then the nearest spot along its wall will do.
    this.bump(target, 0.35);
    const [dx, dz] = [target.x - me.position.x, target.z - me.position.z];
    const goal = { x: target.x, z: target.z };
    const distance = Math.hypot(dx, dz);
    if (!spot && distance > 40) me.position.copy(target);
    const speed = distance < (spot ? 0.2 : 0.7) ? 0 : Math.min(spot ? 14 : 17, 1.5 + distance * 3.2);
    this.v.set((dx / (distance || 1)) * speed, 0, (dz / (distance || 1)) * speed);
    me.velocity.lerp(this.v, 1 - Math.exp(-dt * 10));
    me.position.addScaledVector(me.velocity, dt);
    const wall = this.bump(me.position, 0.35);
    if (wall && speed > 0) {
      // Around the machine, along the wall towards the corner on the side of the goal.
      me.position[wall.along] += (Math.sign(goal[wall.along] - wall[wall.along]) || 1) * speed * 0.8 * dt;
    }
    const together = Math.hypot(you.x - me.position.x, you.z - me.position.z) < 6.5;
    if (spot && together && !this.arrived && speed === 0) {
      this.arrived = true;
      this.bubbleUntil = this.time + 12;
    }
    // Once you've left again, it comes along.
    if (spot && this.arrived && !together) this.goal = null;
    me.excited = spot !== null && spot !== undefined && !this.arrived && speed === 0;
    // It turns to you while it talks, and you're the one behind the camera.
    if (speed === 0) {
      const talking = this.time < this.bubbleUntil;
      const at = talking ? this.camera.position : you;
      me.face(at.x, at.z, dt);
    }
  }

  private look(dt: number): void {
    const you = this.engineer.position;
    this.focus.lerp(you, 1 - Math.exp(-dt * 6));
    this.zoom += (this.wantedZoom - this.zoom) * (1 - Math.exp(-dt * (this.time < 3 ? 2.2 : 8)));
    const flat = Math.cos(this.pitch) * this.zoom;
    this.camera.position.set(this.focus.x + Math.sin(this.yaw) * flat, 1 + Math.sin(this.pitch) * this.zoom, this.focus.z + Math.cos(this.yaw) * flat);
    this.camera.lookAt(this.focus.x, 1.4, this.focus.z);
    const { clientWidth: w, clientHeight: height } = this.host;
    if (this.shiftX && w > 900) this.camera.setViewOffset(w, height, this.shiftX, 0, w, height);
    else this.camera.clearViewOffset();

    const fog = this.scene.fog as THREE.Fog;
    fog.near = 45 + this.zoom * 1.1;
    fog.far = 170 + this.zoom * 2.2;
    const reach = THREE.MathUtils.clamp(this.zoom * 1.05, 26, 95);
    const shadow = this.sun.shadow.camera;
    if (Math.abs(shadow.right - reach) > 1) {
      shadow.left = shadow.bottom = -reach;
      shadow.right = shadow.top = reach;
      shadow.near = 1;
      shadow.far = 260;
      shadow.updateProjectionMatrix();
    }
    // Moving in whole steps keeps shadow edges from crawling.
    const step = reach / 64;
    const [x, z] = [Math.round(this.focus.x / step) * step, Math.round(this.focus.z / step) * step];
    this.sun.target.position.set(x, 0, z);
    this.sun.position.set(x - 52, 74, z + 38);
  }

  private project2d(x: number, y: number, z: number): { x: number; y: number; ahead: boolean } {
    const p = this.v.set(x, y, z).applyMatrix4(this.camera.matrixWorldInverse);
    const ahead = p.z < 0;
    p.applyMatrix4(this.camera.projectionMatrix);
    return { x: ((p.x + 1) / 2) * this.host.clientWidth, y: ((1 - p.y) / 2) * this.host.clientHeight, ahead };
  }

  /** Name plates and the speech bubble are HTML, so text stays sharp at every distance. */
  private annotate(): void {
    const { clientWidth: w, clientHeight: height } = this.host;
    const placed = [...(this.floor?.placed.values() ?? [])]
      .map((p) => ({ p, distance: Math.hypot(p.spot.x - this.focus.x, p.spot.z - this.focus.z) }))
      .sort((a, b) => a.distance - b.distance);
    const scale = THREE.MathUtils.clamp(30 / this.zoom, 0.62, 1.1);
    placed.forEach(({ p }, i) => {
      const { root } = this.labels.get(p.node.id)!;
      const at = this.project2d(p.spot.x, 0.1, p.spot.z + MACHINE / 2 + 0.75);
      const visible = i < LABELS && at.ahead && at.x > -120 && at.x < w + 120 && at.y > -40 && at.y < height + 40;
      root.style.display = visible ? "" : "none";
      if (visible) root.style.transform = `translate(${at.x.toFixed(1)}px, ${at.y.toFixed(1)}px) translate(-50%, 0) scale(${scale.toFixed(3)})`;
    });

    const talking = this.time < this.bubbleUntil && this.bubble.textContent !== "";
    this.bubble.classList.toggle("shown", talking);
    if (talking) {
      const { x, z } = this.gremlin.position;
      const at = this.project2d(x, 2.5, z);
      const right = w - (this.shiftX && w > 900 ? this.shiftX * 2 : 0);
      // Behind the camera everything is mirrored around the middle of what the panel leaves free.
      if (!at.ahead) [at.x, at.y] = [right - at.x, height];
      const width = this.bubble.offsetWidth;
      // The words lean away from you, so they don't cover you when you stand together.
      const { x: youX } = this.project2d(this.engineer.position.x, 1, this.engineer.position.z);
      const tail = youX < at.x ? 0.2 : 0.8;
      // When the gremlin is out of sight, its words wait at the edge of the screen.
      const bx = THREE.MathUtils.clamp(at.x, 14 + width * tail, right - 14 - width * (1 - tail));
      // The map is in the bottom right corner.
      const floor = height - (bx + width * (1 - tail) > w - 262 ? 184 : 110);
      const by = THREE.MathUtils.clamp(at.y, this.bubble.offsetHeight + 76, floor);
      this.bubble.classList.toggle("away", Math.abs(bx - at.x) > 4 || Math.abs(by - at.y) > 4);
      this.bubble.style.setProperty("--tail", `${tail * 100}%`);
      this.bubble.style.transform = `translate(${bx.toFixed(1)}px, ${by.toFixed(1)}px) translate(${-tail * 100}%, -100%)`;
    }
  }
}
