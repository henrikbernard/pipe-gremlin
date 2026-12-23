"""Builds solid things out of simple parts.

Everything is measured like in the world: x to the right, y up and z towards you.
"""

from __future__ import annotations

import math
from collections import defaultdict
from collections.abc import Iterable, Iterator, Sequence
from contextlib import contextmanager
from dataclasses import dataclass, field

import bmesh
import bpy
from mathutils import Euler, Matrix, Vector
from mathutils.bvhtree import BVHTree

Point = tuple[float, float, float]
Flat = tuple[float, float]

QUARTER = math.pi / 2
#: Blender has z up and y away from you.
TO_BLENDER = Matrix(((1, 0, 0, 0), (0, 0, -1, 0), (0, 1, 0, 0), (0, 0, 0, 1)))
#: Turns something that stands up so that it lies along another axis.
ALONG = {"x": (0.0, 0.0, -QUARTER), "y": (0.0, 0.0, 0.0), "z": (QUARTER, 0.0, 0.0)}


def pose(at: Point = (0, 0, 0), turn: Point = (0, 0, 0)) -> Matrix:
    # The same order as in three.js: around z first, then y, then x.
    return Matrix.Translation(at) @ Euler(turn, "ZYX").to_matrix().to_4x4()


@dataclass
class Node:
    """What moves on its own, or is drawn in its own way."""

    name: str
    pivot: Vector
    extras: dict[str, object] = field(default_factory=dict)


class Skin:
    """The outside of something soft, to put other things on."""

    def __init__(self, tree: BVHTree) -> None:
        self.tree = tree

    def front(self, x: float, y: float, out: float = 0) -> Point:
        """Where it is at this x and y, seen from the front."""
        hit = self.tree.ray_cast(Vector((x, y, 9)), Vector((0, 0, -1)))[0]
        return (x, y, (hit.z if hit else 0.0) + out)

    def around(self, y: float, out: float = 0, rise: float = 0, start: float = 0, end: float = math.tau, steps: int = 28) -> list[Point]:
        """A line around it, like a belt. It starts at the right, and is `rise` higher at the front than at the back."""
        line = []
        for i in range(steps + 1):
            a = start + (end - start) * i / steps
            way = Vector((math.cos(a), 0, math.sin(a)))
            high = y + rise * way.z
            hit = self.tree.ray_cast(Vector((0, high, 0)) + way * 9, -way)[0]
            line.append(tuple((hit or Vector((0, high, 0))) + way * out))
        return line


