"""Per-environment SQLite analytical warehouse & table profiler."""

from __future__ import annotations

import json
import math
import re
import sqlite3
import threading
import time
from pathlib import Path
from typing import Any, Callable

from .config import Settings
from .models import sanitize_table_name


def _infer_sql_type(values: list[Any]) -> str:
    non_null = [v for v in values if v is not None and v != ""]
    if not non_null:
        return "TEXT"
    if all(isinstance(v, bool) for v in non_null):
        return "INTEGER"
    if all(isinstance(v, int) and not isinstance(v, bool) for v in non_null):
        return "INTEGER"
    if all(isinstance(v, (int, float)) and not isinstance(v, bool) for v in non_null):
        return "REAL"
    return "TEXT"


def _normalize_cell(v: Any) -> Any:
    if isinstance(v, bool):
        return 1 if v else 0
    if isinstance(v, (dict, list)):
        return json.dumps(v, default=str)
    if isinstance(v, float) and (math.isnan(v) or math.isinf(v)):
        return None
    return v


def diff_schemas(
    old_schema: list[dict[str, Any]], new_schema: list[dict[str, Any]]
) -> dict[str, Any]:
    old_map = {c["name"]: c.get("type", "TEXT") for c in (old_schema or [])}
    new_map = {c["name"]: c.get("type", "TEXT") for c in (new_schema or [])}
    added = [c for c in new_map if c not in old_map]
    removed = [c for c in old_map if c not in new_map]
    changed = [
        {"column": c, "from": old_map[c], "to": new_map[c]}
        for c in new_map
        if c in old_map and old_map[c] != new_map[c]
    ]
    return {
        "has_drift": bool(added or removed or changed) and bool(old_map),
        "added": added,
        "removed": removed,
        "type_changed": changed,
    }


