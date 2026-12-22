// You, and the gremlin.
import * as THREE from "three";
import { COLORS as C } from "./palette";
import { ball, box, paint, part, ring, solid, tube } from "./shapes";

const HALF = Math.PI / 2;

export class Walker {
  readonly group = new THREE.Group();
  readonly position = this.group.position;
  readonly velocity = new THREE.Vector3();
  protected readonly body = new THREE.Group();
  protected step = 0;
  private limbs: { mesh: THREE.Mesh; phase: number; reach: number }[] = [];
  /** Shows only where something stands in front, so nobody gets lost behind a machine. */
  private readonly outline: THREE.MeshBasicMaterial;

  constructor(private readonly stride: number, private readonly bounce: number, color: number) {
    this.group.add(this.body);
    this.outline = new THREE.MeshBasicMaterial({
      color, transparent: true, opacity: 0.6, fog: false, depthWrite: false, depthFunc: THREE.GreaterDepth,
      // Every pixel once, however many body parts overlap there.
      stencilWrite: true, stencilRef: 1, stencilFunc: THREE.NotEqualStencilFunc, stencilZPass: THREE.ReplaceStencilOp,
    });
  }

  protected mesh(geometry: THREE.BufferGeometry, at: [number, number, number] = [0, 0, 0]): THREE.Mesh<THREE.BufferGeometry, THREE.MeshStandardMaterial> {
    const mesh = new THREE.Mesh(geometry, paint({ roughness: 0.7, metalness: 0.02 }));
    mesh.castShadow = mesh.receiveShadow = true;
    mesh.position.set(...at);
    // Drawn after the outline below, so the outline never covers the character itself.
    mesh.renderOrder = 2;
    mesh.material.transparent = true;
    const outline = new THREE.Mesh(geometry, this.outline);
    outline.renderOrder = 1;
    mesh.add(outline);
    this.body.add(mesh);
    return mesh;
  }

  /** A limb hangs from its top and swings while walking. */
  protected limb(geometry: THREE.BufferGeometry, at: [number, number, number], phase: number, reach: number): THREE.Mesh {
    const mesh = this.mesh(geometry, at);
    this.limbs.push({ mesh, phase, reach });
    return mesh;
  }

  animate(dt: number, time: number): void {
    const speed = Math.hypot(this.velocity.x, this.velocity.z);
    if (speed > 0.3) {
      const wanted = Math.atan2(this.velocity.x, this.velocity.z);
      const turn = Math.atan2(Math.sin(wanted - this.group.rotation.y), Math.cos(wanted - this.group.rotation.y));
      this.group.rotation.y += turn * Math.min(1, dt * 14);
    }
    this.step += speed * dt * this.stride;
    const swing = Math.min(1, speed / 4);
    for (const { mesh, phase, reach } of this.limbs) mesh.rotation.x = Math.sin(this.step + phase) * reach * swing;
    const breathe = Math.sin(time * 2.2) * 0.012 * (1 - swing);
    this.body.position.y = Math.abs(Math.sin(this.step)) * this.bounce * swing;
    this.body.scale.set(1, 1 + breathe, 1);
    this.body.rotation.x = swing * 0.1;
  }

  /** Turns to look at a place while standing still. */
  face(x: number, z: number, dt: number): void {
    const wanted = Math.atan2(x - this.position.x, z - this.position.z);
    const turn = Math.atan2(Math.sin(wanted - this.group.rotation.y), Math.cos(wanted - this.group.rotation.y));
    this.group.rotation.y += turn * Math.min(1, dt * 7);
  }
}

export class Engineer extends Walker {
  constructor() {
    super(1.75, 0.09, 0xffa269);
    const hip = 0.85;
    this.mesh(
      solid(
        part(box(0.72, 0.8, 0.46, 0.16), C.hiVis, { at: [0, hip + 0.42, 0] }),
        part(box(0.75, 0.11, 0.49, 0.05), C.cream, { at: [0, hip + 0.3, 0] }),
        part(box(0.75, 0.11, 0.49, 0.05), C.cream, { at: [0, hip + 0.55, 0] }),
        part(box(0.58, 0.68, 0.32, 0.1), C.steelDark, { at: [0, hip + 0.5, -0.36] }),
        part(tube(0.1, 0.1, 0.5, 10), C.brass, { at: [0.2, hip + 0.62, -0.5] }),
        part(ball(0.31), C.skin, { at: [0, hip + 1.1, 0.02] }),
        part(new THREE.SphereGeometry(0.37, 18, 9, 0, Math.PI * 2, 0, HALF), 0xf4f1e6, { at: [0, hip + 1.17, 0] }),
        part(tube(0.45, 0.45, 0.05, 20), 0xf4f1e6, { at: [0, hip + 1.17, 0.06] }),
        part(box(0.09, 0.1, 0.74, 0.03), C.hiVis, { at: [0, hip + 1.51, 0] }),
        ...[-0.11, 0.11].map((x) => part(ball(0.045, 8), C.rubber, { at: [x, hip + 1.07, 0.31] })),
      ),
    );
    for (const side of [-1, 1]) {
      const leg = solid(part(box(0.28, 0.62, 0.3, 0.09), C.slate, { at: [0, -0.3, 0] }), part(box(0.32, 0.24, 0.46, 0.08), C.rubber, { at: [0, -0.72, 0.06] }));
      this.limb(leg, [side * 0.19, hip, 0], side > 0 ? 0 : Math.PI, 0.85);
      const arm = solid(part(box(0.22, 0.6, 0.24, 0.09), C.hiVis, { at: [0, -0.24, 0] }), part(ball(0.13, 10), C.steelDark, { at: [0, -0.6, 0.02] }));
      this.limb(arm, [side * 0.48, hip + 0.74, 0], side > 0 ? Math.PI : 0, 0.75);
    }
    this.group.scale.setScalar(1.12);
  }
}

