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
from .models import quote_ident, sanitize_table_name


def _strip_leading_sql_comments(sql: str) -> str:
    s = sql.lstrip()
    while True:
        if s.startswith("--"):
            nl = s.find("\n")
            s = "" if nl == -1 else s[nl + 1 :].lstrip()
        elif s.startswith("/*"):
            end = s.find("*/")
            s = "" if end == -1 else s[end + 2 :].lstrip()
        else:
            break
    return s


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
        qtbl = quote_ident(tbl)
        lock = self._get_lock(f"{workspace_id}:{env}")
        with lock:
            conn = self._connect(workspace_id, env)
            try:
                existing = conn.execute(
                    "SELECT type FROM sqlite_master WHERE type IN ('table','view') AND name=?", (tbl,)
                ).fetchone()
                if not rows and mode != "replace" and existing and existing["type"] == "table":
                    total_rows = conn.execute(f"SELECT COUNT(*) FROM {qtbl}").fetchone()[0]
                    return {
                        "table_name": tbl,
                        "rows_written": 0,
                        "total_rows": total_rows,
                        "bytes_written": 0,
                        "schema": self._get_table_schema(conn, tbl),
                    }

                columns: list[str] = []
                col_source_key: dict[str, str] = {}
                if explicit_columns:
                    for raw_c in explicit_columns:
                        sc = sanitize_table_name(raw_c)
                        if sc not in col_source_key:
                            columns.append(sc)
                            col_source_key[sc] = raw_c
                else:
                    seen: set[str] = set()
                    for r in rows:
                        for k in r.keys():
                            if k not in seen:
                                seen.add(k)
                                columns.append(k)
                                col_source_key[k] = k
                if not columns:
                    columns = ["_empty"]
                    col_source_key["_empty"] = "_empty"

                col_types = {
                    col: _infer_sql_type([r.get(col_source_key[col], r.get(col)) for r in rows[:250]])
                    for col in columns
                }

                if mode == "replace":
                    self._drop_existing_object(conn, tbl)
                    col_defs = ", ".join(f"{quote_ident(c)} {col_types[c]}" for c in columns)
                    conn.execute(f"CREATE TABLE {qtbl} ({col_defs})")
                else:
                    # Ensure table exists (drop view if a view occupied the name)
                    if existing and existing["type"] == "view":
                        conn.execute(f"DROP VIEW IF EXISTS {qtbl}")
                        existing = None
                    if not existing:
                        col_defs = ", ".join(f"{quote_ident(c)} {col_types[c]}" for c in columns)
                        conn.execute(f"CREATE TABLE {qtbl} ({col_defs})")
                    else:
                        existing_cols = {
                            r["name"] for r in conn.execute(f"PRAGMA table_info({qtbl})").fetchall()
                        }
                        for c in columns:
                            if c not in existing_cols:
                                conn.execute(f"ALTER TABLE {qtbl} ADD COLUMN {quote_ident(c)} {col_types[c]}")

                if rows:
                    if mode == "upsert" and primary_key and primary_key in columns:
                        src_pk = col_source_key.get(primary_key, primary_key)
                        pk_vals = [
                            _normalize_cell(r.get(src_pk, r.get(primary_key)))
                            for r in rows
                            if r.get(src_pk, r.get(primary_key)) is not None
                        ]
                        if pk_vals:
                            qpk = quote_ident(primary_key)
                            for i in range(0, len(pk_vals), 400):
                                batch = pk_vals[i : i + 400]
                                ph = ",".join("?" for _ in batch)
                                conn.execute(f"DELETE FROM {qtbl} WHERE {qpk} IN ({ph})", batch)

                    col_list = ", ".join(quote_ident(c) for c in columns)
                    placeholders = ", ".join("?" for _ in columns)
                    values_batch = [
                        tuple(_normalize_cell(r.get(col_source_key[c], r.get(c))) for c in columns) for r in rows
                    ]
                    conn.executemany(
                        f"INSERT INTO {qtbl} ({col_list}) VALUES ({placeholders})", values_batch
                    )

                conn.commit()
                total_rows = conn.execute(f"SELECT COUNT(*) FROM {qtbl}").fetchone()[0]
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
                    qtbl = quote_ident(tbl)
                    qtmp = quote_ident(tmp)
                    quk = quote_ident(unique_key)
                    self._drop_existing_object(conn, tmp)
                    conn.execute(f"CREATE TABLE {qtmp} AS {cleaned_sql}")
                    existing = conn.execute(
                        "SELECT type FROM sqlite_master WHERE type IN ('table','view') AND name=?", (tbl,)
                    ).fetchone()
                    if existing and existing["type"] == "view":
                        conn.execute(f"DROP VIEW IF EXISTS {qtbl}")
                        existing = None
                    if not existing:
                        conn.execute("PRAGMA legacy_alter_table = ON")
                        try:
                            conn.execute(f"ALTER TABLE {qtmp} RENAME TO {qtbl}")
                        finally:
                            conn.execute("PRAGMA legacy_alter_table = OFF")
                    else:
                        tmp_cols = self._get_table_schema(conn, tmp)
                        tbl_col_names = {c["name"] for c in self._get_table_schema(conn, tbl)}
                        for c in tmp_cols:
                            if c["name"] not in tbl_col_names:
                                conn.execute(f"ALTER TABLE {qtbl} ADD COLUMN {quote_ident(c['name'])} {c['type']}")
                        col_list = ", ".join(quote_ident(c["name"]) for c in tmp_cols)
                        conn.execute(
                            f"DELETE FROM {qtbl} WHERE {quk} IN (SELECT {quk} FROM {qtmp} WHERE {quk} IS NOT NULL)"
                        )
                        conn.execute(f"INSERT INTO {qtbl} ({col_list}) SELECT {col_list} FROM {qtmp}")
                        conn.execute(f"DROP TABLE IF EXISTS {qtmp}")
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
        uncommented = _strip_leading_sql_comments(cleaned)
        if not uncommented:
            raise ValueError("SQL query is empty.")
        first_tok = uncommented.split()[0].upper()
        is_read = first_tok in ("SELECT", "WITH", "EXPLAIN", "VALUES")
        if first_tok == "PRAGMA" and "=" not in uncommented:
            is_read = True
        if not is_read and not allow_write:
            raise PermissionError("Only read-only SELECT / WITH queries are permitted for this role.")

        lock = self._get_lock(f"{workspace_id}:{env}")
        with lock:
            conn = self._connect(workspace_id, env)
            try:
                if not allow_write:
                    conn.execute("PRAGMA query_only = ON")
                plan: list[str] = []
                if first_tok in ("SELECT", "WITH"):
                    try:
                        plan_rows = conn.execute(f"EXPLAIN QUERY PLAN {cleaned}").fetchall()
                        plan = [str(r["detail"]) for r in plan_rows]
                    except Exception:
                        plan = []

                t0 = time.perf_counter()
                try:
                    cur = conn.execute(cleaned)
                except sqlite3.OperationalError as exc:
                    if not allow_write and "readonly" in str(exc).lower():
                        raise PermissionError("Read-only role cannot execute mutating SQL statements.") from exc
                    raise
                if cur.description:
                    columns = [d[0] for d in cur.description]
                    fetched = cur.fetchmany(limit + 1)
                    truncated = len(fetched) > limit
                    rows = [dict(r) for r in fetched[:limit]]
                    if mask_fn:
                        rows = mask_fn(columns, rows)
                else:
                    if allow_write:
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

                qtbl = quote_ident(tbl)
                schema = self._get_table_schema(conn, tbl)
                cols = [c["name"] for c in schema]
                where_sql = ""
                params: list[Any] = []
                if search and cols:
                    conds = [f"CAST({quote_ident(c)} AS TEXT) LIKE ?" for c in cols]
                    where_sql = " WHERE " + " OR ".join(conds)
                    params.extend([f"%{search}%"] * len(cols))

                order_sql = ""
                if sort_by and sort_by in cols:
                    direction = "DESC" if sort_dir.lower() == "desc" else "ASC"
                    order_sql = f" ORDER BY {quote_ident(sort_by)} {direction}"

                total = conn.execute(f"SELECT COUNT(*) FROM {qtbl}{where_sql}", params).fetchone()[0]
                rows = conn.execute(
                    f"SELECT * FROM {qtbl}{where_sql}{order_sql} LIMIT ? OFFSET ?",
                    params + [max(1, int(limit)), max(0, int(offset))],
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
                    "SELECT name, type FROM sqlite_master WHERE type IN ('table','view') AND name=?", (tbl,)
                ).fetchone()
                if not exists:
                    return {"exists": False, "row_count": 0, "columns": []}

                qtbl = quote_ident(tbl)
                schema = self._get_table_schema(conn, tbl)
                row_count = conn.execute(f"SELECT COUNT(*) FROM {qtbl}").fetchone()[0]
                profiles = []
                for col in schema:
                    cname = col["name"]
                    qcol = quote_ident(cname)
                    ctype = col["type"]
                    stats = conn.execute(
                        f"""SELECT
                            SUM(CASE WHEN {qcol} IS NULL OR {qcol} = '' THEN 1 ELSE 0 END) AS null_cnt,
                            COUNT(DISTINCT {qcol}) AS distinct_cnt,
                            MIN({qcol}) AS min_val,
                            MAX({qcol}) AS max_val
                            FROM {qtbl}"""
                    ).fetchone()
                    avg_val = None
                    if ctype.upper() in ("INTEGER", "REAL", "NUMERIC"):
                        avg_row = conn.execute(
                            f"SELECT AVG(CAST({qcol} AS REAL)) AS a FROM {qtbl} WHERE {qcol} IS NOT NULL"
                        ).fetchone()
                        if avg_row and avg_row["a"] is not None:
                            avg_val = round(float(avg_row["a"]), 3)
                    top_rows = conn.execute(
                        f"SELECT {qcol} AS v, COUNT(*) AS c FROM {qtbl} GROUP BY {qcol} ORDER BY c DESC LIMIT 5"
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
                    "object_type": exists["type"],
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
                    rname = r["name"]
                    try:
                        cnt = conn.execute(f"SELECT COUNT(*) FROM {quote_ident(rname)}").fetchone()[0]
                        schema = self._get_table_schema(conn, rname)
                        out.append({"name": rname, "type": r["type"], "row_count": cnt, "schema": schema})
                    except sqlite3.OperationalError as exc:
                        out.append({"name": rname, "type": r["type"], "row_count": 0, "schema": [], "error": str(exc)})
                return out
            finally:
                conn.close()

    def drop_object(self, workspace_id: str, env: str, table_name: str) -> None:
        tbl = sanitize_table_name(table_name)
        lock = self._get_lock(f"{workspace_id}:{env}")
        with lock:
            conn = self._connect(workspace_id, env)
            try:
                self._drop_existing_object(conn, tbl)
                conn.commit()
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
                conn.execute(f"CREATE INDEX IF NOT EXISTS {quote_ident(idx)} ON {quote_ident(tbl)} ({quote_ident(col)})")
                conn.commit()
                return idx
            finally:
                conn.close()

    def _get_table_schema(self, conn: sqlite3.Connection, tbl: str) -> list[dict[str, Any]]:
        rows = conn.execute(f"PRAGMA table_info({quote_ident(tbl)})").fetchall()
        return [
            {
                "name": r["name"],
                "type": (r["type"] or "TEXT").upper(),
                "nullable": not bool(r["notnull"]),
            }
            for r in rows
        ]
