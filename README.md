# PIPE GREMLIN — 3D Industrial Data Engineering Platform & Autonomous Agent Foundry

**Pipe Gremlin** is a production-grade, zero-external-dependency Tangle-style data engineering platform for **building real pipelines** on a living **3D Factorio-inspired industrial factory floor** powered by Three.js 0.180 (`UnrealBloomPass`), binary glTF 2.0 (`.glb`) industrial machine assets, Blender `bpy` asset scripts, and a swarm of 5 autonomous AI agents.

## Capabilities

- **3D Factorio-Inspired Builder Floor (Three.js 0.180 + Real `.glb` Assets + Optional 2D Schematic)**:
  - **Real 3D Industrial Assets** in `pipe_gremlin/static/assets/models/*.glb` (`extractor_drill.glb`, `sql_smelter.glb`, `python_refinery.glb`, `quality_scanner.glb`, `export_silo.glb`, `agent_drone.glb`, `conveyor_pylon.glb`) with animated rotating gears/drills/rotors (`part_rotor`) and emissive plasma cores (`part_core`).
  - **Native Blender Asset Pipeline**: run `./blender/build_with_blender.sh` (uses `blender/generate_factorio_assets.py` via `bpy` when Blender is installed to emit `.blend` + `.glb`, or falls back to `blender/compile_glb_assets.py`).
  - **Tactile 3D Construction**: Click **+ New Factory** for a blank builder floor, press **`1`–`5`** for Factorio-style holographic 3D ghost blueprint stamping (`Shift+Click` to multi-stamp), press **`C`** to wire elevated 3D conveyor belts with moving cargo parcels, drag machines across the 3D grid, orbit with right-drag, pan with `WASD`, or **drag & drop real `.csv`/`.json`/`.ndjson`/`.db` files directly onto the 3D floor**!
- **Real Builder Data Connectors & Sinks**:
  - **File Upload & Local Glob Loader**: upload or point at real `.csv`, `.tsv`, `.json`, `.ndjson` files (supports globbing like `*.csv`).
  - **External SQLite Database Connector**: discover tables and query any real local `.db` / `.sqlite` file on disk.
  - **REST / HTTP API Connector**: `GET`/`POST`, custom headers, and dotted JSON root path extraction (e.g. `data.items`).
  - **Live Webhook Receiver**: `POST /api/webhooks/<node_id>?trigger=1` with one-click test event push.
  - **`tick` Discovery Importer (`snapshot.json` → 3D Factory)**: drop any `snapshot.json` produced by [`tick`](https://github.com/henrikbernard/tick) (`tick discover <db-or-lake> -o ./out`) onto the 3D floor — or run `./bin/pipe-gremlin import-tick snapshot.json --new-workspace` — to auto-build Bronze Extractors, Silver SQL Smelters (ERP semantic aliases, PK dedup, legacy dates), Quality Scanners, FK-joined Gold Star Marts, Recursive BOMs, and Governance PII/ITAR masking rules.
  - **Real Export Sinks**: write materialized Gold tables to downloadable `.csv`/`.json`/`.ndjson` artifacts, **external SQLite `.db` databases**, or **HTTP POST webhooks**.
  - Optional synthetic generators remain available as dev/test sources and starter reference templates.
- **SQL Analytical Warehouse**:
  - Per-environment isolated SQLite 3.54.1 analytical warehouses (`dev`, `staging`, `prod`), dbt-style `{{ ref('node_name') }}` macro compilation, `table` (atomic swap), `view`, and `incremental` materializations, plus an interactive **SQL Workbench** with `EXPLAIN QUERY PLAN` & CSV export.
- **Isolated Python Transform Runtime**:
  - Executes real Python transforms in isolated subprocesses with a clean `Table` SDK (`ctx.input()`, `ctx.sql()`, `ctx.emit()`, `ctx.log()`, `ctx.metric()`) and full traceback/log capture.
- **Quality Gates & Quarantine**:
  - Blocking or warning Data Contracts (`not_null`, `unique`, `range`, `accepted_values`, `row_count`, `freshness`, `schema_match`, `custom_sql`) that halt downstream flows on critical breaches and materialize violating rows into `<node>__quarantine` tables.
- **Orchestration & Scheduling**:
  - Parallel topological stage executor, partial subgraph runs (`single`, `upstream`, `downstream`, `all`), multi-date partition backfills, Gantt waterfall timeline, and background 5-field cron / interval scheduler.
- **Column-Level Lineage & Blast Radius**:
  - Parses SQL `SELECT` projections and Python ASTs to construct column-to-column provenance graphs and exact downstream blast-radius reports.
- **Observability & Incident Control Room**:
  - Time-series latency, row volume & throughput charts, row-count drop anomaly detection, schema drift alerting, incident queue, and searchable structured logs pushed live over **Server-Sent Events (SSE)**.
- **Governance, PII Masking & RBAC**:
  - Automated PII scanner (email, phone, SSN, card PAN, IPv4), dynamic server-side role-based masking (`Admin`, `Engineer`, `Analyst [PII Masked]`, `Viewer [Read-Only]`) across previews, wire taps, and SQL console, plus an immutable audit log.
- **Multi-Environment Deployment & Rollback**:
  - Isolated `dev -> staging -> prod` promotion with unified code diffs, pre-deploy static validation gates (DAG acyclicity, SQL grammar, Python AST), semantic releases, one-click rollback, and Blueprint JSON export/import.
- **Autonomous AI Agent Swarm (5 Factory Drones)**:
  - **`PATCH-01`** (Auto-Heal & Schema Drift Surgeon): diagnoses failed runs & schema drift, synthesizes executable SQL/Python patches, and heals downstream DAGs (human approval or Autopilot).
  - **`TURBO-02`** (Query Plan & Throughput Optimizer): inspects `EXPLAIN QUERY PLAN` and builds real warehouse indexes on full-table-scanned join/filter keys.
  - **`AEGIS-03`** (Quality & Governance Sentinel): detects unmasked PII and attaches automated Data Contracts to Gold marts.
  - **`FORGE-04`** (Pipeline Architect): natural-language-to-DAG synthesizer that inspects live schemas, creates wired SQL/Python/Quality/Sink nodes, and executes them (supports optional `OPENAI_API_KEY` or runs 100% deterministically offline).
  - **`GREMLIN-05`** (Controlled Chaos Adversary): injects realistic schema drift or dirty bursts on demand to test resilience & auto-healing.

## Quick Start

```bash
# Start the live industrial data foundry workstation (default http://127.0.0.1:8765)
./bin/pipe-gremlin serve

# Or via python module:
python3 -m pipe_gremlin serve --host 127.0.0.1 --port 8765

# CLI pipeline commands:
./bin/pipe-gremlin run --workspace ws_aether --env dev
./bin/pipe-gremlin deploy --from dev --to staging -m "Release v1.1.0"
./bin/pipe-gremlin export --workspace ws_aether --env prod > factory_prod.json
```

## Running Tests

```bash
python3 -m unittest discover -s tests -v
```
