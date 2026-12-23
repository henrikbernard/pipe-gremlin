"""Makes the 3D models of the world with Blender.

    blender -b --factory-startup -P art/build.py -- [names] [--look FOLDER] [--draft]

Every model becomes a .glb file with its shape and three .webp files with its surface, in world/src/models.
With --look it only takes pictures, to see quickly how something turns out.
"""

from __future__ import annotations

import argparse
import math
import os
import sys
import time
from pathlib import Path

import bmesh
import bpy
from mathutils import Matrix, Vector

sys.path.insert(0, str(Path(__file__).parent))
sys.dont_write_bytecode = True

import ground  # noqa: E402
import launch  # noqa: E402
import machines  # noqa: E402
import nature  # noqa: E402
import people  # noqa: E402
from kit import TO_BLENDER, Model, cull, groups  # noqa: E402
from surfaces import PLAIN, linear, material, show  # noqa: E402

OUT = Path(__file__).parent.parent / "world" / "src" / "models"
MODELS = {**machines.MODELS, **launch.MODELS, **people.MODELS, **nature.MODELS}
#: Space between the pieces of a texture, so that they don't run into each other from far away.
MARGIN = 5


def start() -> None:
    bpy.ops.wm.read_factory_settings(use_empty=True)
    scene = bpy.context.scene
    scene.render.engine = "CYCLES"
    scene.cycles.device = "CPU"
    scene.cycles.seed = 1
    scene.render.threads_mode = "FIXED"
    scene.render.threads = int(os.environ.get("THREADS", 8))


def finish(model: Model, size: int) -> list[bpy.types.Object]:
    """Lays out the texture and makes real objects, one for every node. The first one is all of it together."""
    lay_out(model, size)
    bm = model.bm
    # What's usually hidden, like closed eyelids, may not throw its shadow on what's below it.
    together = bm.copy()
    away = {v for f in together.faces if "hidden" in model.nodes[f[together.faces.layers.int["node"]]].extras for v in f.verts}
    bmesh.ops.translate(together, verts=list(away), vec=(50, 0, 0))
    whole = make(together, model.name, Vector(), model)
    together.free()
    parts = []
    for i, node in enumerate(model.nodes):
        piece = bm.copy()
        layer = piece.faces.layers.int["node"]
        bmesh.ops.delete(piece, geom=[f for f in piece.faces if f[layer] != i], context="FACES")
        if piece.faces:
            made = make(piece, node.name, node.pivot, model)
            for key, value in node.extras.items():
                made[key] = value
            parts.append(made)
        piece.free()
    return [whole, *parts]


def lay_out(model: Model, size: int) -> None:
    bm, uv = model.bm, model.uv
    hidden = cull(model)
    bm.faces.ensure_lookup_table()
    number = bm.faces.layers.int.new("number")
    for face in bm.faces:
        face[number] = face.index
    plain = {i for i, m in enumerate(model.materials) if m in PLAIN}
    # What looks the same is painted once, from the first one that can be seen.
    leaders: dict[int, list[int]] = {}
    for faces in groups(model).values():
        seen = [f for f in faces if f not in hidden and bm.faces[f].material_index not in plain]
        if seen:
            leaders[seen[0]] = seen
    if leaders:
        flat = bm.copy()
        flat.faces.ensure_lookup_table()
        bmesh.ops.delete(flat, geom=[f for f in flat.faces if f.index not in leaders], context="FACES")
        # About as big as it's going to be, so that the space in between comes out right.
        area = sum(_flat_area([loop[flat.loops.layers.uv.active].uv for loop in f.loops]) for f in flat.faces)
        for face in flat.faces:
            for loop in face.loops:
                loop[flat.loops.layers.uv.active].uv *= math.sqrt(0.6 / area)
        mesh = bpy.data.meshes.new("flat")
        flat.to_mesh(mesh)
        flat.free()
        thing = bpy.data.objects.new("flat", mesh)
        bpy.context.collection.objects.link(thing)
        select(thing)
        bpy.ops.object.mode_set(mode="EDIT")
        bpy.ops.mesh.select_all(action="SELECT")
        bpy.ops.uv.select_all(action="SELECT")
        bpy.ops.uv.pack_islands(rotate=True, scale=True, margin_method="ADD", margin=MARGIN / size, shape_method="CONCAVE")
        bpy.ops.object.mode_set(mode="OBJECT")
        numbers, placed = mesh.attributes["number"].data, mesh.uv_layers[0].uv
        for polygon in mesh.polygons:
            spots = [placed[i].vector.copy() for i in polygon.loop_indices]
            for n, twin in enumerate(leaders[numbers[polygon.index].value]):
                for loop, spot in zip(bm.faces[twin].loops, spots):
                    # Just outside, where it's still the same picture but nothing gets painted.
                    loop[uv].uv = spot + Vector((1 if n else 0, 0))
        bpy.data.objects.remove(thing)
        bpy.data.meshes.remove(mesh)
    bmesh.ops.delete(bm, geom=[bm.faces[i] for i in hidden], context="FACES")
    bm.transform(TO_BLENDER)


