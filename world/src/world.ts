// The place itself: camera, light, walking around, and the gremlin at your side.
import * as THREE from "three";
import type { Project, Report, States, Where } from "./api";
import { rowsText } from "./flow";
import type { Remark } from "./health";
import type { Ghost } from "./idea";
import { LAUNCH_PAD, type Rocket } from "./launch";
import { arrange, MACHINE, PAD, type Layout, type Spot } from "./layout";
import { pushOut, step, wayBack, type Place } from "./walk";
import type { Art } from "./scene/assets";
import { brackets, Floor } from "./scene/floor";
import { Ghosts } from "./scene/ghosts";
import { skyLight } from "./scene/light";
import { Land } from "./scene/land";
import { LaunchPad } from "./scene/pad";
import { COLORS, LIGHT } from "./scene/palette";
import { Engineer, Gremlin } from "./scene/people";
import { rowsIn, unseenIn } from "./trial";
import { h, isTyping } from "./ui/dom";

const WALK = 8.5;
const RUN = 15;
const REACH = 5;
const LABELS = 70;
/** Half of what a machine stands on. */
const FOUNDATION = 3.05;
/** However long the way is, showing it takes no longer than this many seconds. */
const TOUR = 6;

export interface WorldEvents {
  /** The machine you're standing at changed. The launch pad counts as one. */
  onNear(id: string | null): void;
  onPick(id: string): void;
  /** The same for a see-through one. */
  onGhost(id: string): void;
}

export class World {
  private readonly renderer: THREE.WebGLRenderer;
  private readonly scene = new THREE.Scene();
  private readonly camera = new THREE.PerspectiveCamera(32, 1, 1, 420);
  private readonly sun = new THREE.DirectionalLight(0xffe3b8, 3.1);
  private readonly sky = new THREE.HemisphereLight(0xe6ecf2, 0x8a7a55, 0.9);
  private readonly engineer: Engineer;
  private readonly gremlin: Gremlin;
  private readonly frame = brackets();
  private readonly pad: LaunchPad;
  private readonly calm = matchMedia("(prefers-reduced-motion: reduce)");
  private readonly labels = new Map<string, { root: HTMLElement; rows: HTMLElement }>();
  private readonly labelLayer = h("div", { class: "labels", "aria-hidden": "true" });
  /** What the gremlin would change, and the name plates of that. */
  private readonly ghosts: Ghosts;
  private visions: Ghost[] = [];
  private readonly ghostLabels = new Map<string, HTMLElement>();
  private readonly bubble = h("div", { class: "bubble", role: "status" });
  private floor: Floor | null = null;
  private land: Land | null = null;
  private layout: Layout | null = null;
  /** Everything solid. */
  private spots: Spot[] = [];
  private shape = "";
  private project: Project | null = null;
  private states: States = {};
  /** The attack that's on show instead of how things really are. */
  private report: Report | null = null;
  /** The table that the gremlin is breaking copies of right now. */
  private target: string | null = null;
  private rocket: Rocket = { built: 0, health: "idle", cargo: [], plate: "" };
  private leaving = false;
  /** What the name plates say instead of the number of rows. */
  private notes = new Map<string, string>();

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
  /** What it passes on its way there, and how fast it goes. */
  private way: Place[] = [];
  private pace = RUN;
  /** When it should be there. If something is in the way after all, it takes a shortcut. */
  private late = 0;
  /** What it says once you're both there. */
  private conclusion: string | null = null;
  /** What it says after that. */
  private next: string | null = null;
  /** Whether you go along by yourself. That ends with the first step of your own. */
  private led = false;
  /** Whether what it says is about a trail that you asked for. */
  private onTrail = false;
  private bubbleUntil = 0;
  /** Just after you arrive, the gremlin stays with you for a moment. */
  private stayUntil = 0;
  private time = 0;
  private last = 0;
  /** How much of the screen is behind the buttons at the top, and behind a panel. */
  private covered = { top: 0, right: 0, bottom: 0 };
  /** How far the camera looks up after a rocket. */
  private lift = 0;
  private readonly v = new THREE.Vector3();
  private readonly v4 = new THREE.Matrix4();
  /** What the camera can see. */
  private readonly sight = new THREE.Frustum();

