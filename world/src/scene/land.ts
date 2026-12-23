// The land around the factory.
import * as THREE from "three";
import { PAD, type Layout } from "../layout";
import { modelOf, shapeOf, type Art } from "./assets";
import { Crowd, type Copy } from "./crowd";
import { seeded } from "./random";

/** How much of the world the pictures of the ground cover. The same as SIDE in art/ground.py. */
const SIDE = 9;
/** Small plants come in squares this big. The ones out of sight aren't drawn. */
const FIELD = 40;
/** Beyond this, a blade of grass is smaller than a pixel. */
const GRASS = 105;

export class Land {
  readonly group = new THREE.Group();
  private readonly crowds: Crowd[] = [];
  private readonly fields: { mesh: THREE.InstancedMesh; middle: THREE.Vector3 }[] = [];
  private readonly owned: { dispose(): void }[] = [];

  constructor(layout: Layout, art: Art) {
    const { bounds } = layout;
    const random = seeded(7);
    const centre = { x: (bounds.minX + bounds.maxX) / 2, z: (bounds.minZ + bounds.maxZ) / 2 };
    this.group.add(this.ground(layout, art, centre));

    const taken = busyMap(layout);
    const span = { x: bounds.maxX - bounds.minX + 150, z: bounds.maxZ - bounds.minZ + 130 };
    const scatter = (count: number, margin: number, clump: number) => {
      const points: [number, number][] = [];
      for (let tries = 0; points.length < count && tries < count * 12; tries++) {
        const x = centre.x + (random() - 0.5) * span.x;
        const z = centre.z + (random() - 0.5) * span.z;
        const outside = Math.max(bounds.minX - margin - x, x - bounds.maxX - margin, bounds.minZ - margin - z, z - bounds.maxZ - margin);
        if (margin > 0 && outside < 0) continue;
        if (noise(x * 0.045 + 9, z * 0.045) < clump) continue;
        if (margin === 0 && taken(x, z)) continue;
        points.push([x, z]);
      }
      return points;
    };
    const plant = (name: string, points: [number, number][], [small, big]: [number, number], shade: number) => {
      const copies: Copy[] = points.map(([x, z]) => ({
        x, z, turn: random() * Math.PI * 2, size: small + random() * (big - small),
        // Some a little warmer, some a little darker.
        tint: new THREE.Color().setRGB(1 - random() * shade * 0.6, 1 - random() * shade, 1 - random() * shade * 1.3),
      }));
      const crowd = new Crowd(modelOf(art.models, name), copies);
      this.crowds.push(crowd);
      this.group.add(crowd.group);
    };
    const area = Math.min(3, (span.x * span.z) / 40000);
    this.sow(art, "tuft", scatter(Math.round(6500 * area), 0, 0.36), [0.6, 1.35], random);
    this.sow(art, "flower", scatter(Math.round(420 * area), 0, 0.6), [0.8, 1.3], random);
    plant("tree", scatter(Math.round(150 * area), 12, 0.5), [0.9, 1.7], 0.28);
    plant("pine", scatter(Math.round(110 * area), 14, 0.55), [0.9, 1.8], 0.25);
    plant("bush", scatter(Math.round(120 * area), 3, 0.48), [0.8, 1.6], 0.25);
    plant("rock", scatter(Math.round(70 * area), 0, 0.35), [0.35, 1.1], 0.18);
  }

