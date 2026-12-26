// The models that Blender made. The scripts that make them are in art/.
import * as THREE from "three";
import { GLTFLoader } from "three/addons/loaders/GLTFLoader.js";

/** A piece of a model that moves on its own, or is drawn in its own way. */
export interface Part {
  name: string;
  near: THREE.BufferGeometry;
  /** The same with fewer triangles, or null when it's too small to see from far away. */
  far: THREE.BufferGeometry | null;
  /** The middle that it turns around. */
  at: THREE.Vector3;
  /** Turns this many times as fast as the machine works. */
  turns: number;
  axis: "x" | "y" | "z";
  /** Goes up and down this far. */
  slides: number;
  look: "painted" | "glow" | "glass";
}

export interface Model {
  parts: Part[];
  /** Where the lamp goes, and where smoke comes out. */
  places: Map<string, THREE.Vector3>;
  paint: THREE.MeshStandardMaterial;
}

export type Models = Map<string, Model>;

/** Everything that was made in Blender. */
export interface Art {
  models: Models;
  grass: THREE.Texture;
  earth: THREE.Texture;
}

const FILES = import.meta.glob<string>("../models/*", { query: "?url", import: "default", eager: true });

export async function loadArt(): Promise<Art> {
  const names = Object.keys(FILES).flatMap((path) => /([^/]+)\.glb$/.exec(path)?.[1] ?? []);
  const [models, grass, earth] = await Promise.all([
    Promise.all(names.map(async (name) => [name, await loadModel(name)] as const)),
    picture("ground-grass", THREE.SRGBColorSpace),
    picture("ground-earth", THREE.SRGBColorSpace),
  ]);
  return { models: new Map(models), grass, earth };
}

/** A snapshot collects rows in the same way as an incremental table. */
const ALIKE: Record<string, string> = { snapshot: "incremental" };

export function modelOf(models: Models, name: string): Model {
  const model = models.get(ALIKE[name] ?? name);
  if (!model) throw new Error(`There's no model called "${name}" in world/src/models.`);
  return model;
}

/** The biggest piece of a model, for things that are only one piece. */
export const shapeOf = (model: Model): THREE.BufferGeometry => model.parts.find((p) => p.name === "body")!.near;

async function loadModel(name: string): Promise<Model> {
  const [shape, color, normal, orm] = await Promise.all([
    new GLTFLoader().loadAsync(address(`${name}.glb`)),
    picture(`${name}-color`, THREE.SRGBColorSpace),
    picture(`${name}-normal`),
    picture(`${name}-orm`),
  ]);
  const paint = new THREE.MeshStandardMaterial({
    map: color, normalMap: normal, aoMap: orm, roughnessMap: orm, metalnessMap: orm, roughness: 1, metalness: 1,
    // Bottoms that nobody sees aren't in the model, so shadows come from the other side.
    shadowSide: THREE.FrontSide,
  });
  // Textures from Blender are upside down for WebGL, and their bumps with them.
  paint.normalScale.y = -1;
  const [parts, places] = [[] as Part[], new Map<string, THREE.Vector3>()];
  for (const thing of shape.scene.children) {
    // The loader puts _ where Blender has a space.
    const part = thing.name.replaceAll("_", " ");
    if (part.startsWith("at ")) places.set(part.slice(3), thing.position.clone());
    if (!(thing instanceof THREE.Mesh) || part.endsWith("-far")) continue;
    const { turns = 0, axis = "y", slides = 0 } = thing.userData as Partial<Part>;
    const far = shape.scene.getObjectByName(`${thing.name}-far`);
    const look = part.startsWith("glow") ? "glow" : part.startsWith("glass") ? "glass" : "painted";
    parts.push({ name: part, near: thing.geometry, far: far instanceof THREE.Mesh ? far.geometry : null, at: thing.position.clone(), turns, axis, slides, look });
  }
  return { parts, places, paint };
}

function address(file: string): string {
  const url = FILES[`../models/${file}`];
  if (!url) throw new Error(`${file} is missing in world/src/models.`);
  return url;
}

async function picture(name: string, space: THREE.ColorSpace = THREE.NoColorSpace): Promise<THREE.Texture> {
  const answer = await fetch(address(`${name}.webp`));
  if (!answer.ok) throw new Error(`${name}.webp: ${answer.status}`);
  const texture = new THREE.Texture(await createImageBitmap(await answer.blob(), { colorSpaceConversion: "none", premultiplyAlpha: "none" }));
  texture.flipY = false;
  texture.colorSpace = space;
  texture.wrapS = texture.wrapT = THREE.RepeatWrapping;
  texture.anisotropy = 8;
  texture.needsUpdate = true;
  return texture;
}