  constructor(private readonly host: HTMLElement, private readonly art: Art, private readonly events: WorldEvents) {
    this.engineer = new Engineer(art.models);
    this.gremlin = new Gremlin(art.models);
    this.pad = new LaunchPad(art.models);
    this.ghosts = new Ghosts(art.models);
    this.renderer = new THREE.WebGLRenderer({ antialias: true, stencil: true, powerPreference: "high-performance" });
    this.renderer.setPixelRatio(Math.min(devicePixelRatio, 2));
    this.renderer.shadowMap.enabled = true;
    this.renderer.toneMapping = THREE.ACESFilmicToneMapping;
    this.renderer.toneMappingExposure = 1.02;
    this.renderer.localClippingEnabled = true;
    const canvas = this.renderer.domElement;
    canvas.tabIndex = -1;
    host.append(canvas, this.labelLayer, this.bubble);

    this.scene.environment = skyLight(this.renderer);
    this.scene.environmentIntensity = 0.85;
    this.scene.background = new THREE.Color(COLORS.sky);
    this.scene.fog = new THREE.Fog(COLORS.sky, 70, 260);
    this.scene.add(this.sky, this.sun, this.sun.target);
    this.sun.castShadow = true;
    this.sun.shadow.mapSize.setScalar(2048);
    this.sun.shadow.bias = -0.0004;
    this.sun.shadow.normalBias = 0.05;
    this.scene.add(this.engineer.group, this.gremlin.group, this.frame, this.pad.group, this.ghosts.group);

    this.listen(canvas);
    new ResizeObserver(() => this.resize()).observe(host);
    this.resize();
    this.renderer.setAnimationLoop((now) => this.tick(now));
  }

  get drawCalls(): number {
    return this.renderer.info.render.calls;
  }

  setProject(project: Project, states: States, notes: Map<string, string>): void {
    const shape = JSON.stringify(project.nodes.map((n) => [n.id, n.name, n.kind, n.group, n.parents, n.checks.map((c) => c.id)]));
    const first = this.project === null;
    this.project = project;
    if (shape !== this.shape) {
      this.shape = shape;
      const [beside, was] = [this.near, this.near && this.standBy(this.near)];
      this.floor?.dispose();
      this.land?.dispose();
      this.layout = arrange(project.nodes);
      this.spots = [...this.layout.spots.values(), ...this.pad.place(this.layout)];
      this.floor = new Floor(project, this.layout, this.art.models);
      this.land = new Land(this.layout, this.art);
      this.scene.add(this.floor.group, this.land.group);
      this.makeLabels(project);
      this.setRocket(this.rocket, this.leaving);
      this.placeGhosts();
      // Whatever you stand next to can be in another place now, and then you go along.
      const is = beside && this.standBy(beside);
      if (was && is) {
        const step = new THREE.Vector3(is.x - was.x, 0, is.z - was.z);
        for (const place of [this.engineer.position, this.gremlin.position, this.focus]) place.add(step);
      }
      this.near = null;
      this.frame.visible = false;
      this.events.onNear(null);
      // Right away, because the next change can come before the next frame.
      this.lookAround();
      // What it wanted to show you isn't here. And if it is, there are other belts on the way now.
      if (this.goal && !this.standBy(this.goal)) this.say({ text: "" }, 0);
      else if (this.goal && this.led) this.travel(this.goal);
      this.way = [];
    }
    this.floor!.refresh(project);
    if (first) this.arrive();
    this.setStates(states, notes);
  }

  /** Shows what the gremlin would change, as see-through machines. */
  setGhosts(ghosts: Ghost[]): void {
    if (JSON.stringify(ghosts) === JSON.stringify(this.visions)) return;
    this.visions = ghosts;
    this.placeGhosts();
  }

