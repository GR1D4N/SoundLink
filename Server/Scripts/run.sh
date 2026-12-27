#!/bin/bash
# Runs the server locally in development mode (TLS off on 127.0.0.1:8090).
# Override with env: SL_ADDR, SL_DATA_DIR, SL_TLS_MODE, ...
set -euo pipefail
cd "$(dirname "$0")/.."

export SL_ADDR="${SL_ADDR:-127.0.0.1:8090}"
export SL_DATA_DIR="${SL_DATA_DIR:-data}"
export SL_TLS_MODE="${SL_TLS_MODE:-off}"
# Dev mode talks to local sources (smoke.sh serves audio from 127.0.0.1).
export SL_ALLOW_PRIVATE_SOURCES="${SL_ALLOW_PRIVATE_SOURCES:-1}"

go build -o bin/soundlink-server ./cmd/server
exec ./bin/soundlink-server
