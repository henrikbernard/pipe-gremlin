"""Runtime configuration for Pipe Gremlin."""

from __future__ import annotations

import os
from dataclasses import dataclass
from pathlib import Path


@dataclass
class Settings:
    project_root: Path
    data_dir: Path
    exports_dir: Path
    files_dir: Path
    meta_db_path: Path
    host: str = "127.0.0.1"
    port: int = 8765
    python_timeout_sec: int = 20
    max_workers: int = 4
    scheduler_poll_sec: float = 2.0
    # Public origins of the editor behind a reverse proxy, e.g. https://pipes.example.com
    allowed_origins: frozenset[str] = frozenset()
    # Optional external LLM API keys (agents run fully deterministically offline when unset)
    gemini_api_key: str = ""
    openai_api_key: str = ""
    anthropic_api_key: str = ""

    def warehouse_path(self, workspace_id: str, env: str) -> Path:
        safe_ws = "".join(c if c.isalnum() or c in ("-", "_") else "_" for c in workspace_id)
        safe_env = env if env in ("dev", "staging", "prod") else "dev"
        return self.data_dir / f"warehouse_{safe_ws}_{safe_env}.db"

    def ensure_dirs(self) -> None:
        self.data_dir.mkdir(parents=True, exist_ok=True)
        self.exports_dir.mkdir(parents=True, exist_ok=True)
        self.files_dir.mkdir(parents=True, exist_ok=True)


def load_settings(data_dir: str | Path | None = None) -> Settings:
    root = Path(__file__).resolve().parent.parent
    ddir = Path(data_dir or os.environ.get("PIPE_GREMLIN_DATA_DIR", root / ".pipe_gremlin_data"))
    exports = ddir / "exports"
    files = ddir / "files"
    settings = Settings(
        project_root=root,
        data_dir=ddir,
        exports_dir=exports,
        files_dir=files,
        meta_db_path=ddir / "pipe_gremlin_meta.db",
        host=os.environ.get("PIPE_GREMLIN_HOST", "127.0.0.1"),
        port=int(os.environ.get("PIPE_GREMLIN_PORT", "8765")),
        python_timeout_sec=max(1, int(os.environ.get("PIPE_GREMLIN_PY_TIMEOUT", "20"))),
        max_workers=max(1, int(os.environ.get("PIPE_GREMLIN_WORKERS", "4"))),
        allowed_origins=frozenset(
            o.strip().rstrip("/").lower()
            for o in os.environ.get("PIPE_GREMLIN_ALLOWED_ORIGINS", "").split(",")
            if o.strip()
        ),
        gemini_api_key=os.environ.get("GEMINI_API_KEY", ""),
        openai_api_key=os.environ.get("OPENAI_API_KEY", ""),
        anthropic_api_key=os.environ.get("ANTHROPIC_API_KEY", ""),
    )
    settings.ensure_dirs()
    return settings
