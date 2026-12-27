#!/bin/bash
# Builds the SoundLink server binary into Server/bin/.
# Usage: Scripts/build.sh [linux|darwin|auto]
set -euo pipefail
cd "$(dirname "$0")/.."

TARGET="${1:-auto}"
case "$TARGET" in
  auto)
  GOOS=$(go env GOOS) GOARCH=$(go env GOARCH) ;;
  linux)
  GOOS=linux GOARCH=arm64 ;;
  darwin)
  GOOS=darwin GOARCH=arm64 ;;
  *) echo "unknown target: $TARGET" >&2; exit 1 ;;
esac

mkdir -p bin
CGO_ENABLED=0 GOOS="$GOOS" GOARCH="$GOARCH" go build -trimpath -ldflags "-s -w" -o bin/soundlink-server ./cmd/server
echo "Built bin/soundlink-server ($GOOS/$GOARCH)"
