#!/usr/bin/env python3
"""
Pure-Python Binary glTF 2.0 (.glb) Industrial Asset Compiler for Pipe Gremlin.

Generates 7 detailed, multi-part Factorio-inspired 3D PBR industrial machine models
with named animated sub-meshes (`part_rotor`, `part_core`) directly into
`pipe_gremlin/static/assets/models/*.glb`.

When Blender is installed, `blender/generate_factorio_assets.py` builds and exports
the equivalent .blend + .glb files natively via `bpy`.
"""

from __future__ import annotations

import json
import math
import struct
from pathlib import Path
from typing import Any

Vec3 = tuple[float, float, float]


class MeshBuilder:
    """Accumulates triangulated geometry with clean outward normals."""

    def __init__(self) -> None:
        self.positions: list[float] = []
        self.normals: list[float] = []
        self.indices: list[int] = []

    def add_tri(self, a: Vec3, b: Vec3, c: Vec3, normal: Vec3 | None = None) -> None:
        if normal is None:
            ux, uy, uz = b[0] - a[0], b[1] - a[1], b[2] - a[2]
            vx, vy, vz = c[0] - a[0], c[1] - a[1], c[2] - a[2]
            nx, ny, nz = uy * vz - uz * vy, uz * vx - ux * vz, ux * vy - uy * vx
            ln = math.sqrt(nx * nx + ny * ny + nz * nz) or 1.0
            normal = (nx / ln, ny / ln, nz / ln)
        base = len(self.positions) // 3
        for pt in (a, b, c):
            self.positions.extend(pt)
            self.normals.extend(normal)
        self.indices.extend((base, base + 1, base + 2))

    def add_quad(self, a: Vec3, b: Vec3, c: Vec3, d: Vec3, normal: Vec3 | None = None) -> None:
        self.add_tri(a, b, c, normal)
        self.add_tri(a, c, d, normal)

    def add_box(self, cx: float, cy: float, cz: float, sx: float, sy: float, sz: float) -> None:
        hx, hy, hz = sx * 0.5, sy * 0.5, sz * 0.5
        x0, x1 = cx - hx, cx + hx
        y0, y1 = cy - hy, cy + hy
        z0, z1 = cz - hz, cz + hz
        # +Y top
        self.add_quad((x0, y1, z1), (x1, y1, z1), (x1, y1, z0), (x0, y1, z0), (0, 1, 0))
        # -Y bottom
        self.add_quad((x0, y0, z0), (x1, y0, z0), (x1, y0, z1), (x0, y0, z1), (0, -1, 0))
        # +Z front
        self.add_quad((x0, y0, z1), (x1, y0, z1), (x1, y1, z1), (x0, y1, z1), (0, 0, 1))
        # -Z back
        self.add_quad((x1, y0, z0), (x0, y0, z0), (x0, y1, z0), (x1, y1, z0), (0, 0, -1))
        # +X right
        self.add_quad((x1, y0, z1), (x1, y0, z0), (x1, y1, z0), (x1, y1, z1), (1, 0, 0))
        # -X left
        self.add_quad((x0, y0, z0), (x0, y0, z1), (x0, y1, z1), (x0, y1, z0), (-1, 0, 0))

    def add_cylinder(
        self,
        cx: float,
        cy: float,
        cz: float,
        r_bottom: float,
        r_top: float,
        height: float,
        segs: int = 16,
        axis: str = "y",
    ) -> None:
        h0 = -height * 0.5
        h1 = height * 0.5

        def pt(rad: float, ang: float, h: float) -> Vec3:
            ca, sa = math.cos(ang), math.sin(ang)
            if axis == "y":
                # Negate sin(ang) on Z so increasing angle sweeps CCW around +Y (outward normals)
                return (cx + rad * ca, cy + h, cz - rad * sa)
            if axis == "x":
                return (cx + h, cy + rad * ca, cz + rad * sa)
            return (cx + rad * ca, cy + rad * sa, cz + h)

        for i in range(segs):
            a0 = (2.0 * math.pi * i) / segs
            a1 = (2.0 * math.pi * (i + 1)) / segs
            b0 = pt(r_bottom, a0, h0)
            b1 = pt(r_bottom, a1, h0)
            t1 = pt(r_top, a1, h1)
            t0 = pt(r_top, a0, h1)
            self.add_quad(b0, b1, t1, t0)
            if r_top > 1e-4:
                self.add_tri(pt(0, 0, h1), t0, t1)
            if r_bottom > 1e-4:
                self.add_tri(pt(0, 0, h0), b1, b0)

    def add_gear(
        self,
        cx: float,
        cy: float,
        cz: float,
        radius: float,
        thickness: float,
        teeth: int = 10,
        axis: str = "y",
    ) -> None:
        self.add_cylinder(cx, cy, cz, radius * 0.82, radius * 0.82, thickness, segs=teeth * 2, axis=axis)
        tooth_w = (2.0 * math.pi * radius) / (teeth * 2.5)
        for i in range(teeth):
            ang = (2.0 * math.pi * i) / teeth
            ca, sa = math.cos(ang), math.sin(ang)
            r_mid = radius * 0.96
            if axis == "y":
                tx, ty, tz = cx + r_mid * ca, cy, cz + r_mid * sa
                self.add_box(tx, ty, tz, tooth_w, thickness * 0.92, tooth_w)
            elif axis == "z":
                tx, ty, tz = cx + r_mid * ca, cy + r_mid * sa, cz
                self.add_box(tx, ty, tz, tooth_w, tooth_w, thickness * 0.92)
            else:
                tx, ty, tz = cx, cy + r_mid * ca, cz + r_mid * sa
                self.add_box(tx, ty, tz, thickness * 0.92, tooth_w, tooth_w)

    def add_ring(
        self,
        cx: float,
        cy: float,
        cz: float,
        major_r: float,
        tube_r: float,
        segs: int = 18,
    ) -> None:
        for i in range(segs):
            a0 = (2.0 * math.pi * i) / segs
            a1 = (2.0 * math.pi * (i + 1)) / segs
            am = 0.5 * (a0 + a1)
            px = cx + major_r * math.cos(am)
            pz = cz + major_r * math.sin(am)
            chord = 2.0 * major_r * math.sin(math.pi / segs)
            self.add_box(px, cy, pz, max(chord * 0.85, tube_r * 1.4), tube_r * 1.4, max(chord * 0.85, tube_r * 1.4))


