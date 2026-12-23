// The land around the factory.
import * as THREE from "three";
import { PAD, type Layout } from "../layout";
import { COLORS } from "./palette";
import { paint, part, seeded, solid } from "./shapes";

export function land(layout: Layout): THREE.Group {
  const group = new THREE.Group();
  const { bounds } = layout;
  const random = seeded(7);
  const centre = { x: (bounds.minX + bounds.maxX) / 2, z: (bounds.minZ + bounds.maxZ) / 2 };

  // Always reaches past the fog, however big the factory is.
  const size = Math.max(bounds.maxX - bounds.minX, bounds.maxZ - bounds.minZ) + 900;
  const ground = new THREE.Mesh(new THREE.PlaneGeometry(size, size, 160, 160).rotateX(-Math.PI / 2), new THREE.MeshStandardMaterial({ map: speckle(random, size), vertexColors: true, roughness: 1 }));
  ground.position.set(centre.x, 0, centre.z);
  ground.receiveShadow = true;
  shade(ground.geometry, layout, centre);
  group.add(ground);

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
  const plant = (geometry: THREE.BufferGeometry, points: [number, number][], size: [number, number], tint: number, solidThing = true) => {
    const mesh = new THREE.InstancedMesh(geometry, paint({ roughness: 0.95, metalness: 0, flatShading: solidThing }), Math.max(1, points.length));
    mesh.count = points.length;
    const [m, q, c] = [new THREE.Matrix4(), new THREE.Quaternion(), new THREE.Color()];
    points.forEach(([x, z], i) => {
      const s = size[0] + random() * (size[1] - size[0]);
      q.setFromAxisAngle(new THREE.Vector3(0, 1, 0), random() * Math.PI * 2);
      mesh.setMatrixAt(i, m.compose(new THREE.Vector3(x, 0, z), q, new THREE.Vector3(s, s * (0.85 + random() * 0.35), s)));
      mesh.setColorAt(i, c.setHSL(0.12 + random() * 0.06, 0.1, 1 - random() * tint));
    });
    mesh.castShadow = solidThing;
    mesh.receiveShadow = true;
    group.add(mesh);
  };

  const area = Math.min(3, (span.x * span.z) / 40000);
  plant(tuft(), scatter(Math.round(6500 * area), 0, 0.36), [0.55, 1.25], 0.22, false);
  plant(flower(), scatter(Math.round(420 * area), 0, 0.6), [0.7, 1.2], 0.15, false);
  plant(tree(), scatter(Math.round(150 * area), 12, 0.5), [0.9, 1.7], 0.3);
  plant(pine(), scatter(Math.round(110 * area), 14, 0.55), [0.9, 1.8], 0.3);
  plant(rock(), scatter(Math.round(70 * area), 0, 0.35), [0.35, 1.1], 0.3);
  return group;
}

export function releaseLand(group: THREE.Group): void {
  group.traverse((o) => {
    if (!(o instanceof THREE.Mesh)) return;
    const material = o.material as THREE.MeshStandardMaterial;
    o.geometry.dispose();
    material.map?.dispose();
    material.dispose();
    if (o instanceof THREE.InstancedMesh) o.dispose();
  });
  group.removeFromParent();
}