class Model:
    """Something in the making. Parts belong to "body" unless they're made inside `node()`."""

    def __init__(self, name: str) -> None:
        self.name = name
        self.nodes = [Node("body", Vector())]
        self.anchors: dict[str, Point] = {}
        self.materials: list[str] = []
        #: Whether there's also a simpler one for far away.
        self.crowd = True
        self.bm = bmesh.new()
        layers = self.bm.faces.layers.int
        #: Which node a face belongs to, which part, and the how manieth face of that part it is.
        self.of_node, self.of_part, self.of_index = (layers.new(n) for n in ("node", "part", "index"))
        self.uv = self.bm.loops.layers.uv.new("UVMap")
        #: Parts with the same key look the same, so they share their place in the texture.
        self.keys: list[str] = []
        self._node = 0
        self._frame = Matrix()

    # Where parts go

    @contextmanager
    def node(self, name: str, at: Point = (0, 0, 0), **extras: object) -> Iterator[None]:
        """Parts in here turn around `at`, and are measured from there."""
        before = self._node
        with self.at(*at):
            self._node = next((i for i, n in enumerate(self.nodes) if n.name == name), len(self.nodes))
            if self._node == len(self.nodes):
                # Without anything that moves, there's no need for a middle of its own.
                self.nodes.append(Node(name, self._frame.to_translation() if extras else Vector(), dict(extras)))
            yield
        self._node = before

    @contextmanager
    def at(self, x: float = 0, y: float = 0, z: float = 0, turn: Point = (0, 0, 0)) -> Iterator[None]:
        before = self._frame
        self._frame = before @ pose((x, y, z), turn)
        yield
        self._frame = before

    def anchor(self, name: str, at: Point) -> None:
        """A place that the world needs to know, such as where the lamp goes."""
        self.anchors[name] = tuple(self._frame @ Vector(at))

    def add(self, bm: bmesh.types.BMesh, mat: str, matrix: Matrix, like: str = "", dense: float = 1) -> None:
        if mat not in self.materials:
            self.materials.append(mat)
        bm.transform(self._frame @ matrix)
        if dense != 1:
            for face in bm.faces:
                for loop in face.loops:
                    loop[bm.loops.layers.uv.active].uv *= dense
        mesh = bpy.data.meshes.new("part")
        bm.to_mesh(mesh)
        bm.free()
        first = len(self.bm.faces)
        self.bm.from_mesh(mesh)
        bpy.data.meshes.remove(mesh)
        self.bm.faces.ensure_lookup_table()
        for i, face in enumerate(self.bm.faces[first:]):
            face.smooth = True
            face.material_index = self.materials.index(mat)
            face[self.of_node], face[self.of_part], face[self.of_index] = self._node, len(self.keys), i
        self.keys.append(like and f"{like} {mat}")

    # Parts

    def box(self, size: Point, at: Point, mat: str, turn: Point = (0, 0, 0), bevel: float = 0.05, round: float = 0, steps: int = 2, taper: float = 1, **more) -> None:
        """`round` is for the four upright edges. `taper` makes the top smaller."""
        w, h, d = size
        bm = blank()
        corners = [bm.verts.new((x * w / 2 * (taper if y > 0 else 1), y * h / 2, z * d / 2 * (taper if y > 0 else 1))) for y in (-1, 1) for x, z in ((-1, -1), (1, -1), (1, 1), (-1, 1))]
        for face in ((0, 1, 2, 3), (7, 6, 5, 4), (4, 5, 1, 0), (5, 6, 2, 1), (6, 7, 3, 2), (7, 4, 0, 3)):
            bm.faces.new([corners[i] for i in face])
        if round:
            upright = [e for e in bm.edges if abs(e.verts[0].co.y - e.verts[1].co.y) > h * 0.5]
            _bevel(bm, upright, min(round, w / 2.02, d / 2.02), max(3, math.ceil(round * 9)))
        sharp = [e for e in bm.edges if e.calc_face_angle(0) > 0.9]
        _bevel(bm, sharp, min(bevel, w / 2.05, h / 2.05, d / 2.05), steps)
        wrap_box(bm)
        self.add(bm, mat, pose(at, turn), **more)

    def lathe(self, profile: Sequence[Flat], at: Point, mat: str, axis: str = "y", turn: Point | None = None, sides: int = 32, arc: float = math.tau, **more) -> None:
        """Turns a line of (distance from the middle, height), from the bottom up, around the axis."""
        bm = blank()
        uv = bm.loops.layers.uv.active
        count = sides if arc > math.tau - 0.001 else sides + 1
        rings = []
        for r, y in profile:
            if r < 1e-6:
                rings.append([bm.verts.new((0, y, 0))] * count)
            else:
                rings.append([bm.verts.new((math.cos(a) * r, y, -math.sin(a) * r)) for a in (i * arc / sides for i in range(count))])
        along = [0.0]
        for (r0, y0), (r1, y1) in zip(profile, profile[1:]):
            along.append(along[-1] + math.hypot(r1 - r0, y1 - y0))
        for j, ((r0, y0), (r1, y1)) in enumerate(zip(profile, profile[1:])):
            # Lids and floors are laid out as a disc, everything else as a strip.
            disc = abs(y1 - y0) < abs(r1 - r0) * 0.6
            mean = max(r for r, y in profile) * arc / sides
            for i in range(sides):
                k = (i + 1) % count
                ring = [rings[j][i], rings[j][k], rings[j + 1][k], rings[j + 1][i]]
                spots = [(i, j), (i + 1, j), (i + 1, j + 1), (i, j + 1)]
                corners = [(v, s) for n, (v, s) in enumerate(zip(ring, spots)) if v not in ring[:n]]
                if len(corners) < 3:
                    continue
                face = bm.faces.new([v for v, _ in corners])
                for loop, (a, b) in zip(face.loops, (s for _, s in corners)):
                    if disc:
                        r, angle = profile[b][0], a * arc / sides
                        loop[uv].uv = (20 + (y1 > y0 or r1 < r0) * 9 + math.cos(angle) * r, math.sin(angle) * r)
                    else:
                        loop[uv].uv = (a * mean, along[b])
        self.add(bm, mat, pose(at, ALONG[axis] if turn is None else turn), **more)

    def cyl(self, r: float, h: float, at: Point, mat: str, top: float | None = None, bevel: float = 0.03, sides: int = 0, open: str = "", steps: int = 1, **more) -> None:
        """`top` is the radius of the other end. `open` leaves out the "top" or the "bottom"."""
        top = r if top is None else top
        ends = [(0.0, -h / 2), (r, -h / 2), (top, h / 2), (0.0, h / 2)]
        line = soften(ends, min(bevel, h / 2.1, max(r, top) / 2.1), steps)
        if "bottom" in open:
            line = [p for p in line if p[0] > 1e-6 or p[1] > 0]
        if "top" in open:
            line = [p for p in line if p[0] > 1e-6 or p[1] < 0]
        self.lathe(line, at, mat, sides=sides or round_sides(max(r, top)), **more)

    def ball(self, r: float, at: Point, mat: str, squash: Point = (1, 1, 1), sides: int = 0, **more) -> None:
        sides = sides or round_sides(r)
        rings = max(4, sides // 2)
        bm_profile = [(math.sin(i / rings * math.pi) * r if 0 < i < rings else 0.0, -math.cos(i / rings * math.pi) * r) for i in range(rings + 1)]
        before = self._frame
        self._frame = before @ pose(at) @ Matrix.Diagonal((*squash, 1))
        self.lathe(bm_profile, (0, 0, 0), mat, sides=sides, **more)
        self._frame = before

    def ring(self, radius: float, r: float, at: Point, mat: str, sides: int = 0, around: int = 8, **more) -> None:
        loop = [(radius + math.cos(a) * r, math.sin(a) * r) for a in (math.pi + i * math.tau / around for i in range(around + 1))]
        self.lathe(loop, at, mat, sides=sides or round_sides(radius), **more)

    def pipe(self, points: Sequence[Point], r: float, mat: str, bend: float = 0.25, sides: int = 0, caps: bool = True, **more) -> None:
        """A tube along a line, with round corners."""
        path = _curve([Vector(p) for p in points], bend)
        sides = sides or max(6, round_sides(r) // 2)
        bm = blank()
        uv = bm.loops.layers.uv.active
        tangents = [(path[min(i + 1, len(path) - 1)] - path[max(i - 1, 0)]).normalized() for i in range(len(path))]
        side = tangents[0].orthogonal().normalized()
        rings, along = [], [0.0]
        for i, (p, t) in enumerate(zip(path, tangents)):
            side = (side - t * side.dot(t)).normalized()
            other = t.cross(side)
            rings.append([bm.verts.new(p + (side * math.cos(a) + other * math.sin(a)) * r) for a in (k * math.tau / sides for k in range(sides))])
            if i:
                along.append(along[-1] + (p - path[i - 1]).length)
        step = math.tau * r / sides
        for j in range(len(path) - 1):
            for i in range(sides):
                k = (i + 1) % sides
                face = bm.faces.new((rings[j][i], rings[j][k], rings[j + 1][k], rings[j + 1][i]))
                for loop, (a, b) in zip(face.loops, ((i, j), (i + 1, j), (i + 1, j + 1), (i, j + 1))):
                    loop[uv].uv = (a * step, along[b])
        if caps:
            for n, ring in enumerate((rings[0][::-1], rings[-1])):
                face = bm.faces.new(ring)
                for i, loop in enumerate(face.loops):
                    a = i * math.tau / sides
                    loop[uv].uv = (20 + n * 9 + math.cos(a) * r, math.sin(a) * r)
        self.add(bm, mat, Matrix(), **more)

    def plate(self, outline: Sequence[Flat], depth: float, at: Point, mat: str, axis: str = "z", turn: Point | None = None, holes: Iterable[Sequence[Flat]] = (), bevel: float = 0.03, **more) -> None:
        """A flat shape with some thickness. Its outline is drawn in x and y, and looks along z."""
        curve = bpy.data.curves.new("plate", "CURVE")
        curve.dimensions, curve.fill_mode = "2D", "BOTH"
        curve.extrude, curve.bevel_depth, curve.bevel_resolution = max(0, depth / 2 - bevel), bevel, 0
        curve.offset = -bevel
        for line in (outline, *holes):
            spline = curve.splines.new("POLY")
            spline.points.add(len(line) - 1)
            spline.use_cyclic_u = True
            for point, (x, y) in zip(spline.points, line):
                point.co = (x, y, 0, 1)
        self._from_curve(curve, at, turn if turn is not None else {"z": (0, 0, 0), "x": (0, QUARTER, 0), "y": (-QUARTER, 0, 0)}[axis], mat, **more)

    def text(self, words: str, size: float, at: Point, mat: str, depth: float = 0.02, turn: Point = (0, 0, 0), **more) -> None:
        curve = bpy.data.curves.new("text", "FONT")
        curve.body, curve.size, curve.extrude = words, size, depth / 2
        curve.align_x, curve.align_y, curve.resolution_u = "CENTER", "CENTER", 3
        self._from_curve(curve, at, turn, mat, **more)

    def _from_curve(self, curve: bpy.types.Curve, at: Point, turn: Point, mat: str, **more) -> None:
        thing = bpy.data.objects.new("curve", curve)
        mesh = thing.to_mesh()
        bm = blank()
        bm.from_mesh(mesh)
        thing.to_mesh_clear()
        bpy.data.objects.remove(thing)
        bpy.data.curves.remove(curve)
        bmesh.ops.remove_doubles(bm, verts=bm.verts, dist=1e-5)
        bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
        wrap_box(bm)
        self.add(bm, mat, pose(at, turn), **more)

    def blob(self, balls: Sequence[tuple[Point, Point]], mat: str, faces: int = 500, soft: int = 6, grain: float = 0.03, **more) -> Skin:
        """Melts balls with a place and a size together into one soft shape."""
        lump = bmesh.new()
        for at, size in balls:
            bmesh.ops.create_uvsphere(lump, u_segments=24, v_segments=16, radius=1, matrix=pose(at) @ Matrix.Diagonal((*size, 1)))
        mesh = bpy.data.meshes.new("blob")
        lump.to_mesh(mesh)
        lump.free()
        thing = bpy.data.objects.new("blob", mesh)
        bpy.context.collection.objects.link(thing)
        melt = thing.modifiers.new("melt", "REMESH")
        melt.mode, melt.voxel_size = "VOXEL", grain
        smooth = thing.modifiers.new("smooth", "SMOOTH")
        smooth.factor, smooth.iterations = 0.5, soft
        ready = thing.evaluated_get(bpy.context.evaluated_depsgraph_get())
        fewer = thing.modifiers.new("fewer", "DECIMATE")
        fewer.ratio = min(1, faces / max(1, 2 * len(ready.data.polygons)))
        fewer.use_symmetry, fewer.symmetry_axis = all(any(abs(a[0] + b[0]) < 1e-4 and a[1:] == b[1:] for b, _ in balls) for a, _ in balls), "X"
        bpy.context.view_layer.update()
        ready = thing.evaluated_get(bpy.context.evaluated_depsgraph_get())
        bm = blank()
        bm.from_mesh(ready.data)
        bpy.data.objects.remove(thing)
        bpy.data.meshes.remove(mesh)
        wrap_ball(bm)
        skin = Skin(BVHTree.FromBMesh(bm))
        self.add(bm, mat, Matrix(), **more)
        return skin

    def leaf(self, length: float, wide: float, cup: float, thick: float, mat: str, at: Point = (0, 0, 0), turn: Point = (0, 0, 0), curl: float = 0, widest: float = 0.38, steps: int = 9, **more) -> None:
        """A long shape with a point, hollow like a spoon, that lies along x and opens towards z."""
        bm = blank()
        uv = bm.loops.layers.uv.active
        across = 7
        sheets = []
        for side in (0, 1):
            rows = []
            for i in range(steps + 1):
                t = i / steps
                w = wide * (math.sin(math.pi / 2 * t / widest) ** 0.8 if t < widest else math.cos(math.pi / 2 * (t - widest) / (1 - widest)) ** 0.9)
                w = max(w, wide * (0.42 if i == 0 else 0.02))
                row = []
                for j in range(across):
                    v = j / (across - 1) * 2 - 1
                    depth = cup * (1 - v * v) * min(1, w / wide + 0.1)
                    rim = thick * (1 - abs(v) ** 3) * (1 - t * 0.5)
                    row.append(bm.verts.new((t * length, v * w / 2 + curl * t * t, (rim if side == 0 else 0) - depth)))
                rows.append(row)
            sheets.append(rows)
        for side, rows in enumerate(sheets):
            for i in range(steps):
                for j in range(across - 1):
                    square = [rows[i][j], rows[i + 1][j], rows[i + 1][j + 1], rows[i][j + 1]]
                    spots = [(i, j), (i + 1, j), (i + 1, j + 1), (i, j + 1)]
                    if side:
                        square, spots = square[::-1], spots[::-1]
                    face = bm.faces.new(square)
                    for loop, (a, b) in zip(face.loops, spots):
                        loop[uv].uv = (a / steps * length + side * 40, b / (across - 1) * wide)
        bmesh.ops.remove_doubles(bm, verts=bm.verts, dist=1e-4)
        self.add(bm, mat, pose(at, turn), **more)

    def gear(self, r: float, teeth: int, depth: float, at: Point, mat: str, hole: float = 0.2, spokes: int = 0, axis: str = "y", tooth: float = 0.2, **more) -> None:
        step = math.tau / teeth
        inner = r - tooth
        outline = [
            (math.cos((i + a) * step) * d, math.sin((i + a) * step) * d)
            for i in range(teeth)
            for a, d in ((-0.27, inner), (-0.14, r), (0.14, r), (0.27, inner))
        ]
        circle = lambda x, y, size, n: [(x + math.cos(i * math.tau / n) * size, y + math.sin(i * math.tau / n) * size) for i in range(n)]
        holes = [circle(0, 0, hole, 16)]
        rim, hub = inner - tooth * 0.95, hole + 0.16
        for i in range(spokes):
            # The openings between the spokes.
            span = math.tau / spokes
            a0, a1 = i * span, (i + 1) * span
            wide = lambda d: 0.075 / d
            steps = max(3, 24 // spokes)
            holes.append(
                [(math.cos(a) * rim, math.sin(a) * rim) for a in (a0 + wide(rim) + (a1 - a0 - 2 * wide(rim)) * k / steps for k in range(steps + 1))]
                + [(math.cos(a) * hub, math.sin(a) * hub) for a in (a1 - wide(hub) - (a1 - a0 - 2 * wide(hub)) * k / 3 for k in range(4))]
            )
        self.plate(outline, depth, at, mat, axis=axis, holes=holes, **more)

    def bolts(self, places: Iterable[Point], r: float = 0.05, mat: str = "steel", axis: str = "y", sides: int = 6) -> None:
        """They all share one spot in the texture, because nobody sees the difference."""
        for at in places:
            self.lathe([(r * 1.15, -r * 0.2), (r, r * 0.45), (r * 0.62, r * 0.7), (0, r * 0.7)], at, mat, axis=axis, sides=sides, like=f"bolt {r}", dense=1.4)


def round_sides(r: float) -> int:
    """Enough sides to look round, and no more."""
    return max(8, min(40, 4 * math.ceil(3.2 * math.sqrt(r * 2.4) + 0.5)))


def soften(points: Sequence[Flat], size: float, steps: int = 2) -> list[Flat]:
    """Cuts the corners of a line. The ends stay where they are."""
    if size <= 0:
        return list(points)
    out = [points[0]]
    for before, corner, after in zip(points, points[1:], points[2:]):
        c = Vector(corner)
        a, b = Vector(before) - c, Vector(after) - c
        if a.length < 1e-6 or b.length < 1e-6 or a.normalized().dot(b.normalized()) < -0.97:
            out.append(corner)
            continue
        cut = min(size, a.length * 0.49, b.length * 0.49)
        start, end = c + a.normalized() * cut, c + b.normalized() * cut
        for i in range(steps + 1):
            t = i / steps
            point = start.lerp(c, t).lerp(c.lerp(end, t), t)
            out.append((point.x, point.y))
    out.append(points[-1])
    return out


def _curve(points: list[Vector], bend: float) -> list[Vector]:
    out = [points[0]]
    for before, corner, after in zip(points, points[1:], points[2:]):
        a, b = before - corner, after - corner
        cut = min(bend, a.length * 0.49, b.length * 0.49)
        start, end = corner + a.normalized() * cut, corner + b.normalized() * cut
        steps = max(2, math.ceil(a.angle(-b) / 0.4))
        out += [start.lerp(corner, t).lerp(corner.lerp(end, t), t) for t in (i / steps for i in range(steps + 1))]
    return [*out, points[-1]]


def blank() -> bmesh.types.BMesh:
    bm = bmesh.new()
    bm.loops.layers.uv.new("UVMap")
    return bm


def _bevel(bm: bmesh.types.BMesh, edges: list, size: float, steps: int) -> None:
    if size > 0 and edges:
        bmesh.ops.bevel(bm, geom=edges, offset=size, offset_type="OFFSET", segments=steps, profile=0.5, affect="EDGES", clamp_overlap=True)


def wrap_box(bm: bmesh.types.BMesh) -> None:
    """Lays every side out flat, seen from the direction that it faces most."""
    uv = bm.loops.layers.uv.active
    bm.normal_update()
    for face in bm.faces:
        n = face.normal
        axis = max(range(3), key=lambda i: abs(n[i]) + (0.01 if i == 1 else 0))
        side = axis * 2 + (n[axis] > 0)
        u, v = ((2, 1), (0, 2), (0, 1))[axis]
        for loop in face.loops:
            co = loop.vert.co
            loop[uv].uv = (side * 50 + co[u], co[v])


def wrap_ball(bm: bmesh.types.BMesh) -> None:
    """A front and a back, both laid out as a disc."""
    uv = bm.loops.layers.uv.active
    middle = sum((v.co for v in bm.verts), Vector()) / len(bm.verts)
    size = sum((v.co - middle).length for v in bm.verts) / len(bm.verts)
    for face in bm.faces:
        side = 1 if face.calc_center_median().z > middle.z else -1
        for loop in face.loops:
            way = (loop.vert.co - middle).normalized()
            angle = math.acos(max(-1, min(1, way.z * side)))
            flat = Vector((way.x * side, way.y)).normalized() * angle * size
            loop[uv].uv = (flat.x + side * 20, flat.y)


def cull(model: Model) -> set[int]:
    """Faces that nobody can ever see: inside other parts, or looking down at the ground."""
    bm = model.bm
    bm.normal_update()
    bm.faces.ensure_lookup_table()
    fixed = {i for i, n in enumerate(model.nodes) if "axis" not in n.extras and "slides" not in n.extras and not n.name.startswith("glass")}
    trees: dict[int, BVHTree] = {}

    def tree(node: int) -> BVHTree:
        key = -1 if node in fixed else node
        if key not in trees:
            part = bm.copy()
            layer = part.faces.layers.int["node"]
            away = [f for f in part.faces if (f[layer] not in fixed if key == -1 else f[layer] != node)]
            bmesh.ops.delete(part, geom=away, context="FACES_ONLY")
            trees[key] = BVHTree.FromBMesh(part)
            part.free()
        return trees[key]

    # Directions from which someone could be looking.
    looks = []
    for i in range(150):
        y = 1 - (i + 0.5) / 150 * 1.1
        a, r = i * 2.39996, math.sqrt(max(0, 1 - y * y))
        looks.append(Vector((math.cos(a) * r, y, math.sin(a) * r)))
    hidden = set()
    for face in bm.faces:
        node = model.nodes[face[model.of_node]]
        # Whatever turns over can be seen from below as well.
        rolls = node.extras.get("axis") in ("x", "z")
        middle = face.calc_center_median()
        # Big faces are often hidden except for a small strip along an edge.
        spots = [middle, *(middle.lerp(v.co, t) for v in face.verts for t in (0.88, 0.99)), *(middle.lerp((e.verts[0].co + e.verts[1].co) / 2, 0.985) for e in face.edges)]
        around = tree(face[model.of_node])
        n = face.normal
        ways = [d if not rolls or i % 2 else -d for i, d in enumerate(looks)]
        ways = [d for d in ways if d.dot(n) > 0.05]
        if not any(around.ray_cast(p + n * 0.004, d, 30)[0] is None for d in ways for p in spots):
            hidden.add(face.index)
    return hidden


def groups(model: Model) -> dict[tuple[str, int], list[int]]:
    """Faces that share a place in the texture."""
    out: dict[tuple[str, int], list[int]] = defaultdict(list)
    for face in model.bm.faces:
        part = face[model.of_part]
        out[(model.keys[part] or f"#{part}", face[model.of_index])].append(face.index)
    return out
