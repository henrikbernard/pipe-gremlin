# AGENTS.md

Instructions for AI coding agents working in the **Pipe Gremlin** repository.

## Two versions on this branch

- **The rebuild** (`engine/`, `world/`, `examples/`): new work goes here. See "The rebuild" below.
- **The Python app** (everything else): kept working until the rebuild replaces it. The rest of this file is about it.

## The rebuild

- `engine/` — Rust. `floor.rs` is what every kind of project has in common (the `Factory` trait). For dbt: `project.rs` reads a dbt project, `jinja.rs` renders its templates, `warehouse.rs` talks to DuckDB, `engine.rs` plans and runs builds and attacks, `release.rs` rehearses a release and compares it with production, `production.rs` holds the only code that writes to production. For someone's own code: `release/own.rs` rehearses a release and finds out what would change, `release/files.rs` gives the steps a copy of the project to work in, `blueprint.rs` reads what's in a Postgres database and makes it again somewhere else, `production/postgres.rs` holds the only code that writes to production there, `pipeline.rs` reads `gremlin.yml` and decides where every setting leads, `runner.rs` runs the steps and finds out what they did, `files.rs` finds the files behind a step and remembers which ones the steps write themselves, `process.rs` starts and stops a command, `runner/raid.rs` lets the gremlin attack and `runner/advice.rs` finds the check that would have noticed, `attack/postgres.rs` breaks a table in Postgres, `postgres.rs` talks to Postgres, `lineage.rs` reads in SQL which table goes into which. For dbt on Postgres: `dbt.rs` starts someone's own dbt and reads what it writes down, `runner/raid/dbt.rs` has what's different about an attack and `release/dbt.rs` what's different about a release, and the rest is the code for someone's own code. dbt can also be one of the steps in `gremlin.yml`: `Pipeline::only_dbt` says which of the two it is, and `dbt/stray.rs` finds a command that starts dbt without Gremlin. For both: `attack.rs` decides what the gremlin breaks and what came of it, `yaml.rs` reads YAML the way dbt does. `server.rs` serves the world on 127.0.0.1, `main.rs` is the `gremlin` command.
- `world/` — TypeScript and three.js, bundled by Vite into `world/dist`, which the engine embeds. `layout.ts`, `walk.ts`, `flow.ts`, `health.ts`, `trial.ts` and `launch.ts` decide where things go and what they mean, without any drawing, so they can be tested. `scene/` draws the world, `world.ts` is the camera and walking around in it, `ui/` has the panels on top, and `main.ts` ties it all together.
- `art/` — Python scripts for Blender that make every model and texture in `world/src/models`. Both are in git, so building Gremlin doesn't need Blender. See `docs/models.md`.
- `examples/harbour-bikes/` — a dbt project with a deliberate mistake in its data. `examples/harbour-cafe/` — Python and SQL on Postgres, with one as well. Don't fix them.
- `docs/deploying.md` — what a release does, step by step, and what it promises. `docs/custom-code.md` — the same for pipelines of someone's own code. `docs/postgres.md` — the same for dbt on Postgres, and the plan for what's next. `SECURITY.md` — what Gremlin protects and what it can't. Keep them true.
- Run `make check` before committing. Engine tests build small real projects in temp folders. Those in `steps.rs`, `files.rs`, `attacks.rs`, `doubts.rs`, `blueprint.rs`, `ship.rs`, `dbt.rs`, `dbt_ship.rs`, `dbt_step.rs` and `dbt_step_ship.rs` need Postgres: `make check` starts a throwaway one in Docker, or uses the server in `GREMLIN_TEST_DB`. It says so when it skips them. The example also needs `psycopg`. The last four also need dbt: `python3 -m venv engine/target/dbt && engine/target/dbt/bin/pip install dbt-core dbt-postgres`.

Rules:

