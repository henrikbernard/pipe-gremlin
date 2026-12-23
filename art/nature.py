"""What grows and lies around the factory, and what travels on its belts."""

from __future__ import annotations

import math
import random
from collections.abc import Callable

import bmesh
from mathutils import Matrix, Vector, noise

from kit import Model, blank, wrap_ball, wrap_box


def lump(m: Model, r: float, at: tuple[float, float, float], mat: str, rough: float = 0.1, detail: int = 2, squash: float = 0.85, **more) -> None:
    """A ball of leaves."""
    bm = blank()
    bmesh.ops.create_icosphere(bm, subdivisions=detail, radius=r)
    for v in bm.verts:
        way = v.co.normalized()
        v.co += way * (noise.noise(way * 2.1 + Vector(at) * 3) + 0.5 * noise.noise(way * 5 + Vector(at))) * rough * r * 2
        v.co.y *= squash
    wrap_ball(bm)
    m.add(bm, mat, Matrix.Translation(at), **more)


def sprigs(m: Model, count: int, r: float, at: tuple[float, float, float], mat: str, dice: random.Random, size: float = 0.3, squash: float = 0.85) -> None:
    """Leaves on top of it, like scales, so that it doesn't look like a balloon."""
    for _ in range(count):
        way = Vector((dice.gauss(0, 1), dice.gauss(0.2, 0.9), dice.gauss(0, 1))).normalized()
        middle = Vector(at) + Vector((way.x, way.y * squash, way.z)) * r * dice.uniform(0.96, 1.03)
        # Mostly downwards, the way leaves hang.
        down = Vector((dice.gauss(0, 0.5), -1, dice.gauss(0, 0.5)))
        along = (down - way * down.dot(way)).normalized()
        side = way.cross(along)
        long, wide = size * dice.uniform(0.7, 1.2), size * dice.uniform(0.34, 0.46)
        bm = blank()
        spots = [(-0.5, 0, -0.06), (-0.1, -1, 0.02), (0.3, -0.7, 0.1), (0.62, 0, 0.2), (0.3, 0.7, 0.1), (-0.1, 1, 0.02)]
        ring = [bm.verts.new(middle + along * a * long + side * b * wide + way * c * long) for a, b, c in spots]
        ridge = bm.verts.new(middle + along * 0.12 * long + way * 0.16 * long)
        for i in range(6):
            bm.faces.new((ring[i], ring[(i + 1) % 6], ridge))
        bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
        if sum((f.normal.dot(way) for f in bm.faces), 0.0) < 0:
            bmesh.ops.reverse_faces(bm, faces=bm.faces)
        wrap_box(bm)
        m.add(bm, mat, Matrix(), like=f"sprig {dice.randrange(9)}")


def tree(m: Model) -> int:
    dice = random.Random(3)
    m.lathe([(0.36, -0.05), (0.24, 0.16), (0.18, 0.6), (0.15, 1.3), (0.11, 2.1)], (0, 0, 0), "bark", sides=9)
    for a in (0.4, 2.3, 4.4):
        m.pipe([(math.cos(a) * 0.12, 0.12, math.sin(a) * 0.12), (math.cos(a) * 0.5, -0.06, math.sin(a) * 0.5)], 0.075, "bark", sides=5, caps=False)
    m.pipe([(0, 1.1, 0), (0.42, 1.65, 0.16), (0.7, 2.0, 0.26)], 0.065, "bark", bend=0.2, sides=6, caps=False)
    m.pipe([(0, 1.3, 0), (-0.4, 1.8, -0.2), (-0.62, 2.1, -0.3)], 0.06, "bark", bend=0.2, sides=6, caps=False)
    for x, y, z, r in ((0, 2.6, 0, 1.02), (0.82, 2.2, 0.35, 0.68), (-0.75, 2.3, -0.32, 0.72), (0.12, 3.35, -0.12, 0.66), (-0.3, 2.15, 0.72, 0.56), (0.35, 2.25, -0.75, 0.55)):
        lump(m, r, (x, y, z), "leaves below")
        sprigs(m, round(135 * r * r), r * 1.02, (x, y, z), "leaves", dice, size=0.33)
    return 512


def bush(m: Model) -> int:
    dice = random.Random(5)
    for x, y, z, r in ((0, 0.34, 0, 0.5), (0.44, 0.22, 0.14, 0.34), (-0.4, 0.24, -0.1, 0.36), (0.05, 0.2, 0.42, 0.3)):
        lump(m, r, (x, y, z), "bush below")
        sprigs(m, round(170 * r * r), r, (x, y, z), "bush", dice, size=0.24)
    return 256


def pine(m: Model) -> int:
    m.lathe([(0.3, -0.05), (0.2, 0.14), (0.15, 0.7), (0.05, 3.6)], (0, 0, 0), "bark", sides=8)
    dice = random.Random(8)
    for r, h, y in ((1.24, 1.35, 0.75), (1.04, 1.25, 1.4), (0.82, 1.15, 2.05), (0.58, 1.0, 2.7), (0.36, 0.95, 3.3)):
        skirt(m, r, h, y, round(7 + r * 5), dice)
    return 512


