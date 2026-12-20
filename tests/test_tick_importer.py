"""Tests for `tick` DiscoveryResult snapshot.json -> 3D Pipe Gremlin factory importer."""

from __future__ import annotations

import json
import sqlite3
import tempfile
import threading
import unittest
import urllib.request
from pathlib import Path
from typing import Any

from pipe_gremlin.config import load_settings
from pipe_gremlin.server import PipeGremlinApp, create_http_server
from pipe_gremlin.tick_importer import import_tick_snapshot, is_tick_snapshot


def _sample_erp_tick_snapshot(sqlite_db_path: Path | None = None) -> dict[str, Any]:
    dialect = "sqlite" if sqlite_db_path else "postgresql"
    url = f"sqlite:///{sqlite_db_path}" if sqlite_db_path else "postgresql://readonly@erp.internal:5432/sap_prod"
    return {
        "schema_version": "1.1",
        "overview": {
            "dialect": dialect,
            "driver": "sqlite3" if sqlite_db_path else "psycopg",
            "database_name": "plant_ohio",
            "sanitized_url": url,
            "discovered_at": "2026-12-19T20:00:00Z",
            "table_count": 3,
        },
        "tables": [
            {
                "schema_name": "public",
                "name": "customers",
                "full_name": "public.customers",
                "table_type": "table",
                "row_count": 50,
                "quality_score": 94,
                "primary_key": ["customer_id"],
                "recommendations": {"entity_role": "dimension", "ingestion_strategy": "incremental_merge"},
                "columns": [
                    {"name": "customer_id", "raw_type": "TEXT", "canonical_type": "string", "nullable": False, "is_primary_key": True,
                     "profile": {"null_rate": 0.0, "top_values": [{"value": "C-101", "count": 1, "rate": 0.5}, {"value": "C-102", "count": 1, "rate": 0.5}]}},
                    {"name": "contact_email", "raw_type": "TEXT", "canonical_type": "string", "nullable": False,
                     "profile": {"null_rate": 0.0, "sample_values": ["alice@corp.test", "bob@corp.test"],
                                 "pii_findings": [{"category": "email", "confidence": "high", "score": 0.98}]}},
                    {"name": "cad_drawing_path", "raw_type": "TEXT", "canonical_type": "string", "nullable": True,
                     "profile": {"null_rate": 0.1, "sample_values": ["/itar/spec_a.cad"],
                                 "governance_findings": [{"category": "ip_or_export_controlled", "confidence": "high", "uc_policy": "uc_tag", "uc_tag_key": "itar", "uc_tag_value": "restricted"}]}},
                ],
            },
            {
                "schema_name": "public",
                "name": "aufk_orders",
                "full_name": "public.aufk_orders",
                "table_type": "table",
                "semantic_name": "work_orders",
                "business_description": "SAP production work orders",
                "row_count": 120,
                "quality_score": 88,
                "primary_key": ["aufnr"],
                "recommendations": {"entity_role": "fact", "ingestion_strategy": "incremental_merge"},
                "columns": [
                    {"name": "aufnr", "raw_type": "TEXT", "canonical_type": "string", "semantic_name": "order_number", "nullable": False, "is_primary_key": True,
                     "profile": {"null_rate": 0.0}},
                    {"name": "customer_id", "raw_type": "TEXT", "canonical_type": "string", "nullable": False, "is_foreign_key": True,
                     "profile": {"null_rate": 0.0}},
                    {"name": "erdat", "raw_type": "TEXT", "canonical_type": "string", "semantic_name": "created_date", "nullable": False,
                     "profile": {"null_rate": 0.0, "legacy_date": {"encoding": "yyyymmdd_str", "confidence": "high", "sample_match_rate": 1.0, "spark_expression": "to_date(erdat, 'yyyyMMdd')"}}},
                    {"name": "stprs", "raw_type": "REAL", "canonical_type": "decimal", "semantic_name": "standard_price", "nullable": False,
                     "profile": {"null_rate": 0.0, "min_value": "15.0", "max_value": "450.0",
                                 "governance_findings": [{"category": "commercial_sensitive", "confidence": "high", "uc_policy": "column_mask", "uc_tag_key": "cost", "uc_tag_value": "confidential"}]}},
                ],
            },
            {
                "schema_name": "public",
                "name": "bom_links",
                "full_name": "public.bom_links",
                "table_type": "table",
                "row_count": 30,
                "quality_score": 96,
                "primary_key": ["link_id"],
                "hierarchy": {"pattern": "bom", "parent_column": "parent_part", "child_column": "child_part", "reason": "Self-referential BOM"},
                "recommendations": {"entity_role": "bridge", "ingestion_strategy": "full_refresh"},
                "columns": [
                    {"name": "link_id", "raw_type": "INTEGER", "canonical_type": "integer", "nullable": False, "is_primary_key": True, "profile": {"null_rate": 0.0}},
                    {"name": "parent_part", "raw_type": "TEXT", "canonical_type": "string", "nullable": False,
                     "profile": {"null_rate": 0.0, "sample_values": ["ASM-1", "SUB-2"]}},
                    {"name": "child_part", "raw_type": "TEXT", "canonical_type": "string", "nullable": False,
                     "profile": {"null_rate": 0.0, "sample_values": ["SUB-2", "BOLT-9"]}},
                ],
            },
        ],
        "relationships": [
            {
                "source_table": "public.aufk_orders",
                "source_column": "customer_id",
                "target_table": "public.customers",
                "target_column": "customer_id",
                "kind": "inferred_name_and_values",
                "confidence": 0.95,
                "overlap_rate": 1.0,
            }
        ],
        "lineage": [],
    }


class TickImporterTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.settings = load_settings(Path(self._tmp.name))
        self.app = PipeGremlinApp(settings=self.settings, bootstrap_default=False)
        self.ws = self.app.store.create_workspace("Tick Target", workspace_id="ws_tick")
        self.server = create_http_server(self.app, host="127.0.0.1", port=0)
        self.port = self.server.server_address[1]
        self.base = f"http://127.0.0.1:{self.port}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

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
        with urllib.request.urlopen(req, timeout=15) as resp:
            return resp.status, json.loads(resp.read().decode("utf-8"))

    def test_erp_tick_snapshot_scaffolds_and_executes_full_3d_factory(self) -> None:
        snap = _sample_erp_tick_snapshot()
        self.assertTrue(is_tick_snapshot(snap))

        res = import_tick_snapshot(
            self.app.store, self.app.engine, self.ws["id"], "dev", snap, auto_run=True
        )
        self.assertEqual(res["source_database"], "plant_ohio")
        self.assertEqual(res["run"]["status"], "success", msg=str(res["run"]))
        self.assertGreaterEqual(res["nodes_created"], 10)
        self.assertGreaterEqual(res["governance_policies_imported"], 4)

        node_names = {n["name"] for n in self.app.store.list_nodes(self.ws["id"], "dev")}
        self.assertIn("raw_aufk_orders", node_names)
        self.assertIn("slv_aufk_orders", node_names)
        self.assertIn("qg_aufk_orders", node_names)
        self.assertIn("mart_aufk_orders_enriched", node_names)
        self.assertIn("gold_bom_links_exploded", node_names)

        # Verify legacy YYYYMMDD date was converted to ISO YYYY-MM-DD & semantic alias applied
        slv_orders = self.app.warehouse.read_table(self.ws["id"], "dev", "slv_aufk_orders", limit=5)
        self.assertIn("order_number", slv_orders["columns"])
        self.assertIn("created_date", slv_orders["columns"])
        self.assertIn("-", str(slv_orders["rows"][0]["created_date"]))

        # Verify tick PII + ITAR policies dynamically mask for Analyst role via HTTP API
        st, sql_res = self._req(
            "POST",
            f"/api/workspaces/{self.ws['id']}/sql/query",
            {"env": "dev", "sql": "SELECT customer_id, contact_email, cad_drawing_path FROM slv_customers LIMIT 3"},
            role="analyst",
        )
        self.assertEqual(st, 200)
        self.assertIn("***@", sql_res["rows"][0]["contact_email"])
        self.assertEqual(sql_res["rows"][0]["cad_drawing_path"], "[REDACTED]")

    def test_file_drop_auto_detects_tick_snapshot_and_binds_live_sqlite(self) -> None:
        # Build a real local SQLite DB referenced by tick's sanitized_url
        live_db = Path(self._tmp.name) / "live_plant.db"
        conn = sqlite3.connect(str(live_db))
        conn.execute("CREATE TABLE customers (customer_id TEXT, contact_email TEXT, cad_drawing_path TEXT)")
        conn.execute("INSERT INTO customers VALUES ('C-900', 'live@factory.io', '/itar/secret.cad')")
        conn.execute("CREATE TABLE aufk_orders (aufnr TEXT, customer_id TEXT, erdat TEXT, stprs REAL)")
        conn.execute("INSERT INTO aufk_orders VALUES ('WO-1', 'C-900', '20261219', 325.5)")
        conn.execute("CREATE TABLE bom_links (link_id INTEGER, parent_part TEXT, child_part TEXT)")
        conn.execute("INSERT INTO bom_links VALUES (1, 'TOP', 'MID'), (2, 'MID', 'LEAF')")
        conn.commit()
        conn.close()

        snap = _sample_erp_tick_snapshot(sqlite_db_path=live_db)

        # Drop snapshot.json via the normal file upload endpoint!
        st, up = self._req(
            "POST",
            f"/api/workspaces/{self.ws['id']}/files/upload",
            {
                "env": "dev",
                "filename": "snapshot.json",
                "content_text": json.dumps(snap),
                "create_node": True,
                "auto_run": True,
            },
        )
        self.assertEqual(st, 201)
        self.assertTrue(up["tick_imported"])
        self.assertEqual(up["live_connectors_bound"], 3)
        self.assertEqual(up["run"]["status"], "success")

        # Verify real data from live_plant.db flowed all the way into the Gold star mart!
        mart = self.app.warehouse.read_table(self.ws["id"], "dev", "mart_aufk_orders_enriched", limit=5)
        self.assertEqual(mart["total_rows"], 1)
        self.assertEqual(mart["rows"][0]["order_number"], "WO-1")
        self.assertEqual(mart["rows"][0]["created_date"], "2026-12-19")


if __name__ == "__main__":
    unittest.main()
