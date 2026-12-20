"""Multi-environment deployment, diffing, pre-deploy validation, promotion, and rollback."""

from __future__ import annotations

import ast
import difflib
import sqlite3
from typing import Any

from .db import MetaStore
from .engine import ExecutionEngine, expand_sql_refs
from .models import detect_cycle, new_id


def snapshot_env(store: MetaStore, workspace_id: str, env: str) -> dict[str, Any]:
    nodes = store.list_nodes(workspace_id, env)
    edges = store.list_edges(workspace_id, env)
    gov_cols = store.list_governance_columns(workspace_id, env)
    return {
        "env": env,
        "nodes": [
            {
                "id": n["id"],
                "name": n["name"],
                "node_type": n["node_type"],
                "subtype": n["subtype"],
                "table_name": n["table_name"],
                "description": n["description"],
                "owner": n["owner"],
                "layer": n["layer"],
                "tags": n["tags"],
                "config": n["config"],
                "code": n["code"],
                "x": n["x"],
                "y": n["y"],
                "enabled": n["enabled"],
            }
            for n in nodes
        ],
        "edges": [
            {
                "id": e["id"],
                "source_id": e["source_id"],
                "target_id": e["target_id"],
                "label": e["label"],
                "config": e["config"],
            }
            for e in edges
        ],
        "governance_columns": [
            {
                "node_id": g["node_id"],
                "table_name": g["table_name"],
                "column_name": g["column_name"],
                "data_type": g["data_type"],
                "classification": g["classification"],
                "pii_type": g["pii_type"],
                "mask_strategy": g["mask_strategy"],
                "description": g["description"],
                "manual_override": bool(g.get("manual_override")),
            }
            for g in gov_cols
        ],
    }


def compute_graph_diff(source_snap: dict[str, Any], target_snap: dict[str, Any]) -> dict[str, Any]:
    """Compute structural and code-level diff between two environment snapshots (by node name)."""
    src_nodes = {n["name"]: n for n in source_snap.get("nodes", [])}
    tgt_nodes = {n["name"]: n for n in target_snap.get("nodes", [])}

    added = [n for name, n in src_nodes.items() if name not in tgt_nodes]
    removed = [n for name, n in tgt_nodes.items() if name not in src_nodes]
    modified = []

    for name in sorted(set(src_nodes) & set(tgt_nodes)):
        sn = src_nodes[name]
        tn = tgt_nodes[name]
        changes: list[str] = []
        code_diff = ""
        if sn.get("code", "") != tn.get("code", ""):
            changes.append("code")
            code_diff = "\n".join(
                difflib.unified_diff(
                    tn.get("code", "").splitlines(),
                    sn.get("code", "").splitlines(),
                    fromfile=f"{target_snap.get('env', 'target')}/{name}",
                    tofile=f"{source_snap.get('env', 'source')}/{name}",
                    lineterm="",
                )
            )
        if sn.get("config", {}) != tn.get("config", {}):
            changes.append("config")
        if sn.get("node_type") != tn.get("node_type"):
            changes.append("node_type")
        if sn.get("subtype") != tn.get("subtype"):
            changes.append("subtype")
        if sn.get("table_name") != tn.get("table_name"):
            changes.append("table_name")
        if sn.get("layer") != tn.get("layer"):
            changes.append("layer")
        if sn.get("enabled") != tn.get("enabled"):
            changes.append("enabled")
        if changes:
            modified.append({"name": name, "node_type": sn["node_type"], "fields": changes, "code_diff": code_diff})

    src_id_to_name = {n["id"]: n["name"] for n in source_snap.get("nodes", [])}
    tgt_id_to_name = {n["id"]: n["name"] for n in target_snap.get("nodes", [])}
    src_edges = {
        (src_id_to_name.get(e["source_id"]), src_id_to_name.get(e["target_id"]))
        for e in source_snap.get("edges", [])
        if src_id_to_name.get(e["source_id"]) and src_id_to_name.get(e["target_id"])
    }
    tgt_edges = {
        (tgt_id_to_name.get(e["source_id"]), tgt_id_to_name.get(e["target_id"]))
        for e in target_snap.get("edges", [])
        if tgt_id_to_name.get(e["source_id"]) and tgt_id_to_name.get(e["target_id"])
    }

    return {
        "has_changes": bool(added or removed or modified or (src_edges != tgt_edges)),
        "added_nodes": [{"name": n["name"], "node_type": n["node_type"]} for n in added],
        "removed_nodes": [{"name": n["name"], "node_type": n["node_type"]} for n in removed],
        "modified_nodes": modified,
        "added_edges": [{"source": s, "target": t} for s, t in sorted(src_edges - tgt_edges)],
        "removed_edges": [{"source": s, "target": t} for s, t in sorted(tgt_edges - src_edges)],
    }


