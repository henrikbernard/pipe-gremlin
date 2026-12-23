// Soft things that always face you: the glow around a lamp, and smoke.
import * as THREE from "three";

const VERTEX = `
  attribute vec4 spot;
  attribute vec4 tone;
  uniform float pull;
  varying vec2 at;
  varying vec4 color;
  varying float seed;
  #include <fog_pars_vertex>
  void main() {
    at = position.xy;
    color = tone;
    seed = float(gl_InstanceID);
    vec4 mvPosition = modelViewMatrix * vec4(spot.xyz, 1.0);
    mvPosition.xy += position.xy * spot.w;
    mvPosition.z += pull;
    gl_Position = projectionMatrix * mvPosition;
    #include <fog_vertex>
  }`;

const GLOW = `
  varying vec2 at;
  varying vec4 color;
  void main() {
    float near = max(0.0, 1.0 - length(at));
    float light = near * near * near * color.a;
    // Partly added, partly laid over: added light alone disappears on a sunny floor.
    gl_FragColor = vec4(color.rgb * light, light * 0.65);
    #include <colorspace_fragment>
  }`;

const SMOKE = `
  varying vec2 at;
  varying vec4 color;
  varying float seed;
  #include <fog_pars_fragment>
  float hash(vec2 p) { return fract(sin(dot(p, vec2(127.1, 311.7)) + seed * 7.13) * 43758.5453); }
  float noise(vec2 p) {
    vec2 i = floor(p), f = fract(p);
    f = f * f * (3.0 - 2.0 * f);
    return mix(mix(hash(i), hash(i + vec2(1.0, 0.0)), f.x), mix(hash(i + vec2(0.0, 1.0)), hash(i + vec2(1.0, 1.0)), f.x), f.y);
  }
  void main() {
    float lumps = noise(at * 2.6 + 9.0) * 0.6 + noise(at * 6.0 + 3.0) * 0.4;
    float r = length(at) + (lumps - 0.5) * 0.55;
    float thick = 1.0 - smoothstep(0.45, 0.98, r);
    if (thick * color.a < 0.01) discard;
    // Lit from where the sun is, as if it were round.
    float sun = dot(normalize(vec3(at + (lumps - 0.5) * 0.6, 0.75)), normalize(vec3(-0.55, 0.75, 0.4)));
    gl_FragColor = vec4(color.rgb * mix(0.62, 1.12, smoothstep(-0.2, 0.95, sun)), thick * color.a);
    #include <tonemapping_fragment>
    #include <colorspace_fragment>
    #include <fog_fragment>
  }`;

export class Sprites {
  readonly mesh: THREE.Mesh<THREE.InstancedBufferGeometry, THREE.ShaderMaterial>;
  private readonly spots: THREE.InstancedBufferAttribute;
  private readonly tones: THREE.InstancedBufferAttribute;

  constructor(readonly count: number, kind: "glow" | "smoke") {
    const geometry = new THREE.InstancedBufferGeometry();
    geometry.setAttribute("position", new THREE.Float32BufferAttribute([-1, -1, 0, 1, -1, 0, 1, 1, 0, -1, 1, 0], 3));
    geometry.setIndex([0, 1, 2, 0, 2, 3]);
    geometry.instanceCount = count;
    this.spots = new THREE.InstancedBufferAttribute(new Float32Array(Math.max(1, count) * 4), 4);
    this.tones = new THREE.InstancedBufferAttribute(new Float32Array(Math.max(1, count) * 4), 4);
    geometry.setAttribute("spot", this.spots);
    geometry.setAttribute("tone", this.tones);
    const smoke = kind === "smoke";
    this.mesh = new THREE.Mesh(geometry, new THREE.ShaderMaterial({
      vertexShader: VERTEX, fragmentShader: smoke ? SMOKE : GLOW, transparent: true, depthWrite: false, fog: smoke, toneMapped: smoke,
      uniforms: { ...(smoke ? THREE.UniformsUtils.clone(THREE.UniformsLib.fog) : {}), pull: { value: smoke ? 0 : 0.5 } },
      ...(smoke ? {} : { blending: THREE.CustomBlending, blendSrc: THREE.OneFactor, blendDst: THREE.OneMinusSrcAlphaFactor }),
    }));
    this.mesh.frustumCulled = false;
    this.mesh.visible = count > 0;
    // After the machines and the glass on them.
    this.mesh.renderOrder = 3;
  }

  put(i: number, x: number, y: number, z: number, size: number): void {
    this.spots.setXYZW(i, x, y, z, size);
    this.spots.needsUpdate = true;
  }

  resize(i: number, size: number): void {
    this.spots.setW(i, size);
    this.spots.needsUpdate = true;
  }

  paint(i: number, { r, g, b }: THREE.Color, strength: number): void {
    this.tones.setXYZW(i, r, g, b, strength);
    this.tones.needsUpdate = true;
  }

  dispose(): void {
    this.mesh.geometry.dispose();
    this.mesh.material.dispose();
    this.mesh.removeFromParent();
  }
}

interface Puff {
  life: number;
  long: number;
  size: number;
  strength: number;
  color: THREE.Color;
  at: THREE.Vector3;
  speed: THREE.Vector3;
}

/** Puffs of smoke that grow, drift and fade. When there are too many, the oldest makes room. */
export class Smoke {
  readonly sprites: Sprites;
  private readonly puffs: Puff[];
  private next = 0;

  constructor(count: number) {
    this.sprites = new Sprites(count, "smoke");
    this.puffs = Array.from({ length: count }, () => ({ life: 1, long: 1, size: 0, strength: 0, color: new THREE.Color(), at: new THREE.Vector3(), speed: new THREE.Vector3() }));
  }

  /** `long` is how many seconds it lasts. */
  puff(at: [number, number, number], speed: [number, number, number], size: number, long: number, color: number, strength = 0.7): void {
    const puff = this.puffs[this.next++ % this.puffs.length]!;
    puff.at.set(...at);
    puff.speed.set(...speed);
    puff.color.setHex(color);
    Object.assign(puff, { life: 0, long, size, strength });
  }

  /** `drag` slows them down. */
  update(dt: number, drag = 0): void {
    this.puffs.forEach((puff, i) => {
      if (puff.life >= 1) return this.sprites.resize(i, 0);
      puff.life = Math.min(1, puff.life + dt / puff.long);
      puff.at.addScaledVector(puff.speed, dt);
      puff.speed.multiplyScalar(Math.exp(-dt * drag));
      const { life, at } = puff;
      this.sprites.put(i, at.x, at.y, at.z, puff.size * (0.35 + 0.9 * Math.sqrt(life)));
      this.sprites.paint(i, puff.color, puff.strength * Math.min(1, life * 9) * (1 - life) ** 1.3);
    });
  }

  dispose(): void {
    this.sprites.dispose();
  }
}