class GLBScene:
    """Packs named PBR mesh groups into a spec-compliant glTF 2.0 .glb binary."""

    def __init__(self, name: str) -> None:
        self.name = name
        self.materials: list[dict[str, Any]] = []
        self.mat_index: dict[str, int] = {}
        # node_name -> list of (material_name, MeshBuilder)
        self.parts: dict[str, list[tuple[str, MeshBuilder]]] = {}
        self.part_translations: dict[str, Vec3] = {}

    def define_material(
        self,
        name: str,
        color: tuple[float, float, float, float],
        metallic: float = 0.65,
        roughness: float = 0.42,
        emissive: tuple[float, float, float] = (0.0, 0.0, 0.0),
    ) -> None:
        if name in self.mat_index:
            return
        self.mat_index[name] = len(self.materials)
        mat: dict[str, Any] = {
            "name": name,
            "pbrMetallicRoughness": {
                "baseColorFactor": list(color),
                "metallicFactor": metallic,
                "roughnessFactor": roughness,
            },
        }
        if any(c > 0 for c in emissive):
            mat["emissiveFactor"] = list(emissive)
        self.materials.append(mat)

    def part(self, node_name: str, mat_name: str, translation: Vec3 | None = None) -> MeshBuilder:
        mb = MeshBuilder()
        self.parts.setdefault(node_name, []).append((mat_name, mb))
        if translation is not None:
            self.part_translations[node_name] = translation
        return mb

    def write_glb(self, out_path: Path) -> int:
        bin_chunks = bytearray()
        buffer_views: list[dict[str, Any]] = []
        accessors: list[dict[str, Any]] = []
        meshes: list[dict[str, Any]] = []
        nodes: list[dict[str, Any]] = []
        root_children: list[int] = []

        def append_buf(raw: bytes, target: int) -> int:
            while len(bin_chunks) % 4 != 0:
                bin_chunks.append(0)
            offset = len(bin_chunks)
            bin_chunks.extend(raw)
            idx = len(buffer_views)
            buffer_views.append(
                {
                    "buffer": 0,
                    "byteOffset": offset,
                    "byteLength": len(raw),
                    "target": target,
                }
            )
            return idx

        for node_name, prim_specs in self.parts.items():
            primitives = []
            for mat_name, mb in prim_specs:
                if not mb.indices:
                    continue
                pos_bytes = struct.pack(f"<{len(mb.positions)}f", *mb.positions)
                nrm_bytes = struct.pack(f"<{len(mb.normals)}f", *mb.normals)
                idx_bytes = struct.pack(f"<{len(mb.indices)}I", *mb.indices)

                xs = mb.positions[0::3]
                ys = mb.positions[1::3]
                zs = mb.positions[2::3]
                vcount = len(xs)

                pos_bv = append_buf(pos_bytes, 34962)
                nrm_bv = append_buf(nrm_bytes, 34962)
                idx_bv = append_buf(idx_bytes, 34963)

                pos_acc = len(accessors)
                accessors.append(
                    {
                        "bufferView": pos_bv,
                        "componentType": 5126,
                        "count": vcount,
                        "type": "VEC3",
                        "min": [min(xs), min(ys), min(zs)],
                        "max": [max(xs), max(ys), max(zs)],
                    }
                )
                nrm_acc = len(accessors)
                accessors.append(
                    {
                        "bufferView": nrm_bv,
                        "componentType": 5126,
                        "count": vcount,
                        "type": "VEC3",
                    }
                )
                idx_acc = len(accessors)
                accessors.append(
                    {
                        "bufferView": idx_bv,
                        "componentType": 5125,
                        "count": len(mb.indices),
                        "type": "SCALAR",
                    }
                )
                primitives.append(
                    {
                        "attributes": {"POSITION": pos_acc, "NORMAL": nrm_acc},
                        "indices": idx_acc,
                        "material": self.mat_index[mat_name],
                    }
                )

            if not primitives:
                continue
            mesh_idx = len(meshes)
            meshes.append({"name": f"{node_name}_mesh", "primitives": primitives})
            node_idx = len(nodes)
            node_def: dict[str, Any] = {"name": node_name, "mesh": mesh_idx}
            if node_name in self.part_translations:
                node_def["translation"] = list(self.part_translations[node_name])
            nodes.append(node_def)
            root_children.append(node_idx)

        root_idx = len(nodes)
        nodes.append({"name": self.name, "children": root_children})

        while len(bin_chunks) % 4 != 0:
            bin_chunks.append(0)

        gltf_doc = {
            "asset": {"version": "2.0", "generator": "Pipe Gremlin Industrial Asset Compiler"},
            "scene": 0,
            "scenes": [{"name": self.name, "nodes": [root_idx]}],
            "nodes": nodes,
            "meshes": meshes,
            "materials": self.materials,
            "buffers": [{"byteLength": len(bin_chunks)}],
            "bufferViews": buffer_views,
            "accessors": accessors,
        }

        json_bytes = json.dumps(gltf_doc, separators=(",", ":")).encode("utf-8")
        while len(json_bytes) % 4 != 0:
            json_bytes += b" "

        total_len = 12 + 8 + len(json_bytes) + 8 + len(bin_chunks)
        header = struct.pack("<III", 0x46546C67, 2, total_len)
        j_chunk = struct.pack("<II", len(json_bytes), 0x4E4F534A) + json_bytes
        b_chunk = struct.pack("<II", len(bin_chunks), 0x004E4942) + bytes(bin_chunks)

        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_bytes(header + j_chunk + b_chunk)
        return total_len


