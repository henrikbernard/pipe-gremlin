"""Data Quality Gate & Data Contract assertion engine with quarantine tables."""

from __future__ import annotations

import sqlite3
from datetime import datetime, timezone
from typing import Any

from .models import quote_ident, sanitize_table_name
from .warehouse import WarehouseManager


def evaluate_quality_checks(
    warehouse: WarehouseManager,
    workspace_id: str,
    env: str,
    target_table: str,
    checks: list[dict[str, Any]],
    last_upstream_run_at: str | None = None,
    quarantine_table: str | None = None,
) -> dict[str, Any]:
    """Run all configured quality assertions against target_table."""
    tbl = sanitize_table_name(target_table)
    qtbl = quote_ident(tbl)
    db_path = warehouse.db_path(workspace_id, env)
    lock = warehouse._get_lock(f"{workspace_id}:{env}")

    results: list[dict[str, Any]] = []
    quarantine_rows: list[dict[str, Any]] = []
    passed_count = 0
    failed_count = 0
    blocked = False

    with lock:
        conn = sqlite3.connect(str(db_path), timeout=30.0)
        conn.row_factory = sqlite3.Row
        conn.execute("PRAGMA busy_timeout = 10000")
        conn.execute("PRAGMA query_only = ON")
        try:
            exists = conn.execute(
                "SELECT name FROM sqlite_master WHERE type IN ('table','view') AND name=?", (tbl,)
            ).fetchone()
            if not exists:
                return {
                    "passed": False,
                    "blocked": True,
                    "total_checks": len(checks),
                    "passed_checks": 0,
                    "failed_checks": len(checks),
                    "results": [
                        {
                            "name": "table_exists",
                            "type": "existence",
                            "passed": False,
                            "severity": "block",
                            "violations": 1,
                            "message": f"Target table '{tbl}' does not exist in {env} warehouse.",
                        }
                    ],
                    "quarantine_count": 0,
                    "quarantine_table": None,
                }

            total_rows = conn.execute(f"SELECT COUNT(*) FROM {qtbl}").fetchone()[0]
            table_cols = [r["name"] for r in conn.execute(f"PRAGMA table_info({qtbl})").fetchall()]

            for idx, chk in enumerate(checks):
                ctype = chk.get("type", "not_null")
                col = chk.get("column", "")
                qcol = quote_ident(col) if col else ""
                severity = chk.get("severity", "block")
                cname = chk.get("name") or f"{ctype}({col or 'table'})"
                passed = True
                violations = 0
                message = "OK"
                sample_bad: list[dict[str, Any]] = []

                try:
                    if ctype == "not_null":
                        if col not in table_cols:
                            passed, violations, message = False, total_rows, f"Column '{col}' missing from '{tbl}'."
                        else:
                            bad = conn.execute(
                                f"SELECT * FROM {qtbl} WHERE {qcol} IS NULL OR TRIM(CAST({qcol} AS TEXT)) = ''"
                            ).fetchall()
                            violations = len(bad)
                            passed = violations == 0
                            message = (
                                f"{violations} null/empty values in '{col}'."
                                if not passed
                                else f"All {total_rows} rows non-null."
                            )
                            sample_bad = [dict(r) for r in bad[:50]]

                    elif ctype == "unique":
                        if col not in table_cols:
                            passed, violations, message = False, total_rows, f"Column '{col}' missing from '{tbl}'."
                        else:
                            dups = conn.execute(
                                f"SELECT {qcol} AS _k, COUNT(*) AS c FROM {qtbl} GROUP BY {qcol} HAVING c > 1"
                            ).fetchall()
                            violations = sum(r["c"] - 1 for r in dups)
                            passed = violations == 0
                            message = (
                                f"{violations} duplicate rows across {len(dups)} keys in '{col}'."
                                if not passed
                                else f"Column '{col}' is 100% unique ({total_rows} rows)."
                            )
                            if dups:
                                non_null_keys = [r["_k"] for r in dups[:20] if r["_k"] is not None]
                                has_null_dup = any(r["_k"] is None for r in dups)
                                where_parts: list[str] = []
                                q_args: list[Any] = []
                                if non_null_keys:
                                    ph = ",".join("?" for _ in non_null_keys)
                                    where_parts.append(f"{qcol} IN ({ph})")
                                    q_args.extend(non_null_keys)
                                if has_null_dup:
                                    where_parts.append(f"{qcol} IS NULL")
                                if where_parts:
                                    bad = conn.execute(
                                        f"SELECT * FROM {qtbl} WHERE {' OR '.join(where_parts)} LIMIT 50", q_args
                                    ).fetchall()
                                    sample_bad = [dict(r) for r in bad]

                    elif ctype == "range":
                        if col not in table_cols:
                            passed, violations, message = False, total_rows, f"Column '{col}' missing from '{tbl}'."
                        else:
                            min_v = chk.get("min")
                            max_v = chk.get("max")
                            conds = [
                                f"(typeof({qcol}) = 'text' AND TRIM({qcol}) != '' AND CAST({qcol} AS REAL) = 0 AND {qcol} NOT GLOB '*[0]*')"
                            ]
                            args: list[Any] = []
                            if min_v is not None:
                                conds.append(f"CAST({qcol} AS REAL) < ?")
                                args.append(float(min_v))
                            if max_v is not None:
                                conds.append(f"CAST({qcol} AS REAL) > ?")
                                args.append(float(max_v))
                            where = " OR ".join(conds)
                            bad = conn.execute(
                                f"SELECT * FROM {qtbl} WHERE {qcol} IS NOT NULL AND ({where})", args
                            ).fetchall()
                            violations = len(bad)
                            passed = violations == 0
                            message = (
                                f"{violations} rows outside [{min_v}, {max_v}] for '{col}'."
                                if not passed
                                else f"All values within [{min_v}, {max_v}]."
                            )
                            sample_bad = [dict(r) for r in bad[:50]]

                    elif ctype == "accepted_values":
                        allowed = chk.get("values", [])
                        if col not in table_cols:
                            passed, violations, message = False, total_rows, f"Column '{col}' missing from '{tbl}'."
                        elif allowed:
                            ph = ",".join("?" for _ in allowed)
                            bad = conn.execute(
                                f"SELECT * FROM {qtbl} WHERE {qcol} NOT IN ({ph}) OR {qcol} IS NULL", allowed
                            ).fetchall()
                            violations = len(bad)
                            passed = violations == 0
                            message = (
                                f"{violations} rows have disallowed values in '{col}'."
                                if not passed
                                else f"All values match accepted set ({len(allowed)} values)."
                            )
                            sample_bad = [dict(r) for r in bad[:50]]

                    elif ctype == "row_count":
                        min_r = chk.get("min", 1)
                        max_r = chk.get("max")
                        ok_min = total_rows >= int(min_r) if min_r is not None else True
                        ok_max = total_rows <= int(max_r) if max_r is not None else True
                        passed = ok_min and ok_max
                        violations = 0 if passed else 1
                        max_lbl = max_r if max_r is not None else "∞"
                        message = (
                            f"Row count {total_rows} within bounds [{min_r}, {max_lbl}]."
                            if passed
                            else f"Row count {total_rows} breached bounds [{min_r}, {max_lbl}]."
                        )

                    elif ctype == "schema_match":
                        expected = chk.get("columns", [])
                        missing = [c for c in expected if c not in table_cols]
                        passed = len(missing) == 0
                        violations = len(missing)
                        message = (
                            "All expected schema columns present."
                            if passed
                            else f"Missing expected columns: {', '.join(missing)}"
                        )

                    elif ctype == "freshness":
                        max_age = float(chk.get("max_age_seconds", 3600))
                        if not last_upstream_run_at:
                            passed = True
                            message = "Freshness baseline initialized."
                        else:
                            dt = datetime.fromisoformat(last_upstream_run_at.replace("Z", "+00:00"))
                            age = (datetime.now(timezone.utc) - dt).total_seconds()
                            passed = age <= max_age
                            violations = 0 if passed else 1
                            message = (
                                f"Data age {age:.1f}s within SLA {max_age:.0f}s."
                                if passed
                                else f"Stale data: age {age:.1f}s exceeds SLA {max_age:.0f}s."
                            )

                    elif ctype == "custom_sql":
                        sql_expr = (chk.get("sql") or "").strip().rstrip(";")
                        if sql_expr:
                            bad = conn.execute(sql_expr).fetchall()
                            violations = len(bad)
                            passed = violations == 0
                            message = (
                                f"Custom SQL check returned {violations} violating rows."
                                if not passed
                                else "Custom SQL assertion passed (0 violations)."
                            )
                            sample_bad = [dict(r) for r in bad[:50]]

                    else:
                        passed = False
                        violations = 1
                        message = f"Unknown quality check type: '{ctype}'."

                except Exception as exc:
                    passed = False
                    violations = 1
                    message = f"Check execution error: {exc}"

                if passed:
                    passed_count += 1
                else:
                    failed_count += 1
                    if severity == "block":
                        blocked = True
                    for b in sample_bad:
                        quarantine_rows.append({"_failed_check": cname, **b})

                results.append(
                    {
                        "id": f"chk_{idx + 1}",
                        "name": cname,
                        "type": ctype,
                        "column": col,
                        "severity": severity,
                        "passed": passed,
                        "violations": violations,
                        "message": message,
                    }
                )
        finally:
            conn.close()

    q_tbl_written = None
    if quarantine_table:
        q_name = sanitize_table_name(quarantine_table)
        if quarantine_rows:
            q_tbl_written = q_name
            warehouse.write_rows(workspace_id, env, q_tbl_written, quarantine_rows, mode="replace")
        else:
            warehouse.drop_object(workspace_id, env, q_name)

    return {
        "passed": failed_count == 0,
        "blocked": blocked,
        "total_checks": len(results),
        "passed_checks": passed_count,
        "failed_checks": failed_count,
        "results": results,
        "quarantine_count": len(quarantine_rows),
        "quarantine_table": q_tbl_written,
    }
