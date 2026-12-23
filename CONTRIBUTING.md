# Contributing to Pipe Gremlin

Thank you for your interest in contributing to Pipe Gremlin!

## The Rebuild

The Rust engine in `engine/` and the 3D world in `world/` are built and checked with `make check`. [AGENTS.md](AGENTS.md) says what's in which file, and which rules the code follows. They're for people too.

For quick changes to the world, run `npm run build` in `world/` and reload the page: a debug build of the engine (`cargo run -- open ../examples/harbour-bikes` in `engine/`) reads it from disk.

Some tests need Postgres. `make check` starts a throwaway one if Docker is running and has the image (`docker pull postgres:17`). Or put the address of a server where it may make databases in `GREMLIN_TEST_DB`. The test of the café example also needs its Python packages: `pip install -r examples/harbour-cafe/requirements.txt`. Without these, those tests are skipped here. GitHub always runs them.

The rest of this file is about the Python app.

## Development Setup

The Python app has **zero external runtime dependencies** — only Python 3.11+ is required (plus Node.js for optional JS syntax validation, and Blender 3.6+ if you want to edit native `.blend` 3D assets).

```bash
# Run the server locally
./bin/pipe-gremlin serve --host 127.0.0.1 --port 8765

# Run the full test suite
python3 -m unittest discover -s tests -v

# Check frontend ES module syntax
for f in pipe_gremlin/static/js/*.js; do node --check "$f"; done
```

## Regenerating 3D Assets

All 3D industrial machine models live in `pipe_gremlin/static/assets/models/*.glb`:

- **With Blender installed:** `./blender/build_with_blender.sh` executes `blender/generate_factorio_assets.py` via `bpy` to generate `.blend` and `.glb` assets.
- **Without Blender:** `./blender/build_with_blender.sh` automatically runs `blender/compile_glb_assets.py` to compile spec-compliant binary glTF 2.0 `.glb` files.

## Pull Requests

1. Keep changes focused and add unit/integration tests under `tests/`.
2. Never commit runtime data (`.pipe_gremlin_data/`), API keys, or local paths.
3. Ensure `python3 -m unittest discover -s tests -v` passes cleanly before opening a PR. For the rebuild, that's `make check`.