  private placeGhosts(): void {
    for (const label of this.ghostLabels.values()) label.remove();
    this.ghostLabels.clear();
    if (!this.layout || !this.floor) return;
    this.ghosts.set(this.visions, this.layout, this.floor);
    for (const { id, name, more } of this.visions) {
      const label = h("div", { class: "label ghost" }, h("span", { class: "label-name" }, name), h("span", { class: "label-rows" }, more));
      label.style.display = "none";
      this.ghostLabels.set(id, label);
      this.labelLayer.append(label);
    }
  }

  watch(report: Report | null): void {
    if (report === this.report) return;
    this.report = report;
    this.setStates(this.states);
  }

  raid(target: string | null): void {
    this.target = target;
  }

  /** Shows what's on the launch pad. `leaving` is from when someone lets it go until it's in production. */
  setRocket(rocket: Rocket, leaving: boolean): void {
    [this.rocket, this.leaving] = [rocket, leaving];
    const colors = rocket.cargo.flatMap((id) => this.floor?.ores.get(id)?.[0] ?? []);
    this.pad.set(rocket.built, rocket.health, leaving, colors);
    const label = this.labels.get(LAUNCH_PAD);
    if (!label) return;
    label.root.dataset.health = rocket.health;
    if (label.rows.textContent !== rocket.plate) label.rows.textContent = rocket.plate;
  }

  launch(): void {
    if (!this.calm.matches) this.pad.launch();
  }

  /** The light is another one while you look at a release or a try, so nobody takes it for the workshop. */
  setMood(where: Where): void {
    const { air, sky, sun } = LIGHT[where];
    (this.scene.background as THREE.Color).setHex(air);
    (this.scene.fog as THREE.Fog).color.setHex(air);
    this.sky.color.setHex(sky);
    this.sun.color.setHex(sun);
  }

  setStates(states: States, notes = this.notes): void {
    [this.states, this.notes] = [states, notes];
    const unseen = this.report && this.project ? unseenIn(this.project.nodes, this.report) : new Set<string>();
    this.floor?.setStates(states, this.report, unseen);
    for (const [id, placed] of this.floor?.placed ?? []) {
      const label = this.labels.get(id)!;
      label.root.dataset.health = placed.health;
      const rows = states[id]?.rows;
      const fate = this.report?.nodes[id];
      label.root.classList.toggle("changes", notes.has(id) && !fate);
      const usual = notes.get(id) ?? (rows == null ? "" : rowsText(rows));
      label.rows.textContent = fate ? rowsIn(fate) : unseen.has(id) ? "can't tell" : placed.health === "working" ? "working" : usual;
    }
  }

  /** The gremlin says something and, if it's about a machine, runs over to it. */
  say(remark: Remark, seconds = 7, onTrail = false): void {
    // It can only wait for you at a machine that's on this floor.
    const goal = remark.node && this.standBy(remark.node) ? remark.node : null;
    this.bubble.textContent = remark.text;
    this.bubbleUntil = this.time + (goal ? 600 : seconds);
    this.goal = goal;
    this.arrived = this.led = false;
    this.conclusion = this.next = null;
    this.way = [];
    this.onTrail = onTrail;
  }

  /** Something that can wait until it has said what it wants to say about a trail. */
  sayNext(text: string): void {
    if (this.onTrail && this.goal) this.next = text;
    else this.say({ text }, 12);
  }

  /** Stops with the trail and what it says about that, unless it already talks about something else. */
  leaveTrail(): void {
    if (this.onTrail) this.say({ text: "" }, 0);
  }

  /** The gremlin runs back along the belts from one machine to the next, and takes you along. At the end, it says this. */
  follow(ids: string[], text: string): void {
    // Someone can have taken out a machine since the run that this is about.
    const there = ids.filter((id) => this.standBy(id));
    const [start, goal] = [there[0], there.at(-1)];
    if (!this.layout || !start || !goal || goal !== ids.at(-1)) return this.say({ text }, 12, true);
    if (start !== this.near) this.travel(start);
    if (start === goal || this.calm.matches) {
      if (goal !== start) this.travel(goal);
      return this.say({ text, node: goal }, 7, true);
    }
    this.say({ text: "This way!", node: goal }, 7, true);
    this.conclusion = text;
    this.way = wayBack(this.layout, there);
    const places = [this.gremlin.position, ...this.way, this.standBy(goal)!];
    const long = places.slice(1).reduce((sum, place, i) => sum + Math.hypot(place.x - places[i]!.x, place.z - places[i]!.z), 0);
    this.pace = Math.max(RUN, long / TOUR);
    this.late = this.time + 2 + (2 * long) / this.pace;
    this.led = true;
    this.stayUntil = 0;
  }

