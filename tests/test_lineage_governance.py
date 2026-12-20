"""Tests for column-level lineage, blast radius, PII scanner, and dynamic RBAC masking."""

from __future__ import annotations

import tempfile
import unittest
from pathlib import Path

from pipe_gremlin.blueprints import load_blueprint_into_env
from pipe_gremlin.config import load_settings
from pipe_gremlin.governance import apply_dynamic_masking
from pipe_gremlin.lineage import build_lineage_graph, compute_blast_radius
from pipe_gremlin.server import PipeGremlinApp


class LineageAndGovernanceTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.settings = load_settings(Path(self._tmp.name))
        self.app = PipeGremlinApp(settings=self.settings, bootstrap_default=False)
        self.ws = self.app.store.create_workspace("Gov Foundry", workspace_id="ws_gov")
        load_blueprint_into_env(self.app.store, self.ws["id"], "dev", "aether_commerce")
        self.app.engine.execute_factory(self.ws["id"], "dev")

    def tearDown(self) -> None:
        self.app.stop_background_services()
        self._tmp.cleanup()

    def test_column_level_lineage_and_blast_radius(self) -> None:
        nodes = self.app.store.list_nodes(self.ws["id"], "dev")
        edges = self.app.store.list_edges(self.ws["id"], "dev")
        lin = build_lineage_graph(nodes, edges)
        self.assertGreater(len(lin["column_edges"]), 25)

        raw_orders = next(n for n in nodes if n["name"] == "raw_orders")
        blast = compute_blast_radius(nodes, edges, raw_orders["id"], column_name="amount_usd")
        self.assertGreaterEqual(blast["impact_count"], 5)
        down_tables = {c["table_name"] for c in blast["downstream_columns"]}
        self.assertIn("stg_orders_clean", down_tables)

    def test_pii_detection_and_dynamic_role_masking(self) -> None:
        cols = self.app.store.list_governance_columns(self.ws["id"], "dev")
        pii = [c for c in cols if c["classification"] == "PII_HIGH"]
        self.assertGreaterEqual(len(pii), 4)
        pii_names = {c["column_name"] for c in pii}
        self.assertIn("email", pii_names)
        self.assertIn("ssn_last4", pii_names)

        raw_cust = next(n for n in self.app.store.list_nodes(self.ws["id"], "dev") if n["name"] == "raw_customers")
        preview = self.app.warehouse.read_table(self.ws["id"], "dev", raw_cust["table_name"], limit=10)

        # Engineer sees raw email
        eng_rows, eng_masked = apply_dynamic_masking(
            self.app.store, self.ws["id"], "dev", "engineer", preview["columns"], preview["rows"], node_id=raw_cust["id"]
        )
        self.assertEqual(eng_masked, [])
        self.assertNotIn("***@", eng_rows[0]["email"])

        # Analyst gets masked PII dynamically
        ana_rows, ana_masked = apply_dynamic_masking(
            self.app.store, self.ws["id"], "dev", "analyst", preview["columns"], preview["rows"], node_id=raw_cust["id"]
        )
        self.assertIn("email", ana_masked)
        self.assertIn("***@", ana_rows[0]["email"])
        self.assertEqual(ana_rows[0]["ssn_last4"], "[REDACTED]")


if __name__ == "__main__":
    unittest.main()
