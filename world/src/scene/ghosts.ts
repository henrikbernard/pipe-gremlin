// See-through machines: what the gremlin would change, above the machine that it's about. Nothing of it is real yet.
import * as THREE from "three";
import type { Ghost } from "../idea";
import type { Layout } from "../layout";
import { modelOf, type Model, type Models } from "./assets";
import { GATE_X, type Floor } from "./floor";
import { COLORS } from "./palette";

const VERTEX = `
  varying vec3 facing;
  varying vec3 toEye;
  varying float high;
  void main() {
    vec4 place = modelViewMatrix * vec4(position, 1.0);
    facing = normalMatrix * normal;
    toEye = -place.xyz;
    high = (modelMatrix * vec4(position, 1.0)).y;
    gl_Position = projectionMatrix * place;
  }`;

/** Glass with light in it: brightest at the edges, with thin lines that go up. */
const LIGHT = `
  uniform vec3 color;
  uniform float time;
  varying vec3 facing;
  varying vec3 toEye;
  varying float high;
  void main() {
    // Rounding can make this a little less than nothing, and that has no power.
    float edge = pow(max(1.0 - abs(dot(normalize(facing), normalize(toEye))), 0.0), 1.4);
    float line = smoothstep(0.6, 1.0, sin(high * 26.0 - time * 3.0));
    gl_FragColor = vec4(mix(color, vec3(1.0), edge * 0.8), 0.34 + 0.56 * edge + 0.14 * line);
    #include <colorspace_fragment>
  }`;

/** A soft beam from the machine up to what floats above it. */
const BEAM = `
  uniform vec3 color;
  varying float high;
  uniform float from;
  uniform float to;
  void main() {
    float up = clamp((high - from) / (to - from), 0.0, 1.0);
    gl_FragColor = vec4(color, 0.34 * (1.0 - up) * smoothstep(0.0, 0.08, up));
    #include <colorspace_fragment>
  }`;

/** They're smaller than the real ones, so both stay in the picture. */
const SIZE = 0.62;
const GAP = 0.7;

interface Vision {
  id: string;
  node: string;
  root: THREE.Group;
  /** How high it floats, and how high it is itself. */
  y: number;
  tall: number;
  box: THREE.Box3;
}

const tall = new WeakMap<Model, THREE.Box3>();

/** How much room a model takes. */
function sizeOf(model: Model): THREE.Box3 {
  const known = tall.get(model);
  if (known) return known;
  const box = new THREE.Box3();
  for (const { near, at } of model.parts) {
    near.computeBoundingBox();
    box.union(near.boundingBox!.clone().translate(at));
  }
  tall.set(model, box);
  return box;
}

export class Ghosts {
  readonly group = new THREE.Group();
  private readonly visions: Vision[] = [];
  private readonly beams: THREE.Mesh<THREE.CylinderGeometry, THREE.ShaderMaterial>[] = [];
  private readonly glass = new THREE.ShaderMaterial({
    vertexShader: VERTEX, fragmentShader: LIGHT, transparent: true, depthWrite: false, toneMapped: false,
    uniforms: { color: { value: new THREE.Color(COLORS.idea) }, time: { value: 0 } },
  });
  /** Drawn first, so that only the outside shows and not everything that's inside. It counts as see-through, or else it would also
   * hide the see-through things behind it. */
  private readonly shell = new THREE.MeshBasicMaterial({ colorWrite: false, transparent: true });

  constructor(private readonly models: Models) {}

  /** Puts these on the floor instead of the ones before. */
  set(ghosts: Ghost[], layout: Layout, floor: Floor): void {
    this.clear();
    for (const { id, node, part } of ghosts) {
      const [spot, real] = [layout.spots.get(node), floor.placed.get(node)];
      if (!spot || !real) continue;
      const isGate = part === "gate";
      const model = isGate ? modelOf(this.models, "gate") : real.model;
      // A machine that has no checks yet gets the gate where it would really stand.
      const isNew = isGate && !real.node.checks.length;
      const size = isGate ? 1 : SIZE;
      const under = isNew ? 0 : sizeOf(model).max.y;
      const stack = this.visions.filter((other) => other.root.userData.place === `${node} ${part}`).length;
      const y = isNew && !stack ? 0 : under + GAP + stack * (sizeOf(model).max.y * size + GAP);
      const root = new THREE.Group();
      root.userData.place = `${node} ${part}`;
      root.scale.setScalar(size);
      root.position.set(spot.x + (isGate ? GATE_X : 0), y, spot.z);
      for (const { near, at } of model.parts) {
        for (const [paint, order] of [[this.shell, 20], [this.glass, 21]] as const) {
          const mesh = new THREE.Mesh(near, paint);
          mesh.position.copy(at);
          mesh.renderOrder = order;
          root.add(mesh);
        }
      }
      this.group.add(root);
      const height = sizeOf(model).max.y * size;
      this.visions.push({ id, node, root, y, tall: height, box: new THREE.Box3() });
      if (y > 0) this.beam(root.position, under - 0.3, y + height * 0.5, isGate ? 0.7 : 1.5);
    }
  }

  private beam({ x, z }: THREE.Vector3, from: number, to: number, wide: number): void {
    const shape = new THREE.CylinderGeometry(wide, wide * 0.55, to - from, 40, 1, true);
    const paint = new THREE.ShaderMaterial({
      vertexShader: VERTEX, fragmentShader: BEAM, transparent: true, depthWrite: false, toneMapped: false, side: THREE.DoubleSide,
      uniforms: { color: this.glass.uniforms.color!, from: { value: from }, to: { value: to } },
    });
    const beam = new THREE.Mesh(shape, paint);
    beam.position.set(x, (from + to) / 2, z);
    beam.renderOrder = 19;
    this.beams.push(beam);
    this.group.add(beam);
  }

  /** `ambient` is 0 for people who asked their system for less motion. */
  update(dt: number, time: number, ambient: number): void {
    this.glass.uniforms.time!.value = time * ambient;
    this.visions.forEach(({ root, y, tall }, i) => {
      root.rotation.y += tall > 0 && root.scale.x < 1 ? dt * 0.35 * ambient : 0;
      root.position.y = y + (y > 0 ? Math.sin(time * 1.5 + i) * 0.1 * ambient : 0);
    });
  }

  /** Where their name plates go. */
  get tops(): { id: string; x: number; y: number; z: number }[] {
    return this.visions.map(({ id, root, y, tall }) => ({ id, x: root.position.x, y: y + tall + 0.45, z: root.position.z }));
  }

  /** How high it goes at this machine. 0 without any. */
  heightAt(node: string | null): number {
    return Math.max(0, ...this.visions.filter((vision) => vision.node === node).map(({ y, tall }) => y + tall));
  }

  /** The one under the mouse, and how far away that is. */
  pick(ray: THREE.Raycaster): { id: string; distance: number } | null {
    const hits = this.visions.flatMap(({ id, root, box }) => {
      const hit = ray.ray.intersectBox(box.setFromObject(root), new THREE.Vector3());
      return hit ? [{ id, distance: hit.distanceTo(ray.ray.origin) }] : [];
    });
    return hits.sort((a, b) => a.distance - b.distance)[0] ?? null;
  }

  private clear(): void {
    for (const { geometry, material } of this.beams) [geometry, material].forEach((thing) => thing.dispose());
    this.beams.length = this.visions.length = 0;
    // The shapes belong to the models.
    this.group.clear();
  }
}
