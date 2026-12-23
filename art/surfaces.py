"""What things are made of: paint that chips, metal that shines, and dirt in every corner."""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass

import bpy

#: The colours of the world, the same as in world/src/scene/palette.ts.
CREAM, BOTTLE, RUST, MUSTARD, SLATE, TEAL, WINE = 0xE9DFC3, 0x2C5F4C, 0xB04E2B, 0xCF9A2F, 0x41587D, 0x3C8089, 0x7E2F3C
STEEL, IRON, RUBBER, BRASS, HIVIS, CONCRETE = 0x9AA29D, 0x3C4341, 0x2B2F2E, 0xC7973F, 0xF26A2B, 0xA6A293

Number = "Value | float"


def linear(color: int) -> tuple[float, float, float]:
    def channel(c: float) -> float:
        return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4

    return tuple(channel((color >> shift & 255) / 255) for shift in (16, 8, 0))


class Value:
    """Something that differs from place to place on a surface. It can be calculated with."""

    def __init__(self, graph: Graph, socket: bpy.types.NodeSocket) -> None:
        self.graph, self.socket = graph, socket

    def __add__(self, other: Number) -> Value:
        return self.graph.math("ADD", self, other)

    def __sub__(self, other: Number) -> Value:
        return self.graph.math("SUBTRACT", self, other)

    def __rsub__(self, other: Number) -> Value:
        return self.graph.math("SUBTRACT", other, self)

    def __mul__(self, other: Number) -> Value:
        return self.graph.math("MULTIPLY", self, other)

    __radd__, __rmul__ = __add__, __mul__


class Graph:
    """Writes Blender's shader nodes as ordinary sums."""

    def __init__(self, tree: bpy.types.NodeTree) -> None:
        self.tree = tree
        tree.nodes.clear()
        geometry = self.node("ShaderNodeNewGeometry")
        self.position = geometry.outputs["Position"]
        split, normal = self.node("ShaderNodeSeparateXYZ", {0: self.position}), self.node("ShaderNodeSeparateXYZ", {0: geometry.outputs["Normal"]})
        self.x, self.y, self.z = (Value(self, o) for o in split.outputs)
        self.up = Value(self, normal.outputs[2])
        #: 1 in the open, darker in corners.
        self.open = self.reach(0.45)
        self.tight = self.reach(0.12)
        #: 1 on edges that stick out, where paint wears off first.
        self.edge = 1 - self.reach(0.06, inside=True)
        #: Every part has its own number.
        part = self.node("ShaderNodeAttribute", attribute_name="part")
        self.part = Value(self, self.node("ShaderNodeTexWhiteNoise", {"W": part.outputs["Fac"]}, noise_dimensions="1D").outputs["Value"])

    def node(self, kind: str, inputs: dict | None = None, **settings: object) -> bpy.types.Node:
        node = self.tree.nodes.new(kind)
        for name, value in settings.items():
            setattr(node, name, value)
        for name, value in (inputs or {}).items():
            self.plug(node.inputs[name], value)
        return node

    def plug(self, socket: bpy.types.NodeSocket, value: object) -> None:
        if isinstance(value, Value):
            value = value.socket
        if isinstance(value, bpy.types.NodeSocket):
            self.tree.links.new(value, socket)
        else:
            socket.default_value = value

    def math(self, what: str, a: Number, b: Number = 0.0, clamp: bool = False) -> Value:
        return Value(self, self.node("ShaderNodeMath", {0: a, 1: b}, operation=what, use_clamp=clamp).outputs[0])

    def reach(self, distance: float, inside: bool = False) -> Value:
        return Value(self, self.node("ShaderNodeAmbientOcclusion", {"Distance": distance}, inside=inside, samples=8).outputs["AO"])

    def smooth(self, value: Number, low: float, high: float) -> Value:
        """0 below `low`, 1 above `high`, and a soft step in between."""
        return Value(self, self.node("ShaderNodeMapRange", {"Value": value, "From Min": low, "From Max": high}, interpolation_type="SMOOTHSTEP").outputs[0])

    def noise(self, scale: float, detail: float = 3, stretch: tuple[float, float, float] = (1, 1, 1), seed: float = 0) -> Value:
        where = self.node("ShaderNodeMapping", {"Vector": self.position, "Location": (seed * 7.3, seed * 3.1, seed * 5.7), "Scale": stretch})
        return Value(self, self.node("ShaderNodeTexNoise", {"Vector": where.outputs[0], "Scale": scale, "Detail": detail, "Roughness": 0.58}).outputs[0])

    def cracks(self, scale: float) -> Value:
        return Value(self, self.node("ShaderNodeTexVoronoi", {"Vector": self.position, "Scale": scale}, feature="DISTANCE_TO_EDGE").outputs[0])

    def cells(self, scale: float) -> Value:
        return Value(self, self.node("ShaderNodeTexVoronoi", {"Vector": self.position, "Scale": scale}).outputs[0])

    def color(self, color: int, light: Number = 1.0) -> Value:
        made = self.node("ShaderNodeCombineColor", {0: linear(color)[0], 1: linear(color)[1], 2: linear(color)[2]})
        return self.lit(Value(self, made.outputs[0]), light)

    def lit(self, color: Value, light: Number) -> Value:
        """A colour, made lighter or darker."""
        return Value(self, self.node("ShaderNodeVectorMath", {0: color, "Scale": light}, operation="SCALE").outputs[0])

    def mix(self, a: Value, b: Value | int, how_much: Number) -> Value:
        node = self.node("ShaderNodeMix", data_type="RGBA", clamp_factor=True)
        named = {s.identifier: s for s in node.inputs}
        for name, value in (("Factor_Float", how_much), ("A_Color", a), ("B_Color", self.color(b) if isinstance(b, int) else b)):
            self.plug(named[name], value)
        return Value(self, next(s for s in node.outputs if s.identifier == "Result_Color"))

    def blend(self, a: Number, b: Number, how_much: Value) -> Value:
        return a * (1 - how_much) + how_much * b if isinstance(a, Value) else (1 - how_much) * a + how_much * b


