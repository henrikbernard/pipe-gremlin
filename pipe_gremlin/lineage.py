"""SQL & Python AST column-level lineage engine and blast-radius analyzer."""

from __future__ import annotations

import ast
import re
from typing import Any


def _strip_sql_comments(sql: str) -> str:
    sql = re.sub(r"--[^\n]*", " ", sql)
    sql = re.sub(r"/\*.*?\*/", " ", sql, flags=re.S)
    return sql


def _split_top_level_commas(expr: str) -> list[str]:
    parts: list[str] = []
    cur: list[str] = []
    depth = 0
    in_single = False
    in_double = False
    for ch in expr:
        if ch == "'" and not in_double:
            in_single = not in_single
        elif ch == '"' and not in_single:
            in_double = not in_double
        elif not in_single and not in_double:
            if ch == "(":
                depth += 1
            elif ch == ")":
                depth = max(0, depth - 1)
            elif ch == "," and depth == 0:
                parts.append("".join(cur).strip())
                cur = []
                continue
        cur.append(ch)
    if cur:
        parts.append("".join(cur).strip())
    return [p for p in parts if p]


def _extract_select_projection_list(select_sql: str) -> str | None:
    """Return the top-level projection substring between SELECT [DISTINCT] and top-level FROM."""
    m = re.match(r"^\s*SELECT\s+(?:DISTINCT\s+)?", select_sql, flags=re.I)
    if not m:
        return None
    start = m.end()
    depth = 0
    in_s = False
    in_d = False
    i = start
    n = len(select_sql)
    while i < n:
        ch = select_sql[i]
        if ch == "'" and not in_d:
            in_s = not in_s
        elif ch == '"' and not in_s:
            in_d = not in_d
        elif not in_s and not in_d:
            if ch == "(":
                depth += 1
            elif ch == ")":
                depth = max(0, depth - 1)
            elif depth == 0 and select_sql[i : i + 4].upper() == "FROM":
                prev_ok = i == start or not (select_sql[i - 1].isalnum() or select_sql[i - 1] == "_")
                next_ok = i + 4 >= n or not (select_sql[i + 4].isalnum() or select_sql[i + 4] == "_")
                if prev_ok and next_ok:
                    return select_sql[start:i].strip()
        i += 1
    return None


def _extract_ctes_and_final_select(sql: str) -> tuple[list[tuple[str, str]], str]:
    """Extract top-level WITH CTEs [(cte_name, cte_body_sql), ...] and the outermost SELECT."""
    cleaned = _strip_sql_comments(sql).strip()
    ctes: list[tuple[str, str]] = []
    if not re.match(r"^WITH\b", cleaned, flags=re.I):
        return ctes, cleaned

    pos = re.match(r"^WITH\s+(?:RECURSIVE\s+)?", cleaned, flags=re.I).end()  # type: ignore[union-attr]
    n = len(cleaned)
    while pos < n:
        m_cte = re.match(r'\s*"?([a-zA-Z_][a-zA-Z0-9_]*)"?\s*(?:\([^)]*\))?\s+AS\s*\(', cleaned[pos:], flags=re.I)
        if not m_cte:
            break
        cte_name = m_cte.group(1)
        body_start = pos + m_cte.end()
        depth = 1
        in_s = False
        in_d = False
        i = body_start
        while i < n and depth > 0:
            ch = cleaned[i]
            if ch == "'" and not in_d:
                in_s = not in_s
            elif ch == '"' and not in_s:
                in_d = not in_d
            elif not in_s and not in_d:
                if ch == "(":
                    depth += 1
                elif ch == ")":
                    depth -= 1
            i += 1
        ctes.append((cte_name, cleaned[body_start : i - 1].strip()))
        pos = i
        m_comma = re.match(r"\s*,", cleaned[pos:])
        if m_comma:
            pos += m_comma.end()
        else:
            break

    return ctes, cleaned[pos:].strip()