/** Tells whether something is already built at a place. */
function busyMap(layout: Layout): (x: number, z: number) => boolean {
  const cell = 1.5;
  const busy = new Set<string>();
  const mark = (x0: number, z0: number, x1: number, z1: number) => {
    for (let x = Math.floor(x0 / cell); x <= Math.floor(x1 / cell); x++) for (let z = Math.floor(z0 / cell); z <= Math.floor(z1 / cell); z++) busy.add(`${x},${z}`);
  };
  for (const { x, z } of layout.spots.values()) mark(x - 5, z - 5, x + 5, z + 5);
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

/** Worn earth where the factory stands, darker grass in patches further out. */
function shade(geometry: THREE.BufferGeometry, layout: Layout, centre: { x: number; z: number }): void {
  const position = geometry.getAttribute("position");
  const colors = new Float32Array(position.count * 3);
  const [grass, dark, dirt, mix] = [new THREE.Color(COLORS.grass), new THREE.Color(COLORS.grassDark), new THREE.Color(COLORS.dirt), new THREE.Color()];
  const spots = [...layout.spots.values()];
  for (let i = 0; i < position.count; i++) {
    const [x, z] = [position.getX(i) + centre.x, position.getZ(i) + centre.z];
    mix.copy(grass).lerp(dark, smooth(0.35, 0.7, noise(x * 0.03, z * 0.03)));
    let nearest = Math.max(0, Math.hypot(layout.pad.x - x, layout.pad.z - z) - PAD + 3);
    for (const s of spots) nearest = Math.min(nearest, Math.hypot(s.x - x, s.z - z));
    mix.lerp(dirt, (1 - smooth(4, 13, nearest + noise(x * 0.12, z * 0.12) * 5)) * 0.8);
    colors.set([mix.r, mix.g, mix.b], i * 3);
  }
  geometry.setAttribute("color", new THREE.BufferAttribute(colors, 3));
}

function speckle(random: () => number, size: number): THREE.CanvasTexture {
  const canvas = document.createElement("canvas");
  canvas.width = canvas.height = 512;
  const g = canvas.getContext("2d")!;
  g.fillStyle = "#f4f4f0";
  g.fillRect(0, 0, 512, 512);
  for (let i = 0; i < 15000; i++) {
    const shade = random() < 0.45 ? 60 : 255;
    g.fillStyle = `rgba(${shade},${shade},${shade * 0.8},${0.02 + random() * 0.07})`;
    const r = 0.5 + random() ** 3 * 5;
    g.beginPath();
    g.ellipse(random() * 512, random() * 512, r, r * (0.4 + random() * 0.6), random() * 3, 0, Math.PI * 2);
    g.fill();
  }
  const texture = new THREE.CanvasTexture(canvas);
  texture.wrapS = texture.wrapT = THREE.RepeatWrapping;
  texture.repeat.setScalar(size / 14);
  texture.colorSpace = THREE.SRGBColorSpace;
  texture.anisotropy = 8;
  return texture;
}

function tuft(): THREE.BufferGeometry {
  const blade = (turn: number, lean: number, h: number, color: number) => part(new THREE.ConeGeometry(0.06, h, 3, 1, true), color, { at: [Math.cos(turn) * 0.1, h / 2, Math.sin(turn) * 0.1], turn: [Math.sin(turn) * lean, 0, -Math.cos(turn) * lean] });
  return upright(solid(blade(0, 0.35, 0.5, 0x8c9a60), blade(1.3, 0.55, 0.36, 0x7d8c55), blade(2.5, 0.4, 0.42, 0x76854f), blade(4, 0.3, 0.58, 0x9ca568), blade(5.2, 0.5, 0.38, 0x86945a)));
}

function flower(): THREE.BufferGeometry {
  const stem = (x: number, z: number, h: number, color: number) => [
    part(new THREE.CylinderGeometry(0.018, 0.018, h, 4), 0x7d8c55, { at: [x, h / 2, z] }),
    part(new THREE.OctahedronGeometry(0.085, 0), color, { at: [x, h, z], scale: [1, 0.6, 1] }),
  ];
  return upright(solid(...stem(0, 0, 0.42, 0xf3ead0), ...stem(0.2, 0.12, 0.33, 0xe9c65a), ...stem(-0.14, 0.17, 0.37, 0xf3ead0)));
}

/** Thin plants are lit like the ground they stand on, or they turn into dark specks. */
function upright(geometry: THREE.BufferGeometry): THREE.BufferGeometry {
  const normal = geometry.getAttribute("normal");
  for (let i = 0; i < normal.count; i++) normal.setXYZ(i, 0, 1, 0);
  return geometry;
}

function tree(): THREE.BufferGeometry {
  const leaf = (x: number, y: number, z: number, r: number, color: number) => part(new THREE.IcosahedronGeometry(r, 1), color, { at: [x, y, z], scale: [1, 0.82, 1] });
  return solid(
    part(new THREE.CylinderGeometry(0.14, 0.24, 1.8, 7), 0x6e5338, { at: [0, 0.9, 0] }),
    leaf(0, 2.5, 0, 1.15, 0x6f8046),
    leaf(0.75, 2.05, 0.3, 0.75, 0x647541),
    leaf(-0.65, 2.15, -0.35, 0.8, 0x7c8c4f),
    leaf(0.1, 3.2, -0.2, 0.7, 0x8a9857),
  );
}

function pine(): THREE.BufferGeometry {
  return solid(
    part(new THREE.CylinderGeometry(0.12, 0.2, 1.2, 7), 0x5f4933, { at: [0, 0.6, 0] }),
    ...[[1.25, 1.7, 1.6, 0x4d6244], [0.98, 1.5, 2.6, 0x567049], [0.66, 1.4, 3.6, 0x64804f]].map(([r, h, y, color]) => part(new THREE.ConeGeometry(r!, h!, 8), color!, { at: [0, y!, 0] })),
  );
}

function rock(): THREE.BufferGeometry {
  return solid(
    part(new THREE.DodecahedronGeometry(0.9, 0), 0x99978b, { at: [0, 0.35, 0], scale: [1.2, 0.8, 1], turn: [0.3, 0.4, 0] }),
    part(new THREE.DodecahedronGeometry(0.5, 0), 0x86847a, { at: [0.95, 0.2, 0.35], turn: [0.6, 1, 0] }),
  );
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
