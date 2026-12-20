"""Core DAG Execution Engine, Real-Time SSE Event Bus, and Sink Exporter."""

from __future__ import annotations

import csv
import json
import queue
import re
import sqlite3
import threading
import time
import urllib.request
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path
from typing import Any, Callable
from urllib.parse import urlparse

from .clickhouse import ClickHouse
from .config import Settings
from .db import MetaStore
from .governance import scan_node_governance
from .ingestion import run_ingestion_node
from .models import quote_ident, sanitize_table_name, topological_stages, utc_now
from .python_runner import run_python_transform
from .quality import evaluate_quality_checks
from .warehouse import WarehouseManager, diff_schemas


class EventBus:
    """Thread-safe pub/sub event bus powering Server-Sent Events (SSE) live updates."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._subscribers: list[queue.Queue[dict[str, Any]]] = []

    def subscribe(self) -> queue.Queue[dict[str, Any]]:
        q: queue.Queue[dict[str, Any]] = queue.Queue(maxsize=256)
        with self._lock:
            self._subscribers.append(q)
        return q

    def unsubscribe(self, q: queue.Queue[dict[str, Any]]) -> None:
        with self._lock:
            if q in self._subscribers:
                self._subscribers.remove(q)

    def publish(self, event_type: str, payload: dict[str, Any]) -> None:
        msg = {"type": event_type, "ts": utc_now(), "data": payload}
        with self._lock:
            for q in list(self._subscribers):
                try:
                    q.put_nowait(msg)
                except queue.Full:
                    # Drop oldest queued event instead of permanently killing a live SSE client
                    try:
                        q.get_nowait()
                        q.put_nowait(msg)
                    except (queue.Empty, queue.Full):
                        pass


def expand_sql_refs(sql: str, nodes: list[dict[str, Any]]) -> str:
    """Expand dbt-like {{ ref('node_name') }} macros to warehouse table names."""
    by_name = {n["name"]: n["table_name"] for n in nodes}
    by_id = {n["id"]: n["table_name"] for n in nodes}
    by_tbl = {n["table_name"]: n["table_name"] for n in nodes}

    def _repl(match: re.Match[str]) -> str:
        key = match.group(1).strip()
        tbl = by_name.get(key) or by_tbl.get(key) or by_id.get(key) or sanitize_table_name(key)
        return f'"{tbl}"'

    return re.sub(r"\{\{\s*ref\(\s*['\"]([^'\"]+)['\"]\s*\)\s*\}\}", _repl, sql)


class ExecutionEngine:
    """Executes industrial data factory DAGs with parallelism, telemetry, quality gates & sinks."""

    def __init__(
        self,
        settings: Settings,
        store: MetaStore,
        warehouse: WarehouseManager,
        bus: EventBus,
    ) -> None:
        self.settings = settings
        self.store = store
        self.warehouse = warehouse
        self.bus = bus
        self.clickhouse = ClickHouse()
        self._cancel_flags: dict[str, threading.Event] = {}
        self._lock = threading.Lock()
        self.on_run_complete_hooks: list[Callable[[dict[str, Any]], None]] = []

    def cancel_run(self, run_id: str) -> bool:
        with self._lock:
            ev = self._cancel_flags.get(run_id)
            if ev:
                ev.set()
                return True
        return False

    def resolve_subset(
        self,
        nodes: list[dict[str, Any]],
        edges: list[dict[str, Any]],
        target_node_ids: list[str] | None,
        mode: str = "all",
    ) -> set[str]:
        all_ids = {n["id"] for n in nodes if n.get("enabled", True)}
        if not target_node_ids or mode == "all":
            return all_ids

        valid_targets = {nid for nid in target_node_ids if nid in all_ids}
        if mode == "single":
            return valid_targets

        adj_up: dict[str, list[str]] = {nid: [] for nid in all_ids}
        adj_down: dict[str, list[str]] = {nid: [] for nid in all_ids}
        for e in edges:
            if e["source_id"] in all_ids and e["target_id"] in all_ids:
                adj_down[e["source_id"]].append(e["target_id"])
                adj_up[e["target_id"]].append(e["source_id"])

        selected = set(valid_targets)
        if mode in ("upstream", "both"):
            q = list(valid_targets)
            while q:
                u = q.pop(0)
                for p in adj_up.get(u, []):
                    if p not in selected:
                        selected.add(p)
                        q.append(p)
        if mode in ("downstream", "both"):
            q = list(valid_targets)
            while q:
                u = q.pop(0)
                for c in adj_down.get(u, []):
                    if c not in selected:
                        selected.add(c)
                        q.append(c)
        return selected

    def execute_factory(
        self,
        workspace_id: str,
        env: str,
        trigger_type: str = "manual",
        triggered_by: str = "engineer",
        target_node_ids: list[str] | None = None,
        scope: str = "all",
        params: dict[str, Any] | None = None,
        async_run: bool = False,
        expected_assets: dict[str, str] | None = None,
    ) -> dict[str, Any]:
        """Run a full or partial DAG synchronously or in a background thread."""
        with self.store.tx() as conn:
            if not conn.in_transaction:
                conn.execute("BEGIN")
            nodes = self.store.list_nodes(workspace_id, env)
            edges = self.store.list_edges(workspace_id, env)
        subset = self.resolve_subset(nodes, edges, target_node_ids, mode=scope)
        if expected_assets is not None:
            actual = {node["id"]: node["updated_at"] for node in nodes if node["id"] in subset}
            if not actual or actual != expected_assets:
                raise ValueError("The build scope or assets changed. Reopen Agents to review the current design.")
        stages = topological_stages(nodes, edges, subset_ids=subset)
        run = self.store.create_run(
            workspace_id=workspace_id,
            env=env,
            trigger_type=trigger_type,
            triggered_by=triggered_by,
            nodes_total=len(subset),
            params={"scope": scope, "target_node_ids": target_node_ids or [], **(params or {})},
        )
        cancel_ev = threading.Event()
        with self._lock:
            self._cancel_flags[run["id"]] = cancel_ev

        self.bus.publish(
            "run_started",
            {
                "run_id": run["id"],
                "workspace_id": workspace_id,
                "env": env,
                "nodes_total": len(subset),
                "trigger_type": trigger_type,
            },
        )

        if async_run:
            t = threading.Thread(
                target=self._run_stages,
                args=(run["id"], workspace_id, env, nodes, edges, stages, params or {}, cancel_ev),
                daemon=True,
            )
            t.start()
            return run

        return self._run_stages(run["id"], workspace_id, env, nodes, edges, stages, params or {}, cancel_ev)

    def _run_stages(
        self,
        run_id: str,
        workspace_id: str,
        env: str,
        nodes: list[dict[str, Any]],
        edges: list[dict[str, Any]],
        stages: list[list[str]],
        params: dict[str, Any],
        cancel_ev: threading.Event,
    ) -> dict[str, Any]:
        t_start = time.perf_counter()
        node_map = {n["id"]: n for n in nodes}
        incoming_edges: dict[str, list[dict[str, Any]]] = {n["id"]: [] for n in nodes}
        outgoing_edges: dict[str, list[dict[str, Any]]] = {n["id"]: [] for n in nodes}
        for e in edges:
            if e["target_id"] in incoming_edges:
                incoming_edges[e["target_id"]].append(e)
            if e["source_id"] in outgoing_edges:
                outgoing_edges[e["source_id"]].append(e)

        failed_nodes: set[str] = set()
        succeeded_nodes: set[str] = set()
        total_rows = 0

        try:
            for stage in stages:
                if cancel_ev.is_set():
                    break
                with ThreadPoolExecutor(max_workers=min(self.settings.max_workers, max(1, len(stage)))) as pool:
                    futures = {}
                    for nid in stage:
                        node = node_map[nid]
                        # Check if any upstream failed
                        up_failed = any(e["source_id"] in failed_nodes for e in incoming_edges[nid])
                        if up_failed:
                            failed_nodes.add(nid)
                            self._mark_skipped(run_id, node)
                            continue
                        fut = pool.submit(
                            self._execute_single_node,
                            run_id,
                            node,
                            nodes,
                            incoming_edges[nid],
                            outgoing_edges[nid],
                            node_map,
                            params,
                        )
                        futures[fut] = nid

                    for fut in as_completed(futures):
                        nid = futures[fut]
                        ok, rows_out = fut.result()
                        if ok:
                            succeeded_nodes.add(nid)
                            total_rows += rows_out
                        else:
                            failed_nodes.add(nid)

            duration_ms = round((time.perf_counter() - t_start) * 1000.0, 2)
            if cancel_ev.is_set():
                status = "cancelled"
            elif not failed_nodes:
                status = "success"
            elif succeeded_nodes:
                status = "partial"
            else:
                status = "failed"

            planned_total = sum(len(s) for s in stages)
            summary = (
                f"{len(succeeded_nodes)}/{planned_total} nodes succeeded, "
                f"{total_rows} rows materialized in {duration_ms:.0f}ms."
            )
            finished = self.store.finish_run(
                run_id=run_id,
                status=status,
                duration_ms=duration_ms,
                total_rows=total_rows,
                nodes_succeeded=len(succeeded_nodes),
                nodes_failed=len(failed_nodes),
                summary=summary,
            )
            self.store.record_metric(workspace_id, env, "run_duration_ms", duration_ms, run_id=run_id)
            self.store.record_metric(workspace_id, env, "run_total_rows", float(total_rows), run_id=run_id)
            self.bus.publish(
                "run_completed",
                {
                    "run_id": run_id,
                    "workspace_id": workspace_id,
                    "env": env,
                    "status": status,
                    "duration_ms": duration_ms,
                    "total_rows": total_rows,
                    "nodes_succeeded": len(succeeded_nodes),
                    "nodes_failed": len(failed_nodes),
                },
            )
            if finished:
                for hook in self.on_run_complete_hooks:
                    try:
                        hook(finished)
                    except Exception:
                        pass
            return finished  # type: ignore[return-value]
        except Exception as exc:
            duration_ms = round((time.perf_counter() - t_start) * 1000.0, 2)
            self.store.finish_run(
                run_id=run_id,
                status="failed",
                duration_ms=duration_ms,
                total_rows=total_rows,
                nodes_succeeded=len(succeeded_nodes),
                nodes_failed=max(1, len(failed_nodes)),
                summary=f"Orchestrator fault: {exc}",
            )
            self.bus.publish(
                "run_completed",
                {"run_id": run_id, "workspace_id": workspace_id, "env": env, "status": "failed", "duration_ms": duration_ms},
            )
            raise
        finally:
            with self._lock:
                self._cancel_flags.pop(run_id, None)

    def _mark_skipped(self, run_id: str, node: dict[str, Any]) -> None:
        now = utc_now()
        self.store.upsert_node_run(
            {
                "run_id": run_id,
                "node_id": node["id"],
                "node_name": node["name"],
                "node_type": node["node_type"],
                "status": "skipped",
                "started_at": now,
                "finished_at": now,
                "error": "Skipped due to upstream node failure or quality gate block.",
                "logs": "[ORCHESTRATOR] Downstream materialization halted by upstream failure.",
            }
        )
        self.store.update_node(node["id"], {"status": "blocked", "last_run_id": run_id})
        self.bus.publish(
            "node_completed",
            {
                "run_id": run_id,
                "node_id": node["id"],
                "workspace_id": node["workspace_id"],
                "env": node["env"],
                "status": "blocked",
                "rows_out": 0,
                "duration_ms": 0,
            },
        )

    def _execute_single_node(
        self,
        run_id: str,
        node: dict[str, Any],
        all_nodes: list[dict[str, Any]],
        in_edges: list[dict[str, Any]],
        out_edges: list[dict[str, Any]],
        node_map: dict[str, dict[str, Any]],
        params: dict[str, Any],
    ) -> tuple[bool, int]:
        ws_id = node["workspace_id"]
        env = node["env"]
        try:
            retries = max(0, min(5, int(node.get("config", {}).get("retries", 0) or 0)))
        except (TypeError, ValueError):
            retries = 0
        started_at = utc_now()
        t0 = time.perf_counter()

        self.store.update_node(node["id"], {"status": "running", "last_run_id": run_id})
        nr = self.store.upsert_node_run(
            {
                "run_id": run_id,
                "node_id": node["id"],
                "node_name": node["name"],
                "node_type": node["node_type"],
                "status": "running",
                "started_at": started_at,
            }
        )
        self.bus.publish(
            "node_started",
            {"run_id": run_id, "workspace_id": ws_id, "env": env, "node_id": node["id"], "node_name": node["name"]},
        )

        # Compute upstream rows_in & name->table mapping
        upstream_nodes = [node_map[e["source_id"]] for e in in_edges if e["source_id"] in node_map]
        upstream_map = {u["name"]: u["table_name"] for u in upstream_nodes}
        for u in upstream_nodes:
            upstream_map[u["table_name"]] = u["table_name"]
        rows_in = sum(int(u.get("last_row_count", 0)) for u in upstream_nodes)

        old_schema = node.get("schema", [])
        old_rows = int(node.get("last_row_count", 0))
        attempt = 0
        last_err = ""
        logs: list[str] = []
        custom_metrics: dict[str, float] = {}
        quality_report: dict[str, Any] = {}
        schema_diff: dict[str, Any] = {}
        rows_out = 0
        bytes_written = 0
        new_schema = old_schema

        while attempt <= retries:
            attempt += 1
            custom_metrics = {}
            quality_report = {}
            schema_diff = {}
            try:
                ntype = node["node_type"]
                cfg = node.get("config", {})

                if ntype == "ingestion":
                    raw_rows, ing_logs = run_ingestion_node(node, self.store, params=params, clickhouse=self.clickhouse)
                    logs.extend(ing_logs)
                    load_mode = cfg.get("load_mode", "replace")
                    pk = cfg.get("primary_key", "")
                    wres = self.warehouse.write_rows(
                        ws_id, env, node["table_name"], raw_rows, mode=load_mode, primary_key=pk
                    )
                    rows_out = wres["total_rows"]
                    bytes_written = wres["bytes_written"]
                    new_schema = wres["schema"]
                    logs.append(
                        f"[WAREHOUSE:{env}] Materialized '{wres['table_name']}' ({load_mode}) -> {rows_out} rows."
                    )

                elif ntype == "sql":
                    compiled_sql = expand_sql_refs(node.get("code", ""), all_nodes)
                    mat_mode = cfg.get("materialization", "table")
                    unique_key = cfg.get("unique_key", "")
                    sres = self.warehouse.materialize_sql(
                        ws_id, env, node["table_name"], compiled_sql, materialization=mat_mode, unique_key=unique_key
                    )
                    rows_out = sres["total_rows"]
                    bytes_written = sres["bytes_written"]
                    new_schema = sres["schema"]
                    logs.append(
                        f"[SQL:{mat_mode}] Compiled & materialized '{sres['table_name']}' in {sres['sql_ms']}ms ({rows_out} rows)."
                    )

                elif ntype == "python":
                    pres = run_python_transform(
                        node_name=node["name"],
                        code=node.get("code", ""),
                        warehouse_path=self.warehouse.db_path(ws_id, env),
                        upstream_map=upstream_map,
                        params=params,
                        timeout_sec=self.settings.python_timeout_sec,
                    )
                    logs.extend(pres["logs"])
                    custom_metrics.update(pres["metrics"])
                    wres = self.warehouse.write_rows(
                        ws_id, env, node["table_name"], pres["rows"], mode=cfg.get("load_mode", "replace")
                    )
                    rows_out = wres["total_rows"]
                    bytes_written = wres["bytes_written"]
                    new_schema = wres["schema"]
                    logs.append(
                        f"[PYTHON] Executed transform in {pres['duration_ms']}ms -> {rows_out} rows emitted."
                    )

                elif ntype == "quality":
                    if not upstream_nodes:
                        raise ValueError("Quality Gate node requires at least one upstream connected node.")
                    src = upstream_nodes[0]
                    checks = cfg.get("checks", [])
                    q_table = f"{node['table_name']}__quarantine"
                    quality_report = evaluate_quality_checks(
                        warehouse=self.warehouse,
                        workspace_id=ws_id,
                        env=env,
                        target_table=src["table_name"],
                        checks=checks,
                        last_upstream_run_at=src.get("last_run_at"),
                        quarantine_table=q_table,
                    )
                    logs.append(
                        f"[QUALITY] Checked '{src['table_name']}': {quality_report['passed_checks']}/{quality_report['total_checks']} passed."
                    )
                    for cr in quality_report["results"]:
                        logs.append(f"  - [{'PASS' if cr['passed'] else 'FAIL'}] {cr['name']}: {cr['message']}")

                    # Pass through upstream data as a view/table for downstream consumers
                    sres = self.warehouse.materialize_sql(
                        ws_id, env, node["table_name"], f'SELECT * FROM "{src["table_name"]}"', materialization="view"
                    )
                    rows_out = sres["total_rows"]
                    new_schema = sres["schema"]

                    if not quality_report["passed"]:
                        sev = "critical" if quality_report["blocked"] else "warning"
                        self.store.create_alert(
                            workspace_id=ws_id,
                            env=env,
                            severity=sev,
                            category="quality",
                            node_id=node["id"],
                            node_name=node["name"],
                            title=f"Quality Gate breach on {node['name']}",
                            message=f"{quality_report['failed_checks']} of {quality_report['total_checks']} contract checks failed (quarantined: {quality_report['quarantine_count']}).",
                            assigned_agent="AEGIS-03",
                            meta=quality_report,
                        )
                        if quality_report["blocked"]:
                            raise RuntimeError(
                                f"Quality Gate '{node['name']}' BLOCKED downstream flow ({quality_report['failed_checks']} critical checks failed)."
                            )

                elif ntype == "sink":
                    if not upstream_nodes:
                        raise ValueError("Sink node requires an upstream connected node.")
                    src = upstream_nodes[0]
                    fmt = cfg.get("format", "json").lower()
                    rows = self.warehouse.read_all_rows(ws_id, env, src["table_name"])
                    if fmt == "sqlite":
                        target_db = Path(cfg.get("target_db_path") or (self.settings.exports_dir / f"{ws_id}_{env}_export.db")).resolve()
                        protected_meta = self.settings.meta_db_path.resolve()
                        if target_db == protected_meta or (
                            target_db.parent == self.settings.data_dir.resolve()
                            and target_db.name.startswith("warehouse_")
                        ):
                            raise ValueError("SQLite sink cannot overwrite internal Pipe Gremlin metadata or warehouse databases.")
                        target_tbl = sanitize_table_name(cfg.get("target_table") or node["table_name"])
                        bytes_written = self._write_sink_sqlite(target_db, target_tbl, rows)
                        logs.append(f"[SINK:sqlite] Materialized {len(rows)} rows into '{target_db.name}' table '{target_tbl}'.")
                    elif fmt == "webhook":
                        url = (cfg.get("webhook_url") or "").strip()
                        if not url:
                            raise ValueError("Webhook sink requires config.webhook_url")
                        scheme = urlparse(url).scheme.lower()
                        if scheme not in ("http", "https"):
                            raise ValueError(f"Webhook sink only supports http:// and https:// URLs (got '{scheme}').")
                        payload = json.dumps({"table": src["table_name"], "rows": rows}, default=str).encode("utf-8")
                        req = urllib.request.Request(url, data=payload, headers={"Content-Type": "application/json"}, method="POST")
                        with urllib.request.urlopen(req, timeout=12) as resp:
                            code = resp.status
                        bytes_written = len(payload)
                        logs.append(f"[SINK:webhook] Pushed {len(rows)} rows ({bytes_written} bytes) to {url} -> HTTP {code}.")
                    else:
                        export_file = self._write_sink_export(ws_id, env, node["table_name"], fmt, rows)
                        bytes_written = export_file.stat().st_size if export_file.exists() else 0
                        logs.append(f"[SINK:{fmt}] Exported {len(rows)} rows ({bytes_written} bytes) to {export_file.name}.")
                    sres = self.warehouse.materialize_sql(
                        ws_id, env, node["table_name"], f'SELECT * FROM "{src["table_name"]}"', materialization="view"
                    )
                    rows_out = len(rows)
                    new_schema = sres["schema"]
                    custom_metrics["export_bytes"] = float(bytes_written)

                elif ntype == "agent":
                    # Autonomous inline AI enrichment / audit node
                    if upstream_nodes:
                        src = upstream_nodes[0]
                        sres = self.warehouse.materialize_sql(
                            ws_id, env, node["table_name"], f'SELECT * FROM "{src["table_name"]}"', materialization="view"
                        )
                        rows_out = sres["total_rows"]
                        new_schema = sres["schema"]
                    logs.append(f"[AGENT-NODE] Autonomous inspection completed on {rows_out} rows.")

                # Inline node-level data contracts (if attached to any SQL/Python/Ingestion node)
                inline_checks = cfg.get("checks", []) if ntype != "quality" else []
                if inline_checks:
                    last_up_at = upstream_nodes[0].get("last_run_at") if upstream_nodes else None
                    quality_report = evaluate_quality_checks(
                        warehouse=self.warehouse,
                        workspace_id=ws_id,
                        env=env,
                        target_table=node["table_name"],
                        checks=inline_checks,
                        last_upstream_run_at=last_up_at,
                        quarantine_table=f"{node['table_name']}__quarantine",
                    )
                    logs.append(
                        f"[CONTRACT] Checked '{node['table_name']}': {quality_report['passed_checks']}/{quality_report['total_checks']} passed."
                    )
                    for cr in quality_report["results"]:
                        logs.append(f"  - [{'PASS' if cr['passed'] else 'FAIL'}] {cr['name']}: {cr['message']}")
                    if not quality_report["passed"]:
                        self.store.create_alert(
                            workspace_id=ws_id,
                            env=env,
                            severity="critical" if quality_report["blocked"] else "warning",
                            category="quality",
                            node_id=node["id"],
                            node_name=node["name"],
                            title=f"Inline contract breach on {node['name']}",
                            message=f"{quality_report['failed_checks']} of {quality_report['total_checks']} contract checks failed.",
                            assigned_agent="AEGIS-03",
                            meta=quality_report,
                        )
                    if quality_report["blocked"]:
                        raise RuntimeError(f"Inline contract failed on '{node['name']}'.")

                # Compute schema drift
                schema_diff = diff_schemas(old_schema, new_schema)
                if schema_diff.get("has_drift"):
                    logs.append(
                        f"[DRIFT] Schema changed! Added={schema_diff['added']} Removed={schema_diff['removed']} Changed={schema_diff['type_changed']}"
                    )
                    self.store.create_alert(
                        workspace_id=ws_id,
                        env=env,
                        severity="warning",
                        category="drift",
                        node_id=node["id"],
                        node_name=node["name"],
                        title=f"Schema drift detected on {node['name']}",
                        message=f"Added: {schema_diff['added']}, Removed: {schema_diff['removed']}",
                        assigned_agent="PATCH-01",
                        meta=schema_diff,
                    )

                # Volume anomaly detection (>50% sudden drop when previous run had >=20 rows)
                if old_rows >= 20 and rows_out < old_rows * 0.5:
                    self.store.create_alert(
                        workspace_id=ws_id,
                        env=env,
                        severity="warning",
                        category="anomaly",
                        node_id=node["id"],
                        node_name=node["name"],
                        title=f"Row volume drop on {node['name']}",
                        message=f"Row count dropped from {old_rows} to {rows_out} (-{round((1 - rows_out/old_rows)*100, 1)}%).",
                        assigned_agent="AEGIS-03",
                    )

                # Automatic governance PII scan (covers passthrough quality/sink/agent views too!)
                if ntype in ("ingestion", "sql", "python", "quality", "sink", "agent"):
                    gov_cols = scan_node_governance(self.store, self.warehouse, node)
                    pii_count = sum(1 for g in gov_cols if g["classification"] == "PII_HIGH")
                    custom_metrics["pii_columns"] = float(pii_count)

                finished_at = utc_now()
                duration_ms = round((time.perf_counter() - t0) * 1000.0, 2)
                throughput = round((rows_out / max(duration_ms / 1000.0, 0.001)), 1)
                custom_metrics["throughput_rps"] = throughput
                custom_metrics["duration_ms"] = duration_ms
                custom_metrics["rows_out"] = float(rows_out)

                node_status = "warn" if (quality_report and not quality_report.get("passed", True)) else "success"
                self.store.upsert_node_run(
                    {
                        "id": nr["id"],
                        "run_id": run_id,
                        "node_id": node["id"],
                        "node_name": node["name"],
                        "node_type": node["node_type"],
                        "status": node_status,
                        "attempt": attempt,
                        "started_at": started_at,
                        "finished_at": finished_at,
                        "duration_ms": duration_ms,
                        "rows_in": rows_in,
                        "rows_out": rows_out,
                        "bytes_written": bytes_written,
                        "logs": "\n".join(logs),
                        "metrics": custom_metrics,
                        "quality": quality_report,
                        "schema_diff": schema_diff,
                    }
                )
                self.store.update_node(
                    node["id"],
                    {
                        "status": node_status,
                        "last_run_id": run_id,
                        "last_run_at": finished_at,
                        "last_duration_ms": duration_ms,
                        "last_row_count": rows_out,
                        "schema": new_schema,
                        "metrics": custom_metrics,
                    },
                )
                # Refresh in-memory stage snapshot so downstream stages see fresh rows_in, schema & freshness timestamps
                node["last_row_count"] = rows_out
                node["last_run_at"] = finished_at
                node["schema"] = new_schema
                node["status"] = node_status
                for mname, mval in custom_metrics.items():
                    self.store.record_metric(ws_id, env, mname, mval, node_id=node["id"], run_id=run_id)

                for oe in out_edges:
                    self.store.update_edge_telemetry(oe["id"], rows_out, duration_ms, "flowing")
                    self.bus.publish(
                        "edge_flow",
                        {
                            "edge_id": oe["id"],
                            "source_id": oe["source_id"],
                            "target_id": oe["target_id"],
                            "rows": rows_out,
                            "latency_ms": duration_ms,
                        },
                    )

                self.bus.publish(
                    "node_completed",
                    {
                        "run_id": run_id,
                        "workspace_id": ws_id,
                        "env": env,
                        "node_id": node["id"],
                        "node_name": node["name"],
                        "status": node_status,
                        "rows_out": rows_out,
                        "duration_ms": duration_ms,
                        "throughput_rps": throughput,
                    },
                )
                return True, rows_out

            except Exception as exc:
                last_err = str(exc)
                logs.append(f"[ERROR attempt {attempt}/{retries + 1}] {last_err}")
                if attempt <= retries:
                    time.sleep(min(0.5 * attempt, 2.0))

        duration_ms = round((time.perf_counter() - t0) * 1000.0, 2)
        self.store.upsert_node_run(
            {
                "id": nr["id"],
                "run_id": run_id,
                "node_id": node["id"],
                "node_name": node["name"],
                "node_type": node["node_type"],
                "status": "failed",
                "attempt": attempt,
                "started_at": started_at,
                "finished_at": utc_now(),
                "duration_ms": duration_ms,
                "rows_in": rows_in,
                "rows_out": 0,
                "error": last_err,
                "logs": "\n".join(logs),
                "quality": quality_report,
            }
        )
        self.store.update_node(
            node["id"],
            {
                "status": "failed",
                "last_run_id": run_id,
                "last_run_at": utc_now(),
                "last_duration_ms": duration_ms,
            },
        )
        for oe in out_edges:
            self.store.update_edge_telemetry(oe["id"], 0, duration_ms, "error")

        self.store.create_alert(
            workspace_id=ws_id,
            env=env,
            severity="critical",
            category="failure",
            node_id=node["id"],
            node_name=node["name"],
            title=f"Execution failure in {node['name']}",
            message=last_err[:500],
            assigned_agent="PATCH-01",
            meta={"run_id": run_id, "node_type": node["node_type"]},
        )
        self.bus.publish(
            "node_failed",
            {
                "run_id": run_id,
                "workspace_id": ws_id,
                "env": env,
                "node_id": node["id"],
                "node_name": node["name"],
                "error": last_err[:300],
            },
        )
        return False, 0

    def _write_sink_export(
        self, workspace_id: str, env: str, table_name: str, fmt: str, rows: list[dict[str, Any]]
    ) -> Path:
        self.settings.exports_dir.mkdir(parents=True, exist_ok=True)
        ext = "csv" if fmt == "csv" else ("ndjson" if fmt == "ndjson" else "json")
        out_path = self.settings.exports_dir / f"{workspace_id}_{env}_{table_name}.{ext}"
        if fmt == "csv":
            cols = list(rows[0].keys()) if rows else []
            with out_path.open("w", encoding="utf-8", newline="") as f:
                writer = csv.DictWriter(f, fieldnames=cols)
                if cols:
                    writer.writeheader()
                    writer.writerows(rows)
        elif fmt == "ndjson":
            with out_path.open("w", encoding="utf-8") as f:
                for r in rows:
                    f.write(json.dumps(r, default=str) + "\n")
        else:
            out_path.write_text(json.dumps(rows, indent=2, default=str), encoding="utf-8")
        return out_path

    def _write_sink_sqlite(self, db_path: Path, table_name: str, rows: list[dict[str, Any]]) -> int:
        db_path.parent.mkdir(parents=True, exist_ok=True)
        conn = sqlite3.connect(str(db_path), timeout=20.0)
        try:
            cols = list(rows[0].keys()) if rows else ["_empty"]
            qtbl = quote_ident(table_name)
            conn.execute(f"DROP TABLE IF EXISTS {qtbl}")
            col_defs = ", ".join(f"{quote_ident(c)} TEXT" for c in cols)
            conn.execute(f"CREATE TABLE {qtbl} ({col_defs})")
            if rows:
                col_list = ", ".join(quote_ident(c) for c in cols)
                ph = ", ".join("?" for _ in cols)
                conn.executemany(
                    f"INSERT INTO {qtbl} ({col_list}) VALUES ({ph})",
                    [tuple(r.get(c) for c in cols) for r in rows],
                )
            conn.commit()
        finally:
            conn.close()
        return db_path.stat().st_size if db_path.exists() else 0