@dataclass
class Look:
    color: Value
    rough: Number
    metal: Number = 0.0
    #: Bumps and dents, in units.
    height: Number = 0.0


def weathered(g: Graph, look: Look, dirt: float = 1) -> Look:
    """Dirt collects in corners and near the ground, and dust on top."""
    patches = g.noise(2.6, 4, seed=1)
    corner = g.smooth(1 - g.open + (patches - 0.5) * 0.5, 0.3, 0.95) * 0.75 * dirt
    seam = g.smooth(1 - g.tight, 0.25, 0.8) * 0.7 * dirt
    mud = g.smooth(1.15 - g.z + (g.noise(5, 5, seed=2) - 0.5) * 1.3, 0.35, 1.2) * 0.55 * dirt
    runs = g.smooth(g.noise(1, 3, (9, 9, 0.7), seed=3), 0.56, 0.74) * g.smooth(1 - g.up, 0.6, 0.95) * 0.3 * dirt
    dust = g.smooth(g.up, 0.75, 0.98) * g.smooth(patches, 0.35, 0.75) * 0.2 * dirt
    color = g.mix(look.color, 0x8B7A5A, dust)
    color = g.mix(color, 0x6B5637, mud)
    color = g.mix(color, 0x2A231B, runs)
    color = g.mix(color, 0x241E18, g.math("MAXIMUM", corner, seam))
    grime = g.math("MAXIMUM", g.math("MAXIMUM", corner, mud), g.math("MAXIMUM", dust, runs))
    return Look(g.lit(color, 0.6 + 0.4 * g.open), g.blend(look.rough, 0.88, grime), look.metal * (1 - grime) if isinstance(look.metal, Value) else (1 - grime) * look.metal, look.height)


