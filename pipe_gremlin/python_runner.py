"""Isolated subprocess Python transform runtime with ergonomic Table SDK."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

HARNESS_CODE = r'''
import collections
import datetime
import hashlib
import json
import math
import re
import sqlite3
import statistics
import sys
import traceback

class Table:
    """Lightweight analytical dataframe-like table for Pipe Gremlin Python transforms."""
    def __init__(self, rows):
        self.rows = [dict(r) for r in (rows or [])]

    def __len__(self):
        return len(self.rows)

    def __iter__(self):
        return iter(self.rows)

    def __getitem__(self, idx):
        return self.rows[idx]

    @property
    def columns(self):
        cols = []
        seen = set()
        for r in self.rows[:50]:
            for k in r.keys():
                if k not in seen:
                    seen.add(k)
                    cols.append(k)
        return cols

    def to_dicts(self):
        return [dict(r) for r in self.rows]

    def filter(self, fn):
        return Table([r for r in self.rows if fn(r)])

    def map(self, fn):
        return Table([fn(dict(r)) for r in self.rows])

    def sort_by(self, key, reverse=False):
        if callable(key):
            return Table(sorted(self.rows, key=key, reverse=reverse))
        return Table(sorted(self.rows, key=lambda r: (r.get(key) is None, r.get(key)), reverse=reverse))

    def group_by(self, key):
        groups = collections.defaultdict(list)
        for r in self.rows:
            k = key(r) if callable(key) else r.get(key)
            groups[k].append(r)
        return {k: Table(v) for k, v in groups.items()}

    def column(self, name):
        return [r.get(name) for r in self.rows]


class ExecutionContext:
    def __init__(self, warehouse_path, upstream_map, params):
        self.warehouse_path = warehouse_path
        self.upstream_map = upstream_map
        self.params = params or {}
        self._logs = []
        self._metrics = {}
        self._emitted = None

    def _ro_connect(self):
        conn = sqlite3.connect(self.warehouse_path, timeout=30.0)
        conn.row_factory = sqlite3.Row
        conn.execute("PRAGMA busy_timeout = 10000")
        conn.execute("PRAGMA query_only = ON")
        return conn

    def input(self, name=None):
        conn = self._ro_connect()
        try:
            if name is None:
                if not self.upstream_map:
                    return Table([])
                table_name = next(iter(self.upstream_map.values()))
            else:
                table_name = self.upstream_map.get(name, name)
            qname = '"' + str(table_name).replace('"', '""') + '"'
            rows = conn.execute(f"SELECT * FROM {qname}").fetchall()
            return Table([dict(r) for r in rows])
        finally:
            conn.close()

    def sql(self, query):
        conn = self._ro_connect()
        try:
            rows = conn.execute(query).fetchall()
            return Table([dict(r) for r in rows])
        finally:
            conn.close()

    def emit(self, rows):
        if isinstance(rows, Table):
            self._emitted = rows.to_dicts()
        elif isinstance(rows, list):
            self._emitted = [dict(r) if isinstance(r, dict) else {"value": r} for r in rows]
        else:
            raise TypeError("ctx.emit() expects a Table or list of dicts.")

    def log(self, message):
        self._logs.append(str(message))

    def metric(self, name, value):
        self._metrics[str(name)] = float(value)


def main():
    payload_path = sys.argv[1]
    out_path = sys.argv[2]
    with open(payload_path, "r", encoding="utf-8") as f:
        spec = json.load(f)

    ctx = ExecutionContext(spec["warehouse_path"], spec["upstream_map"], spec.get("params", {}))
    user_code = spec["code"]
    namespace = {
        "__name__": "__pipe_gremlin_node__",
        "ctx": ctx,
        "Table": Table,
        "json": json,
        "math": math,
        "re": re,
        "statistics": statistics,
        "datetime": datetime,
        "collections": collections,
        "hashlib": hashlib,
    }

    try:
        exec(compile(user_code, f"<node:{spec['node_name']}>", "exec"), namespace, namespace)
        if "transform" in namespace and callable(namespace["transform"]):
            ret = namespace["transform"](ctx)
            if ret is not None and ctx._emitted is None:
                ctx.emit(ret)
        elif "result" in namespace and ctx._emitted is None:
            ctx.emit(namespace["result"])

        rows = ctx._emitted if ctx._emitted is not None else []
        result = {
            "ok": True,
            "rows": rows,
            "logs": ctx._logs,
            "metrics": ctx._metrics,
        }
    except Exception:
        result = {
            "ok": False,
            "error": traceback.format_exc(),
            "logs": ctx._logs,
            "metrics": ctx._metrics,
        }

    with open(out_path, "w", encoding="utf-8") as f:
        json.dump(result, f, default=str)


if __name__ == "__main__":
    main()
'''


def run_python_transform(
    node_name: str,
    code: str,
    warehouse_path: Path,
    upstream_map: dict[str, str],
    params: dict[str, Any] | None = None,
    timeout_sec: int = 20,
) -> dict[str, Any]:
    """Execute Python node code in an isolated subprocess and return output rows + telemetry."""
    if not code.strip():
        raise ValueError("Python transform code is empty.")

    t0 = time.perf_counter()
    with tempfile.TemporaryDirectory(prefix="pg_py_") as tmpdir:
        tmp = Path(tmpdir)
        harness_path = tmp / "harness.py"
        spec_path = tmp / "spec.json"
        out_path = tmp / "out.json"

        harness_path.write_text(HARNESS_CODE, encoding="utf-8")
        spec_path.write_text(
            json.dumps(
                {
                    "node_name": node_name,
                    "code": code,
                    "warehouse_path": str(warehouse_path),
                    "upstream_map": upstream_map,
                    "params": params or {},
                }
            ),
            encoding="utf-8",
        )

        try:
            proc = subprocess.run(
                [sys.executable, "-I", str(harness_path), str(spec_path), str(out_path)],
                env={k: v for k, v in os.environ.items()
                     if k.upper() not in ("OPENAI_API_KEY", "GEMINI_API_KEY", "ANTHROPIC_API_KEY")},
                capture_output=True,
                text=True,
                timeout=timeout_sec,
            )
        except subprocess.TimeoutExpired:
            raise TimeoutError(f"Python transform '{node_name}' timed out after {timeout_sec}s.")

        elapsed_ms = round((time.perf_counter() - t0) * 1000.0, 2)
        stdout_lines = [ln for ln in (proc.stdout or "").splitlines() if ln.strip()]
        stderr_lines = [ln for ln in (proc.stderr or "").splitlines() if ln.strip()]

        if not out_path.exists():
            err_msg = "\n".join(stderr_lines) or f"Subprocess exited with code {proc.returncode}"
            raise RuntimeError(f"Python runtime error:\n{err_msg}")

        payload = json.loads(out_path.read_text(encoding="utf-8"))
        logs = payload.get("logs", []) + stdout_lines
        if not payload.get("ok"):
            raise RuntimeError(payload.get("error", "Unknown Python transform failure."))

        return {
            "rows": payload.get("rows", []),
            "logs": logs,
            "metrics": payload.get("metrics", {}),
            "duration_ms": elapsed_ms,
        }