def _add_common_materials(s: GLBScene) -> None:
    s.define_material("iron_dark", (0.11, 0.14, 0.19, 1.0), metallic=0.82, roughness=0.45)
    s.define_material("steel_body", (0.20, 0.25, 0.33, 1.0), metallic=0.75, roughness=0.38)
    s.define_material("steel_light", (0.36, 0.42, 0.52, 1.0), metallic=0.85, roughness=0.30)
    s.define_material("copper_pipe", (0.72, 0.43, 0.24, 1.0), metallic=0.88, roughness=0.28)
    s.define_material("hazard_amber", (0.95, 0.62, 0.08, 1.0), metallic=0.35, roughness=0.45)
    s.define_material("paint_cyan", (0.12, 0.55, 0.68, 1.0), metallic=0.45, roughness=0.38)
    s.define_material("paint_violet", (0.42, 0.30, 0.72, 1.0), metallic=0.45, roughness=0.38)
    s.define_material("paint_emerald", (0.09, 0.56, 0.40, 1.0), metallic=0.45, roughness=0.38)
    s.define_material("paint_coral", (0.76, 0.36, 0.18, 1.0), metallic=0.45, roughness=0.38)
    s.define_material("glow_amber", (1.0, 0.72, 0.15, 1.0), metallic=0.1, roughness=0.2, emissive=(1.0, 0.65, 0.1))
    s.define_material("glow_cyan", (0.20, 0.90, 1.0, 1.0), metallic=0.1, roughness=0.2, emissive=(0.15, 0.85, 1.0))
    s.define_material("glow_violet", (0.72, 0.52, 1.0, 1.0), metallic=0.1, roughness=0.2, emissive=(0.65, 0.42, 1.0))
    s.define_material("glow_emerald", (0.14, 0.95, 0.62, 1.0), metallic=0.1, roughness=0.2, emissive=(0.10, 0.90, 0.55))
    s.define_material("glow_coral", (1.0, 0.56, 0.24, 1.0), metallic=0.1, roughness=0.2, emissive=(1.0, 0.48, 0.18))


