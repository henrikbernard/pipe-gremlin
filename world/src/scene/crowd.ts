// Many copies of one model. Only the ones in sight are drawn, and simpler ones when they're far away.
import * as THREE from "three";
import type { Model, Part } from "./assets";

/** From here on, nobody sees the difference. */
const FAR = 62;
/** Something this close to the edge of the picture can still throw a shadow into it. */
const ROUND = 8;

export interface Copy {
  x: number;
  z: number;
  /** Which way it looks, and how big it is. */
  turn?: number;
  size?: number;
  /** How far its moving parts have turned. */
  angle?: number;
  /** The colour of the light inside. */
  light?: THREE.Color;
  /** Makes its paint darker, or gives it another colour. Either all copies have one, or none. */
  tint?: THREE.Color;
}

interface Layer {
  part: Part;
  meshes: { near: THREE.InstancedMesh; far: THREE.InstancedMesh | null };
}

const UP = new THREE.Vector3(0, 1, 0);
const WHITE = new THREE.Color(1, 1, 1);

export class Crowd<T extends Copy = Copy> {
  readonly group = new THREE.Group();
  private readonly layers: Layer[];
  private readonly glow = new THREE.MeshBasicMaterial({ vertexColors: true, toneMapped: false });
  private readonly glass = new THREE.MeshStandardMaterial({ vertexColors: true, roughness: 0.06, metalness: 0, transparent: true, opacity: 0.32, depthWrite: false });
  private readonly m = new THREE.Matrix4();
  private readonly own = new THREE.Matrix4();
  private readonly q = new THREE.Quaternion();
  private readonly v = new THREE.Vector3();
  private readonly s = new THREE.Vector3();
  private readonly ball = new THREE.Sphere();
  /** Used to find out what's under the mouse. */
  private readonly solid: THREE.Mesh[];

  constructor(readonly model: Model, readonly copies: T[], shadows = true) {
    const many = Math.max(1, copies.length);
    const tinted = copies.some((c) => c.tint);
    const make = (geometry: THREE.BufferGeometry, look: Part["look"]) => {
      const mesh = new THREE.InstancedMesh(geometry, look === "painted" ? model.paint : this[look], many);
      mesh.instanceMatrix.setUsage(THREE.DynamicDrawUsage);
      if (look === "glow" || (look === "painted" && tinted)) mesh.instanceColor = new THREE.InstancedBufferAttribute(new Float32Array(many * 3), 3);
      mesh.castShadow = look === "painted" && shadows;
      mesh.receiveShadow = look === "painted";
      mesh.frustumCulled = false;
      this.group.add(mesh);
      return mesh;
    };
    this.layers = model.parts.map((part) => ({ part, meshes: { near: make(part.near, part.look), far: part.far && make(part.far, part.look) } }));
    this.solid = model.parts.map((part) => new THREE.Mesh(part.far ?? part.near));
  }

  /** Puts every copy that's in sight in its place. */
  update(sight: THREE.Frustum, eye: THREE.Vector3): void {
    const [near, far]: [T[], T[]] = [[], []];
    for (const copy of this.copies) {
      this.around(copy, ROUND);
      if (sight.intersectsSphere(this.ball)) (this.ball.center.distanceTo(eye) < FAR ? near : far).push(copy);
    }
    for (const { part, meshes } of this.layers) {
      for (const [mesh, copies] of [[meshes.near, near], [meshes.far, far]] as const) {
        if (!mesh) continue;
        copies.forEach((copy, i) => {
          mesh.setMatrixAt(i, this.placed(part, copy));
          if (mesh.instanceColor) mesh.setColorAt(i, (part.look === "glow" ? copy.light : copy.tint) ?? WHITE);
        });
        mesh.count = copies.length;
        mesh.visible = copies.length > 0;
        mesh.instanceMatrix.needsUpdate = true;
        if (mesh.instanceColor) mesh.instanceColor.needsUpdate = true;
      }
    }
  }

  private around({ x, z, size = 1 }: Copy, radius: number): THREE.Sphere {
    this.ball.center.set(x, 2 * size, z);
    this.ball.radius = radius * Math.max(1, size);
    return this.ball;
  }

  private placed({ at, axis, turns, slides }: Part, { x, z, angle = 0, turn = 0, size = 1 }: Copy): THREE.Matrix4 {
    if (turns) this.m[axis === "x" ? "makeRotationX" : axis === "y" ? "makeRotationY" : "makeRotationZ"](angle * turns);
    else this.m.identity();
    this.m.setPosition(at.x, at.y + (slides && (Math.sin(angle) * slides) / 2), at.z);
    this.own.compose(this.v.set(x, 0, z), this.q.setFromAxisAngle(UP, turn), this.s.setScalar(size));
    return this.m.premultiply(this.own);
  }

  /** The copy under the mouse, and how far away it is. */
  pick(ray: THREE.Raycaster): { copy: T; distance: number } | null {
    let best: { copy: T; distance: number } | null = null;
    for (const copy of this.copies) {
      if (!ray.ray.intersectsSphere(this.around(copy, 5))) continue;
      this.model.parts.forEach((part, i) => {
        const solid = this.solid[i]!;
        solid.matrixWorld.copy(this.placed(part, copy));
        const hit = ray.intersectObject(solid, false)[0];
        if (hit && hit.distance < (best?.distance ?? Infinity)) best = { copy, distance: hit.distance };
      });
    }
    return best;
  }

  /** The shapes and textures stay, because the next factory needs them again. */
  dispose(): void {
    for (const { meshes } of this.layers) [meshes.near, meshes.far].forEach((mesh) => mesh?.dispose());
    this.glow.dispose();
    this.glass.dispose();
    this.group.removeFromParent();
  }
}