def paint(color: int | Callable[[Graph], Value], wear: float = 0.5, gloss: float = 0.6) -> Callable[[Graph], Look]:
    """Thin things are nothing but edges, so those need paint without any wear."""

    def surface(g: Graph) -> Look:
        patches, grain = g.noise(1.7, 4), g.noise(11, 5, seed=5)
        base = g.color(color) if isinstance(color, int) else color(g)
        base = g.lit(base, 0.86 + 0.2 * patches + (g.part - 0.5) * 0.1)
        rough = 1 - gloss + patches * 0.14
        if not wear:
            return weathered(g, Look(base, rough, 0.0, grain * 0.001), 0.7)
        # Edges fade first, then the paint chips off, first down to the primer and then to the metal.
        faded = g.mix(base, 0xF3EAD2, g.smooth(g.edge, 0.12, 0.6) * 0.34)
        worn = g.edge * 1.15 + (grain - 0.5) * 1.9 + (patches - 0.5) * 0.5
        primer, bare = g.smooth(worn, 1.08 - wear * 0.6, 1.14 - wear * 0.6), g.smooth(worn, 1.2 - wear * 0.6, 1.26 - wear * 0.6)
        chipped = g.mix(g.mix(faded, 0x6E5A48, primer), 0x8E918C, bare)
        dents = g.noise(3.3, 2, seed=8) * 0.012 + grain * 0.0022
        return weathered(g, Look(chipped, g.blend(rough, 0.42, bare), bare * 0.85, dents - primer * 0.006))

    return surface


def metal(color: int, rough: float, tarnish: int = 0x3A2A1C, shine: float = 0.9, dirt: float = 0.9) -> Callable[[Graph], Look]:
    def surface(g: Graph) -> Look:
        patches, grain = g.noise(2.3, 5, seed=4), g.noise(16, 4, seed=6)
        base = g.lit(g.color(color), 0.8 + 0.32 * patches + (g.part - 0.5) * 0.12)
        old = g.smooth(patches + (1 - g.open) * 0.7, 0.62, 0.95) * 0.5
        base = g.mix(g.mix(base, tarnish, old), g.lit(g.color(color), 1.55), g.smooth(g.edge, 0.1, 0.6) * 0.5)
        return weathered(g, Look(base, g.blend(rough + grain * 0.2 - 0.06, 0.75, old), (1 - old * 0.6) * shine, grain * 0.0025), dirt)

    return surface


def matte(color: int, rough: float, bumps: float = 0.004, light: float = 0.3, dirt: float = 0.8) -> Callable[[Graph], Look]:
    """Rubber, cloth and everything else that doesn't shine."""

    def surface(g: Graph) -> Look:
        grain = g.noise(18, 4, seed=7)
        base = g.lit(g.color(color), 0.85 + 0.3 * g.noise(2.4, 3, seed=9))
        base = g.mix(base, g.lit(g.color(color), 1 + light * 3), g.smooth(g.edge, 0.15, 0.7) * 0.5)
        return weathered(g, Look(base, rough + grain * 0.1, 0.0, grain * bumps), dirt)

    return surface


def skin(color: int, dark: int, warm: int, rough: float = 0.5) -> Callable[[Graph], Look]:
    """A little warmer here and there, and never quite black in the folds."""

    def surface(g: Graph) -> Look:
        blotches, grain = g.noise(5, 4, seed=21), g.noise(30, 3, seed=22)
        base = g.mix(g.color(color), dark, g.smooth(blotches, 0.5, 0.75) * 0.35 + g.smooth(0.2 - g.up, 0, 1.2) * 0.35)
        base = g.mix(base, 0xFFFFFF, g.smooth(g.up, 0.1, 1.0) * 0.1)
        base = g.mix(base, warm, g.smooth(g.noise(2.2, 2, seed=25), 0.52, 0.8) * 0.3)
        base = g.mix(base, dark, g.smooth(1 - g.tight, 0.15, 0.7) * 0.75)
        return Look(g.lit(base, 0.72 + 0.28 * g.open), rough + grain * 0.12, 0.0, grain * 0.002 + blotches * 0.004)

    return surface


def cloth(color: int, fold: float = 0.012) -> Callable[[Graph], Look]:
    def surface(g: Graph) -> Look:
        folds, weave = g.noise(4.5, 2, seed=23), g.noise(60, 2, seed=24)
        base = g.lit(g.color(color), 0.72 + 0.34 * folds + weave * 0.18)
        base = g.mix(base, 0x1E1A18, g.smooth(1 - g.tight, 0.2, 0.8) * 0.55)
        return Look(g.lit(base, 0.66 + 0.34 * g.open), 0.9, 0.0, folds * fold + weave * 0.0015)

    return surface