def _parse_select_block(
    select_sql: str,
    target_node: dict[str, Any],
    base_tables: dict[str, dict[str, Any]],
    cte_columns: dict[str, dict[str, list[tuple[dict[str, Any], str]]]],
    col_to_upstreams: dict[str, list[dict[str, Any]]],
    upstream_nodes: list[dict[str, Any]],
) -> tuple[list[dict[str, Any]], dict[str, list[tuple[dict[str, Any], str]]]]:
    """Parse one SELECT block, resolving both direct upstream tables and prior CTEs."""
    alias_to_source: dict[str, tuple[str, Any]] = {}
    sql_keywords = {"ON", "WHERE", "GROUP", "ORDER", "LIMIT", "LEFT", "RIGHT", "INNER", "JOIN", "CROSS", "UNION", "HAVING"}
    for m in re.finditer(
        r'\b(?:FROM|JOIN)\s+"?([a-zA-Z0-9_]+)"?(?:\s+(?:AS\s+)?([a-zA-Z0-9_]+))?',
        select_sql,
        flags=re.I,
    ):
        tbl = m.group(1)
        alias = m.group(2)
        src_entry: tuple[str, Any] | None = None
        if tbl in cte_columns:
            src_entry = ("cte", tbl)
        elif tbl in base_tables:
            src_entry = ("node", base_tables[tbl])
        if src_entry:
            alias_to_source[tbl] = src_entry
            if alias and alias.upper() not in sql_keywords:
                alias_to_source[alias] = src_entry

    proj_str = _extract_select_projection_list(select_sql)
    if not proj_str:
        return [], {}

    projections = _split_top_level_commas(proj_str)
    col_edges: list[dict[str, Any]] = []
    out_col_map: dict[str, list[tuple[dict[str, Any], str]]] = {}
    seen_edges: set[tuple[str, str, str, str]] = set()

    def record(src_node: dict[str, Any], src_col: str, target_col: str, transform: str) -> None:
        out_col_map.setdefault(target_col, [])
        if (src_node, src_col) not in out_col_map[target_col]:
            out_col_map[target_col].append((src_node, src_col))
        key = (src_node["id"], src_col, target_node["id"], target_col)
        if key not in seen_edges:
            seen_edges.add(key)
            col_edges.append(
                {
                    "source_node_id": src_node["id"],
                    "source_table": src_node["table_name"],
                    "source_column": src_col,
                    "target_node_id": target_node["id"],
                    "target_table": target_node["table_name"],
                    "target_column": target_col,
                    "transform": transform,
                }
            )

    # Active CTEs referenced by this SELECT
    referenced_ctes = [val for kind, val in alias_to_source.values() if kind == "cte"]

    for proj in projections:
        stripped = proj.strip()
        if stripped == "*" or stripped.endswith(".*"):
            prefix = stripped[:-2] if stripped.endswith(".*") else ""
            if prefix in alias_to_source:
                kind, val = alias_to_source[prefix]
                if kind == "node":
                    for c in val.get("schema", []):
                        record(val, c["name"], c["name"], "passthrough")
                else:
                    for cname, origins in cte_columns[val].items():
                        for sn, sc in origins:
                            record(sn, sc, cname, "passthrough")
            else:
                for cte_n in referenced_ctes:
                    for cname, origins in cte_columns[cte_n].items():
                        for sn, sc in origins:
                            record(sn, sc, cname, "passthrough")
                for src in upstream_nodes:
                    for c in src.get("schema", []):
                        record(src, c["name"], c["name"], "passthrough")
            continue

        as_match = re.search(r'\bAS\s+"?([a-zA-Z0-9_]+)"?\s*$', stripped, flags=re.I)
        if as_match:
            target_col = as_match.group(1)
            expr_body = stripped[: as_match.start()].strip()
        else:
            tokens = re.findall(r'"?([a-zA-Z0-9_]+)"?', stripped)
            target_col = tokens[-1] if tokens else stripped
            expr_body = stripped

        is_expr = any(ch in expr_body for ch in ("(", "+", "-", "*", "/", " ")) or "CASE" in expr_body.upper()
        transform_kind = "derived" if is_expr else "direct"

        # 1. Qualified refs: alias.col
        qualified_spans: list[tuple[int, int]] = []
        for qm in re.finditer(r'"?([a-zA-Z0-9_]+)"?\."?([a-zA-Z0-9_]+)"?', expr_body):
            al, col = qm.group(1), qm.group(2)
            src = alias_to_source.get(al)
            if src:
                qualified_spans.append(qm.span())
                kind, val = src
                if kind == "node":
                    record(val, col, target_col, transform_kind)
                else:
                    for sn, sc in cte_columns.get(val, {}).get(col, []):
                        record(sn, sc, target_col, transform_kind)

        # 2. Unqualified column identifiers (excluding already matched qualified spans)
        unqual_body = expr_body
        for s_idx, e_idx in reversed(qualified_spans):
            unqual_body = unqual_body[:s_idx] + " " + unqual_body[e_idx:]

        for ident in set(re.findall(r"\b([a-zA-Z_][a-zA-Z0-9_]*)\b", unqual_body)):
            matched_cte = False
            for cte_n in referenced_ctes:
                if ident in cte_columns.get(cte_n, {}):
                    matched_cte = True
                    for sn, sc in cte_columns[cte_n][ident]:
                        record(sn, sc, target_col, transform_kind)
            if not matched_cte and ident in col_to_upstreams:
                for src in col_to_upstreams[ident]:
                    record(src, ident, target_col, transform_kind)

    return col_edges, out_col_map


