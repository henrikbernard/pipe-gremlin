// Small helpers to build one solid mesh out of simple, coloured parts.
import * as THREE from "three";
import { RoundedBoxGeometry } from "three/addons/geometries/RoundedBoxGeometry.js";
import { mergeGeometries } from "three/addons/utils/BufferGeometryUtils.js";

interface Pose {
  at?: [number, number, number];
  turn?: [number, number, number];
  scale?: [number, number, number];
}

export function part(geometry: THREE.BufferGeometry, color: number, { at = [0, 0, 0], turn = [0, 0, 0], scale = [1, 1, 1] }: Pose = {}): THREE.BufferGeometry {
  const flat = geometry.index ? geometry.toNonIndexed() : geometry.clone();
  for (const name of Object.keys(flat.attributes)) if (name !== "position" && name !== "normal") flat.deleteAttribute(name);
  flat.applyMatrix4(new THREE.Matrix4().compose(new THREE.Vector3(...at), new THREE.Quaternion().setFromEuler(new THREE.Euler(...turn)), new THREE.Vector3(...scale)));
  const { r, g, b } = new THREE.Color(color);
  const count = flat.getAttribute("position").count;
  const colors = new Float32Array(count * 3);
  for (let i = 0; i < count; i++) colors.set([r, g, b], i * 3);
  flat.setAttribute("color", new THREE.BufferAttribute(colors, 3));
  return flat;
}

export function solid(...parts: THREE.BufferGeometry[]): THREE.BufferGeometry {
  const merged = mergeGeometries(parts);
  parts.forEach((p) => p.dispose());
  return merged;
}

export const box = (w: number, h: number, d: number, r = 0.08) => new RoundedBoxGeometry(w, h, d, 2, Math.min(r, w / 2.01, h / 2.01, d / 2.01));
export const tube = (top: number, bottom: number, h: number, sides = 20) => new THREE.CylinderGeometry(top, bottom, h, sides);
export const ball = (r: number, detail = 14) => new THREE.SphereGeometry(r, detail, Math.ceil(detail * 0.7));
export const ring = (r: number, thick: number, arc = Math.PI * 2) => new THREE.TorusGeometry(r, thick, 8, 28, arc);

export function gear(radius: number, teeth: number, height: number): THREE.BufferGeometry {
  const shape = new THREE.Shape();
  const step = (Math.PI * 2) / teeth;
  for (let i = 0; i < teeth; i++) {
    for (const [offset, r] of [[0, 0.8], [0.22, 0.8], [0.32, 1], [0.68, 1], [0.78, 0.8]] as const) {
      const a = (i + offset) * step;
      shape[i === 0 && offset === 0 ? "moveTo" : "lineTo"](Math.cos(a) * radius * r, Math.sin(a) * radius * r);
    }
  }
  const hole = new THREE.Path();
  hole.absarc(0, 0, radius * 0.28, 0, Math.PI * 2, true);
  shape.holes.push(hole);
  const geometry = new THREE.ExtrudeGeometry(shape, { depth: height, bevelEnabled: true, bevelSize: 0.03, bevelThickness: 0.03, bevelSegments: 1, curveSegments: 10 });
  return geometry.rotateX(-Math.PI / 2);
}

/** The same numbers every time, so a project always looks the same. */
export function seeded(seed: number): () => number {
  let s = seed >>> 0;
  return () => {
    s = (s + 0x6d2b79f5) >>> 0;
    let t = Math.imul(s ^ (s >>> 15), 1 | s);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

export const paint = (options: THREE.MeshStandardMaterialParameters = {}) =>
  new THREE.MeshStandardMaterial({ vertexColors: true, roughness: 0.62, metalness: 0.12, ...options });