def build_extractor_drill() -> GLBScene:
    """Factorio Electric Mining Drill / Data Extractor."""
    s = GLBScene("extractor_drill")
    _add_common_materials(s)

    base = s.part("chassis_base", "iron_dark")
    base.add_box(0, 0.12, 0, 2.35, 0.24, 2.1)
    for sx in (-0.98, 0.98):
        for sz in (-0.86, 0.86):
            base.add_box(sx, 0.72, sz, 0.22, 1.2, 0.22)
    base.add_box(0, 1.38, 0, 2.15, 0.16, 1.85)  # overhead gantry crown

    body = s.part("chassis_body", "steel_body")
    body.add_box(-0.55, 0.68, 0, 0.82, 0.88, 1.25)  # intake power unit
    body.add_box(0.85, 0.55, 0, 0.52, 0.54, 0.78)   # output discharge chute
    body.add_cylinder(-0.55, 1.35, 0, 0.42, 0.55, 0.42, segs=12)  # ore intake hopper

    trim = s.part("chassis_trim", "hazard_amber")
    trim.add_box(0, 0.26, 1.02, 2.28, 0.10, 0.08)
    trim.add_box(0, 0.26, -1.02, 2.28, 0.10, 0.08)
    trim.add_box(0, 1.49, 0.88, 2.08, 0.08, 0.08)
    trim.add_box(0, 1.49, -0.88, 2.08, 0.08, 0.08)

    pipes = s.part("chassis_pipes", "copper_pipe")
    pipes.add_cylinder(0.25, 1.15, 0.65, 0.08, 0.08, 1.1, segs=10, axis="x")
    pipes.add_cylinder(0.25, 1.15, -0.65, 0.08, 0.08, 1.1, segs=10, axis="x")

    rotor = s.part("part_rotor", "steel_light", translation=(0.15, 0.0, 0.0))
    rotor.add_cylinder(0.0, 0.72, 0.0, 0.14, 0.36, 0.96, segs=12)  # drill augur cone centered on shaft
    rotor.add_gear(0.0, 1.18, 0.0, 0.44, 0.14, teeth=10)

    core = s.part("part_core", "glow_amber")
    core.add_cylinder(-0.55, 1.66, 0, 0.18, 0.18, 0.22, segs=12)  # beacon light
    core.add_box(-0.55, 0.72, 0.64, 0.48, 0.18, 0.06)
    return s


