"""You, and the gremlin. Both look towards you, and every limb is a piece that the world can move."""

from __future__ import annotations

import math
from collections.abc import Callable

from kit import QUARTER, Model
from machines import circle


def gremlin(m: Model) -> int:
    m.crowd = False
    # Dungarees, with a belt full of tools.
    m.blob([((0, 0.66, -0.01), (0.27, 0.3, 0.23)), ((0, 0.5, 0.03), (0.33, 0.25, 0.29))], "gremlin", faces=360)
    trousers = m.blob([((0, 0.47, 0.03), (0.355, 0.235, 0.315)), ((0, 0.35, 0), (0.3, 0.14, 0.24))], "denim", faces=420)
    m.box((0.34, 0.27, 0.07), (0, 0.74, 0.26), "denim", turn=(-0.2, 0, 0), bevel=0.035, round=0.05)
    m.box((0.19, 0.11, 0.03), (0, 0.72, 0.305), "denim", turn=(-0.2, 0, 0), bevel=0.014)
    for s in (-1, 1):
        m.pipe([(s * 0.13, 0.83, 0.27), (s * 0.17, 0.95, 0.12), (s * 0.17, 0.94, -0.12), (s * 0.12, 0.68, -0.27)], 0.03, "denim", bend=0.12, sides=8)
        m.cyl(0.035, 0.03, (s * 0.13, 0.83, 0.295), "brass", turn=(QUARTER - 0.2, 0, 0), sides=10, bevel=0.01)
    m.pipe(trousers.around(0.46, 0.012), 0.042, "leather", bend=0.05, sides=7, caps=False)
    with m.at(0, 0.46, 0.025):
        m.box((0.15, 0.13, 0.05), (0, 0, 0.345), "brass", bevel=0.02)
        for a, w in ((0.35, 0.17), (2.75, 0.19), (3.7, 0.16), (5.5, 0.16)):
            with m.at(math.cos(a) * 0.4, -0.05, math.sin(a) * 0.36, turn=(0, QUARTER - a, 0)):
                m.box((w, 0.17, 0.1), (0, 0, 0), "leather", bevel=0.03)
                m.box((w + 0.02, 0.06, 0.115), (0, 0.065, 0.003), "leather", bevel=0.02)
        m.cyl(0.02, 0.26, (-0.36, 0.06, -0.14), "steel", turn=(0.2, 0, 0.2), sides=7, bevel=0.005)
        m.cyl(0.035, 0.14, (-0.39, 0.22, -0.115), "orange enamel", turn=(0.2, 0, 0.2), sides=9)

    with m.node("head", at=(0, 0.94, 0), axis="x"):
        skull = m.blob(
            [((0, 0.36, 0), (0.5, 0.39, 0.43)), ((-0.24, 0.24, 0.13), (0.24, 0.22, 0.25)), ((0.24, 0.24, 0.13), (0.24, 0.22, 0.25)), ((0, 0.17, 0.2), (0.28, 0.18, 0.25)), ((0, 0.52, 0.16), (0.36, 0.17, 0.25))],
            "gremlin", faces=1300, soft=8,
        )
        m.blob([((0, 0.265, 0.475), (0.125, 0.095, 0.12)), ((0, 0.33, 0.43), (0.07, 0.09, 0.08))], "gremlin dark", faces=200, soft=3, grain=0.02)
        # A grin with teeth in it.
        grin = [(x / 8 * 0.3, 0.075 + abs(x / 8) ** 2.2 * 0.125) for x in range(-8, 9)]
        m.pipe([skull.front(x, y, -0.006) for x, y in grin], 0.028, "pupil", bend=0.02, sides=8)
        for x, long in ((-0.2, 0.085), (-0.12, 0.045), (-0.045, 0.045), (0.045, 0.045), (0.12, 0.045), (0.2, 0.085)):
            y = 0.075 + abs(x / 0.3) ** 2.2 * 0.125
            m.lathe([(0, -long), (0.017, -long * 0.6), (0.026, 0), (0, 0.012)], (x, y + 0.012, skull.front(x, y, 0.012)[2]), "tooth", sides=8, turn=(-0.12, 0, 0))
        # They look up, because everybody else is taller.
        for s in (-1, 1):
            with m.at(*skull.front(s * 0.2, 0.47, -0.07), turn=(-0.42, s * 0.12, 0)):
                m.ball(0.18, (0, 0, 0), "eye", squash=(1, 1.06, 1), sides=24)
                m.ball(0.106, (-s * 0.03, 0.0, 0.088), "iris", squash=(1, 1.1, 0.92), sides=20)
                m.ball(0.066, (-s * 0.034, 0.0, 0.137), "pupil", squash=(0.75, 1.3, 0.9), sides=16)
                m.ball(0.028, (-s * 0.034 + 0.038, 0.05, 0.176), "tooth", sides=8)
                # Half a lid, because it's always up to something.
                m.lathe([(math.cos(a) * 0.196, math.sin(a) * 0.196) for a in (0.0, 0.3, 0.6, 0.9, 1.2)] + [(0, 0.196)], (0, 0.045, -0.01), "gremlin dark", turn=(-0.12, 0, s * 0.34), sides=20)
                m.ring(0.195, 0.02, (0, 0.045, -0.01), "gremlin dark", turn=(-0.12, 0, s * 0.34), sides=20, around=6)
        # Goggles, for when sparks fly.
        m.pipe(skull.around(0.6, 0.012, rise=0.12), 0.034, "leather", bend=0.05, sides=7, caps=False)
        for s in (-1, 1):
            with m.at(s * 0.17, 0.79, 0.12, turn=(-1.05, s * 0.2, 0)):
                m.lathe([(0.15, -0.09), (0.165, -0.06), (0.165, 0.05), (0.145, 0.075), (0.12, 0.06), (0.115, 0.03)], (0, 0, 0), "brass", axis="z", sides=20)
                m.lathe([(0.12, 0.03), (0.07, 0.05), (0, 0.058)], (0, 0, 0), "window", axis="z", sides=16)
        m.pipe([(-0.05, 0.82, 0.155), (0.05, 0.82, 0.155)], 0.028, "brass", sides=7)
        for i, (x, z, lean) in enumerate(((0, -0.05, 0), (-0.07, -0.02, 0.35), (0.07, -0.03, -0.4), (0.02, -0.13, 0.1))):
            m.lathe([(0.03, 0), (0.024, 0.09), (0.012, 0.17), (0, 0.2 + i * 0.012)], (x, 0.71, z - 0.1), "gremlin dark", turn=(-0.6, 0, lean), sides=7)
    for s, side in ((1, "left"), (-1, "right")):
        with m.node(f"ear {side}", at=(s * 0.43, 1.36, -0.03), axis="z"):
            m.leaf(0.86, 0.46, 0.12, 0.05, "gremlin", turn=(0, 0, 0.3) if s > 0 else (0, 0, math.pi - 0.3), curl=0.1 * s, at=(-0.06 * s, 0, 0))
            m.leaf(0.68, 0.31, 0.1, 0.02, "ear", turn=(0, 0, 0.3) if s > 0 else (0, 0, math.pi - 0.3), curl=0.075 * s, at=(0.0, 0.01, 0.045))
            if s < 0:
                m.ring(0.055, 0.013, (-0.5, 0.0, 0.0), "brass", axis="z", sides=14, around=6)
        with m.node(f"arm {side}", at=(s * 0.27, 0.86, -0.02), axis="x"):
            m.blob([((s * 0.02, -0.02, 0), (0.095, 0.095, 0.095)), ((s * 0.07, -0.13, 0), (0.07, 0.12, 0.07)), ((s * 0.1, -0.24, 0), (0.07, 0.07, 0.07))], "gremlin", faces=170, soft=3, grain=0.022)
        with m.node(f"hand {side}", at=(s * 0.375, 0.63, -0.02), axis="x"):
            m.blob(
                [((0, 0, 0), (0.072, 0.075, 0.072)), ((s * 0.01, -0.1, 0.02), (0.07, 0.12, 0.07)), ((s * 0.01, -0.23, 0.04), (0.095, 0.095, 0.08))]
                + [((s * 0.01 + dx, -0.33, 0.05), (0.034, 0.075, 0.036)) for dx in (-0.055, 0.005, 0.065)] + [((-s * 0.085, -0.24, 0.085), (0.035, 0.06, 0.04))],
                "gremlin", faces=420, soft=2, grain=0.018,
            )
            m.lathe([(0.082, -0.03), (0.092, -0.02), (0.092, 0.02), (0.082, 0.03)], (s * 0.01, -0.14, 0.025), "leather", sides=14)
        with m.node(f"leg {side}", at=(s * 0.16, 0.36, 0), axis="x"):
            m.blob([((0, 0, 0), (0.14, 0.13, 0.14)), ((0, -0.13, 0), (0.115, 0.12, 0.115))], "denim", faces=150, soft=3, grain=0.03)
            m.lathe([(0.12, -0.03), (0.135, -0.02), (0.135, 0.03), (0.12, 0.04)], (0, -0.19, 0), "denim", sides=14)
            m.cyl(0.09, 0.14, (0, -0.24, 0), "boot", sides=12)
            m.blob([((0, -0.27, 0.0), (0.12, 0.09, 0.13)), ((s * 0.02, -0.285, 0.15), (0.14, 0.085, 0.14))], "boot", faces=230, soft=3, grain=0.022)
            m.plate([(x * 0.142 + s * 0.012, y * 0.2 - 0.075) for x, y in circle(0, 0, 1, 18)], 0.045, (0, -0.34, 0), "leather", axis="y", bevel=0.01)
    with m.node("tail", at=(0, 0.42, -0.26), axis="y"):
        m.pipe([(0, 0, 0.05), (0, -0.12, -0.2), (0.02, 0.02, -0.46), (0.04, 0.3, -0.56), (0.02, 0.42, -0.45)], 0.036, "gremlin", bend=0.16, sides=8)
        m.lathe([(0, -0.05), (0.09, 0.0), (0.06, 0.08), (0, 0.2)], (0.018, 0.44, -0.43), "gremlin dark", turn=(0.75, 0, 0), sides=10)
    with m.node("tool", at=(-0.385, 0.38, 0.05), axis="x"):
        jaw = [(-0.05, 0), (0.05, 0), (0.05, 0.42), (0.12, 0.5), (0.135, 0.62), (0.07, 0.7), (0.055, 0.58), (-0.055, 0.58), (-0.07, 0.7), (-0.135, 0.62), (-0.12, 0.5), (-0.05, 0.42)]
        m.plate([(x, y - 0.12) for x, y in jaw], 0.06, (0, 0, 0), "sheet steel", axis="x", bevel=0.014)
        m.box((0.075, 0.24, 0.12), (0, 0.0, 0), "orange enamel", bevel=0.02)
    with m.node("lids", at=(0, 0.94, 0), hidden=True):
        for s in (-1, 1):
            m.ball(0.2, skull.front(s * 0.2, 0.47, -0.062), "gremlin dark", squash=(1, 1.06, 1), sides=20)
    return 1024


