"""
Blender Python (bpy) Factorio-Inspired Industrial 3D Asset Generator for Pipe Gremlin.

Usage (requires Blender 3.6+ / 4.x):
    blender --background --python blender/generate_factorio_assets.py

Generates:
    - Editable Blender source files: blender/out/<asset>.blend
    - Runtime PBR glTF 2.0 binaries: pipe_gremlin/static/assets/models/<asset>.glb

Each asset exports named sub-objects (`part_rotor`, `part_core`) that Pipe Gremlin's
Three.js foundry engine animates live based on pipeline throughput and execution state.
"""

from __future__ import annotations

import math
from pathlib import Path

try:
    import bpy
except ImportError as exc:
    raise SystemExit(
        "This script must be executed inside Blender: "
        "`blender --background --python blender/generate_factorio_assets.py`\n"
        "Tip: If Blender is not installed, run `python3 blender/compile_glb_assets.py` "
        "to build the binary .glb assets with zero dependencies."
    ) from exc


ROOT = Path(__file__).resolve().parent.parent
GLB_OUT = ROOT / "pipe_gremlin" / "static" / "assets" / "models"
BLEND_OUT = ROOT / "blender" / "out"


def reset_scene() -> None:
    bpy.ops.wm.read_factory_settings(use_empty=True)


def make_material(
    name: str,
    rgba: tuple[float, float, float, float],
    metallic: float = 0.75,
    roughness: float = 0.38,
    emission: tuple[float, float, float] | None = None,
    emission_strength: float = 3.0,
):
    mat = bpy.data.materials.new(name=name)
    mat.use_nodes = True
    bsdf = mat.node_tree.nodes.get("Principled BSDF")
    bsdf.inputs["Base Color"].default_value = rgba
    bsdf.inputs["Metallic"].default_value = metallic
    bsdf.inputs["Roughness"].default_value = roughness
    if emission:
        em_key = "Emission Color" if "Emission Color" in bsdf.inputs else "Emission"
        bsdf.inputs[em_key].default_value = (*emission, 1.0)
        if "Emission Strength" in bsdf.inputs:
            bsdf.inputs["Emission Strength"].default_value = emission_strength
    return mat


def add_box(name: str, loc, size, mat, bevel: float = 0.03):
    bpy.ops.mesh.primitive_cube_add(size=1.0, location=loc)
    obj = bpy.context.active_object
    obj.name = name
    obj.scale = size
    bpy.ops.object.transform_apply(scale=True)
    if bevel > 0:
        mod = obj.modifiers.new("Bevel", "BEVEL")
        mod.width = bevel
        mod.segments = 2
        bpy.ops.object.modifier_apply(modifier=mod.name)
    obj.data.materials.append(mat)
    return obj


def add_cyl(name: str, loc, radius: float, depth: float, mat, verts: int = 20, rot=(0, 0, 0)):
    bpy.ops.mesh.primitive_cylinder_add(vertices=verts, radius=radius, depth=depth, location=loc, rotation=rot)
    obj = bpy.context.active_object
    obj.name = name
    obj.data.materials.append(mat)
    return obj


def join_objects(objs, name: str):
    bpy.ops.object.select_all(action="DESELECT")
    for o in objs:
        o.select_set(True)
    bpy.context.view_layer.objects.active = objs[0]
    bpy.ops.object.join()
    res = bpy.context.active_object
    res.name = name
    return res


def palette():
    return {
        "iron": make_material("iron_dark", (0.11, 0.14, 0.19, 1.0), 0.85, 0.45),
        "steel": make_material("steel_body", (0.20, 0.25, 0.33, 1.0), 0.78, 0.36),
        "light": make_material("steel_light", (0.38, 0.44, 0.54, 1.0), 0.88, 0.28),
        "copper": make_material("copper_pipe", (0.72, 0.43, 0.24, 1.0), 0.90, 0.25),
        "amber": make_material("hazard_amber", (0.95, 0.62, 0.08, 1.0), 0.35, 0.42),
        "cyan": make_material("paint_cyan", (0.12, 0.55, 0.68, 1.0), 0.45, 0.38),
        "violet": make_material("paint_violet", (0.42, 0.30, 0.72, 1.0), 0.45, 0.38),
        "emerald": make_material("paint_emerald", (0.09, 0.56, 0.40, 1.0), 0.45, 0.38),
        "coral": make_material("paint_coral", (0.76, 0.36, 0.18, 1.0), 0.45, 0.38),
        "glow_amber": make_material("glow_amber", (1.0, 0.72, 0.15, 1.0), 0.1, 0.2, (1.0, 0.65, 0.1)),
        "glow_cyan": make_material("glow_cyan", (0.2, 0.9, 1.0, 1.0), 0.1, 0.2, (0.15, 0.85, 1.0)),
        "glow_violet": make_material("glow_violet", (0.72, 0.52, 1.0, 1.0), 0.1, 0.2, (0.65, 0.42, 1.0)),
        "glow_emerald": make_material("glow_emerald", (0.14, 0.95, 0.62, 1.0), 0.1, 0.2, (0.10, 0.90, 0.55)),
        "glow_coral": make_material("glow_coral", (1.0, 0.56, 0.24, 1.0), 0.1, 0.2, (1.0, 0.48, 0.18)),
    }