def build_sql_smelter() -> GLBScene:
    """Factorio Electric Arc Furnace / SQL Smelter."""
    s = GLBScene("sql_smelter")
    _add_common_materials(s)

    base = s.part("chassis_base", "iron_dark")
    base.add_box(0, 0.14, 0, 2.4, 0.28, 2.15)
    base.add_box(0, 0.86, 0, 1.85, 1.18, 1.65)
    # Cooling fins along furnace sides
    for i in range(-2, 3):
        base.add_box(i * 0.34, 0.88, 0.87, 0.10, 0.96, 0.12)
        base.add_box(i * 0.34, 0.88, -0.87, 0.10, 0.96, 0.12)

    body = s.part("chassis_body", "steel_body")
    body.add_box(0, 1.54, 0, 1.55, 0.26, 1.38)
    # Twin exhaust smokestacks
    body.add_cylinder(-0.48, 2.05, -0.35, 0.20, 0.17, 0.95, segs=14)
    body.add_cylinder(0.48, 2.05, -0.35, 0.20, 0.17, 0.95, segs=14)
    # Intake & output manifolds
    body.add_box(-1.08, 0.56, 0, 0.34, 0.48, 0.72)
    body.add_box(1.08, 0.56, 0, 0.34, 0.48, 0.72)

    accent = s.part("chassis_accent", "paint_cyan")
    accent.add_cylinder(-0.48, 2.38, -0.35, 0.22, 0.22, 0.12, segs=14)
    accent.add_cylinder(0.48, 2.38, -0.35, 0.22, 0.22, 0.12, segs=14)
    accent.add_box(0, 1.68, 0.65, 1.48, 0.08, 0.10)

    rotor = s.part("part_rotor", "steel_light", translation=(0.0, 0.0, 0.22))
    rotor.add_gear(0.0, 1.72, 0.0, 0.42, 0.12, teeth=12)

    core = s.part("part_core", "glow_cyan")
    core.add_box(0, 0.84, 0.86, 1.12, 0.46, 0.09)  # plasma smelting window
    core.add_box(0, 0.84, -0.86, 1.12, 0.46, 0.09)
    core.add_cylinder(-0.48, 2.54, -0.35, 0.13, 0.13, 0.06, segs=12)
    core.add_cylinder(0.48, 2.54, -0.35, 0.13, 0.13, 0.06, segs=12)
    return s


