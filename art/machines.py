"""The machines. Belts come in from the left (-x) and leave to the right (+x).

Every machine stands on a foundation that is 6.1 wide, with its top at 0.14, and is itself 4.2 wide.
Belts run at 0.3 and are 1.2 wide. Up to four of them come in next to each other, and one leaves in the middle.
"""

from __future__ import annotations

import math
from collections.abc import Callable

from kit import QUARTER, Flat, Model, Point


def corners(x: float, z: float | None = None) -> list[tuple[float, float]]:
    z = x if z is None else z
    return [(-x, -z), (-x, z), (x, -z), (x, z)]


def intake(m: Model, paint: str) -> None:
    """A wide slot with a rubber curtain, that any number of belts disappear into."""
    m.box((0.62, 0.06, 4.06), (-1.85, 0.17, 0), "iron", bevel=0.01)
    m.box((0.05, 1.1, 4.0), (-1.62, 0.75, 0), "dark", bevel=0)
    for z in (-2.06, 2.06):
        m.box((0.66, 1.16, 0.13), (-1.85, 0.72, z), "hazard", bevel=0.03)
    m.plate([(-2.22, 1.24), (-1.5, 1.24), (-1.5, 1.72), (-1.72, 1.72), (-2.22, 1.42)], 4.26, (0, 0, 0), paint, bevel=0.04)
    m.bolts([(-2.0, 1.565, z) for z in (-1.95, -1.3, -0.65, 0, 0.65, 1.3, 1.95)], 0.045)
    for i in range(10):
        z = -1.8 + i * 0.4
        m.box((0.035, 0.9, 0.36), (-2.02 + (i % 2) * 0.03, 0.8, z), "rubber", bevel=0.012, steps=1)


def outlet(m: Model, paint: str = "orange") -> None:
    """Where the one belt with the result comes out."""
    m.box((0.62, 0.06, 1.5), (1.85, 0.17, 0), "iron", bevel=0.01)
    m.box((0.05, 1.05, 1.5), (1.6, 0.72, 0), "dark", bevel=0)
    for z in (-0.79, 0.79):
        m.box((0.66, 1.14, 0.16), (1.84, 0.71, z), "hazard", bevel=0.03)
    m.plate([(2.24, 1.24), (2.24, 1.4), (1.76, 1.74), (1.5, 1.74), (1.5, 1.24)], 1.86, (0, 0, 0), paint, bevel=0.04)
    m.bolts([(2.0, 1.585, z) for z in (-0.75, 0, 0.75)], 0.045)
    for i in range(4):
        m.box((0.035, 0.9, 0.35), (2.0 - (i % 2) * 0.03, 0.8, -0.585 + i * 0.39), "rubber", bevel=0.012, steps=1)


def frame(m: Model, paint: str = "iron") -> None:
    """The heavy base between the two, with open sides for the belts."""
    m.box((3.1, 0.46, 4.2), (0, 0.37, 0), paint, bevel=0.06)
    for z in (-1.5, 1.5):
        m.box((0.6, 0.46, 1.2), (1.8, 0.37, z), paint, bevel=0.06)
    for x, z in corners(1.2, 1.93):
        m.box((0.42, 0.1, 0.24), (x, 0.65, z), "steel", bevel=0.02)
        m.bolts([(x - 0.12, 0.7, z), (x + 0.12, 0.7, z)], 0.05)


def beacon(m: Model, at: tuple[float, float, float]) -> None:
    """The world puts the light on top."""
    x, y, z = at
    m.cyl(0.2, 0.1, (x, y + 0.05, z), "steel", bevel=0.02)
    m.cyl(0.1, 0.34, (x, y + 0.24, z), "iron", bevel=0.01, sides=10)
    m.cyl(0.24, 0.1, (x, y + 0.44, z), "brass", bevel=0.03)
    m.anchor("lamp", (x, y + 0.62, z))


def chimney(m: Model, at: tuple[float, float, float], r: float, h: float, paint: str = "steel") -> None:
    x, y, z = at
    m.lathe([(r * 1.5, 0), (r * 1.5, 0.12), (r * 1.08, 0.3), (r, 0.34), (r, h - 0.3)], (x, y, z), paint, sides=16)
    m.ring(r * 1.02, 0.035, (x, y + h * 0.55, z), "brass", sides=16, around=6)
    m.lathe([(r, h - 0.3), (r * 1.32, h - 0.22), (r * 1.32, h), (r * 1.1, h), (r * 0.95, h - 0.25), (0, h - 0.3)], (x, y, z), "iron", sides=16)


def gauge(m: Model, at: tuple[float, float, float], r: float, reading: float) -> None:
    """Looks towards you."""
    with m.at(*at):
        m.lathe([(r * 1.2, 0), (r * 1.2, r * 0.45), (r * 1.02, r * 0.62), (r * 0.94, r * 0.5)], (0, 0, 0), "brass", axis="z", sides=20)
        with m.node("glow", at=(0, 0, 0)):
            m.cyl(r * 0.95, 0.02, (0, 0, r * 0.42), "dial", axis="z", bevel=0, sides=20)
            for i in range(7):
                a = 3.9 - i * 0.785
                m.box((r * 0.2, r * 0.07, 0.01), (math.cos(a) * r * 0.74, math.sin(a) * r * 0.74, r * 0.42 + 0.014), "ink", turn=(0, 0, a), bevel=0)
            a = 3.9 - reading * 4.7
            m.box((r * 0.72, r * 0.1, 0.012), (math.cos(a) * r * 0.3, math.sin(a) * r * 0.3, r * 0.42 + 0.02), "ink", turn=(0, 0, a), bevel=0)


def vent(m: Model, size: tuple[float, float], at: tuple[float, float, float], paint: str, slats: int = 5, turn: tuple[float, float, float] = (0, 0, 0)) -> None:
    """Slanted slats in a frame, on a wall that looks towards you."""
    w, h = size
    with m.at(*at, turn=turn):
        m.box((w, h, 0.03), (0, 0, 0), "dark", bevel=0)
        for y in (-h / 2, h / 2):
            m.box((w + 0.14, 0.08, 0.12), (0, y, 0.02), paint, bevel=0.02)
        for x in (-w / 2, w / 2):
            m.box((0.08, h + 0.05, 0.12), (x, 0, 0.02), paint, bevel=0.02)
        for i in range(slats):
            m.box((w - 0.06, h / slats * 0.85, 0.025), (0, -h / 2 + (i + 0.5) * h / slats, 0.045), paint, turn=(0.6, 0, 0), bevel=0.008, steps=1)


def ladder(m: Model, at: Point, height: float, turn: Point = (0, 0, 0), paint: str = "steel") -> None:
    """Stands against a wall that looks towards you."""
    with m.at(*at, turn=turn):
        for x in (-0.2, 0.2):
            m.pipe([(x, 0, 0), (x, height, 0), (x, height + 0.16, -0.14)], 0.028, paint, bend=0.1, sides=6)
        for i in range(int(height / 0.27)):
            m.pipe([(-0.2, 0.2 + i * 0.27, 0), (0.2, 0.2 + i * 0.27, 0)], 0.02, paint, sides=5, caps=False, like=f"rung {height}")


def tank(m: Model, r: float, length: float, at: Point, paint: str, axis: str = "x") -> None:
    """Holds something under pressure."""
    h = length / 2
    m.lathe([(0, -h), (r * 0.6, -h + r * 0.14), (r * 0.94, -h + r * 0.5), (r, -h + r * 0.75), (r, h - r * 0.75), (r * 0.94, h - r * 0.5), (r * 0.6, h - r * 0.14), (0, h)], at, paint, axis=axis, sides=24)


def circle(x: float, y: float, r: float, n: int = 20, start: float = 0, end: float = math.tau) -> list[Flat]:
    count = n if end - start > math.tau - 0.01 else n + 1
    return [(x + math.cos(start + i * (end - start) / n) * r, y + math.sin(start + i * (end - start) / n) * r) for i in range(count)]


def bar(x0: float, y0: float, x1: float, y1: float, wide: float) -> list[Flat]:
    long = math.hypot(x1 - x0, y1 - y0)
    dx, dy = (y0 - y1) / long * wide / 2, (x1 - x0) / long * wide / 2
    return [(x0 - dx, y0 - dy), (x1 - dx, y1 - dy), (x1 + dx, y1 + dy), (x0 + dx, y0 + dy)]


