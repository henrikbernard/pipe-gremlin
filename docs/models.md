# The models in the world

Every machine, tree and person in the world is made by a Python script that runs inside [Blender](https://www.blender.org). The results are in git, so you only need Blender when you want to change how something looks.

```bash
make look MODELS="table gremlin"    # quick pictures in art/look, changes nothing else
make models MODELS="table gremlin"  # makes them for the world
make open                           # shows them
```

Without `MODELS`, both do all of them. That takes a while, because Blender calculates where dirt collects and where paint wears off. It was made with Blender 5.3. Commit what `make models` changes together with the script.

## Where things are

| File | |
| --- | --- |
| `art/kit.py` | Boxes, pipes, gears, bolts and soft shapes, and how to put them together |
| `art/surfaces.py` | What things are made of: worn paint, brass, concrete, skin |
| `art/machines.py` | One machine for every kind of dbt node, and the foundations, gates, docks and hoods around them |
| `art/launch.py` | The launch pad, the rocket and its crates |
| `art/people.py` | You and the gremlin |
| `art/nature.py` | Plants, rocks and the ore on the belts |
| `art/ground.py` | The pictures of grass and earth |
| `art/build.py` | Runs all of it, and paints the textures |

Everything is measured the way the world does it: x to the right, y up, z towards you. A machine stands around the middle of its foundation. Belts come in from the left and leave to the right.

## What comes out

Each model is four files in `world/src/models`: its shape (`.glb`), its colours, its bumps (`-normal`), and how dark, rough and metallic it is (`-orm`). The pictures are apart from the shape because the world's security rules don't let a page load pictures from inside another file.

A shape has named pieces:

| Name | |
| --- | --- |
| `body` | Everything that doesn't move. Every model has one |
| `glow…` | Lights up when the machine works, and goes dark when it can't |
| `glass…` | You can see through it |
| Any other name | Moves. `axis` and `turns` say how it turns, `slides` how far it goes up and down |
| `…-far` | The same piece with fewer triangles, for when it's far away |
| `at lamp`, `at smoke` | Where the world puts the status lamp, and where smoke comes out |

A piece with `hidden` is one that you usually don't see, like the gremlin's closed eyelids. It throws no shadow on what's below it.

What moves shows what's really going on, so don't let anything on a machine move or light up that doesn't come from these names. The status lamp is always the world's own.

`world/tests/models.test.ts` checks that every model has the pieces that the world needs, fits in its place and stays small.

## Adding one

Write a function that takes a `Model` and add it to `MODELS` at the end of its file. It can return the size of its textures, which is 1024 pixels by default. Then add its name to the test. A new kind of dbt node needs a model with the same name as the kind.
