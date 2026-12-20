"""Tests for multi-env deployment, rollback, cron scheduler, and all 5 autonomous AI agents."""

from __future__ import annotations

import tempfile
import unittest
from datetime import datetime, timezone
from pathlib import Path

from pipe_gremlin.blueprints import load_blueprint_into_env
from pipe_gremlin.config import load_settings
from pipe_gremlin.deployment import compute_graph_diff, promote_environment, rollback_release, snapshot_env, validate_snapshot
from pipe_gremlin.scheduler import cron_matches
from pipe_gremlin.server import PipeGremlinApp


class DeployAndAgentsTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.settings = load_settings(Path(self._tmp.name))
        self.app = PipeGremlinApp(settings=self.settings, bootstrap_default=False)
        self.ws = self.app.store.create_workspace("Agent Foundry", workspace_id="ws_ag")
        load_blueprint_into_env(self.app.store, self.ws["id"], "dev", "aether_commerce")
        self.app.swarm.ensure_agents(self.ws["id"])
        self.app.engine.execute_factory(self.ws["id"], "dev")

    def tearDown(self) -> None:
        self.app.stop_background_services()
        self._tmp.cleanup()

    def test_multi_env_promote_diff_and_rollback(self) -> None:
        res1 = promote_environment(
            self.app.store, self.app.engine, self.ws["id"], "dev", "staging", "Initial v1.0.0", version="v1.0.0"
        )
        self.assertTrue(res1["ok"])
        self.assertEqual(res1["run"]["status"], "success")

        # Edit a SQL node in dev and check diff vs staging
        stg_orders = next(n for n in self.app.store.list_nodes(self.ws["id"], "dev") if n["name"] == "stg_orders_clean")
        self.app.store.update_node(stg_orders["id"], {"code": stg_orders["code"] + "\n-- tuned"})
        diff = compute_graph_diff(snapshot_env(self.app.store, self.ws["id"], "dev"), snapshot_env(self.app.store, self.ws["id"], "staging"))
        self.assertTrue(diff["has_changes"])
        self.assertEqual(diff["modified_nodes"][0]["name"], "stg_orders_clean")

        # Promote v1.0.1 then rollback to v1.0.0
        res2 = promote_environment(self.app.store, self.app.engine, self.ws["id"], "dev", "staging", "Tuned SQL")
        self.assertTrue(res2["ok"])
        rb = rollback_release(self.app.store, self.app.engine, self.ws["id"], res1["release"]["id"])
        self.assertTrue(rb["ok"])
        self.assertEqual(rb["run"]["status"], "success")

    def test_pre_deploy_validation_blocks_broken_python(self) -> None:
        py = next(n for n in self.app.store.list_nodes(self.ws["id"], "dev") if n["node_type"] == "python")
        self.app.store.update_node(py["id"], {"code": "def transform(ctx):\n    return [unclosed("})
        val = validate_snapshot(snapshot_env(self.app.store, self.ws["id"], "dev"))
        self.assertFalse(val["passed"])

    def test_gremlin_chaos_drift_and_patch_01_auto_heal(self) -> None:
        # GREMLIN-05 injects breaking schema drift (amount_usd -> gross_amount_cents)
        chaos = self.app.swarm.trigger_chaos_drill(self.ws["id"], "dev", scenario="schema_drift")
        self.assertTrue(chaos["ok"])
        self.assertNotEqual(chaos["run"]["status"], "success")

        # PATCH-01 reactive hook should have already proposed an auto-heal SQL patch!
        actions = self.app.store.list_agent_actions(self.ws["id"], "dev")
        patch_act = next((a for a in actions if a["agent_id"] == "PATCH-01" and a["action_type"] == "update_node_code"), None)
        self.assertIsNotNone(patch_act, msg=f"Expected PATCH-01 code patch in actions: {actions}")
        self.assertIn("gross_amount_cents", patch_act["proposed_patch"]["new_code"])

        # Applying the patch heals the pipeline completely!
        applied = self.app.swarm.apply_action(patch_act["id"])
        self.assertTrue(applied["ok"])
        self.assertEqual(applied["run"]["status"], "success")

    def test_turbo_aegis_and_forge_agents(self) -> None:
        opt = self.app.swarm.run_optimizer_agent(self.ws["id"], "dev")
        self.assertGreaterEqual(len(opt), 1)
        apply_idx = self.app.swarm.apply_action(opt[0]["id"])
        self.assertTrue(apply_idx["ok"])

        sent = self.app.swarm.run_sentinel_agent(self.ws["id"], "dev")
        self.assertGreaterEqual(len(sent), 1)

        forged = self.app.swarm.run_architect_agent(
            self.ws["id"], "dev",
            "Build a channel revenue summary SQL mart from stg_orders_clean with a quality gate and CSV export",
            auto_execute=True,
        )
        self.assertEqual(len(forged["nodes"]), 3)
        self.assertEqual(forged["run"]["status"], "success")

    def test_cron_parser(self) -> None:
        dt = datetime(2026, 12, 19, 14, 30, tzinfo=timezone.utc)
        self.assertTrue(cron_matches("*/15 * * * *", dt))
        self.assertTrue(cron_matches("30 14 * * *", dt))
        self.assertFalse(cron_matches("0 14 * * *", dt))


if __name__ == "__main__":
    unittest.main()