#: What it says on the signs: shapes with holes, inside a circle of 1.
SIGNS: dict[str, list[tuple[list[Flat], list[list[Flat]]]]] = {
    "table": [([(-0.62, -0.55), (0.62, -0.55), (0.62, 0.55), (-0.62, 0.55)], [[(x, y), (x + 0.48, y), (x + 0.48, y + 0.24), (x, y + 0.24)] for x in (-0.52, 0.04) for y in (-0.45, -0.11)])],
    "view": [([(-0.78, 0), *circle(0, -0.42, 0.72, 10, 0.72, math.pi - 0.72)[::-1], (0.78, 0), *circle(0, 0.42, 0.72, 10, math.pi + 0.72, math.tau - 0.72)[::-1]], [circle(0, 0, 0.26)]), (circle(0, 0, 0.13), [])],
    "incremental": [(bar(-0.6, -0.48 + i * 0.27, 0.34 if i > 1 else 0.6, -0.48 + i * 0.27, 0.17), []) for i in range(3)] + [(bar(0.16, 0.46, 0.7, 0.46, 0.15), []), (bar(0.43, 0.19, 0.43, 0.73, 0.15), [])],
    "seed": [(bar(0, -0.68, 0, 0.1, 0.13), []), ([(0.03, 0), (0.2, 0.42), (0.68, 0.52), (0.55, 0.12), (0.3, -0.02)], []), ([(-0.03, -0.22), (-0.18, 0.12), (-0.62, 0.24), (-0.52, -0.12), (-0.28, -0.26)], [])],
    "source": [(bar(-0.5, -0.55, 0.3, 0.3, 0.14), []), ([(-0.36, 0.66), (0.12, 0.66), (0.5, 0.42), (0.7, 0.06), (0.7, -0.36), (0.5, 0.0), (0.24, 0.26), (0.0, 0.48)], [])],
    "ephemeral": [(bar(x0, y0, x1, y1, 0.14), []) for s in (-0.5, 0.5) for x0, y0, x1, y1 in ((-0.57, s, -0.2, s), (0.2, s, 0.57, s), (s, -0.57, s, -0.2), (s, 0.2, s, 0.57))],
    "gremlin": [
        ([(-0.98, 0.42), (-0.4, 0.26), *circle(0, 0.0, 0.52, 12, 2.6, 0.54)[1:-1], (0.4, 0.26), (0.98, 0.42), (0.56, -0.08), *circle(0, -0.02, 0.5, 14, -0.15, -math.pi + 0.15)[1:-1], (-0.56, -0.08)], [circle(-0.2, 0.06, 0.13, 12), circle(0.2, 0.06, 0.13, 12), [(-0.26, -0.2), (0.26, -0.2), (0.14, -0.32), (-0.14, -0.32)]]),
    ],
    "exposure": [(bar(x, -0.5, x, top, 0.2), []) for x, top in ((-0.48, 0.0), (-0.16, 0.3), (0.16, 0.12), (0.48, 0.58))],
    "origin": [(bar(-0.72, 0, 0.08, 0, 0.17), []), ([(-0.02, -0.34), (0.36, 0), (-0.02, 0.34)], []), ([(0.02, -0.66), (0.62, -0.66), (0.62, 0.66), (0.02, 0.66), (0.02, 0.5), (0.46, 0.5), (0.46, -0.5), (0.02, -0.5)], [])],
    "step": [(bar(-0.56, 0.42, -0.1, 0.02, 0.17), []), (bar(-0.56, -0.38, -0.1, 0.02, 0.17), []), (bar(0.06, -0.42, 0.6, -0.42, 0.17), [])],
}


def sign(m: Model, kind: str, at: Point, r: float = 0.34, turn: Point = (0, 0, 0)) -> None:
    """Enamel, and looking up a little, because you look down on it."""
    with m.at(*at, turn=turn):
        m.lathe([(r * 1.14, -0.04), (r * 1.14, 0.03), (r * 1.04, 0.06), (r * 0.97, 0.03), (0, 0.03)], (0, 0, 0), "brass", sides=28)
        m.lathe([(r * 0.97, 0.028), (r * 0.6, 0.04), (0, 0.045)], (0, 0, 0), "enamel", sides=28, dense=1.3)
        for outline, holes in SIGNS[kind]:
            grown = lambda line: [(x * r * 0.92, y * r * 0.92) for x, y in line]
            m.plate(grown(outline), 0.024, (0, 0.045, 0), "purple enamel" if kind == "gremlin" else "black enamel", axis="y", holes=[grown(h) for h in holes], bevel=0.004, dense=1.3)


def table(m: Model) -> None:
    """The workhorse: takes everything in, and presses a new table."""
    frame(m)
    intake(m, "green")
    outlet(m)
    m.box((3.0, 1.86, 3.5), (0, 1.5, 0), "green", round=0.42, bevel=0.06)
    m.box((3.1, 0.26, 3.6), (0, 0.72, 0), "iron", round=0.46, bevel=0.04)
    m.box((3.08, 0.3, 3.58), (0, 2.02, 0), "enamel", round=0.45, bevel=0.03)
    m.box((3.2, 0.18, 3.7), (0, 2.47, 0), "green", round=0.5, bevel=0.06)
    m.bolts([(x, 2.02, 1.8) for x in (-1.0, -0.6, -0.2, 0.2, 0.6, 1.0)], 0.04, "brass", axis="z")
    # Lit windows, because somebody is at work in there.
    m.box((1.86, 0.78, 0.1), (-0.28, 1.35, 1.75), "iron", bevel=0.04)
    with m.node("glow"):
        for x in (-0.88, -0.28, 0.32):
            m.box((0.46, 0.54, 0.03), (x, 1.35, 1.8), "warm light", bevel=0)
    for x in (-0.88, -0.28, 0.32):
        m.box((0.5, 0.035, 0.05), (x, 1.35, 1.81), "iron", bevel=0.01, steps=1)
        m.box((0.035, 0.56, 0.05), (x, 1.35, 1.81), "iron", bevel=0.01, steps=1)
    m.box((1.9, 0.06, 0.22), (-0.28, 0.95, 1.83), "brass", bevel=0.02)
    gauge(m, (0.98, 1.55, 1.75), 0.2, 0.62)
    m.pipe([(0.98, 1.4, 1.84), (0.98, 0.98, 1.84), (0.98, 0.98, 1.6)], 0.045, "copper", bend=0.12)
    # On the roof, a pair of gears in a round well.
    m.lathe([(1.36, 0), (1.36, 0.3), (1.22, 0.3), (1.22, 0.05), (0, 0.05)], (-0.08, 2.54, -0.25), "steel", sides=40)
    m.bolts([(-0.08 + math.cos(a) * 1.29, 2.84, -0.25 + math.sin(a) * 1.29) for a in (i * math.tau / 12 for i in range(12))], 0.04, "iron")
    with m.node("gear", at=(-0.23, 2.86, -0.32), axis="y", turns=1.0):
        m.gear(0.98, 18, 0.2, (0, 0, 0), "brass", hole=0.12, spokes=5, tooth=0.15)
        m.cyl(0.2, 0.34, (0, 0.03, 0), "iron", bevel=0.05)
    with m.node("pinion", at=(0.79, 2.86, 0.12), axis="y", turns=-3.0):
        m.gear(0.36, 6, 0.24, (0, 0, 0), "steel", hole=0.07, tooth=0.15)
        m.cyl(0.13, 0.4, (0, 0.03, 0), "iron", bevel=0.03)
    chimney(m, (1.2, 2.5, -1.35), 0.25, 1.7)
    chimney(m, (0.68, 2.5, -1.56), 0.17, 1.2)
    # A tank with compressed air at the back.
    tank(m, 0.42, 2.5, (0.05, 1.2, -1.82), "cream")
    for x in (-0.7, 0.8):
        m.ring(0.43, 0.035, (x, 1.2, -1.82), "iron", axis="x", sides=24, around=6)
        m.box((0.16, 0.6, 0.5), (x, 0.8, -1.95), "iron", bevel=0.03)
    m.pipe([(-0.9, 1.55, -1.97), (-0.9, 2.75, -1.97), (-0.9, 2.75, -1.6), (-0.9, 2.5, -1.6)], 0.07, "copper")
    vent(m, (0.9, 0.7), (0.2, 1.4, -1.77), "green", turn=(0, math.pi, 0))
    sign(m, "table", (-1.02, 2.62, 1.3), turn=(0.12, 0, 0))
    beacon(m, (1.16, 2.55, 1.36))
    m.anchor("smoke", (1.2, 4.25, -1.35))


