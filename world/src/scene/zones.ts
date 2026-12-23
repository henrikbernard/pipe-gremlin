// Chalk lines around the machines of one schema, with its name in front.
import * as THREE from "three";
import type { Zone } from "../layout";
import { COLORS } from "./palette";

const LINE = 0.16;
const LETTERS = 3;
const FONT = '600 150px "Barlow Condensed"';

export class Zones {
  readonly group = new THREE.Group();
  private readonly owned: { dispose(): void }[] = [];

  constructor(zones: Zone[]) {
    const chalk = this.keep(new THREE.MeshBasicMaterial({ color: COLORS.chalk, transparent: true, opacity: 0.5, depthWrite: false }));
    const flat = this.keep(new THREE.PlaneGeometry(1, 1).rotateX(-Math.PI / 2));
    const strip = (x: number, z: number, wide: number, deep: number) => {
      const mesh = new THREE.Mesh(flat, chalk);
      mesh.scale.set(wide, 1, deep);
      mesh.position.set(x, 0.035, z);
      this.group.add(mesh);
    };
    for (const { name, minX, maxX, minZ, maxZ } of zones) {
      const [x, z, wide, deep] = [(minX + maxX) / 2, (minZ + maxZ) / 2, maxX - minX, maxZ - minZ];
      for (const side of [-1, 1]) {
        strip(x, z + (side * deep) / 2, wide + LINE, LINE);
        strip(x + (side * wide) / 2, z, LINE, deep - LINE);
      }
      this.write(name, minX + 0.4, maxZ - 0.3);
    }
  }

  /** Flat on the ground, with the lower left corner here. */
  private write(name: string, x: number, z: number): void {
    const canvas = document.createElement("canvas");
    const pen = canvas.getContext("2d")!;
    pen.font = FONT;
    canvas.width = Math.min(2048, Math.ceil(pen.measureText(name).width) + 16);
    canvas.height = 190;
    const picture = this.keep(new THREE.CanvasTexture(canvas));
    picture.anisotropy = 8;
    const draw = () => {
      pen.clearRect(0, 0, canvas.width, canvas.height);
      pen.font = FONT;
      pen.fillStyle = "#fff";
      pen.textBaseline = "alphabetic";
      pen.fillText(name, 8, 140, canvas.width - 16);
      picture.needsUpdate = true;
    };
    draw();
    // The page can still be busy with getting the letters.
    void document.fonts.load(FONT).then(draw, () => {});
    const paint = this.keep(new THREE.MeshBasicMaterial({ color: COLORS.chalk, map: picture, transparent: true, opacity: 0.78, depthWrite: false }));
    const [deep, wide] = [LETTERS, (LETTERS * canvas.width) / canvas.height];
    const mesh = new THREE.Mesh(this.keep(new THREE.PlaneGeometry(wide, deep).rotateX(-Math.PI / 2)), paint);
    mesh.position.set(x + wide / 2, 0.04, z - deep / 2);
    this.group.add(mesh);
  }

  private keep<T extends { dispose(): void }>(thing: T): T {
    this.owned.push(thing);
    return thing;
  }

  dispose(): void {
    this.owned.forEach((thing) => thing.dispose());
  }
}
