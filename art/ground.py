"""What you walk on: a square of grass and one of bare earth, that both go on without a seam.

They're photographed straight from above, with everything near an edge once more at the other side.
"""

from __future__ import annotations

import math
import random
from pathlib import Path

import bmesh
import bpy
import numpy as np

from surfaces import linear

#: How much of the world one picture covers. world/src/scene/land.ts has to know, too.
SIDE = 9.0


def waves(rng: np.random.Generator, n: int, cells: int, octaves: int) -> np.ndarray:
    """Noise that goes on at the other side. Between 0 and 1."""
    total, weight = np.zeros((n, n)), 0.0
    for o in range(octaves):
        size = cells * 2**o
        corner = rng.random((size, size))
        at = np.arange(n) / n * size
        i, f = at.astype(int), at % 1
        f = f * f * (3 - 2 * f)
        k = (i + 1) % size
        low = corner[np.ix_(i, i)] * (1 - f)[None, :] + corner[np.ix_(i, k)] * f[None, :]
        high = corner[np.ix_(k, i)] * (1 - f)[None, :] + corner[np.ix_(k, k)] * f[None, :]
        total += (low * (1 - f)[:, None] + high * f[:, None]) * 0.5**o
        weight += 0.5**o
    return total / weight


def soil(name: str, height: np.ndarray, colors: np.ndarray) -> None:
    n = height.shape[0]
    # A bit further than the picture, so that the light at its edges is right as well.
    steps = np.arange(-6, n + 7)
    x, y = np.meshgrid((steps / n - 0.5) * SIDE, (steps / n - 0.5) * SIDE)
    wrap, side = steps % n, len(steps)
    z = height[np.ix_(wrap, wrap)]
    corners = np.stack([x, y, z], -1).reshape(-1, 3)
    i = (np.arange(side - 1)[:, None] * side + np.arange(side - 1)[None, :]).ravel()
    faces = np.stack([i, i + 1, i + side + 1, i + side], -1)
    mesh = bpy.data.meshes.new(name)
    mesh.from_pydata(corners.tolist(), [], faces.tolist())
    layer = mesh.color_attributes.new("Color", "FLOAT_COLOR", "POINT")
    rgba = np.concatenate([colors[np.ix_(wrap, wrap)].reshape(-1, 3), np.ones((side**2, 1))], -1)
    layer.data.foreach_set("color", rgba.astype(np.float32).ravel())
    mesh.shade_smooth()
    mesh.materials.append(colored())
    bpy.context.collection.objects.link(bpy.data.objects.new(name, mesh))


def colored() -> bpy.types.Material:
    made = bpy.data.materials.get("colored")
    if not made:
        made = bpy.data.materials.new("colored")
        tree = made.node_tree
        color = tree.nodes.new("ShaderNodeVertexColor")
        color.layer_name = "Color"
        shader = next(n for n in tree.nodes if n.type == "BSDF_PRINCIPLED")
        shader.inputs["Roughness"].default_value = 1
        shader.inputs["Specular IOR Level"].default_value = 0
        tree.links.new(color.outputs[0], shader.inputs["Base Color"])
    return made


class Heap:
    """Lots of small things, in one mesh."""

    def __init__(self) -> None:
        self.spots: list[tuple[float, float, float]] = []
        self.faces: list[tuple[int, ...]] = []
        self.colors: list[tuple[float, float, float, float]] = []

    def put(self, spots: list[tuple[float, float, float]], faces: list[tuple[int, ...]], colors: list[tuple[float, float, float]], reach: float) -> None:
        """Again at the other side, when it sticks out."""
        x, y = spots[0][0], spots[0][1]
        half = SIDE / 2
        for dx in (-SIDE, 0, SIDE):
            for dy in (-SIDE, 0, SIDE):
                if abs(x + dx) > half + reach or abs(y + dy) > half + reach:
                    continue
                first = len(self.spots)
                self.spots += [(a + dx, b + dy, c) for a, b, c in spots]
                self.faces += [tuple(first + i for i in f) for f in faces]
                self.colors += [(*c, 1.0) for c in colors]

    def done(self, name: str) -> None:
        mesh = bpy.data.meshes.new(name)
        mesh.from_pydata(self.spots, [], self.faces)
        layer = mesh.color_attributes.new("Color", "FLOAT_COLOR", "POINT")
        layer.data.foreach_set("color", np.array(self.colors, dtype=np.float32).ravel())
        mesh.materials.append(colored())
        bpy.context.collection.objects.link(bpy.data.objects.new(name, mesh))


def blend(a: int, b: int, t: float) -> tuple[float, float, float]:
    t = max(0.0, min(1.0, t))
    return tuple(p + (q - p) * t for p, q in zip(linear(a), linear(b)))


def fields(a: int, b: int, t: np.ndarray) -> np.ndarray:
    return np.array(linear(a))[None, None] + (np.array(linear(b)) - np.array(linear(a)))[None, None] * np.clip(t, 0, 1)[..., None]


