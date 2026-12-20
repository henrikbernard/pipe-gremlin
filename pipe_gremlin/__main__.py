"""CLI entrypoint for Pipe Gremlin (serve, run, deploy, export)."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

from .config import load_settings
from .deployment import promote_environment, snapshot_env
from .server import PipeGremlinApp, create_http_server
from .tick_importer import import_tick_snapshot


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="pipe-gremlin",
        description="Pipe Gremlin — Industrial Data Engineering Platform & Autonomous Agent Foundry",
    )
    sub = parser.add_subparsers(dest="cmd")

    p_serve = sub.add_parser("serve", help="Start the live Pipe Gremlin workstation server")
    p_serve.add_argument("--host", default=None)
    p_serve.add_argument("--port", type=int, default=None)
    p_serve.add_argument("--data-dir", default=None)

    p_run = sub.add_parser("run", help="Execute a factory DAG from the command line")
    p_run.add_argument("--workspace", default="ws_aether")
    p_run.add_argument("--env", default="dev")
    p_run.add_argument("--data-dir", default=None)

    p_dep = sub.add_parser("deploy", help="Promote a factory across environments")
    p_dep.add_argument("--workspace", default="ws_aether")
    p_dep.add_argument("--from", dest="src", default="dev")
    p_dep.add_argument("--to", dest="tgt", default="staging")
    p_dep.add_argument("--message", "-m", default="CLI promotion")
    p_dep.add_argument("--data-dir", default=None)

    p_exp = sub.add_parser("export", help="Export a factory environment as JSON blueprint")
    p_exp.add_argument("--workspace", default="ws_aether")
    p_exp.add_argument("--env", default="dev")
    p_exp.add_argument("--data-dir", default=None)

    p_tick = sub.add_parser("import-tick", help="Scaffold a 3D factory from a `tick` discovery snapshot.json")
    p_tick.add_argument("snapshot", help="Path to snapshot.json produced by `tick discover`")
    p_tick.add_argument("--workspace", default="ws_aether")
    p_tick.add_argument("--new-workspace", action="store_true", help="Create a new workspace named after the tick source")
    p_tick.add_argument("--env", default="dev")
    p_tick.add_argument("--max-tables", type=int, default=12)
    p_tick.add_argument("--no-run", action="store_true", help="Skip initial execution after scaffolding")
    p_tick.add_argument("--data-dir", default=None)

    args = parser.parse_args(argv)
    cmd = args.cmd or "serve"
    data_dir = getattr(args, "data_dir", None)
    settings = load_settings(data_dir)
    app = PipeGremlinApp(settings=settings, bootstrap_default=True)

    if cmd == "serve":
        host = getattr(args, "host", None) or settings.host
        port = getattr(args, "port", None)
        port = settings.port if port is None else port
        app.start_background_services()
        srv = create_http_server(app, host=host, port=port)
        print(f"[PIPE GREMLIN] Industrial Data Foundry online at http://{host}:{port}")
        print(f"[PIPE GREMLIN] Data directory: {settings.data_dir}")
        try:
            srv.serve_forever()
        except KeyboardInterrupt:
            print("\n[PIPE GREMLIN] Shutting down foundry...")
        finally:
            app.stop_background_services()
            srv.server_close()
        return 0

    if cmd == "run":
        res = app.engine.execute_factory(args.workspace, args.env, trigger_type="manual", triggered_by="cli")
        print(json.dumps(res, indent=2, default=str))
        return 0 if res["status"] == "success" else 1

    if cmd == "deploy":
        res = promote_environment(app.store, app.engine, args.workspace, args.src, args.tgt, args.message, author="cli", role="admin")
        print(json.dumps(res, indent=2, default=str))
        return 0 if res.get("ok") else 1

    if cmd == "export":
        print(json.dumps(snapshot_env(app.store, args.workspace, args.env), indent=2, default=str))
        return 0

    if cmd == "import-tick":
        snap_path = Path(args.snapshot)
        snap = json.loads(snap_path.read_text(encoding="utf-8"))
        ws_id = args.workspace
        if args.new_workspace:
            ov = snap.get("overview") or {}
            ws = app.store.create_workspace(
                name=f"tick: {ov.get('database_name', snap_path.stem)} ({ov.get('dialect', 'db')})",
                description=f"Imported from tick snapshot {snap_path.name}",
            )
            ws_id = ws["id"]
            app.swarm.ensure_agents(ws_id)
        res = import_tick_snapshot(
            store=app.store,
            engine=app.engine,
            workspace_id=ws_id,
            env=args.env,
            snapshot=snap,
            max_tables=args.max_tables,
            auto_run=not args.no_run,
            actor="cli",
            role="admin",
        )
        print(json.dumps({"workspace_id": ws_id, **res}, indent=2, default=str))
        return 0 if (args.no_run or (res.get("run") or {}).get("status") == "success") else 1

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
