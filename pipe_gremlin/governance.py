"""Governance: automatic PII scanner, classification catalog, and dynamic RBAC masking."""

from __future__ import annotations

import hashlib
import re
from typing import Any

from .db import MetaStore
from .models import has_permission
from .warehouse import WarehouseManager

EMAIL_RE = re.compile(r"^[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}$")
PHONE_RE = re.compile(r"^\+?[0-9][0-9\-\s\(\)]{7,18}$")
SSN_RE = re.compile(r"^(\d{3}|\*{3})-(\d{2}|\*{2})-\d{4}$")
IPV4_RE = re.compile(r"^(?:\d{1,3}\.){3}\d{1,3}$")
CARD_RE = re.compile(r"^(?:\d{4}|\*{4})[-\s]?(?:\d{4}|\*{4})[-\s]?(?:\d{4}|\*{4})[-\s]?\d{4}$")

NAME_PATTERNS: list[tuple[re.Pattern[str], str, str, str]] = [
    (re.compile(r"(?:^|_)(?:email|e_mail)(?:$|_)", re.I), "PII_HIGH", "email", "email_mask"),
    (re.compile(r"(?:^|_)(?:ssn|social_sec|tax_id)(?:$|_)", re.I), "PII_HIGH", "ssn", "redact"),
    (re.compile(r"(?:^|_)(?:phone|mobile|tel|telephone)(?:$|_)", re.I), "PII_HIGH", "phone", "partial"),
    (re.compile(r"(?:^|_)(?:card|pan|credit_card|iban)(?:$|_)", re.I), "PII_HIGH", "financial_card", "partial"),
    (re.compile(r"(?:^|_)(?:ip_addr|ip_address|client_ip)(?:$|_)", re.I), "CONFIDENTIAL", "ip_address", "hash"),
    (re.compile(r"(?:^|_)(?:full_name|first_name|last_name|customer_name)(?:$|_)", re.I), "PII_HIGH", "person_name", "partial"),
    (re.compile(r"(?:^|_)(?:password|secret|token|api_key)(?:$|_)", re.I), "PII_HIGH", "credential", "redact"),
    (re.compile(r"(?:^|_)(?:amount|revenue|salary|balance|price|ltv)(?:$|_)", re.I), "CONFIDENTIAL", "financial", "none"),
]

MASK_STRICTNESS = {"none": 0, "": 0, "hash": 1, "email_mask": 2, "partial": 2, "redact": 3}


def detect_column_pii(col_name: str, sample_values: list[Any]) -> tuple[str, str, str]:
    """Return (classification, pii_type, mask_strategy)."""
    for pat, cls, ptype, mask in NAME_PATTERNS:
        if pat.search(col_name):
            return cls, ptype, mask

    str_vals = [str(v).strip() for v in sample_values if v is not None and str(v).strip()][:40]
    if not str_vals:
        return "INTERNAL", "", "none"

    n = len(str_vals)
    if sum(1 for v in str_vals if EMAIL_RE.match(v)) / n >= 0.4:
        return "PII_HIGH", "email", "email_mask"
    if sum(1 for v in str_vals if SSN_RE.match(v)) / n >= 0.4:
        return "PII_HIGH", "ssn", "redact"
    if sum(1 for v in str_vals if CARD_RE.match(v)) / n >= 0.4:
        return "PII_HIGH", "financial_card", "partial"
    if sum(1 for v in str_vals if IPV4_RE.match(v)) / n >= 0.5:
        return "CONFIDENTIAL", "ip_address", "hash"
    if sum(1 for v in str_vals if PHONE_RE.match(v)) / n >= 0.5:
        return "PII_HIGH", "phone", "partial"

    return "INTERNAL", "", "none"


def mask_value(value: Any, strategy: str) -> Any:
    if value is None or strategy in ("none", ""):
        return value
    s = str(value)
    if strategy == "redact":
        return "[REDACTED]"
    if strategy == "email_mask":
        if "@" in s:
            local, dom = s.split("@", 1)
            prefix = local[:2] if len(local) >= 2 else local[:1]
            return f"{prefix}***@{dom}"
        return "***@***"
    if strategy == "partial":
        if len(s) <= 4:
            return "****"
        return f"{s[:2]}{'*' * min(6, len(s) - 4)}{s[-2:]}"
    if strategy == "hash":
        return "sha256:" + hashlib.sha256(s.encode("utf-8")).hexdigest()[:12]
    return "[MASKED]"