def incremental(m: Model) -> None:
    """Keeps what it has, and stacks what's new on top."""
    frame(m)
    intake(m, "mustard")
    outlet(m)
    # The engine room on the left, with a flywheel.
    m.box((1.55, 1.5, 3.5), (-0.72, 1.34, 0), "mustard", round=0.3, bevel=0.06)
    m.box((1.63, 0.22, 3.58), (-0.72, 1.86, 0), "black", round=0.33, bevel=0.03)
    m.box((1.66, 0.14, 3.62), (-0.72, 2.14, 0), "mustard", round=0.34, bevel=0.05)
    m.box((0.9, 0.24, 1.0), (-0.78, 2.28, 0.1), "iron", bevel=0.05)
    for i in range(4):
        m.box((0.12, 0.07, 0.86), (-1.1 + i * 0.21, 2.42, 0.1), "steel", bevel=0.02, like="fin")
    chimney(m, (-0.72, 2.18, -1.2), 0.22, 1.25)
    m.cyl(0.62, 0.1, (-0.72, 1.28, 1.78), "iron", axis="z", bevel=0.03)
    with m.node("wheel", at=(-0.72, 1.28, 1.94), axis="z", turns=-1.6):
        m.gear(0.56, 14, 0.14, (0, 0, 0), "steel", hole=0.08, spokes=4, axis="z", tooth=0.1)
        m.cyl(0.13, 0.24, (0, 0, 0.02), "brass", axis="z", bevel=0.04)
    # On the right, a shaft with everything that came in so far.
    m.box((1.62, 0.16, 2.2), (0.84, 0.68, -0.9), "steel", bevel=0.03)
    layers = ["cream", "copper", "cream", "teal", "cream"]
    for i, paint in enumerate(layers):
        y = 0.99 + i * 0.5
        m.box((1.22, 0.44, 0.86), (0.82, y, -1.42), paint, bevel=0.035, turn=(0, (i * 37 % 5 - 2) * 0.016, 0))
        for x in (0.45, 1.19):
            m.box((0.1, 0.47, 0.9), (x, y, -1.42), "iron", bevel=0.015, steps=1, like="strap")
    for x in (0.1, 1.56):
        m.box((0.13, 4.5, 0.16), (x, 2.9, -0.82), "black", bevel=0.02)
        for i in range(8):
            m.box((0.15, 0.05, 0.18), (x, 1.05 + i * 0.52, -0.82), "steel", bevel=0.01, steps=1, like="notch")
    m.box((1.86, 0.3, 0.42), (0.83, 5.2, -0.82), "mustard", bevel=0.05)
    m.box((1.0, 0.34, 0.6), (0.83, 5.4, -0.82), "iron", bevel=0.05)
    with m.node("drum", at=(0.83, 5.36, -0.42), axis="x", turns=1.5):
        m.cyl(0.17, 0.7, (0, 0, 0), "brass", axis="x", bevel=0.03, sides=14)
        for x in (-0.36, 0.36):
            m.cyl(0.25, 0.06, (x, 0, 0), "steel", axis="x", bevel=0.02, sides=16)
    # The lift with the next one.
    with m.node("lift", at=(0.83, 2.9, -0.32), slides=2.5):
        m.box((1.42, 0.1, 0.86), (0, -0.3, 0), "steel", bevel=0.02)
        m.box((1.5, 0.5, 0.12), (0, -0.12, -0.44), "hazard", bevel=0.02)
        m.box((1.04, 0.42, 0.66), (0, -0.03, 0.04), "orange", bevel=0.035)
        for x in (-0.3, 0.3):
            m.box((0.09, 0.45, 0.7), (x, -0.03, 0.04), "iron", bevel=0.012, steps=1, like="strap on lift")
        m.pipe([(0, 0.1, -0.1), (0, 0.42, -0.1)], 0.03, "steel", sides=6)
    m.box((1.62, 0.62, 0.1), (0.84, 0.95, 0.24), "mustard", bevel=0.03)
    m.box((1.62, 0.12, 0.13), (0.84, 1.3, 0.24), "black", bevel=0.02)
    # A desk to work it from.
    m.box((1.1, 0.5, 0.7), (0.86, 0.85, 1.35), "mustard", bevel=0.06)
    m.plate([(-0.4, 0), (0.4, 0), (0.4, 0.42), (-0.4, 0.14)], 1.1, (0.86, 1.08, 1.35), "iron", turn=(0, QUARTER, 0), bevel=0.03)
    with m.node("glow"):
        for i, paint in enumerate(("warm light", "white light", "orange light")):
            m.cyl(0.07, 0.05, (0.52 + i * 0.22, 1.37, 1.38), paint, bevel=0.01, sides=10, turn=(0.34, 0, 0))
    m.pipe([(1.24, 1.3, 1.4), (1.24, 1.62, 1.5)], 0.03, "steel", sides=6)
    m.ball(0.075, (1.24, 1.65, 1.51), "orange", sides=10)
    sign(m, "incremental", (-0.72, 2.24, 1.28), turn=(0.12, 0, 0))
    beacon(m, (0.83, 5.52, -0.82))
    m.anchor("smoke", (-0.72, 3.5, -1.2))


def view(m: Model) -> None:
    """Only looks at the data, and doesn't keep any."""
    frame(m)
    intake(m, "teal")
    outlet(m)
    m.lathe([(1.72, 0.55), (1.72, 0.86), (1.6, 0.94), (1.56, 1.0), (1.56, 1.86), (1.62, 1.9), (1.66, 1.98), (1.66, 2.14), (1.58, 2.22), (1.12, 2.24)], (0, 0, 0), "teal", sides=40)
    m.lathe([(1.555, 1.56), (1.6, 1.6), (1.6, 1.8), (1.555, 1.84)], (0, 0, 0), "enamel", sides=40)
    m.lathe([(1.74, 0.54), (1.76, 0.6), (1.76, 0.72), (1.74, 0.76)], (0, 0, 0), "iron", sides=40)
    m.bolts([(math.cos(a) * 1.45, 2.24, math.sin(a) * 1.45) for a in (i * math.tau / 16 for i in range(16))], 0.045, "brass")
    # Portholes, as on a ship.
    for a in (0.62, 1.12, 1.62, 2.12, 2.62, -0.8, -1.57, -2.34):
        with m.at(math.cos(a) * 1.555, 1.27, math.sin(a) * 1.555, turn=(0, QUARTER - a, 0)):
            m.ring(0.185, 0.045, (0, 0, 0.01), "brass", axis="z", sides=16, around=6, like="porthole")
            m.cyl(0.18, 0.02, (0, 0, 0), "dark", axis="z", bevel=0, sides=16, like="porthole back")
            with m.node("glow"):
                m.cyl(0.165, 0.02, (0, 0, 0.012), "warm light", axis="z", bevel=0, sides=14)
    # Light comes up from below, through the lens.
    m.lathe([(1.12, 2.24), (1.06, 2.16), (0.98, 2.1), (0, 2.1)], (0, 0, 0), "steel", sides=36)
    with m.node("glow"):
        m.cyl(0.62, 0.03, (0, 2.12, 0), "white light", bevel=0, sides=28)
    for r in (0.66, 0.36):
        m.ring(r, 0.035, (0, 2.14, 0), "brass", sides=28, around=6)
    with m.node("lens", at=(0, 2.18, 0), axis="y", turns=0.7):
        m.lathe([(0.98, 0), (0.98, 0.1), (0.94, 0.14), (0.8, 0.14), (0.76, 0.1), (0.76, 0)], (0, 0, 0), "iron", sides=36)
        for s in (-1, 1):
            m.plate([(-0.2, 0), (0.2, 0), (0.1, 0.62), (0.13, 1.0), (0, 1.13), (-0.13, 1.0), (-0.1, 0.62)], 0.1, (s * 1.02, 0.08, 0), "brass", axis="x", bevel=0.02)
            m.cyl(0.11, 0.2, (s * 1.04, 1.0, 0), "iron", axis="x", bevel=0.03, sides=12)
        with m.at(0, 1.0, 0, turn=(-0.95, 0, 0)):
            m.ring(0.88, 0.085, (0, 0, 0), "brass", axis="z", sides=36, around=10)
            m.ring(0.79, 0.035, (0, 0, 0.05), "iron", axis="z", sides=36, around=6)
            m.bolts([(math.cos(a) * 0.88, math.sin(a) * 0.88, 0.075) for a in (0.4 + i * math.tau / 8 for i in range(8))], 0.035, "iron", axis="z")
            m.pipe([(0, -0.92, 0), (0, -1.12, 0)], 0.05, "brass", sides=8)
    with m.node("glass lens", at=(0, 2.18, 0), axis="y", turns=0.7):
        with m.at(0, 1.0, 0, turn=(-0.95, 0, 0)):
            m.lathe([(0, -0.13), (0.4, -0.1), (0.8, 0), (0.4, 0.1), (0, 0.13)], (0, 0, 0), "glass", axis="z", sides=32)
    # Whoever wants to look too, can climb up.
    ladder(m, (-0.75, 0.6, 1.72), 1.6, turn=(0, -0.4, 0))
    m.box((0.62, 0.72, 0.4), (0.95, 0.94, 1.8), "teal", bevel=0.05)
    vent(m, (0.34, 0.34), (0.95, 0.98, 2.01), "teal", slats=3)
    m.pipe([(1.62, 0.62, -1.55), (1.62, 1.6, -1.55), (1.2, 1.6, -1.2)], 0.07, "copper")
    m.pipe([(-1.0, 0.62, -1.82), (-1.0, 1.35, -1.82), (-0.85, 1.35, -1.2)], 0.09, "copper")
    sign(m, "view", (0.95, 1.38, 1.78), r=0.3, turn=(0.3, 0, 0))
    m.pipe([(1.75, 0.6, 1.75), (1.75, 1.75, 1.75)], 0.06, "iron", sides=8)
    beacon(m, (1.75, 1.72, 1.75))
    m.anchor("smoke", (0, 3.4, 0))


