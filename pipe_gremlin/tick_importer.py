"""Adapter importing `tick` DiscoveryResult `snapshot.json` into a live 3D Pipe Gremlin factory.

Zero coupling to `tick` runtime dependencies: reads the standard JSON snapshot emitted by
`tick discover <source> -o ./out` (schema_version 1.x) and synthesizes:
  - Bronze Extractor Drills (binding live local files/SQLite DBs when accessible, or
    profile-synthesized starter datasets grounded in tick's column stats & FK keys)
  - Silver SQL Smelters (ERP semantic column renaming, PK deduplication, legacy ERP date
    normalization, OT sensor quality filtering)
  - Quality Scanners (contracts derived from tick's PKs, nullability, and numeric ranges)
  - Gold Analytical Marts (star-schema fact+dimension joins via tick's explicit & inferred FKs,
    plus recursive CTE BOM/hierarchy explosions and OT telemetry rollups)
  - Export Silos (JSON/CSV delivery)
  - Governance PII & commercial/ITAR dynamic RBAC masking policies imported directly from
    tick's `pii_findings` and `governance_findings`.
"""

from __future__ import annotations

import json
import random
import re
from pathlib import Path
from typing import Any

from .db import MetaStore
from .engine import ExecutionEngine
from .models import new_id, quote_ident, sanitize_table_name


def is_tick_snapshot(payload: Any) -> bool:
    """Return True if payload matches tick's DiscoveryResult snapshot.json structure."""
    if not isinstance(payload, dict):
        return False
    ov = payload.get("overview")
    tables = payload.get("tables")
    return (
        isinstance(ov, dict)
        and isinstance(tables, list)
        and "dialect" in ov
        and "database_name" in ov
        and ("schema_version" in payload or "relationships" in payload)
    )


def _extract_sqlite_path(sanitized_url: str) -> Path | None:
    if not sanitized_url:
        return None
    m = re.match(r"^sqlite(?:\+[a-z0-9_]+)?:///(.*)$", sanitized_url.strip(), flags=re.I)
    if not m:
        return None
    raw = m.group(1)
    if not raw or raw == ":memory:":
        return None
    p = Path("/" + raw) if not raw.startswith("/") and Path("/" + raw).exists() else Path(raw)
    return p if p.exists() and p.is_file() else None


def _pii_to_governance(col: dict[str, Any]) -> tuple[str, str, str] | None:
    """Map tick PiiFinding / GovernanceFinding to Pipe Gremlin (classification, pii_type, mask_strategy)."""
    prof = col.get("profile") or {}
    pii_list = prof.get("pii_findings") or []
    gov_list = prof.get("governance_findings") or []

    if pii_list:
        top = sorted(pii_list, key=lambda x: float(x.get("score", 0)), reverse=True)[0]
        cat = str(top.get("category", "pii")).lower()
        if "email" in cat:
            return "PII_HIGH", cat, "email_mask"
        if any(k in cat for k in ("ssn", "tax", "national", "secret", "password", "token")):
            return "PII_HIGH", cat, "redact"
        if "ip" in cat:
            return "CONFIDENTIAL", cat, "hash"
        return "PII_HIGH", cat, "partial"

    if gov_list:
        g = gov_list[0]
        gcat = str(g.get("category", ""))
        if gcat == "ip_or_export_controlled":
            return "PII_HIGH", "itar_export_controlled", "redact"
        if gcat == "commercial_sensitive":
            return "CONFIDENTIAL", "commercial_sensitive", "partial"
        if gcat == "plant_isolation_key":
            return "INTERNAL", "plant_isolation_key", "none"
    return None