  /** Keeps the action in view when a panel covers the right or the bottom of the screen. */
  setCovered(top: number, right: number, bottom: number): void {
    this.covered = { top, right, bottom };
  }

  travel(id: string): void {
    const [beside, yours] = [this.standBy(id), this.yourPlace(id)];
    if (!beside || !yours) return;
    this.led = false;
    this.way = [];
    this.engineer.position.set(yours.x, 0, yours.z);
    this.engineer.velocity.set(0, 0, 0);
    this.engineer.group.rotation.y = Math.PI;
    this.gremlin.position.set(beside.x, 0, beside.z);
    if (this.calm.matches) this.focus.copy(this.engineer.position);
    // Not in the next frame: a key pressed right now is already about this machine.
    this.lookAround();
  }

  /** Where you stand when you come to see something: to the side, so the name plate stays readable. */
  private yourPlace(id: string): Place | null {
    const beside = this.standBy(id);
    return beside && { x: beside.x - (this.layout?.spots.get(id)?.dock ? 2.8 : 4.7), z: beside.z - 0.1 };
  }

  /** Where the gremlin stands when it shows you something. */
  private standBy(id: string): Place | null {
    if (id === LAUNCH_PAD) return this.layout && { x: this.layout.pad.x + 1.8, z: this.layout.pad.z + PAD - 2.6 };
    const spot = this.layout?.spots.get(id);
    return spot ? { x: spot.x + 2.4, z: spot.z + MACHINE / 2 + 1.7 } : null;
  }

  letGoOfKeys(): void {
    this.keys.clear();
  }

  /** Everything the little map needs. */
  overview() {
    if (!this.layout || !this.floor) return null;
    const nodes = [...this.floor.placed.values()].map((p) => ({ id: p.node.id, x: p.spot.x, z: p.spot.z, health: p.health, changes: this.notes.has(p.node.id), idea: this.visions.some((ghost) => ghost.node === p.node.id) }));
    const pad = { id: LAUNCH_PAD, ...this.layout.pad, health: this.rocket.health };
    return { nodes, pad, belts: this.layout.belts, bounds: this.layout.bounds, you: this.engineer.position, gremlin: this.gremlin.position };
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
    for (const { id, name } of [...project.nodes, { id: LAUNCH_PAD, name: "Launch pad" }]) {
      const rows = h("span", { class: "label-rows" });
      const root = h("div", { class: "label" }, h("span", { class: "label-name" }, name), rows);
      root.style.display = "none";
      this.labels.set(id, { root, rows });
      this.labelLayer.append(root);
    }
  }