export class Gremlin extends Walker {
  private readonly ears: THREE.Mesh[] = [];
  private readonly lids: THREE.Mesh[] = [];
  private readonly tool: THREE.Mesh;
  /** Hops up and down to get your attention. */
  excited = false;

  constructor() {
    super(2.9, 0.2, 0xc79bea);
    this.mesh(
      solid(
        part(ball(0.42), C.gremlin, { at: [0, 0.6, 0], scale: [1, 0.95, 0.88] }),
        part(ball(0.34), 0xc9a3dd, { at: [0, 0.56, 0.14], scale: [0.85, 0.85, 0.8] }),
        part(box(0.86, 0.13, 0.78, 0.05), C.steelDark, { at: [0, 0.42, 0.01] }),
        part(box(0.2, 0.17, 0.1, 0.03), C.brass, { at: [0, 0.42, 0.4] }),
        part(ball(0.5), C.gremlin, { at: [0, 1.22, 0.06], scale: [1.16, 0.88, 0.95] }),
        part(ball(0.13, 10), C.gremlinDark, { at: [0, 1.14, 0.56], scale: [1, 0.8, 1] }),
        part(box(0.42, 0.045, 0.05, 0.02), C.rubber, { at: [0, 0.95, 0.47] }),
        ...[-0.12, 0.12].map((x) => part(new THREE.ConeGeometry(0.045, 0.11, 6), 0xfaf6e8, { at: [x, 0.98, 0.5] })),
        ...[-1, 1].flatMap((s) => [
          part(ball(0.19), C.eye, { at: [s * 0.23, 1.32, 0.42], scale: [1, 1.1, 0.6] }),
          part(ball(0.085, 10), C.rubber, { at: [s * 0.21, 1.32, 0.535], scale: [0.8, 1.25, 0.5] }),
          part(ring(0.17, 0.05), C.brass, { at: [s * 0.2, 1.6, 0.3], turn: [-0.75, 0, 0] }),
          part(tube(0.15, 0.15, 0.05, 16), 0x9fd8e0, { at: [s * 0.2, 1.6, 0.3], turn: [HALF - 0.75, 0, 0] }),
        ]),
        part(ring(0.4, 0.05), C.steelDark, { at: [0, 1.5, 0.05], turn: [HALF, 0, 0], scale: [1.14, 0.93, 1] }),
        part(new THREE.ConeGeometry(0.1, 0.55, 8), C.gremlinDark, { at: [0, 0.42, -0.5], turn: [-1.9, 0, 0] }),
      ),
    );
    for (const side of [-1, 1]) {
      const ear = solid(
        part(new THREE.ConeGeometry(0.25, 0.95, 12), C.gremlin, { at: [side * 0.44, 0.1, 0], turn: [0, 0, side * -1.3], scale: [1, 1, 0.36] }),
        part(new THREE.ConeGeometry(0.15, 0.7, 12), 0xd9a8c8, { at: [side * 0.4, 0.09, 0.06], turn: [0, 0, side * -1.3], scale: [1, 1, 0.3] }),
      );
      this.ears.push(this.mesh(ear, [side * 0.46, 1.28, 0]));
      this.lids.push(this.mesh(part(ball(0.205), C.gremlinDark, { scale: [1, 1.1, 0.62] }), [side * 0.23, 1.32, 0.425]));
      this.limb(solid(part(box(0.2, 0.26, 0.2, 0.07), C.gremlin, { at: [0, -0.1, 0] }), part(box(0.28, 0.16, 0.42, 0.07), C.rubber, { at: [0, -0.24, 0.08] })), [side * 0.2, 0.32, 0], side > 0 ? 0 : Math.PI, 0.9);
      const arm = this.limb(solid(part(box(0.14, 0.44, 0.14, 0.06), C.gremlin, { at: [0, -0.18, 0] }), part(ball(0.1, 8), C.gremlinDark, { at: [0, -0.42, 0] })), [side * 0.42, 0.8, 0.02], side > 0 ? Math.PI : 0, 0.8);
      arm.rotation.z = side * 0.35;
    }
    const wrench = solid(part(box(0.09, 0.75, 0.06, 0.02), C.steel, { at: [0, 0.2, 0] }), part(ring(0.13, 0.05, Math.PI * 1.5), C.steel, { at: [0, 0.68, 0], turn: [0, 0, 2.35] }));
    this.tool = this.mesh(wrench, [0.62, 0.5, 0.12]);
    this.group.scale.setScalar(0.98);
  }

  override animate(dt: number, time: number): void {
    super.animate(dt, time);
    this.ears.forEach((ear, i) => {
      const side = i === 0 ? -1 : 1;
      ear.rotation.z = side * (Math.sin(time * 2.6) * 0.05 + (this.excited ? Math.sin(time * 16) * 0.2 : 0) - Math.min(0.35, this.velocity.length() * 0.035));
    });
    const blink = time % 3.7 < 0.13 || (time % 9.1 > 4 && time % 9.1 < 4.12);
    this.lids.forEach((lid) => (lid.visible = blink));
    this.tool.rotation.z = this.excited ? Math.sin(time * 13) * 0.5 - 0.3 : -0.25;
    if (this.excited && this.velocity.length() < 0.5) this.body.position.y = Math.abs(Math.sin(time * 7)) * 0.42;
  }
}