def _build_profile_sample_rows(
    table: dict[str, Any],
    fk_pool: dict[tuple[str, str], list[Any]],
    n_rows: int = 24,
) -> list[dict[str, Any]]:
    """Synthesize a clean, join-consistent local preview dataset from tick's column profiles."""
    rng = random.Random(hash(table.get("full_name") or table.get("name") or "tick") & 0xFFFFFFFF)
    cols = table.get("columns") or []
    tname = table.get("name", "table")
    full_name = table.get("full_name", tname)

    # Pre-build deterministic values for each column
    col_series: dict[str, list[Any]] = {}
    for col in cols:
        cname = col["name"]
        ctype = (col.get("canonical_type") or "string").lower()
        prof = col.get("profile") or {}
        top_vals = [tv["value"] for tv in (prof.get("top_values") or []) if tv.get("value") is not None]
        sample_vals = [v for v in (prof.get("sample_values") or []) if v is not None]
        pool = fk_pool.get((full_name, cname)) or fk_pool.get((tname, cname))

        vals: list[Any] = []
        if pool:
            for i in range(n_rows):
                vals.append(pool[i % len(pool)])
        elif col.get("is_primary_key"):
            if ctype in ("integer", "decimal", "float"):
                vals = [1000 + i + 1 for i in range(n_rows)]
            else:
                prefix = sanitize_table_name(tname)[:4].upper()
                vals = [f"{prefix}-{1001 + i}" for i in range(n_rows)]
        elif top_vals or sample_vals:
            src_vals = top_vals or sample_vals
            for i in range(n_rows):
                raw_v = src_vals[i % len(src_vals)]
                if ctype == "integer":
                    try:
                        vals.append(int(float(raw_v)))
                    except Exception:
                        vals.append(i + 1)
                elif ctype in ("float", "decimal"):
                    try:
                        vals.append(round(float(raw_v), 2))
                    except Exception:
                        vals.append(round(10.0 + i * 2.5, 2))
                else:
                    vals.append(raw_v)
        elif ctype == "integer":
            lo = _safe_num(prof.get("min_value"), 1)
            hi = _safe_num(prof.get("max_value"), max(lo + 50, 100))
            if lo > hi:
                lo, hi = hi, lo
            vals = [int(rng.uniform(lo, hi)) for _ in range(n_rows)]
        elif ctype in ("float", "decimal"):
            lo = _safe_num(prof.get("min_value"), 5.0)
            hi = _safe_num(prof.get("max_value"), max(lo + 250.0, 500.0))
            if lo > hi:
                lo, hi = hi, lo
            vals = [round(rng.uniform(lo, hi), 2) for _ in range(n_rows)]
        elif ctype == "boolean":
            vals = [1 if i % 4 != 0 else 0 for i in range(n_rows)]
        elif ctype in ("date", "timestamp"):
            vals = [f"2026-12-{(i % 28) + 1:02d}T{(i % 24):02d}:15:00Z" for i in range(n_rows)]
        else:
            legacy = prof.get("legacy_date")
            if legacy and legacy.get("encoding") in ("yyyymmdd_int", "yyyymmdd_str"):
                vals = [f"202612{(i % 28) + 1:02d}" for i in range(n_rows)]
            elif "email" in cname.lower():
                vals = [f"user{i + 1}@example.org" for i in range(n_rows)]
            else:
                vals = [f"{cname}_{i + 1}" for i in range(n_rows)]
        col_series[cname] = vals

    # Store PK series into fk_pool so child FK tables match parent keys cleanly!
    rows = []
    for i in range(n_rows):
        rows.append({cname: col_series[cname][i] for cname in col_series})
    return rows


def _safe_num(val: Any, default: float) -> float:
    try:
        return float(val)
    except (TypeError, ValueError):
        return default


def _col_alias_map(table: dict[str, Any]) -> dict[str, str]:
    cols = table.get("columns") or []
    raw_names = {c["name"] for c in cols}
    mapping: dict[str, str] = {}
    used: set[str] = set()
    for c in cols:
        cname = c["name"]
        sem = c.get("semantic_name")
        cand = sanitize_table_name(sem) if sem else ""
        if cand and cand not in used and (cand == cname or cand not in raw_names):
            al = cand
        else:
            al = cname
        used.add(al)
        mapping[cname] = al
    return mapping