def grass(dice: random.Random, rng: np.random.Generator) -> None:
    n = 200
    hills = waves(rng, n, 5, 4)
    soil("ground", hills * 0.12, fields(0x5D6239, 0x767848, hills * 1.6 - 0.3))
    clumps, tints = waves(rng, n, 7, 2), waves(rng, n, 4, 3)
    heap = Heap()
    for _ in range(26000):
        x, y = dice.uniform(-0.5, 0.5) * SIDE, dice.uniform(-0.5, 0.5) * SIDE
        i, j = int((y / SIDE + 0.5) * n) % n, int((x / SIDE + 0.5) * n) % n
        if dice.random() > 0.35 + clumps[i, j] * 0.9:
            continue
        a, long, wide = dice.uniform(0, math.tau), dice.uniform(0.12, 0.3) * (0.7 + 0.6 * clumps[i, j]), dice.uniform(0.012, 0.02)
        dx, dy = math.cos(a), math.sin(a)
        lift = hills[i, j] * 0.12
        spots = [(x - dy * wide, y + dx * wide, lift), (x + dy * wide, y - dx * wide, lift)]
        for t, w, h in ((0.4, 0.95, 0.75), (0.75, 0.65, 1.0)):
            spots += [(x + dx * long * t - dy * wide * w, y + dy * long * t + dx * wide * w, lift + long * 0.5 * h), (x + dx * long * t + dy * wide * w, y + dy * long * t - dx * wide * w, lift + long * 0.5 * h)]
        spots.append((x + dx * long, y + dy * long, lift + long * 0.42))
        tint = tints[i, j] + dice.uniform(-0.25, 0.25)
        root, tip = blend(0x646A3C, 0x7B7C4A, tint), blend(0x868956, 0x9E9A66, tint)
        heap.put(spots, [(0, 1, 3, 2), (2, 3, 5, 4), (4, 5, 6)], [root, root, *[tuple((p + q) / 2 for p, q in zip(root, tip))] * 2, *[tip] * 3], 0.35)
    heap.done("blades")
    pebbles(dice, 60, 0.02, 0.05, (0x8F8A72, 0xA9A48C), hills, 0.12)


def earth(dice: random.Random, rng: np.random.Generator) -> None:
    n = 420
    hills, grain, damp = waves(rng, n, 5, 5), waves(rng, n, 48, 3), waves(rng, n, 3, 4)
    soil("ground", hills * 0.2 + grain * 0.022, fields(0x7E6C48, 0xA8946A, damp * 1.3 - 0.15 + (grain - 0.5) * 0.5))
    pebbles(dice, 420, 0.014, 0.05, (0x8A7F67, 0xB5AB91), hills, 0.2)
    pebbles(dice, 34, 0.06, 0.12, (0x938A74, 0xB0A78F), hills, 0.2)
    heap = Heap()
    # Some straw.
    for _ in range(130):
        x, y, a = dice.uniform(-0.5, 0.5) * SIDE, dice.uniform(-0.5, 0.5) * SIDE, dice.uniform(0, math.tau)
        i, j = int((y / SIDE + 0.5) * n) % n, int((x / SIDE + 0.5) * n) % n
        long, z = dice.uniform(0.08, 0.2), hills[i, j] * 0.2 + 0.035
        dx, dy, w = math.cos(a) * long, math.sin(a) * long, 0.007
        color = blend(0x9A8A52, 0xC2B077, dice.random())
        heap.put([(x - dy / long * w, y + dx / long * w, z), (x + dy / long * w, y - dx / long * w, z), (x + dx, y + dy, z + 0.01)], [(0, 1, 2)], [color] * 3, 0.25)
    heap.done("straw")


def pebbles(dice: random.Random, count: int, small: float, big: float, colors: tuple[int, int], hills: np.ndarray, high: float) -> None:
    heap, n = Heap(), hills.shape[0]
    ball = bmesh.new()
    bmesh.ops.create_icosphere(ball, subdivisions=2, radius=1)
    spots, faces = [tuple(v.co) for v in ball.verts], [tuple(v.index for v in f.verts) for f in ball.faces]
    ball.free()
    for _ in range(count):
        x, y, r = dice.uniform(-0.5, 0.5) * SIDE, dice.uniform(-0.5, 0.5) * SIDE, small + (big - small) * dice.random() ** 2
        i, j = int((y / SIDE + 0.5) * n) % n, int((x / SIDE + 0.5) * n) % n
        a, wide, z = dice.uniform(0, math.tau), dice.uniform(0.6, 1), hills[i, j] * high
        color = blend(*colors, dice.random())
        turned = [(x + (px * math.cos(a) - py * wide * math.sin(a)) * r, y + (px * math.sin(a) + py * wide * math.cos(a)) * r, z + pz * r * 0.6) for px, py, pz in spots]
        heap.put(turned, faces, [color] * len(spots), big * 1.2)
    heap.done("pebbles")


def picture(name: str, folder: Path, draft: bool) -> None:
    rng = np.random.default_rng(4)
    (grass if name == "grass" else earth)(random.Random(6), rng)
    scene = bpy.context.scene
    # Light from everywhere, and only a little more from where the sun is.
    scene.world = bpy.data.worlds.new("sky")
    background = next(n for n in scene.world.node_tree.nodes if n.type == "BACKGROUND")
    background.inputs["Color"].default_value = (1, 1, 1, 1)
    background.inputs["Strength"].default_value = 0.85
    sun = bpy.data.objects.new("sun", bpy.data.lights.new("sun", "SUN"))
    sun.data.energy, sun.data.angle = 0.9, 0.35
    sun.rotation_euler = (0, -0.61, 0.63)
    bpy.context.collection.objects.link(sun)
    camera = bpy.data.objects.new("camera", bpy.data.cameras.new("camera"))
    camera.data.type, camera.data.ortho_scale = "ORTHO", SIDE
    camera.location = (0, 0, 20)
    bpy.context.collection.objects.link(camera)
    scene.camera = camera
    scene.render.resolution_x = scene.render.resolution_y = 1024
    scene.cycles.samples = 16 if draft else 96
    scene.cycles.use_denoising = True
    scene.view_settings.view_transform = "Standard"
    scene.render.image_settings.file_format = "WEBP"
    scene.render.image_settings.quality = 84
    scene.render.filepath = str(folder / f"ground-{name}.webp")
    bpy.ops.render.render(write_still=True)


PICTURES = ("grass", "earth")