def leaves(color: int, light: int) -> Callable[[Graph], Look]:
    """Every tuft has its own green, and the sun gets to the top first."""

    def surface(g: Graph) -> Look:
        patches, grain = g.noise(3.2, 3, seed=31), g.noise(15, 4, seed=32)
        base = g.mix(g.color(color), light, g.smooth(g.up + (patches - 0.5) * 1.2, -0.1, 1.0) * 0.75 + (g.part - 0.5) * 0.3)
        base = g.lit(base, 0.8 + 0.3 * grain + 0.25 * patches)
        return Look(g.lit(base, 0.66 + 0.34 * g.open), 0.85, 0.0, grain * 0.04)

    return surface


def bark(color: int) -> Callable[[Graph], Look]:
    def surface(g: Graph) -> Look:
        lines, grain = g.noise(7, 4, (1, 1, 0.16), seed=33), g.noise(20, 3, seed=34)
        base = g.lit(g.color(color), 0.45 + 0.85 * lines + grain * 0.2)
        base = g.mix(base, 0x6E7A46, g.smooth(g.noise(3, 3, seed=35) + (0.7 - g.z) * 0.25, 0.55, 0.75) * 0.5)
        return Look(g.lit(base, 0.5 + 0.5 * g.open), 0.95, 0.0, lines * 0.05)

    return surface


def stone(color: int, moss: float = 0.7) -> Callable[[Graph], Look]:
    def surface(g: Graph) -> Look:
        patches, grain = g.noise(2.2, 5, seed=36), g.noise(18, 5, seed=37)
        base = g.lit(g.color(color), 0.72 + 0.34 * patches + 0.22 * grain)
        base = g.mix(base, 0xD9D3BF, g.smooth(g.edge + (grain - 0.5) * 0.6, 0.12, 0.6) * 0.5)
        base = g.mix(base, 0x7C8446, g.smooth(g.up + (patches - 0.5) * 2.2 + (grain - 0.5) * 0.5, 0.75, 1.0) * moss)
        base = g.mix(base, 0x6B5B3C, g.smooth(0.28 - g.z, 0, 0.3) * 0.5)
        return Look(g.lit(base, 0.55 + 0.45 * g.open), 0.92, 0.0, grain * 0.02 + patches * 0.03)

    return surface


def grown(low: int, high: int, height: float) -> Callable[[Graph], Look]:
    """Dark at the root and light at the tip."""

    def surface(g: Graph) -> Look:
        base = g.mix(g.color(low), high, g.smooth(g.z + (g.part - 0.5) * height * 0.4, 0, height))
        return Look(g.lit(base, 0.9 + (g.part - 0.5) * 0.3), 0.95)

    return surface


def concrete(color: int) -> Callable[[Graph], Look]:
    def surface(g: Graph) -> Look:
        patches, grain = g.noise(0.9, 5, seed=11), g.noise(26, 4, seed=12)
        base = g.lit(g.color(color), 0.72 + 0.36 * patches + grain * 0.16)
        pores = g.smooth(g.cells(9), 0.16, 0.05)
        crack = g.smooth(g.cracks(0.75) + (g.noise(6, 3) - 0.5) * 0.12, 0.022, 0.006) * g.smooth(patches, 0.5, 0.62)
        stain = g.smooth(g.noise(1.3, 4, seed=14), 0.6, 0.8) * 0.4
        base = g.mix(g.mix(base, 0x5D5748, stain), 0x4A463C, g.math("MAXIMUM", pores * 0.35, crack * 0.8))
        base = g.mix(base, 0xD8D2C0, g.smooth(g.edge + (grain - 0.5) * 0.8, 0.35, 0.7) * 0.5)
        return weathered(g, Look(base, 0.86, 0.0, grain * 0.006 - crack * 0.02 - pores * 0.006), 0.7)

    return surface