def export_asset(slug: str) -> None:
    BLEND_OUT.mkdir(parents=True, exist_ok=True)
    GLB_OUT.mkdir(parents=True, exist_ok=True)
    bpy.ops.wm.save_as_mainfile(filepath=str(BLEND_OUT / f"{slug}.blend"))
    bpy.ops.export_scene.gltf(
        filepath=str(GLB_OUT / f"{slug}.glb"),
        export_format="GLB",
        export_yup=True,
        export_apply=True,
    )


def build_extractor_drill() -> None:
    reset_scene()
    m = palette()
    chassis = [
        add_box("base", (0, 0, 0.12), (2.35, 2.1, 0.24), m["iron"]),
        add_box("power", (-0.55, 0, 0.68), (0.82, 1.25, 0.88), m["steel"]),
        add_box("chute", (0.85, 0, 0.55), (0.52, 0.78, 0.54), m["steel"]),
        add_box("crown", (0, 0, 1.38), (2.15, 1.85, 0.16), m["iron"]),
        add_box("trim_f", (0, 1.02, 0.26), (2.28, 0.08, 0.10), m["amber"]),
        add_box("trim_b", (0, -1.02, 0.26), (2.28, 0.08, 0.10), m["amber"]),
    ]
    for sx in (-0.98, 0.98):
        for sy in (-0.86, 0.86):
            chassis.append(add_box(f"strut_{sx}_{sy}", (sx, sy, 0.72), (0.22, 0.22, 1.2), m["iron"]))
    join_objects(chassis, "chassis")

    rotor = add_cyl("part_rotor", (0.15, 0, 0.78), 0.36, 0.96, m["light"], verts=14)
    core = add_cyl("part_core", (-0.55, 0, 1.66), 0.18, 0.22, m["glow_amber"], verts=16)
    _ = (rotor, core)
    export_asset("extractor_drill")


def build_sql_smelter() -> None:
    reset_scene()
    m = palette()
    chassis = [
        add_box("base", (0, 0, 0.14), (2.4, 2.15, 0.28), m["iron"]),
        add_box("furnace", (0, 0, 0.86), (1.85, 1.65, 1.18), m["iron"]),
        add_box("cap", (0, 0, 1.54), (1.55, 1.38, 0.26), m["steel"]),
        add_cyl("stack_l", (-0.48, -0.35, 2.05), 0.19, 0.95, m["steel"]),
        add_cyl("stack_r", (0.48, -0.35, 2.05), 0.19, 0.95, m["steel"]),
        add_box("in_m", (-1.08, 0, 0.56), (0.34, 0.72, 0.48), m["steel"]),
        add_box("out_m", (1.08, 0, 0.56), (0.34, 0.72, 0.48), m["steel"]),
    ]
    join_objects(chassis, "chassis")
    add_cyl("part_rotor", (0, 0.22, 1.72), 0.42, 0.12, m["light"], verts=12)
    join_objects([
        add_box("win_f", (0, 0.86, 0.84), (1.12, 0.09, 0.46), m["glow_cyan"], bevel=0),
        add_box("win_b", (0, -0.86, 0.84), (1.12, 0.09, 0.46), m["glow_cyan"], bevel=0),
    ], "part_core")
    export_asset("sql_smelter")


