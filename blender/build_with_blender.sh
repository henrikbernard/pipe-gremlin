#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"

if command -v blender >/dev/null 2>&1; then
  echo "[PIPE GREMLIN] Blender found — generating native .blend & .glb assets..."
  blender --background --python "$ROOT/blender/generate_factorio_assets.py"
else
  echo "[PIPE GREMLIN] Blender not found in PATH — running pure-Python GLB 2.0 industrial compiler..."
  python3 "$ROOT/blender/compile_glb_assets.py"
fi
