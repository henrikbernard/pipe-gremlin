"""Where releases are put together, and leave from."""

from __future__ import annotations

import math
from collections.abc import Callable

from kit import QUARTER, Model
from machines import corners, ladder, sign

#: These have to agree with world/src/scene/pad.ts.
RADIUS, STAND, TOWER, CRATE = 7.0, 1.15, -3.2, 0.86
PALLET = (4.2, -0.5)
TANKS = (0.4, -5.2)


def pad(m: Model) -> int:
    """The ground with everything that stays on it, the tower, its arms, and the ring that builds the rocket."""
    m.lathe([(RADIUS + 0.12, -0.03), (RADIUS + 0.12, 0.08), (RADIUS, 0.13), (RADIUS - 0.4, 0.13), (RADIUS - 0.42, 0.11), (2.9, 0.11)], (0, 0, 0), "concrete", sides=72)
    count = 36
    for i in range(count):
        a = i / count * math.tau
        with m.at(math.cos(a) * (RADIUS - 0.95), 0.11, math.sin(a) * (RADIUS - 0.95), turn=(0, QUARTER - a, 0)):
            m.box((0.86, 0.024, 0.46), (0, 0, 0), "orange enamel" if i % 2 else "enamel", bevel=0, dense=0.7)
    m.lathe([(4.75, 0.108), (4.75, 0.121), (4.6, 0.121), (4.6, 0.108)], (0, 0, 0), "enamel", sides=64, dense=0.7)
    m.lathe([(3.0, 0.1), (3.0, 0.17), (2.86, 0.2), (2.72, 0.17), (2.72, 0.06), (0, 0.04)], (0, 0, 0), "scorched", sides=48)
    # The road from the factory.
    start, slabs = -(RADIUS + 10 - 2.2 - 2), 3
    long = (-RADIUS - start) / slabs
    for i in range(slabs):
        m.box((long - 0.12, 0.16, 3), (start + long * (i + 0.5), -0.01, 0), "concrete", bevel=0.05, dense=0.7)
        for z in (-1.3, 1.3):
            m.box((long * 0.55, 0.02, 0.1), (start + long * (i + 0.5), 0.075, z), "enamel", bevel=0, dense=0.7)
    # The stand, open in the middle for the fire.
    m.lathe([(1.0, STAND - 0.24), (1.3, STAND - 0.24), (1.34, STAND - 0.2), (1.34, STAND - 0.02), (1.28, STAND + 0.02), (1.02, STAND + 0.02), (0.98, STAND - 0.02), (0.98, STAND - 0.2), (1.0, STAND - 0.24)], (0, 0, 0), "steel", sides=36)
    m.bolts([(math.cos(a) * 1.16, STAND + 0.02, math.sin(a) * 1.16) for a in (i * math.tau / 16 for i in range(16))], 0.05, "iron")
    for a in (QUARTER / 2 + i * QUARTER for i in range(4)):
        with m.at(0, 0, 0, turn=(0, a, 0)):
            m.plate([(1.0, 0.05), (2.1, 0.05), (2.1, 0.2), (1.38, STAND - 0.06), (1.0, STAND - 0.1)], 0.2, (0, 0, 0), "iron", bevel=0.03, like="leg")
            m.pipe([(1.45, 0.9, 0), (2.35, 0.12, 0)], 0.06, "steel", sides=7, like="strut")
    m.lathe([(1.0, 0.05), (0.62, 0.22), (0.28, 0.5), (0, 0.78)], (0, 0, 0), "scorched", sides=24)
    # Where the cargo waits.
    x, z = PALLET
    for i in (-1, 0, 1):
        m.box((CRATE * 3.4, 0.07, 0.4), (x, 0.32, z + i * CRATE * 0.8), "wood", bevel=0.015)
    for i in (-1, 0, 1):
        m.box((0.2, 0.18, CRATE * 2.15), (x + i * CRATE * 1.45, 0.2, z), "wood", bevel=0.015)
    # Fuel, with a hose to the rocket.
    with m.at(TANKS[0], 0.12, TANKS[1]):
        for dx, height in ((-0.75, 2.6), (0.75, 2.6)):
            m.lathe([(0.62, 0.2), (0.66, 0.3), (0.66, height - 0.45), (0.58, height - 0.2), (0.34, height - 0.05), (0, height)], (dx, 0, 0), "white", sides=28)
            m.lathe([(0.65, 1.3), (0.68, 1.33), (0.68, 1.55), (0.65, 1.58)], (dx, 0, 0), "orange enamel", sides=28)
            m.lathe([(0.72, 0), (0.72, 0.18), (0.6, 0.3)], (dx, 0, 0), "iron", sides=28)
            m.cyl(0.09, 0.2, (dx, height + 0.05, 0), "brass", sides=10)
        m.pipe([(-0.75, 2.7, 0), (-0.75, 2.95, 0), (0.75, 2.95, 0), (0.75, 2.7, 0)], 0.055, "copper", bend=0.15, sides=8)
        m.pipe([(0, 2.95, 0), (0, 3.02, 0)], 0.09, "brass", sides=8)
        ladder(m, (0.75, 0.1, 0.7), 2.2)
        m.pipe([(-0.1, 0.4, 0.5), (-0.1, 0.12, 0.9), (0.1, 0.06, 2.3), (0.15, 0.07, 3.0)], 0.08, "rubber", bend=0.4, sides=8)
    # Lights for when it's late, and cones for whoever comes too close.
    for a in (0.95, 2.2, -0.75, -2.35):
        with m.at(math.cos(a) * 6.35, 0.1, math.sin(a) * 6.35, turn=(0, -a - QUARTER, 0)):
            m.cyl(0.2, 0.1, (0, 0.05, 0), "iron", sides=12)
            m.pipe([(0, 0.05, 0), (0, 1.5, 0)], 0.05, "iron", sides=7, like="light post")
            m.box((0.66, 0.36, 0.16), (0, 1.62, 0.03), "black", bevel=0.04, turn=(-0.35, 0, 0), like="light box")
            with m.node("glow"):
                for dx in (-0.16, 0.16):
                    m.cyl(0.115, 0.02, (dx, 1.655, 0.115), "white light", turn=(QUARTER - 0.35, 0, 0), bevel=0, sides=12)
    for a, r in ((0.45, 5.35), (0.75, 5.4), (2.9, 5.5), (-0.2, 5.6)):
        with m.at(math.cos(a) * r, 0.11, math.sin(a) * r):
            m.box((0.4, 0.05, 0.4), (0, 0.025, 0), "black enamel", round=0.06, bevel=0.015, like="cone foot")
            m.lathe([(0.16, 0.05), (0.13, 0.17)], (0, 0, 0), "orange enamel", sides=14, like="cone 1")
            m.lathe([(0.13, 0.17), (0.095, 0.3)], (0, 0, 0), "enamel", sides=14, like="cone 2")
            m.lathe([(0.095, 0.3), (0.045, 0.5), (0, 0.51)], (0, 0, 0), "orange enamel", sides=14, like="cone 3")
    tower(m)
    with m.node("arms", at=(TOWER, 0, 0), axis="y"):
        for y, reach in ((STAND + 2.9, 1.62), (STAND + 5, 1.82)):
            m.box((0.5, 0.34, 0.62), (0.32, y, 0), "iron", bevel=0.05)
            for s in (-0.2, 0.2):
                m.box((reach, 0.12, 0.09), (reach / 2 + 0.2, y + 0.12, s), "enamel", bevel=0.02)
                m.box((reach, 0.1, 0.09), (reach / 2 + 0.2, y - 0.14, s), "enamel", bevel=0.02)
            for i in range(5):
                t = 0.62 + i * (reach - 0.7) / 4
                m.box((0.05, 0.26, 0.36), (t, y - 0.01, 0), "steel", bevel=0.01, steps=1, turn=(0, 0, 0.5 if i % 2 else -0.5))
            m.box((0.16, 0.5, 0.92), (reach + 0.1, y, 0), "hazard", bevel=0.04)
            m.box((0.08, 0.4, 0.8), (reach + 0.2, y, 0), "rubber", bevel=0.02)
            m.pipe([(0.4, y + 0.24, 0.1), (reach * 0.5, y + 0.12, 0.34), (reach + 0.05, y + 0.22, 0.2)], 0.045, "rubber", bend=0.4, sides=7)
    with m.node("printer", at=(0, STAND, 0), axis="y"):
        m.lathe([(2.3, -0.14), (2.52, -0.14), (2.56, -0.1), (2.56, 0.1), (2.52, 0.14), (2.3, 0.14), (2.26, 0.1), (2.26, -0.1), (2.3, -0.14)], (0, 0, 0), "mustard", sides=56)
        m.bolts([(math.cos(a) * 2.41, 0.14, math.sin(a) * 2.41) for a in (i * math.tau / 24 for i in range(24))], 0.045, "iron")
        for i in range(4):
            with m.at(0, 0, 0, turn=(0, i * QUARTER, 0)):
                m.box((0.62, 0.52, 0.66), (2.42, 0, 0), "iron", bevel=0.07)
                m.box((0.5, 0.1, 0.5), (2.42, 0.3, 0), "hazard", bevel=0.02)
                m.lathe([(0.17, 0), (0.17, 0.12), (0.1, 0.3), (0.04, 0.5), (0, 0.5)], (2.14, -0.02, 0), "brass", turn=(0, 0, QUARTER), sides=14)
                m.pipe([(2.6, 0.26, 0.2), (2.6, 0.5, 0.2), (2.25, 0.4, 0.1), (2.05, 0.1, 0.02)], 0.035, "rubber", bend=0.15, sides=6)
                with m.node("printer glow", axis="y"):
                    m.cyl(0.05, 0.02, (1.63, -0.02, 0), "blue light", axis="x", bevel=0, sides=8)
                    m.cyl(0.07, 0.03, (2.42, 0.36, 0), "orange light", bevel=0.01, sides=10)
    return 2048