  private listen(canvas: HTMLCanvasElement): void {
    const typing = (e: KeyboardEvent) => isTyping(e) || e.ctrlKey || e.metaKey || e.altKey;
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
      if (picked) this.events[picked.isGhost ? "onGhost" : "onPick"](picked.id);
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

  private under(e: PointerEvent): { id: string; isGhost: boolean } | null {
    const box = this.renderer.domElement.getBoundingClientRect();
    const ray = new THREE.Raycaster();
    ray.setFromCamera(new THREE.Vector2(((e.clientX - box.left) / box.width) * 2 - 1, 1 - ((e.clientY - box.top) / box.height) * 2), this.camera);
    const [machine, pad, ghost] = [this.floor?.pick(ray), this.pad.pick(ray), this.ghosts.pick(ray)];
    // One can stand in front of the other.
    const near = Math.min(machine?.distance ?? Infinity, pad ?? Infinity);
    if (ghost && ghost.distance < near) return { id: ghost.id, isGhost: true };
    const id = pad !== null && pad === near ? LAUNCH_PAD : machine?.id;
    return id ? { id, isGhost: false } : null;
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
    this.camera.updateMatrixWorld();
    this.sight.setFromProjectionMatrix(this.v4.multiplyMatrices(this.camera.projectionMatrix, this.camera.matrixWorldInverse));
    this.floor?.update(dt, this.time, this.focus, this.calm.matches ? 0 : 1, this.sight, this.camera.position);
    this.land?.update(this.sight, this.camera.position);
    this.ghosts.update(dt, this.time, this.calm.matches ? 0 : 1);
    this.pad.update(dt, this.time, this.calm.matches ? 0 : 1);
    for (const walker of [this.engineer, this.gremlin]) {
      this.stepUp(walker.position, dt);
      walker.animate(dt, this.time);
    }
    this.renderer.render(this.scene, this.camera);
    this.annotate();
  }

  /** Belts, foundations and the launch pad are a little higher than the ground. */
  private stepUp(position: THREE.Vector3, dt: number): void {
    const { x, z } = position;
    const on = (at: { x: number; z: number }, reach: number) => Math.max(Math.abs(at.x - x), Math.abs(at.z - z)) < reach;
    let height = this.floor?.belts.height(x, z) ?? 0;
    if (!height && this.spots.some((spot) => spot.layer >= 0 && on(spot, FOUNDATION))) height = 0.14;
    if (!height && this.layout && Math.hypot(this.layout.pad.x - x, this.layout.pad.z - z) < PAD) height = 0.12;
    position.y += (height - position.y) * (1 - Math.exp(-dt * 16));
  }

  private walk(dt: number): void {
    const held = (...codes: string[]) => (codes.some((c) => this.keys.has(c)) ? 1 : 0);
    const right = held("KeyD", "ArrowRight") - held("KeyA", "ArrowLeft");
    const ahead = held("KeyW", "ArrowUp") - held("KeyS", "ArrowDown");
    const speed = held("ShiftLeft", "ShiftRight") ? RUN : WALK;
    const [sin, cos] = [Math.sin(this.yaw), Math.cos(this.yaw)];
    this.v.set(right * cos - ahead * sin, 0, -right * sin - ahead * cos);
    if (this.v.lengthSq() > 0) {
      this.v.normalize().multiplyScalar(speed);
      this.led = false;
    }
    const { position, velocity } = this.engineer;
    if (this.led) this.goAlong(dt);
    else {
      velocity.lerp(this.v, 1 - Math.exp(-dt * 13));
      position.addScaledVector(velocity, dt);
    }
    const carried = this.calm.matches || this.led ? null : this.floor?.belts.push(position.x, position.z);
    if (carried) {
      position.x += carried[0] * dt;
      position.z += carried[1] * dt;
    }
    if (this.layout) {
      const { minX, maxX, minZ, maxZ } = this.layout.bounds;
      position.x = THREE.MathUtils.clamp(position.x, minX - 30, maxX + 30);
      position.z = THREE.MathUtils.clamp(position.z, minZ - 30, maxZ + 30);
    }
    pushOut(this.spots, position, 0.45);
    this.lookAround();
  }

  /** A few steps behind the gremlin, and at the end next to the machine. */
  private goAlong(dt: number): void {
    const { position, velocity } = this.engineer;
    const there = this.way.length || !this.goal ? null : this.yourPlace(this.goal);
    const target = there ?? this.gremlin.position;
    const left = Math.hypot(target.x - position.x, target.z - position.z) - (there ? 0 : 3);
    if (there && left < 0.5) this.led = false;
    step(this.spots, position, velocity, target, left <= 0.3 ? 0 : Math.min(this.pace * 1.3, 2 + left * 4), dt, 0.45);
  }

  /** Which machine you're standing at. */
  private lookAround(): void {
    const { position } = this.engineer;
    let nearest: string | null = null;
    let best = REACH;
    for (const { node, spot } of this.floor?.placed.values() ?? []) {
      const distance = Math.hypot(spot.x - position.x, spot.z - position.z);
      if (distance < best) [nearest, best] = [node.id, distance];
    }
    const pad = this.layout?.pad;
    if (!nearest && pad && Math.hypot(pad.x - position.x, pad.z - position.z) < PAD + 1) nearest = LAUNCH_PAD;
    if (nearest !== this.near) {
      this.near = nearest;
      const spot = nearest && this.layout!.spots.get(nearest);
      this.frame.visible = !!spot;
      if (spot) this.frame.position.set(spot.x, 0, spot.z);
      this.events.onNear(nearest);
    }
  }

  /** Nobody walks through machines. */
  private lead(dt: number): void {
    const me = this.gremlin;
    const you = this.engineer.position;
    if (this.way.length && this.time > this.late && this.goal) {
      this.way = [];
      if (this.led) this.travel(this.goal);
    }
    const next = this.way[0];
    if (next && Math.hypot(next.x - me.position.x, next.z - me.position.z) < 1) this.way.shift();
    const spot = this.way[0] ?? (this.goal && this.time > this.stayUntil ? this.standBy(this.goal) : null);
    const target = this.v;
    if (spot) target.set(spot.x, 0, spot.z);
    else {
      // A step behind you and to the side, like a dog that knows the way.
      const angle = this.engineer.group.rotation.y;
      target.set(you.x - Math.sin(angle) * 1.5 + Math.cos(angle) * 1.6, 0, you.z - Math.cos(angle) * 1.5 - Math.sin(angle) * 1.6);
    }
    // Beside you can be inside a machine. Then the nearest spot along its wall will do.
    pushOut(this.spots, target, 0.35);
    const distance = Math.hypot(target.x - me.position.x, target.z - me.position.z);
    if (!spot && distance > 40) me.position.copy(target);
    const speed = this.way.length ? this.pace : distance < (spot ? 0.2 : 0.7) ? 0 : Math.min(spot ? 14 : 17, 1.5 + distance * 3.2);
    step(this.spots, me.position, me.velocity, target, speed, dt, 0.35);
    const together = Math.hypot(you.x - me.position.x, you.z - me.position.z) < 6.5;
    if (spot && together && !this.arrived && speed === 0) {
      this.arrived = true;
      if (this.conclusion) this.bubble.textContent = this.conclusion;
      this.conclusion = null;
      this.bubbleUntil = this.time + 12;
    }
    // Whoever walks away has read it.
    if (this.next && (!this.goal || (this.arrived && this.time > this.bubbleUntil - 6))) this.say({ text: this.next }, 12);
    // Once you've left again, it comes along.
    const busy = this.target !== null && this.target === this.goal;
    if (spot && this.arrived && !together && !busy) this.goal = null;
    me.excited = !!spot && speed === 0 && (busy || !this.arrived);
    // It turns to you while it talks, and you're the one behind the camera.
    if (speed === 0) {
      const talking = this.time < this.bubbleUntil;
      const at = talking ? this.camera.position : you;
      me.face(at.x, at.z, dt);
    }
  }

  private look(dt: number): void {
    const you = this.v.copy(this.engineer.position).setY(0);
    // On the launch pad, the rocket is what you came for.
    if (this.near === LAUNCH_PAD) you.lerp(new THREE.Vector3(this.layout!.pad.x, 0, this.layout!.pad.z), 0.6);
    this.focus.lerp(you, 1 - Math.exp(-dt * 6));
    this.zoom += (this.wantedZoom - this.zoom) * (1 - Math.exp(-dt * (this.time < 3 ? 2.2 : 8)));
    const flat = Math.cos(this.pitch) * this.zoom;
    this.camera.position.set(this.focus.x + Math.sin(this.yaw) * flat, 1 + Math.sin(this.pitch) * this.zoom, this.focus.z + Math.cos(this.yaw) * flat);
    // At the launch pad there's more to see higher up, and most of all when a rocket leaves. The same goes for a see-through machine.
    const wanted = this.near === LAUNCH_PAD ? 2.6 + Math.min(this.pad.altitude, 26) * 0.55 : Math.max(0, this.ghosts.heightAt(this.near) - 3) * 0.55;
    this.lift += (wanted - this.lift) * (1 - Math.exp(-dt * 2.4));
    this.camera.lookAt(this.focus.x, 1.4 + this.lift, this.focus.z);
    const { clientWidth: w, clientHeight: height } = this.host;
    const { top, right, bottom } = this.covered;
    // Above a panel there's little room left, so there the buttons count as well.
    this.camera.setViewOffset(w, height, right / 2, bottom ? (bottom - top) / 2 : 0, w, height);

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
    const plates = [...(this.floor?.placed.values() ?? [])].map(({ node, spot }) => ({ id: node.id, x: spot.x, z: spot.z + MACHINE / 2 + 0.75 }));
    if (this.layout) plates.push({ id: LAUNCH_PAD, x: this.layout.pad.x, z: this.layout.pad.z + PAD - 0.4 });
    const far = ({ x, z }: { x: number; z: number }) => Math.hypot(x - this.focus.x, z - this.focus.z);
    plates.sort((a, b) => far(a) - far(b));
    const scale = THREE.MathUtils.clamp(30 / this.zoom, 0.62, 1.1);
    plates.forEach(({ id, x, z }, i) => {
      const { root } = this.labels.get(id)!;
      const at = this.project2d(x, 0.1, z);
      const visible = i < LABELS && at.ahead && at.x > -120 && at.x < w + 120 && at.y > -40 && at.y < height + 40;
      root.style.display = visible ? "" : "none";
      if (visible) root.style.transform = `translate(${at.x.toFixed(1)}px, ${at.y.toFixed(1)}px) translate(-50%, 0) scale(${scale.toFixed(3)})`;
    });

    for (const { id, x, y, z } of this.ghosts.tops) {
      const [label, at] = [this.ghostLabels.get(id)!, this.project2d(x, y, z)];
      const visible = at.ahead && at.x > -160 && at.x < w + 160 && at.y > -80 && at.y < height + 60;
      label.style.display = visible ? "" : "none";
      // These are higher than the machines, so they'd be the first to end up behind the buttons.
      const top = visible ? Math.max(at.y, this.covered.top + 6 + label.offsetHeight) : 0;
      if (visible) label.style.transform = `translate(${at.x.toFixed(1)}px, ${top.toFixed(1)}px) translate(-50%, -100%) scale(${scale.toFixed(3)})`;
    }

    const talking = this.time < this.bubbleUntil && this.bubble.textContent !== "";
    this.bubble.classList.toggle("shown", talking);
    if (talking) {
      const { x, z } = this.gremlin.position;
      const at = this.project2d(x, 2.5, z);
      const [right, bottom] = [w - this.covered.right, height - this.covered.bottom];
      // Behind the camera everything is mirrored around the middle of what the panel leaves free.
      if (!at.ahead) [at.x, at.y] = [right - at.x, bottom];
      const width = this.bubble.offsetWidth;
      // The words lean away from you, so they don't cover you when you stand together.
      const { x: youX } = this.project2d(this.engineer.position.x, 1, this.engineer.position.z);
      const tail = youX < at.x ? 0.2 : 0.8;
      // When the gremlin is out of sight, its words wait at the edge of the screen.
      const bx = THREE.MathUtils.clamp(at.x, 14 + width * tail, right - 14 - width * (1 - tail));
      // The map is in the bottom right corner.
      const floor = bottom - (this.covered.bottom ? 14 : bx + width * (1 - tail) > w - 262 ? 184 : 110);
      const by = THREE.MathUtils.clamp(at.y, this.covered.top + 10 + this.bubble.offsetHeight, floor);
      this.bubble.classList.toggle("away", Math.abs(bx - at.x) > 4 || Math.abs(by - at.y) > 4);
      this.bubble.style.setProperty("--tail", `${tail * 100}%`);
      this.bubble.style.transform = `translate(${bx.toFixed(1)}px, ${by.toFixed(1)}px) translate(${-tail * 100}%, -100%)`;
    }
  }
}