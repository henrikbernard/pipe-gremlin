// You, and the gremlin.
import * as THREE from "three";
import { modelOf, type Models } from "./assets";

/** What hangs on what. Everything else hangs on the body. */
const HANGS: Record<string, string> = {
  "hand left": "arm left", "hand right": "arm right",
  "shin left": "leg left", "shin right": "leg right",
  "ear left": "head", "ear right": "head", lids: "head",
  tool: "hand right",
};
const STILL = new THREE.Object3D();

export class Walker {
  readonly group = new THREE.Group();
  readonly position = this.group.position;
  readonly velocity = new THREE.Vector3();
  protected readonly body = new THREE.Group();
  protected step = 0;
  /** 0 while standing still, 1 while running. */
  protected swing = 0;
  private readonly limbs = new Map<string, THREE.Object3D>();

  constructor(models: Models, name: string, private readonly stride: number, private readonly bounce: number, color: number) {
    const model = modelOf(models, name);
    this.group.add(this.body);
    // Drawn after the outline below, so the outline never covers the character itself.
    const paint = Object.assign(model.paint.clone(), { transparent: true });
    // Shows only where something stands in front, so nobody gets lost behind a machine.
    const outline = new THREE.MeshBasicMaterial({
      color, transparent: true, opacity: 0.6, fog: false, depthWrite: false, depthFunc: THREE.GreaterDepth,
      // Every pixel once, however many body parts overlap there.
      stencilWrite: true, stencilRef: 1, stencilFunc: THREE.NotEqualStencilFunc, stencilZPass: THREE.ReplaceStencilOp,
    });
    for (const part of model.parts) {
      const mesh = new THREE.Mesh(part.near, paint);
      mesh.castShadow = mesh.receiveShadow = true;
      mesh.renderOrder = 2;
      const behind = new THREE.Mesh(part.near, outline);
      behind.renderOrder = 1;
      mesh.add(behind);
      this.limbs.set(part.name, mesh);
    }
    for (const part of model.parts) {
      const holder = model.parts.find((p) => p.name === HANGS[part.name]);
      const mesh = this.limb(part.name);
      mesh.position.copy(part.at);
      if (holder) mesh.position.sub(holder.at);
      (holder ? this.limb(holder.name) : this.body).add(mesh);
    }
  }

  protected limb(name: string): THREE.Object3D {
    return this.limbs.get(name) ?? STILL;
  }

  animate(dt: number, time: number): void {
    const speed = Math.hypot(this.velocity.x, this.velocity.z);
    if (speed > 0.3) this.turnTo(Math.atan2(this.velocity.x, this.velocity.z), dt * 14);
    this.step += speed * dt * this.stride;
    this.swing = Math.min(1, speed / 4);
    const { step, swing } = this;
    for (const [side, phase] of [["left", 0], ["right", Math.PI]] as const) {
      this.limb(`leg ${side}`).rotation.x = Math.sin(step + phase) * 0.8 * swing;
      // The knee bends while the leg comes forward.
      this.limb(`shin ${side}`).rotation.x = Math.max(0, -Math.cos(step + phase)) * 1.1 * swing;
      this.limb(`arm ${side}`).rotation.x = Math.sin(step + phase + Math.PI) * 0.75 * swing;
      this.limb(`hand ${side}`).rotation.x = -0.14 - (0.55 + Math.max(0, Math.sin(step + phase)) * 0.4) * swing;
    }
    const breathe = Math.sin(time * 2.2) * 0.012 * (1 - swing);
    this.body.position.y = Math.abs(Math.sin(step)) * this.bounce * swing;
    this.body.scale.set(1, 1 + breathe, 1);
    this.body.rotation.x = swing * 0.1;
    const head = this.limb("head");
    head.rotation.x = -swing * 0.06;
    head.rotation.y = Math.sin(time * 0.7) * Math.sin(time * 0.31) * 0.35 * (1 - swing);
  }

  /** Turns to look at a place while standing still. */
  face(x: number, z: number, dt: number): void {
    this.turnTo(Math.atan2(x - this.position.x, z - this.position.z), dt * 7);
  }

  private turnTo(wanted: number, much: number): void {
    const now = this.group.rotation.y;
    this.group.rotation.y += Math.atan2(Math.sin(wanted - now), Math.cos(wanted - now)) * Math.min(1, much);
  }
}

export class Engineer extends Walker {
  constructor(models: Models) {
    super(models, "engineer", 1.75, 0.09, 0xffa269);
    this.group.scale.setScalar(1.12);
  }
}

export class Gremlin extends Walker {
  /** Hops up and down to get your attention. */
  excited = false;

  constructor(models: Models) {
    super(models, "gremlin", 2.9, 0.2, 0xc79bea);
    this.group.scale.setScalar(1.12);
  }

  override animate(dt: number, time: number): void {
    super.animate(dt, time);
    const { excited, swing } = this;
    const hurry = Math.min(0.4, this.velocity.length() * 0.035);
    for (const [name, side] of [["ear left", 1], ["ear right", -1]] as const) {
      const ear = this.limb(name);
      ear.rotation.z = side * (Math.sin(time * 2.6) * 0.05 + (excited ? Math.sin(time * 16) * 0.16 : 0) - hurry * 0.4);
      // They fly behind it when it runs.
      ear.rotation.y = side * hurry * 1.6;
    }
    this.limb("lids").visible = time % 3.7 < 0.13 || (time % 9.1 > 4 && time % 9.1 < 4.12);
    this.limb("tail").rotation.y = Math.sin(time * (excited ? 11 : 2.4)) * (excited ? 0.5 : 0.28);
    const [arm, hand, tool] = [this.limb("arm right"), this.limb("hand right"), this.limb("tool")];
    tool.rotation.x = 1.1;
    arm.rotation.z = 0;
    if (excited) {
      // It waves with whatever it has in its hand.
      arm.rotation.set(-2.5, 0, -0.35 + Math.sin(time * 13) * 0.25);
      hand.rotation.x = -0.3 + Math.sin(time * 13 + 1) * 0.3;
      if (swing < 0.1) this.body.position.y = Math.abs(Math.sin(time * 7)) * 0.42;
    }
  }
}
