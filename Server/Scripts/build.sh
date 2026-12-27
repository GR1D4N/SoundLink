#!/bin/bash
# Builds the SoundLink server binary into Server/bin/.
# Usage: Scripts/build.sh [linux|darwin|auto] [arm64|amd64]
#   auto (default)  — host OS/arch (arch may be overridden by the 2nd argument)
#   linux|darwin    — cross-compile, arm64 by default (override with the 2nd argument)
set -euo pipefail
cd "$(dirname "$0")/.."

TARGET="${1:-auto}"
ARCH="${2:-}"

case "$TARGET" in
  auto)
  GOOS=$(go env GOOS)
  GOARCH="${ARCH:-$(go env GOARCH)}"
  ;;
  linux|darwin)
  GOOS="$TARGET"
  GOARCH="${ARCH:-arm64}"
  ;;
  *) echo "unknown target: $TARGET (expected linux|darwin|auto)" >&2; exit 1 ;;
esac

case "$GOARCH" in
  arm64|amd64) ;;
  *) echo "unknown arch: $GOARCH (expected arm64|amd64)" >&2; exit 1 ;;
esac

mkdir -p bin
CGO_ENABLED=0 GOOS="$GOOS" GOARCH="$GOARCH" go build -trimpath -ldflags "-s -w" -o bin/soundlink-server ./cmd/server
echo "Built bin/soundlink-server ($GOOS/$GOARCH)"
