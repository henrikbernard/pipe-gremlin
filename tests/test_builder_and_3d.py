"""Tests for real builder connectors (file upload, external SQLite in/out, blank factories) & 3D GLB assets."""

from __future__ import annotations

import json
import sqlite3
import struct
import tempfile
import threading
import unittest
import urllib.request
from pathlib import Path
from typing import Any

from pipe_gremlin.config import load_settings
from pipe_gremlin.server import PipeGremlinApp, create_http_server


class BuilderAnd3DAssetTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.settings = load_settings(Path(self._tmp.name))
        self.app = PipeGremlinApp(settings=self.settings, bootstrap_default=False)
        self.server = create_http_server(self.app, host="127.0.0.1", port=0)
        self.port = self.server.server_address[1]
        self.base = f"http://127.0.0.1:{self.port}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def tearDown(self) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.app.stop_background_services()
        self._tmp.cleanup()

    def _req(self, method: str, path: str, body: Any = None) -> tuple[int, Any, str]:
        data = json.dumps(body).encode("utf-8") if body is not None else None
        req = urllib.request.Request(
            f"{self.base}{path}",
            data=data,
            method=method,
            headers={"Content-Type": "application/json", "X-PG-Role": "engineer"},
        )
        with urllib.request.urlopen(req, timeout=15) as resp:
            raw = resp.read()
            ctype = resp.headers.get("Content-Type", "")
            parsed = json.loads(raw.decode("utf-8")) if "application/json" in ctype else raw
            return resp.status, parsed, ctype

    def test_all_glb_3d_assets_valid_and_served(self) -> None:
        models = [
            "extractor_drill.glb",
            "sql_smelter.glb",
            "python_refinery.glb",
            "quality_scanner.glb",
            "export_silo.glb",
            "agent_drone.glb",
            "conveyor_pylon.glb",
        ]
        for fname in models:
            st, raw, ctype = self._req("GET", f"/static/assets/models/{fname}")
            self.assertEqual(st, 200)
            self.assertIn("gltf", ctype)
            magic, ver, total_len = struct.unpack_from("<III", raw, 0)
            self.assertEqual(magic, 0x46546C67)
            self.assertEqual(ver, 2)
            self.assertEqual(total_len, len(raw))
            jlen, jtype = struct.unpack_from("<II", raw, 12)
            self.assertEqual(jtype, 0x4E4F534A)
            doc = json.loads(raw[20 : 20 + jlen].decode("utf-8"))
            node_names = {n["name"] for n in doc["nodes"]}
            if fname != "conveyor_pylon.glb":
                self.assertIn("part_rotor", node_names, msg=f"{fname} missing part_rotor")
                self.assertIn("part_core", node_names, msg=f"{fname} missing part_core")

        st, js_bytes, _ = self._req("GET", "/static/vendor/three.min.js")
        self.assertEqual(st, 200)
        self.assertGreater(len(js_bytes), 500_000)

    def test_blank_factory_real_file_upload_and_sqlite_roundtrip(self) -> None:
        # 1. Create a completely blank builder workspace
        st, ws, _ = self._req("POST", "/api/workspaces", {"name": "Custom Builder", "description": "Real data"})
        self.assertEqual(st, 201)
        ws_id = ws["id"]

        st, graph, _ = self._req("GET", f"/api/workspaces/{ws_id}/graph?env=dev")
        self.assertEqual(len(graph["nodes"]), 0)

        # 2. Upload a real CSV file onto the factory floor -> auto-creates & runs Extractor
        csv_text = "sku,region,units,price\nA100,US,5,120.0\nB200,EU,3,80.5\nA100,US,2,120.0\n"
        st, up, _ = self._req(
            "POST",
            f"/api/workspaces/{ws_id}/files/upload",
            {"env": "dev", "filename": "inventory_sales.csv", "content_text": csv_text, "create_node": True, "auto_run": True},
        )
        self.assertEqual(st, 201)
        self.assertEqual(up["run"]["status"], "success")
        self.assertEqual(up["run"]["total_rows"], 3)

        # 3. Create an external SQLite source database, discover tables, ingest, transform, and export to a target SQLite DB!
        src_db = Path(self._tmp.name) / "external_source.db"
        conn = sqlite3.connect(str(src_db))
        conn.execute("CREATE TABLE products (sku TEXT, category TEXT)")
        conn.executemany("INSERT INTO products VALUES (?, ?)", [("A100", "compute"), ("B200", "storage")])
        conn.commit()
        conn.close()

        st, disc, _ = self._req(
            "POST",
            f"/api/workspaces/{ws_id}/connectors/sqlite-tables",
            {"db_path": str(src_db)},
        )
        self.assertEqual(st, 200)
        self.assertEqual(disc["tables"][0]["name"], "products")

        st, sq_node, _ = self._req(
            "POST",
            f"/api/workspaces/{ws_id}/nodes",
            {
                "env": "dev",
                "name": "ext_products",
                "node_type": "ingestion",
                "subtype": "sqlite",
                "layer": "bronze",
                "config": {"db_path": str(src_db), "source_table": "products"},
            },
        )
        self.assertEqual(st, 201)

        st, mart, _ = self._req(
            "POST",
            f"/api/workspaces/{ws_id}/nodes",
            {
                "env": "dev",
                "name": "mart_category_sales",
                "node_type": "sql",
                "layer": "gold",
                "code": (
                    "SELECT p.category, SUM(s.units) AS total_units, ROUND(SUM(s.units * s.price), 2) AS revenue "
                    "FROM {{ ref('src_inventory_sales') }} s JOIN {{ ref('ext_products') }} p ON s.sku = p.sku "
                    "GROUP BY p.category"
                ),
            },
        )
        self.assertEqual(st, 201)

        out_db = Path(self._tmp.name) / "delivered_mart.db"
        st, sink, _ = self._req(
            "POST",
            f"/api/workspaces/{ws_id}/nodes",
            {
                "env": "dev",
                "name": "sink_sqlite_mart",
                "node_type": "sink",
                "subtype": "sqlite",
                "layer": "gold",
                "config": {"format": "sqlite", "target_db_path": str(out_db), "target_table": "category_revenue"},
            },
        )
        self.assertEqual(st, 201)

        # Wire all edges
        self._req("POST", f"/api/workspaces/{ws_id}/edges", {"env": "dev", "source_id": up["node"]["id"], "target_id": mart["id"]})
        self._req("POST", f"/api/workspaces/{ws_id}/edges", {"env": "dev", "source_id": sq_node["id"], "target_id": mart["id"]})
        self._req("POST", f"/api/workspaces/{ws_id}/edges", {"env": "dev", "source_id": mart["id"], "target_id": sink["id"]})

        # Execute the custom-built real-data factory!
        st, run, _ = self._req("POST", f"/api/workspaces/{ws_id}/run", {"env": "dev"})
        self.assertEqual(st, 200)
        self.assertEqual(run["status"], "success")

        # Verify target external SQLite DB received exact computed analytics
        out_conn = sqlite3.connect(str(out_db))
        rows = dict(out_conn.execute("SELECT category, revenue FROM category_revenue").fetchall())
        out_conn.close()
        self.assertEqual(float(rows["compute"]), 840.0)
        self.assertEqual(float(rows["storage"]), 241.5)


if __name__ == "__main__":
    unittest.main()
