"""Regression tests for security, governance, execution, lineage, API, and 3D GLB bug fixes."""

from __future__ import annotations

import json
import math
import struct
import tempfile
import threading
import unittest
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

from pipe_gremlin.config import load_settings
from pipe_gremlin.governance import detect_column_pii
from pipe_gremlin.lineage import build_lineage_graph
from pipe_gremlin.models import detect_cycle
from pipe_gremlin.quality import evaluate_quality_checks
from pipe_gremlin.scheduler import cron_matches
from pipe_gremlin.server import PipeGremlinApp, create_http_server


class BugfixRegressionTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.settings = load_settings(Path(self._tmp.name))
        self.app = PipeGremlinApp(settings=self.settings, bootstrap_default=True)
        self.server = create_http_server(self.app, host="127.0.0.1", port=0)
        self.port = self.server.server_address[1]
        self.base = f"http://127.0.0.1:{self.port}"
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def tearDown(self) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.app.stop_background_services()
        self._tmp.cleanup()

    def _req(
        self,
        method: str,
        path: str,
        body: Any = None,
        role: str = "engineer",
    ) -> tuple[int, Any]:
        data = json.dumps(body).encode("utf-8") if body is not None else None
        req = urllib.request.Request(
            f"{self.base}{path}",
            data=data,
            method=method,
            headers={"Content-Type": "application/json", "X-PG-Role": role},
        )
        try:
            with urllib.request.urlopen(req, timeout=15) as resp:
                raw = resp.read().decode("utf-8")
                ctype = resp.headers.get("Content-Type", "")
                return resp.status, json.loads(raw) if "application/json" in ctype else raw
        except urllib.error.HTTPError as e:
            try:
                raw = e.read().decode("utf-8")
            finally:
                e.close()
            try:
                return e.code, json.loads(raw)
            except Exception:
                return e.code, raw

    def test_security_path_traversal_and_readonly_sql_guards(self) -> None:
        # Path traversal in workspace file routes must be rejected
        st, _ = self._req("GET", "/api/workspaces/%2e%2e/files")
        self.assertIn(st, (400, 404))
        st, _ = self._req(
            "POST",
            "/api/workspaces/%2e%2e/files/upload",
            {"filename": "escape.csv", "content_text": "a\n1\n"},
        )
        self.assertIn(st, (400, 404))

        # Analyst cannot bypass read-only SQL via CTE write or mutating PRAGMA
        st, denied = self._req(
            "POST",
            "/api/workspaces/ws_aether/sql/query",
            {"env": "dev", "sql": "WITH x AS (SELECT 1) DELETE FROM raw_orders"},
            role="analyst",
        )
        self.assertEqual(st, 403, msg=f"CTE DELETE was not blocked: {denied}")

        st, denied_pragma = self._req(
            "POST",
            "/api/workspaces/ws_aether/sql/query",
            {"env": "dev", "sql": "PRAGMA writable_schema = ON"},
            role="analyst",
        )
        self.assertEqual(st, 403, msg=f"Mutating PRAGMA was not blocked: {denied_pragma}")

        # Leading SQL comments before SELECT should still work for read-only roles
        st, ok_res = self._req(
            "POST",
            "/api/workspaces/ws_aether/sql/query",
            {"env": "dev", "sql": "-- header comment\n/* block */\nSELECT COUNT(*) AS cnt FROM raw_orders"},
            role="analyst",
        )
        self.assertEqual(st, 200, msg=f"Commented SELECT failed: {ok_res}")
        self.assertGreater(ok_res["rows"][0]["cnt"], 0)

        # Viewer cannot cancel runs or inspect arbitrary SQLite files
        st, _ = self._req("POST", "/api/runs/nonexistent/cancel", {}, role="viewer")
        self.assertEqual(st, 403)
        st, _ = self._req(
            "POST",
            "/api/workspaces/ws_aether/connectors/sqlite-tables",
            {"db_path": str(self.settings.meta_db_path)},
            role="viewer",
        )
        self.assertEqual(st, 403)

    def test_other_websites_cannot_read_or_drive_the_server(self) -> None:
        def send(method: str, path: str, body: Any = None, **headers: str) -> tuple[int, Any]:
            # text/plain without custom headers is what a page can send with no CORS preflight
            req = urllib.request.Request(
                f"{self.base}{path}",
                data=json.dumps(body).encode("utf-8") if body is not None else None,
                method=method,
                headers={"Content-Type": "text/plain", **headers},
            )
            try:
                with urllib.request.urlopen(req, timeout=15) as resp:
                    return resp.status, resp.headers
            except urllib.error.HTTPError as e:
                e.close()
                return e.code, e.headers

        graph = "/api/workspaces/ws_aether/graph?env=dev"
        node = self.app.store.list_nodes("ws_aether", "dev")[0]
        count = len(self.app.store.list_nodes("ws_aether", "dev"))
        runs = len(self.app.store.list_runs("ws_aether", "dev"))
        for origin in ("https://evil.example", "http://127.0.0.1:1", "null"):
            for method, path, body in (
                ("POST", "/api/workspaces/ws_aether/nodes", {"name": "x", "node_type": "python"}),
                ("POST", "/api/workspaces/ws_aether/run", {}),
                ("PATCH", f"/api/nodes/{node['id']}", {"code": "SELECT 1"}),
                ("DELETE", f"/api/nodes/{node['id']}", None),
            ):
                st, _ = send(method, path, body, Origin=origin)
                self.assertEqual(st, 403, msg=f"{method} {path} from {origin}")
        self.assertEqual(len(self.app.store.list_nodes("ws_aether", "dev")), count)
        self.assertEqual(len(self.app.store.list_runs("ws_aether", "dev")), runs)
        self.assertEqual(self.app.store.get_node(node["id"])["code"], node["code"])

        # Responses must not be readable by other origins, directly or through DNS rebinding
        st, headers = send("GET", graph, Origin="https://evil.example")
        self.assertEqual(st, 200)
        self.assertIsNone(headers["Access-Control-Allow-Origin"])
        self.assertEqual(send("GET", graph, Host="evil.example")[0], 403)
        self.assertEqual(send("POST", "/api/workspaces/ws_aether/run", {}, Host="evil.example", Origin="http://evil.example")[0], 403)

        # The editor itself, a listed proxy origin and incoming webhooks keep working
        self.assertEqual(send("PATCH", f"/api/nodes/{node['id']}", {"x": 1}, Origin=self.base)[0], 200)
        self.assertEqual(send("POST", f"/api/webhooks/{node['id']}", {"a": 1}, Host="tunnel.example", Origin="https://shop.example")[0], 202)
        self.assertEqual(send("OPTIONS", f"/api/webhooks/{node['id']}", Origin="https://shop.example")[0], 204)
        self.assertEqual(send("OPTIONS", f"/api/nodes/{node['id']}", Origin="https://shop.example")[0], 403)
        self.settings.allowed_origins = frozenset({"https://pipes.example"})
        for host in ("pipes.example", f"127.0.0.1:{self.port}"):  # proxies may keep or rewrite Host
            for origin, expected in (
                ("https://pipes.example", 200),
                ("http://pipes.example", 403),
                ("https://pipes.example:8443", 403),
            ):
                st, _ = send("PATCH", f"/api/nodes/{node['id']}", {"x": 2}, Host=host, Origin=origin)
                self.assertEqual(st, expected, msg=f"{origin} via {host}")

    def test_export_writes_every_row(self) -> None:
        ws = self.app.store.create_workspace(name="big export")["id"]
        source = self.settings.data_dir / "big.csv"
        source.write_text("id\n" + "\n".join(str(i) for i in range(50_001)), encoding="utf-8")
        src = self.app.store.create_node(ws, "dev", {
            "name": "big", "node_type": "ingestion", "subtype": "file", "config": {"file_path": str(source)},
        })
        sink = self.app.store.create_node(ws, "dev", {"name": "big_out", "node_type": "sink", "config": {"format": "csv"}})
        self.app.store.create_edge(ws, "dev", {"source_id": src["id"], "target_id": sink["id"]})
        self.assertEqual(self.app.engine.execute_factory(ws, "dev")["status"], "success")
        exported = self.settings.exports_dir / f"{ws}_dev_{sink['table_name']}.csv"
        self.assertEqual(len(exported.read_text(encoding="utf-8").splitlines()) - 1, 50_001)

    def test_pii_masking_closed_across_preview_profile_sql_and_overrides(self) -> None:
        st, graph = self._req("GET", "/api/workspaces/ws_aether/graph?env=dev")
        self.assertEqual(st, 200)
        nodes_by_name = {n["name"]: n for n in graph["nodes"]}

        # 1. Cross-node ?table= override must be rejected
        mart = nodes_by_name["mart_executive_kpis"]
        st, err = self._req(
            "GET",
            f"/api/nodes/{mart['id']}/preview?table=raw_customers",
            role="analyst",
        )
        self.assertEqual(st, 403, msg=f"Cross-node table override allowed: {err}")

        # 2. Quality gate node preview must mask PII for analyst
        qg = nodes_by_name["qg_orders_contract"]
        st, qg_prev = self._req(
            "GET",
            f"/api/nodes/{qg['id']}/preview?limit=5",
            role="analyst",
        )
        self.assertEqual(st, 200)
        self.assertTrue(qg_prev["rows"])
        self.assertIn("***@", qg_prev["rows"][0]["customer_email"])

        # 3. Case-insensitive and aliased SQL columns must still be masked for analyst
        st, sql_res = self._req(
            "POST",
            "/api/workspaces/ws_aether/sql/query",
            {
                "env": "dev",
                "sql": "SELECT email AS e, EMAIL AS upper_email, ssn_last4 FROM raw_customers LIMIT 3",
            },
            role="analyst",
        )
        self.assertEqual(st, 200)
        row0 = sql_res["rows"][0]
        self.assertIn("***@", row0["e"])
        self.assertIn("***@", row0["upper_email"])
        self.assertEqual(row0["ssn_last4"], "[REDACTED]")

        # 4. /profile must mask min/max/top_values for PII columns for analyst
        raw_cust = nodes_by_name["raw_customers"]
        st, prof = self._req(
            "GET",
            f"/api/nodes/{raw_cust['id']}/profile",
            role="analyst",
        )
        self.assertEqual(st, 200)
        email_col = next(c for c in prof["columns"] if c["name"] == "email")
        self.assertIn("***@", str(email_col["min"]))
        self.assertIn("***@", str(email_col["max"]))
        if email_col["top_values"]:
            self.assertIn("***@", str(email_col["top_values"][0]["value"]))

        # 5. Manual governance override to PUBLIC/none must persist across re-scan
        st, updated = self._req(
            "PATCH",
            "/api/governance/column",
            {
                "workspace_id": "ws_aether",
                "env": "dev",
                "node_id": raw_cust["id"],
                "table_name": raw_cust["table_name"],
                "column_name": "email",
                "classification": "PUBLIC",
                "mask_strategy": "none",
            },
            role="admin",
        )
        self.assertEqual(st, 200)
        self.assertEqual(updated["classification"], "PUBLIC")
        st, _ = self._req("POST", "/api/workspaces/ws_aether/governance/scan", {"env": "dev"}, role="admin")
        self.assertEqual(st, 200)
        st, gov = self._req("GET", "/api/workspaces/ws_aether/governance?env=dev", role="admin")
        email_gov = next(
            c for c in gov["columns"] if c["node_id"] == raw_cust["id"] and c["column_name"] == "email"
        )
        self.assertEqual(email_gov["classification"], "PUBLIC")
        self.assertEqual(email_gov["mask_strategy"], "none")

        # 6. False-positive column names must not be flagged as PII
        for benign in ("company_name", "panel_id", "telemetry_id", "span_ms", "hotel_name", "discard_flag"):
            cls, pii, mask = detect_column_pii(benign, ["val_a", "val_b"])
            self.assertEqual(pii, "", msg=f"{benign} falsely detected as {pii}")
            self.assertEqual(mask, "none", msg=f"{benign} got mask={mask}")
            self.assertEqual(cls, "INTERNAL", msg=f"{benign} got cls={cls}")

    def test_api_validation_webhooks_and_cross_env_import(self) -> None:
        # Invalid environment returns 400
        st, _ = self._req("GET", "/api/workspaces/ws_aether/graph?env=invalid_env")
        self.assertEqual(st, 400)
        st, _ = self._req("POST", "/api/workspaces/ws_aether/run", {"env": "invalid_env"})
        self.assertEqual(st, 400)

        # Nonexistent workspace returns 404 without creating orphan agents
        st, _ = self._req("GET", "/api/workspaces/ws_does_not_exist/graph?env=dev")
        self.assertEqual(st, 404)
        self.assertEqual(self.app.store.list_agent_states("ws_does_not_exist"), [])

        # Webhook array payload without ?trigger=1 must succeed (202), not 500
        st, graph = self._req("GET", "/api/workspaces/ws_aether/graph?env=dev")
        raw_orders = next(n for n in graph["nodes"] if n["name"] == "raw_orders")
        st, wh = self._req(
            "POST",
            f"/api/webhooks/{raw_orders['id']}",
            [{"order_id": "ORD-ARR-1", "customer_id": "CUST-1", "amount_usd": 42.0}],
        )
        self.assertEqual(st, 202, msg=f"Webhook array payload failed: {wh}")
        self.assertTrue(wh["accepted"])

        # Self-promotion dev -> dev must be rejected
        st, _ = self._req(
            "POST",
            "/api/workspaces/ws_aether/deployments/promote",
            {"source_env": "dev", "target_env": "dev"},
        )
        self.assertEqual(st, 400)

        # Export dev graph and import it into staging (must remap IDs cleanly without IntegrityError)
        st, exported = self._req("GET", "/api/workspaces/ws_aether/export?env=dev")
        self.assertEqual(st, 200)
        st, imported = self._req(
            "POST",
            "/api/workspaces/ws_aether/import",
            {"env": "staging", "nodes": exported["nodes"], "edges": exported["edges"]},
        )
        self.assertEqual(st, 200, msg=f"Cross-env import failed: {imported}")
        self.assertEqual(imported["imported_nodes"], len(exported["nodes"]))
        self.assertEqual(imported["imported_edges"], len(exported["edges"]))

    def test_cte_lineage_cycle_detection_and_cron_extensions(self) -> None:
        # Self-loop cycle detection must return [n2, n2] without prefix noise
        cyc = detect_cycle(
            [{"id": "n1"}, {"id": "n2"}],
            [{"source_id": "n1", "target_id": "n2"}, {"source_id": "n2", "target_id": "n2"}],
        )
        self.assertEqual(cyc, ["n2", "n2"])

        # Cron start/step and dow=7 (Sunday)
        from datetime import datetime, timezone

        # 2026-12-20 is a Sunday
        sun_dt = datetime(2026, 12, 20, 10, 20, tzinfo=timezone.utc)
        self.assertTrue(cron_matches("5/15 * * * 7", sun_dt))
        self.assertFalse(cron_matches("5/15 * * * 1", sun_dt))

        # CTE column-level lineage in Aether Commerce traces through WITH blocks
        nodes = self.app.store.list_nodes("ws_aether", "dev")
        edges = self.app.store.list_edges("ws_aether", "dev")
        lin = build_lineage_graph(nodes, edges)
        node_names = {n["id"]: n["name"] for n in nodes}
        col_edges = lin["column_edges"]
        target_pairs = {
            (
                node_names.get(e["target_node_id"], ""),
                e["target_column"],
                node_names.get(e["source_node_id"], ""),
                e["source_column"],
            )
            for e in col_edges
        }
        self.assertTrue(
            any(
                tn == "mart_executive_kpis" and tc == "total_revenue_usd"
                for (tn, tc, _, _) in target_pairs
            ),
            msg="CTE lineage did not trace mart_executive_kpis.total_revenue_usd",
        )
        self.assertTrue(
            any(
                tn == "stg_orders_clean" and tc == "net_amount_usd" and sc in ("amount_usd", "discount_usd")
                for (tn, tc, _, sc) in target_pairs
            ),
            msg="Mixed qualified/unqualified expression lineage missed net_amount_usd",
        )

    def test_warehouse_empty_append_and_quality_quarantine_cleanup(self) -> None:
        wh = self.app.warehouse
        wh.write_rows("ws_aether", "dev", "tmp_append_test", [{"a": 1, "b": "x"}], mode="replace")
        # Empty append must preserve existing schema and NOT create an `_empty` column
        wh.write_rows("ws_aether", "dev", "tmp_append_test", [], mode="append")
        prev = wh.read_table("ws_aether", "dev", "tmp_append_test", limit=5)
        self.assertEqual(prev["columns"], ["a", "b"])

        # Quality gate creates quarantine on failure and drops stale quarantine on subsequent pass
        wh.write_rows(
            "ws_aether",
            "dev",
            "tmp_qg_src",
            [{"id": 1, "score": 50}, {"id": 2, "score": 999}],
            mode="replace",
        )
        checks = [{"name": "score_range", "type": "range", "column": "score", "min": 0, "max": 100}]
        res_fail = evaluate_quality_checks(wh, "ws_aether", "dev", "tmp_qg_src", checks, quarantine_table="tmp_qg_src__quarantine")
        self.assertFalse(res_fail["passed"])
        self.assertEqual(res_fail["quarantine_count"], 1)

        # Fix the data and re-run -> stale quarantine table must be dropped
        wh.write_rows(
            "ws_aether",
            "dev",
            "tmp_qg_src",
            [{"id": 1, "score": 50}, {"id": 2, "score": 80}],
            mode="replace",
        )
        res_pass = evaluate_quality_checks(wh, "ws_aether", "dev", "tmp_qg_src", checks, quarantine_table="tmp_qg_src__quarantine")
        self.assertTrue(res_pass["passed"])
        self.assertEqual(res_pass["quarantine_count"], 0)
        tables = {t["name"] for t in wh.list_tables("ws_aether", "dev")}
        self.assertNotIn("tmp_qg_src__quarantine", tables)

        # Unknown check type must fail explicitly rather than silently passing
        res_unknown = evaluate_quality_checks(
            wh, "ws_aether", "dev", "tmp_qg_src", [{"name": "typo", "type": "not_a_real_check"}]
        )
        self.assertFalse(res_unknown["passed"])

    def test_patch_01_autopilot_does_not_recurse_infinitely(self) -> None:
        # Break stg_orders_clean with a syntax error that PATCH-01 cannot auto-heal,
        # turn PATCH-01 autopilot on, and verify it does NOT spawn recursive runs.
        nodes = self.app.store.list_nodes("ws_aether", "dev")
        stg = next(n for n in nodes if n["name"] == "stg_orders_clean")
        self.app.store.update_node(stg["id"], {"code": "SELECT ??? BROKEN SYNTAX"})
        agents = self.app.store.list_agent_states("ws_aether")
        patch_agent = next(a for a in agents if a["agent_id"] == "PATCH-01")
        patch_agent["autopilot"] = True
        self.app.store.upsert_agent_state("ws_aether", patch_agent)

        before_runs = len(self.app.store.list_runs("ws_aether", "dev", limit=100))
        res = self.app.engine.execute_factory("ws_aether", "dev", triggered_by="manual")
        self.assertIn(res["status"], ("failed", "partial"))
        after_runs = len(self.app.store.list_runs("ws_aether", "dev", limit=100))
        # At most 1 new manual run (+ at most 1 autopilot retry if applicable, never runaway)
        self.assertLessEqual(after_runs - before_runs, 2)

    def test_glb_cylinder_winding_outward_and_rotor_pivots(self) -> None:
        models_dir = Path(__file__).resolve().parent.parent / "pipe_gremlin" / "static" / "assets" / "models"
        for glb_path in sorted(models_dir.glob("*.glb")):
            raw = glb_path.read_bytes()
            jlen, _ = struct.unpack_from("<II", raw, 12)
            doc = json.loads(raw[20 : 20 + jlen].decode("utf-8"))
            blen, _ = struct.unpack_from("<II", raw, 20 + jlen)
            bin_data = raw[28 + jlen : 28 + jlen + blen]

            if glb_path.name != "conveyor_pylon.glb":
                rotor_node = next(n for n in doc["nodes"] if n["name"] == "part_rotor")
                if glb_path.name in ("extractor_drill.glb", "sql_smelter.glb", "python_refinery.glb", "export_silo.glb"):
                    self.assertIn(
                        "translation",
                        rotor_node,
                        msg=f"{glb_path.name} part_rotor missing pivot translation",
                    )
                # Verify part_rotor mesh is roughly centered around local X=0, Z=0
                mesh = doc["meshes"][rotor_node["mesh"]]
                xs, zs = [], []
                for prim in mesh["primitives"]:
                    acc = doc["accessors"][prim["attributes"]["POSITION"]]
                    xs.extend([acc["min"][0], acc["max"][0]])
                    zs.extend([acc["min"][2], acc["max"][2]])
                cx = 0.5 * (min(xs) + max(xs))
                cz = 0.5 * (min(zs) + max(zs))
                self.assertLess(abs(cx), 0.25, msg=f"{glb_path.name} part_rotor off-center X={cx}")
                self.assertLess(abs(cz), 0.25, msg=f"{glb_path.name} part_rotor off-center Z={cz}")

            # Verify cylinder side triangles have outward-pointing geometric normals
            if glb_path.name == "export_silo.glb":
                body_node = next(n for n in doc["nodes"] if n["name"] == "chassis_body")
                mesh = doc["meshes"][body_node["mesh"]]
                outward = 0
                inward = 0
                for prim in mesh["primitives"]:
                    p_acc = doc["accessors"][prim["attributes"]["POSITION"]]
                    p_bv = doc["bufferViews"][p_acc["bufferView"]]
                    p_off = p_bv.get("byteOffset", 0) + p_acc.get("byteOffset", 0)
                    verts = [
                        struct.unpack_from("<fff", bin_data, p_off + i * 12)
                        for i in range(p_acc["count"])
                    ]
                    i_acc = doc["accessors"][prim["indices"]]
                    i_bv = doc["bufferViews"][i_acc["bufferView"]]
                    i_off = i_bv.get("byteOffset", 0) + i_acc.get("byteOffset", 0)
                    fmt = "<H" if i_acc["componentType"] == 5123 else "<I"
                    step = 2 if i_acc["componentType"] == 5123 else 4
                    idxs = [
                        struct.unpack_from(fmt, bin_data, i_off + i * step)[0]
                        for i in range(i_acc["count"])
                    ]
                    # Check triangles on the main silo drum centered at (0.10, y, 0) with radius ~0.76
                    for t in range(0, len(idxs), 3):
                        v0, v1, v2 = verts[idxs[t]], verts[idxs[t + 1]], verts[idxs[t + 2]]
                        cx = (v0[0] + v1[0] + v2[0]) / 3.0 - 0.10
                        cy = (v0[1] + v1[1] + v2[1]) / 3.0
                        cz = (v0[2] + v1[2] + v2[2]) / 3.0
                        r = math.hypot(cx, cz)
                        if 0.65 < r < 0.82 and 0.4 < cy < 2.0:
                            ux, uy, uz = v1[0] - v0[0], v1[1] - v0[1], v1[2] - v0[2]
                            wx, wy, wz = v2[0] - v0[0], v2[1] - v0[1], v2[2] - v0[2]
                            nx = uy * wz - uz * wy
                            nz = ux * wy - uy * wx
                            dot = nx * cx + nz * cz
                            if abs(dot) > 1e-6:
                                if dot > 0:
                                    outward += 1
                                else:
                                    inward += 1
                self.assertGreater(outward, 20)
                self.assertEqual(inward, 0, msg=f"Found {inward} inverted cylinder triangles in export_silo.glb")


if __name__ == "__main__":
    unittest.main()