def wood(color: int) -> Callable[[Graph], Look]:
    def surface(g: Graph) -> Look:
        fibre = g.noise(3, 5, (1, 7, 7), seed=15)
        base = g.lit(g.color(color), 0.6 + 0.75 * fibre + (g.part - 0.5) * 0.3)
        base = g.mix(base, 0xE2C793, g.smooth(g.edge, 0.1, 0.6) * 0.35)
        return weathered(g, Look(base, 0.82, 0.0, fibre * 0.012), 0.8)

    return surface


def planks(color: int, width: float) -> Callable[[Graph], Look]:
    """A floor of boards next to each other."""

    def surface(g: Graph) -> Look:
        look = wood(color)(g)
        gap = g.smooth(g.math("PINGPONG", g.y, width / 2), 0.012, 0.004)
        board = Value(g, g.node("ShaderNodeTexWhiteNoise", {"W": g.math("FLOOR", g.y * (1 / width))}, noise_dimensions="1D").outputs["Value"])
        color_ = g.mix(g.lit(look.color, 0.78 + board * 0.4), 0x1C1712, gap)
        return Look(color_, look.rough, look.metal, look.height - gap * 0.02)

    return surface


def stripes(a: int, b: int, width: float) -> Callable[[Graph], Value]:
    """Runs at an angle, whichever way the surface looks."""

    def color(g: Graph) -> Value:
        across = g.math("PINGPONG", g.x + g.y * 0.999 + g.z, width)
        return g.mix(g.color(a), b, g.smooth(across, width * 0.47, width * 0.53))

    return color


SURFACES: dict[str, Callable[[Graph], Look]] = {
    "green": paint(BOTTLE),
    "cream": paint(CREAM, wear=0.45),
    "rust": paint(RUST, wear=0.6),
    "mustard": paint(MUSTARD),
    "slate": paint(SLATE),
    "teal": paint(TEAL),
    "wine": paint(WINE),
    "orange": paint(HIVIS, wear=0.45),
    "white": paint(0xF4F1E6, wear=0.4),
    "black": paint(0x23282A, wear=0.4),
    "hazard": paint(stripes(0xE0A52E, 0x23211E, 0.26), wear=0.55),
    "enamel": paint(CREAM, wear=0, gloss=0.72),
    "white enamel": paint(0xF7F4E9, wear=0, gloss=0.75),
    "black enamel": paint(0x23282A, wear=0, gloss=0.72),
    "orange enamel": paint(HIVIS, wear=0, gloss=0.72),
    "yellow enamel": paint(0xE0A52E, wear=0, gloss=0.72),
    "purple enamel": paint(0x8D54B8, wear=0, gloss=0.72),
    "sheet steel": metal(STEEL, 0.36, dirt=0.6),
    "scorched": matte(0x2A2623, 0.95, bumps=0.006, light=0.1),
    "leaves": leaves(0x6E7F3C, 0xA4AA5B),
    "leaves below": leaves(0x57672F, 0x8E9B50),
    "bush below": leaves(0x616E33, 0x98994D),
    "needles": leaves(0x4A6641, 0x8CA264),
    "bush": leaves(0x73803C, 0xA5A659),
    "bark": bark(0x7A5C3E),
    "stone": stone(0x9A978A),
    "grass": grown(0x6C7A42, 0xB2B66E, 0.5),
    "stem": grown(0x6C7A42, 0x93A157, 0.4),
    "petal": matte(0xF6EED8, 0.8, light=0.2, dirt=0),
    "pollen": matte(0xE9B73F, 0.8, light=0.2, dirt=0),
    "ore": paint(0xF4F4F0, wear=0, gloss=0.62),
    "window": paint(0x5FA9BC, wear=0, gloss=0.9),
    "pale": paint(0xF2F2EE, wear=0.35),
    "pale frame": paint(0xC2C2BC, wear=0, gloss=0.5),
    "steel": metal(STEEL, 0.36),
    "iron": metal(IRON, 0.52, tarnish=0x2B211A, shine=0.55),
    "brass": metal(BRASS, 0.3, tarnish=0x54391A),
    "copper": metal(0xC1764A, 0.32, tarnish=0x3F5B4C),
    "rubber": matte(RUBBER, 0.8),
    "dark": matte(0x15181A, 0.95, light=0, dirt=0.2),
    "concrete": concrete(CONCRETE),
    "wood": wood(0xB58A55),
    "planks": planks(0x9A7B55, 0.36),
    "earth": matte(0x6F5A3C, 0.95, bumps=0.02, light=0.15),
    "cloth": matte(0xC9B48A, 0.95, bumps=0.008, light=0.2),
    "leaf": matte(0x5F8A45, 0.7, light=0.35, dirt=0.3),
    "gremlin": skin(0x9A5CC8, 0x4C2674, 0xE08ABF),
    "gremlin dark": skin(0x71409B, 0x371A56, 0xB05FA0),
    "ear": skin(0xE79DBC, 0x8E4A86, 0xFFC4C4),
    "tooth": skin(0xFBF5E2, 0xB59F78, 0xFFFFFF, rough=0.3),
    "eye": paint(0xFFD23F, wear=0, gloss=0.86),
    "iris": paint(0xE8731A, wear=0, gloss=0.86),
    "pupil": paint(0x120E16, wear=0, gloss=0.92),
    "person": skin(0xD9A27C, 0x8C5638, 0xF0A98A),
    "denim": cloth(0x46669A),
    "trousers": cloth(0x3B4E70),
    "jacket": cloth(0xF26A2B),
    "reflector": cloth(0xEDE8D2, fold=0.004),
    "scarf": cloth(0xD9A336),
    "leather": matte(0x6B4326, 0.62, bumps=0.006, light=0.5, dirt=0.5),
    "canvas": cloth(0x56604F),
    "boot": matte(0x2A2725, 0.6, bumps=0.004, light=0.6, dirt=0.4),
}