def engineer(m: Model) -> int:
    m.crowd = False
    hip = 0.86
    m.box((0.6, 0.3, 0.4), (0, hip + 0.03, 0), "trousers", round=0.12, bevel=0.06)
    jacket = m.blob([((0, hip + 0.32, 0), (0.33, 0.28, 0.235)), ((0, hip + 0.58, 0), (0.36, 0.22, 0.225)), ((-0.3, hip + 0.66, 0), (0.13, 0.12, 0.14)), ((0.3, hip + 0.66, 0), (0.13, 0.12, 0.14))], "jacket", faces=620, soft=5)
    for y in (0.27, 0.45):
        m.pipe(jacket.around(hip + y, 0.0), 0.03, "reflector", bend=0.03, sides=6, caps=False)
    for s in (-1, 1):
        m.pipe([jacket.front(s * 0.17, hip + 0.45), jacket.front(s * 0.175, hip + 0.56), jacket.front(s * 0.18, hip + 0.66), (s * 0.19, hip + 0.79, 0.02), (s * 0.18, hip + 0.7, -0.19)], 0.033, "reflector", bend=0.08, sides=6)
    m.pipe(jacket.around(hip + 0.14, 0.0), 0.05, "leather", bend=0.03, sides=7, caps=False)
    m.box((0.12, 0.11, 0.05), (0, hip + 0.14, 0.26), "brass", bevel=0.02)
    for a, w in ((0.6, 0.16), (2.5, 0.18), (0.0, 0.14), (math.pi, 0.14)):
        with m.at(math.cos(a) * 0.36, hip + 0.08, math.sin(a) * 0.27, turn=(0, QUARTER - a, 0)):
            m.box((w, 0.19, 0.1), (0, 0, 0), "leather", bevel=0.03)
            m.box((w + 0.015, 0.07, 0.115), (0, 0.07, 0.002), "leather", bevel=0.02)
    # Everything you need out here is on your back.
    m.box((0.5, 0.6, 0.26), (0, hip + 0.46, -0.33), "canvas", round=0.09, bevel=0.06)
    m.box((0.53, 0.2, 0.3), (0, hip + 0.73, -0.33), "canvas", round=0.09, bevel=0.06)
    m.box((0.34, 0.24, 0.1), (0, hip + 0.36, -0.49), "canvas", bevel=0.04)
    for x in (-0.13, 0.13):
        m.box((0.05, 0.36, 0.05), (x, hip + 0.62, -0.475), "leather", bevel=0.012)
        m.box((0.07, 0.06, 0.03), (x, hip + 0.52, -0.51), "brass", bevel=0.01)
    m.cyl(0.085, 0.62, (0, hip + 0.9, -0.33), "scarf", axis="x", sides=14, bevel=0.03)
    for x in (-0.17, 0.17):
        m.ring(0.09, 0.016, (x, hip + 0.9, -0.33), "leather", axis="x", sides=14, around=5)
    m.lathe([(0.0, -0.25), (0.06, -0.24), (0.085, -0.2), (0.085, 0.17), (0.05, 0.22), (0.03, 0.23), (0.03, 0.28), (0, 0.28)], (0.32, hip + 0.45, -0.36), "brass", sides=14)
    m.pipe([(0.32, hip + 0.72, -0.36), (0.36, hip + 0.86, -0.3), (0.3, hip + 0.82, -0.05), (0.27, hip + 0.68, 0.17)], 0.02, "rubber", bend=0.12, sides=6)
    m.pipe([(-0.27, hip + 0.7, -0.42), (-0.29, hip + 1.42, -0.48)], 0.012, "steel", sides=5)
    m.ball(0.032, (-0.291, hip + 1.44, -0.482), "orange enamel", sides=8)
    m.pipe([(math.cos(a) * 0.17, hip + 0.8 + math.sin(a * 2) * 0.012, math.sin(a) * 0.17 + 0.01) for a in (i * math.tau / 16 for i in range(17))], 0.07, "scarf", bend=0.03, sides=8, caps=False)
    m.box((0.13, 0.24, 0.05), (0.09, hip + 0.68, 0.23), "scarf", turn=(-0.12, 0, 0.15), bevel=0.02)

    with m.node("head", at=(0, hip + 0.84, 0), axis="x"):
        face = m.blob([((0, 0.2, 0.0), (0.245, 0.26, 0.25)), ((0, 0.1, 0.07), (0.19, 0.15, 0.17))], "person", faces=420, soft=4)
        m.blob([((0, 0.17, 0.265), (0.045, 0.05, 0.05))], "person", faces=60, soft=1, grain=0.02)
        m.pipe([face.front(-0.075, 0.075), face.front(0, 0.062, 0.002), face.front(0.075, 0.075)], 0.011, "pupil", bend=0.04, sides=5)
        # Safety first.
        m.pipe(face.around(0.245, 0.01), 0.026, "rubber", bend=0.03, sides=6, caps=False)
        for s in (-1, 1):
            with m.at(s * 0.1, 0.24, 0.235, turn=(0, s * 0.28, 0)):
                m.lathe([(0.098, -0.05), (0.106, -0.03), (0.106, 0.04), (0.092, 0.055), (0.076, 0.045)], (0, 0, 0), "black enamel", axis="z", sides=18)
                m.lathe([(0.08, 0.03), (0.04, 0.045), (0, 0.05)], (0, 0, 0), "window", axis="z", sides=14)
            m.cyl(0.1, 0.09, (s * 0.275, 0.2, 0.0), "orange enamel", axis="x", sides=16, bevel=0.03)
            m.cyl(0.075, 0.12, (s * 0.255, 0.2, 0.0), "black enamel", axis="x", sides=14, bevel=0.02)
        with m.at(0, 0.3, -0.005, turn=(-0.06, 0, 0)):
            dome = [(0.31, 0.0), (0.325, 0.015), (0.325, 0.05), (0.305, 0.07)] + [(math.cos(a) * 0.305, 0.07 + math.sin(a) * 0.25) for a in (0.2, 0.45, 0.7, 0.95, 1.2, 1.4)] + [(0, 0.32)]
            m.lathe(dome, (0, 0, 0), "white enamel", sides=32)
            m.plate([(-0.24, 0.1), (0.24, 0.1), (0.19, 0.4), (0.09, 0.47), (-0.09, 0.47), (-0.19, 0.4)], 0.04, (0, 0.03, 0), "white enamel", turn=(QUARTER + 0.12, 0, 0), bevel=0.012)
            m.pipe([(0, 0.13, 0.315), (0, 0.27, 0.22), (0, 0.345, 0.0), (0, 0.27, -0.22), (0, 0.13, -0.315)], 0.032, "orange enamel", bend=0.2, sides=8)
            for s in (-1, 1):
                m.pipe([(s * 0.14, 0.12, 0.285), (s * 0.13, 0.26, 0.19), (s * 0.12, 0.315, 0.0), (s * 0.13, 0.26, -0.19), (s * 0.14, 0.12, -0.285)], 0.02, "white enamel", bend=0.18, sides=6)
            m.box((0.17, 0.11, 0.08), (0, 0.16, 0.315), "black enamel", bevel=0.025, turn=(-0.2, 0, 0))
            m.lathe([(0.055, 0.02), (0.055, 0.05), (0.045, 0.055), (0, 0.05)], (0, 0.165, 0.315), "tooth", axis="z", turn=(QUARTER - 0.2, 0, 0), sides=14)
    for s, side in ((1, "left"), (-1, "right")):
        with m.node(f"arm {side}", at=(s * 0.39, hip + 0.66, 0), axis="x"):
            m.blob([((0, 0, 0), (0.125, 0.12, 0.125)), ((s * 0.025, -0.14, 0), (0.095, 0.15, 0.1)), ((s * 0.04, -0.29, 0), (0.09, 0.09, 0.09))], "jacket", faces=220, soft=3, grain=0.026)
            m.lathe([(0.098, -0.03), (0.112, -0.025), (0.112, 0.025), (0.098, 0.03)], (s * 0.03, -0.16, 0), "reflector", sides=16)
            m.lathe([(0.118, -0.02), (0.138, 0.02), (0.122, 0.08), (0.07, 0.12), (0, 0.13)], (s * 0.012, 0.0, 0), "black enamel", turn=(0, 0, -s * 0.35), sides=16)
        with m.node(f"hand {side}", at=(s * 0.43, hip + 0.36, 0), axis="x"):
            m.blob([((0, 0, 0), (0.088, 0.09, 0.088)), ((0, -0.13, 0.015), (0.08, 0.15, 0.082))], "jacket", faces=150, soft=3, grain=0.026)
            m.lathe([(0.078, -0.05), (0.105, -0.045), (0.105, 0.03), (0.085, 0.04)], (0, -0.2, 0.02), "leather", sides=16)
            m.blob([((0, -0.3, 0.035), (0.085, 0.09, 0.08)), ((0, -0.37, 0.05), (0.075, 0.07, 0.065)), ((-s * 0.075, -0.3, 0.085), (0.034, 0.065, 0.036))], "leather", faces=220, soft=2, grain=0.02)
        with m.node(f"leg {side}", at=(s * 0.165, hip, 0), axis="x"):
            m.blob([((0, 0, 0), (0.15, 0.13, 0.16)), ((0, -0.18, 0), (0.13, 0.18, 0.14)), ((0, -0.36, 0), (0.115, 0.1, 0.12))], "trousers", faces=230, soft=3, grain=0.03)
        with m.node(f"shin {side}", at=(s * 0.165, hip - 0.38, 0), axis="x"):
            m.blob([((0, 0, 0), (0.112, 0.11, 0.115)), ((0, -0.16, -0.01), (0.115, 0.16, 0.12))], "trousers", faces=180, soft=3, grain=0.028)
            m.box((0.17, 0.18, 0.08), (0, 0.0, 0.105), "black enamel", round=0.05, bevel=0.03)
            m.lathe([(0.115, -0.05), (0.135, -0.04), (0.135, 0.03), (0.12, 0.05)], (0, -0.24, 0), "leather", sides=16)
            m.blob([((0, -0.33, 0), (0.12, 0.11, 0.13)), ((0, -0.375, 0.13), (0.125, 0.085, 0.16))], "leather", faces=260, soft=3, grain=0.024)
            m.plate([(x * 0.135, y * 0.225 - 0.075) for x, y in circle(0, 0, 1, 20)], 0.06, (0, -0.445, 0), "boot", axis="y", bevel=0.015)
    return 1024


MODELS: dict[str, Callable[[Model], int | None]] = {"gremlin": gremlin, "engineer": engineer}
