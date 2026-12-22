"""Multi-threaded zero-dependency HTTP + SSE API server & application container."""

from __future__ import annotations

import base64
import binascii
import json
import mimetypes
import queue
import re
import sqlite3
import threading
import time
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any
from urllib.parse import parse_qs, unquote, urlparse

mimetypes.add_type("model/gltf-binary", ".glb")
mimetypes.add_type("application/javascript", ".js")

from . import __version__
from .agents import AgentSwarm
from .blueprints import BLUEPRINTS, load_blueprint_into_env
from .config import Settings, load_settings
from .db import MetaStore
from .deployment import (
    _clone_snapshot_for_env,
    _restore_governance,
    compute_graph_diff,
    promote_environment,
    rollback_release,
    snapshot_env,
    validate_snapshot,
)
from .engine import EventBus, ExecutionEngine
from .governance import apply_dynamic_masking, mask_profile_stats, scan_node_governance
from .lineage import build_lineage_graph, compute_blast_radius
from .models import ENVIRONMENTS, detect_cycle, has_permission, new_id, utc_now
from .providers import provider_status
from .scheduler import FactoryScheduler
from .tick_importer import import_tick_snapshot, is_tick_snapshot
from .warehouse import WarehouseManager


class PipeGremlinApp:
    """Full stateful Pipe Gremlin runtime container."""

    def __init__(self, settings: Settings | None = None, bootstrap_default: bool = True) -> None:
        self.settings = settings or load_settings()
        self.store = MetaStore(self.settings.meta_db_path)
        self.warehouse = WarehouseManager(self.settings)
        self.bus = EventBus()
        self.engine = ExecutionEngine(self.settings, self.store, self.warehouse, self.bus)
        self.swarm = AgentSwarm(self.settings, self.store, self.warehouse, self.engine, self.bus)
        self.scheduler = FactoryScheduler(self.store, self.engine, poll_sec=self.settings.scheduler_poll_sec)
        self.started_at = utc_now()
        self.static_dir = Path(__file__).resolve().parent / "static"

        if bootstrap_default:
            self._bootstrap_if_empty()

    def _bootstrap_if_empty(self) -> None:
        if self.store.list_workspaces():
            for ws in self.store.list_workspaces():
                self.swarm.ensure_agents(ws["id"])
            return

        starter = self.store.create_workspace(name="My pipeline", workspace_id="ws_start")
        self.swarm.ensure_agents(starter["id"])
        ws = self.store.create_workspace(
            name="Example · AetherCommerce",
            description="Production revenue, CRM, clickstream & ML fraud detection industrial data foundry.",
            workspace_id="ws_aether",
        )
        load_blueprint_into_env(self.store, ws["id"], "dev", "aether_commerce")
        self.swarm.ensure_agents(ws["id"])

        # Seed a default schedule (disabled by default so user can toggle on demand)
        self.store.create_schedule(
            ws["id"],
            "dev",
            {
                "name": "Near-Real-Time Microbatch (30s)",
                "interval_seconds": 30,
                "cron_expr": "",
                "enabled": False,
            },
        )
        self.store.create_schedule(
            ws["id"],
            "prod",
            {
                "name": "Hourly Executive Refresh",
                "cron_expr": "0 * * * *",
                "interval_seconds": 0,
                "enabled": False,
            },
        )

        # Execute initial materialization in dev so previews, lineage, PII, and metrics are immediately live
        self.engine.execute_factory(
            ws["id"], "dev", trigger_type="manual", triggered_by="bootstrap", async_run=False
        )
        # Promote v1.0.0 to staging & prod so multi-env deployment & diffs work out of the box
        promote_environment(
            self.store, self.engine, ws["id"], "dev", "staging",
            commit_message="Initial v1.0.0 staging release", author="platform-bot",
            role="admin", run_after_deploy=True, version="v1.0.0",
        )
        promote_environment(
            self.store, self.engine, ws["id"], "staging", "prod",
            commit_message="Promote v1.0.0 to production", author="platform-bot",
            role="admin", run_after_deploy=True, version="v1.0.1",
        )
        # Run initial optimizer & sentinel scan so AI swarm has actionable intelligence right away
        self.swarm.run_optimizer_agent(ws["id"], "dev")
        self.swarm.run_sentinel_agent(ws["id"], "dev")

    def start_background_services(self) -> None:
        self.scheduler.start()

    def stop_background_services(self) -> None:
        self.scheduler.stop()