def tower(m: Model) -> None:
    half, top, floors = 0.44, 9.2, 6
    with m.at(TOWER, 0, 0):
        m.box((1.5, 0.36, 1.5), (0, 0.25, 0), "concrete", bevel=0.06)
        m.bolts([(x, 0.43, z) for x, z in corners(0.62)], 0.07)
        for i in range(floors):
            y0, y1 = 0.4 + i * (top - 0.4) / floors, 0.4 + (i + 1) * (top - 0.4) / floors
            paint = "enamel" if i % 2 else "rust"
            for x, z in corners(half):
                m.box((0.16, y1 - y0 + 0.01, 0.16), (x, (y0 + y1) / 2, z), paint, bevel=0.025, steps=1, like=f"post {paint}")
            for a in range(4):
                with m.at(0, 0, 0, turn=(0, a * QUARTER, 0)):
                    m.box((half * 2, 0.11, 0.1), (0, y1 - 0.05, half), paint, bevel=0.015, steps=1, like=f"beam {paint}")
                    if a != 1:
                        long, lean = math.hypot(half * 2, y1 - y0 - 0.1), math.atan2(half * 2, y1 - y0 - 0.1)
                        for s in (-1, 1):
                            m.box((0.06, long, 0.05), (0, (y0 + y1) / 2 - 0.05, half + s * 0.02), "steel", turn=(0, 0, s * lean), bevel=0.01, steps=1, like="brace")
            if i in (2, 4):
                m.box((1.7, 0.07, 1.5), (-0.2, y1, 0), "steel", bevel=0.02)
                for z in (-0.72, 0.72):
                    m.pipe([(-1.0, y1, z), (-1.0, y1 + 0.5, z), (0.5, y1 + 0.5, z), (0.5, y1, z)], 0.03, "yellow enamel", bend=0.06, sides=6)
                m.pipe([(-1.02, y1 + 0.5, -0.72), (-1.02, y1 + 0.5, 0.72)], 0.03, "yellow enamel", sides=6)
        ladder(m, (-half - 0.12, 0.45, 0), top - 1.0, turn=(0, -QUARTER, 0))
        m.pipe([(0.2, 0.4, -half - 0.1), (0.2, top - 0.6, -half - 0.1), (0.2, top - 0.5, 0)], 0.07, "copper", sides=8)
        m.box((1.34, 0.16, 1.34), (0, top, 0), "iron", bevel=0.04)
        # A small crane on top.
        m.box((0.44, 0.5, 0.44), (-0.32, top + 0.32, 0), "rust", bevel=0.05)
        m.box((2.3, 0.16, 0.2), (0.25, top + 0.62, 0), "yellow enamel", bevel=0.03)
        m.box((0.4, 0.34, 0.4), (-0.85, top + 0.6, 0), "iron", bevel=0.05)
        m.pipe([(1.28, top + 0.56, 0), (1.28, top - 0.35, 0)], 0.018, "steel", sides=5)
        m.lathe([(0.0, -0.1), (0.08, -0.05), (0.08, 0.06), (0, 0.1)], (1.28, top - 0.4, 0), "orange enamel", sides=10)
        m.cyl(0.2, 0.1, (-0.32, top + 0.62, 0), "steel", sides=14)
        m.cyl(0.1, 0.3, (-0.32, top + 0.8, 0), "iron", sides=10)
        m.cyl(0.24, 0.1, (-0.32, top + 0.98, 0), "brass", sides=16)
        m.anchor("lamp", (-0.32, top + 1.16, 0))


