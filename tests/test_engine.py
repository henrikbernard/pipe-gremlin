"""Tests for DAG execution engine, ingestion, SQL, Python runner, Quality Gates & Sinks."""

from __future__ import annotations

import tempfile
import unittest
from pathlib import Path

from pipe_gremlin.blueprints import load_blueprint_into_env
from pipe_gremlin.config import load_settings
from pipe_gremlin.models import detect_cycle
from pipe_gremlin.server import PipeGremlinApp


class EngineTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.settings = load_settings(Path(self._tmp.name))
        self.app = PipeGremlinApp(settings=self.settings, bootstrap_default=False)
        self.ws = self.app.store.create_workspace("Test Foundry", workspace_id="ws_test")

    def tearDown(self) -> None:
        self.app.stop_background_services()
        self._tmp.cleanup()

    def test_full_aether_commerce_blueprint_execution(self) -> None:
        load_blueprint_into_env(self.app.store, self.ws["id"], "dev", "aether_commerce")
        run = self.app.engine.execute_factory(self.ws["id"], "dev")
        self.assertEqual(run["status"], "success", msg=str(run))
        self.assertEqual(run["nodes_failed"], 0)
        self.assertEqual(run["nodes_succeeded"], 12)
        self.assertGreater(run["total_rows"], 500)

        # Verify Gold mart materialized real analytical rows
        res = self.app.warehouse.execute_query(self.ws["id"], "dev", "SELECT * FROM mart_executive_kpis")
        self.assertGreater(res["row_count"], 0)
        self.assertIn("total_revenue_usd", res["columns"])

        # Verify Sink wrote real JSON export artifact
        export_file = self.settings.exports_dir / f"{self.ws['id']}_dev_sink_warehouse_export.json"
        self.assertTrue(export_file.exists())
        self.assertGreater(export_file.stat().st_size, 50)

    def test_csv_ingestion_python_transform_and_quality_quarantine(self) -> None:
        src = self.app.store.create_node(
            self.ws["id"],
            "dev",
            {
                "name": "csv_raw",
                "node_type": "ingestion",
                "subtype": "csv",
                "layer": "bronze",
                "code": "id,amount\n1,100\n2,-50\n3,250\n",
            },
        )
        py = self.app.store.create_node(
            self.ws["id"],
            "dev",
            {
                "name": "py_double",
                "node_type": "python",
                "layer": "silver",
                "code": 'def transform(ctx):\n    return [{**r, "doubled": float(r["amount"]) * 2} for r in ctx.input("csv_raw")]\n',
            },
        )
        qg = self.app.store.create_node(
            self.ws["id"],
            "dev",
            {
                "name": "qg_pos",
                "node_type": "quality",
                "layer": "ops",
                "config": {
                    "checks": [
                        {"name": "positive_amount", "type": "range", "column": "amount", "min": 0, "severity": "block"}
                    ]
                },
            },
        )
        downstream = self.app.store.create_node(
            self.ws["id"],
            "dev",
            {
                "name": "mart_blocked",
                "node_type": "sql",
                "layer": "gold",
                "code": "SELECT * FROM {{ ref('qg_pos') }}",
            },
        )
        self.app.store.create_edge(self.ws["id"], "dev", {"source_id": src["id"], "target_id": py["id"]})
        self.app.store.create_edge(self.ws["id"], "dev", {"source_id": py["id"], "target_id": qg["id"]})
        self.app.store.create_edge(self.ws["id"], "dev", {"source_id": qg["id"], "target_id": downstream["id"]})

        run = self.app.engine.execute_factory(self.ws["id"], "dev")
        self.assertEqual(run["status"], "partial")
        # Quality gate should fail & block downstream
        nrs = {nr["node_name"]: nr for nr in run["node_runs"]}
        self.assertEqual(nrs["csv_raw"]["status"], "success")
        self.assertEqual(nrs["py_double"]["status"], "success")
        self.assertEqual(nrs["qg_pos"]["status"], "failed")
        self.assertEqual(nrs["mart_blocked"]["status"], "skipped")

        # Violating row should be materialized in quarantine table
        q_tbl = self.app.warehouse.read_table(self.ws["id"], "dev", "qg_pos__quarantine")
        self.assertTrue(q_tbl["exists"])
        self.assertEqual(q_tbl["total_rows"], 1)
        self.assertEqual(q_tbl["rows"][0]["amount"], -50)

    def test_cycle_detection(self) -> None:
        nodes = [{"id": "a"}, {"id": "b"}, {"id": "c"}]
        edges = [{"source_id": "a", "target_id": "b"}, {"source_id": "b", "target_id": "c"}, {"source_id": "c", "target_id": "a"}]
        cyc = detect_cycle(nodes, edges)
        self.assertIsNotNone(cyc)

    def test_iot_and_fintech_blueprints_execute_cleanly(self) -> None:
        for bp in ("iot_foundry", "fintech_ledger"):
            load_blueprint_into_env(self.app.store, self.ws["id"], "dev", bp)
            run = self.app.engine.execute_factory(self.ws["id"], "dev")
            self.assertEqual(run["status"], "success", msg=f"Blueprint {bp} failed: {run}")


if __name__ == "__main__":
    unittest.main()
