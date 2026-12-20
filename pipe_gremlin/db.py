"""Thread-safe SQLite metadata store for Pipe Gremlin."""

from __future__ import annotations

import json
import sqlite3
import threading
from contextlib import contextmanager
from pathlib import Path
from typing import Any, Iterator

from .models import new_id, sanitize_table_name, utc_now

SCHEMA_SQL = """
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 10000;

CREATE TABLE IF NOT EXISTS workspaces (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    active_env TEXT NOT NULL DEFAULT 'dev',
    settings_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS nodes (
    id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL,
    env TEXT NOT NULL DEFAULT 'dev',
    name TEXT NOT NULL,
    node_type TEXT NOT NULL,
    subtype TEXT NOT NULL DEFAULT '',
    table_name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    owner TEXT NOT NULL DEFAULT 'data-platform',
    layer TEXT NOT NULL DEFAULT 'silver',
    tags_json TEXT NOT NULL DEFAULT '[]',
    config_json TEXT NOT NULL DEFAULT '{}',
    code TEXT NOT NULL DEFAULT '',
    x REAL NOT NULL DEFAULT 120,
    y REAL NOT NULL DEFAULT 120,
    enabled INTEGER NOT NULL DEFAULT 1,
    status TEXT NOT NULL DEFAULT 'idle',
    last_run_id TEXT,
    last_run_at TEXT,
    last_duration_ms REAL NOT NULL DEFAULT 0,
    last_row_count INTEGER NOT NULL DEFAULT 0,
    schema_json TEXT NOT NULL DEFAULT '[]',
    metrics_json TEXT NOT NULL DEFAULT '{}',
    updated_at TEXT NOT NULL,
    FOREIGN KEY(workspace_id) REFERENCES workspaces(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_nodes_ws_env ON nodes(workspace_id, env);

CREATE TABLE IF NOT EXISTS edges (
    id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL,
    env TEXT NOT NULL DEFAULT 'dev',
    source_id TEXT NOT NULL,
    target_id TEXT NOT NULL,
    label TEXT NOT NULL DEFAULT '',
    config_json TEXT NOT NULL DEFAULT '{}',
    last_rows INTEGER NOT NULL DEFAULT 0,
    last_latency_ms REAL NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'idle',
    FOREIGN KEY(workspace_id) REFERENCES workspaces(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_edges_ws_env ON edges(workspace_id, env);

CREATE TABLE IF NOT EXISTS runs (
    id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL,
    env TEXT NOT NULL DEFAULT 'dev',
    trigger_type TEXT NOT NULL DEFAULT 'manual',
    triggered_by TEXT NOT NULL DEFAULT 'engineer',
    status TEXT NOT NULL DEFAULT 'running',
    started_at TEXT NOT NULL,
    finished_at TEXT,
    duration_ms REAL NOT NULL DEFAULT 0,
    total_rows INTEGER NOT NULL DEFAULT 0,
    nodes_total INTEGER NOT NULL DEFAULT 0,
    nodes_succeeded INTEGER NOT NULL DEFAULT 0,
    nodes_failed INTEGER NOT NULL DEFAULT 0,
    params_json TEXT NOT NULL DEFAULT '{}',
    summary TEXT NOT NULL DEFAULT ''
);

CREATE INDEX IF NOT EXISTS idx_runs_ws_env ON runs(workspace_id, env, started_at DESC);

CREATE TABLE IF NOT EXISTS node_runs (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    node_id TEXT NOT NULL,
    node_name TEXT NOT NULL,
    node_type TEXT NOT NULL,
    status TEXT NOT NULL,
    attempt INTEGER NOT NULL DEFAULT 1,
    started_at TEXT NOT NULL,
    finished_at TEXT,
    duration_ms REAL NOT NULL DEFAULT 0,
    rows_in INTEGER NOT NULL DEFAULT 0,
    rows_out INTEGER NOT NULL DEFAULT 0,
    bytes_written INTEGER NOT NULL DEFAULT 0,
    error TEXT NOT NULL DEFAULT '',
    logs TEXT NOT NULL DEFAULT '',
    metrics_json TEXT NOT NULL DEFAULT '{}',
    quality_json TEXT NOT NULL DEFAULT '{}',
    schema_diff_json TEXT NOT NULL DEFAULT '{}',
    FOREIGN KEY(run_id) REFERENCES runs(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_node_runs_run ON node_runs(run_id);
CREATE INDEX IF NOT EXISTS idx_node_runs_node ON node_runs(node_id, started_at DESC);

CREATE TABLE IF NOT EXISTS schedules (
    id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL,
    env TEXT NOT NULL DEFAULT 'dev',
    name TEXT NOT NULL,
    cron_expr TEXT NOT NULL DEFAULT '',
    interval_seconds INTEGER NOT NULL DEFAULT 0,
    target_node_ids_json TEXT NOT NULL DEFAULT '[]',
    enabled INTEGER NOT NULL DEFAULT 0,
    last_run_at TEXT,
    next_run_at TEXT,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS alerts (
    id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL,
    env TEXT NOT NULL DEFAULT 'dev',
    severity TEXT NOT NULL DEFAULT 'warning',
    category TEXT NOT NULL DEFAULT 'failure',
    node_id TEXT,
    node_name TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL,
    message TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'open',
    assigned_agent TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    resolved_at TEXT,
    meta_json TEXT NOT NULL DEFAULT '{}'
);

CREATE INDEX IF NOT EXISTS idx_alerts_ws_env ON alerts(workspace_id, env, created_at DESC);

CREATE TABLE IF NOT EXISTS metrics_ts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    workspace_id TEXT NOT NULL,
    env TEXT NOT NULL DEFAULT 'dev',
    node_id TEXT,
    run_id TEXT,
    metric_name TEXT NOT NULL,
    metric_value REAL NOT NULL,
    ts TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_metrics_ws_env ON metrics_ts(workspace_id, env, metric_name, ts DESC);

CREATE TABLE IF NOT EXISTS governance_columns (
    id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL,
    env TEXT NOT NULL DEFAULT 'dev',
    node_id TEXT NOT NULL,
    table_name TEXT NOT NULL,
    column_name TEXT NOT NULL,
    data_type TEXT NOT NULL DEFAULT 'TEXT',
    classification TEXT NOT NULL DEFAULT 'INTERNAL',
    pii_type TEXT NOT NULL DEFAULT '',
    mask_strategy TEXT NOT NULL DEFAULT 'none',
    description TEXT NOT NULL DEFAULT '',
    updated_at TEXT NOT NULL,
    UNIQUE(workspace_id, env, node_id, column_name)
);

CREATE TABLE IF NOT EXISTS audit_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    workspace_id TEXT NOT NULL,
    env TEXT NOT NULL DEFAULT 'dev',
    actor TEXT NOT NULL,
    role TEXT NOT NULL,
    action TEXT NOT NULL,
    entity_type TEXT NOT NULL,
    entity_id TEXT NOT NULL,
    summary TEXT NOT NULL,
    diff_json TEXT NOT NULL DEFAULT '{}',
    ts TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_audit_ws ON audit_log(workspace_id, ts DESC);

CREATE TABLE IF NOT EXISTS releases (
    id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL,
    version TEXT NOT NULL,
    source_env TEXT NOT NULL,
    target_env TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'deployed',
    commit_message TEXT NOT NULL DEFAULT '',
    author TEXT NOT NULL DEFAULT 'engineer',
    snapshot_json TEXT NOT NULL,
    diff_json TEXT NOT NULL DEFAULT '{}',
    validation_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    deployed_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_releases_ws ON releases(workspace_id, created_at DESC);

CREATE TABLE IF NOT EXISTS agent_actions (
    id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL,
    env TEXT NOT NULL DEFAULT 'dev',
    agent_id TEXT NOT NULL,
    agent_name TEXT NOT NULL,
    action_type TEXT NOT NULL,
    target_node_id TEXT,
    title TEXT NOT NULL,
    reasoning TEXT NOT NULL,
    proposed_patch_json TEXT NOT NULL DEFAULT '{}',
    status TEXT NOT NULL DEFAULT 'proposed',
    autopilot INTEGER NOT NULL DEFAULT 0,
    result_summary TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    resolved_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_agent_actions_ws ON agent_actions(workspace_id, env, created_at DESC);

CREATE TABLE IF NOT EXISTS agent_state (
    agent_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    name TEXT NOT NULL,
    role TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'patrolling',
    autopilot INTEGER NOT NULL DEFAULT 0,
    x REAL NOT NULL DEFAULT 200,
    y REAL NOT NULL DEFAULT 200,
    target_node_id TEXT,
    last_thought TEXT NOT NULL DEFAULT '',
    stats_json TEXT NOT NULL DEFAULT '{}',
    updated_at TEXT NOT NULL,
    PRIMARY KEY(agent_id, workspace_id)
);

CREATE TABLE IF NOT EXISTS webhook_inbox (
    id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL,
    env TEXT NOT NULL DEFAULT 'dev',
    node_id TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    received_at TEXT NOT NULL,
    consumed INTEGER NOT NULL DEFAULT 0
);
"""