def seed(m: Model) -> None:
    """Small tables that came along with the project, kept dry in a silo."""
    m.box((3.5, 0.3, 4.0), (-0.3, 0.29, 0), "iron", bevel=0.05)
    for z in (-1.5, 1.5):
        m.box((0.7, 0.3, 1.0), (1.76, 0.29, z), "iron", bevel=0.05)
    outlet(m)
    m.box((0.9, 0.9, 1.3), (1.1, 0.85, 0), "steel", bevel=0.05)
    m.plate([(0, 0), (1.0, 0), (0.45, 0.78), (0, 0.9)], 0.9, (0.62, 0.95, 0), "steel", bevel=0.03)
    for x, z in corners(1.02):
        m.pipe([(x * 1.12 - 0.15, 0.4, z * 1.12), (x - 0.15, 1.95, z)], 0.1, "iron", sides=8)
        m.box((0.42, 0.1, 0.42), (x * 1.12 - 0.15, 0.48, z * 1.12), "steel", bevel=0.02)
    for z in (-1.05, 1.05):
        m.pipe([(-1.2, 0.75, z * 1.06), (0.88, 1.6, z)], 0.045, "steel", sides=6)
    with m.at(-0.15, 0, 0):
        m.lathe([(0.34, 0.8), (0.36, 1.0), (1.38, 1.9), (1.46, 1.98)], (0, 0, 0), "steel", sides=36)
        m.lathe([(1.46, 1.96), (1.52, 2.0), (1.52, 2.1), (1.47, 2.14), (1.47, 3.98), (1.52, 4.02), (1.52, 4.12), (1.46, 4.16)], (0, 0, 0), "cream", sides=40)
        m.lathe([(1.46, 3.28), (1.5, 3.32), (1.5, 3.6), (1.46, 3.64)], (0, 0, 0), "orange enamel", sides=40)
        for y in (2.62, 3.12):
            m.ring(1.47, 0.03, (0, y, 0), "cream", sides=40, around=6)
        m.lathe([(1.6, 4.1), (1.6, 4.17), (0.42, 4.82), (0.42, 4.98), (0.36, 5.02), (0, 5.02)], (0, 0, 0), "steel", sides=40)
        for i in range(10):
            a = i * math.tau / 10 + 0.2
            m.pipe([(math.cos(a) * 1.55, 4.215, math.sin(a) * 1.55), (math.cos(a) * 0.45, 4.835, math.sin(a) * 0.45)], 0.03, "steel", sides=5, caps=False, like="rib")
        # Turns in the wind, and lets the warm air out.
        with m.node("turbine", at=(0, 5.02, 0), axis="y", turns=2.2):
            m.cyl(0.1, 0.62, (0, 0.3, 0), "iron", bevel=0.02, sides=10)
            for i in range(10):
                a = i * math.tau / 10
                m.plate([(0.1, 0.04), (0.3, 0.04), (0.42, 0.2), (0.42, 0.4), (0.3, 0.54), (0.1, 0.56), (0.32, 0.3)], 0.025, (0, 0, 0), "steel", turn=(0, a, 0), bevel=0.006, like="blade")
            m.lathe([(0.3, 0.52), (0.31, 0.56), (0.16, 0.66), (0, 0.69)], (0, 0, 0), "orange", sides=16)
        # How full it is.
        with m.at(math.cos(0.75) * 1.47, 2.9, math.sin(0.75) * 1.47, turn=(0, QUARTER - 0.75, 0)):
            m.box((0.32, 1.36, 0.1), (0, 0, 0), "iron", bevel=0.04)
            with m.node("glow"):
                m.box((0.14, 1.14, 0.03), (0, 0, 0.05), "warm light", bevel=0)
            for i in range(5):
                m.box((0.2, 0.03, 0.05), (0, -0.45 + i * 0.225, 0.055), "iron", bevel=0.008, steps=1, like="mark")
        ladder(m, (-1.53, 0.55, -0.1), 3.65, turn=(0, -QUARTER, 0), paint="orange")
    # A screw in a tube brings up the heap at the front.
    m.pipe([(-1.75, 0.8, 1.72), (-1.1, 5.05, 1.32), (-0.78, 5.0, 0.92), (-0.64, 4.4, 0.72)], 0.19, "orange", bend=0.3, sides=14)
    lean = (-0.094, 0, -0.152)
    for t in (0.14, 0.5, 0.86):
        x, y, z = (-1.75 + 0.65 * t, 0.8 + 4.25 * t, 1.72 - 0.4 * t)
        m.lathe([(0.2, -0.05), (0.235, -0.03), (0.235, 0.03), (0.2, 0.05)], (x, y, z), "iron", turn=lean, sides=14)
    m.lathe([(0.12, 0), (0.42, 0.32), (0.46, 0.34), (0.46, 0.42), (0.4, 0.42), (0.1, 0.12), (0, 0.12)], (-1.78, 0.43, 1.74), "steel", sides=18)
    m.cyl(0.17, 0.42, (-1.08, 5.34, 1.31), "iron", turn=lean, bevel=0.04, sides=14)
    sign(m, "seed", (0.16, 2.88, 1.52), r=0.36, turn=(QUARTER - 0.1, 0, -0.2))
    sacks = [(0.55, 0.62, 1.55, 0.2), (1.0, 0.6, 1.72, -0.4), (0.78, 0.86, 1.62, 1.2)]
    for x, y, z, a in sacks:
        with m.at(x, y, z, turn=(0, a, 0)):
            m.box((0.62, 0.26, 0.4), (0, 0, 0), "cloth", round=0.12, bevel=0.11, steps=3)
    m.pipe([(1.75, 0.4, 1.75), (1.75, 1.45, 1.75)], 0.06, "iron", sides=8)
    beacon(m, (1.75, 1.42, 1.75))
    m.anchor("smoke", (-0.15, 5.6, 0))