def build_python_refinery() -> GLBScene:
    """Factorio Assembling Machine 3 + Chemical Plant / Python ML Refinery."""
    s = GLBScene("python_refinery")
    _add_common_materials(s)

    base = s.part("chassis_base", "iron_dark")
    base.add_box(0, 0.14, 0, 2.4, 0.28, 2.15)
    base.add_cylinder(0, 0.58, 0, 1.02, 0.94, 0.62, segs=8)

    body = s.part("chassis_body", "steel_body")
    body.add_box(-0.72, 0.95, 0.55, 0.68, 0.88, 0.62)
    body.add_box(0.72, 0.95, 0.55, 0.68, 0.88, 0.62)
    body.add_box(-1.08, 0.52, 0, 0.30, 0.42, 0.68)
    body.add_box(1.08, 0.52, 0, 0.30, 0.42, 0.68)

    accent = s.part("chassis_accent", "paint_violet")
    accent.add_box(0, 0.30, 1.04, 2.28, 0.09, 0.09)
    accent.add_box(0, 0.30, -1.04, 2.28, 0.09, 0.09)
    # Distillation column caps
    accent.add_cylinder(-0.45, 1.88, -0.38, 0.28, 0.20, 0.20, segs=12)
    accent.add_cylinder(0.45, 1.88, -0.38, 0.28, 0.20, 0.20, segs=12)

    pipes = s.part("chassis_pipes", "copper_pipe")
    pipes.add_cylinder(0, 1.72, -0.38, 0.07, 0.07, 0.9, segs=10, axis="x")

    rotor = s.part("part_rotor", "steel_light", translation=(0.0, 0.0, 0.12))
    rotor.add_gear(0.0, 1.06, 0.0, 0.56, 0.14, teeth=12)
    rotor.add_gear(0.0, 1.24, 0.0, 0.30, 0.12, teeth=8)

    core = s.part("part_core", "glow_violet")
    core.add_cylinder(-0.45, 1.32, -0.38, 0.22, 0.22, 0.92, segs=14)
    core.add_cylinder(0.45, 1.32, -0.38, 0.22, 0.22, 0.92, segs=14)
    core.add_cylinder(0.0, 1.36, 0.12, 0.16, 0.16, 0.14, segs=12)
    return s


def build_quality_scanner() -> GLBScene:
    """Factorio Circuit-Network Quality Assay Arch / Scanner."""
    s = GLBScene("quality_scanner")
    _add_common_materials(s)

    base = s.part("chassis_base", "iron_dark")
    base.add_box(0, 0.12, 0, 2.35, 0.24, 2.0)
    # Conveyor pass-through deck
    base.add_box(0, 0.34, 0, 2.25, 0.18, 0.95)

    body = s.part("chassis_body", "steel_body")
    # Heavy steel scanner portal towers (front & back of belt)
    body.add_box(0, 1.05, 0.72, 1.15, 1.62, 0.42)
    body.add_box(0, 1.05, -0.72, 1.15, 1.62, 0.42)
    body.add_box(0, 1.78, 0, 1.22, 0.30, 1.88)  # overhead gantry bridge

    accent = s.part("chassis_accent", "paint_emerald")
    accent.add_box(0, 1.96, 0, 1.08, 0.10, 1.72)
    accent.add_box(0, 0.26, 0.98, 2.25, 0.08, 0.08)
    accent.add_box(0, 0.26, -0.98, 2.25, 0.08, 0.08)

    rotor = s.part("part_rotor", "steel_light")
    # Spinning telemetry radar dish on top of arch
    rotor.add_cylinder(0, 2.18, 0, 0.07, 0.07, 0.34, segs=10)
    rotor.add_box(0, 2.34, 0, 0.76, 0.16, 0.10)
    rotor.add_box(0.32, 2.34, 0, 0.12, 0.24, 0.22)

    core = s.part("part_core", "glow_emerald")
    # Laser inspection curtains under the arch
    core.add_box(0, 1.56, 0, 0.14, 0.10, 1.12)
    core.add_box(0.58, 1.25, 0.72, 0.08, 0.65, 0.16)
    core.add_box(-0.58, 1.25, 0.72, 0.08, 0.65, 0.16)
    return s