def _jload(val: str | None, default: Any) -> Any:
    if not val:
        return default
    try:
        return json.loads(val)
    except Exception:
        return default


def _jdump(val: Any) -> str:
    return json.dumps(val, default=str)


class MetaStore:
    """Thread-safe SQLite metadata repository."""

    def __init__(self, db_path: Path) -> None:
        self.db_path = db_path
        self._lock = threading.RLock()
        self._active_tx: sqlite3.Connection | None = None
        self._init_schema()

    def _connect(self) -> sqlite3.Connection:
        conn = sqlite3.connect(str(self.db_path), timeout=30.0, check_same_thread=False)
        conn.row_factory = sqlite3.Row
        conn.execute("PRAGMA foreign_keys = ON")
        conn.execute("PRAGMA busy_timeout = 10000")
        return conn

    @contextmanager
    def tx(self) -> Iterator[sqlite3.Connection]:
        with self._lock:
            # The RLock excludes other threads. Nested store calls join the outer transaction.
            if self._active_tx is not None:
                yield self._active_tx
                return
            conn = self._connect()
            self._active_tx = conn
            try:
                yield conn
                conn.commit()
            except Exception:
                conn.rollback()
                raise
            finally:
                self._active_tx = None
                conn.close()

    def _init_schema(self) -> None:
        with self.tx() as conn:
            conn.executescript(SCHEMA_SQL)
            gcols = {r["name"] for r in conn.execute("PRAGMA table_info(governance_columns)").fetchall()}
            if "manual_override" not in gcols:
                conn.execute("ALTER TABLE governance_columns ADD COLUMN manual_override INTEGER NOT NULL DEFAULT 0")

    # ---- Workspaces ----

    def list_workspaces(self) -> list[dict[str, Any]]:
        with self.tx() as conn:
            rows = conn.execute("SELECT * FROM workspaces ORDER BY created_at ASC").fetchall()
            return [self._row_workspace(r) for r in rows]

    def get_workspace(self, workspace_id: str) -> dict[str, Any] | None:
        with self.tx() as conn:
            row = conn.execute("SELECT * FROM workspaces WHERE id = ?", (workspace_id,)).fetchone()
            return self._row_workspace(row) if row else None

    def create_workspace(
        self, name: str, description: str = "", workspace_id: str | None = None
    ) -> dict[str, Any]:
        wid = workspace_id or new_id("ws")
        now = utc_now()
        with self.tx() as conn:
            conn.execute(
                """INSERT INTO workspaces(id, name, description, active_env, settings_json, created_at, updated_at)
                   VALUES (?, ?, ?, 'dev', '{}', ?, ?)""",
                (wid, name, description, now, now),
            )
        return self.get_workspace(wid)  # type: ignore[return-value]

    def update_workspace(self, workspace_id: str, patch: dict[str, Any]) -> dict[str, Any] | None:
        now = utc_now()
        with self.tx() as conn:
            row = conn.execute("SELECT * FROM workspaces WHERE id = ?", (workspace_id,)).fetchone()
            if not row:
                return None
            ws = self._row_workspace(row)
            name = patch.get("name", ws["name"])
            description = patch.get("description", ws["description"])
            active_env = patch.get("active_env", ws["active_env"])
            settings = patch.get("settings", ws["settings"])
            conn.execute(
                """UPDATE workspaces SET name=?, description=?, active_env=?, settings_json=?, updated_at=?
                   WHERE id=?""",
                (name, description, active_env, _jdump(settings), now, workspace_id),
            )
            row2 = conn.execute("SELECT * FROM workspaces WHERE id = ?", (workspace_id,)).fetchone()
            return self._row_workspace(row2) if row2 else None

    def _row_workspace(self, r: sqlite3.Row) -> dict[str, Any]:
        return {
            "id": r["id"],
            "name": r["name"],
            "description": r["description"],
            "active_env": r["active_env"],
            "settings": _jload(r["settings_json"], {}),
            "created_at": r["created_at"],
            "updated_at": r["updated_at"],
        }

    # ---- Nodes ----

    def list_nodes(self, workspace_id: str, env: str) -> list[dict[str, Any]]:
        with self.tx() as conn:
            rows = conn.execute(
                "SELECT * FROM nodes WHERE workspace_id=? AND env=? ORDER BY x ASC, y ASC",
                (workspace_id, env),
            ).fetchall()
            return [self._row_node(r) for r in rows]

    def get_node(self, node_id: str) -> dict[str, Any] | None:
        with self.tx() as conn:
            row = conn.execute("SELECT * FROM nodes WHERE id=?", (node_id,)).fetchone()
            return self._row_node(row) if row else None

    @staticmethod
    def _validate_node_config(subtype: Any, config: Any) -> dict[str, Any]:
        if config is None:
            return {}
        if not isinstance(config, dict):
            raise ValueError("Node config must be a JSON object.")
        if subtype == "clickhouse" and any(str(k).lower() == "password" for k in config):
            raise ValueError("Use ClickHouse table discovery to supply a password.")
        return config

    def create_node(self, workspace_id: str, env: str, data: dict[str, Any]) -> dict[str, Any]:
        cfg = self._validate_node_config(data.get("subtype"), data.get("config"))
        nid = data.get("id") or new_id("nd")
        name = data.get("name") or f"node_{nid[-4:]}"
        table_name = sanitize_table_name(data.get("table_name") or name)
        now = utc_now()
        with self.tx() as conn:
            conn.execute(
                """INSERT INTO nodes(
                    id, workspace_id, env, name, node_type, subtype, table_name, description,
                    owner, layer, tags_json, config_json, code, x, y, enabled, status,
                    last_run_id, last_run_at, last_duration_ms, last_row_count, schema_json,
                    metrics_json, updated_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)""",
                (
                    nid,
                    workspace_id,
                    env,
                    name,
                    data.get("node_type", "sql"),
                    data.get("subtype", ""),
                    table_name,
                    data.get("description", ""),
                    data.get("owner", "data-platform"),
                    data.get("layer", "silver"),
                    _jdump(data.get("tags", [])),
                    _jdump(cfg),
                    data.get("code", ""),
                    float(data.get("x", 160)),
                    float(data.get("y", 160)),
                    1 if data.get("enabled", True) else 0,
                    data.get("status", "idle"),
                    data.get("last_run_id"),
                    data.get("last_run_at"),
                    float(data.get("last_duration_ms", 0)),
                    int(data.get("last_row_count", 0)),
                    _jdump(data.get("schema", [])),
                    _jdump(data.get("metrics", {})),
                    now,
                ),
            )
        return self.get_node(nid)  # type: ignore[return-value]

    def update_node(self, node_id: str, patch: dict[str, Any]) -> dict[str, Any] | None:
        now = utc_now()
        with self.tx() as conn:
            row = conn.execute("SELECT * FROM nodes WHERE id=?", (node_id,)).fetchone()
            if not row:
                return None
            node = self._row_node(row)
            merged = {**node, **patch}
            merged["config"] = self._validate_node_config(merged.get("subtype"), merged.get("config"))
            if "table_name" in patch and patch["table_name"]:
                merged["table_name"] = sanitize_table_name(patch["table_name"])
            elif "name" in patch and "table_name" not in patch and node["table_name"] == sanitize_table_name(node["name"]):
                merged["table_name"] = sanitize_table_name(patch["name"])
            conn.execute(
                """UPDATE nodes SET
                    name=?, node_type=?, subtype=?, table_name=?, description=?, owner=?, layer=?,
                    tags_json=?, config_json=?, code=?, x=?, y=?, enabled=?, status=?,
                    last_run_id=?, last_run_at=?, last_duration_ms=?, last_row_count=?,
                    schema_json=?, metrics_json=?, updated_at=?
                   WHERE id=?""",
                (
                    merged["name"],
                    merged["node_type"],
                    merged["subtype"],
                    merged["table_name"],
                    merged["description"],
                    merged["owner"],
                    merged["layer"],
                    _jdump(merged["tags"]),
                    _jdump(merged["config"]),
                    merged["code"],
                    float(merged["x"]),
                    float(merged["y"]),
                    1 if merged["enabled"] else 0,
                    merged["status"],
                    merged.get("last_run_id"),
                    merged.get("last_run_at"),
                    float(merged.get("last_duration_ms", 0)),
                    int(merged.get("last_row_count", 0)),
                    _jdump(merged.get("schema", [])),
                    _jdump(merged.get("metrics", {})),
                    now,
                    node_id,
                ),
            )
            row2 = conn.execute("SELECT * FROM nodes WHERE id=?", (node_id,)).fetchone()
            return self._row_node(row2) if row2 else None

    def delete_node(self, node_id: str) -> bool:
        with self.tx() as conn:
            conn.execute("DELETE FROM edges WHERE source_id=? OR target_id=?", (node_id, node_id))
            conn.execute("DELETE FROM governance_columns WHERE node_id=?", (node_id,))
            cur = conn.execute("DELETE FROM nodes WHERE id=?", (node_id,))
            return cur.rowcount > 0

    def _row_node(self, r: sqlite3.Row) -> dict[str, Any]:
        return {
            "id": r["id"],
            "workspace_id": r["workspace_id"],
            "env": r["env"],
            "name": r["name"],
            "node_type": r["node_type"],
            "subtype": r["subtype"],
            "table_name": r["table_name"],
            "description": r["description"],
            "owner": r["owner"],
            "layer": r["layer"],
            "tags": _jload(r["tags_json"], []),
            "config": _jload(r["config_json"], {}),
            "code": r["code"],
            "x": r["x"],
            "y": r["y"],
            "enabled": bool(r["enabled"]),
            "status": r["status"],
            "last_run_id": r["last_run_id"],
            "last_run_at": r["last_run_at"],
            "last_duration_ms": r["last_duration_ms"],
            "last_row_count": r["last_row_count"],
            "schema": _jload(r["schema_json"], []),
            "metrics": _jload(r["metrics_json"], {}),
            "updated_at": r["updated_at"],
        }

    # ---- Edges ----

    def list_edges(self, workspace_id: str, env: str) -> list[dict[str, Any]]:
        with self.tx() as conn:
            rows = conn.execute(
                "SELECT * FROM edges WHERE workspace_id=? AND env=?",
                (workspace_id, env),
            ).fetchall()
            return [self._row_edge(r) for r in rows]

    def get_edge(self, edge_id: str) -> dict[str, Any] | None:
        with self.tx() as conn:
            row = conn.execute("SELECT * FROM edges WHERE id=?", (edge_id,)).fetchone()
            return self._row_edge(row) if row else None

    def create_edge(self, workspace_id: str, env: str, data: dict[str, Any]) -> dict[str, Any]:
        eid = data.get("id") or new_id("ed")
        with self.tx() as conn:
            # Prevent exact duplicate edges
            existing = conn.execute(
                "SELECT * FROM edges WHERE workspace_id=? AND env=? AND source_id=? AND target_id=?",
                (workspace_id, env, data["source_id"], data["target_id"]),
            ).fetchone()
            if existing:
                return self._row_edge(existing)
            conn.execute(
                """INSERT INTO edges(id, workspace_id, env, source_id, target_id, label, config_json, last_rows, last_latency_ms, status)
                   VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)""",
                (
                    eid,
                    workspace_id,
                    env,
                    data["source_id"],
                    data["target_id"],
                    data.get("label", ""),
                    _jdump(data.get("config", {})),
                    int(data.get("last_rows", 0)),
                    float(data.get("last_latency_ms", 0)),
                    data.get("status", "idle"),
                ),
            )
        return self.get_edge(eid)  # type: ignore[return-value]

    def update_edge_telemetry(
        self, edge_id: str, rows: int, latency_ms: float, status: str
    ) -> None:
        with self.tx() as conn:
            conn.execute(
                "UPDATE edges SET last_rows=?, last_latency_ms=?, status=? WHERE id=?",
                (rows, latency_ms, status, edge_id),
            )

    def delete_edge(self, edge_id: str) -> bool:
        with self.tx() as conn:
            cur = conn.execute("DELETE FROM edges WHERE id=?", (edge_id,))
            return cur.rowcount > 0

    def _row_edge(self, r: sqlite3.Row) -> dict[str, Any]:
        return {
            "id": r["id"],
            "workspace_id": r["workspace_id"],
            "env": r["env"],
            "source_id": r["source_id"],
            "target_id": r["target_id"],
            "label": r["label"],
            "config": _jload(r["config_json"], {}),
            "last_rows": r["last_rows"],
            "last_latency_ms": r["last_latency_ms"],
            "status": r["status"],
        }

    # ---- Runs & Node Runs ----

    def create_run(
        self,
        workspace_id: str,
        env: str,
        trigger_type: str,
        triggered_by: str,
        nodes_total: int,
        params: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        rid = new_id("run")
        now = utc_now()
        with self.tx() as conn:
            conn.execute(
                """INSERT INTO runs(
                    id, workspace_id, env, trigger_type, triggered_by, status, started_at,
                    nodes_total, params_json
                ) VALUES (?, ?, ?, ?, ?, 'running', ?, ?, ?)""",
                (rid, workspace_id, env, trigger_type, triggered_by, now, nodes_total, _jdump(params or {})),
            )
        return self.get_run(rid)  # type: ignore[return-value]

    def finish_run(
        self,
        run_id: str,
        status: str,
        duration_ms: float,
        total_rows: int,
        nodes_succeeded: int,
        nodes_failed: int,
        summary: str = "",
    ) -> dict[str, Any] | None:
        now = utc_now()
        with self.tx() as conn:
            conn.execute(
                """UPDATE runs SET status=?, finished_at=?, duration_ms=?, total_rows=?,
                   nodes_succeeded=?, nodes_failed=?, summary=? WHERE id=?""",
                (status, now, duration_ms, total_rows, nodes_succeeded, nodes_failed, summary, run_id),
            )
        return self.get_run(run_id)

    def get_run(self, run_id: str) -> dict[str, Any] | None:
        with self.tx() as conn:
            r = conn.execute("SELECT * FROM runs WHERE id=?", (run_id,)).fetchone()
            if not r:
                return None
            nrs = conn.execute(
                "SELECT * FROM node_runs WHERE run_id=? ORDER BY started_at ASC", (run_id,)
            ).fetchall()
            out = self._row_run(r)
            out["node_runs"] = [self._row_node_run(nr) for nr in nrs]
            return out

    def list_runs(self, workspace_id: str, env: str, limit: int = 40) -> list[dict[str, Any]]:
        with self.tx() as conn:
            rows = conn.execute(
                "SELECT * FROM runs WHERE workspace_id=? AND env=? ORDER BY started_at DESC LIMIT ?",
                (workspace_id, env, limit),
            ).fetchall()
            results = []
            for r in rows:
                item = self._row_run(r)
                nrs = conn.execute(
                    "SELECT * FROM node_runs WHERE run_id=? ORDER BY started_at ASC", (r["id"],)
                ).fetchall()
                item["node_runs"] = [self._row_node_run(nr) for nr in nrs]
                results.append(item)
            return results

    def upsert_node_run(self, data: dict[str, Any]) -> dict[str, Any]:
        nrid = data.get("id") or new_id("nr")
        with self.tx() as conn:
            conn.execute(
                """INSERT INTO node_runs(
                    id, run_id, node_id, node_name, node_type, status, attempt,
                    started_at, finished_at, duration_ms, rows_in, rows_out, bytes_written,
                    error, logs, metrics_json, quality_json, schema_diff_json
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(id) DO UPDATE SET
                    status=excluded.status,
                    attempt=excluded.attempt,
                    finished_at=excluded.finished_at,
                    duration_ms=excluded.duration_ms,
                    rows_in=excluded.rows_in,
                    rows_out=excluded.rows_out,
                    bytes_written=excluded.bytes_written,
                    error=excluded.error,
                    logs=excluded.logs,
                    metrics_json=excluded.metrics_json,
                    quality_json=excluded.quality_json,
                    schema_diff_json=excluded.schema_diff_json""",
                (
                    nrid,
                    data["run_id"],
                    data["node_id"],
                    data["node_name"],
                    data["node_type"],
                    data["status"],
                    int(data.get("attempt", 1)),
                    data.get("started_at", utc_now()),
                    data.get("finished_at"),
                    float(data.get("duration_ms", 0)),
                    int(data.get("rows_in", 0)),
                    int(data.get("rows_out", 0)),
                    int(data.get("bytes_written", 0)),
                    data.get("error", ""),
                    data.get("logs", ""),
                    _jdump(data.get("metrics", {})),
                    _jdump(data.get("quality", {})),
                    _jdump(data.get("schema_diff", {})),
                ),
            )
            row = conn.execute("SELECT * FROM node_runs WHERE id=?", (nrid,)).fetchone()
            return self._row_node_run(row)

    def list_node_runs_for_node(self, node_id: str, limit: int = 20) -> list[dict[str, Any]]:
        with self.tx() as conn:
            rows = conn.execute(
                "SELECT * FROM node_runs WHERE node_id=? ORDER BY started_at DESC LIMIT ?",
                (node_id, limit),
            ).fetchall()
            return [self._row_node_run(r) for r in rows]

    def _row_run(self, r: sqlite3.Row) -> dict[str, Any]:
        return {
            "id": r["id"],
            "workspace_id": r["workspace_id"],
            "env": r["env"],
            "trigger_type": r["trigger_type"],
            "triggered_by": r["triggered_by"],
            "status": r["status"],
            "started_at": r["started_at"],
            "finished_at": r["finished_at"],
            "duration_ms": r["duration_ms"],
            "total_rows": r["total_rows"],
            "nodes_total": r["nodes_total"],
            "nodes_succeeded": r["nodes_succeeded"],
            "nodes_failed": r["nodes_failed"],
            "params": _jload(r["params_json"], {}),
            "summary": r["summary"],
        }

    def _row_node_run(self, r: sqlite3.Row) -> dict[str, Any]:
        return {
            "id": r["id"],
            "run_id": r["run_id"],
            "node_id": r["node_id"],
            "node_name": r["node_name"],
            "node_type": r["node_type"],
            "status": r["status"],
            "attempt": r["attempt"],
            "started_at": r["started_at"],
            "finished_at": r["finished_at"],
            "duration_ms": r["duration_ms"],
            "rows_in": r["rows_in"],
            "rows_out": r["rows_out"],
            "bytes_written": r["bytes_written"],
            "error": r["error"],
            "logs": r["logs"],
            "metrics": _jload(r["metrics_json"], {}),
            "quality": _jload(r["quality_json"], {}),
            "schema_diff": _jload(r["schema_diff_json"], {}),
        }

    # ---- Schedules ----

    def list_schedules(self, workspace_id: str, env: str | None = None) -> list[dict[str, Any]]:
        with self.tx() as conn:
            if env:
                rows = conn.execute(
                    "SELECT * FROM schedules WHERE workspace_id=? AND env=? ORDER BY created_at DESC",
                    (workspace_id, env),
                ).fetchall()
            else:
                rows = conn.execute(
                    "SELECT * FROM schedules WHERE workspace_id=? ORDER BY created_at DESC",
                    (workspace_id,),
                ).fetchall()
            return [self._row_schedule(r) for r in rows]

    def list_all_enabled_schedules(self) -> list[dict[str, Any]]:
        with self.tx() as conn:
            rows = conn.execute("SELECT * FROM schedules WHERE enabled=1").fetchall()
            return [self._row_schedule(r) for r in rows]

    def create_schedule(self, workspace_id: str, env: str, data: dict[str, Any]) -> dict[str, Any]:
        sid = data.get("id") or new_id("sch")
        now = utc_now()
        with self.tx() as conn:
            conn.execute(
                """INSERT INTO schedules(
                    id, workspace_id, env, name, cron_expr, interval_seconds,
                    target_node_ids_json, enabled, last_run_at, next_run_at, created_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)""",
                (
                    sid,
                    workspace_id,
                    env,
                    data.get("name", "Factory Cadence"),
                    data.get("cron_expr", ""),
                    int(data.get("interval_seconds", 60)),
                    _jdump(data.get("target_node_ids", [])),
                    1 if data.get("enabled", True) else 0,
                    data.get("last_run_at"),
                    data.get("next_run_at"),
                    now,
                ),
            )
            row = conn.execute("SELECT * FROM schedules WHERE id=?", (sid,)).fetchone()
            return self._row_schedule(row)

    def update_schedule(self, schedule_id: str, patch: dict[str, Any]) -> dict[str, Any] | None:
        with self.tx() as conn:
            row = conn.execute("SELECT * FROM schedules WHERE id=?", (schedule_id,)).fetchone()
            if not row:
                return None
            cur = self._row_schedule(row)
            merged = {**cur, **patch}
            conn.execute(
                """UPDATE schedules SET name=?, cron_expr=?, interval_seconds=?,
                   target_node_ids_json=?, enabled=?, last_run_at=?, next_run_at=? WHERE id=?""",
                (
                    merged["name"],
                    merged["cron_expr"],
                    int(merged["interval_seconds"]),
                    _jdump(merged["target_node_ids"]),
                    1 if merged["enabled"] else 0,
                    merged.get("last_run_at"),
                    merged.get("next_run_at"),
                    schedule_id,
                ),
            )
            row2 = conn.execute("SELECT * FROM schedules WHERE id=?", (schedule_id,)).fetchone()
            return self._row_schedule(row2)

    def delete_schedule(self, schedule_id: str) -> bool:
        with self.tx() as conn:
            cur = conn.execute("DELETE FROM schedules WHERE id=?", (schedule_id,))
            return cur.rowcount > 0

    def _row_schedule(self, r: sqlite3.Row) -> dict[str, Any]:
        return {
            "id": r["id"],
            "workspace_id": r["workspace_id"],
            "env": r["env"],
            "name": r["name"],
            "cron_expr": r["cron_expr"],
            "interval_seconds": r["interval_seconds"],
            "target_node_ids": _jload(r["target_node_ids_json"], []),
            "enabled": bool(r["enabled"]),
            "last_run_at": r["last_run_at"],
            "next_run_at": r["next_run_at"],
            "created_at": r["created_at"],
        }

    # ---- Alerts ----

    def create_alert(
        self,
        workspace_id: str,
        env: str,
        severity: str,
        category: str,
        title: str,
        message: str,
        node_id: str | None = None,
        node_name: str = "",
        assigned_agent: str = "",
        meta: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        aid = new_id("alrt")
        now = utc_now()
        with self.tx() as conn:
            conn.execute(
                """INSERT INTO alerts(
                    id, workspace_id, env, severity, category, node_id, node_name,
                    title, message, status, assigned_agent, created_at, meta_json
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'open', ?, ?, ?)""",
                (
                    aid,
                    workspace_id,
                    env,
                    severity,
                    category,
                    node_id,
                    node_name,
                    title,
                    message,
                    assigned_agent,
                    now,
                    _jdump(meta or {}),
                ),
            )
            row = conn.execute("SELECT * FROM alerts WHERE id=?", (aid,)).fetchone()
            return self._row_alert(row)

    def list_alerts(self, workspace_id: str, env: str, limit: int = 80) -> list[dict[str, Any]]:
        with self.tx() as conn:
            rows = conn.execute(
                "SELECT * FROM alerts WHERE workspace_id=? AND env=? ORDER BY created_at DESC LIMIT ?",
                (workspace_id, env, limit),
            ).fetchall()
            return [self._row_alert(r) for r in rows]

    def update_alert(self, alert_id: str, patch: dict[str, Any]) -> dict[str, Any] | None:
        with self.tx() as conn:
            row = conn.execute("SELECT * FROM alerts WHERE id=?", (alert_id,)).fetchone()
            if not row:
                return None
            cur = self._row_alert(row)
            status = patch.get("status", cur["status"])
            assigned_agent = patch.get("assigned_agent", cur["assigned_agent"])
            resolved_at = utc_now() if status == "resolved" else cur.get("resolved_at")
            conn.execute(
                "UPDATE alerts SET status=?, assigned_agent=?, resolved_at=? WHERE id=?",
                (status, assigned_agent, resolved_at, alert_id),
            )
            row2 = conn.execute("SELECT * FROM alerts WHERE id=?", (alert_id,)).fetchone()
            return self._row_alert(row2)

    def _row_alert(self, r: sqlite3.Row) -> dict[str, Any]:
        return {
            "id": r["id"],
            "workspace_id": r["workspace_id"],
            "env": r["env"],
            "severity": r["severity"],
            "category": r["category"],
            "node_id": r["node_id"],
            "node_name": r["node_name"],
            "title": r["title"],
            "message": r["message"],
            "status": r["status"],
            "assigned_agent": r["assigned_agent"],
            "created_at": r["created_at"],
            "resolved_at": r["resolved_at"],
            "meta": _jload(r["meta_json"], {}),
        }

    # ---- Metrics Time Series ----

    def record_metric(
        self,
        workspace_id: str,
        env: str,
        metric_name: str,
        metric_value: float,
        node_id: str | None = None,
        run_id: str | None = None,
    ) -> None:
        with self.tx() as conn:
            conn.execute(
                """INSERT INTO metrics_ts(workspace_id, env, node_id, run_id, metric_name, metric_value, ts)
                   VALUES (?, ?, ?, ?, ?, ?, ?)""",
                (workspace_id, env, node_id, run_id, metric_name, float(metric_value), utc_now()),
            )

    def query_metrics(
        self,
        workspace_id: str,
        env: str,
        metric_name: str | None = None,
        node_id: str | None = None,
        limit: int = 200,
    ) -> list[dict[str, Any]]:
        clauses = ["workspace_id=?", "env=?"]
        args: list[Any] = [workspace_id, env]
        if metric_name:
            clauses.append("metric_name=?")
            args.append(metric_name)
        if node_id:
            clauses.append("node_id=?")
            args.append(node_id)
        args.append(limit)
        with self.tx() as conn:
            rows = conn.execute(
                f"SELECT * FROM metrics_ts WHERE {' AND '.join(clauses)} ORDER BY ts DESC LIMIT ?",
                args,
            ).fetchall()
            return [
                {
                    "id": r["id"],
                    "node_id": r["node_id"],
                    "run_id": r["run_id"],
                    "metric_name": r["metric_name"],
                    "metric_value": r["metric_value"],
                    "ts": r["ts"],
                }
                for r in reversed(rows)
            ]

    # ---- Governance Columns & Audit ----

    def upsert_governance_column(
        self,
        workspace_id: str,
        env: str,
        node_id: str,
        table_name: str,
        column_name: str,
        data_type: str,
        classification: str,
        pii_type: str = "",
        mask_strategy: str = "none",
        description: str = "",
        manual_override: bool = False,
    ) -> dict[str, Any]:
        cid = new_id("gcol")
        now = utc_now()
        override_int = 1 if manual_override else 0
        with self.tx() as conn:
            conn.execute(
                """INSERT INTO governance_columns(
                    id, workspace_id, env, node_id, table_name, column_name, data_type,
                    classification, pii_type, mask_strategy, description, manual_override, updated_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(workspace_id, env, node_id, column_name) DO UPDATE SET
                    table_name=excluded.table_name,
                    data_type=excluded.data_type,
                    classification=excluded.classification,
                    pii_type=excluded.pii_type,
                    mask_strategy=excluded.mask_strategy,
                    description=CASE WHEN excluded.description != '' THEN excluded.description ELSE governance_columns.description END,
                    manual_override=CASE WHEN excluded.manual_override = 1 THEN 1 ELSE governance_columns.manual_override END,
                    updated_at=excluded.updated_at""",
                (
                    cid, workspace_id, env, node_id, table_name, column_name, data_type,
                    classification, pii_type, mask_strategy, description, override_int, now,
                ),
            )
            row = conn.execute(
                "SELECT * FROM governance_columns WHERE workspace_id=? AND env=? AND node_id=? AND column_name=?",
                (workspace_id, env, node_id, column_name),
            ).fetchone()
            return dict(row)

    def list_governance_columns(
        self, workspace_id: str, env: str, node_id: str | None = None
    ) -> list[dict[str, Any]]:
        with self.tx() as conn:
            if node_id:
                rows = conn.execute(
                    "SELECT * FROM governance_columns WHERE workspace_id=? AND env=? AND node_id=? ORDER BY column_name",
                    (workspace_id, env, node_id),
                ).fetchall()
            else:
                rows = conn.execute(
                    "SELECT * FROM governance_columns WHERE workspace_id=? AND env=? ORDER BY table_name, column_name",
                    (workspace_id, env),
                ).fetchall()
            return [dict(r) for r in rows]

    def add_audit(
        self,
        workspace_id: str,
        env: str,
        actor: str,
        role: str,
        action: str,
        entity_type: str,
        entity_id: str,
        summary: str,
        diff: dict[str, Any] | None = None,
    ) -> None:
        with self.tx() as conn:
            conn.execute(
                """INSERT INTO audit_log(workspace_id, env, actor, role, action, entity_type, entity_id, summary, diff_json, ts)
                   VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)""",
                (workspace_id, env, actor, role, action, entity_type, entity_id, summary, _jdump(diff or {}), utc_now()),
            )

    def list_audit(self, workspace_id: str, limit: int = 120) -> list[dict[str, Any]]:
        with self.tx() as conn:
            rows = conn.execute(
                "SELECT * FROM audit_log WHERE workspace_id=? ORDER BY id DESC LIMIT ?",
                (workspace_id, limit),
            ).fetchall()
            return [
                {
                    "id": r["id"],
                    "env": r["env"],
                    "actor": r["actor"],
                    "role": r["role"],
                    "action": r["action"],
                    "entity_type": r["entity_type"],
                    "entity_id": r["entity_id"],
                    "summary": r["summary"],
                    "diff": _jload(r["diff_json"], {}),
                    "ts": r["ts"],
                }
                for r in rows
            ]

    # ---- Releases / Deployments ----

    def create_release(
        self,
        workspace_id: str,
        version: str,
        source_env: str,
        target_env: str,
        commit_message: str,
        author: str,
        snapshot: dict[str, Any],
        diff: dict[str, Any],
        validation: dict[str, Any],
        status: str = "deployed",
    ) -> dict[str, Any]:
        rel_id = new_id("rel")
        now = utc_now()
        with self.tx() as conn:
            conn.execute(
                """INSERT INTO releases(
                    id, workspace_id, version, source_env, target_env, status, commit_message,
                    author, snapshot_json, diff_json, validation_json, created_at, deployed_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)""",
                (
                    rel_id, workspace_id, version, source_env, target_env, status,
                    commit_message, author, _jdump(snapshot), _jdump(diff), _jdump(validation),
                    now, now if status == "deployed" else None,
                ),
            )
            row = conn.execute("SELECT * FROM releases WHERE id=?", (rel_id,)).fetchone()
            return self._row_release(row)

    def list_releases(self, workspace_id: str, limit: int = 40) -> list[dict[str, Any]]:
        with self.tx() as conn:
            rows = conn.execute(
                "SELECT * FROM releases WHERE workspace_id=? ORDER BY created_at DESC LIMIT ?",
                (workspace_id, limit),
            ).fetchall()
            return [self._row_release(r) for r in rows]

    def get_release(self, release_id: str) -> dict[str, Any] | None:
        with self.tx() as conn:
            row = conn.execute("SELECT * FROM releases WHERE id=?", (release_id,)).fetchone()
            return self._row_release(row) if row else None

    def _row_release(self, r: sqlite3.Row) -> dict[str, Any]:
        return {
            "id": r["id"],
            "workspace_id": r["workspace_id"],
            "version": r["version"],
            "source_env": r["source_env"],
            "target_env": r["target_env"],
            "status": r["status"],
            "commit_message": r["commit_message"],
            "author": r["author"],
            "snapshot": _jload(r["snapshot_json"], {}),
            "diff": _jload(r["diff_json"], {}),
            "validation": _jload(r["validation_json"], {}),
            "created_at": r["created_at"],
            "deployed_at": r["deployed_at"],
        }

    # ---- Autonomous Agents ----

    def upsert_agent_state(self, workspace_id: str, data: dict[str, Any]) -> dict[str, Any]:
        now = utc_now()
        with self.tx() as conn:
            conn.execute(
                """INSERT INTO agent_state(
                    agent_id, workspace_id, name, role, status, autopilot, x, y,
                    target_node_id, last_thought, stats_json, updated_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(agent_id, workspace_id) DO UPDATE SET
                    name=excluded.name,
                    role=excluded.role,
                    status=excluded.status,
                    autopilot=excluded.autopilot,
                    x=excluded.x,
                    y=excluded.y,
                    target_node_id=excluded.target_node_id,
                    last_thought=excluded.last_thought,
                    stats_json=excluded.stats_json,
                    updated_at=excluded.updated_at""",
                (
                    data["agent_id"],
                    workspace_id,
                    data["name"],
                    data["role"],
                    data.get("status", "patrolling"),
                    1 if data.get("autopilot", False) else 0,
                    float(data.get("x", 220)),
                    float(data.get("y", 180)),
                    data.get("target_node_id"),
                    data.get("last_thought", ""),
                    _jdump(data.get("stats", {})),
                    now,
                ),
            )
            row = conn.execute(
                "SELECT * FROM agent_state WHERE agent_id=? AND workspace_id=?",
                (data["agent_id"], workspace_id),
            ).fetchone()
            return self._row_agent_state(row)

    def list_agent_states(self, workspace_id: str) -> list[dict[str, Any]]:
        with self.tx() as conn:
            rows = conn.execute(
                "SELECT * FROM agent_state WHERE workspace_id=? ORDER BY agent_id ASC",
                (workspace_id,),
            ).fetchall()
            return [self._row_agent_state(r) for r in rows]

    def _row_agent_state(self, r: sqlite3.Row) -> dict[str, Any]:
        return {
            "agent_id": r["agent_id"],
            "workspace_id": r["workspace_id"],
            "name": r["name"],
            "role": r["role"],
            "status": r["status"],
            "autopilot": bool(r["autopilot"]),
            "x": r["x"],
            "y": r["y"],
            "target_node_id": r["target_node_id"],
            "last_thought": r["last_thought"],
            "stats": _jload(r["stats_json"], {}),
            "updated_at": r["updated_at"],
        }

    def create_agent_action(
        self,
        workspace_id: str,
        env: str,
        agent_id: str,
        agent_name: str,
        action_type: str,
        title: str,
        reasoning: str,
        proposed_patch: dict[str, Any],
        target_node_id: str | None = None,
        status: str = "proposed",
        autopilot: bool = False,
        result_summary: str = "",
    ) -> dict[str, Any]:
        aid = new_id("act")
        now = utc_now()
        with self.tx() as conn:
            conn.execute(
                """INSERT INTO agent_actions(
                    id, workspace_id, env, agent_id, agent_name, action_type, target_node_id,
                    title, reasoning, proposed_patch_json, status, autopilot, result_summary,
                    created_at, resolved_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)""",
                (
                    aid, workspace_id, env, agent_id, agent_name, action_type, target_node_id,
                    title, reasoning, _jdump(proposed_patch), status, 1 if autopilot else 0,
                    result_summary, now, now if status in ("applied", "executed", "rejected") else None,
                ),
            )
            row = conn.execute("SELECT * FROM agent_actions WHERE id=?", (aid,)).fetchone()
            return self._row_agent_action(row)

    def update_agent_action(
        self, action_id: str, status: str, result_summary: str = ""
    ) -> dict[str, Any] | None:
        with self.tx() as conn:
            conn.execute(
                "UPDATE agent_actions SET status=?, result_summary=?, resolved_at=? WHERE id=?",
                (status, result_summary, utc_now(), action_id),
            )
            row = conn.execute("SELECT * FROM agent_actions WHERE id=?", (action_id,)).fetchone()
            return self._row_agent_action(row) if row else None

    def get_agent_action(self, action_id: str) -> dict[str, Any] | None:
        with self.tx() as conn:
            row = conn.execute("SELECT * FROM agent_actions WHERE id=?", (action_id,)).fetchone()
            return self._row_agent_action(row) if row else None

    def list_agent_actions(self, workspace_id: str, env: str, limit: int = 60) -> list[dict[str, Any]]:
        with self.tx() as conn:
            rows = conn.execute(
                "SELECT * FROM agent_actions WHERE workspace_id=? AND env=? ORDER BY created_at DESC LIMIT ?",
                (workspace_id, env, limit),
            ).fetchall()
            return [self._row_agent_action(r) for r in rows]

    def _row_agent_action(self, r: sqlite3.Row) -> dict[str, Any]:
        return {
            "id": r["id"],
            "workspace_id": r["workspace_id"],
            "env": r["env"],
            "agent_id": r["agent_id"],
            "agent_name": r["agent_name"],
            "action_type": r["action_type"],
            "target_node_id": r["target_node_id"],
            "title": r["title"],
            "reasoning": r["reasoning"],
            "proposed_patch": _jload(r["proposed_patch_json"], {}),
            "status": r["status"],
            "autopilot": bool(r["autopilot"]),
            "result_summary": r["result_summary"],
            "created_at": r["created_at"],
            "resolved_at": r["resolved_at"],
        }

    # ---- Webhook Inbox ----

    def enqueue_webhook(
        self, workspace_id: str, env: str, node_id: str, payload: Any
    ) -> dict[str, Any]:
        wid = new_id("wh")
        now = utc_now()
        with self.tx() as conn:
            conn.execute(
                """INSERT INTO webhook_inbox(id, workspace_id, env, node_id, payload_json, received_at, consumed)
                   VALUES (?, ?, ?, ?, ?, ?, 0)""",
                (wid, workspace_id, env, node_id, _jdump(payload), now),
            )
        return {"id": wid, "node_id": node_id, "received_at": now}

    def drain_webhooks(self, workspace_id: str, env: str, node_id: str) -> list[Any]:
        with self.tx() as conn:
            rows = conn.execute(
                "SELECT id, payload_json FROM webhook_inbox WHERE workspace_id=? AND env=? AND node_id=? AND consumed=0 ORDER BY received_at ASC",
                (workspace_id, env, node_id),
            ).fetchall()
            if rows:
                ids = [r["id"] for r in rows]
                for i in range(0, len(ids), 400):
                    batch = ids[i : i + 400]
                    placeholders = ",".join("?" for _ in batch)
                    conn.execute(f"UPDATE webhook_inbox SET consumed=1 WHERE id IN ({placeholders})", batch)
            out = []
            for r in rows:
                payload = _jload(r["payload_json"], None)
                if isinstance(payload, list):
                    out.extend(payload)
                elif isinstance(payload, dict):
                    out.append(payload)
            return out

    # ---- Replace full env graph (for blueprint load / deployment / rollback) ----

    def replace_env_graph(
        self, workspace_id: str, env: str, nodes: list[dict[str, Any]], edges: list[dict[str, Any]]
    ) -> None:
        now = utc_now()
        with self.tx() as conn:
            conn.execute("DELETE FROM edges WHERE workspace_id=? AND env=?", (workspace_id, env))
            conn.execute("DELETE FROM nodes WHERE workspace_id=? AND env=?", (workspace_id, env))
            conn.execute("DELETE FROM governance_columns WHERE workspace_id=? AND env=?", (workspace_id, env))
            for data in nodes:
                cfg = self._validate_node_config(data.get("subtype"), data.get("config"))
                nid = data.get("id") or new_id("nd")
                name = data.get("name") or f"node_{nid[-4:]}"
                table_name = sanitize_table_name(data.get("table_name") or name)
                conn.execute(
                    """INSERT INTO nodes(
                        id, workspace_id, env, name, node_type, subtype, table_name, description,
                        owner, layer, tags_json, config_json, code, x, y, enabled, status,
                        last_run_id, last_run_at, last_duration_ms, last_row_count, schema_json,
                        metrics_json, updated_at
                    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)""",
                    (
                        nid,
                        workspace_id,
                        env,
                        name,
                        data.get("node_type", "sql"),
                        data.get("subtype", ""),
                        table_name,
                        data.get("description", ""),
                        data.get("owner", "data-platform"),
                        data.get("layer", "silver"),
                        _jdump(data.get("tags", [])),
                        _jdump(cfg),
                        data.get("code", ""),
                        float(data.get("x", 160)),
                        float(data.get("y", 160)),
                        1 if data.get("enabled", True) else 0,
                        data.get("status", "idle"),
                        data.get("last_run_id"),
                        data.get("last_run_at"),
                        float(data.get("last_duration_ms", 0)),
                        int(data.get("last_row_count", 0)),
                        _jdump(data.get("schema", [])),
                        _jdump(data.get("metrics", {})),
                        now,
                    ),
                )
            seen_edges: set[tuple[str, str]] = set()
            for data in edges:
                pair = (data["source_id"], data["target_id"])
                if pair in seen_edges:
                    continue
                seen_edges.add(pair)
                eid = data.get("id") or new_id("ed")
                conn.execute(
                    """INSERT INTO edges(id, workspace_id, env, source_id, target_id, label, config_json, last_rows, last_latency_ms, status)
                       VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)""",
                    (
                        eid,
                        workspace_id,
                        env,
                        data["source_id"],
                        data["target_id"],
                        data.get("label", ""),
                        _jdump(data.get("config", {})),
                        int(data.get("last_rows", 0)),
                        float(data.get("last_latency_ms", 0)),
                        data.get("status", "idle"),
                    ),
                )