def rocket(m: Model) -> int:
    """7.7 high from its nozzle to its tip."""
    m.lathe([(0.86, 0.0), (0.92, 0.02), (0.84, 0.3), (0.62, 0.62), (0.58, 0.8)], (0, 0, 0), "iron", sides=28)
    m.lathe([(0.55, 0.8), (0.8, 0.05), (0.86, 0.0)][::-1], (0, 0, 0), "copper", sides=28)
    m.ring(0.74, 0.04, (0, 0.42, 0), "brass", sides=28, around=6)
    hull = [(0.55, 0.6), (0.8, 0.66), (1.22, 1.0), (1.42, 1.6)]
    m.lathe(hull, (0, 0, 0), "green", sides=44)
    m.lathe([(1.42, 1.6), (1.49, 2.0), (1.53, 2.4), (1.55, 3.2), (1.53, 3.7), (1.49, 4.2), (1.43, 4.65), (1.34, 5.1)], (0, 0, 0), "cream", sides=44)
    m.lathe([(1.34, 5.1), (1.24, 5.5), (1.13, 5.85), (0.98, 6.25), (0.8, 6.6), (0.62, 6.93), (0.42, 7.2), (0.2, 7.42), (0, 7.5)], (0, 0, 0), "orange", sides=44)
    for y, r, paint in ((1.62, 1.44, "brass"), (2.32, 1.55, "orange enamel"), (5.1, 1.36, "brass")):
        m.lathe([(r - 0.03, y - 0.13), (r + 0.025, y - 0.1), (r + 0.025, y + 0.1), (r - 0.03, y + 0.13)], (0, 0, 0), paint, sides=44)
    for y, r in ((3.3, 1.55), (4.45, 1.46)):
        m.ring(r - 0.012, 0.022, (0, y, 0), "steel", sides=44, around=5)
    for y, r in ((2.0, 1.49), (2.62, 1.545), (4.85, 1.395), (1.35, 1.35)):
        for i in range(20):
            a = i * math.tau / 20
            with m.at(0, 0, 0, turn=(0, -a, 0)):
                m.bolts([(r, y, 0)], 0.04, "steel", axis="x")
    # A window, with somebody's light on.
    with m.at(0, 3.85, 1.43):
        m.lathe([(0.62, -0.16), (0.62, 0.1), (0.56, 0.17), (0.46, 0.17), (0.42, 0.1), (0.42, 0.0)], (0, 0, 0), "brass", axis="z", sides=30)
        m.bolts([(math.cos(a) * 0.54, math.sin(a) * 0.54, 0.17) for a in (i * math.tau / 10 for i in range(10))], 0.035, "iron", axis="z")
        m.lathe([(0.44, 0.02), (0.36, 0.1), (0.2, 0.15), (0, 0.17)], (0, 0, 0), "window", axis="z", sides=24)
    for a in (math.tau / 3, -math.tau / 3):
        with m.at(0, 0, 0, turn=(0, a, 0)):
            m.lathe([(0.34, -0.1), (0.34, 0.06), (0.24, 0.1), (0.22, 0.03), (0, 0.03)], (0, 4.0, 1.49), "brass", axis="z", sides=20)
    sign(m, "gremlin", (0, 2.86, 1.56), r=0.42, turn=(QUARTER, 0, 0))
    m.lathe([(0.1, 7.42), (0.13, 7.5), (0.06, 7.58), (0.045, 7.7), (0, 7.72)], (0, 0, 0), "brass", sides=14)
    fin = [(0.95, 0.85), (1.75, 0.2), (2.18, -0.42), (2.36, -0.42), (2.46, 0.3), (2.3, 1.2), (1.9, 2.0), (1.4, 2.75)]
    for a in (QUARTER, QUARTER + math.tau / 3, QUARTER - math.tau / 3):
        with m.at(0, 0, 0, turn=(0, a, 0)):
            m.plate(fin, 0.2, (0, 0, 0), "orange", bevel=0.06, like="fin")
            m.plate([(1.62, 0.62), (2.1, 0.06), (2.22, 0.4), (2.08, 1.1), (1.74, 1.72), (1.5, 1.9)], 0.24, (0, 0, 0), "enamel", bevel=0.02, like="fin panel")
            m.lathe([(0.1, -0.52), (0.14, -0.48), (0.14, -0.4), (0.06, -0.34)], (2.27, 0, 0), "rubber", sides=10, like="foot")
    return 1024


