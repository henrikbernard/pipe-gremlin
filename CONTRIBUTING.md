# Contributing to Pipe Gremlin

Thank you for your interest in contributing to Pipe Gremlin!

## Build it yourself

You need [Rust](https://rustup.rs) 1.90 or newer, Node.js 22 and a C++ compiler. The first build also compiles DuckDB, which takes several minutes.

```bash
make open                                  # builds everything and opens the example
engine/target/release/gremlin open <path>  # opens your own project
```

## Change it

The Rust engine in `engine/` and the 3D world in `world/` are built and checked with `make check`. [AGENTS.md](AGENTS.md) says what's in which file, and which rules the code follows. They're for people too.

For quick changes to the world, run `npm run build` in `world/` and reload the page: a debug build of the engine (`cargo run -- open ../examples/harbour-bikes` in `engine/`) reads it from disk.

Some tests need Postgres. `make check` starts a throwaway one if Docker is running and has the image (`docker pull postgres:17`). Or put the address of a server where it may make databases in `GREMLIN_TEST_DB`. The test of the café example also needs its Python packages: `pip install -r examples/harbour-cafe/requirements.txt`. Without these, those tests are skipped here. GitHub always runs them, on Linux and on a Mac.

Scripts for Blender make everything that you see in the world. [The models in the world](docs/models.md) says how to change them.

## Make a release

1. Put the new version in `engine/Cargo.toml`, and in `CHANGELOG.md` instead of "Not released yet". What's below that also becomes the page of the release, so links in there have to be complete. Take out what the README and the guides say about things that the last version doesn't have. `make check` puts the version in `Cargo.lock`.
2. When that's on `main`, tag it, such as `git tag v0.2.0 && git push origin v0.2.0`.
3. GitHub runs all the tests again, builds the program for every kind of computer, and installs and tries it on several of them. If everything works, there's a draft on [the releases page](https://github.com/henrikbernard/pipe-gremlin/releases). Sometimes GitHub has no Mac free and gives up on a job. Then choose "Re-run failed jobs" on the page of that run.
4. Read the draft and publish it. From then on, the installer gets that version.

`make download` makes the download for your own kind of computer and tries it, without a release. On Linux it needs Docker. A pull request that changes something in `download/` does that for all of them.

## Pull requests

1. Keep changes focused, and add tests for them in `engine/tests/` or `world/tests/`.
2. Never commit databases, passwords, API keys, or paths from your own computer.
3. Make sure that `make check` passes before you open a pull request.