def build_export_silo() -> GLBScene:
    """Factorio Logistics Storage Silo / Data Activation Rocket Pad."""
    s = GLBScene("export_silo")
    _add_common_materials(s)

    base = s.part("chassis_base", "iron_dark")
    base.add_box(0, 0.15, 0, 2.42, 0.30, 2.15)
    base.add_box(-1.05, 0.56, 0, 0.34, 0.46, 0.74)  # intake manifold

    body = s.part("chassis_body", "steel_body")
    body.add_cylinder(0.10, 1.18, 0, 0.78, 0.74, 1.78, segs=18)
    # Structural reinforcement rings around silo
    for ry in (0.58, 1.05, 1.52, 1.95):
        body.add_cylinder(0.10, ry, 0, 0.85, 0.85, 0.10, segs=18)
    # Side service gantry tower
    body.add_box(-0.85, 1.15, -0.68, 0.32, 1.78, 0.32)

    accent = s.part("chassis_accent", "paint_coral")
    accent.add_cylinder(0.10, 2.16, 0, 0.72, 0.36, 0.34, segs=18)
    accent.add_box(0, 0.31, 1.04, 2.32, 0.09, 0.09)
    accent.add_box(0, 0.31, -1.04, 2.32, 0.09, 0.09)

    rotor = s.part("part_rotor", "steel_light", translation=(0.10, 0.0, 0.0))
    rotor.add_ring(0.0, 2.26, 0.0, 0.56, 0.06, segs=12)

    core = s.part("part_core", "glow_coral")
    core.add_cylinder(0.10, 2.44, 0, 0.24, 0.16, 0.24, segs=14)
    core.add_box(0.88, 1.18, 0, 0.08, 1.12, 0.22)  # vertical level gauge
    return s


def build_agent_drone() -> GLBScene:
    """2026 Frontier AI Autonomous Factory Construction Drone."""
    s = GLBScene("agent_drone")
    _add_common_materials(s)

    body = s.part("chassis_body", "steel_body")
    body.add_cylinder(0, 0.0, 0, 0.42, 0.34, 0.26, segs=6)  # hexagonal armored core
    # 4 quadcopter rotor arms
    for ang_deg in (45, 135, 225, 315):
        a = math.radians(ang_deg)
        body.add_box(math.cos(a) * 0.42, 0.04, math.sin(a) * 0.42, 0.42, 0.07, 0.09)
    # Underside repair claws
    body.add_box(-0.16, -0.22, 0, 0.06, 0.22, 0.08)
    body.add_box(0.16, -0.22, 0, 0.06, 0.22, 0.08)

    rotor = s.part("part_rotor", "steel_light")
    rotor.add_ring(0, 0.16, 0, 0.58, 0.04, segs=16)
    rotor.add_box(0, 0.18, 0, 1.12, 0.03, 0.08)
    rotor.add_box(0, 0.18, 0, 0.08, 0.03, 1.12)

    core = s.part("part_core", "glow_violet")
    core.add_cylinder(0, -0.02, 0, 0.22, 0.22, 0.30, segs=12)
    return s


def build_conveyor_pylon() -> GLBScene:
    """Industrial Conveyor Belt Support Pylon."""
    s = GLBScene("conveyor_pylon")
    _add_common_materials(s)
    base = s.part("chassis_base", "iron_dark")
    base.add_box(0, 0.08, 0, 0.52, 0.16, 0.72)
    base.add_box(0, 0.28, 0.26, 0.16, 0.36, 0.10)
    base.add_box(0, 0.28, -0.26, 0.16, 0.36, 0.10)
    trim = s.part("chassis_trim", "hazard_amber")
    trim.add_box(0, 0.44, 0, 0.24, 0.08, 0.64)
    return s


def compile_all(out_dir: Path) -> list[tuple[str, int]]:
    builders = [
        ("extractor_drill.glb", build_extractor_drill),
        ("sql_smelter.glb", build_sql_smelter),
        ("python_refinery.glb", build_python_refinery),
        ("quality_scanner.glb", build_quality_scanner),
        ("export_silo.glb", build_export_silo),
        ("agent_drone.glb", build_agent_drone),
        ("conveyor_pylon.glb", build_conveyor_pylon),
    ]
    results = []
    for fname, fn in builders:
        scene = fn()
        nbytes = scene.write_glb(out_dir / fname)
        results.append((fname, nbytes))
    return results


if __name__ == "__main__":
    root = Path(__file__).resolve().parent.parent
    target = root / "pipe_gremlin" / "static" / "assets" / "models"
    res = compile_all(target)
    for fname, sz in res:
        print(f"Compiled {fname:24s} -> {sz:,} bytes")