def crate(m: Model) -> int:
    """Pale, because it gets the colour of the data that's in it."""
    s = CRATE
    m.box((s, s, s), (0, 0, 0), "pale", bevel=0.05)
    for y in (-0.4, 0.4):
        for a in range(4):
            with m.at(0, 0, 0, turn=(0, a * QUARTER, 0)):
                m.box((s * 1.04, s * 0.13, s * 0.06), (0, y * s, s * 0.5), "pale frame", bevel=0.012, steps=1, like=f"edge {y}")
    for a in range(4):
        with m.at(0, 0, 0, turn=(0, a * QUARTER, 0)):
            m.box((s * 0.13, s * 0.72, s * 0.05), (s * 0.44, 0, s * 0.5), "pale frame", bevel=0.012, steps=1, like="stile")
            m.box((s * 0.1, s * 0.95, s * 0.03), (0, 0, s * 0.5), "pale frame", bevel=0.01, steps=1, turn=(0, 0, 0.78), like="cross")
    for x, z in ((-0.22, 0), (0.22, 0)):
        m.box((s * 0.12, s * 0.04, s * 0.94), (x * s, s * 0.5, z), "pale frame", bevel=0.01, steps=1)
    return 256


MODELS: dict[str, Callable[[Model], int | None]] = {"pad": pad, "rocket": rocket, "crate": crate}