def source(m: Model) -> None:
    """Raw data comes out of the ground here."""
    outlet(m, "rust")
    # A pit, with a drill going up and down in it.
    m.lathe([(1.5, 0.12), (1.42, 0.28), (1.2, 0.36), (0.95, 0.27), (0.76, 0.2)], (0, 0, 0), "earth", sides=26)
    # The foundation is right below, so the hole is only as dark as it would be.
    m.lathe([(0.8, 0.215), (0.7, 0.175), (0, 0.165)], (0, 0, 0), "scorched", sides=26)
    for i in range(16):
        a = i * 2.4
        r = 1.18 + (i * 7 % 5) * 0.07
        m.ball(0.13 + (i % 3) * 0.05, (math.cos(a) * r, 0.33, math.sin(a) * r), "earth", squash=(1.2, 0.8, 1), sides=6)
    m.plate([(-0.75, 0), (0.75, 0), (0.75, 0.1), (-0.1, 0.62), (-0.75, 0.62)], 0.9, (1.0, 0.18, 0), "iron", bevel=0.03)
    # Four heavy legs carry a deck with a hole in it.
    for x, z in corners(1.0):
        with m.at(x * 1.62, 0.14, z * 1.62):
            m.box((0.72, 0.2, 0.72), (0, 0.1, 0), "iron", round=0.12, bevel=0.05)
            m.bolts([(dx, 0.2, dz) for dx, dz in corners(0.25)], 0.05)
        m.pipe([(x * 1.62, 0.3, z * 1.62), (x * 1.22, 2.42, z * 1.22)], 0.17, "rust", sides=10)
        m.lathe([(0.2, -0.16), (0.235, -0.13), (0.235, 0.13), (0.2, 0.16)], (x * 1.51, 0.9, z * 1.51), "steel", turn=(-z * 0.185, 0, x * 0.185), sides=12)
    for s in (-1, 1):
        m.pipe([(-1.44, 1.25, s * 1.44), (1.44, 1.25, s * 1.44)], 0.07, "steel", sides=7)
        m.pipe([(s * 1.44, 1.25, -1.44), (s * 1.44, 1.25, 1.44)], 0.07, "steel", sides=7)
    half = 1.62
    cut = 0.42
    deck = [(-half + cut, -half), (half - cut, -half), (half, -half + cut), (half, half - cut), (half - cut, half), (-half + cut, half), (-half, half - cut), (-half, -half + cut)]
    m.plate(deck, 0.34, (0, 2.5, 0), "rust", axis="y", holes=[circle(0, 0, 0.82, 28)], bevel=0.05)
    m.plate([(x * 1.035, y * 1.035) for x, y in deck], 0.1, (0, 2.5, 0), "enamel", axis="y", holes=[[(x * 0.96, y * 0.96) for x, y in deck]], bevel=0.02)
    m.lathe([(0.78, 2.3), (0.92, 2.66), (0.98, 2.74), (0.98, 2.82), (0.8, 2.82), (0.72, 2.6), (0.7, 2.3)], (0, 0, 0), "hazard", sides=32)
    # Two pistons push the motor down.
    for s in (-1, 1):
        m.lathe([(0.26, 2.66), (0.26, 2.82), (0.2, 2.86), (0.2, 3.86), (0.23, 3.9), (0.23, 4.02), (0.12, 4.06)], (s * 1.2, 0, -0.1), "rust", sides=16)
        m.ring(0.21, 0.03, (s * 1.2, 3.2, -0.1), "brass", sides=16, around=6)
    with m.node("motor", at=(0, 4.55, -0.1), slides=0.62):
        for s in (-1, 1):
            m.cyl(0.115, 1.5, (s * 1.2, -0.62, 0), "steel", bevel=0.02, sides=12)
            m.cyl(0.2, 0.16, (s * 1.2, 0.1, 0), "iron", bevel=0.03, sides=14)
        m.box((2.9, 0.3, 0.5), (0, 0, 0), "rust", bevel=0.07)
        m.lathe([(0.5, 0.05), (0.54, 0.1), (0.54, 0.62), (0.46, 0.74), (0.2, 0.8), (0, 0.8)], (0, 0, 0.1), "rust", sides=24)
        m.lathe([(0.545, 0.3), (0.57, 0.32), (0.57, 0.44), (0.545, 0.46)], (0, 0, 0.1), "enamel", sides=24)
        for i in range(12):
            a = i * math.tau / 12
            m.box((0.05, 0.16, 0.06), (math.cos(a) * 0.545, 0.2, 0.1 + math.sin(a) * 0.545), "iron", turn=(0, -a, 0), bevel=0.01, steps=1, like="fin")
        m.bolts([(x, 0.15, z) for x in (-0.85, 0.85) for z in (-0.14, 0.14)], 0.05)
    with m.node("drill", at=(0, 4.55, 0), axis="y", turns=1.8, slides=0.62):
        m.cyl(0.32, 0.26, (0, -0.24, 0), "iron", bevel=0.05, sides=16)
        m.cyl(0.17, 2.7, (0, -1.6, 0), "steel", bevel=0.02, sides=12)
        # The blades wind down around the shaft.
        turns, steps, top, down = 2.6, 40, -1.0, 2.5
        for i in range(steps):
            a = i / steps * turns * math.tau
            m.box((0.44, 0.05, 0.24), (math.cos(a) * 0.36, top - i / steps * down, -math.sin(a) * 0.36), "steel", turn=(0.32, a, 0), bevel=0.014, steps=1, like="blade")
        m.lathe([(0, -4.15), (0.16, -3.82), (0.42, -3.42), (0.42, -3.3), (0.17, -3.2)], (0, 0, 0), "iron", sides=12)
    # What drives it stands at the back.
    m.box((1.5, 0.95, 0.72), (0.1, 3.12, -1.28), "iron", bevel=0.08)
    vent(m, (0.9, 0.5), (0.1, 3.16, -1.65), "iron", slats=4, turn=(0, math.pi, 0))
    for i in range(5):
        m.box((0.1, 0.1, 0.66), (-0.34 + i * 0.22, 3.62, -1.28), "steel", bevel=0.02, like="rib")
    chimney(m, (0.62, 3.55, -1.3), 0.12, 0.95)
    m.pipe([(-0.55, 3.3, -1.28), (-1.1, 3.3, -1.28), (-1.42, 3.1, -0.9), (-1.42, 2.7, -0.3), (-1.2, 2.75, -0.1)], 0.055, "rubber", bend=0.3)
    m.pipe([(0.85, 3.05, -1.28), (1.42, 3.05, -1.0), (1.46, 2.72, -0.4), (1.2, 2.75, -0.1)], 0.055, "rubber", bend=0.3)
    # A handrail around the deck.
    rail = [(-1.05, 1.5), (1.05, 1.5)]
    for y in (3.0, 3.28):
        m.pipe([(rail[0][0], y, rail[0][1]), (rail[1][0], y, rail[1][1])], 0.032, "yellow enamel", sides=6)
    for i in range(4):
        m.pipe([(-1.05 + i * 0.7, 2.66, 1.5), (-1.05 + i * 0.7, 3.3, 1.5)], 0.036, "yellow enamel", sides=6, like="post")
    ladder(m, (-0.55, 0.35, 1.78), 2.3, turn=(0.06, 0, 0))
    sign(m, "source", (-1.08, 2.72, 1.05), r=0.32, turn=(0.12, 0, 0))
    m.box((0.5, 0.36, 0.3), (0.5, 2.85, 1.32), "iron", bevel=0.05)
    with m.node("glow"):
        for i, paint in enumerate(("warm light", "orange light")):
            m.cyl(0.06, 0.05, (0.4 + i * 0.2, 3.05, 1.32), paint, bevel=0.01, sides=10)
    beacon(m, (1.12, 2.66, 1.1))
    m.anchor("smoke", (0.62, 4.6, -1.3))


