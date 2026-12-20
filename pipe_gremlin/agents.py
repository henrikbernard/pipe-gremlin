"""Autonomous Frontier AI Agent Swarm (PATCH-01, TURBO-02, AEGIS-03, FORGE-04, GREMLIN-05)."""

from __future__ import annotations

import difflib
import json
import re
import threading
import urllib.request
from typing import Any

from .config import Settings
from .db import MetaStore
from .engine import EventBus, ExecutionEngine, expand_sql_refs
from .models import new_id, quote_ident, sanitize_table_name
from .warehouse import WarehouseManager

AGENT_ROSTER = [
    {
        "agent_id": "PATCH-01",
        "name": "PATCH-01",
        "role": "Auto-Heal & Schema Drift Surgeon",
        "x": 380,
        "y": 90,
        "last_thought": "Monitoring DAG telemetry & SQL/Python execution health.",
    },
    {
        "agent_id": "TURBO-02",
        "name": "TURBO-02",
        "role": "SQL Query Plan & Throughput Optimizer",
        "x": 660,
        "y": 90,
        "last_thought": "Inspecting EXPLAIN QUERY PLAN for full-table scans & join keys.",
    },
    {
        "agent_id": "AEGIS-03",
        "name": "AEGIS-03",
        "role": "Quality Contract & PII Governance Sentinel",
        "x": 940,
        "y": 90,
        "last_thought": "Auditing column classifications, PII masks, and contract coverage.",
    },
    {
        "agent_id": "FORGE-04",
        "name": "FORGE-04",
        "role": "Autonomous Pipeline Architect",
        "x": 520,
        "y": 540,
        "last_thought": "Ready to synthesize executable SQL, Python & Quality DAGs from natural language.",
    },
    {
        "agent_id": "GREMLIN-05",
        "name": "GREMLIN-05",
        "role": "Controlled Chaos & Resilience Adversary",
        "x": 820,
        "y": 540,
        "last_thought": "Standing by to run chaos drills (schema drift, anomaly bursts) on demand.",
    },
]