def _parse_sql_column_lineage(
    node: dict[str, Any],
    upstream_nodes: list[dict[str, Any]],
) -> list[dict[str, Any]]:
    """Extract column-to-column edges for a SQL node (including multi-CTE queries)."""
    sql = node.get("code") or ""
    if not sql.strip():
        return []

    by_name = {u["name"]: u["table_name"] for u in upstream_nodes}
    by_tbl = {u["table_name"]: u for u in upstream_nodes}
    expanded = re.sub(
        r"\{\{\s*ref\(\s*['\"]([^'\"]+)['\"]\s*\)\s*\}\}",
        lambda m: by_name.get(m.group(1).strip(), m.group(1).strip()),
        sql,
    )

    col_to_upstreams: dict[str, list[dict[str, Any]]] = {}
    for u in upstream_nodes:
        for col in u.get("schema", []):
            col_to_upstreams.setdefault(col["name"], []).append(u)

    ctes, final_select = _extract_ctes_and_final_select(expanded)
    cte_columns: dict[str, dict[str, list[tuple[dict[str, Any], str]]]] = {}
    for cte_name, cte_body in ctes:
        _, cte_out = _parse_select_block(cte_body, node, by_tbl, cte_columns, col_to_upstreams, upstream_nodes)
        cte_columns[cte_name] = cte_out

    edges, _ = _parse_select_block(final_select, node, by_tbl, cte_columns, col_to_upstreams, upstream_nodes)
    return edges


def _parse_python_column_lineage(
    node: dict[str, Any],
    upstream_nodes: list[dict[str, Any]],
) -> list[dict[str, Any]]:
    """Inspect Python AST to detect accessed upstream columns & emitted target columns."""
    code = node.get("code") or ""
    if not code.strip():
        return []
    try:
        tree = ast.parse(code)
    except SyntaxError:
        return []

    read_strings: set[str] = set()
    emitted_keys: set[str] = set()

    for n in ast.walk(tree):
        if isinstance(n, ast.Subscript) and isinstance(n.slice, ast.Constant) and isinstance(n.slice.value, str):
            read_strings.add(n.slice.value)
        elif isinstance(n, ast.Call) and isinstance(n.func, ast.Attribute) and n.func.attr == "get":
            if n.args and isinstance(n.args[0], ast.Constant) and isinstance(n.args[0].value, str):
                read_strings.add(n.args[0].value)
        elif isinstance(n, ast.Dict):
            for k in n.keys:
                if isinstance(k, ast.Constant) and isinstance(k.value, str):
                    emitted_keys.add(k.value)

    target_cols = [c["name"] for c in node.get("schema", [])] or sorted(emitted_keys)
    col_edges: list[dict[str, Any]] = []
    seen: set[tuple[str, str, str, str]] = set()

    for src in upstream_nodes:
        src_cols = [c["name"] for c in src.get("schema", [])]
        used_src_cols = [c for c in src_cols if c in read_strings]
        for col in src_cols:
            if col in target_cols:
                key = (src["id"], col, node["id"], col)
                if key not in seen:
                    seen.add(key)
                    col_edges.append(
                        {
                            "source_node_id": src["id"],
                            "source_table": src["table_name"],
                            "source_column": col,
                            "target_node_id": node["id"],
                            "target_table": node["table_name"],
                            "target_column": col,
                            "transform": "python_passthrough",
                        }
                    )
        new_cols = [c for c in target_cols if c not in src_cols]
        for nc in new_cols:
            for sc in used_src_cols[:6]:
                key = (src["id"], sc, node["id"], nc)
                if key not in seen:
                    seen.add(key)
                    col_edges.append(
                        {
                            "source_node_id": src["id"],
                            "source_table": src["table_name"],
                            "source_column": sc,
                            "target_node_id": node["id"],
                            "target_table": node["table_name"],
                            "target_column": nc,
                            "transform": "python_derived",
                        }
                    )
    return col_edges