class WarehouseManager:
    """Manages isolated SQLite analytical databases per (workspace, environment)."""

    def __init__(self, settings: Settings) -> None:
        self.settings = settings
        self._locks: dict[str, threading.RLock] = {}
        self._meta_lock = threading.Lock()

    def _get_lock(self, key: str) -> threading.RLock:
        with self._meta_lock:
            if key not in self._locks:
                self._locks[key] = threading.RLock()
            return self._locks[key]

    def db_path(self, workspace_id: str, env: str) -> Path:
        return self.settings.warehouse_path(workspace_id, env)

    def _connect(self, workspace_id: str, env: str) -> sqlite3.Connection:
        path = self.db_path(workspace_id, env)
        path.parent.mkdir(parents=True, exist_ok=True)
        conn = sqlite3.connect(str(path), timeout=30.0, check_same_thread=False)
        conn.row_factory = sqlite3.Row
        conn.execute("PRAGMA journal_mode = WAL")
        conn.execute("PRAGMA busy_timeout = 10000")
        return conn

    def _drop_existing_object(self, conn: sqlite3.Connection, tbl: str) -> None:
        row = conn.execute(
            "SELECT type FROM sqlite_master WHERE name=? AND type IN ('table', 'view')", (tbl,)
        ).fetchone()
        if not row:
            return
        if row["type"] == "view":
            conn.execute(f'DROP VIEW IF EXISTS "{tbl}"')
        else:
            conn.execute(f'DROP TABLE IF EXISTS "{tbl}"')

    def write_rows(
        self,
        workspace_id: str,
        env: str,
        table_name: str,
        rows: list[dict[str, Any]],
        mode: str = "replace",
        primary_key: str = "",
        explicit_columns: list[str] | None = None,
    ) -> dict[str, Any]:
        """Materialize row dicts into a warehouse table. Returns stats & inferred schema."""
        tbl = sanitize_table_name(table_name)
        lock = self._get_lock(f"{workspace_id}:{env}")
        with lock:
            conn = self._connect(workspace_id, env)
            try:
                columns: list[str] = []
                if explicit_columns:
                    columns = [sanitize_table_name(c) for c in explicit_columns]
                else:
                    seen: set[str] = set()
                    for r in rows:
                        for k in r.keys():
                            if k not in seen:
                                seen.add(k)
                                columns.append(k)
                if not columns:
                    columns = ["_empty"]

                col_types = {
                    col: _infer_sql_type([r.get(col) for r in rows[:250]])
                    for col in columns
                }

                if mode == "replace":
                    self._drop_existing_object(conn, tbl)
                    col_defs = ", ".join(f'"{c}" {col_types[c]}' for c in columns)
                    conn.execute(f'CREATE TABLE "{tbl}" ({col_defs})')
                else:
                    # Ensure table exists (drop view if a view occupied the name)
                    existing = conn.execute(
                        "SELECT type FROM sqlite_master WHERE type IN ('table','view') AND name=?", (tbl,)
                    ).fetchone()
                    if existing and existing["type"] == "view":
                        conn.execute(f'DROP VIEW IF EXISTS "{tbl}"')
                        existing = None
                    if not existing:
                        col_defs = ", ".join(f'"{c}" {col_types[c]}' for c in columns)
                        conn.execute(f'CREATE TABLE "{tbl}" ({col_defs})')
                    else:
                        existing_cols = {
                            r["name"] for r in conn.execute(f'PRAGMA table_info("{tbl}")').fetchall()
                        }
                        for c in columns:
                            if c not in existing_cols:
                                conn.execute(f'ALTER TABLE "{tbl}" ADD COLUMN "{c}" {col_types[c]}')

                if rows:
                    if mode == "upsert" and primary_key and primary_key in columns:
                        pk_vals = [
                            _normalize_cell(r.get(primary_key))
                            for r in rows
                            if r.get(primary_key) is not None
                        ]
                        if pk_vals:
                            # Delete matching keys in batches of 400 before inserting latest state
                            for i in range(0, len(pk_vals), 400):
                                batch = pk_vals[i : i + 400]
                                ph = ",".join("?" for _ in batch)
                                conn.execute(
                                    f'DELETE FROM "{tbl}" WHERE "{primary_key}" IN ({ph})', batch
                                )

                    col_list = ", ".join(f'"{c}"' for c in columns)
                    placeholders = ", ".join("?" for _ in columns)
                    values_batch = [
                        tuple(_normalize_cell(r.get(c)) for c in columns) for r in rows
                    ]
                    conn.executemany(
                        f'INSERT INTO "{tbl}" ({col_list}) VALUES ({placeholders})', values_batch
                    )

                conn.commit()
                total_rows = conn.execute(f'SELECT COUNT(*) FROM "{tbl}"').fetchone()[0]
                schema = self._get_table_schema(conn, tbl)
                approx_bytes = sum(len(json.dumps(r, default=str)) for r in rows)
                return {
                    "table_name": tbl,
                    "rows_written": len(rows),
                    "total_rows": total_rows,
                    "bytes_written": approx_bytes,
                    "schema": schema,
                }
            finally:
                conn.close()

    def materialize_sql(
        self,
        workspace_id: str,
        env: str,
        table_name: str,
        sql_query: str,
        materialization: str = "table",
        unique_key: str = "",
    ) -> dict[str, Any]:
        """Compile and materialize a SQL SELECT statement as table, view, or incremental."""
        tbl = sanitize_table_name(table_name)
        cleaned_sql = sql_query.strip().rstrip(";")
        if not cleaned_sql:
            raise ValueError("SQL query is empty.")
        lock = self._get_lock(f"{workspace_id}:{env}")
        with lock:
            conn = self._connect(workspace_id, env)
            try:
                t0 = time.perf_counter()
                if materialization == "view":
                    self._drop_existing_object(conn, tbl)
                    conn.execute(f'CREATE VIEW "{tbl}" AS {cleaned_sql}')
                elif materialization == "incremental" and unique_key:
                    tmp = f"__tmp_{tbl}"
                    self._drop_existing_object(conn, tmp)
                    conn.execute(f'CREATE TABLE "{tmp}" AS {cleaned_sql}')
                    existing = conn.execute(
                        "SELECT type FROM sqlite_master WHERE type IN ('table','view') AND name=?", (tbl,)
                    ).fetchone()
                    if existing and existing["type"] == "view":
                        conn.execute(f'DROP VIEW IF EXISTS "{tbl}"')
                        existing = None
                    if not existing:
                        conn.execute(f'ALTER TABLE "{tmp}" RENAME TO "{tbl}"')
                    else:
                        conn.execute(
                            f'DELETE FROM "{tbl}" WHERE "{unique_key}" IN (SELECT "{unique_key}" FROM "{tmp}")'
                        )
                        conn.execute(f'INSERT INTO "{tbl}" SELECT * FROM "{tmp}"')
                        conn.execute(f'DROP TABLE IF EXISTS "{tmp}"')
                else:
                    # Atomic swap via temp table; legacy_alter_table avoids SQLite choking on downstream views during swap
                    tmp = f"__tmp_{tbl}"
                    self._drop_existing_object(conn, tmp)
                    conn.execute(f'CREATE TABLE "{tmp}" AS {cleaned_sql}')
                    conn.execute("PRAGMA legacy_alter_table = ON")
                    try:
                        self._drop_existing_object(conn, tbl)
                        conn.execute(f'ALTER TABLE "{tmp}" RENAME TO "{tbl}"')
                    finally:
                        conn.execute("PRAGMA legacy_alter_table = OFF")

                conn.commit()
                elapsed_ms = (time.perf_counter() - t0) * 1000.0
                total_rows = conn.execute(f'SELECT COUNT(*) FROM "{tbl}"').fetchone()[0]
                schema = self._get_table_schema(conn, tbl)
                sample = conn.execute(f'SELECT * FROM "{tbl}" LIMIT 50').fetchall()
                avg_row_size = (
                    sum(len(json.dumps(dict(r), default=str)) for r in sample) / max(len(sample), 1)
                )
                return {
                    "table_name": tbl,
                    "total_rows": total_rows,
                    "bytes_written": int(avg_row_size * total_rows),
                    "schema": schema,
                    "sql_ms": round(elapsed_ms, 2),
                }
            finally:
                conn.close()

    def execute_query(
        self,
        workspace_id: str,
        env: str,
        sql_query: str,
        limit: int = 200,
        allow_write: bool = False,
        mask_fn: Callable[[list[str], list[dict[str, Any]]], list[dict[str, Any]]] | None = None,
    ) -> dict[str, Any]:
        """Run an ad-hoc SQL query with EXPLAIN QUERY PLAN and timing."""
        cleaned = sql_query.strip().rstrip(";")
        if not cleaned:
            raise ValueError("SQL query is empty.")
        first_tok = cleaned.split()[0].upper()
        is_read = first_tok in ("SELECT", "WITH", "PRAGMA", "EXPLAIN", "VALUES")
        if not is_read and not allow_write:
            raise PermissionError("Only read-only SELECT / WITH queries are permitted for this role.")

        lock = self._get_lock(f"{workspace_id}:{env}")
        with lock:
            conn = self._connect(workspace_id, env)
            try:
                plan: list[str] = []
                if first_tok in ("SELECT", "WITH"):
                    try:
                        plan_rows = conn.execute(f"EXPLAIN QUERY PLAN {cleaned}").fetchall()
                        plan = [str(r["detail"]) for r in plan_rows]
                    except Exception:
                        plan = []

                t0 = time.perf_counter()
                cur = conn.execute(cleaned)
                if cur.description:
                    columns = [d[0] for d in cur.description]
                    fetched = cur.fetchmany(limit + 1)
                    truncated = len(fetched) > limit
                    rows = [dict(r) for r in fetched[:limit]]
                    if mask_fn:
                        rows = mask_fn(columns, rows)
                else:
                    conn.commit()
                    columns = []
                    rows = []
                    truncated = False
                elapsed_ms = (time.perf_counter() - t0) * 1000.0
                return {
                    "columns": columns,
                    "rows": rows,
                    "row_count": len(rows),
                    "truncated": truncated,
                    "duration_ms": round(elapsed_ms, 2),
                    "query_plan": plan,
                }
            finally:
                conn.close()

    def read_table(
        self,
        workspace_id: str,
        env: str,
        table_name: str,
        limit: int = 100,
        offset: int = 0,
        search: str = "",
        sort_by: str = "",
        sort_dir: str = "asc",
    ) -> dict[str, Any]:
        tbl = sanitize_table_name(table_name)
        lock = self._get_lock(f"{workspace_id}:{env}")
        with lock:
            conn = self._connect(workspace_id, env)
            try:
                exists = conn.execute(
                    "SELECT type FROM sqlite_master WHERE type IN ('table','view') AND name=?", (tbl,)
                ).fetchone()
                if not exists:
                    return {"exists": False, "table_name": tbl, "columns": [], "rows": [], "total_rows": 0}

                schema = self._get_table_schema(conn, tbl)
                cols = [c["name"] for c in schema]
                where_sql = ""
                params: list[Any] = []
                if search and cols:
                    conds = [f'CAST("{c}" AS TEXT) LIKE ?' for c in cols]
                    where_sql = " WHERE " + " OR ".join(conds)
                    params.extend([f"%{search}%"] * len(cols))

                order_sql = ""
                if sort_by and sort_by in cols:
                    direction = "DESC" if sort_dir.lower() == "desc" else "ASC"
                    order_sql = f' ORDER BY "{sort_by}" {direction}'

                total = conn.execute(f'SELECT COUNT(*) FROM "{tbl}"{where_sql}', params).fetchone()[0]
                rows = conn.execute(
                    f'SELECT * FROM "{tbl}"{where_sql}{order_sql} LIMIT ? OFFSET ?',
                    params + [limit, offset],
                ).fetchall()
                return {
                    "exists": True,
                    "table_name": tbl,
                    "object_type": exists["type"],
                    "schema": schema,
                    "columns": cols,
                    "rows": [dict(r) for r in rows],
                    "total_rows": total,
                }
            finally:
                conn.close()

    def read_all_rows(self, workspace_id: str, env: str, table_name: str, cap: int = 50000) -> list[dict[str, Any]]:
        tbl = sanitize_table_name(table_name)
        lock = self._get_lock(f"{workspace_id}:{env}")
        with lock:
            conn = self._connect(workspace_id, env)
            try:
                exists = conn.execute(
                    "SELECT name FROM sqlite_master WHERE type IN ('table','view') AND name=?", (tbl,)
                ).fetchone()
                if not exists:
                    return []
                rows = conn.execute(f'SELECT * FROM "{tbl}" LIMIT ?', (cap,)).fetchall()
                return [dict(r) for r in rows]
            finally:
                conn.close()

    def profile_table(self, workspace_id: str, env: str, table_name: str) -> dict[str, Any]:
        """Compute statistical column profiles (null%, distinct, min/max/avg, top values)."""
        tbl = sanitize_table_name(table_name)
        lock = self._get_lock(f"{workspace_id}:{env}")
        with lock:
            conn = self._connect(workspace_id, env)
            try:
                exists = conn.execute(
                    "SELECT name FROM sqlite_master WHERE type IN ('table','view') AND name=?", (tbl,)
                ).fetchone()
                if not exists:
                    return {"exists": False, "row_count": 0, "columns": []}

                schema = self._get_table_schema(conn, tbl)
                row_count = conn.execute(f'SELECT COUNT(*) FROM "{tbl}"').fetchone()[0]
                profiles = []
                for col in schema:
                    cname = col["name"]
                    ctype = col["type"]
                    stats = conn.execute(
                        f"""SELECT
                            SUM(CASE WHEN "{cname}" IS NULL OR "{cname}" = '' THEN 1 ELSE 0 END) AS null_cnt,
                            COUNT(DISTINCT "{cname}") AS distinct_cnt,
                            MIN("{cname}") AS min_val,
                            MAX("{cname}") AS max_val
                            FROM "{tbl}" """
                    ).fetchone()
                    avg_val = None
                    if ctype.upper() in ("INTEGER", "REAL", "NUMERIC"):
                        avg_row = conn.execute(
                            f'SELECT AVG(CAST("{cname}" AS REAL)) AS a FROM "{tbl}" WHERE "{cname}" IS NOT NULL'
                        ).fetchone()
                        if avg_row and avg_row["a"] is not None:
                            avg_val = round(float(avg_row["a"]), 3)
                    top_rows = conn.execute(
                        f'SELECT "{cname}" AS v, COUNT(*) AS c FROM "{tbl}" GROUP BY "{cname}" ORDER BY c DESC LIMIT 5'
                    ).fetchall()
                    null_cnt = stats["null_cnt"] or 0
                    profiles.append(
                        {
                            "name": cname,
                            "type": ctype,
                            "null_count": null_cnt,
                            "null_pct": round((null_cnt / row_count) * 100.0, 2) if row_count else 0.0,
                            "distinct_count": stats["distinct_cnt"] or 0,
                            "min": stats["min_val"],
                            "max": stats["max_val"],
                            "avg": avg_val,
                            "top_values": [{"value": r["v"], "count": r["c"]} for r in top_rows],
                        }
                    )
                indexes = [
                    r["name"]
                    for r in conn.execute(
                        "SELECT name FROM sqlite_master WHERE type='index' AND tbl_name=?", (tbl,)
                    ).fetchall()
                ]
                return {
                    "exists": True,
                    "table_name": tbl,
                    "row_count": row_count,
                    "columns": profiles,
                    "indexes": indexes,
                }
            finally:
                conn.close()

    def list_tables(self, workspace_id: str, env: str) -> list[dict[str, Any]]:
        lock = self._get_lock(f"{workspace_id}:{env}")
        with lock:
            conn = self._connect(workspace_id, env)
            try:
                rows = conn.execute(
                    "SELECT name, type FROM sqlite_master WHERE type IN ('table','view') AND name NOT LIKE 'sqlite_%' AND name NOT LIKE '__tmp_%' ORDER BY name"
                ).fetchall()
                out = []
                for r in rows:
                    cnt = conn.execute(f'SELECT COUNT(*) FROM "{r["name"]}"').fetchone()[0]
                    out.append(
                        {
                            "name": r["name"],
                            "type": r["type"],
                            "row_count": cnt,
                            "schema": self._get_table_schema(conn, r["name"]),
                        }
                    )
                return out
            finally:
                conn.close()

    def create_index(self, workspace_id: str, env: str, table_name: str, column_name: str) -> str:
        tbl = sanitize_table_name(table_name)
        col = sanitize_table_name(column_name)
        idx = f"idx_{tbl}_{col}"
        lock = self._get_lock(f"{workspace_id}:{env}")
        with lock:
            conn = self._connect(workspace_id, env)
            try:
                conn.execute(f'CREATE INDEX IF NOT EXISTS "{idx}" ON "{tbl}" ("{col}")')
                conn.commit()
                return idx
            finally:
                conn.close()

    def _get_table_schema(self, conn: sqlite3.Connection, tbl: str) -> list[dict[str, Any]]:
        rows = conn.execute(f'PRAGMA table_info("{tbl}")').fetchall()
        return [
            {
                "name": r["name"],
                "type": (r["type"] or "TEXT").upper(),
                "nullable": not bool(r["notnull"]),
            }
            for r in rows
        ]
