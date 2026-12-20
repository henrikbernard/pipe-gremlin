"""Core domain helpers, constants, and validation utilities."""

from __future__ import annotations

import re
import uuid
from datetime import datetime, timezone
from typing import Any

ENVIRONMENTS = ("dev", "staging", "prod")
NODE_TYPES = ("ingestion", "sql", "python", "quality", "sink", "agent")
ROLES = ("admin", "engineer", "analyst", "viewer")
LAYERS = ("bronze", "silver", "gold", "ops")

ROLE_PERMISSIONS = {
    "admin": {
        "read", "preview", "query", "edit", "run", "deploy", "promote",
        "governance_admin", "unmask_pii", "agent_autopilot", "delete",
    },
    "engineer": {
        "read", "preview", "query", "edit", "run", "deploy", "promote",
        "unmask_pii", "agent_autopilot", "delete",
    },
    "analyst": {
        "read", "preview", "query", "run",
    },
    "viewer": {
        "read", "preview",
    },
}


def utc_now() -> str:
    return datetime.now(timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")


def new_id(prefix: str = "") -> str:
    short = uuid.uuid4().hex[:12]
    return f"{prefix}_{short}" if prefix else short


def sanitize_table_name(name: str) -> str:
    cleaned = re.sub(r"[^a-zA-Z0-9_]", "_", (name or "").strip().lower())
    cleaned = re.sub(r"_+", "_", cleaned).strip("_")
    if not cleaned:
        cleaned = f"tbl_{uuid.uuid4().hex[:6]}"
    if cleaned[0].isdigit():
        cleaned = f"t_{cleaned}"
    return cleaned[:64]


def quote_ident(name: str) -> str:
    """Safely double-quote a SQLite identifier, escaping embedded double quotes."""
    return '"' + str(name).replace('"', '""') + '"'


def has_permission(role: str, permission: str) -> bool:
    return permission in ROLE_PERMISSIONS.get(role.lower(), ROLE_PERMISSIONS["viewer"])


def detect_cycle(nodes: list[dict[str, Any]], edges: list[dict[str, Any]]) -> list[str] | None:
    """Return a cycle path if edges contain a cycle, else None."""
    adj: dict[str, list[str]] = {n["id"]: [] for n in nodes}
    for e in edges:
        if e["source_id"] in adj and e["target_id"] in adj:
            adj[e["source_id"]].append(e["target_id"])

    state: dict[str, int] = {nid: 0 for nid in adj}  # 0=unvisited, 1=visiting, 2=done
    parent: dict[str, str | None] = {}

    def dfs(u: str) -> list[str] | None:
        state[u] = 1
        for v in adj[u]:
            if v == u:
                return [u, u]
            if state[v] == 1:
                cycle = [v, u]
                cur = parent.get(u)
                while cur and cur != v:
                    cycle.append(cur)
                    cur = parent.get(cur)
                cycle.append(v)
                return list(reversed(cycle))
            if state[v] == 0:
                parent[v] = u
                res = dfs(v)
                if res:
                    return res
        state[u] = 2
        return None

    for nid in adj:
        if state[nid] == 0:
            cyc = dfs(nid)
            if cyc:
                return cyc
    return None


def topological_stages(
    nodes: list[dict[str, Any]],
    edges: list[dict[str, Any]],
    subset_ids: set[str] | None = None,
) -> list[list[str]]:
    """Group DAG nodes into parallelizable topological execution stages."""
    active_ids = {n["id"] for n in nodes if (subset_ids is None or n["id"] in subset_ids)}
    indegree: dict[str, int] = {nid: 0 for nid in active_ids}
    children: dict[str, list[str]] = {nid: [] for nid in active_ids}

    for e in edges:
        s, t = e["source_id"], e["target_id"]
        if s in active_ids and t in active_ids:
            children[s].append(t)
            indegree[t] += 1

    stages: list[list[str]] = []
    ready = sorted([nid for nid, deg in indegree.items() if deg == 0])
    visited = 0
    while ready:
        stages.append(ready)
        next_ready: list[str] = []
        for u in ready:
            visited += 1
            for v in children[u]:
                indegree[v] -= 1
                if indegree[v] == 0:
                    next_ready.append(v)
        ready = sorted(next_ready)

    if visited != len(active_ids):
        raise ValueError("Pipeline graph contains a cycle and cannot be executed.")
    return stages
