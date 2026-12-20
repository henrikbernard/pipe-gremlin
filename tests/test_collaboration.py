"""Collaboration from source discovery through review and materialization."""

import json
import sqlite3
import tempfile
import threading
import unittest
from contextlib import closing
import urllib.error
import urllib.request
from pathlib import Path
from unittest.mock import patch

from pipe_gremlin.config import load_settings
from pipe_gremlin.server import PipeGremlinApp, create_http_server


class CollaborationTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        settings = load_settings(self.root)
        settings.openai_api_key = settings.gemini_api_key = settings.anthropic_api_key = ""
        self.app = PipeGremlinApp(settings, bootstrap_default=False)
        self.ws = self.app.store.create_workspace("Pipeline")["id"]
        self.server = create_http_server(self.app, host="127.0.0.1", port=0)
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.base = f"http://127.0.0.1:{self.server.server_port}/api"

    def request(self, path, body=None, status=200, role="engineer", method=None, headers=None):
        if not path.startswith("/"):
            path = f"/workspaces/{self.ws}/" + path
        req_headers = {"X-PG-Role": role, "Content-Type": "application/json", **(headers or {})}
        req = urllib.request.Request(self.base + path, json.dumps(body).encode() if body is not None else None,
                                     headers=req_headers, method=method)
        try:
            response = urllib.request.urlopen(req, timeout=10)
        except urllib.error.HTTPError as exc:
            response = exc
        with response:
            result = json.load(response)
            self.assertEqual(response.status, status, result)
            return result

    def source(self):
        db = self.root / "orders.db"
        conn = sqlite3.connect(db)
        conn.executescript("""
            CREATE TABLE sales(region TEXT, amount INTEGER);
            INSERT INTO sales VALUES ('west', 15), ('east', -5), ('west', 20);
        """)
        conn.close()
        return self.request("nodes", {"name": "orders", "node_type": "ingestion", "subtype": "sqlite",
                                      "config": {"db_path": str(db), "source_table": "sales"}}, 201)

    def test_manual_design_and_delegated_partial_then_full_build(self):
        source = self.source()
        transform = self.request("nodes", {"name": "paid", "node_type": "sql", "subtype": "transform",
                                           "input_id": source["id"]}, 201)
        self.assertIn("ref('orders')", transform["code"])
        self.app.store.update_node(transform["id"], {"code": "SELECT region AS area, amount FROM {{ ref('orders') }} WHERE amount > 0"})
        mart = self.request("nodes", {"name": "revenue", "node_type": "sql", "layer": "gold", "subtype": "mart"}, 201)
        self.request("edges", {"source_id": transform["id"], "target_id": mart["id"]}, 201)
        self.assertIn("ref('paid')", self.app.store.get_node(mart["id"])["code"])
        self.request("/nodes/" + transform["id"], {"name": "paid_sales"}, method="PATCH")
        self.assertIn("ref('paid_sales')", self.app.store.get_node(mart["id"])["code"])
        output = self.root / "delivery.db"
        self.request("nodes", {"name": "export", "node_type": "sink", "input_id": mart["id"],
                               "config": {"format": "sqlite", "target_db_path": str(output), "target_table": "sales"}}, 201)
        run = self.request("agents/build", {"scope": "upstream", "target_node_id": mart["id"]})
        self.assertEqual((run["status"], run["nodes_total"], run["triggered_by"]), ("success", 3, "FORGE-04"))
        self.assertFalse(output.exists())
        self.assertEqual(self.request("agents/build", {"scope": "all"})["status"], "success")
        with closing(sqlite3.connect(output)) as conn:
            self.assertEqual(conn.execute("SELECT area, SUM(amount) FROM sales GROUP BY area").fetchall(), [("west", 35)])
        self.assertFalse(self.app.store.list_nodes(self.ws, "prod"))

    def test_permissions_scope_and_atomic_creation(self):
        for route in ("agents/build", "agents/draft", "connectors/clickhouse-tables"):
            self.request(route, {}, 403, role="viewer")
        self.source()
        for body in ({}, {"scope": "all", "env": "prod"}, {"scope": "upstream"},
                     {"scope": "upstream", "target_node_id": "missing"}, {"scope": "all", "target_node_id": "missing"}):
            self.request("agents/build", body, 400)
        self.request("agents/build", {"scope": "all", "expected_assets": {"stale": "old"}}, 400)
        self.assertFalse(self.app.store.list_runs(self.ws, "dev"))
        self.request("nodes", {"name": "invalid", "input_id": "missing"}, 400)
        self.assertEqual(len(self.request("graph")["nodes"]), 1)

    @patch("pipe_gremlin.providers.http.client.HTTPSConnection")
    def test_providers_review_then_build(self, https):
        source = self.source()
        self.request("agents/build", {"scope": "all"})
        self.app.settings.anthropic_api_key = "server-credential"
        status = self.request("agents")
        self.assertTrue(status["providers"]["anthropic"]["configured"])
        self.assertNotIn("server-credential", json.dumps(status))
        answer = json.dumps([
            {"name": "positive", "kind": "transform", "sql": "SELECT * FROM {{ input }} WHERE amount > 0"},
            {"name": "totals", "kind": "mart", "sql": "SELECT SUM(amount) AS total FROM {{ input }}"},
        ])
        response = https.return_value.getresponse.return_value
        response.status = 200
        for provider, header, payload in [
            ("openai", "Authorization", {"choices": [{"message": {"content": answer}}]}),
            ("gemini", "x-goog-api-key", {"candidates": [{"content": {"parts": [{"text": answer}]}}]}),
            ("anthropic", "x-api-key", {"content": [{"type": "text", "text": answer}]}),
        ]:
            response.read.return_value = json.dumps(payload).encode()
            draft = self.request("agents/draft", {"prompt": "Total positive amounts", "provider": provider,
                                  "api_key": "" if provider == "anthropic" else "one-time-credential",
                                  "source_id": source["id"]}, 201)
            call = https.return_value.request.call_args
            self.assertIn("credential", call.kwargs["headers"][header])
            self.assertIn("amount", call.kwargs["body"])
            for secret in ("credential", "orders.db", "west"):
                self.assertNotIn(secret, call.kwargs["body"])
                self.assertNotIn(secret, json.dumps(draft))
            self.assertEqual(draft["status"], "proposed")
            self.assertEqual(len(self.request("graph")["nodes"]), 1)
            if provider != "anthropic":
                self.request(f"/agent-actions/{draft['id']}/reject", {})
                self.request(f"/agent-actions/{draft['id']}/apply", {}, 400)
        approved = self.request(f"/agent-actions/{draft['id']}/apply", {})
        self.assertIsNone(approved["run"])
        self.assertEqual(len(self.request("graph")["edges"]), 2)
        self.request(f"/agent-actions/{draft['id']}/apply", {}, 400)
        self.assertEqual(self.request("agents/build", {"scope": "all"})["status"], "success")
        self.assertEqual(self.app.warehouse.read_table(self.ws, "dev", "totals")["rows"], [{"total": 35}])

        self.request("deployments/promote", {"source_env": "dev", "target_env": "staging"})
        self.assertEqual(self.app.warehouse.read_table(self.ws, "staging", "totals")["rows"], [{"total": 35}])

    def test_partial_failure_cannot_auto_run_downstream_exports(self):
        source = self.source()
        self.app.swarm.set_autopilot(self.ws, "PATCH-01", True)
        step = self.request("nodes", {"node_type": "sql", "name": "broken", "input_id": source["id"],
                                     "code": "SELEC * FROM {{ ref('orders') }}"}, 201)
        self.request("nodes", {"node_type": "sink", "name": "delivery", "input_id": step["id"]}, 201)
        run = self.request("agents/build", {"scope": "upstream", "target_node_id": step["id"]})
        self.assertEqual(run["status"], "partial")
        self.assertEqual(len(self.app.store.list_runs(self.ws, "dev")), 1)
        self.assertFalse(list(self.app.settings.exports_dir.iterdir()))

    @patch("pipe_gremlin.providers.http.client.HTTPSConnection")
    def test_failed_provider_and_stale_draft(self, https):
        source = self.source()
        body = {"prompt": "Count orders", "source_id": source["id"]}
        self.request("agents/draft", {**body, "provider": "openai"}, 400)
        https.assert_not_called()
        https.return_value.getresponse.return_value.status = 401
        err = self.request("agents/draft", {**body, "provider": "gemini", "api_key": "private-value"}, 400)
        self.assertIn("401", err["error"])
        self.assertNotIn("private-value", str(err))
        self.assertFalse(self.request("agents")["actions"])
        draft = self.request("agents/draft", body, 201)
        self.app.store.update_node(source["id"], {"name": "renamed"})
        self.request(f"/agent-actions/{draft['id']}/apply", {}, 400)
        self.assertEqual(len(self.request("graph")["nodes"]), 1)

    @patch("pipe_gremlin.clickhouse.http.client.HTTPSConnection")
    def test_clickhouse_discovery_and_read(self, https):
        cfg = {"host": "db.example.org", "user": "reader", "database": "sales", "port": 8443}
        response = https.return_value.getresponse.return_value
        response.status = 200
        response.__iter__.return_value = [b'{"name":"orders"}']
        tables = self.request("connectors/clickhouse-tables", {**cfg, "password": "db-credential"})
        self.assertEqual(tables["tables"], [{"name": "orders"}])
        self.request("nodes", {"name": "bad", "subtype": "clickhouse", "config": {"password": "oops"}}, 400)
        self.request("nodes", {"name": "orders", "node_type": "ingestion", "subtype": "clickhouse",
                               "config": {**cfg, "source_table": "orders"}}, 201)
        response.__iter__.return_value = [b'{"id":1}', b'{"id":2}']
        run = self.request("agents/build", {"scope": "all"})
        self.assertEqual(run["total_rows"], 2)
        self.assertEqual(https.return_value.request.call_args.kwargs["headers"]["X-ClickHouse-Key"], "db-credential")
        self.assertNotIn("db-credential", json.dumps([run, self.request("export"), self.request("graph")]))
        with self.assertRaises(ValueError):
            self.app.engine.clickhouse.query(self.ws, {**cfg, "host": "other.example.org", "source_table": "orders"})

    @patch("pipe_gremlin.clickhouse.http.client.HTTPSConnection")
    def test_clickhouse_hardening_limits_and_import_guard(self, https):
        cfg = {"host": "db.example.org", "user": "reader", "database": "sales", "port": 8443}
        # Reject null config (no 500), case-insensitive password key, and blueprint import password bypass
        self.request("nodes", {"name": "ch_null", "node_type": "ingestion", "subtype": "clickhouse", "config": None}, 201)
        self.request("nodes", {"name": "ch_pw", "subtype": "clickhouse", "config": {"Password": "leak"}}, 400)
        self.request("import", {"env": "dev", "nodes": [
            {"id": "nd_import_ch", "name": "imported_ch", "node_type": "ingestion", "subtype": "clickhouse", "config": {"password": "leak"}}
        ], "edges": []}, 400)

        # Reject malformed hostnames and boolean/invalid ports
        for bad_cfg in (
            {**cfg, "host": "..", "password": "pw"},
            {**cfg, "host": "-bad.example.org", "password": "pw"},
            {**cfg, "port": True, "password": "pw"},
            {**cfg, "port": "notaport", "password": "pw"},
        ):
            self.request("connectors/clickhouse-tables", bad_cfg, 400)

        # Optional row limit is passed safely into SELECT
        response = https.return_value.getresponse.return_value
        response.status = 200
        response.__iter__.return_value = [b'{"name":"orders"}']
        self.request("connectors/clickhouse-tables", {**cfg, "password": "pw"})
        response.__iter__.return_value = [b'{"id":1}']
        rows = self.app.engine.clickhouse.query(self.ws, {**cfg, "source_table": "orders", "limit": 25})
        self.assertEqual(rows, [{"id": 1}])
        self.assertIn("LIMIT 25 FORMAT JSONEachRow", https.return_value.request.call_args.kwargs["body"])

        # Oversized ClickHouse responses fail cleanly instead of consuming unbounded memory
        with patch("pipe_gremlin.clickhouse.MAX_RESPONSE_BYTES", 20):
            response.__iter__.return_value = [b'{"id":1,"payload":"0123456789abcdef"}']
            with self.assertRaises(ValueError):
                self.app.engine.clickhouse.query(self.ws, {**cfg, "source_table": "orders"})

    @patch("pipe_gremlin.providers.http.client.HTTPSConnection")
    def test_draft_edge_cases_rename_variants_and_csrf_guards(self, https):
        source = self.source()
        # Broad SQL types + word-boundary matching in local draft ("id" must not match "paid")
        self.app.store.update_node(source["id"], {"schema": [
            {"name": "id", "type": "INTEGER"},
            {"name": "region", "type": "VARCHAR(32)"},
            {"name": "amount", "type": "FLOAT"},
        ]})
        local_draft = self.request("agents/draft", {"source_id": source["id"], "prompt": "Sum paid amount by region"}, 201)
        sql = local_draft["proposed_patch"]["steps"][0]["code"]
        self.assertIn('"region"', sql)
        self.assertIn('SUM("amount")', sql)
        self.assertNotIn('"id"', sql)

        # Cross-origin browser CSRF blocked on draft, build, apply, reject
        bad_origin = {"Origin": "https://evil.example"}
        self.request("agents/draft", {"source_id": source["id"], "prompt": "Count"}, 403, headers=bad_origin)
        self.request("agents/build", {"scope": "all"}, 403, headers=bad_origin)
        self.request(f"/agent-actions/{local_draft['id']}/apply", {}, 403, headers=bad_origin)
        self.request(f"/agent-actions/{local_draft['id']}/reject", {}, 403, headers=bad_origin)

        # Rejecting once succeeds; rejecting again returns 400; missing action returns 404
        self.request(f"/agent-actions/{local_draft['id']}/reject", {})
        self.request(f"/agent-actions/{local_draft['id']}/reject", {}, 400)
        self.request("/agent-actions/act_missing/reject", {}, 404)

        # Provider SQL using {{input}} without inner spaces is accepted and normalized
        response = https.return_value.getresponse.return_value
        response.status = 200
        answer = json.dumps([
            {"name": "clean", "kind": "transform", "sql": "SELECT * FROM {{input}} WHERE amount > 0"},
            {"name": "mart_rev", "kind": "mart", "sql": "SELECT region, SUM(amount) AS rev FROM {{  input }} GROUP BY 1"},
        ])
        response.read.return_value = json.dumps({"choices": [{"message": {"content": answer}}]}).encode()
        draft = self.request("agents/draft", {
            "source_id": source["id"], "prompt": "Revenue mart",
            "provider": "openai", "api_key": "one-time-key",
        }, 201)
        self.request(f"/agent-actions/{draft['id']}/apply", {})

        # Renaming upstream rewrites double-quoted / compact {{ref("...")}} variants too
        child = self.request("nodes", {
            "name": "custom_child", "node_type": "sql", "input_id": source["id"],
            "code": 'SELECT * FROM {{ref("orders")}}',
        }, 201)
        self.request(f"/nodes/{source['id']}", {"name": "orders_v2"}, method="PATCH")
        self.assertIn("{{ ref('orders_v2') }}", self.app.store.get_node(child["id"])["code"])