def ephemeral(m: Model) -> None:
    """Never gets built: it's only an idea that others use. So it's only the light of a projector."""
    frame(m, "slate")
    intake(m, "slate")
    outlet(m, "slate")
    m.box((2.9, 0.12, 3.6), (0, 0.64, 0), "iron", round=0.3, bevel=0.04)
    m.lathe([(1.22, 0.68), (1.22, 0.8), (1.1, 0.86), (1.0, 0.8), (0, 0.78)], (0, 0, 0), "steel", sides=36)
    m.lathe([(0.52, 0.76), (0.5, 0.92), (0.4, 0.98), (0.34, 0.9), (0, 0.88)], (0, 0, 0), "brass", sides=28)
    with m.node("glow"):
        m.lathe([(0.35, 0.9), (0.2, 0.96), (0, 0.98)], (0, 0, 0), "blue light", sides=20)
        m.ring(1.05, 0.03, (0, 0.85, 0), "blue light", sides=36, around=6)
    for x, z in corners(1.18, 1.5):
        with m.at(x, 0.68, z, turn=(0, math.atan2(-x, -z), 0)):
            m.box((0.3, 0.5, 0.3), (0, 0.25, 0), "slate", bevel=0.05)
            m.pipe([(0, 0.45, 0), (0, 0.72, 0.02), (0, 0.86, 0.16)], 0.07, "steel", bend=0.1, sides=8)
            m.lathe([(0.1, 0), (0.17, 0.16), (0.17, 0.2), (0.13, 0.2)], (0, 0.84, 0.13), "brass", turn=(1.05, 0, 0), sides=14)
            with m.node("glow"):
                m.cyl(0.135, 0.02, (0, 0.925, 0.285), "blue light", turn=(1.05, 0, 0), bevel=0, sides=14)
    # The machine that it would be.
    with m.node("glow hologram", at=(0, 1.0, 0), slides=0.12):
        w, h, d = 1.05, 1.25, 1.2
        for x, z in corners(w, d):
            m.box((0.035, h, 0.035), (x, 0.25 + h / 2, z), "blue light", bevel=0)
        for y in (0.25, 0.25 + h):
            for s in (-1, 1):
                m.box((w * 2 + 0.035, 0.035, 0.035), (0, y, s * d), "blue light", bevel=0)
                m.box((0.035, 0.035, d * 2), (s * w, y, 0), "blue light", bevel=0)
        for i in range(3):
            x = -0.55 + i * 0.4
            for dy in (0.6, 0.95):
                m.box((0.28, 0.025, 0.02), (x, dy, d), "blue light", bevel=0)
            for dx in (-0.14, 0.14):
                m.box((0.025, 0.375, 0.02), (x + dx, 0.775, d), "blue light", bevel=0)
    with m.node("glass hologram", at=(0, 1.0, 0), slides=0.12):
        m.box((2.1, 1.25, 2.4), (0, 0.875, 0), "blue glass", bevel=0)
        m.lathe([(0.2, 1.5), (0.2, 2.3)], (0.65, 0, -0.75), "blue glass", sides=12)
    with m.node("glass gear", at=(-0.1, 2.72, 0.1), axis="y", turns=1.0, slides=0.12):
        m.gear(0.8, 12, 0.16, (0, 0, 0), "blue glass", hole=0.14, spokes=4, tooth=0.17, bevel=0)
    sign(m, "ephemeral", (-1.1, 0.78, 1.55), r=0.28, turn=(0.35, 0, 0))
    m.pipe([(1.75, 0.6, 1.75), (1.75, 1.3, 1.75)], 0.06, "iron", sides=8)
    beacon(m, (1.75, 1.27, 1.75))
    m.anchor("smoke", (0, 2.2, 0))


def exposure(m: Model) -> None:
    """The end of the line, where people look at the result."""
    m.box((3.6, 0.42, 4.2), (0.3, 0.35, 0), "slate", bevel=0.06)
    m.box((3.44, 0.06, 4.04), (0.3, 0.57, 0), "planks", bevel=0.02)
    intake(m, "slate")
    # A screen that leans back, so you can read it from above.
    for x in (-0.95, 1.55):
        m.pipe([(x, 0.55, -1.0), (x, 3.3, -1.72)], 0.09, "iron", sides=8)
        m.pipe([(x, 0.55, -1.85), (x, 2.4, -1.5)], 0.07, "iron", sides=8)
    with m.at(0.3, 2.62, -1.22, turn=(-0.52, 0, 0)):
        m.box((3.5, 2.3, 0.2), (0, 0, 0), "slate", round=0, bevel=0.07)
        m.box((3.62, 0.13, 0.28), (0, 1.13, 0.02), "brass", bevel=0.03)
        m.box((3.62, 0.13, 0.28), (0, -1.13, 0.02), "brass", bevel=0.03)
        m.bolts([(x, y, 0.11) for x, y in corners(1.64, 0.96)], 0.05, "brass", axis="z")
        with m.node("glow"):
            m.box((3.1, 1.9, 0.03), (0, 0, 0.1), "dial", bevel=0)
            for i, h in enumerate((0.42, 0.66, 0.5, 0.85, 1.12)):
                m.box((0.26, h, 0.02), (-1.2 + i * 0.36, -0.62 + h / 2, 0.125), "orange light" if i == 4 else "deep blue", bevel=0)
            m.box((1.95, 0.03, 0.02), (-0.48, -0.64, 0.127), "ink", bevel=0)
            m.box((1.5, 0.09, 0.02), (-0.66, 0.76, 0.125), "ink", bevel=0)
            m.plate(circle(0, 0, 0.42, 24, 0.35, math.tau - 0.9) + [(0, 0)], 0.02, (1.02, 0.28, 0.125), "deep blue", bevel=0)
            m.plate(circle(0, 0, 0.42, 8, -0.9, 0.35) + [(0, 0)], 0.02, (1.05, 0.275, 0.127), "orange light", bevel=0)
            for i, w in enumerate((0.8, 0.62, 0.7)):
                m.box((w, 0.05, 0.02), (0.63 + w / 2, -0.38 - i * 0.14, 0.125), "ink", bevel=0)
    for x in (-0.7, 0.3, 1.3):
        m.pipe([(x, 3.62, -1.8), (x, 3.85, -1.5), (x, 3.78, -1.2)], 0.03, "iron", bend=0.15, sides=6)
        m.lathe([(0.05, 0.12), (0.13, 0), (0.13, -0.03)], (x, 3.74, -1.16), "orange", turn=(0.5, 0, 0), sides=12)
        with m.node("glow"):
            m.cyl(0.11, 0.02, (x, 3.735, -1.15), "warm light", turn=(0.5, 0, 0), bevel=0, sides=10)
    # A desk with a chair, and coffee.
    m.box((1.6, 0.08, 0.72), (0.35, 1.18, 0.72), "wood", bevel=0.02)
    for x in (-0.35, 1.05):
        m.box((0.08, 0.6, 0.62), (x, 0.88, 0.72), "slate", bevel=0.02)
    with m.at(0.3, 1.5, 0.62, turn=(-0.2, 0, 0)):
        m.box((0.84, 0.5, 0.06), (0, 0, 0), "black", bevel=0.02)
        m.box((0.1, 0.3, 0.05), (0, -0.25, -0.06), "steel", bevel=0.01)
        with m.node("glow"):
            m.box((0.76, 0.42, 0.01), (0, 0, 0.035), "blue light", bevel=0)
            for i, y in enumerate((0.1, 0.0, -0.1)):
                m.box((0.4 - i * 0.08, 0.03, 0.01), (-0.12, y, 0.042), "ink", bevel=0)
    m.box((0.6, 0.03, 0.2), (0.3, 1.235, 0.93), "black", bevel=0.01, steps=1)
    m.lathe([(0.07, 1.22), (0.085, 1.4), (0.07, 1.4), (0.06, 1.26), (0, 1.26)], (0.92, 0, 0.82), "orange", sides=12)
    m.cyl(0.24, 0.09, (0.3, 0.98, 1.45), "orange", bevel=0.03, sides=18)
    m.cyl(0.05, 0.4, (0.3, 0.78, 1.45), "steel", bevel=0.01, sides=8)
    m.lathe([(0.24, 0.6), (0.22, 0.64), (0.05, 0.68)], (0.3, 0, 1.45), "iron", sides=14)
    # Somebody takes care of the plant.
    m.lathe([(0.17, 0.6), (0.24, 0.98), (0.27, 0.98), (0.27, 1.05), (0.22, 1.05), (0.2, 0.96), (0, 0.96)], (-0.85, 0, 1.5), "rust", sides=16)
    for i in range(14):
        a, lean = i * 2.4, 0.35 + (i % 4) * 0.22
        m.plate([(0, 0), (0.075, 0.2), (0.05, 0.46), (0, 0.6), (-0.05, 0.46), (-0.075, 0.2)], 0.015, (-0.85, 0.95, 1.5), "leaf", turn=(math.cos(a) * lean, a, math.sin(a) * lean), bevel=0.003, like="leaf")
    # Tells the rest of the world.
    m.pipe([(1.62, 0.6, -0.2), (1.62, 2.35, -0.2)], 0.07, "steel", sides=8)
    m.box((0.36, 0.3, 0.36), (1.62, 0.75, -0.2), "iron", bevel=0.04)
    with m.node("dish", at=(1.62, 2.4, -0.2), axis="y", turns=0.45):
        m.cyl(0.13, 0.16, (0, 0, 0), "iron", bevel=0.03, sides=12)
        with m.at(0, 0.32, 0, turn=(0.95, 0, 0)):
            m.lathe([(0, -0.14), (0.3, -0.09), (0.52, 0.06), (0.6, 0.18), (0.57, 0.19), (0.49, 0.09), (0.28, -0.05), (0, -0.1)], (0, 0, 0), "enamel", sides=24)
            m.pipe([(0, -0.1, 0), (0, 0.4, 0)], 0.02, "steel", sides=5)
            m.ball(0.055, (0, 0.42, 0), "orange", sides=8)
    sign(m, "exposure", (1.45, 0.66, 1.42), r=0.32, turn=(0.2, 0, 0))
    m.pipe([(1.85, 0.5, 1.85), (1.85, 1.3, 1.85)], 0.055, "iron", sides=8)
    beacon(m, (1.85, 1.27, 1.85))
    m.anchor("smoke", (0.3, 3.8, -1.4))