def validate_snapshot(snap: dict[str, Any]) -> dict[str, Any]:
    """Run static pre-deploy validation checks (DAG acyclicity, SQL syntax, Python AST)."""
    nodes = snap.get("nodes", [])
    edges = snap.get("edges", [])
    checks: list[dict[str, Any]] = []

    cyc = detect_cycle(nodes, edges)
    checks.append(
        {
            "name": "dag_acyclic",
            "passed": cyc is None,
            "message": "DAG is strictly acyclic." if cyc is None else f"Cycle detected: {' -> '.join(cyc)}",
        }
    )

    py_errors: list[str] = []
    for n in nodes:
        if n["node_type"] == "python":
            try:
                ast.parse(n.get("code", ""))
            except SyntaxError as exc:
                py_errors.append(f"{n['name']}: line {exc.lineno} ({exc.msg})")
    checks.append(
        {
            "name": "python_ast_syntax",
            "passed": not py_errors,
            "message": "All Python nodes pass AST syntax validation." if not py_errors else "; ".join(py_errors),
        }
    )

    sql_errors: list[str] = []
    mem_conn = sqlite3.connect(":memory:")
    try:
        for n in nodes:
            if n["node_type"] == "sql":
                q = expand_sql_refs(n.get("code", ""), nodes).strip().rstrip(";")
                if not q:
                    sql_errors.append(f"{n['name']}: empty SQL")
                    continue
                try:
                    mem_conn.execute(f"EXPLAIN {q}")
                except sqlite3.ProgrammingError as exc:
                    sql_errors.append(f"{n['name']}: {exc}")
                except sqlite3.OperationalError as exc:
                    msg = str(exc).lower()
                    if not any(ok in msg for ok in ("no such table", "no such column", "no such function")):
                        sql_errors.append(f"{n['name']}: {exc}")
    finally:
        mem_conn.close()

    checks.append(
        {
            "name": "sql_grammar",
            "passed": not sql_errors,
            "message": "All SQL nodes pass grammar checks." if not sql_errors else "; ".join(sql_errors),
        }
    )

    checks.append(
        {
            "name": "non_empty_graph",
            "passed": len(nodes) > 0,
            "message": f"{len(nodes)} nodes and {len(edges)} conduits ready for release.",
        }
    )

    return {
        "passed": all(c["passed"] for c in checks),
        "checks": checks,
    }


def _next_version(releases: list[dict[str, Any]]) -> str:
    if not releases:
        return "v1.0.0"
    latest = releases[0]["version"].lstrip("v")
    parts = latest.split(".")
    try:
        major, minor, patch = int(parts[0]), int(parts[1]), int(parts[2])
        return f"v{major}.{minor}.{patch + 1}"
    except Exception:
        return f"v1.0.{len(releases) + 1}"


def _clone_snapshot_for_env(
    snap: dict[str, Any], target_env: str
) -> tuple[list[dict[str, Any]], list[dict[str, Any]], list[dict[str, Any]]]:
    """Remap node/edge/governance IDs cleanly for the target environment so environments never collide."""
    id_map: dict[str, str] = {}
    new_nodes: list[dict[str, Any]] = []
    for n in snap.get("nodes", []):
        nid = new_id(f"nd_{target_env[:1]}")
        id_map[n["id"]] = nid
        new_nodes.append({**n, "id": nid, "status": "idle"})
    new_edges: list[dict[str, Any]] = []
    for e in snap.get("edges", []):
        if e["source_id"] in id_map and e["target_id"] in id_map:
            new_edges.append(
                {
                    **e,
                    "id": new_id(f"ed_{target_env[:1]}"),
                    "source_id": id_map[e["source_id"]],
                    "target_id": id_map[e["target_id"]],
                    "status": "idle",
                }
            )
    new_gov: list[dict[str, Any]] = []
    for g in snap.get("governance_columns", []):
        if g.get("node_id") in id_map:
            new_gov.append({**g, "node_id": id_map[g["node_id"]]})
    return new_nodes, new_edges, new_gov