def build_python_refinery() -> None:
    reset_scene()
    m = palette()
    chassis = [
        add_box("base", (0, 0, 0.14), (2.4, 2.15, 0.28), m["iron"]),
        add_cyl("oct", (0, 0, 0.58), 0.98, 0.62, m["iron"], verts=8),
        add_box("pod_l", (-0.72, 0.55, 0.95), (0.68, 0.62, 0.88), m["steel"]),
        add_box("pod_r", (0.72, 0.55, 0.95), (0.68, 0.62, 0.88), m["steel"]),
        add_cyl("pipe", (0, -0.38, 1.72), 0.07, 0.9, m["copper"], rot=(0, math.pi / 2, 0)),
    ]
    join_objects(chassis, "chassis")
    add_cyl("part_rotor", (0, 0.12, 1.08), 0.54, 0.14, m["light"], verts=12)
    join_objects([
        add_cyl("col_l", (-0.45, -0.38, 1.32), 0.22, 0.92, m["glow_violet"]),
        add_cyl("col_r", (0.45, -0.38, 1.32), 0.22, 0.92, m["glow_violet"]),
    ], "part_core")
    export_asset("python_refinery")


def build_quality_scanner() -> None:
    reset_scene()
    m = palette()
    chassis = [
        add_box("base", (0, 0, 0.12), (2.35, 2.0, 0.24), m["iron"]),
        add_box("deck", (0, 0, 0.34), (2.25, 0.95, 0.18), m["iron"]),
        add_box("tower_f", (0, 0.72, 1.05), (1.15, 0.42, 1.62), m["steel"]),
        add_box("tower_b", (0, -0.72, 1.05), (1.15, 0.42, 1.62), m["steel"]),
        add_box("bridge", (0, 0, 1.78), (1.22, 1.88, 0.30), m["steel"]),
        add_box("top_trim", (0, 0, 1.96), (1.08, 1.72, 0.10), m["emerald"]),
    ]
    join_objects(chassis, "chassis")
    join_objects([
        add_cyl("mast", (0, 0, 2.18), 0.07, 0.34, m["light"]),
        add_box("dish", (0, 0, 2.34), (0.76, 0.10, 0.16), m["light"]),
    ], "part_rotor")
    add_box("part_core", (0, 0, 1.56), (0.14, 1.12, 0.10), m["glow_emerald"], bevel=0)
    export_asset("quality_scanner")


def build_export_silo() -> None:
    reset_scene()
    m = palette()
    chassis = [
        add_box("base", (0, 0, 0.15), (2.42, 2.15, 0.30), m["iron"]),
        add_cyl("tank", (0.10, 0, 1.18), 0.76, 1.78, m["steel"], verts=24),
        add_cyl("cap", (0.10, 0, 2.16), 0.65, 0.34, m["coral"], verts=24),
        add_box("gantry", (-0.85, -0.68, 1.15), (0.32, 0.32, 1.78), m["steel"]),
    ]
    join_objects(chassis, "chassis")
    add_cyl("part_rotor", (0.10, 0, 2.26), 0.56, 0.06, m["light"], verts=16)
    add_cyl("part_core", (0.10, 0, 2.44), 0.22, 0.24, m["glow_coral"], verts=16)
    export_asset("export_silo")


def build_agent_drone() -> None:
    reset_scene()
    m = palette()
    chassis = [add_cyl("hex", (0, 0, 0), 0.40, 0.26, m["steel"], verts=6)]
    join_objects(chassis, "chassis")
    join_objects([
        add_box("b1", (0, 0, 0.18), (1.12, 0.08, 0.03), m["light"], bevel=0),
        add_box("b2", (0, 0, 0.18), (0.08, 1.12, 0.03), m["light"], bevel=0),
    ], "part_rotor")
    add_cyl("part_core", (0, 0, -0.02), 0.22, 0.30, m["glow_violet"], verts=16)
    export_asset("agent_drone")


def build_conveyor_pylon() -> None:
    reset_scene()
    m = palette()
    chassis = [
        add_box("base", (0, 0, 0.08), (0.52, 0.72, 0.16), m["iron"]),
        add_box("post_f", (0, 0.26, 0.28), (0.16, 0.10, 0.36), m["iron"]),
        add_box("post_b", (0, -0.26, 0.28), (0.16, 0.10, 0.36), m["iron"]),
        add_box("trim", (0, 0, 0.44), (0.24, 0.64, 0.08), m["amber"]),
    ]
    join_objects(chassis, "chassis")
    export_asset("conveyor_pylon")


if __name__ == "__main__":
    for fn in (
        build_extractor_drill,
        build_sql_smelter,
        build_python_refinery,
        build_quality_scanner,
        build_export_silo,
        build_agent_drone,
        build_conveyor_pylon,
    ):
        fn()
    print(f"[BLENDER] Exported Factorio 3D assets (.blend + .glb) to {GLB_OUT}")