def make_handler(app: PipeGremlinApp) -> type[BaseHTTPRequestHandler]:
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, format: str, *args: Any) -> None:
            # Quiet standard stderr access log unless debugging
            pass

        def _role_actor(self) -> tuple[str, str]:
            role = (self.headers.get("X-PG-Role") or "engineer").strip().lower()
            actor = (self.headers.get("X-PG-Actor") or f"{role}@foundry").strip()
            return role, actor

        def _require(self, permission: str) -> tuple[str, str] | None:
            role, actor = self._role_actor()
            if not has_permission(role, permission):
                self._send_json(
                    {"error": f"Role '{role}' lacks '{permission}' permission."},
                    status=HTTPStatus.FORBIDDEN,
                )
                return None
            return role, actor

        def _trusted_request(self, check_origin: bool = True) -> bool:
            """Stop other websites from using this server through the user's browser."""
            allowed = app.settings.allowed_origins
            proxy_hosts = {urlparse(o).netloc for o in allowed}
            host = (self.headers.get("Host") or "").strip().lower()
            bound = str(self.server.server_address[0])
            # A loopback server reached under another name means DNS rebinding.
            ok = (
                not bound.startswith("127.")
                or host in proxy_hosts
                or urlparse(f"//{host}").hostname in {"localhost", "127.0.0.1", bound}
            )
            origin = (self.headers.get("Origin") or "").lower()
            if ok and check_origin and origin:
                # This server only speaks HTTP. An HTTPS origin means a proxy, which must be listed.
                ok = origin in allowed or (host not in proxy_hosts and origin == f"http://{host}")
            if not ok:
                self._send_json({"error": "Use the pipeline editor on this server."}, status=HTTPStatus.FORBIDDEN)
            return ok

        def _is_safe_segment(self, seg: str) -> bool:
            return bool(seg) and seg not in (".", "..") and "/" not in seg and "\\" not in seg

        def _parse_int(self, val: Any, default: int, lo: int, hi: int) -> int:
            try:
                num = int(val)
            except (TypeError, ValueError) as exc:
                raise ValueError(f"Expected integer parameter, got {val!r}.") from exc
            return max(lo, min(num, hi))

        def _read_json(self) -> Any:
            raw_len = self.headers.get("Content-Length") or "0"
            try:
                length = int(raw_len)
            except ValueError as exc:
                raise ValueError("Invalid Content-Length header.") from exc
            if length < 0:
                raise ValueError("Negative Content-Length header.")
            if length == 0:
                return {}
            raw = self.rfile.read(length)
            try:
                return json.loads(raw.decode("utf-8"))
            except json.JSONDecodeError as exc:
                raise ValueError("Malformed JSON request body.") from exc

        def _send_json(self, data: Any, status: int = 200) -> None:
            body = json.dumps(data, default=str).encode("utf-8")
            self.send_response(status)
            self.send_header("Content-Type", "application/json; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            if self._is_webhook():
                self.send_header("Access-Control-Allow-Origin", "*")
            self.end_headers()
            self.wfile.write(body)

        def _send_file(self, path: Path, download: bool = False) -> None:
            if not path.exists() or not path.is_file():
                self._send_json({"error": "File not found"}, status=404)
                return
            mime, _ = mimetypes.guess_type(str(path))
            content = path.read_bytes()
            self.send_response(200)
            self.send_header("Content-Type", mime or "application/octet-stream")
            self.send_header("Content-Length", str(len(content)))
            self.send_header("Cache-Control", "no-cache")
            if download:
                self.send_header("Content-Disposition", f'attachment; filename="{path.name}"')
            self.end_headers()
            self.wfile.write(content)

        def _is_webhook(self) -> bool:
            """Webhooks come from other systems and sites, so they are the one open route."""
            return urlparse(self.path).path.startswith("/api/webhooks/")

        def do_OPTIONS(self) -> None:
            self.send_response(204 if self._is_webhook() else 403)
            if self._is_webhook():
                self.send_header("Access-Control-Allow-Origin", "*")
                self.send_header("Access-Control-Allow-Methods", "POST")
                self.send_header("Access-Control-Allow-Headers", "Content-Type")
            self.send_header("Content-Length", "0")
            self.end_headers()

        def do_GET(self) -> None:
            parsed = urlparse(self.path)
            path = unquote(parsed.path)
            qs = {k: v[0] for k, v in parse_qs(parsed.query).items()}

            try:
                if not self._trusted_request(check_origin=False):
                    return
                if path == "/" or path == "/index.html":
                    self._send_file(app.static_dir / "index.html")
                    return
                if path.startswith("/static/"):
                    rel = path[len("/static/"):]
                    target = (app.static_dir / rel).resolve()
                    if target.is_relative_to(app.static_dir.resolve()):
                        self._send_file(target)
                    else:
                        self._send_json({"error": "Forbidden"}, status=403)
                    return

                if path == "/api/events":
                    self._handle_sse()
                    return

                if path == "/api/health":
                    self._send_json(
                        {
                            "status": "ok",
                            "version": __version__,
                            "started_at": app.started_at,
                            "llm_configured": any(p["configured"] for p in provider_status(app.settings).values()),
                            "workspaces_count": len(app.store.list_workspaces()),
                        }
                    )
                    return

                if path == "/api/blueprints":
                    bps = [
                        {
                            "id": b["id"],
                            "name": b["name"],
                            "description": b["description"],
                            "nodes_count": len(b["nodes"]),
                            "edges_count": len(b["edges"]),
                        }
                        for b in BLUEPRINTS.values()
                    ]
                    self._send_json({"blueprints": bps})
                    return

                if path == "/api/workspaces":
                    self._send_json({"workspaces": app.store.list_workspaces()})
                    return

                if path == "/api/exports":
                    files = []
                    if app.settings.exports_dir.exists():
                        for p in sorted(app.settings.exports_dir.iterdir(), key=lambda x: x.stat().st_mtime, reverse=True):
                            if p.is_file():
                                files.append({"name": p.name, "size_bytes": p.stat().st_size, "url": f"/api/exports/{p.name}"})
                    self._send_json({"exports": files})
                    return

                if path.startswith("/api/exports/"):
                    fname = Path(path[len("/api/exports/"):]).name
                    self._send_file(app.settings.exports_dir / fname, download=True)
                    return

                parts = [p for p in path.strip("/").split("/") if p]

                # /api/workspaces/<ws>/...
                if len(parts) >= 4 and parts[0] == "api" and parts[1] == "workspaces":
                    ws_id = parts[2]
                    if not self._is_safe_segment(ws_id):
                        self._send_json({"error": "Invalid workspace identifier."}, status=400)
                        return
                    sub = parts[3]
                    env = qs.get("env", "dev")
                    if env not in ENVIRONMENTS:
                        self._send_json({"error": f"Invalid environment '{env}'."}, status=400)
                        return

                    if sub == "graph":
                        ws = app.store.get_workspace(ws_id)
                        if not ws:
                            self._send_json({"error": "Workspace not found"}, status=404)
                            return
                        nodes = app.store.list_nodes(ws_id, env)
                        edges = app.store.list_edges(ws_id, env)
                        agents = app.swarm.ensure_agents(ws_id)
                        runs = app.store.list_runs(ws_id, env, limit=8)
                        alerts = app.store.list_alerts(ws_id, env, limit=25)
                        open_alerts = sum(1 for a in alerts if a["status"] == "open")
                        schedules = app.store.list_schedules(ws_id, env)
                        self._send_json(
                            {
                                "workspace": ws,
                                "env": env,
                                "nodes": nodes,
                                "edges": edges,
                                "agents": agents,
                                "recent_runs": runs,
                                "open_alerts": open_alerts,
                                "schedules": schedules,
                            }
                        )
                        return

                    if sub == "runs":
                        limit = self._parse_int(qs.get("limit", "40"), 40, 1, 200)
                        self._send_json({"runs": app.store.list_runs(ws_id, env, limit=limit)})
                        return

                    if sub == "schedules":
                        self._send_json({"schedules": app.store.list_schedules(ws_id, env)})
                        return

                    if sub == "tables":
                        self._send_json({"tables": app.warehouse.list_tables(ws_id, env)})
                        return

                    if sub == "lineage":
                        nodes = app.store.list_nodes(ws_id, env)
                        edges = app.store.list_edges(ws_id, env)
                        if len(parts) == 5 and parts[4] == "blast-radius":
                            nid = qs.get("node_id", "")
                            col = qs.get("column") or None
                            self._send_json(compute_blast_radius(nodes, edges, nid, col))
                            return
                        self._send_json(build_lineage_graph(nodes, edges))
                        return

                    if sub == "observability":
                        runs = app.store.list_runs(ws_id, env, limit=30)
                        nodes = app.store.list_nodes(ws_id, env)
                        alerts = app.store.list_alerts(ws_id, env, limit=60)
                        dur_ts = app.store.query_metrics(ws_id, env, metric_name="run_duration_ms", limit=50)
                        rows_ts = app.store.query_metrics(ws_id, env, metric_name="run_total_rows", limit=50)
                        thr_ts = app.store.query_metrics(ws_id, env, metric_name="throughput_rps", limit=80)
                        total_runs = len(runs)
                        ok_runs = sum(1 for r in runs if r["status"] == "success")
                        avg_dur = round(sum(r["duration_ms"] for r in runs) / max(total_runs, 1), 1)
                        total_rows = sum(n["last_row_count"] for n in nodes)
                        healthy_nodes = sum(1 for n in nodes if n["status"] in ("success", "idle"))
                        logs_flat = []
                        for r in runs[:8]:
                            for nr in r.get("node_runs", []):
                                if nr["logs"] or nr["error"]:
                                    logs_flat.append(
                                        {
                                            "run_id": r["id"],
                                            "node_id": nr["node_id"],
                                            "node_name": nr["node_name"],
                                            "status": nr["status"],
                                            "duration_ms": nr["duration_ms"],
                                            "ts": nr["finished_at"] or nr["started_at"],
                                            "logs": nr["logs"],
                                            "error": nr["error"],
                                        }
                                    )
                        self._send_json(
                            {
                                "kpis": {
                                    "success_rate_pct": round((ok_runs / max(total_runs, 1)) * 100.0, 1),
                                    "avg_run_duration_ms": avg_dur,
                                    "total_materialized_rows": total_rows,
                                    "healthy_nodes": healthy_nodes,
                                    "total_nodes": len(nodes),
                                    "open_alerts": sum(1 for a in alerts if a["status"] == "open"),
                                    "runs_recorded": total_runs,
                                },
                                "series": {
                                    "run_duration_ms": dur_ts,
                                    "run_total_rows": rows_ts,
                                    "throughput_rps": thr_ts,
                                },
                                "alerts": alerts,
                                "logs": logs_flat[:100],
                                "node_health": [
                                    {
                                        "id": n["id"],
                                        "name": n["name"],
                                        "node_type": n["node_type"],
                                        "layer": n["layer"],
                                        "status": n["status"],
                                        "last_duration_ms": n["last_duration_ms"],
                                        "last_row_count": n["last_row_count"],
                                        "last_run_at": n["last_run_at"],
                                        "throughput_rps": n.get("metrics", {}).get("throughput_rps", 0),
                                    }
                                    for n in nodes
                                ],
                            }
                        )
                        return

                    if sub == "governance":
                        nodes = app.store.list_nodes(ws_id, env)
                        cols = app.store.list_governance_columns(ws_id, env)
                        audit = app.store.list_audit(ws_id, limit=100)
                        self._send_json(
                            {
                                "env": env,
                                "catalog": [
                                    {
                                        "id": n["id"],
                                        "name": n["name"],
                                        "table_name": n["table_name"],
                                        "node_type": n["node_type"],
                                        "layer": n["layer"],
                                        "owner": n["owner"],
                                        "description": n["description"],
                                        "tags": n["tags"],
                                        "row_count": n["last_row_count"],
                                        "last_run_at": n["last_run_at"],
                                        "status": n["status"],
                                        "pii_count": sum(1 for c in cols if c["node_id"] == n["id"] and c["classification"] == "PII_HIGH"),
                                    }
                                    for n in nodes
                                ],
                                "columns": cols,
                                "audit_log": audit,
                            }
                        )
                        return

                    if sub == "deployments":
                        src_env = qs.get("source_env", "dev")
                        tgt_env = qs.get("target_env", "staging")
                        if src_env not in ENVIRONMENTS or tgt_env not in ENVIRONMENTS:
                            self._send_json({"error": "Invalid source_env or target_env."}, status=400)
                            return
                        src_snap = snapshot_env(app.store, ws_id, src_env)
                        tgt_snap = snapshot_env(app.store, ws_id, tgt_env)
                        self._send_json(
                            {
                                "source_env": src_env,
                                "target_env": tgt_env,
                                "diff": compute_graph_diff(src_snap, tgt_snap),
                                "validation": validate_snapshot(src_snap),
                                "releases": app.store.list_releases(ws_id, limit=40),
                                "env_counts": {
                                    e: len(app.store.list_nodes(ws_id, e)) for e in ENVIRONMENTS
                                },
                            }
                        )
                        return

                    if sub == "agents":
                        if not app.store.get_workspace(ws_id):
                            self._send_json({"error": "Workspace not found"}, status=404)
                            return
                        self._send_json(
                            {
                                "agents": app.swarm.ensure_agents(ws_id),
                                "providers": provider_status(app.settings),
                                "actions": app.store.list_agent_actions(ws_id, env, limit=60),
                                "llm_configured": any(p["configured"] for p in provider_status(app.settings).values()),
                            }
                        )
                        return

                    if sub == "export":
                        snap = snapshot_env(app.store, ws_id, env)
                        self._send_json({"format": "pipe-gremlin-blueprint/v1", "workspace_id": ws_id, **snap})
                        return

                    if sub == "files":
                        ws_files_dir = (app.settings.files_dir / ws_id).resolve()
                        if not ws_files_dir.is_relative_to(app.settings.files_dir.resolve()):
                            self._send_json({"error": "Forbidden workspace path"}, status=403)
                            return
                        files = []
                        if ws_files_dir.exists() and ws_files_dir.is_dir():
                            for p in sorted(ws_files_dir.iterdir(), key=lambda x: x.stat().st_mtime, reverse=True):
                                if p.is_file():
                                    files.append(
                                        {
                                            "name": p.name,
                                            "path": str(p.resolve()),
                                            "size_bytes": p.stat().st_size,
                                            "ext": p.suffix.lower(),
                                        }
                                    )
                        self._send_json({"files": files})
                        return

                # /api/nodes/<id>/...
                if len(parts) >= 4 and parts[0] == "api" and parts[1] == "nodes":
                    nid = parts[2]
                    sub = parts[3]
                    node = app.store.get_node(nid)
                    if not node:
                        self._send_json({"error": "Node not found"}, status=404)
                        return
                    if sub == "preview":
                        role, _ = self._role_actor()
                        limit = self._parse_int(qs.get("limit", "100"), 100, 1, 500)
                        offset = self._parse_int(qs.get("offset", "0"), 0, 0, 1000000)
                        search = qs.get("search", "")
                        sort_by = qs.get("sort_by", "")
                        sort_dir = qs.get("sort_dir", "asc")
                        allowed_tables = {node["table_name"], f"{node['table_name']}__quarantine"}
                        req_tbl = qs.get("table") or node["table_name"]
                        if req_tbl not in allowed_tables:
                            self._send_json({"error": f"Table '{req_tbl}' is not owned by node '{node['name']}'."}, status=403)
                            return
                        data = app.warehouse.read_table(
                            node["workspace_id"], node["env"], req_tbl,
                            limit=limit, offset=offset, search=search, sort_by=sort_by, sort_dir=sort_dir,
                        )
                        mask_node_id = node["id"] if req_tbl == node["table_name"] else None
                        masked_rows, masked_cols = apply_dynamic_masking(
                            app.store, node["workspace_id"], node["env"], role, data["columns"], data["rows"], node_id=mask_node_id
                        )
                        data["rows"] = masked_rows
                        data["masked_columns"] = masked_cols
                        data["role"] = role
                        self._send_json(data)
                        return
                    if sub == "profile":
                        role, _ = self._role_actor()
                        prof = app.warehouse.profile_table(node["workspace_id"], node["env"], node["table_name"])
                        self._send_json(
                            mask_profile_stats(app.store, node["workspace_id"], node["env"], role, prof, node_id=node["id"])
                        )
                        return
                    if sub == "runs":
                        self._send_json({"node_runs": app.store.list_node_runs_for_node(nid, limit=25)})
                        return

                # /api/edges/<id>/wiretap
                if len(parts) == 4 and parts[0] == "api" and parts[1] == "edges" and parts[3] == "wiretap":
                    edge = app.store.get_edge(parts[2])
                    if not edge:
                        self._send_json({"error": "Edge not found"}, status=404)
                        return
                    src = app.store.get_node(edge["source_id"])
                    tgt = app.store.get_node(edge["target_id"])
                    role, _ = self._role_actor()
                    preview = (
                        app.warehouse.read_table(src["workspace_id"], src["env"], src["table_name"], limit=20)
                        if src
                        else {"columns": [], "rows": [], "total_rows": 0}
                    )
                    masked_rows, masked_cols = apply_dynamic_masking(
                        app.store, edge["workspace_id"], edge["env"], role, preview["columns"], preview["rows"],
                        node_id=src["id"] if src else None,
                    )
                    self._send_json(
                        {
                            "edge": edge,
                            "source": src,
                            "target": tgt,
                            "sample": {**preview, "rows": masked_rows, "masked_columns": masked_cols},
                        }
                    )
                    return

                # /api/runs/<id>
                if len(parts) == 3 and parts[0] == "api" and parts[1] == "runs":
                    run = app.store.get_run(parts[2])
                    if not run:
                        self._send_json({"error": "Run not found"}, status=404)
                        return
                    self._send_json(run)
                    return

                self._send_json({"error": f"Unknown endpoint: {path}"}, status=404)
            except ValueError as exc:
                self._send_json({"error": str(exc)}, status=400)
            except Exception as exc:
                self._send_json({"error": str(exc)}, status=500)

        def _seed_sql(self, source: dict, target: dict) -> dict:
            if target["node_type"] == "sql" and not target["code"].strip():
                code = "SELECT * FROM {{ ref('" + source["table_name"] + "') }}"
                return app.store.update_node(target["id"], {"code": code})
            return target

        def do_POST(self) -> None:
            parsed = urlparse(self.path)
            path = unquote(parsed.path)
            qs = {k: v[0] for k, v in parse_qs(parsed.query).items()}
            parts = [p for p in path.strip("/").split("/") if p]

            try:
                body = self._read_json()
                if not self._is_webhook() and not self._trusted_request():
                    return

                # Webhook ingestion endpoint (accepts JSON object or array)
                if self._is_webhook() and len(parts) == 3:
                    nid = parts[2]
                    node = app.store.get_node(nid)
                    if not node:
                        self._send_json({"error": "Webhook target node not found"}, status=404)
                        return
                    rec = app.store.enqueue_webhook(node["workspace_id"], node["env"], nid, body)
                    run_res = None
                    trigger_flag = qs.get("trigger") in ("1", "true", "yes") or (
                        isinstance(body, dict) and bool(body.get("_trigger"))
                    )
                    if trigger_flag:
                        run_res = app.engine.execute_factory(
                            node["workspace_id"], node["env"], trigger_type="webhook",
                            triggered_by=f"webhook:{node['name']}", target_node_ids=[nid], scope="downstream", async_run=False,
                        )
                    self._send_json({"accepted": True, "webhook": rec, "run": run_res}, status=202)
                    return

                if not isinstance(body, dict):
                    self._send_json({"error": "Request body must be a JSON object."}, status=400)
                    return

                if path == "/api/workspaces":
                    auth = self._require("edit")
                    if not auth:
                        return
                    ws = app.store.create_workspace(body.get("name") or "New Data Foundry", body.get("description", ""))
                    bp = body.get("blueprint_id")
                    if bp and bp in BLUEPRINTS:
                        load_blueprint_into_env(app.store, ws["id"], "dev", bp)
                        if body.get("run", True):
                            app.engine.execute_factory(ws["id"], "dev", trigger_type="manual", triggered_by=auth[1])
                    app.swarm.ensure_agents(ws["id"])
                    self._send_json(ws, status=201)
                    return

                # /api/workspaces/<ws>/...
                if len(parts) >= 4 and parts[0] == "api" and parts[1] == "workspaces":
                    ws_id = parts[2]
                    if not self._is_safe_segment(ws_id):
                        self._send_json({"error": "Invalid workspace identifier."}, status=400)
                        return
                    sub = parts[3]
                    env = body.get("env") or qs.get("env") or "dev"
                    if env not in ENVIRONMENTS:
                        self._send_json({"error": f"Invalid environment '{env}'."}, status=400)
                        return

                    if sub == "nodes":
                        auth = self._require("edit")
                        if not auth:
                            return
                        with app.store.tx():
                            node = app.store.create_node(ws_id, env, body)
                            if body.get("input_id"):
                                source = app.store.get_node(body["input_id"])
                                if not source or source["workspace_id"] != ws_id or source["env"] != env or source["id"] == node["id"]:
                                    raise ValueError("Choose an input from the same pipeline and environment.")
                                app.store.create_edge(ws_id, env, {"source_id": source["id"], "target_id": node["id"]})
                                node = self._seed_sql(source, node)
                        app.store.add_audit(ws_id, env, auth[1], auth[0], "node.create", "node", node["id"], f"Created {node['node_type']} node '{node['name']}'")
                        app.bus.publish("graph_updated", {"workspace_id": ws_id, "env": env})
                        self._send_json(node, status=201)
                        return

                    if sub == "edges":
                        auth = self._require("edit")
                        if not auth:
                            return
                        src_id = body.get("source_id")
                        tgt_id = body.get("target_id")
                        if not src_id or not tgt_id:
                            self._send_json({"error": "Both 'source_id' and 'target_id' are required."}, status=400)
                            return
                        nodes = app.store.list_nodes(ws_id, env)
                        node_ids = {n["id"] for n in nodes}
                        if src_id not in node_ids or tgt_id not in node_ids:
                            self._send_json({"error": "Source and target nodes must exist in this workspace environment."}, status=400)
                            return
                        edges = app.store.list_edges(ws_id, env)
                        if src_id == tgt_id:
                            self._send_json({"error": "Cannot connect a node to itself."}, status=400)
                            return
                        test_edges = edges + [{"source_id": src_id, "target_id": tgt_id}]
                        cyc = detect_cycle(nodes, test_edges)
                        if cyc:
                            self._send_json({"error": f"Connection would create a cycle: {' -> '.join(cyc)}"}, status=400)
                            return
                        with app.store.tx():
                            edge = app.store.create_edge(ws_id, env, body)
                            if not any(e["target_id"] == tgt_id for e in edges):
                                self._seed_sql(app.store.get_node(src_id), app.store.get_node(tgt_id))
                        app.store.add_audit(ws_id, env, auth[1], auth[0], "edge.create", "edge", edge["id"], f"Wired conduit {edge['source_id']} -> {edge['target_id']}")
                        app.bus.publish("graph_updated", {"workspace_id": ws_id, "env": env})
                        self._send_json(edge, status=201)
                        return

                    if sub == "run":
                        auth = self._require("run")
                        if not auth:
                            return
                        run = app.engine.execute_factory(
                            workspace_id=ws_id,
                            env=env,
                            trigger_type=body.get("trigger_type", "manual"),
                            triggered_by=auth[1],
                            target_node_ids=body.get("target_node_ids"),
                            scope=body.get("scope", "all"),
                            params=body.get("params"),
                            async_run=bool(body.get("async", False)),
                        )
                        app.store.add_audit(ws_id, env, auth[1], auth[0], "run.trigger", "run", run["id"], f"Triggered {body.get('scope', 'all')} run in {env}")
                        self._send_json(run)
                        return

                    if sub == "backfill":
                        auth = self._require("run")
                        if not auth:
                            return
                        dates = body.get("dates") or []
                        if not dates:
                            self._send_json({"error": "Provide a non-empty 'dates' list for backfill."}, status=400)
                            return
                        runs = []
                        for d in dates[:14]:
                            r = app.engine.execute_factory(
                                workspace_id=ws_id,
                                env=env,
                                trigger_type="backfill",
                                triggered_by=auth[1],
                                target_node_ids=body.get("target_node_ids"),
                                scope=body.get("scope", "all"),
                                params={"partition_date": d},
                                async_run=False,
                            )
                            runs.append(r)
                        self._send_json({"backfill_runs": runs, "count": len(runs)})
                        return

                    if sub == "schedules":
                        auth = self._require("edit")
                        if not auth:
                            return
                        sch = app.store.create_schedule(ws_id, env, body)
                        app.store.add_audit(ws_id, env, auth[1], auth[0], "schedule.create", "schedule", sch["id"], f"Created schedule '{sch['name']}'")
                        self._send_json(sch, status=201)
                        return

                    if sub == "sql" and len(parts) == 5 and parts[4] == "query":
                        auth = self._require("query")
                        if not auth:
                            return
                        role, actor = auth
                        sql = body.get("sql", "")
                        limit = self._parse_int(body.get("limit", 200), 200, 1, 1000)
                        captured_masked: list[str] = []

                        def _mask(cols: list[str], rows: list[dict[str, Any]]) -> list[dict[str, Any]]:
                            masked, mcols = apply_dynamic_masking(app.store, ws_id, env, role, cols, rows)
                            captured_masked[:] = mcols
                            return masked

                        res = app.warehouse.execute_query(
                            ws_id, env, sql, limit=limit, allow_write=has_permission(role, "edit"), mask_fn=_mask
                        )
                        res["masked_columns"] = captured_masked
                        res["role"] = role
                        self._send_json(res)
                        return

                    if sub == "governance" and len(parts) == 5 and parts[4] == "scan":
                        auth = self._require("run")
                        if not auth:
                            return
                        nodes = app.store.list_nodes(ws_id, env)
                        total = 0
                        for n in nodes:
                            if n["node_type"] in ("ingestion", "sql", "python", "quality", "sink", "agent"):
                                total += len(scan_node_governance(app.store, app.warehouse, n))
                        self._send_json({"scanned_columns": total})
                        return

                    if sub == "blueprints" and len(parts) == 5 and parts[4] == "load":
                        auth = self._require("edit")
                        if not auth:
                            return
                        bp_id = body.get("blueprint_id", "aether_commerce")
                        info = load_blueprint_into_env(app.store, ws_id, env, bp_id)
                        run_res = None
                        if body.get("run", True):
                            run_res = app.engine.execute_factory(ws_id, env, trigger_type="manual", triggered_by=auth[1])
                        app.store.add_audit(ws_id, env, auth[1], auth[0], "blueprint.load", "workspace", ws_id, f"Loaded blueprint '{bp_id}' into {env}")
                        app.bus.publish("graph_updated", {"workspace_id": ws_id, "env": env})
                        self._send_json({**info, "run": run_res})
                        return

                    if sub == "files" and len(parts) == 5 and parts[4] == "upload":
                        auth = self._require("edit")
                        if not auth:
                            return
                        fname = Path(str(body.get("filename") or "dataset.csv")).name
                        safe_fname = "".join(c if c.isalnum() or c in (".", "-", "_") else "_" for c in fname) or "dataset.csv"
                        if safe_fname in (".", "..") or safe_fname.startswith("."):
                            safe_fname = f"upload_{safe_fname.lstrip('.') or 'dataset.csv'}"
                        ws_files_dir = (app.settings.files_dir / ws_id).resolve()
                        if not ws_files_dir.is_relative_to(app.settings.files_dir.resolve()):
                            self._send_json({"error": "Forbidden workspace path"}, status=403)
                            return
                        ws_files_dir.mkdir(parents=True, exist_ok=True)
                        dest = (ws_files_dir / safe_fname).resolve()
                        if not dest.is_relative_to(ws_files_dir):
                            self._send_json({"error": "Invalid filename"}, status=400)
                            return

                        if body.get("content_base64"):
                            try:
                                raw_bytes = base64.b64decode(body["content_base64"], validate=True)
                            except (binascii.Error, ValueError) as exc:
                                self._send_json({"error": f"Invalid base64 payload: {exc}"}, status=400)
                                return
                            dest.write_bytes(raw_bytes)
                        else:
                            dest.write_text(str(body.get("content_text") or ""), encoding="utf-8")

                        # Auto-detect `tick` DiscoveryResult snapshot.json dropped onto the 3D floor!
                        if body.get("create_node", False) and dest.suffix.lower() == ".json":
                            try:
                                parsed_json = json.loads(dest.read_text(encoding="utf-8"))
                            except Exception:
                                parsed_json = None
                            if is_tick_snapshot(parsed_json):
                                tick_res = import_tick_snapshot(
                                    store=app.store,
                                    engine=app.engine,
                                    workspace_id=ws_id,
                                    env=env,
                                    snapshot=parsed_json,
                                    max_tables=self._parse_int(body.get("max_tables", 12), 12, 1, 50),
                                    auto_run=bool(body.get("auto_run", True)),
                                    actor=auth[1],
                                    role=auth[0],
                                )
                                app.swarm.ensure_agents(ws_id)
                                app.bus.publish("graph_updated", {"workspace_id": ws_id, "env": env})
                                self._send_json(
                                    {
                                        "tick_imported": True,
                                        "file": {"name": safe_fname, "path": str(dest.resolve()), "size_bytes": dest.stat().st_size, "ext": ".json"},
                                        **tick_res,
                                    },
                                    status=201,
                                )
                                return

                        created_node = None
                        run_res = None
                        if body.get("create_node", False):
                            ext = dest.suffix.lower()
                            is_sqlite = ext in (".db", ".sqlite", ".sqlite3")
                            node_cfg: dict[str, Any] = {"file_path": str(dest.resolve()), "load_mode": "replace"}
                            subtype = "sqlite" if is_sqlite else "file"
                            if is_sqlite:
                                node_cfg["db_path"] = str(dest.resolve())
                                conn = sqlite3.connect(f"{dest.resolve().as_uri()}?mode=ro", uri=True)
                                try:
                                    trow = conn.execute(
                                        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' LIMIT 1"
                                    ).fetchone()
                                    if trow:
                                        node_cfg["source_table"] = trow[0]
                                finally:
                                    conn.close()
                            stem = dest.stem
                            created_node = app.store.create_node(
                                ws_id,
                                env,
                                {
                                    "name": f"src_{stem}",
                                    "node_type": "ingestion",
                                    "subtype": subtype,
                                    "layer": "bronze",
                                    "owner": auth[1],
                                    "description": f"Real {subtype.upper()} data source: {safe_fname}",
                                    "tags": ["real-data", subtype],
                                    "config": node_cfg,
                                    "x": float(body.get("x", 180)),
                                    "y": float(body.get("y", 220)),
                                },
                            )
                            if body.get("auto_run", True):
                                run_res = app.engine.execute_factory(
                                    ws_id, env, trigger_type="manual", triggered_by=auth[1],
                                    target_node_ids=[created_node["id"]], scope="single", async_run=False,
                                )
                            app.bus.publish("graph_updated", {"workspace_id": ws_id, "env": env})

                        app.store.add_audit(ws_id, env, auth[1], auth[0], "file.upload", "file", safe_fname, f"Uploaded dataset '{safe_fname}' ({dest.stat().st_size} bytes)")
                        self._send_json(
                            {
                                "file": {
                                    "name": safe_fname,
                                    "path": str(dest.resolve()),
                                    "size_bytes": dest.stat().st_size,
                                    "ext": dest.suffix.lower(),
                                },
                                "node": created_node,
                                "run": run_res,
                            },
                            status=201,
                        )
                        return

                    if parts[3:] == ["connectors", "clickhouse-tables"]:
                        if not self._require("edit"):
                            return
                        if not app.store.get_workspace(ws_id):
                            raise ValueError("Workspace not found.")
                        tables = app.engine.clickhouse.query(ws_id, body, discover=True, password=body.get("password"))
                        self._send_json({"tables": [{"name": t["name"]} for t in tables]})
                        return

                    if sub == "connectors" and len(parts) == 5 and parts[4] == "sqlite-tables":
                        auth = self._require("edit")
                        if not auth:
                            return
                        db_path = Path((body.get("db_path") or "").strip())
                        if not db_path.exists() or not db_path.is_file():
                            self._send_json({"error": f"SQLite file not found: {db_path}"}, status=404)
                            return
                        conn = sqlite3.connect(f"{db_path.resolve().as_uri()}?mode=ro", uri=True)
                        try:
                            rows = conn.execute(
                                "SELECT name, type FROM sqlite_master WHERE type IN ('table','view') AND name NOT LIKE 'sqlite_%' ORDER BY name"
                            ).fetchall()
                            tables = [{"name": r[0], "type": r[1]} for r in rows]
                        finally:
                            conn.close()
                        self._send_json({"db_path": str(db_path.resolve()), "tables": tables})
                        return

                    if sub == "import-tick":
                        auth = self._require("edit")
                        if not auth:
                            return
                        snap = body.get("snapshot") if isinstance(body.get("snapshot"), dict) else body
                        if not is_tick_snapshot(snap):
                            self._send_json({"error": "Invalid tick snapshot.json payload (missing overview.dialect or tables)."}, status=400)
                            return
                        target_ws_id = ws_id
                        created_ws = None
                        if body.get("create_workspace"):
                            db_label = snap.get("overview", {}).get("database_name") or "tick_source"
                            dialect_label = snap.get("overview", {}).get("dialect") or "db"
                            ws_name = body.get("workspace_name") or f"tick: {db_label} ({dialect_label})"
                            created_ws = app.store.create_workspace(
                                name=ws_name,
                                description=f"Imported from tick snapshot ({dialect_label}: {db_label})",
                            )
                            target_ws_id = created_ws["id"]
                            app.swarm.ensure_agents(target_ws_id)

                        res = import_tick_snapshot(
                            store=app.store,
                            engine=app.engine,
                            workspace_id=target_ws_id,
                            env=env,
                            snapshot=snap,
                            max_tables=self._parse_int(body.get("max_tables", 12), 12, 1, 50),
                            auto_run=bool(body.get("auto_run", True)),
                            actor=auth[1],
                            role=auth[0],
                        )
                        app.bus.publish("graph_updated", {"workspace_id": target_ws_id, "env": env})
                        self._send_json({"tick_imported": True, "workspace": created_ws, **res}, status=201)
                        return

                    if sub == "import":
                        auth = self._require("edit")
                        if not auth:
                            return
                        nodes = body.get("nodes") or []
                        edges = body.get("edges") or []
                        cyc = detect_cycle(nodes, edges)
                        if cyc:
                            self._send_json({"error": f"Imported blueprint contains cycle: {' -> '.join(cyc)}"}, status=400)
                            return
                        cloned_nodes, cloned_edges, cloned_gov = _clone_snapshot_for_env(
                            {"nodes": nodes, "edges": edges, "governance_columns": body.get("governance_columns") or []},
                            env,
                        )
                        app.store.replace_env_graph(ws_id, env, cloned_nodes, cloned_edges)
                        _restore_governance(app.store, ws_id, env, cloned_gov)
                        app.bus.publish("graph_updated", {"workspace_id": ws_id, "env": env})
                        self._send_json({"imported_nodes": len(cloned_nodes), "imported_edges": len(cloned_edges)})
                        return

                    if sub == "deployments":
                        if len(parts) == 5 and parts[4] == "promote":
                            auth = self._require("promote")
                            if not auth:
                                return
                            src_env = body.get("source_env", "dev")
                            tgt_env = body.get("target_env", "staging")
                            if src_env not in ENVIRONMENTS or tgt_env not in ENVIRONMENTS:
                                self._send_json({"error": "Invalid source_env or target_env."}, status=400)
                                return
                            res = promote_environment(
                                app.store,
                                app.engine,
                                ws_id,
                                source_env=src_env,
                                target_env=tgt_env,
                                commit_message=body.get("commit_message", ""),
                                author=auth[1],
                                role=auth[0],
                                run_after_deploy=bool(body.get("run_after_deploy", True)),
                                version=body.get("version"),
                            )
                            if res.get("ok"):
                                app.bus.publish("graph_updated", {"workspace_id": ws_id, "env": tgt_env})
                            self._send_json(res, status=200 if res.get("ok") else 400)
                            return
                        if len(parts) == 6 and parts[5] == "rollback":
                            auth = self._require("deploy")
                            if not auth:
                                return
                            res = rollback_release(
                                app.store, app.engine, ws_id, parts[4],
                                author=auth[1], role=auth[0],
                                run_after_rollback=bool(body.get("run_after_rollback", True)),
                            )
                            if res.get("ok") and res.get("release"):
                                app.bus.publish("graph_updated", {"workspace_id": ws_id, "env": res["release"]["target_env"]})
                            self._send_json(res, status=200 if res.get("ok") else 400)
                            return

                    if sub == "agents":
                        if parts[4:] in (["draft"], ["build"]):
                            auth = self._require("edit")
                            if not auth:
                                return
                            if env != "dev":
                                raise ValueError("Design and build in development, then promote from Deploy.")
                            if parts[4] == "draft":
                                self._send_json(app.swarm.draft_pipeline(ws_id, body, auth[1], auth[0]), status=201)
                            elif self._require("run"):
                                self._send_json(app.swarm.build_pipeline(
                                    ws_id, body.get("scope"), body.get("target_node_id"), auth[1], auth[0],
                                    expected_assets=body.get("expected_assets")))
                            return
                        if len(parts) == 5 and parts[4] == "sweep":
                            auth = self._require("run")
                            if not auth:
                                return
                            self._send_json(app.swarm.run_full_swarm_sweep(ws_id, env))
                            return
                        if len(parts) == 5 and parts[4] == "forge":
                            auth = self._require("edit")
                            if not auth:
                                return
                            prompt = (body.get("prompt") or "").strip()
                            if not prompt:
                                self._send_json({"error": "Prompt is required for FORGE-04."}, status=400)
                                return
                            res = app.swarm.run_architect_agent(ws_id, env, prompt, auto_execute=bool(body.get("auto_execute", True)))
                            self._send_json(res)
                            return
                        if len(parts) == 5 and parts[4] == "chaos":
                            auth = self._require("edit")
                            if not auth:
                                return
                            scenario = body.get("scenario", "schema_drift")
                            self._send_json(app.swarm.trigger_chaos_drill(ws_id, env, scenario))
                            return
                        if len(parts) == 6 and parts[5] == "autopilot":
                            auth = self._require("agent_autopilot")
                            if not auth:
                                return
                            updated = app.swarm.set_autopilot(ws_id, parts[4], bool(body.get("enabled", False)))
                            if not updated:
                                self._send_json({"error": "Agent not found"}, status=404)
                                return
                            self._send_json(updated)
                            return

                # /api/runs/<id>/cancel
                if len(parts) == 4 and parts[0] == "api" and parts[1] == "runs" and parts[3] == "cancel":
                    auth = self._require("run")
                    if not auth:
                        return
                    self._send_json({"cancelled": app.engine.cancel_run(parts[2])})
                    return

                # /api/agent-actions/<id>/apply | reject
                if len(parts) == 4 and parts[0] == "api" and parts[1] == "agent-actions":
                    auth = self._require("edit")
                    if not auth:
                        return
                    if parts[3] == "apply":
                        res = app.swarm.apply_action(parts[2], actor=auth[1], role=auth[0])
                        self._send_json(res, status=200 if res.get("ok") else 400)
                        return
                    if parts[3] == "reject":
                        res = app.swarm.reject_action(parts[2], actor=auth[1], role=auth[0])
                        status = 200 if res.get("ok") else (404 if res.get("not_found") else 400)
                        self._send_json(res, status=status)
                        return

                self._send_json({"error": f"Unknown POST endpoint: {path}"}, status=404)
            except PermissionError as exc:
                self._send_json({"error": str(exc)}, status=403)
            except ValueError as exc:
                self._send_json({"error": str(exc)}, status=400)
            except Exception as exc:
                self._send_json({"error": str(exc)}, status=500)

        def _edit_asset(self, node_id: str, patch: dict) -> dict | None:
            with app.store.tx():
                before = app.store.get_node(node_id)
                node = app.store.update_node(node_id, patch)
                if not before or not node or before["table_name"] == node["table_name"]:
                    return node
                workspace, env = node["workspace_id"], node["env"]
                nodes = app.store.list_nodes(workspace, env)
                if any(n["id"] != node_id and n["table_name"] == node["table_name"] for n in nodes):
                    raise ValueError("That table name is already in use. Choose a different asset name.")
                # Keep downstream SQL refs in sync after a source rename (any quote/spacing style).
                old_names = {before["table_name"], before["name"]}
                ref_pattern = re.compile(
                    r"\{\{\s*ref\(\s*(['\"])(" + "|".join(re.escape(n) for n in old_names if n) + r")\1\s*\)\s*\}\}"
                )
                new_ref = "{{ ref('" + node["table_name"] + "') }}"
                targets = {e["target_id"] for e in app.store.list_edges(workspace, env) if e["source_id"] == node_id}
                for child in nodes:
                    if child["id"] in targets and child["node_type"] == "sql" and ref_pattern.search(child["code"]):
                        code = ref_pattern.sub(lambda _m: new_ref, child["code"])
                        config = child["config"]
                        if isinstance(config.get("mapping"), dict) and config["mapping"].get("sql") == child["code"]:
                            config["mapping"]["sql"] = code
                        app.store.update_node(child["id"], {"code": code, "config": config})
                return node

        def do_PATCH(self) -> None:
            parsed = urlparse(self.path)
            path = unquote(parsed.path)
            parts = [p for p in path.strip("/").split("/") if p]

            try:
                body = self._read_json()
                if not self._trusted_request():
                    return
                if not isinstance(body, dict):
                    self._send_json({"error": "Request body must be a JSON object."}, status=400)
                    return
                if len(parts) == 3 and parts[0] == "api" and parts[1] == "nodes":
                    auth = self._require("edit")
                    if not auth:
                        return
                    node = self._edit_asset(parts[2], body)
                    if not node:
                        self._send_json({"error": "Node not found"}, status=404)
                        return
                    app.bus.publish("graph_updated", {"workspace_id": node["workspace_id"], "env": node["env"]})
                    # Avoid flooding audit log on canvas drag position updates
                    if set(body.keys()) - {"x", "y"}:
                        app.store.add_audit(
                            node["workspace_id"], node["env"], auth[1], auth[0],
                            "node.update", "node", node["id"],
                            f"Updated '{node['name']}' ({', '.join(sorted(set(body.keys()) - {'x', 'y'}))})",
                        )
                    self._send_json(node)
                    return

                if len(parts) == 3 and parts[0] == "api" and parts[1] == "schedules":
                    auth = self._require("edit")
                    if not auth:
                        return
                    sch = app.store.update_schedule(parts[2], body)
                    if not sch:
                        self._send_json({"error": "Schedule not found"}, status=404)
                        return
                    self._send_json(sch)
                    return

                if len(parts) == 3 and parts[0] == "api" and parts[1] == "alerts":
                    auth = self._require("run")
                    if not auth:
                        return
                    al = app.store.update_alert(parts[2], body)
                    if not al:
                        self._send_json({"error": "Alert not found"}, status=404)
                        return
                    self._send_json(al)
                    return

                if path == "/api/governance/column":
                    auth = self._require("edit")
                    if not auth:
                        return
                    for req_k in ("workspace_id", "node_id", "table_name", "column_name"):
                        if not body.get(req_k):
                            self._send_json({"error": f"Missing required field '{req_k}'."}, status=400)
                            return
                    gov_env = body.get("env", "dev")
                    if gov_env not in ENVIRONMENTS:
                        self._send_json({"error": f"Invalid environment '{gov_env}'."}, status=400)
                        return
                    rec = app.store.upsert_governance_column(
                        workspace_id=body["workspace_id"],
                        env=gov_env,
                        node_id=body["node_id"],
                        table_name=body["table_name"],
                        column_name=body["column_name"],
                        data_type=body.get("data_type", "TEXT"),
                        classification=body.get("classification", "INTERNAL"),
                        pii_type=body.get("pii_type", ""),
                        mask_strategy=body.get("mask_strategy", "none"),
                        description=body.get("description", ""),
                        manual_override=True,
                    )
                    app.store.add_audit(
                        body["workspace_id"], gov_env, auth[1], auth[0],
                        "governance.policy", "column", f"{body['table_name']}.{body['column_name']}",
                        f"Set classification={rec['classification']} mask={rec['mask_strategy']} on {body['table_name']}.{body['column_name']}",
                    )
                    self._send_json(rec)
                    return

                self._send_json({"error": f"Unknown PATCH endpoint: {path}"}, status=404)
            except ValueError as exc:
                self._send_json({"error": str(exc)}, status=400)
            except Exception as exc:
                self._send_json({"error": str(exc)}, status=500)

        def do_DELETE(self) -> None:
            parsed = urlparse(self.path)
            path = unquote(parsed.path)
            parts = [p for p in path.strip("/").split("/") if p]

            try:
                if not self._trusted_request():
                    return
                auth = self._require("delete")
                if not auth:
                    return
                if len(parts) == 3 and parts[0] == "api" and parts[1] == "nodes":
                    node = app.store.get_node(parts[2])
                    ok = app.store.delete_node(parts[2])
                    if node and ok:
                        app.store.add_audit(node["workspace_id"], node["env"], auth[1], auth[0], "node.delete", "node", node["id"], f"Deleted node '{node['name']}'")
                        app.bus.publish("graph_updated", {"workspace_id": node["workspace_id"], "env": node["env"]})
                    self._send_json({"deleted": ok})
                    return

                if len(parts) == 3 and parts[0] == "api" and parts[1] == "edges":
                    edge = app.store.get_edge(parts[2])
                    ok = app.store.delete_edge(parts[2])
                    if edge and ok:
                        app.bus.publish("graph_updated", {"workspace_id": edge["workspace_id"], "env": edge["env"]})
                    self._send_json({"deleted": ok})
                    return

                if len(parts) == 3 and parts[0] == "api" and parts[1] == "schedules":
                    self._send_json({"deleted": app.store.delete_schedule(parts[2])})
                    return

                self._send_json({"error": f"Unknown DELETE endpoint: {path}"}, status=404)
            except Exception as exc:
                self._send_json({"error": str(exc)}, status=500)

        def _handle_sse(self) -> None:
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-cache")
            self.send_header("Connection", "keep-alive")
            self.end_headers()

            q = app.bus.subscribe()
            try:
                hello = json.dumps({"type": "connected", "ts": utc_now(), "data": {"version": __version__}})
                self.wfile.write(f"data: {hello}\n\n".encode("utf-8"))
                self.wfile.flush()
                while True:
                    try:
                        msg = q.get(timeout=12.0)
                        payload = json.dumps(msg, default=str)
                        self.wfile.write(f"data: {payload}\n\n".encode("utf-8"))
                        self.wfile.flush()
                    except queue.Empty:
                        self.wfile.write(b": heartbeat\n\n")
                        self.wfile.flush()
            except (BrokenPipeError, ConnectionResetError, OSError):
                pass
            finally:
                app.bus.unsubscribe(q)

    return Handler


def create_http_server(
    app: PipeGremlinApp,
    host: str | None = None,
    port: int | None = None,
) -> ThreadingHTTPServer:
    h = host or app.settings.host
    p = port if port is not None else app.settings.port
    ThreadingHTTPServer.allow_reuse_address = True
    server = ThreadingHTTPServer((h, p), make_handler(app))
    server.daemon_threads = True
    return server
