// The little map in the corner. Click it to go somewhere.
import { PAD } from "../layout";
import type { World } from "../world";
import { COLORS, LAMPS } from "../scene/palette";
import { h } from "./dom";

const css = (color: number) => `#${color.toString(16).padStart(6, "0")}`;

export function miniMap(world: World, onChoose: (id: string) => void): HTMLElement {
  const [width, height] = [230, 150];
  const canvas = h("canvas", { class: "map", role: "img", "aria-label": "Map of the factory. Press / to find a machine by name.", title: "Click to go there" });
  const ratio = Math.min(devicePixelRatio, 2);
  canvas.width = width * ratio;
  canvas.height = height * ratio;
  const g = canvas.getContext("2d")!;
  let view = { scale: 1, x: 0, z: 0 };

  const draw = () => {
    const place = world.overview();
    if (!place) return;
    const { minX, maxX, minZ, maxZ } = place.bounds;
    const pad = 9;
    const scale = Math.min(width / (maxX - minX + pad * 2), height / (maxZ - minZ + pad * 2), 3);
    view = { scale, x: width / 2 - ((minX + maxX) / 2) * scale, z: height / 2 - ((minZ + maxZ) / 2) * scale };
    g.setTransform(ratio, 0, 0, ratio, 0, 0);
    g.clearRect(0, 0, width, height);
    g.setTransform(ratio * scale, 0, 0, ratio * scale, ratio * view.x, ratio * view.z);
    g.strokeStyle = "#8d9386";
    g.lineWidth = Math.max(0.5, 0.9 / scale);
    g.beginPath();
    for (const { points } of place.belts) points.forEach(([x, z], i) => g[i ? "lineTo" : "moveTo"](x, z));
    g.stroke();
    const size = Math.max(4.4, 5 / scale);
    for (const { x, z, health, changes, idea } of place.nodes) {
      g.fillStyle = health === "idle" ? "#c9ccbf" : css(LAMPS[health]);
      g.fillRect(x - size / 2, z - size / 2, size, size);
      if (!changes && !idea) continue;
      // What a release changes in production, or what the gremlin would change here.
      const ring = size + 4.5 / scale;
      g.strokeStyle = css(idea ? COLORS.idea : LAMPS.working);
      g.lineWidth = 1.6 / scale;
      g.strokeRect(x - ring / 2, z - ring / 2, ring, ring);
    }
    g.beginPath();
    g.arc(place.pad.x, place.pad.z, Math.max(PAD * 0.8, 6.5 / scale), 0, Math.PI * 2);
    g.lineWidth = Math.max(1.2, 2.2 / scale);
    g.strokeStyle = place.pad.health === "idle" ? "#c9ccbf" : css(LAMPS[place.pad.health]);
    g.stroke();
    const dot = (x: number, z: number, r: number, color: string) => {
      g.beginPath();
      g.arc(x, z, r / scale, 0, Math.PI * 2);
      g.fillStyle = color;
      g.fill();
      g.lineWidth = 1.5 / scale;
      g.strokeStyle = "#1d2320";
      g.stroke();
    };
    dot(place.gremlin.x, place.gremlin.z, 3.4, "#b277dd");
    dot(place.you.x, place.you.z, 4.4, "#ff7a33");
  };
  setInterval(draw, 120);

  canvas.addEventListener("click", (e) => {
    const place = world.overview();
    if (!place) return;
    const [x, z] = [(e.offsetX - view.x) / view.scale, (e.offsetY - view.z) / view.scale];
    const nearest = [place.pad, ...place.nodes].reduce((a, b) => (Math.hypot(b.x - x, b.z - z) < Math.hypot(a.x - x, a.z - z) ? b : a));
    onChoose(nearest.id);
  });
  return canvas;
}