#: These have no texture, because they shine by themselves or let light through.
PLAIN: dict[str, int] = {
    "warm light": 0xFFC76B,
    "white light": 0xFFF3D6,
    "orange light": 0xFF7A33,
    "blue light": 0x7FC4FF,
    "deep blue": 0x36588C,
    "dial": 0xFFF6DF,
    "ink": 0x2A2D2C,
    "glass": 0xBFE3E6,
    "blue glass": 0x8FB7E8,
}


def material(name: str) -> bpy.types.Material:
    """Can show the surface itself, or one of the things that go into its textures."""
    made = bpy.data.materials.get(name)
    if made:
        return made
    made = bpy.data.materials.new(name)
    made.use_nodes = True
    g = Graph(made.node_tree)
    end = g.node("ShaderNodeOutputMaterial")
    if name in PLAIN:
        glass = "glass" in name
        shader = g.node("ShaderNodeBsdfPrincipled", {"Base Color": (*linear(PLAIN[name]), 1), "Roughness": 0.06 if glass else 0.6, "Alpha": 0.35 if glass else 1})
        if "light" in name:
            shader.inputs["Emission Color"].default_value = (*linear(PLAIN[name]), 1)
            shader.inputs["Emission Strength"].default_value = 1.6
        g.plug(end.inputs["Surface"], shader.outputs[0])
        return made
    look = SURFACES[name](g)
    bump = g.node("ShaderNodeBump", {"Height": look.height, "Distance": 1.0, "Strength": 1.0})
    shown = g.node("ShaderNodeBsdfPrincipled", {"Base Color": look.color, "Roughness": look.rough, "Metallic": look.metal, "Normal": bump.outputs[0]})
    packed = g.node("ShaderNodeCombineColor", {0: g.open, 1: look.rough, 2: look.metal})
    ways = {"look": shown, "color": g.node("ShaderNodeEmission", {"Color": look.color}), "orm": g.node("ShaderNodeEmission", {"Color": packed.outputs[0]})}
    for way, shader in ways.items():
        shader.name = way
    end.name = "end"
    show(made, "look")
    return made


def show(made: bpy.types.Material, way: str) -> None:
    nodes = made.node_tree.nodes
    if way in nodes:
        made.node_tree.links.new(nodes[way].outputs[0], nodes["end"].inputs["Surface"])