def _flat_area(spots: list[Vector]) -> float:
    return abs(sum(a.x * b.y - b.x * a.y for a, b in zip(spots, spots[1:] + spots[:1]))) / 2


def make(bm: bmesh.types.BMesh, name: str, pivot: Vector, model: Model) -> bpy.types.Object:
    mesh = bpy.data.meshes.new(name)
    bm.to_mesh(mesh)
    # Melting and thinning out can leave a triangle without any size.
    mesh.validate()
    where = TO_BLENDER @ pivot
    mesh.transform(Matrix.Translation(-where))
    for m in model.materials:
        mesh.materials.append(material(m))
    mesh.set_sharp_from_angle(angle=math.radians(50))
    if all(model.materials[p.material_index] in PLAIN for p in mesh.polygons):
        colors = mesh.color_attributes.new("Color", "FLOAT_COLOR", "CORNER")
        for p in mesh.polygons:
            for i in p.loop_indices:
                colors.data[i].color = (*linear(PLAIN[model.materials[p.material_index]]), 1)
        mesh.color_attributes.active_color = colors
    thing = bpy.data.objects.new(name, mesh)
    thing.location = where
    bpy.context.collection.objects.link(thing)
    smooth = thing.modifiers.new("smooth", "WEIGHTED_NORMAL")
    smooth.keep_sharp = True
    return thing


def select(*things: bpy.types.Object) -> None:
    bpy.context.view_layer.update()
    for other in bpy.context.scene.objects:
        other.select_set(other in things)
    bpy.context.view_layer.objects.active = things[0]