  /** Grass, with bare earth wherever people and machines have been. */
  private ground(layout: Layout, art: Art, centre: { x: number; z: number }): THREE.Mesh {
    const { bounds } = layout;
    // Always reaches past the fog, however big the factory is.
    const size = Math.max(bounds.maxX - bounds.minX, bounds.maxZ - bounds.minZ) + 900;
    const { texture, corner, extent } = wornMap(layout);
    const material = new THREE.MeshStandardMaterial({ map: art.grass, roughness: 1, metalness: 0 });
    material.onBeforeCompile = (shader) => {
      Object.assign(shader.uniforms, { earth: { value: art.earth }, worn: { value: texture }, corner: { value: corner }, extent: { value: extent } });
      shader.vertexShader = shader.vertexShader
        .replace("#include <common>", "#include <common>\nvarying vec2 vPlace;")
        .replace("#include <begin_vertex>", "#include <begin_vertex>\nvPlace = (modelMatrix * vec4(position, 1.0)).xz;");
      shader.fragmentShader = shader.fragmentShader.replace("#include <common>", `#include <common>
        varying vec2 vPlace;
        uniform sampler2D earth, worn;
        uniform vec2 corner, extent;
        float spot(vec2 p) { return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453); }
        float patches(vec2 p) {
          vec2 i = floor(p), f = fract(p);
          f = f * f * (3.0 - 2.0 * f);
          return mix(mix(spot(i), spot(i + vec2(1.0, 0.0)), f.x), mix(spot(i + vec2(0.0, 1.0)), spot(i + vec2(1.0, 1.0)), f.x), f.y);
        }
        // Twice, in two sizes and directions, so that nobody sees it repeat.
        vec3 cover(sampler2D look, vec2 p) {
          return mix(texture2D(look, p).rgb, texture2D(look, mat2(0.8, 0.6, -0.6, 0.8) * p * 0.71).rgb, 0.5);
        }`).replace("#include <map_fragment>", `
        vec2 tile = vPlace / ${SIDE.toFixed(1)};
        vec3 green = cover(map, tile), bare = cover(earth, tile);
        float broad = patches(vPlace * 0.035) * 0.65 + patches(vPlace * 0.11) * 0.35;
        float fine = patches(vPlace * 0.7) * 0.6 + patches(vPlace * 2.3) * 0.4;
        float gone = texture2D(worn, (vPlace - corner) / extent).r + (fine - 0.5) * 0.42 + (broad - 0.5) * 0.35 - (green.g - 0.2) * 0.9;
        green *= mix(vec3(0.8, 0.86, 0.78), vec3(1.16, 1.08, 0.96), broad);
        bare *= mix(vec3(0.88), vec3(1.08), broad);
        diffuseColor.rgb *= mix(green, bare, smoothstep(0.4, 0.6, gone));`);
    };
    const mesh = new THREE.Mesh(new THREE.PlaneGeometry(size, size).rotateX(-Math.PI / 2), material);
    mesh.position.set(centre.x, 0, centre.z);
    mesh.receiveShadow = true;
    this.owned.push(texture, material, mesh.geometry);
    return mesh;
  }

  /** Lots of something small. */
  private sow(art: Art, name: string, points: [number, number][], [small, big]: [number, number], random: () => number): void {
    const model = modelOf(art.models, name);
    // Thin plants are lit like the ground they stand on, or they turn into dark specks.
    const shape = shapeOf(model).clone();
    const normal = shape.getAttribute("normal");
    for (let i = 0; i < normal.count; i++) normal.setXYZ(i, 0, 1, 0);
    const paint = new THREE.MeshStandardMaterial({ map: model.paint.map, roughness: 1, metalness: 0 });
    this.owned.push(shape, paint);
    const fields = new Map<string, [number, number][]>();
    for (const point of points) {
      const key = point.map((v) => Math.floor(v / FIELD)).join();
      fields.set(key, [...(fields.get(key) ?? []), point]);
    }
    const [m, q, c, up] = [new THREE.Matrix4(), new THREE.Quaternion(), new THREE.Color(), new THREE.Vector3(0, 1, 0)];
    for (const [key, spots] of fields) {
      const mesh = new THREE.InstancedMesh(shape, paint, spots.length);
      spots.forEach(([x, z], i) => {
        const s = small + random() * (big - small);
        q.setFromAxisAngle(up, random() * Math.PI * 2);
        mesh.setMatrixAt(i, m.compose(new THREE.Vector3(x, 0, z), q, new THREE.Vector3(s, s * (0.85 + random() * 0.35), s)));
        mesh.setColorAt(i, c.setHSL(0.12 + random() * 0.06, 0.12, 1 - random() * 0.2));
      });
      mesh.receiveShadow = true;
      mesh.computeBoundingSphere();
      const [i, j] = key.split(",").map(Number) as [number, number];
      this.fields.push({ mesh, middle: new THREE.Vector3((i + 0.5) * FIELD, 0, (j + 0.5) * FIELD) });
      this.group.add(mesh);
    }
  }

  update(sight: THREE.Frustum, eye: THREE.Vector3): void {
    for (const crowd of this.crowds) crowd.update(sight, eye);
    for (const { mesh, middle } of this.fields) mesh.visible = middle.distanceTo(eye) < GRASS + FIELD * 0.7;
  }

  dispose(): void {
    this.crowds.forEach((crowd) => crowd.dispose());
    this.fields.forEach(({ mesh }) => mesh.dispose());
    this.owned.forEach((thing) => thing.dispose());
    this.group.removeFromParent();
  }
}