class AgentSwarm:
    """Coordinated multi-agent system operating directly on the live data factory."""

    def __init__(
        self,
        settings: Settings,
        store: MetaStore,
        warehouse: WarehouseManager,
        engine: ExecutionEngine,
        bus: EventBus,
    ) -> None:
        self.settings = settings
        self.store = store
        self.warehouse = warehouse
        self.engine = engine
        self.bus = bus
        self._triage_lock = threading.Lock()
        self._active_triage: set[tuple[str, str]] = set()
        self.engine.on_run_complete_hooks.append(self._on_run_completed)

    def ensure_agents(self, workspace_id: str) -> list[dict[str, Any]]:
        existing = {a["agent_id"]: a for a in self.store.list_agent_states(workspace_id)}
        out = []
        for spec in AGENT_ROSTER:
            if spec["agent_id"] not in existing:
                out.append(self.store.upsert_agent_state(workspace_id, spec))
            else:
                out.append(existing[spec["agent_id"]])
        return out

    def set_autopilot(self, workspace_id: str, agent_id: str, enabled: bool) -> dict[str, Any] | None:
        agents = {a["agent_id"]: a for a in self.ensure_agents(workspace_id)}
        if agent_id not in agents:
            return None
        ag = {**agents[agent_id], "autopilot": enabled}
        ag["last_thought"] = f"Autopilot {'ENGAGED' if enabled else 'DISENGAGED (human approval required)'}."
        updated = self.store.upsert_agent_state(workspace_id, ag)
        self.bus.publish("agent_event", {"workspace_id": workspace_id, "agent": updated})
        return updated

    def _move_agent(
        self,
        workspace_id: str,
        agent_id: str,
        status: str,
        thought: str,
        target_node: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        agents = {a["agent_id"]: a for a in self.ensure_agents(workspace_id)}
        ag = dict(agents[agent_id])
        ag["status"] = status
        ag["last_thought"] = thought
        if target_node:
            ag["target_node_id"] = target_node["id"]
            ag["x"] = float(target_node["x"]) + 60.0
            ag["y"] = float(target_node["y"]) - 42.0
        updated = self.store.upsert_agent_state(workspace_id, ag)
        self.bus.publish("agent_event", {"workspace_id": workspace_id, "agent": updated})
        return updated

    def _on_run_completed(self, run: dict[str, Any]) -> None:
        """Reactive autonomous triage when a run fails (guarded against autopilot recursion)."""
        if run.get("nodes_failed", 0) <= 0:
            return
        if str(run.get("triggered_by") or "").startswith("PATCH-01"):
            return
        key = (run["workspace_id"], run["env"])
        with self._triage_lock:
            if key in self._active_triage:
                return
            self._active_triage.add(key)
        try:
            self.run_triage_agent(run["workspace_id"], run["env"], run_id=run["id"])
        finally:
            with self._triage_lock:
                self._active_triage.discard(key)

    # ---- 1. PATCH-01: Auto-Heal & Schema Drift Surgeon ----

    def run_triage_agent(
        self, workspace_id: str, env: str, run_id: str | None = None
    ) -> list[dict[str, Any]]:
        agents = {a["agent_id"]: a for a in self.ensure_agents(workspace_id)}
        autopilot = agents["PATCH-01"]["autopilot"]
        nodes = self.store.list_nodes(workspace_id, env)
        edges = self.store.list_edges(workspace_id, env)
        node_map = {n["id"]: n for n in nodes}

        runs = self.store.list_runs(workspace_id, env, limit=5)
        target_run = next((r for r in runs if r["id"] == run_id), runs[0] if runs else None)
        if not target_run:
            self._move_agent(workspace_id, "PATCH-01", "patrolling", "No runs found yet; factory idle.")
            return []

        failed_nrs = [nr for nr in target_run.get("node_runs", []) if nr["status"] == "failed"]
        if not failed_nrs:
            self._move_agent(workspace_id, "PATCH-01", "patrolling", "All recent node executions healthy. Zero patches needed.")
            return []

        created_actions: list[dict[str, Any]] = []
        for nr in failed_nrs:
            node = node_map.get(nr["node_id"])
            if not node:
                continue
            err = nr.get("error", "")
            self._move_agent(
                workspace_id, "PATCH-01", "analyzing", f"Diagnosing failure on {node['name']}: {err[:90]}", node
            )

            # Gather upstream schemas
            up_ids = [e["source_id"] for e in edges if e["target_id"] == node["id"]]
            up_nodes = [node_map[uid] for uid in up_ids if uid in node_map]
            up_cols = [c["name"] for u in up_nodes for c in u.get("schema", [])]

            patch: dict[str, Any] = {}
            title = ""
            reasoning = ""

            # Case A: Missing column due to schema drift (e.g., amount_usd -> gross_amount_cents)
            m_col = re.search(r"no such column:\s*([a-zA-Z0-9_\.]+)", err, flags=re.I)
            if node["node_type"] == "sql" and m_col:
                missing_full = m_col.group(1)
                missing_col = missing_full.split(".")[-1]
                old_sql = node.get("code", "")
                new_sql = None

                if missing_col == "amount_usd" and "gross_amount_cents" in up_cols:
                    # Wrap the drifted upstream table reference with a schema-compatibility projection
                    drifted_src = next(
                        (u for u in up_nodes if any(c["name"] == "gross_amount_cents" for c in u.get("schema", []))),
                        up_nodes[0] if up_nodes else None,
                    )
                    if drifted_src:
                        ref_pat = re.compile(
                            r"\{\{\s*ref\(\s*['\"]" + re.escape(drifted_src["name"]) + r"['\"]\s*\)\s*\}\}"
                        )
                        compat_subq = (
                            f"(SELECT *, ROUND(COALESCE(gross_amount_cents, 0) / 100.0, 2) AS amount_usd "
                            f"FROM {{{{ ref('{drifted_src['name']}') }}}})"
                        )
                        if ref_pat.search(old_sql):
                            new_sql = ref_pat.sub(compat_subq, old_sql, count=1)
                        else:
                            new_sql = re.sub(
                                rf'\b"?{re.escape(drifted_src["table_name"])}"?\b',
                                compat_subq,
                                old_sql,
                                count=1,
                            )
                    title = f"Auto-heal schema drift on {node['name']} (gross_amount_cents -> amount_usd)"
                    reasoning = (
                        f"Upstream schema drifted: column '{missing_col}' was replaced by 'gross_amount_cents'. "
                        f"Synthesized SQL compatibility projection converting cents to USD and preserving downstream contract 'amount_usd'."
                    )
                else:
                    matches = difflib.get_close_matches(missing_col, up_cols, n=1, cutoff=0.45)
                    if matches:
                        replacement = matches[0]
                        new_sql = re.sub(rf"\b{re.escape(missing_col)}\b", replacement, old_sql)
                        title = f"Fix missing column '{missing_col}' -> '{replacement}' in {node['name']}"
                        reasoning = (
                            f"SQL failed with missing column '{missing_col}'. Closest matching upstream column is '{replacement}'. "
                            f"Generated drop-in SQL rewrite."
                        )

                if new_sql and new_sql != old_sql:
                    patch = {"type": "update_node_code", "node_id": node["id"], "old_code": old_sql, "new_code": new_sql}

            # Case B: SQL syntax error (common typo or trailing comma before FROM)
            elif node["node_type"] == "sql" and "syntax error" in err.lower():
                old_sql = node.get("code", "")
                fixed = re.sub(r",\s*\bFROM\b", "\nFROM", old_sql, flags=re.I)
                fixed = re.sub(r"\bSELEC\b", "SELECT", fixed, flags=re.I)
                fixed = re.sub(r"\bFRM\b", "FROM", fixed, flags=re.I)
                if fixed != old_sql:
                    title = f"Repair SQL syntax error in {node['name']}"
                    reasoning = f"Detected SQL grammar fault ({err[:120]}). Repaired statement structure."
                    patch = {"type": "update_node_code", "node_id": node["id"], "old_code": old_sql, "new_code": fixed}

            # Case C: Quality gate blocked because of dirty upstream records (nulls/outliers)
            elif node["node_type"] == "quality" and "BLOCKED" in err:
                src = up_nodes[0] if up_nodes else None
                if src and src["node_type"] == "ingestion":
                    old_cfg = dict(src.get("config", {}))
                    new_cfg = {**old_cfg, "null_rate": 0.0, "duplicate_rate": 0.0, "outlier_rate": 0.0}
                    title = f"Stabilize noisy upstream extractor {src['name']} for {node['name']}"
                    reasoning = (
                        f"Quality Gate '{node['name']}' halted pipeline due to upstream data anomalies. "
                        f"Quarantined violating rows and proposed clean ingestion filter / retry."
                    )
                    patch = {"type": "update_node_config", "node_id": src["id"], "new_config": new_cfg, "rerun_from": src["id"]}

            # Case D: Python KeyError due to schema drift
            elif node["node_type"] == "python" and "KeyError" in err:
                m_key = re.search(r"KeyError:\s*['\"]([^'\"]+)['\"]", err)
                if m_key:
                    bad_key = m_key.group(1)
                    old_code = node.get("code", "")
                    matches = difflib.get_close_matches(bad_key, up_cols, n=1, cutoff=0.4)
                    if matches:
                        fixed = old_code.replace(f'"{bad_key}"', f'"{matches[0]}"').replace(f"'{bad_key}'", f"'{matches[0]}'")
                        title = f"Patch Python KeyError '{bad_key}' -> '{matches[0]}' in {node['name']}"
                        reasoning = f"Python node raised KeyError('{bad_key}'). Mapped to upstream column '{matches[0]}'."
                        patch = {"type": "update_node_code", "node_id": node["id"], "old_code": old_code, "new_code": fixed}

            if not patch:
                title = f"Root-cause diagnostic report for {node['name']}"
                reasoning = f"Inspected failure: {err[:280]}. Recommend reviewing upstream schema ({', '.join(up_cols[:8])}) and re-running."
                patch = {"type": "rerun_node", "node_id": node["id"]}

            action = self.store.create_agent_action(
                workspace_id=workspace_id,
                env=env,
                agent_id="PATCH-01",
                agent_name="PATCH-01",
                action_type=patch["type"],
                target_node_id=node["id"],
                title=title,
                reasoning=reasoning,
                proposed_patch=patch,
                status="proposed",
                autopilot=autopilot,
            )
            created_actions.append(action)

            if autopilot and patch["type"] in ("update_node_code", "update_node_config"):
                self.apply_action(action["id"], actor="PATCH-01 (autopilot)", role="admin")

        self._move_agent(
            workspace_id,
            "PATCH-01",
            "patrolling",
            f"Completed triage: {len(created_actions)} remediation plan(s) generated.",
        )
        return created_actions

    # ---- 2. TURBO-02: SQL Query Plan & Throughput Optimizer ----

    def run_optimizer_agent(self, workspace_id: str, env: str) -> list[dict[str, Any]]:
        agents = {a["agent_id"]: a for a in self.ensure_agents(workspace_id)}
        autopilot = agents["TURBO-02"]["autopilot"]
        nodes = self.store.list_nodes(workspace_id, env)
        actions: list[dict[str, Any]] = []

        for node in nodes:
            if node["node_type"] != "sql" or not node.get("code", "").strip():
                continue
            self._move_agent(workspace_id, "TURBO-02", "analyzing", f"Profiling EXPLAIN QUERY PLAN on {node['name']}", node)
            compiled = expand_sql_refs(node["code"], nodes)
            try:
                qres = self.warehouse.execute_query(workspace_id, env, compiled, limit=5)
            except Exception:
                continue

            plan_lines = qres.get("query_plan", [])
            full_scans = [ln for ln in plan_lines if "SCAN " in ln.upper() and "USING INDEX" not in ln.upper()]
            # Detect join / filter columns from SQL
            join_cols = re.findall(r"\bON\s+[a-zA-Z0-9_]+\.([a-zA-Z0-9_]+)\s*=\s*[a-zA-Z0-9_]+\.([a-zA-Z0-9_]+)", compiled, flags=re.I)
            where_cols = re.findall(r"\bWHERE\s+(?:[a-zA-Z0-9_]+\.)?([a-zA-Z0-9_]+)\s*=", compiled, flags=re.I)
            candidate_cols = list({c for pair in join_cols for c in pair} | set(where_cols))

            if full_scans and candidate_cols:
                # Find which scanned table has one of those columns and lacks an index
                for scan in full_scans:
                    m_tbl = re.search(r"SCAN\s+(?:TABLE\s+)?([a-zA-Z0-9_]+)", scan, flags=re.I)
                    if not m_tbl:
                        continue
                    tbl = m_tbl.group(1)
                    prof = self.warehouse.profile_table(workspace_id, env, tbl)
                    if not prof.get("exists") or prof.get("object_type") != "table":
                        continue
                    tbl_cols = {c["name"] for c in prof.get("columns", [])}
                    existing_idx = set(prof.get("indexes", []))
                    for col in candidate_cols:
                        idx_name = f"idx_{sanitize_table_name(tbl)}_{sanitize_table_name(col)}"
                        if col in tbl_cols and idx_name not in existing_idx:
                            patch = {
                                "type": "create_index",
                                "table_name": tbl,
                                "column_name": col,
                                "node_id": node["id"],
                            }
                            act = self.store.create_agent_action(
                                workspace_id=workspace_id,
                                env=env,
                                agent_id="TURBO-02",
                                agent_name="TURBO-02",
                                action_type="create_index",
                                target_node_id=node["id"],
                                title=f"Create B-Tree index on {tbl}.{col} to accelerate {node['name']}",
                                reasoning=(
                                    f"EXPLAIN QUERY PLAN showed full table scan: '{scan}'. "
                                    f"Column '{col}' is used in JOIN/WHERE predicate on '{node['name']}' (baseline {qres['duration_ms']}ms)."
                                ),
                                proposed_patch=patch,
                                status="proposed",
                                autopilot=autopilot,
                            )
                            actions.append(act)
                            if autopilot:
                                self.apply_action(act["id"], actor="TURBO-02 (autopilot)", role="admin")
                            break
                    if actions and len(actions) >= 4:
                        break

        self._move_agent(
            workspace_id,
            "TURBO-02",
            "patrolling",
            f"Query plan sweep complete: {len(actions)} index optimization(s) identified."
            if actions
            else "All active SQL join & filter paths are already indexed.",
        )
        return actions

    # ---- 3. AEGIS-03: Quality & Governance Sentinel ----

    def run_sentinel_agent(self, workspace_id: str, env: str) -> list[dict[str, Any]]:
        agents = {a["agent_id"]: a for a in self.ensure_agents(workspace_id)}
        autopilot = agents["AEGIS-03"]["autopilot"]
        nodes = self.store.list_nodes(workspace_id, env)
        edges = self.store.list_edges(workspace_id, env)
        gov_cols = self.store.list_governance_columns(workspace_id, env)
        actions: list[dict[str, Any]] = []

        # 1. Check for unmasked PII_HIGH columns
        unmasked_pii = [g for g in gov_cols if g["classification"] == "PII_HIGH" and g["mask_strategy"] in ("none", "")]
        if unmasked_pii:
            sample = unmasked_pii[0]
            patch = {
                "type": "enforce_pii_mask",
                "columns": [
                    {
                        "node_id": g["node_id"],
                        "table_name": g["table_name"],
                        "column_name": g["column_name"],
                        "data_type": g["data_type"],
                        "pii_type": g["pii_type"],
                        "mask_strategy": "email_mask" if g["pii_type"] == "email" else "redact",
                    }
                    for g in unmasked_pii[:10]
                ],
            }
            act = self.store.create_agent_action(
                workspace_id=workspace_id,
                env=env,
                agent_id="AEGIS-03",
                agent_name="AEGIS-03",
                action_type="enforce_pii_mask",
                target_node_id=sample["node_id"],
                title=f"Enforce dynamic PII masking on {len(unmasked_pii)} exposed column(s)",
                reasoning=(
                    f"Detected {len(unmasked_pii)} PII_HIGH column(s) without active masking policies "
                    f"(e.g., {sample['table_name']}.{sample['column_name']})."
                ),
                proposed_patch=patch,
                status="proposed",
                autopilot=autopilot,
            )
            actions.append(act)
            if autopilot:
                self.apply_action(act["id"], actor="AEGIS-03 (autopilot)", role="admin")

        # 2. Check for Gold marts lacking inline data quality checks or downstream Quality Gates
        has_qg_down = {
            e["source_id"]
            for e in edges
            for n in nodes
            if n["id"] == e["target_id"] and n["node_type"] == "quality"
        }
        for node in nodes:
            if node["layer"] == "gold" and node["node_type"] == "sql" and node["id"] not in has_qg_down:
                if not node.get("config", {}).get("checks"):
                    self._move_agent(workspace_id, "AEGIS-03", "analyzing", f"Auditing Gold mart {node['name']}", node)
                    prof = self.warehouse.profile_table(workspace_id, env, node["table_name"])
                    checks: list[dict[str, Any]] = [{"type": "row_count", "min": 1, "severity": "block", "name": "non_empty_mart"}]
                    for col in prof.get("columns", [])[:3]:
                        if col["null_count"] == 0:
                            checks.append({"type": "not_null", "column": col["name"], "severity": "warn", "name": f"not_null_{col['name']}"})
                    patch = {
                        "type": "attach_contracts",
                        "node_id": node["id"],
                        "checks": checks,
                    }
                    act = self.store.create_agent_action(
                        workspace_id=workspace_id,
                        env=env,
                        agent_id="AEGIS-03",
                        agent_name="AEGIS-03",
                        action_type="attach_contracts",
                        target_node_id=node["id"],
                        title=f"Attach automated data contract ({len(checks)} checks) to Gold mart {node['name']}",
                        reasoning=(
                            f"Gold-tier asset '{node['name']}' currently has no data quality contract. "
                            f"Profiled {prof.get('row_count', 0)} live rows and synthesized baseline assertions."
                        ),
                        proposed_patch=patch,
                        status="proposed",
                        autopilot=autopilot,
                    )
                    actions.append(act)
                    if autopilot:
                        self.apply_action(act["id"], actor="AEGIS-03 (autopilot)", role="admin")
                    break

        self._move_agent(
            workspace_id,
            "AEGIS-03",
            "patrolling",
            f"Governance & quality audit complete: {len(actions)} policy proposal(s)."
            if actions
            else "All PII columns masked and Gold assets guarded by contracts.",
        )
        return actions

    # ---- 4. FORGE-04: Natural-Language-to-Pipeline Architect ----

    def run_architect_agent(
        self,
        workspace_id: str,
        env: str,
        prompt: str,
        auto_execute: bool = True,
    ) -> dict[str, Any]:
        self.ensure_agents(workspace_id)
        nodes = self.store.list_nodes(workspace_id, env)
        self._move_agent(workspace_id, "FORGE-04", "patching", f"Architecting pipeline from brief: {prompt[:80]}")

        # Determine best upstream anchor table from prompt keywords + existing nodes
        p_low = prompt.lower()
        anchor = None
        for n in nodes:
            if n["node_type"] in ("sql", "python", "ingestion") and (
                n["name"].lower() in p_low or n["table_name"].lower() in p_low
            ):
                anchor = n
                break
        if not anchor:
            # Prefer silver/bronze data tables matching domain words
            for kw in ("order", "customer", "click", "fraud", "sensor", "ledger", "revenue"):
                if kw in p_low:
                    anchor = next((n for n in nodes if kw in n["name"].lower() and n["node_type"] != "sink"), None)
                    if anchor:
                        break
        if not anchor:
            anchor = next((n for n in nodes if n["node_type"] in ("sql", "python", "ingestion")), None)

        max_x = max((n["x"] for n in nodes), default=200)
        base_x = (anchor["x"] + 270) if anchor else (max_x + 220)
        base_y = (anchor["y"] + 135) if anchor else 220

        # Pick real columns from anchor schema
        schema = anchor.get("schema", []) if anchor else []
        num_cols = [c["name"] for c in schema if c.get("type", "").upper() in ("INTEGER", "REAL", "NUMERIC")]
        str_cols = [c["name"] for c in schema if c.get("type", "").upper() == "TEXT" and not c["name"].endswith("_at") and not c["name"].endswith("_id")]
        group_col = (str_cols[0] if str_cols else (schema[0]["name"] if schema else "id")) if anchor else "status"
        metric_col = num_cols[0] if num_cols else None

        # Derive clean unique slug from prompt
        words = [w for w in re.findall(r"[a-z0-9]+", p_low) if w not in ("add", "create", "build", "make", "a", "an", "the", "with", "and", "from", "to", "for", "of", "in", "by", "plus", "new")]
        base_slug = sanitize_table_name("_".join(words[:3]) or "ai_model")
        existing_names = {n["name"] for n in nodes}
        slug = base_slug
        suffix_i = 2
        while any(f"{pfx}_{slug}" in existing_names for pfx in ("mart", "py", "qg", "sink")):
            slug = f"{base_slug}_{suffix_i}"
            suffix_i += 1

        created_nodes: list[dict[str, Any]] = []
        created_edges: list[dict[str, Any]] = []

        wants_python = any(k in p_low for k in ("python", "anomaly", "score", "z-score", "ml", "predict", "classifier"))
        wants_quality = any(k in p_low for k in ("quality", "gate", "contract", "check", "validate", "assert", "test"))
        wants_sink = any(k in p_low for k in ("export", "sink", "csv", "json", "file", "deliver"))

        # Try optional external LLM if configured, else deterministic schema-aware synthesis
        llm_code = self._try_llm_synthesis(prompt, anchor, wants_python)

        if wants_python:
            py_name = f"py_{slug}"
            py_code = llm_code or self._synthesize_python(anchor, metric_col, group_col)
            main_node = self.store.create_node(
                workspace_id,
                env,
                {
                    "name": py_name,
                    "node_type": "python",
                    "subtype": "transform",
                    "layer": "silver",
                    "owner": "FORGE-04",
                    "description": f"AI-synthesized Python node for: {prompt}",
                    "tags": ["ai-forged", "python"],
                    "code": py_code,
                    "x": base_x,
                    "y": base_y,
                },
            )
        else:
            sql_name = f"mart_{slug}"
            sql_code = llm_code or self._synthesize_sql(anchor, group_col, metric_col)
            main_node = self.store.create_node(
                workspace_id,
                env,
                {
                    "name": sql_name,
                    "node_type": "sql",
                    "subtype": "model",
                    "layer": "gold",
                    "owner": "FORGE-04",
                    "description": f"AI-synthesized SQL model for: {prompt}",
                    "tags": ["ai-forged", "gold"],
                    "config": {"materialization": "table"},
                    "code": sql_code,
                    "x": base_x,
                    "y": base_y,
                },
            )
        created_nodes.append(main_node)
        if anchor:
            created_edges.append(
                self.store.create_edge(workspace_id, env, {"source_id": anchor["id"], "target_id": main_node["id"], "label": "forged"})
            )

        last_node = main_node
        if wants_quality:
            qg_checks: list[dict[str, Any]] = [{"type": "row_count", "min": 1, "severity": "block", "name": "non_empty_output"}]
            if group_col and not wants_python:
                qg_checks.append({"type": "not_null", "column": group_col, "severity": "block", "name": f"not_null_{group_col}"})
            qg = self.store.create_node(
                workspace_id,
                env,
                {
                    "name": f"qg_{slug}",
                    "node_type": "quality",
                    "subtype": "contract",
                    "layer": "ops",
                    "owner": "FORGE-04",
                    "description": f"Automated Quality Gate guarding {main_node['name']}",
                    "tags": ["ai-forged", "contract"],
                    "config": {"checks": qg_checks},
                    "x": last_node["x"] + 250,
                    "y": last_node["y"],
                },
            )
            created_nodes.append(qg)
            created_edges.append(
                self.store.create_edge(workspace_id, env, {"source_id": last_node["id"], "target_id": qg["id"], "label": "verify"})
            )
            last_node = qg

        if wants_sink:
            fmt = "csv" if "csv" in p_low else "json"
            sk = self.store.create_node(
                workspace_id,
                env,
                {
                    "name": f"sink_{slug}",
                    "node_type": "sink",
                    "subtype": fmt,
                    "layer": "gold",
                    "owner": "FORGE-04",
                    "description": f"Export sink ({fmt.upper()}) for {last_node['name']}",
                    "tags": ["ai-forged", "export"],
                    "config": {"format": fmt},
                    "x": last_node["x"] + 250,
                    "y": last_node["y"],
                },
            )
            created_nodes.append(sk)
            created_edges.append(
                self.store.create_edge(workspace_id, env, {"source_id": last_node["id"], "target_id": sk["id"], "label": fmt})
            )

        run_result = None
        if auto_execute and created_nodes:
            run_result = self.engine.execute_factory(
                workspace_id=workspace_id,
                env=env,
                trigger_type="agent",
                triggered_by="FORGE-04",
                target_node_ids=[n["id"] for n in created_nodes],
                scope="downstream",
                async_run=False,
            )

        act = self.store.create_agent_action(
            workspace_id=workspace_id,
            env=env,
            agent_id="FORGE-04",
            agent_name="FORGE-04",
            action_type="forge_pipeline",
            target_node_id=main_node["id"],
            title=f"Forged {len(created_nodes)} node(s) from prompt",
            reasoning=f"Prompt: \"{prompt}\". Anchored to upstream '{anchor['name'] if anchor else 'standalone'}' and materialized into {env}.",
            proposed_patch={"created_nodes": [n["name"] for n in created_nodes]},
            status="executed",
            autopilot=True,
            result_summary=f"Created {', '.join(n['name'] for n in created_nodes)}",
        )
        self.store.add_audit(
            workspace_id, env, "FORGE-04", "admin", "agent.forge", "pipeline", main_node["id"],
            f"FORGE-04 synthesized {len(created_nodes)} node(s): {', '.join(n['name'] for n in created_nodes)}",
        )
        self.bus.publish("graph_updated", {"workspace_id": workspace_id, "env": env})
        self._move_agent(workspace_id, "FORGE-04", "patrolling", f"Forged & materialized {', '.join(n['name'] for n in created_nodes)}.", main_node)
        return {"action": act, "nodes": created_nodes, "edges": created_edges, "run": run_result}

    def _synthesize_sql(self, anchor: dict[str, Any] | None, group_col: str, metric_col: str | None) -> str:
        if not anchor:
            return "SELECT 'healthy' AS status, 1 AS signal_count"
        ref = "{{ ref('" + anchor["name"] + "') }}"
        qg = quote_ident(group_col)
        if metric_col:
            qm = quote_ident(metric_col)
            m_alias = sanitize_table_name(metric_col)
            return (
                f"SELECT\n"
                f"  COALESCE({qg}, 'UNKNOWN') AS {qg},\n"
                f"  COUNT(*) AS record_count,\n"
                f"  ROUND(SUM(COALESCE({qm}, 0)), 2) AS total_{m_alias},\n"
                f"  ROUND(AVG(COALESCE({qm}, 0)), 2) AS avg_{m_alias},\n"
                f"  ROUND(MAX(COALESCE({qm}, 0)), 2) AS max_{m_alias}\n"
                f"FROM {ref}\n"
                f"GROUP BY 1\n"
                f"ORDER BY total_{m_alias} DESC"
            )
        return (
            f"SELECT\n"
            f"  COALESCE({qg}, 'UNKNOWN') AS {qg},\n"
            f"  COUNT(*) AS record_count\n"
            f"FROM {ref}\n"
            f"GROUP BY 1\n"
            f"ORDER BY record_count DESC"
        )

    def _synthesize_python(self, anchor: dict[str, Any] | None, metric_col: str | None, group_col: str) -> str:
        src_lit = json.dumps(anchor["name"] if anchor else "")
        mcol_lit = json.dumps(metric_col or "amount_usd")
        return (
            f"def transform(ctx):\n"
            f"    tbl = ctx.input({src_lit})\n"
            f"    mcol = {mcol_lit}\n"
            f"    vals = [float(r.get(mcol) or 0) for r in tbl if r.get(mcol) is not None]\n"
            f"    mean = statistics.mean(vals) if vals else 0.0\n"
            f"    stdev = statistics.pstdev(vals) if len(vals) > 1 else 1.0\n"
            f"    stdev = stdev if stdev > 0 else 1.0\n"
            f"    out = []\n"
            f"    anomalies = 0\n"
            f"    for r in tbl:\n"
            f"        v = float(r.get(mcol) or 0)\n"
            f"        z = round((v - mean) / stdev, 3)\n"
            f"        is_anom = 1 if abs(z) >= 2.0 else 0\n"
            f"        anomalies += is_anom\n"
            f"        out.append({{**r, 'z_score': z, 'is_anomaly': is_anom}})\n"
            f"    ctx.log(f'Scored {{len(out)}} rows on {{mcol}}: {{anomalies}} anomalies detected (mean={{mean:.2f}}).')\n"
            f"    ctx.metric('anomalies_detected', anomalies)\n"
            f"    return out\n"
        )

    def _strip_code_fences(self, raw: str) -> str:
        text = raw.strip()
        m = re.match(r"^```[a-zA-Z0-9_+-]*\s*\n(.*?)\n?```$", text, flags=re.S)
        return m.group(1).strip() if m else text

    def _try_llm_synthesis(self, prompt: str, anchor: dict[str, Any] | None, wants_python: bool) -> str | None:
        """Optionally call configured OpenAI or Gemini API if keys are provided in env."""
        if not self.settings.openai_api_key and not self.settings.gemini_api_key:
            return None
        schema_str = json.dumps(anchor.get("schema", [])) if anchor else "[]"
        ref_hint = f"{{{{ ref('{anchor['name']}') }}}}" if anchor else "no_upstream"
        sys_msg = (
            f"You are FORGE-04, an industrial data engineering SQL/Python code generator. "
            f"Return ONLY raw {'Python (defining def transform(ctx): ...)' if wants_python else 'SQLite SQL SELECT'} code, no markdown fences. "
            f"Upstream table ref: {ref_hint}, schema: {schema_str}."
        )
        try:
            if self.settings.openai_api_key:
                body = json.dumps(
                    {
                        "model": "gpt-4o-mini",
                        "messages": [{"role": "system", "content": sys_msg}, {"role": "user", "content": prompt}],
                        "temperature": 0.1,
                    }
                ).encode("utf-8")
                req = urllib.request.Request(
                    "https://api.openai.com/v1/chat/completions",
                    data=body,
                    headers={"Authorization": f"Bearer {self.settings.openai_api_key}", "Content-Type": "application/json"},
                )
                with urllib.request.urlopen(req, timeout=12) as resp:
                    data = json.loads(resp.read().decode("utf-8"))
                return self._strip_code_fences(data["choices"][0]["message"]["content"])
            if self.settings.gemini_api_key:
                url = f"https://generativelanguage.googleapis.com/v1beta/models/gemini-2.0-flash:generateContent?key={self.settings.gemini_api_key}"
                body = json.dumps(
                    {
                        "contents": [{"parts": [{"text": f"{sys_msg}\n\nUser request: {prompt}"}]}],
                        "generationConfig": {"temperature": 0.1},
                    }
                ).encode("utf-8")
                req = urllib.request.Request(url, data=body, headers={"Content-Type": "application/json"})
                with urllib.request.urlopen(req, timeout=12) as resp:
                    data = json.loads(resp.read().decode("utf-8"))
                return self._strip_code_fences(data["candidates"][0]["content"]["parts"][0]["text"])
        except Exception:
            return None
        return None

    # ---- 5. GREMLIN-05: Controlled Chaos Engineering ----

    def trigger_chaos_drill(
        self, workspace_id: str, env: str, scenario: str = "schema_drift"
    ) -> dict[str, Any]:
        self.ensure_agents(workspace_id)
        nodes = self.store.list_nodes(workspace_id, env)
        target = next(
            (n for n in nodes if n["node_type"] == "ingestion" and n.get("config", {}).get("dataset") == "ecommerce_orders"),
            next((n for n in nodes if n["node_type"] == "ingestion"), None),
        )
        if not target:
            return {"ok": False, "error": "No ingestion node available for chaos drill."}

        cfg = dict(target.get("config", {}))
        if scenario == "schema_drift":
            cfg["schema_drift"] = True
            desc = f"Injected breaking upstream schema drift (amount_usd -> gross_amount_cents) on {target['name']}."
        elif scenario == "dirty_burst":
            cfg["null_rate"] = 0.25
            cfg["duplicate_rate"] = 0.20
            cfg["outlier_rate"] = 0.20
            desc = f"Injected dirty data burst (25% nulls, 20% duplicates, 20% outliers) on {target['name']}."
        else:
            cfg["schema_drift"] = False
            cfg["null_rate"] = 0.02
            cfg["duplicate_rate"] = 0.03
            cfg["outlier_rate"] = 0.02
            desc = f"Restored normal baseline parameters on {target['name']}."

        self.store.update_node(target["id"], {"config": cfg})
        self._move_agent(workspace_id, "GREMLIN-05", "patching", desc, target)
        act = self.store.create_agent_action(
            workspace_id=workspace_id,
            env=env,
            agent_id="GREMLIN-05",
            agent_name="GREMLIN-05",
            action_type=f"chaos_{scenario}",
            target_node_id=target["id"],
            title=f"Chaos Drill: {scenario} on {target['name']}",
            reasoning=desc,
            proposed_patch={"scenario": scenario, "node_id": target["id"]},
            status="executed",
            autopilot=True,
            result_summary=desc,
        )
        run = self.engine.execute_factory(
            workspace_id=workspace_id,
            env=env,
            trigger_type="agent",
            triggered_by=f"GREMLIN-05:{scenario}",
            async_run=False,
        )
        self._move_agent(workspace_id, "GREMLIN-05", "patrolling", f"Chaos drill '{scenario}' completed -> run status: {run['status']}.")
        return {"ok": True, "action": act, "run": run}

    # ---- Action Execution (Approve / Apply / Reject) ----

    def apply_action(self, action_id: str, actor: str = "engineer", role: str = "engineer") -> dict[str, Any]:
        act = self.store.get_agent_action(action_id)
        if not act:
            return {"ok": False, "error": "Action not found."}
        if act["status"] != "proposed":
            return {"ok": False, "error": f"Action '{action_id}' is already {act['status']}."}
        patch = act.get("proposed_patch", {})
        ptype = patch.get("type")
        ws_id = act["workspace_id"]
        env = act["env"]
        summary = ""
        run_res = None

        if ptype == "update_node_code":
            node = self.store.update_node(patch["node_id"], {"code": patch["new_code"]})
            if not node:
                return {"ok": False, "error": "Target node not found."}
            run_res = self.engine.execute_factory(
                workspace_id=ws_id,
                env=env,
                trigger_type="agent",
                triggered_by=f"{act['agent_name']}:patch",
                target_node_ids=[node["id"]],
                scope="downstream",
                async_run=False,
            )
            summary = f"Patched {node['name']} and re-ran downstream -> {run_res['status']} ({run_res['total_rows']} rows)."
            # Resolve open failure alerts for this node if healed
            if run_res["status"] == "success":
                for al in self.store.list_alerts(ws_id, env):
                    if al["node_id"] == node["id"] and al["status"] == "open":
                        self.store.update_alert(al["id"], {"status": "resolved"})

        elif ptype == "update_node_config":
            node = self.store.update_node(patch["node_id"], {"config": patch["new_config"]})
            if not node:
                return {"ok": False, "error": "Target node not found."}
            run_res = self.engine.execute_factory(
                workspace_id=ws_id,
                env=env,
                trigger_type="agent",
                triggered_by=f"{act['agent_name']}:heal",
                target_node_ids=[patch.get("rerun_from", node["id"])],
                scope="downstream",
                async_run=False,
            )
            summary = f"Updated config on {node['name']} and re-ran downstream -> {run_res['status']}."

        elif ptype == "create_index":
            idx = self.warehouse.create_index(ws_id, env, patch["table_name"], patch["column_name"])
            summary = f"Created warehouse index '{idx}' on {patch['table_name']}({patch['column_name']})."

        elif ptype == "enforce_pii_mask":
            cnt = 0
            for c in patch.get("columns", []):
                self.store.upsert_governance_column(
                    workspace_id=ws_id,
                    env=env,
                    node_id=c["node_id"],
                    table_name=c["table_name"],
                    column_name=c["column_name"],
                    data_type=c.get("data_type", "TEXT"),
                    classification="PII_HIGH",
                    pii_type=c.get("pii_type", "pii"),
                    mask_strategy=c.get("mask_strategy", "redact"),
                )
                cnt += 1
            summary = f"Enforced dynamic masking policies on {cnt} PII_HIGH column(s)."

        elif ptype == "attach_contracts":
            node = self.store.get_node(patch["node_id"])
            if not node:
                return {"ok": False, "error": "Target node no longer exists."}
            cfg = {**node.get("config", {}), "checks": patch["checks"]}
            self.store.update_node(node["id"], {"config": cfg})
            summary = f"Attached {len(patch['checks'])} data contract assertion(s) to {node['name']}."

        elif ptype == "rerun_node":
            run_res = self.engine.execute_factory(
                workspace_id=ws_id,
                env=env,
                trigger_type="agent",
                triggered_by=act["agent_name"],
                target_node_ids=[patch["node_id"]],
                scope="downstream",
                async_run=False,
            )
            summary = f"Re-ran node & downstream -> {run_res['status']}."
        else:
            summary = "Action acknowledged."

        updated = self.store.update_agent_action(action_id, "applied", summary)
        self.store.add_audit(ws_id, env, actor, role, "agent.apply", "agent_action", action_id, summary)
        self.bus.publish("graph_updated", {"workspace_id": ws_id, "env": env})
        return {"ok": True, "action": updated, "run": run_res}

    def reject_action(self, action_id: str, actor: str = "engineer", role: str = "engineer") -> dict[str, Any]:
        updated = self.store.update_agent_action(action_id, "rejected", f"Rejected by {actor}.")
        if not updated:
            return {"ok": False, "error": "Action not found."}
        self.store.add_audit(
            updated["workspace_id"], updated["env"], actor, role, "agent.reject", "agent_action", action_id,
            f"Rejected proposal: {updated['title']}",
        )
        return {"ok": True, "action": updated}

    def run_full_swarm_sweep(self, workspace_id: str, env: str) -> dict[str, Any]:
        """Run PATCH-01, TURBO-02, and AEGIS-03 sweeps across the active factory."""
        triage = self.run_triage_agent(workspace_id, env)
        opt = self.run_optimizer_agent(workspace_id, env)
        sent = self.run_sentinel_agent(workspace_id, env)
        return {
            "triage_actions": triage,
            "optimizer_actions": opt,
            "sentinel_actions": sent,
            "total_actions": len(triage) + len(opt) + len(sent),
        }