def bake(model: Model, whole: bpy.types.Object, parts: list[bpy.types.Object], size: int, folder: Path, draft: bool) -> None:
    """Paints the surface of all parts into three pictures: colour, normals, and how rough and shiny it is."""
    scene = bpy.context.scene
    # They're in the same place, so they would hide each other.
    for part in parts:
        part.hide_render = True
    scene.render.bake.margin = 16
    select(whole)
    materials = [m for m in whole.data.materials if "end" in m.node_tree.nodes]
    for way, samples, scale, quality in (("color", 20, 1, 88), ("orm", 16, 2, 82), ("normal", 6, 1, 90)):
        image = bpy.data.images.new(way, size, size, alpha=False)
        image.colorspace_settings.name = "sRGB" if way == "color" else "Non-Color"
        for m in materials:
            show(m, "look" if way == "normal" else way)
            target = m.node_tree.nodes.new("ShaderNodeTexImage")
            target.image = image
            m.node_tree.nodes.active = target
        scene.cycles.samples = samples // 6 if draft else samples
        bpy.ops.object.bake(type="NORMAL" if way == "normal" else "EMIT", use_clear=True)
        if scale > 1:
            image.scale(size // scale, size // scale)
        image.file_format = "WEBP"
        image.save(filepath=str(folder / f"{model.name}-{way}.webp"), quality=quality)


def far(thing: bpy.types.Object) -> bpy.types.Object:
    """The same thing for when it's far away, with fewer triangles."""
    copy = thing.copy()
    copy.data = thing.data.copy()
    copy.name = f"{thing.name}-far"
    bpy.context.collection.objects.link(copy)
    bm = bmesh.new()
    bm.from_mesh(copy.data)
    layer = bm.faces.layers.int["part"]
    corners: dict[int, list[Vector]] = {}
    for face in bm.faces:
        corners.setdefault(face[layer], []).extend(v.co for v in face.verts)
    small = {part for part, spots in corners.items() if max((a - spots[0]).length for a in spots) < 0.3}
    if len(small) == len(corners):
        # All of it is small, so then it isn't a detail.
        small = set()
    bmesh.ops.delete(bm, geom=[f for f in bm.faces if f[layer] in small], context="FACES")
    bm.to_mesh(copy.data)
    many = len(bm.faces) > 60
    bm.free()
    if many:
        fewer = copy.modifiers.new("fewer", "DECIMATE")
        fewer.ratio = 0.3
        copy.modifiers.move(1, 0)
    return copy


def export(model: Model, parts: list[bpy.types.Object], folder: Path) -> None:
    places = []
    for name, at in model.anchors.items():
        place = bpy.data.objects.new(f"at {name}", None)
        place.location = TO_BLENDER @ Vector(at)
        bpy.context.collection.objects.link(place)
        places.append(place)
    select(*parts, *(far(p) for p in parts if model.crowd), *places)
    bpy.ops.export_scene.gltf(
        filepath=str(folder / f"{model.name}.glb"),
        export_format="GLB",
        use_selection=True,
        export_apply=True,
        export_extras=True,
        export_materials="NONE",
        export_vertex_color="ACTIVE",
        export_animations=False,
        export_skins=False,
        export_morph=False,
    )


def look(model: Model, folder: Path, draft: bool, yaw: float = 0.3, pitch: float = 0.92, zoom: float = 15) -> None:
    """A picture from where you'd stand in the world."""
    scene = bpy.context.scene
    ground = bpy.data.objects.new("ground", bpy.data.meshes.new("ground"))
    ground.data.from_pydata([(-60, -60, 0), (60, -60, 0), (60, 60, 0), (-60, 60, 0)], [], [(0, 1, 2, 3)])
    earth = bpy.data.materials.new("earth")
    earth.use_nodes = True
    earth.node_tree.nodes["Principled BSDF"].inputs["Base Color"].default_value = (*linear(0x8B8256), 1)
    earth.node_tree.nodes["Principled BSDF"].inputs["Roughness"].default_value = 1
    ground.data.materials.append(earth)
    bpy.context.collection.objects.link(ground)
    sun = bpy.data.objects.new("sun", bpy.data.lights.new("sun", "SUN"))
    sun.data.energy, sun.data.angle, sun.data.color = 4.2, 0.02, (1, 0.86, 0.68)
    sun.rotation_euler = (TO_BLENDER.to_3x3() @ Vector((-52, 74, 38))).to_track_quat("Z", "Y").to_euler()
    bpy.context.collection.objects.link(sun)
    scene.world = bpy.data.worlds.new("sky")
    scene.world.use_nodes = True
    scene.world.node_tree.nodes["Background"].inputs["Color"].default_value = (0.62, 0.72, 0.85, 1)
    scene.world.node_tree.nodes["Background"].inputs["Strength"].default_value = 0.75
    camera = bpy.data.objects.new("camera", bpy.data.cameras.new("camera"))
    camera.data.sensor_fit, camera.data.angle, camera.data.clip_end = "VERTICAL", math.radians(32), 500
    focus = Vector((0, min(1.7, zoom * 0.14), 0))
    flat = math.cos(pitch) * zoom
    eye = focus + Vector((math.sin(yaw) * flat, math.sin(pitch) * zoom, math.cos(yaw) * flat))
    camera.location = TO_BLENDER @ eye
    camera.rotation_euler = (TO_BLENDER.to_3x3() @ (eye - focus)).to_track_quat("Z", "Y").to_euler()
    bpy.context.collection.objects.link(camera)
    scene.camera = camera
    scene.render.resolution_x, scene.render.resolution_y = (720, 600) if draft else (1100, 900)
    scene.cycles.samples = 24 if draft else 64
    scene.cycles.use_denoising = True
    scene.view_settings.view_transform = "AgX"
    scene.view_settings.look = "AgX - Medium High Contrast"
    scene.render.filepath = str(folder / f"{model.name}.png")
    bpy.ops.render.render(write_still=True)


def main() -> None:
    words = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    words.add_argument("names", nargs="*", help="only these models")
    words.add_argument("--look", type=Path, metavar="FOLDER", help="only take pictures, and put them here")
    words.add_argument("--draft", action="store_true", help="small and quick")
    words.add_argument("--yaw", type=float, default=0.3)
    words.add_argument("--pitch", type=float, default=0.92)
    words.add_argument("--zoom", type=float, default=15)
    asked = words.parse_args(sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else [])
    every = [*MODELS, *ground.PICTURES]
    unknown = set(asked.names) - set(every)
    if unknown:
        words.error(f"There's no {', '.join(sorted(unknown))}. There is {', '.join(every)}.")
    OUT.mkdir(parents=True, exist_ok=True)
    for name in asked.names or every:
        began = time.time()
        start()
        if name in ground.PICTURES:
            ground.picture(name, asked.look or OUT, asked.draft)
            print(f"{name}: done after {time.time() - began:.1f} s", flush=True)
            continue
        model = Model(name)
        size = MODELS[name](model) or 1024
        faces = len(model.bm.faces)
        whole, *parts = finish(model, size)
        triangles = sum(len(p.vertices) - 2 for thing in parts for p in thing.data.polygons)
        print(f"{name}: {len(model.keys)} parts, {faces} faces, {triangles} triangles that can be seen, {time.time() - began:.1f} s", flush=True)
        if asked.look:
            whole.hide_render = True
            for part in parts:
                part.hide_render = "hidden" in part
            look(model, asked.look, asked.draft, asked.yaw, asked.pitch, asked.zoom)
        else:
            bake(model, whole, parts, size, OUT, asked.draft)
            export(model, parts, OUT)
        print(f"{name}: done after {time.time() - began:.1f} s", flush=True)


main()