1. **dbt decides, or your own code does.** The project on disk is the only source of truth. What Gremlin builds from a dbt project on DuckDB must match what `dbt build` gives. On Postgres, dbt builds it. Someone's own code runs unchanged, and Postgres says what it did. Reading that code may only narrow that down, never add to it. Say so when something isn't supported. Never guess.
2. **The user's databases are read-only** and attached only during a lease (`Warehouse::lease`). Builds go to `.gremlin/workshop.duckdb`, rehearsals to `.gremlin/rehearsals/`. Attacks only touch copies in `.gremlin/trial-*.duckdb`, which don't outlive the raid. The one exception is `production::change`, and `production::postgres::change` for Postgres: it carries out a release that someone confirmed by typing the name of the target, an undo, or a refresh of the version that's live. Nothing else may write to production, and `Warehouse::unlock` makes sure that nothing else in Gremlin reads it meanwhile. Never open the file of a production database with `std::fs`: closing it would also drop the lock that DuckDB has on it. A pipeline of someone's own code, or their dbt on Postgres, only gets to see the database that Gremlin made for it: `Pipeline::surroundings` leads its setting there (for dbt that's the profile that `dbt.rs` writes), and every other one that leads to a Postgres, or that `profiles.yml` takes a server or a password from, to nowhere, unless the step `uses` it. When a step starts dbt itself, it only finds a `profiles.yml` that Gremlin looked at (`Step::profiles`). Attacks on it only touch copies of that database (`Own::copy`), which don't outlive the raid either. Gremlin only drops a Postgres database with its own mark in it (`Own::make`). A release reads production in one read-only transaction, builds in databases of its own (`Places`), and tries the swap and its undo there first. Only steps with `only: release` ever get production's own connection (`Runner::for_real`), after the swap.
3. **The world shows real things only.** Belts, lamps and counts come from the last run, never from decoration. While you watch an attack they come from that trial, and while you look at a release from that rehearsal. A banner says so. The rocket on the launch pad is as far as the rehearsal is.
4. **The server trusts nobody.** Every request goes through `admit()` in `server.rs`. The world puts data on the page as text, never as HTML.
5. **Never edit the files in `world/src/models` by hand.** Change the script in `art/`, run `make models MODELS="<name>"`, look at the result in the world, and commit both.
6. Dependencies are allowed here. Add one only when it clearly earns its place.

## Project Overview

The Python app is a zero-external-dependency, 3D Factorio-inspired data engineering platform (SQL, isolated Python transforms, real file/SQLite/HTTP/Webhook ingestion, quality gates & quarantine, column-level lineage, PII governance/RBAC masking, multi-environment deployments, and 5 autonomous AI factory agents).

## Architecture Map

- `bin/pipe-gremlin` & `pipe_gremlin/__main__.py` — CLI (`serve`, `run`, `deploy`, `export`).
- `pipe_gremlin/config.py` — Runtime paths (`data_dir`, `exports_dir`, `files_dir`) and env vars (`PIPE_GREMLIN_*`, optional `OPENAI_API_KEY` / `GEMINI_API_KEY`).
- `pipe_gremlin/db.py` — Thread-safe WAL-mode SQLite metadata store (`MetaStore`).
- `pipe_gremlin/warehouse.py` — Per-environment SQLite analytical warehouses (`dev`/`staging`/`prod`), profiling, `EXPLAIN QUERY PLAN`, and atomic table/view swaps.
- `pipe_gremlin/ingestion.py` — Real connectors (`file`, `sqlite`, `http`, `webhook`, inline `csv`/`json`) plus dev/test `synthetic` generators.
- `pipe_gremlin/tick_importer.py` — Adapter importing [`tick`](https://github.com/henrikbernard/tick) `DiscoveryResult` `snapshot.json` into a full wired 3D medallion factory with contracts & PII governance.
- `pipe_gremlin/python_runner.py` — Isolated subprocess Python transform runner with `Table` and `ctx` SDK.
- `pipe_gremlin/quality.py` — Contract assertions (`not_null`, `unique`, `range`, `accepted_values`, `row_count`, `freshness`, `schema_match`, `custom_sql`) and `<node>__quarantine` tables.
- `pipe_gremlin/engine.py` — Parallel topological DAG executor, `{{ ref('node') }}` expansion, sink exports (`json`, `csv`, `ndjson`, `sqlite`, `webhook`), and SSE `EventBus`.
- `pipe_gremlin/scheduler.py` — Background 5-field cron & interval scheduler.
- `pipe_gremlin/lineage.py` — SQL projection & Python AST column-level lineage and blast-radius analyzer.
- `pipe_gremlin/governance.py` — Automated PII scanner and server-side dynamic RBAC masking.
- `pipe_gremlin/deployment.py` — Multi-env snapshots, unified code diffs, pre-deploy static validation, promotion, and rollback.
- `pipe_gremlin/agents.py` — 5 autonomous agents (`PATCH-01`, `TURBO-02`, `AEGIS-03`, `FORGE-04`, `GREMLIN-05`).
- `pipe_gremlin/server.py` — Multi-threaded stdlib HTTP + SSE API server.
- `pipe_gremlin/static/` — Frontend SPA (`index.html`, `styles.css`, ES modules under `js/`, vendored `vendor/three.min.js`, binary 3D models under `assets/models/*.glb`).
- `blender/` — Native Blender `bpy` generator (`generate_factorio_assets.py`), zero-dependency glTF 2.0 compiler (`compile_glb_assets.py`), and wrapper (`build_with_blender.sh`).

## Core Conventions & Invariants

1. **Zero external runtime dependencies** (Python app only): Backend must use Python 3.11+ stdlib only (`sqlite3`, `http.server`, `ast`, `subprocess`, `threading`, etc.). Frontend uses plain ES modules and the vendored `pipe_gremlin/static/vendor/three.min.js` (no build step or CDN calls).
2. **SQLite view/table safety**: Always use `WarehouseManager._drop_existing_object` before replacing tables/views, and preserve `PRAGMA legacy_alter_table = ON` around atomic table renames so downstream views do not fail validation.
3. **3D GLB mesh naming**: Every machine model in `pipe_gremlin/static/assets/models/*.glb` (except `conveyor_pylon.glb`) must expose named sub-meshes `part_rotor` (animated mechanical parts) and `part_core` (emissive status core) so `factory3d.js` animates them properly.
4. **RBAC & PII masking**: Never bypass `apply_dynamic_masking` in preview, wire-tap, or SQL query endpoints; enforce `has_permission(role, perm)` on mutating routes.
5. **No leaked local data or secrets**: Never commit `.pipe_gremlin_data/`, `*.db`, `.env`, API keys, absolute local home paths, or personal email addresses.

## Verification Commands

Run all checks before committing or opening a PR:

```bash
# 1. Full Python unit, integration, and live HTTP E2E test suite
python3 -m unittest discover -s tests -v

# 2. Frontend ES module syntax check
for f in pipe_gremlin/static/js/*.js; do node --check "$f"; done

# 3. Rebuild & verify 3D GLB assets (uses Blender if installed, else Python GLB compiler)
./blender/build_with_blender.sh
```

## Testing Guidelines

- Tests live in `tests/` using Python's built-in `unittest` (`test_engine.py`, `test_lineage_governance.py`, `test_deploy_agents.py`, `test_e2e_api.py`, `test_builder_and_3d.py`).
- Always isolate test state inside `tempfile.TemporaryDirectory()` passed to `load_settings(...)` and bind test HTTP servers to port `0`.
- When adding a new API endpoint, connector, agent capability, or 3D asset, add corresponding test coverage in `tests/`.