def scan_node_governance(
    store: MetaStore,
    warehouse: WarehouseManager,
    node: dict[str, Any],
) -> list[dict[str, Any]]:
    """Scan a materialized node's table for PII & update governance catalog."""
    preview = warehouse.read_table(node["workspace_id"], node["env"], node["table_name"], limit=50)
    if not preview.get("exists"):
        return []
    rows = preview["rows"]
    existing = {
        c["column_name"]: c
        for c in store.list_governance_columns(node["workspace_id"], node["env"], node["id"])
    }
    updated: list[dict[str, Any]] = []
    for col in preview.get("schema", []):
        cname = col["name"]
        ctype = col["type"]
        samples = [r.get(cname) for r in rows]
        cls, ptype, mask = detect_column_pii(cname, samples)
        prev = existing.get(cname)
        # Preserve explicit manual overrides (including unmasking a false positive!)
        if prev and (prev.get("manual_override") or prev.get("description") or prev.get("mask_strategy") not in ("none", "")):
            cls = prev["classification"]
            ptype = prev["pii_type"] or ptype
            mask = prev["mask_strategy"]
        rec = store.upsert_governance_column(
            workspace_id=node["workspace_id"],
            env=node["env"],
            node_id=node["id"],
            table_name=node["table_name"],
            column_name=cname,
            data_type=ctype,
            classification=cls,
            pii_type=ptype,
            mask_strategy=mask,
            manual_override=bool(prev and prev.get("manual_override")),
        )
        updated.append(rec)
    return updated


def apply_dynamic_masking(
    store: MetaStore,
    workspace_id: str,
    env: str,
    role: str,
    columns: list[str],
    rows: list[dict[str, Any]],
    node_id: str | None = None,
) -> tuple[list[dict[str, Any]], list[str]]:
    """Apply server-side PII masking when role lacks `unmask_pii` permission."""
    if has_permission(role, "unmask_pii"):
        return rows, []

    gov_cols = store.list_governance_columns(workspace_id, env, node_id=node_id)
    if node_id is not None and not gov_cols:
        # Fallback to environment-wide policies if a node hasn't been individually cataloged yet
        gov_cols = store.list_governance_columns(workspace_id, env, node_id=None)

    mask_map: dict[str, str] = {}
    for g in gov_cols:
        strat = g.get("mask_strategy") or "none"
        if strat != "none":
            key = g["column_name"].lower()
            prev = mask_map.get(key, "none")
            if MASK_STRICTNESS.get(strat, 1) >= MASK_STRICTNESS.get(prev, 0):
                mask_map[key] = strat

    # Resolve per-result-column strategy (case-insensitive + live value-based PII fallback for SQL aliases)
    col_strategies: dict[str, str] = {}
    for c in columns:
        strat = mask_map.get(c.lower())
        if not strat and rows:
            _, _, detected_mask = detect_column_pii(c, [r.get(c) for r in rows[:30]])
            if detected_mask != "none":
                strat = detected_mask
        if strat and strat != "none":
            col_strategies[c] = strat

    masked_cols = [c for c in columns if c in col_strategies]
    if not masked_cols:
        return rows, []

    out_rows = []
    for r in rows:
        nr = dict(r)
        for c in masked_cols:
            if c in nr:
                nr[c] = mask_value(nr[c], col_strategies[c])
        out_rows.append(nr)
    return out_rows, masked_cols


def mask_profile_stats(
    store: MetaStore,
    workspace_id: str,
    env: str,
    role: str,
    profile: dict[str, Any],
    node_id: str | None = None,
) -> dict[str, Any]:
    """Mask min, max, and top_values in table column profiles for non-privileged roles."""
    if has_permission(role, "unmask_pii") or not profile.get("exists"):
        return profile

    gov_cols = store.list_governance_columns(workspace_id, env, node_id=node_id)
    if node_id is not None and not gov_cols:
        gov_cols = store.list_governance_columns(workspace_id, env, node_id=None)
    mask_map: dict[str, str] = {}
    for g in gov_cols:
        strat = g.get("mask_strategy") or "none"
        if strat != "none":
            key = g["column_name"].lower()
            if MASK_STRICTNESS.get(strat, 1) >= MASK_STRICTNESS.get(mask_map.get(key, "none"), 0):
                mask_map[key] = strat

    masked_columns = []
    for col in profile.get("columns", []):
        c_copy = dict(col)
        strat = mask_map.get(col["name"].lower())
        if not strat:
            samples = [tv.get("value") for tv in col.get("top_values", [])]
            _, _, det_mask = detect_column_pii(col["name"], samples)
            if det_mask != "none":
                strat = det_mask
        if strat and strat != "none":
            c_copy["min"] = mask_value(c_copy.get("min"), strat)
            c_copy["max"] = mask_value(c_copy.get("max"), strat)
            c_copy["top_values"] = [
                {"value": mask_value(tv.get("value"), strat), "count": tv.get("count")}
                for tv in col.get("top_values", [])
            ]
            c_copy["masked"] = True
        masked_columns.append(c_copy)
    return {**profile, "columns": masked_columns}