/** Tells whether something is already built at a place. */
function busyMap(layout: Layout): (x: number, z: number) => boolean {
  const cell = 1.5;
  const busy = new Set<string>();
  const mark = (x0: number, z0: number, x1: number, z1: number) => {
    for (let x = Math.floor(x0 / cell); x <= Math.floor(x1 / cell); x++) for (let z = Math.floor(z0 / cell); z <= Math.floor(z1 / cell); z++) busy.add(`${x},${z}`);
  };
  for (const { x, z } of layout.spots.values()) mark(x - 5, z - 5, x + 5, z + 5);
  for (const { minX, maxX, minZ, maxZ } of layout.zones) mark(minX, minZ, maxX, maxZ);
  mark(layout.pad.x - PAD - 6, layout.pad.z - 2, layout.pad.x, layout.pad.z + 2);
  mark(layout.pad.x - PAD - 0.5, layout.pad.z - PAD - 0.5, layout.pad.x + PAD + 0.5, layout.pad.z + PAD + 0.5);
  for (const { points } of layout.belts) {
    points.slice(1).forEach(([bx, bz], i) => {
      const [ax, az] = points[i]!;
      mark(Math.min(ax, bx) - 1, Math.min(az, bz) - 1, Math.max(ax, bx) + 1, Math.max(az, bz) + 1);
    });
  }
  return (x, z) => busy.has(`${Math.floor(x / cell)},${Math.floor(z / cell)}`);
}

/** Where nothing grows any more: 1 around machines and along belts, 0 out in the field. */
function wornMap(layout: Layout): { texture: THREE.DataTexture; corner: THREE.Vector2; extent: THREE.Vector2 } {
  const edge = 20;
  const { minX, maxX, minZ, maxZ } = layout.bounds;
  const corner = new THREE.Vector2(minX - edge, minZ - edge);
  const extent = new THREE.Vector2(maxX - minX + 2 * edge, maxZ - minZ + 2 * edge);
  const cell = Math.max(0.8, extent.x / 1024, extent.y / 1024);
  const [w, d] = [Math.ceil(extent.x / cell), Math.ceil(extent.y / cell)];
  extent.set(w * cell, d * cell);
  const worn = new Uint8Array(w * d);
  /** Bare up to `near` from this box, and grown over again at `far`. */
  const wear = (x0: number, z0: number, x1: number, z1: number, near: number, far: number) => {
    const range = (from: number, to: number, start: number, end: number) => [Math.max(0, Math.floor((from - far - start) / cell)), Math.min(end - 1, Math.ceil((to + far - start) / cell))] as const;
    const [i0, i1] = range(x0, x1, corner.x, w);
    const [j0, j1] = range(z0, z1, corner.y, d);
    for (let j = j0; j <= j1; j++) {
      for (let i = i0; i <= i1; i++) {
        const [x, z] = [corner.x + (i + 0.5) * cell, corner.y + (j + 0.5) * cell];
        const away = Math.hypot(Math.max(x0 - x, 0, x - x1), Math.max(z0 - z, 0, z - z1));
        const much = Math.round(255 * (1 - smooth(near, far, away)));
        if (much > worn[j * w + i]!) worn[j * w + i] = much;
      }
    }
  };
  for (const { x, z } of layout.spots.values()) wear(x - 2.6, z - 2.6, x + 2.6, z + 2.6, 0.4, 5);
  wear(layout.pad.x - 3, layout.pad.z - 3, layout.pad.x + 3, layout.pad.z + 3, PAD - 2, PAD + 2.5);
  for (const { points } of layout.belts) {
    points.slice(1).forEach(([bx, bz], i) => {
      const [ax, az] = points[i]!;
      wear(Math.min(ax, bx), Math.min(az, bz), Math.max(ax, bx), Math.max(az, bz), 0.4, 2.6);
    });
  }
  const texture = new THREE.DataTexture(worn, w, d, THREE.RedFormat);
  texture.magFilter = texture.minFilter = THREE.LinearFilter;
  // Rows of single bytes don't have to be a multiple of four long.
  texture.unpackAlignment = 1;
  texture.needsUpdate = true;
  return { texture, corner, extent };
}

const smooth = (a: number, b: number, v: number) => {
  const t = Math.min(1, Math.max(0, (v - a) / (b - a)));
  return t * t * (3 - 2 * t);
};

function noise(x: number, z: number): number {
  const corner = (i: number, j: number) => {
    const n = Math.sin(i * 127.1 + j * 311.7) * 43758.5453;
    return n - Math.floor(n);
  };
  const [i, j] = [Math.floor(x), Math.floor(z)];
  const [u, v] = [smooth(0, 1, x - i), smooth(0, 1, z - j)];
  const mix = (a: number, b: number, t: number) => a + (b - a) * t;
  return mix(mix(corner(i, j), corner(i + 1, j), u), mix(corner(i, j + 1), corner(i + 1, j + 1), u), v);
}