def flange(m: Model, at: Point, r: float, turn: Point = (0, 0, 0)) -> None:
    """Where two pipes are bolted together."""
    with m.at(*at, turn=turn):
        m.lathe([(r, -0.09), (r * 1.34, -0.09), (r * 1.34, -0.01), (r * 1.28, 0), (r * 1.34, 0.01), (r * 1.34, 0.09), (r, 0.09)], (0, 0, 0), "steel", sides=24)
        m.bolts([(math.cos(a) * r * 1.18, 0.1, math.sin(a) * r * 1.18) for a in (i * math.tau / 8 for i in range(8))], 0.045, "iron")


def origin(m: Model) -> None:
    """Pumps data in from another system. The thick pipe comes from somewhere that you can't see."""
    m.box((3.7, 0.34, 4.0), (-0.25, 0.31, 0), "iron", bevel=0.06)
    for z in (-1.45, 1.45):
        m.box((0.6, 0.34, 1.1), (1.8, 0.31, z), "iron", bevel=0.05)
    outlet(m)
    # The pipe comes up through the floor at the back, and goes into the pump from the left.
    m.lathe([(0.78, 0.46), (0.78, 0.56), (0.66, 0.66), (0.52, 0.68)], (-1.42, 0, -1.3), "concrete", sides=28)
    m.pipe([(-1.42, 0.3, -1.3), (-1.42, 3.72, -1.3), (-1.42, 3.72, 0.1), (-1.42, 1.72, 0.1), (-0.7, 1.72, 0.1)], 0.42, "wine", bend=0.62, sides=24)
    flange(m, (-1.42, 1.15, -1.3), 0.42)
    flange(m, (-1.42, 2.55, -1.3), 0.42)
    flange(m, (-1.42, 2.72, 0.1), 0.42)
    for y in (1.75, 1.95):
        m.ring(0.43, 0.035, (-1.42, y, -1.3), "orange enamel", sides=24, around=6)
    # The pump: a big round house on two saddles.
    for x in (-0.42, 0.72):
        m.plate([(-1.05, 0), (1.05, 0), (0.92, 0.95), (-0.92, 0.95)], 0.26, (x, 0.46, 0.1), "iron", axis="x", bevel=0.04)
    m.lathe([(0, -1.0), (0.66, -1.0), (0.98, -0.86), (1.16, -0.62), (1.2, -0.4), (1.2, 0.5), (1.16, 0.72), (0.98, 0.94), (0.6, 1.06), (0, 1.06)], (0.12, 1.72, 0.1), "wine", axis="x", sides=40)
    for x in (-0.42, 0.72):
        m.lathe([(1.2, -0.11), (1.28, -0.1), (1.28, 0.1), (1.2, 0.11)], (x, 1.72, 0.1), "steel", axis="x", sides=40)
    m.lathe([(1.2, -0.16), (1.225, -0.15), (1.225, 0.15), (1.2, 0.16)], (0.15, 1.72, 0.1), "enamel", axis="x", sides=40)
    m.plate([(-0.5, 0), (0.62, 0), (0.62, 0.72), (0.2, 1.3), (-0.5, 1.3)], 1.5, (1.0, 0.46, 0), "wine", bevel=0.06)
    # A flywheel at the front keeps it going.
    m.cyl(0.32, 0.3, (0.14, 1.72, 1.36), "iron", axis="z", bevel=0.05, sides=20)
    with m.node("wheel", at=(0.14, 1.72, 1.66), axis="z", turns=-1.4):
        m.lathe([(0.8, -0.09), (0.96, -0.09), (0.98, -0.05), (0.98, 0.05), (0.96, 0.09), (0.8, 0.09), (0.78, 0.05), (0.78, -0.05), (0.8, -0.09)], (0, 0, 0), "orange", axis="z", sides=40)
        for i in range(5):
            a = i * math.tau / 5
            m.box((0.68, 0.13, 0.07), (math.cos(a) * 0.46, math.sin(a) * 0.46, 0), "orange", turn=(0, 0, a), bevel=0.02, like="spoke")
        m.cyl(0.17, 0.3, (0, 0, 0.02), "brass", axis="z", bevel=0.04, sides=18)
    # On top: how much comes in, and a wheel to close it.
    m.cyl(0.26, 0.24, (0.15, 2.98, 0.1), "steel", bevel=0.04, sides=20)
    m.box((1.02, 0.62, 0.42), (0.15, 3.38, 0.1), "iron", bevel=0.07)
    gauge(m, (-0.1, 3.4, 0.3), 0.19, 0.7)
    gauge(m, (0.4, 3.4, 0.3), 0.19, 0.45)
    m.cyl(0.07, 0.5, (-1.42, 4.3, -0.6), "steel", bevel=0.01, sides=10)
    m.cyl(0.2, 0.16, (-1.42, 4.14, -0.6), "iron", bevel=0.04, sides=16)
    m.ring(0.4, 0.05, (-1.42, 4.52, -0.6), "yellow enamel", sides=28, around=8)
    for i in range(3):
        a = i * math.tau / 3 + 0.4
        m.pipe([(-1.42, 4.52, -0.6), (-1.42 + math.cos(a) * 0.4, 4.52, -0.6 + math.sin(a) * 0.4)], 0.035, "yellow enamel", sides=6, caps=False)
    # The motor behind it.
    m.box((1.5, 0.3, 0.9), (0.35, 0.6, -1.42), "steel", bevel=0.04)
    m.lathe([(0, -0.62), (0.4, -0.62), (0.46, -0.54), (0.46, 0.5), (0.36, 0.62), (0, 0.62)], (0.35, 1.2, -1.42), "wine", axis="x", sides=26)
    for i in range(7):
        m.ring(0.47, 0.03, (-0.02 + i * 0.12, 1.2, -1.42), "wine", axis="x", sides=26, around=5)
    m.pipe([(0.35, 1.6, -1.42), (0.35, 2.25, -1.42), (0.35, 2.55, -0.95)], 0.08, "copper", bend=0.25)
    chimney(m, (1.3, 0.46, -1.55), 0.14, 2.5)
    sign(m, "origin", (-1.5, 1.05, 1.5), r=0.38, turn=(0.85, 0, 0))
    m.box((0.12, 0.62, 0.12), (-1.5, 0.74, 1.42), "iron", bevel=0.02)
    m.pipe([(1.55, 0.4, 1.7), (1.55, 1.9, 1.7)], 0.06, "iron", sides=8)
    beacon(m, (1.55, 1.86, 1.7))
    m.anchor("smoke", (1.3, 3.05, -1.55))