def _restore_governance(store: MetaStore, workspace_id: str, env: str, gov_cols: list[dict[str, Any]]) -> None:
    for g in gov_cols:
        store.upsert_governance_column(
            workspace_id=workspace_id,
            env=env,
            node_id=g["node_id"],
            table_name=g["table_name"],
            column_name=g["column_name"],
            data_type=g.get("data_type", "TEXT"),
            classification=g.get("classification", "INTERNAL"),
            pii_type=g.get("pii_type", ""),
            mask_strategy=g.get("mask_strategy", "none"),
            description=g.get("description", ""),
            manual_override=bool(g.get("manual_override", False)),
        )


def promote_environment(
    store: MetaStore,
    engine: ExecutionEngine,
    workspace_id: str,
    source_env: str,
    target_env: str,
    commit_message: str,
    author: str = "engineer",
    role: str = "engineer",
    run_after_deploy: bool = True,
    version: str | None = None,
) -> dict[str, Any]:
    """Validate, diff, snapshot, and promote a factory from source_env to target_env."""
    if source_env == target_env:
        return {"ok": False, "error": f"Cannot promote '{source_env}' onto itself."}
    src_snap = snapshot_env(store, workspace_id, source_env)
    tgt_snap = snapshot_env(store, workspace_id, target_env)
    validation = validate_snapshot(src_snap)
    diff = compute_graph_diff(src_snap, tgt_snap)

    if not validation["passed"]:
        return {"ok": False, "validation": validation, "diff": diff, "error": "Pre-deploy validation failed."}

    existing = store.list_releases(workspace_id)
    ver = version or _next_version(existing)
    new_nodes, new_edges, new_gov = _clone_snapshot_for_env(src_snap, target_env)
    store.replace_env_graph(workspace_id, target_env, new_nodes, new_edges)
    _restore_governance(store, workspace_id, target_env, new_gov)

    release = store.create_release(
        workspace_id=workspace_id,
        version=ver,
        source_env=source_env,
        target_env=target_env,
        commit_message=commit_message or f"Promote {source_env} -> {target_env}",
        author=author,
        snapshot=src_snap,
        diff=diff,
        validation=validation,
        status="deployed",
    )

    store.add_audit(
        workspace_id=workspace_id,
        env=target_env,
        actor=author,
        role=role,
        action="deploy.promote",
        entity_type="release",
        entity_id=release["id"],
        summary=f"Promoted {source_env} -> {target_env} as {ver}: {release['commit_message']}",
        diff=diff,
    )

    run_result = None
    if run_after_deploy:
        run_result = engine.execute_factory(
            workspace_id=workspace_id,
            env=target_env,
            trigger_type="deploy_check",
            triggered_by=f"release:{ver}",
            async_run=False,
        )

    return {"ok": True, "release": release, "validation": validation, "diff": diff, "run": run_result}


def rollback_release(
    store: MetaStore,
    engine: ExecutionEngine,
    workspace_id: str,
    release_id: str,
    author: str = "engineer",
    role: str = "engineer",
    run_after_rollback: bool = True,
) -> dict[str, Any]:
    """Roll back target_env to a prior release snapshot."""
    rel = store.get_release(release_id)
    if not rel or rel["workspace_id"] != workspace_id:
        return {"ok": False, "error": "Release not found."}

    target_env = rel["target_env"]
    snap = rel["snapshot"]
    new_nodes, new_edges, new_gov = _clone_snapshot_for_env(snap, target_env)
    store.replace_env_graph(workspace_id, target_env, new_nodes, new_edges)
    _restore_governance(store, workspace_id, target_env, new_gov)

    existing = store.list_releases(workspace_id)
    ver = _next_version(existing)
    rollback_rel = store.create_release(
        workspace_id=workspace_id,
        version=ver,
        source_env=f"rollback:{rel['version']}",
        target_env=target_env,
        commit_message=f"Rollback {target_env} to {rel['version']}",
        author=author,
        snapshot=snap,
        diff={"rollback_to": rel["version"]},
        validation={"passed": True, "checks": [{"name": "rollback_snapshot", "passed": True, "message": "Restored verified release snapshot."}]},
        status="deployed",
    )
    store.add_audit(
        workspace_id=workspace_id,
        env=target_env,
        actor=author,
        role=role,
        action="deploy.rollback",
        entity_type="release",
        entity_id=rollback_rel["id"],
        summary=f"Rolled back {target_env} to {rel['version']} (new release {ver})",
    )
    run_result = None
    if run_after_rollback:
        run_result = engine.execute_factory(
            workspace_id=workspace_id,
            env=target_env,
            trigger_type="deploy_check",
            triggered_by=f"rollback:{rel['version']}",
            async_run=False,
        )
    return {"ok": True, "release": rollback_rel, "run": run_result}
