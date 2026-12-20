"""End-to-end HTTP API & Webhook integration tests against live ThreadingHTTPServer."""

from __future__ import annotations

import json
import tempfile
import threading
import unittest
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

from pipe_gremlin.config import load_settings
from pipe_gremlin.server import PipeGremlinApp, create_http_server


class EndToEndApiTests(unittest.TestCase):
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

    def _req(self, method: str, path: str, body: Any = None, role: str = "engineer") -> tuple[int, Any]:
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
            return e.code, json.loads(e.read().decode("utf-8"))

    def test_full_platform_api_surface(self) -> None:
        st, html = self._req("GET", "/")
        self.assertEqual(st, 200)
        self.assertIn("PIPE GREMLIN", html)

        st, health = self._req("GET", "/api/health")
        self.assertEqual(st, 200)
        self.assertEqual(health["status"], "ok")

        st, graph = self._req("GET", "/api/workspaces/ws_aether/graph?env=dev")
        self.assertEqual(st, 200)
        self.assertEqual(len(graph["nodes"]), 12)
        self.assertEqual(len(graph["agents"]), 5)

        # RBAC check: Viewer cannot trigger runs or edit nodes
        st, denied = self._req("POST", "/api/workspaces/ws_aether/run", {"env": "dev"}, role="viewer")
        self.assertEqual(st, 403)
        self.assertIn("error", denied)

        # Analyst SQL query gets dynamic PII masking
        st, sql_res = self._req(
            "POST",
            "/api/workspaces/ws_aether/sql/query",
            {"env": "dev", "sql": "SELECT customer_id, email, ssn_last4 FROM raw_customers LIMIT 5"},
            role="analyst",
        )
        self.assertEqual(st, 200)
        self.assertEqual(sql_res["row_count"], 5)
        self.assertIn("***@", sql_res["rows"][0]["email"])
        self.assertEqual(sql_res["rows"][0]["ssn_last4"], "[REDACTED]")

        # Webhook push into raw_orders with live downstream trigger
        raw_orders = next(n for n in graph["nodes"] if n["name"] == "raw_orders")
        st, wh = self._req(
            "POST",
            f"/api/webhooks/{raw_orders['id']}?trigger=1",
            [{"order_id": "ORD-WEBHOOK-999", "customer_id": "CUST-1001", "customer_email": "vip@acme.io", "region": "NA-EAST", "channel": "direct", "items_count": 2, "amount_usd": 999.0, "discount_usd": 0.0, "status": "completed", "payment_method": "card", "ip_address": "10.0.0.9", "created_at": "2026-12-19T22:00:00Z"}],
        )
        self.assertEqual(st, 202)
        self.assertTrue(wh["accepted"])
        self.assertEqual(wh["run"]["status"], "success")

        # Observability, Lineage, Governance, Deployments endpoints
        for ep in (
            "/api/workspaces/ws_aether/observability?env=dev",
            "/api/workspaces/ws_aether/lineage?env=dev",
            "/api/workspaces/ws_aether/governance?env=dev",
            "/api/workspaces/ws_aether/deployments?source_env=dev&target_env=staging",
            "/api/workspaces/ws_aether/agents?env=dev",
        ):
            st, payload = self._req("GET", ep)
            self.assertEqual(st, 200, msg=f"Endpoint {ep} failed: {payload}")


if __name__ == "__main__":
    unittest.main()