def step(m: Model) -> None:
    """Runs somebody's own code. It reads that from a tape, because it's that kind of factory."""
    frame(m)
    intake(m, "cream")
    outlet(m)
    m.box((3.0, 1.25, 3.5), (0, 1.2, 0), "cream", round=0.2, bevel=0.06)
    m.box((3.12, 0.14, 3.62), (0, 1.88, 0), "steel", round=0.24, bevel=0.04)
    # The cabinet with the reels stands at the back.
    m.box((2.7, 2.0, 1.1), (0, 2.92, -0.95), "cream", round=0.14, bevel=0.06)
    m.box((2.42, 1.5, 0.08), (0, 3.06, -0.4), "black enamel", bevel=0.03)
    m.box((2.86, 0.14, 1.26), (0, 3.98, -0.95), "steel", bevel=0.05)
    m.bolts([(x, y, -0.35) for x in (-1.1, 1.1) for y in (2.42, 3.7)], 0.04, "brass", axis="z")
    for name, x, turns in (("reel left", -0.58, 1.1), ("reel right", 0.58, 1.1)):
        m.cyl(0.11, 0.18, (x, 3.2, -0.29), "iron", axis="z", bevel=0.02, sides=14)
        with m.node(name, at=(x, 3.2, -0.16), axis="z", turns=turns):
            holes = [circle(math.cos(a) * 0.3, math.sin(a) * 0.3, 0.115, 12) for a in (i * math.tau / 3 for i in range(3))]
            for z in (-0.07, 0.07):
                m.plate(circle(0, 0, 0.5, 32), 0.025, (0, 0, z), "steel", holes=holes, bevel=0.006)
            m.cyl(0.36 if x < 0 else 0.24, 0.1, (0, 0, 0), "leather", axis="z", bevel=0, sides=28)
            m.cyl(0.09, 0.26, (0, 0, 0.02), "orange enamel", axis="z", bevel=0.02, sides=12)
    # The tape runs past a head that reads it.
    m.box((0.46, 0.2, 0.2), (0, 2.52, -0.28), "iron", bevel=0.03)
    for x in (-0.36, 0.36):
        m.cyl(0.07, 0.2, (x, 2.52, -0.26), "brass", axis="z", bevel=0.02, sides=12)
    m.pipe([(-0.93, 3.12, -0.16), (-0.42, 2.46, -0.16), (0.42, 2.46, -0.16), (0.8, 3.08, -0.16)], 0.018, "leather", bend=0.06, sides=5)
    # A desk with a screen and keys, for whoever wants to know what it says.
    m.plate([(-1.7, 0), (-0.25, 0), (-0.25, 0.86), (-0.75, 0.86), (-1.7, 0.3)], 2.3, (-0.1, 1.95, 0), "cream", axis="x", bevel=0.05)
    slope = math.atan2(0.56, 0.95)
    with m.at(-0.1, 2.545, 1.21, turn=(slope, 0, 0)):
        m.box((1.0, 0.06, 0.78), (-0.48, 0, 0), "iron", bevel=0.03)
        with m.node("glow"):
            m.box((0.84, 0.02, 0.62), (-0.48, 0.035, 0), "ink", bevel=0)
            for i, (long, start) in enumerate(((0.36, 0), (0.52, 0.08), (0.3, 0.08), (0.44, 0), (0.1, 0))):
                m.box((long, 0.012, 0.045), (-0.84 + start + long / 2, 0.05, -0.22 + i * 0.11), "blue light", bevel=0)
        for i in range(3):
            for j in range(4):
                m.box((0.13, 0.07, 0.12), (0.26 + j * 0.19, 0.02, -0.18 + i * 0.18), "orange enamel" if (i, j) == (2, 3) else "enamel", bevel=0.02, steps=1, like="key")
    vent(m, (0.8, 0.6), (-0.6, 1.2, 1.77), "cream", slats=4)
    sign(m, "step", (0.78, 1.28, 1.78), r=0.34, turn=(QUARTER - 0.1, 0, 0))
    vent(m, (1.6, 0.9), (0, 3.0, -1.52), "cream", turn=(0, math.pi, 0))
    m.pipe([(1.2, 1.9, -1.2), (1.62, 1.9, -1.2), (1.62, 3.4, -1.2), (1.3, 3.4, -1.2)], 0.06, "copper", bend=0.16)
    chimney(m, (-0.95, 4.02, -1.1), 0.13, 0.85)
    beacon(m, (0.98, 4.05, -0.95))
    m.anchor("smoke", (-0.95, 4.95, -1.1))


def gate(m: Model) -> None:
    """Stands over the outgoing belt when a machine has checks. One light on top for every check."""
    for s in (-1, 1):
        m.box((0.62, 0.16, 0.42), (0, 0.1, s * 1.0), "iron", bevel=0.04)
        m.box((0.34, 0.5, 0.3), (0, 0.42, s * 0.98), "hazard", bevel=0.03)
        m.box((0.24, 1.5, 0.22), (0, 1.35, s * 0.98), "cream", bevel=0.03)
        m.bolts([(x, 0.18, s * 1.13) for x in (-0.2, 0.2)], 0.045)
        m.box((0.16, 0.3, 0.1), (0, 0.78, s * 0.84), "iron", bevel=0.02)
        with m.node("glow"):
            m.cyl(0.05, 0.02, (0, 0.78, s * 0.785), "white light", axis="z", bevel=0, sides=10)
    m.box((0.54, 0.52, 2.5), (0, 2.26, 0), "cream", round=0, bevel=0.08)
    m.box((0.58, 0.12, 2.54), (0, 2.1, 0), "iron", bevel=0.03)
    m.box((0.36, 0.06, 2.3), (0, 2.53, 0), "iron", bevel=0.02)
    m.pipe([(0.0, 2.3, 1.2), (0, 2.3, 1.42), (0, 0.3, 1.3)], 0.035, "rubber", sides=6, bend=0.15)
    m.bolts([(0.28, 2.32, z) for z in (-1.05, 0, 1.05)], 0.035, "brass", axis="x")


def hood(m: Model) -> int:
    """Goes over belts that split or cross. Everything on them fits below it."""
    for x, z in corners(0.72):
        m.box((0.16, 0.92, 0.16), (x, 0.46, z), "iron", bevel=0.02)
        m.box((0.3, 0.08, 0.3), (x, 0.05, z), "iron", bevel=0.02)
    m.box((1.72, 0.2, 1.72), (0, 0.98, 0), "sheet steel", round=0.2, bevel=0.05)
    m.box((1.24, 0.05, 1.24), (0, 1.09, 0), "black enamel", round=0.14, bevel=0.02)
    for a in range(4):
        with m.at(0, 0, 0, turn=(0, a * QUARTER, 0)):
            m.box((1.24, 0.09, 0.04), (0, 0.98, 0.85), "hazard", bevel=0.01)
    vent(m, (0.62, 0.62), (0, 1.115, 0), "iron", slats=4, turn=(-QUARTER, 0, 0))
    m.bolts([(x, 1.08, z) for x, z in corners(0.72)], 0.05, "brass")
    return 512


def dock(m: Model) -> int:
    """For machines with many inputs. One piece for every belt, next to each other."""
    wide = 1.1
    m.box((1.0, 0.06, wide), (-0.05, 0.17, 0), "iron", bevel=0)
    m.box((0.05, 1.3, wide), (0.3, 0.85, 0), "dark", bevel=0)
    m.plate([(-0.72, 1.28), (0.42, 1.28), (0.42, 1.95), (-0.1, 1.95), (-0.72, 1.5)], wide, (0, 0, 0), "steel", bevel=0)
    m.box((0.1, 0.1, wide), (-0.68, 1.3, 0), "hazard", bevel=0)
    m.bolts([(-0.42, 1.735, z) for z in (-0.4, 0, 0.4)], 0.045)
    m.box((0.3, 0.05, 0.6), (0.14, 1.96, 0), "iron", bevel=0.02)
    for i in range(3):
        m.box((0.035, 0.94, 0.34), (-0.5 + (i % 2) * 0.03, 0.82, (i - 1) * 0.367), "rubber", bevel=0.012, steps=1)
    return 512


def dock_end(m: Model) -> int:
    """Closes both ends of a loading dock. The world turns it around for the other end."""
    m.plate([(-0.78, 0.12), (0.46, 0.12), (0.46, 2.02), (-0.12, 2.02), (-0.78, 1.54)], 0.12, (0, 0, 0), "hazard", bevel=0.03)
    m.box((0.5, 0.12, 0.2), (-0.15, 0.2, 0), "iron", bevel=0.03)
    return 256


def foundation(m: Model) -> int:
    """Every machine stands on one."""
    m.box((6.1, 0.15, 6.1), (0, 0.045, 0), "concrete", round=0.12, bevel=0.04)
    m.box((5.5, 0.06, 5.5), (0, 0.115, 0), "concrete", round=0.1, bevel=0.02)
    return 512


MODELS: dict[str, Callable[[Model], int | None]] = {
    "source": source,
    "seed": seed,
    "view": view,
    "table": table,
    "incremental": incremental,
    "ephemeral": ephemeral,
    "exposure": exposure,
    "origin": origin,
    "step": step,
    "gate": gate,
    "hood": hood,
    "dock": dock,
    "dock-end": dock_end,
    "foundation": foundation,
}
