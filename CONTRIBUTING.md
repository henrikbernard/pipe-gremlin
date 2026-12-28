# Contributing to Pipe Gremlin

Thank you for your interest in contributing to Pipe Gremlin!

The Rust engine in `engine/` and the 3D world in `world/` are built and checked with `make check`. [AGENTS.md](AGENTS.md) says what's in which file, and which rules the code follows. They're for people too.

For quick changes to the world, run `npm run build` in `world/` and reload the page: a debug build of the engine (`cargo run -- open ../examples/harbour-bikes` in `engine/`) reads it from disk.

Some tests need Postgres. `make check` starts a throwaway one if Docker is running and has the image (`docker pull postgres:17`). Or put the address of a server where it may make databases in `GREMLIN_TEST_DB`. The test of the café example also needs its Python packages: `pip install -r examples/harbour-cafe/requirements.txt`. Without these, those tests are skipped here. GitHub always runs them.

Scripts for Blender make everything that you see in the world. [The models in the world](docs/models.md) says how to change them.

## Pull requests

1. Keep changes focused, and add tests for them in `engine/tests/` or `world/tests/`.
2. Never commit databases, passwords, API keys, or paths from your own computer.
3. Make sure that `make check` passes before you open a pull request.