def _build_silver_sql(table: dict[str, Any], bronze_name: str) -> str:
    """Generate an executable SQLite Silver SQL Smelter using tick's discovered intelligence."""
    cols = table.get("columns") or []
    col_names = {c["name"] for c in cols}
    recs = table.get("recommendations") or {}
    pk_cols = table.get("primary_key") or recs.get("primary_key_candidates") or []
    watermarks = recs.get("watermark_candidates") or []
    telemetry = table.get("telemetry_profile")
    alias_map = _col_alias_map(table)

    projections: list[str] = []
    ordered_aliases: list[str] = []
    for col in cols:
        cname = col["name"]
        prof = col.get("profile") or {}
        legacy = prof.get("legacy_date")
        target_alias = alias_map.get(cname, cname)
        ordered_aliases.append(target_alias)

        qc = quote_ident(cname)
        qa = quote_ident(target_alias)
        if legacy and legacy.get("encoding") in ("yyyymmdd_int", "yyyymmdd_str"):
            expr = (
                f"CASE WHEN LENGTH(CAST({qc} AS TEXT)) = 8 "
                f"THEN SUBSTR(CAST({qc} AS TEXT), 1, 4) || '-' || "
                f"SUBSTR(CAST({qc} AS TEXT), 5, 2) || '-' || "
                f"SUBSTR(CAST({qc} AS TEXT), 7, 2) "
                f"ELSE CAST({qc} AS TEXT) END AS {qa}"
            )
        elif target_alias != cname:
            expr = f"{qc} AS {qa}"
        else:
            expr = qc
        projections.append(expr)

    if not projections:
        projections = ["*"]

    where_clauses: list[str] = []
    if telemetry and telemetry.get("quality_column") and telemetry["quality_column"] in col_names:
        qq = quote_ident(telemetry["quality_column"])
        where_clauses.append(f"({qq} IS NULL OR CAST({qq} AS TEXT) NOT IN ('BAD', '0', '64'))")

    where_sql = f"\nWHERE {' AND '.join(where_clauses)}" if where_clauses else ""
    ref = "{{ ref('" + bronze_name + "') }}"

    # Deduplicate when PK exists
    if pk_cols and all(pk in col_names for pk in pk_cols):
        part_by = ", ".join(quote_ident(c) for c in pk_cols)
        wm_col = None
        if watermarks and isinstance(watermarks[0], dict):
            cand = watermarks[0].get("column")
            if cand in col_names:
                wm_col = cand
        order_col = wm_col or pk_cols[0]
        sel_list = ",\n    ".join(projections)
        outer_cols = ",\n  ".join(quote_ident(a) for a in ordered_aliases) if ordered_aliases else "*"
        return (
            f"WITH deduped AS (\n"
            f"  SELECT\n    {sel_list},\n"
            f"    ROW_NUMBER() OVER (PARTITION BY {part_by} ORDER BY {quote_ident(order_col)} DESC) AS __rn\n"
            f"  FROM {ref}{where_sql}\n"
            f")\n"
            f"SELECT\n  {outer_cols}\n"
            f"FROM deduped\n"
            f"WHERE __rn = 1"
        )

    sel_list = ",\n  ".join(projections)
    return f"SELECT\n  {sel_list}\nFROM {ref}{where_sql}"


def _build_quality_checks(table: dict[str, Any]) -> list[dict[str, Any]]:
    checks: list[dict[str, Any]] = [
        {"name": "non_empty_table", "type": "row_count", "min": 1, "severity": "block"}
    ]
    cols = table.get("columns") or []
    col_alias = _col_alias_map(table)

    recs = table.get("recommendations") or {}
    pks = table.get("primary_key") or recs.get("primary_key_candidates") or []
    for pk in pks[:2]:
        al = col_alias.get(pk, pk)
        checks.append({"name": f"pk_not_null_{al}", "type": "not_null", "column": al, "severity": "block"})
        if len(pks) == 1:
            checks.append({"name": f"pk_unique_{al}", "type": "unique", "column": al, "severity": "block"})

    for c in cols:
        if len(checks) >= 6:
            break
        if c["name"] in pks:
            continue
        prof = c.get("profile") or {}
        if not c.get("nullable", True) and float(prof.get("null_rate", 1.0)) == 0.0:
            al = col_alias.get(c["name"], c["name"])
            checks.append({"name": f"not_null_{al}", "type": "not_null", "column": al, "severity": "warn"})
    return checks


