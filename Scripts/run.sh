#!/bin/bash
# Builds (release by default), bundles and launches SoundLink.
# Usage: Scripts/run.sh [debug|release]
set -euo pipefail
cd "$(dirname "$0")/.."

CONFIG="${1:-release}"
Scripts/bundle.sh "$CONFIG"

# Restart cleanly if an instance is already running.
pkill -x SoundLink >/dev/null 2>&1 && sleep 0.4 || true
open "dist/SoundLink.app"
