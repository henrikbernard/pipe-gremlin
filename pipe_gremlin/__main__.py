"""CLI entrypoint for Pipe Gremlin (serve, run, deploy, export)."""

from __future__ import annotations

import argparse
import json
import sys

from .config import load_settings
from .deployment import promote_environment, snapshot_env
from .server import PipeGremlinApp, create_http_server


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="pipe-gremlin",
        description="Pipe Gremlin — Industrial Data Engineering Platform & Autonomous Agent Foundry",
    )
    sub = parser.add_subparsers(dest="cmd")

    p_serve = sub.add_parser("serve", help="Start the live Pipe Gremlin workstation server")
    p_serve.add_argument("--host", default="127.0.0.1")
    p_serve.add_argument("--port", type=int, default=8765)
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

    args = parser.parse_args(argv)
    cmd = args.cmd or "serve"
    data_dir = getattr(args, "data_dir", None)
    settings = load_settings(data_dir)
    app = PipeGremlinApp(settings=settings, bootstrap_default=True)

    if cmd == "serve":
        host = getattr(args, "host", settings.host)
        port = getattr(args, "port", settings.port)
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

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