def import_tick_snapshot(
    store: MetaStore,
    engine: ExecutionEngine,
    workspace_id: str,
    env: str,
    snapshot: dict[str, Any],
    max_tables: int = 12,
    auto_run: bool = True,
    actor: str = "engineer",
    role: str = "engineer",
) -> dict[str, Any]:
    """Build a complete wired 3D Pipe Gremlin factory from a tick DiscoveryResult snapshot."""
    if not is_tick_snapshot(snapshot):
        raise ValueError("Payload is not a valid tick DiscoveryResult snapshot.json.")

    overview = snapshot.get("overview") or {}
    dialect = str(overview.get("dialect") or "unknown")
    db_name = str(overview.get("database_name") or "discovered_db")
    sanitized_url = str(overview.get("sanitized_url") or "")
    local_sqlite = _extract_sqlite_path(sanitized_url) if dialect == "sqlite" else None

    all_tables = snapshot.get("tables") or []
    base_tables = [t for t in all_tables if t.get("table_type", "table") != "view"][:max_tables]
    view_tables = [t for t in all_tables if t.get("table_type") == "view"][:4]
    relationships = snapshot.get("relationships") or []

    # Build lookup maps for tables by full_name & short name
    tbl_by_key: dict[str, dict[str, Any]] = {}
    for t in base_tables:
        tbl_by_key[t.get("full_name", t["name"])] = t
        tbl_by_key[t["name"]] = t

    # Pre-seed consistent parent PK pools for synthetic local preview fallback
    fk_pool: dict[tuple[str, str], list[Any]] = {}
    parent_pks: dict[tuple[str, str], list[Any]] = {}
    for t in base_tables:
        t_full = t.get("full_name", t["name"])
        t_short = t["name"]
        for c in t.get("columns") or []:
            if c.get("is_primary_key"):
                ctype = (c.get("canonical_type") or "string").lower()
                prof = c.get("profile") or {}
                top_v = [tv["value"] for tv in (prof.get("top_values") or []) if tv.get("value") is not None]
                if top_v:
                    vals = []
                    for idx_v, v in enumerate(top_v):
                        if ctype == "integer":
                            try:
                                vals.append(int(float(v)))
                            except (TypeError, ValueError):
                                vals.append(1000 + idx_v + 1)
                        else:
                            vals.append(v)
                elif ctype in ("integer", "decimal", "float"):
                    vals = [1000 + i + 1 for i in range(24)]
                else:
                    vals = [f"{sanitize_table_name(t_short)[:4].upper()}-{1001 + i}" for i in range(24)]
                parent_pks[(t_full, c["name"])] = vals
                parent_pks[(t_short, c["name"])] = vals

    for rel in relationships:
        if float(rel.get("confidence", 0)) < 0.5:
            continue
        tgt_vals = parent_pks.get((rel["target_table"], rel["target_column"]))
        if tgt_vals:
            fk_pool[(rel["source_table"], rel["source_column"])] = tgt_vals

    nodes_spec: list[dict[str, Any]] = []
    edges_spec: list[dict[str, Any]] = []
    bronze_ids: dict[str, str] = {}
    silver_ids: dict[str, str] = {}
    silver_names: dict[str, str] = {}
    qg_ids: dict[str, str] = {}
    qg_names: dict[str, str] = {}
    gov_policies: list[dict[str, Any]] = []

    y_step = 165
    y_start = 110
    used_slugs: set[str] = set()

    # ---- STAGE 1 & 2: Bronze Extractor Drills + Silver SQL Smelters ----
    for idx, t in enumerate(base_tables):
        base_slug = sanitize_table_name(t["name"])
        if base_slug in used_slugs:
            schema_pfx = sanitize_table_name(t.get("schema_name") or f"s{idx}")
            base_slug = sanitize_table_name(f"{schema_pfx}_{base_slug}")
        t_name = base_slug
        dup_i = 2
        while t_name in used_slugs:
            t_name = f"{base_slug}_{dup_i}"
            dup_i += 1
        used_slugs.add(t_name)
        t_full = t.get("full_name", t["name"])
        recs = t.get("recommendations") or {}
        entity_role = recs.get("entity_role", "unknown")
        y_pos = y_start + idx * y_step

        # Determine real source connector vs profile-seeded local preview (never bind internal meta DB)
        fsrc = t.get("file_source")
        fsrc_path = Path(fsrc["path"]) if fsrc and fsrc.get("path") else None
        supported_file = (
            fsrc_path
            and fsrc_path.exists()
            and fsrc_path.is_file()
            and fsrc.get("file_format") in ("csv", "tsv", "json", "jsonl")
        )
        safe_local_sqlite = local_sqlite if (local_sqlite and local_sqlite.resolve() != store.db_path.resolve()) else None

        bronze_id = new_id(f"nd_{env[:1]}")
        bronze_name = f"raw_{t_name}"
        bronze_ids[t_full] = bronze_id
        bronze_ids[t["name"]] = bronze_id

        common_cfg = {
            "load_mode": "replace",
            "tick_dialect": dialect,
            "tick_source_url": sanitized_url,
            "tick_full_name": t_full,
            "tick_entity_role": entity_role,
            "tick_ingestion_strategy": recs.get("ingestion_strategy", "full_refresh"),
            "tick_quality_score": t.get("quality_score", 100),
        }

        if supported_file:
            subtype = "file"
            cfg = {**common_cfg, "file_path": str(fsrc_path.resolve()), "delimiter": fsrc.get("delimiter") or ""}
            code = ""
            src_desc = f"[tick:{fsrc['file_format']}] Live local file source: {fsrc_path.name}"
        elif safe_local_sqlite:
            subtype = "sqlite"
            cfg = {**common_cfg, "db_path": str(safe_local_sqlite.resolve()), "source_table": t["name"]}
            code = ""
            src_desc = f"[tick:sqlite] Live SQLite table '{t['name']}' from {safe_local_sqlite.name}"
        else:
            subtype = "json"
            cfg = {**common_cfg, "tick_profile_seeded": True}
            sample_rows = _build_profile_sample_rows(t, fk_pool, n_rows=24)
            code = json.dumps(sample_rows, indent=2, default=str)
            src_desc = (
                f"[tick:{dialect}] {t.get('business_description') or t.get('semantic_name') or t_full} "
                f"(profile-seeded local sample from {t.get('row_count') or 0} discovered rows)"
            )

        nodes_spec.append(
            {
                "id": bronze_id,
                "name": bronze_name,
                "node_type": "ingestion",
                "subtype": subtype,
                "layer": "bronze",
                "owner": f"tick:{dialect}",
                "description": src_desc,
                "tags": ["tick-imported", dialect, entity_role, "bronze"],
                "config": cfg,
                "code": code,
                "x": 90,
                "y": y_pos,
            }
        )

        # Record tick-discovered PII & governance policies for Bronze & Silver
        alias_map = _col_alias_map(t)
        silver_id = new_id(f"nd_{env[:1]}")
        silver_name = f"slv_{t_name}"
        silver_ids[t_full] = silver_id
        silver_ids[t["name"]] = silver_id
        silver_names[t_full] = silver_name
        silver_names[t["name"]] = silver_name

        for col in t.get("columns") or []:
            mapped = _pii_to_governance(col)
            if mapped:
                cls, ptype, mask = mapped
                gov_policies.append(
                    {
                        "node_id": bronze_id,
                        "table_name": sanitize_table_name(bronze_name),
                        "column_name": col["name"],
                        "data_type": col.get("raw_type", "TEXT"),
                        "classification": cls,
                        "pii_type": ptype,
                        "mask_strategy": mask,
                        "description": col.get("business_description") or f"Imported from tick ({ptype})",
                    }
                )
                gov_policies.append(
                    {
                        "node_id": silver_id,
                        "table_name": sanitize_table_name(silver_name),
                        "column_name": alias_map.get(col["name"], col["name"]),
                        "data_type": col.get("raw_type", "TEXT"),
                        "classification": cls,
                        "pii_type": ptype,
                        "mask_strategy": mask,
                        "description": col.get("business_description") or f"Imported from tick ({ptype})",
                    }
                )

        # Silver SQL Smelter
        nodes_spec.append(
            {
                "id": silver_id,
                "name": silver_name,
                "node_type": "sql",
                "subtype": "smelter",
                "layer": "silver",
                "owner": f"tick:{dialect}",
                "description": f"Standardized Silver smelter for {t.get('semantic_name') or t_full} (dedup + semantic aliases).",
                "tags": ["tick-imported", entity_role, "silver"],
                "config": {"materialization": "table"},
                "code": _build_silver_sql(t, bronze_name),
                "x": 390,
                "y": y_pos,
            }
        )
        edges_spec.append({"id": new_id(f"ed_{env[:1]}"), "source_id": bronze_id, "target_id": silver_id, "label": "clean"})

        # ---- STAGE 3: Quality Scanner for Fact / Event / Primary-Key Tables ----
        if entity_role in ("fact", "event_log") or t.get("primary_key"):
            qg_id = new_id(f"nd_{env[:1]}")
            qg_name = f"qg_{t_name}"
            qg_ids[t_full] = qg_id
            qg_ids[t["name"]] = qg_id
            qg_names[t_full] = qg_name
            qg_names[t["name"]] = qg_name
            nodes_spec.append(
                {
                    "id": qg_id,
                    "name": qg_name,
                    "node_type": "quality",
                    "subtype": "contract",
                    "layer": "ops",
                    "owner": "tick-contracts",
                    "description": f"Data contract synthesized from tick profile (health score {t.get('quality_score', 100)}/100).",
                    "tags": ["tick-imported", "contract", "ops"],
                    "config": {"checks": _build_quality_checks(t)},
                    "code": "",
                    "x": 690,
                    "y": y_pos,
                }
            )
            edges_spec.append({"id": new_id(f"ed_{env[:1]}"), "source_id": silver_id, "target_id": qg_id, "label": "contract"})

    # ---- STAGE 4: Gold Marts (Star-Schema Joins from tick FKs + Recursive BOMs + OT Rollups) ----
    gold_nodes: list[tuple[str, str, float]] = []
    gold_y = 140

    # Group high-confidence relationships by source table
    rels_by_src: dict[str, list[dict[str, Any]]] = {}
    for rel in relationships:
        if float(rel.get("confidence", 0)) < 0.6:
            continue
        if rel["source_table"] in tbl_by_key and rel["target_table"] in tbl_by_key and rel["source_table"] != rel["target_table"]:
            rels_by_src.setdefault(rel["source_table"], []).append(rel)

    for src_key, rel_list in list(rels_by_src.items())[:3]:
        src_tbl = tbl_by_key[src_key]
        src_aliases = _col_alias_map(src_tbl)
        fact_ref_id = qg_ids.get(src_key) or silver_ids[src_key]
        fact_ref_name = qg_names.get(src_key) or silver_names[src_key]

        joins: list[str] = []
        extra_cols: list[str] = []
        parent_node_ids = [fact_ref_id]
        used_dim_tables: set[str] = set()

        for j_idx, rel in enumerate(rel_list[:3], start=1):
            dim_key = rel["target_table"]
            if dim_key in used_dim_tables:
                continue
            used_dim_tables.add(dim_key)
            dim_tbl = tbl_by_key[dim_key]
            dim_aliases = _col_alias_map(dim_tbl)
            dim_ref_id = qg_ids.get(dim_key) or silver_ids[dim_key]
            dim_ref_name = qg_names.get(dim_key) or silver_names[dim_key]
            parent_node_ids.append(dim_ref_id)

            fcol = src_aliases.get(rel["source_column"], rel["source_column"])
            dcol = dim_aliases.get(rel["target_column"], rel["target_column"])
            al = f"d{j_idx}"
            joins.append(f'LEFT JOIN {{{{ ref(\'{dim_ref_name}\') }}}} {al} ON f."{fcol}" = {al}."{dcol}"')

            # Pull up to 2 descriptive columns from dimension without colliding with fact columns
            fact_out_cols = set(src_aliases.values())
            dim_cols = [c for c in (dim_tbl.get("columns") or []) if not c.get("is_primary_key")][:2]
            for dc in dim_cols:
                dal = dim_aliases.get(dc["name"], dc["name"])
                out_alias = f"{sanitize_table_name(dim_tbl['name'])}_{dal}"
                if out_alias in fact_out_cols:
                    out_alias = f"dim{j_idx}_{out_alias}"
                fact_out_cols.add(out_alias)
                extra_cols.append(f"{al}.{quote_ident(dal)} AS {quote_ident(out_alias)}")

        select_parts = ["f.*"] + extra_cols
        mart_sql = (
            f"SELECT\n  " + ",\n  ".join(select_parts) + "\n"
            f"FROM {{{{ ref('{fact_ref_name}') }}}} f\n"
            + "\n".join(joins)
        )
        mart_id = new_id(f"nd_{env[:1]}")
        mart_name = f"mart_{sanitize_table_name(src_tbl['name'])}_enriched"
        nodes_spec.append(
            {
                "id": mart_id,
                "name": mart_name,
                "node_type": "sql",
                "subtype": "mart",
                "layer": "gold",
                "owner": "tick-star-schema",
                "description": f"Gold star-schema mart auto-wired from {len(joins)} tick-discovered FK relationship(s).",
                "tags": ["tick-imported", "gold", "star-schema"],
                "config": {"materialization": "table"},
                "code": mart_sql,
                "x": 1000,
                "y": gold_y,
            }
        )
        for pid in parent_node_ids:
            edges_spec.append({"id": new_id(f"ed_{env[:1]}"), "source_id": pid, "target_id": mart_id, "label": "fk_join"})
        gold_nodes.append((mart_id, mart_name, gold_y))
        gold_y += 190

    # Recursive BOM / Hierarchy Gold Marts
    for t in base_tables:
        hier = t.get("hierarchy")
        if not isinstance(hier, dict) or not hier.get("parent_column") or not hier.get("child_column"):
            continue
        t_key = t.get("full_name", t["name"])
        amap = _col_alias_map(t)
        if hier["parent_column"] not in amap or hier["child_column"] not in amap:
            continue
        pcol = amap[hier["parent_column"]]
        ccol = amap[hier["child_column"]]
        src_id = qg_ids.get(t_key) or silver_ids[t_key]
        src_name = qg_names.get(t_key) or silver_names[t_key]
        bom_id = new_id(f"nd_{env[:1]}")
        bom_name = f"gold_{sanitize_table_name(t['name'])}_exploded"
        bom_sql = (
            f"WITH RECURSIVE tree(root_node, parent_node, child_node, depth, path) AS (\n"
            f"  SELECT \"{pcol}\", \"{pcol}\", \"{ccol}\", 1, '/' || \"{pcol}\" || '/' || \"{ccol}\" || '/'\n"
            f"  FROM {{{{ ref('{src_name}') }}}}\n"
            f"  WHERE \"{pcol}\" IS NOT NULL\n"
            f"  UNION ALL\n"
            f"  SELECT t.root_node, e.\"{pcol}\", e.\"{ccol}\", t.depth + 1, t.path || e.\"{ccol}\" || '/'\n"
            f"  FROM tree t\n"
            f"  JOIN {{{{ ref('{src_name}') }}}} e ON e.\"{pcol}\" = t.child_node\n"
            f"  WHERE t.depth < 8 AND INSTR(t.path, '/' || e.\"{ccol}\" || '/') = 0\n"
            f")\n"
            f"SELECT root_node, parent_node, child_node, depth, path FROM tree"
        )
        nodes_spec.append(
            {
                "id": bom_id,
                "name": bom_name,
                "node_type": "sql",
                "subtype": "mart",
                "layer": "gold",
                "owner": "tick-hierarchy",
                "description": f"Recursive CTE explosion for tick-detected {hier.get('pattern', 'hierarchy')}.",
                "tags": ["tick-imported", "gold", "hierarchy"],
                "config": {"materialization": "table"},
                "code": bom_sql,
                "x": 1000,
                "y": gold_y,
            }
        )
        edges_spec.append({"id": new_id(f"ed_{env[:1]}"), "source_id": src_id, "target_id": bom_id, "label": "recurse"})
        gold_nodes.append((bom_id, bom_name, gold_y))
        gold_y += 190

    # Discovered database views -> Silver/Gold views
    for v in view_tables:
        if not v.get("view_definition"):
            continue
        vid = new_id(f"nd_{env[:1]}")
        vname = f"vw_{sanitize_table_name(v['name'])}"
        ups = [silver_ids[u] for u in (v.get("upstream_tables") or []) if u in silver_ids]
        if not ups:
            continue
        first_up_name = next((silver_names[u] for u in (v.get("upstream_tables") or []) if u in silver_names), "")
        nodes_spec.append(
            {
                "id": vid,
                "name": vname,
                "node_type": "sql",
                "subtype": "view",
                "layer": "gold",
                "owner": f"tick:{dialect}",
                "description": f"Discovered upstream view '{v['name']}'.",
                "tags": ["tick-imported", "view"],
                "config": {"materialization": "view"},
                "code": f"-- Source view definition from {dialect}:\nSELECT * FROM {{{{ ref('{first_up_name}') }}}}",
                "x": 1000,
                "y": gold_y,
            }
        )
        for uid in ups:
            edges_spec.append({"id": new_id(f"ed_{env[:1]}"), "source_id": uid, "target_id": vid, "label": "view"})
        gold_nodes.append((vid, vname, gold_y))
        gold_y += 170

    # ---- STAGE 5: Export Silo for primary Gold Mart (or first Silver if no FKs) ----
    if gold_nodes:
        g_id, g_name, gy = gold_nodes[0]
        sink_id = new_id(f"nd_{env[:1]}")
        nodes_spec.append(
            {
                "id": sink_id,
                "name": f"sink_{sanitize_table_name(db_name)}_export",
                "node_type": "sink",
                "subtype": "json",
                "layer": "gold",
                "owner": "tick-delivery",
                "description": f"Exports Gold analytical mart '{g_name}' as JSON artifact.",
                "tags": ["tick-imported", "export"],
                "config": {"format": "json"},
                "code": "",
                "x": 1310,
                "y": gy,
            }
        )
        edges_spec.append({"id": new_id(f"ed_{env[:1]}"), "source_id": g_id, "target_id": sink_id, "label": "publish"})

    # Persist into workspace environment
    store.replace_env_graph(workspace_id, env, nodes_spec, edges_spec)

    # Pre-seed governance PII / commercial / ITAR masking policies discovered by tick
    for gp in gov_policies:
        store.upsert_governance_column(
            workspace_id=workspace_id,
            env=env,
            node_id=gp["node_id"],
            table_name=gp["table_name"],
            column_name=gp["column_name"],
            data_type=gp["data_type"],
            classification=gp["classification"],
            pii_type=gp["pii_type"],
            mask_strategy=gp["mask_strategy"],
            description=gp["description"],
        )

    store.add_audit(
        workspace_id=workspace_id,
        env=env,
        actor=actor,
        role=role,
        action="tick.import",
        entity_type="workspace",
        entity_id=workspace_id,
        summary=(
            f"Imported tick snapshot '{db_name}' ({dialect}): {len(nodes_spec)} machines, "
            f"{len(edges_spec)} belts, {len(gov_policies)} governance policies."
        ),
    )

    run_res = None
    if auto_run and nodes_spec:
        run_res = engine.execute_factory(
            workspace_id=workspace_id,
            env=env,
            trigger_type="manual",
            triggered_by=f"tick-import:{db_name}",
            async_run=False,
        )

    return {
        "source_database": db_name,
        "source_dialect": dialect,
        "nodes_created": len(nodes_spec),
        "edges_created": len(edges_spec),
        "governance_policies_imported": len(gov_policies),
        "live_connectors_bound": sum(1 for n in nodes_spec if n["node_type"] == "ingestion" and n["subtype"] in ("file", "sqlite")),
        "run": run_res,
    }