def build_lineage_graph(
    nodes: list[dict[str, Any]],
    edges: list[dict[str, Any]],
) -> dict[str, Any]:
    """Compute complete asset-level and column-level lineage across the factory."""
    by_id = {n["id"]: n for n in nodes}
    parents_map: dict[str, list[dict[str, Any]]] = {n["id"]: [] for n in nodes}
    children_map: dict[str, list[dict[str, Any]]] = {n["id"]: [] for n in nodes}

    for e in edges:
        s, t = e["source_id"], e["target_id"]
        if s in by_id and t in by_id:
            parents_map[t].append(by_id[s])
            children_map[s].append(by_id[t])

    column_edges: list[dict[str, Any]] = []
    for n in nodes:
        upstreams = parents_map.get(n["id"], [])
        if not upstreams:
            continue
        ntype = n["node_type"]
        if ntype == "sql":
            column_edges.extend(_parse_sql_column_lineage(n, upstreams))
        elif ntype == "python":
            column_edges.extend(_parse_python_column_lineage(n, upstreams))
        elif ntype in ("quality", "sink", "agent"):
            for u in upstreams:
                for c in u.get("schema", []):
                    column_edges.append(
                        {
                            "source_node_id": u["id"],
                            "source_table": u["table_name"],
                            "source_column": c["name"],
                            "target_node_id": n["id"],
                            "target_table": n["table_name"],
                            "target_column": c["name"],
                            "transform": "passthrough",
                        }
                    )

    assets = [
        {
            "id": n["id"],
            "name": n["name"],
            "table_name": n["table_name"],
            "node_type": n["node_type"],
            "layer": n["layer"],
            "status": n["status"],
            "row_count": n["last_row_count"],
            "columns": [c["name"] for c in n.get("schema", [])],
            "upstream_ids": [u["id"] for u in parents_map[n["id"]]],
            "downstream_ids": [d["id"] for d in children_map[n["id"]]],
        }
        for n in nodes
    ]

    return {
        "assets": assets,
        "asset_edges": [
            {"id": e["id"], "source_id": e["source_id"], "target_id": e["target_id"], "last_rows": e["last_rows"]}
            for e in edges
        ],
        "column_edges": column_edges,
    }


def compute_blast_radius(
    nodes: list[dict[str, Any]],
    edges: list[dict[str, Any]],
    node_id: str,
    column_name: str | None = None,
) -> dict[str, Any]:
    """Compute upstream provenance and downstream blast radius for a node or specific column."""
    lineage = build_lineage_graph(nodes, edges)
    by_id = {n["id"]: n for n in nodes}
    if node_id not in by_id:
        return {"error": "Node not found"}

    adj_down: dict[str, list[str]] = {n["id"]: [] for n in nodes}
    adj_up: dict[str, list[str]] = {n["id"]: [] for n in nodes}
    for e in edges:
        if e["source_id"] in adj_down and e["target_id"] in adj_up:
            adj_down[e["source_id"]].append(e["target_id"])
            adj_up[e["target_id"]].append(e["source_id"])

    def bfs(start: str, adj: dict[str, list[str]]) -> list[str]:
        visited: list[str] = []
        seen = {start}
        q = [start]
        while q:
            u = q.pop(0)
            for v in adj.get(u, []):
                if v not in seen:
                    seen.add(v)
                    visited.append(v)
                    q.append(v)
        return visited

    upstream_nodes = bfs(node_id, adj_up)
    downstream_nodes = bfs(node_id, adj_down)

    result: dict[str, Any] = {
        "node_id": node_id,
        "node_name": by_id[node_id]["name"],
        "column": column_name,
        "upstream_nodes": [
            {"id": nid, "name": by_id[nid]["name"], "node_type": by_id[nid]["node_type"], "layer": by_id[nid]["layer"]}
            for nid in upstream_nodes
        ],
        "downstream_nodes": [
            {"id": nid, "name": by_id[nid]["name"], "node_type": by_id[nid]["node_type"], "layer": by_id[nid]["layer"]}
            for nid in downstream_nodes
        ],
        "impact_count": len(downstream_nodes),
    }

    if column_name:
        col_down: dict[tuple[str, str], list[tuple[str, str, str]]] = {}
        col_up: dict[tuple[str, str], list[tuple[str, str, str]]] = {}
        for ce in lineage["column_edges"]:
            s_key = (ce["source_node_id"], ce["source_column"])
            t_key = (ce["target_node_id"], ce["target_column"])
            col_down.setdefault(s_key, []).append((ce["target_node_id"], ce["target_column"], ce["transform"]))
            col_up.setdefault(t_key, []).append((ce["source_node_id"], ce["source_column"], ce["transform"]))

        def col_bfs(start: tuple[str, str], adj: dict[tuple[str, str], list[tuple[str, str, str]]]) -> list[dict[str, Any]]:
            out = []
            seen = {start}
            q = [start]
            while q:
                cur = q.pop(0)
                for nid, cname, tr in adj.get(cur, []):
                    if (nid, cname) not in seen and nid in by_id:
                        seen.add((nid, cname))
                        out.append(
                            {
                                "node_id": nid,
                                "node_name": by_id[nid]["name"],
                                "table_name": by_id[nid]["table_name"],
                                "column": cname,
                                "transform": tr,
                            }
                        )
                        q.append((nid, cname))
            return out

        result["upstream_columns"] = col_bfs((node_id, column_name), col_up)
        result["downstream_columns"] = col_bfs((node_id, column_name), col_down)

    return result