def skirt(m: Model, r: float, h: float, y: float, branches: int, dice: random.Random) -> None:
    """One floor of a pine, with branches that hang down at their ends."""
    bm = blank()
    top, under = bm.verts.new((0, h, 0)), bm.verts.new((0, h * 0.3, 0))
    middle, edge = [], []
    first = dice.uniform(0, math.tau)
    for i in range(branches * 2):
        a = first + i * math.pi / branches
        tip = i % 2 == 0
        out = r * (dice.uniform(0.9, 1.1) if tip else 0.66)
        middle.append(bm.verts.new((math.cos(a) * r * (0.5 if tip else 0.4), h * (0.42 if tip else 0.36), math.sin(a) * r * (0.5 if tip else 0.4))))
        edge.append(bm.verts.new((math.cos(a) * out, dice.uniform(-0.1, 0.02) if tip else h * 0.14, math.sin(a) * out)))
    for i in range(branches * 2):
        k = (i + 1) % (branches * 2)
        bm.faces.new((top, middle[k], middle[i]))
        bm.faces.new((middle[i], middle[k], edge[k], edge[i]))
        bm.faces.new((under, edge[i], edge[k]))
    bmesh.ops.triangulate(bm, faces=bm.faces)
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    wrap_ball(bm)
    m.add(bm, "needles", Matrix.Translation((0, y, 0)))


def boulder(m: Model, size: tuple[float, float, float], at: tuple[float, float, float], seed: int, mat: str = "stone", points: int = 16, bevel: float = 0.045, **more) -> None:
    """Hewn, not cast."""
    dice = random.Random(seed)
    bm = blank()
    for i in range(points):
        # Evenly spread over a ball, and then a bit less evenly.
        up, turn = 1 - 2 * (i + 0.5) / points, i * 2.399963 + dice.uniform(-0.35, 0.35)
        flat = math.sqrt(1 - up * up)
        far = dice.uniform(0.82, 1.08)
        bm.verts.new((math.cos(turn) * flat * size[0] * far, up * size[1] * far, math.sin(turn) * flat * size[2] * far))
    hull = bmesh.ops.convex_hull(bm, input=bm.verts)
    loose = {g for g in hull["geom_interior"] + hull["geom_unused"] if isinstance(g, bmesh.types.BMVert)}
    bmesh.ops.delete(bm, geom=list(loose), context="VERTS")
    if bevel:
        bmesh.ops.bevel(bm, geom=list(bm.edges), offset=bevel, segments=1, affect="EDGES", profile=0.5, clamp_overlap=True)
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    wrap_ball(bm)
    m.add(bm, mat, Matrix.Translation(at), **more)


def rock(m: Model) -> int:
    boulder(m, (1.05, 0.72, 0.85), (0, 0.3, 0), 4, points=18)
    boulder(m, (0.5, 0.42, 0.46), (1.02, 0.18, 0.4), 9)
    boulder(m, (0.3, 0.22, 0.28), (-0.9, 0.08, 0.62), 12, points=12)
    return 512


def tuft(m: Model) -> int:
    dice = random.Random(2)
    for i in range(8):
        a, lean, h = i * 2.4 + dice.uniform(-0.3, 0.3), dice.uniform(0.25, 0.75), dice.uniform(0.3, 0.58)
        blade(m, (math.cos(a) * 0.09, 0, math.sin(a) * 0.09), a, lean, h, 0.035, "grass")
    return 64


def blade(m: Model, at: tuple[float, float, float], a: float, lean: float, h: float, wide: float, mat: str) -> None:
    out, side = Vector((math.cos(a), 0, math.sin(a))), Vector((-math.sin(a), 0, math.cos(a)))
    root = Vector(at)
    middle, tip = root + out * lean * h * 0.35 + Vector((0, h * 0.62, 0)), root + out * lean * h + Vector((0, h, 0))
    bm = blank()
    for front in (True, False):
        line = [bm.verts.new(p) for p in (root - side * wide, root + side * wide, middle + side * wide * 0.8, tip, middle - side * wide * 0.8)]
        for face in ((0, 1, 2, 4), (4, 2, 3)):
            bm.faces.new([line[i] for i in (face if front else face[::-1])])
    wrap_box(bm)
    m.add(bm, mat, Matrix())


def flower(m: Model) -> int:
    for x, z, h, a in ((0, 0, 0.42, 0.3), (0.2, 0.12, 0.32, 1.4), (-0.14, 0.17, 0.36, 2.6), (0.06, -0.18, 0.28, 4.0)):
        blade(m, (x, 0, z), a, 0.12, h, 0.016, "stem")
        blade(m, (x, 0, z), a + 2, 0.9, h * 0.5, 0.035, "stem")
        top = (x + math.cos(a) * 0.12 * h, h, z + math.sin(a) * 0.12 * h)
        petals = [(math.cos(i * math.tau / 10) * (0.1 if i % 2 else 0.062), math.sin(i * math.tau / 10) * (0.1 if i % 2 else 0.062)) for i in range(10)]
        bm = blank()
        middle = bm.verts.new((0, 0, 0))
        edge = [bm.verts.new((px, 0.022, -pz)) for px, pz in petals]
        for i in range(10):
            bm.faces.new((middle, edge[i], edge[(i + 1) % 10]))
        wrap_box(bm)
        m.add(bm, "petal", Matrix.Translation(top), like="petals")
        m.lathe([(0.036, 0.005), (0.022, 0.03), (0, 0.034)], top, "pollen", sides=5, like="pollen")
    return 128


def ore(m: Model) -> int:
    """A row of data. Pale, because it gets the colour of its table."""
    boulder(m, (0.235, 0.2, 0.225), (0, 0, 0), 21, mat="ore", points=12, bevel=0)
    return 128


MODELS: dict[str, Callable[[Model], int | None]] = {"tree": tree, "pine": pine, "bush": bush, "rock": rock, "tuft": tuft, "flower": flower, "ore": ore}
