#!/bin/bash
# End-to-end smoke test against a running server (default http://127.0.0.1:8090).
# Exercises: create -> addURL -> play/seek -> proxy stream -> upload -> Range.
# Requires: curl, python3. Usage: SL_SERVER=http://host:port Scripts/smoke.sh [audio-url]
#
# The script does not start the server itself. With the built-in local source
# (http://127.0.0.1:<free port>) the server must allow private/loopback addresses:
#
#   SL_ALLOW_PRIVATE_SOURCES=1 Scripts/run.sh
#
# Otherwise the SSRF guard rejects addURL with 400/502.
set -euo pipefail
S="${SL_SERVER:-http://127.0.0.1:8090}"
AUDIO="${1:-}"
TMPD=""

say() { printf '\033[1;35m==\033[0m %s\n' "$*"; }
fail() { printf '\033[1;31mFAIL\033[0m %s\n' "$*" >&2; exit 1; }
cleanup() { [ -n "$TMPD" ] && rm -rf "$TMPD" || true; }
trap cleanup EXIT

say "server info at $S"
curl -fsS "$S/api/v1/info" >/dev/null || fail "server not reachable"

say "create collaborative room"
RESP="$(curl -fsS -X POST "$S/api/v1/rooms" -H 'Content-Type: application/json' \
  -d '{"name":"smoke","collaborative":true}')"
RID="$(printf %s "$RESP" | python3 -c 'import sys,json;print(json.load(sys.stdin)["room"]["id"])')"
HOST="$(printf %s "$RESP" | python3 -c 'import sys,json;print(json.load(sys.stdin)["hostToken"])')"
SHARE="$(printf %s "$RESP" | python3 -c 'import sys,json;print(json.load(sys.stdin)["shareURL"])')"
GUEST="${SHARE##*#}"
say "room $RID share $SHARE"

if [ -z "$AUDIO" ]; then
  say "spin up a local audio source (python3 http.server)"
  say "note: the server must run with SL_ALLOW_PRIVATE_SOURCES=1 for 127.0.0.1 sources"
  TMPD="$(mktemp -d)"
  python3 - "$TMPD" <<'PY'
import sys, os
data = bytes((i * 37) % 251 for i in range(200_000))
open(os.path.join(sys.argv[1], "tone.mp3"), "wb").write(data)
PY
  # A fixed port collides with whatever else the machine runs (a stale
  # http.server on 8123 silently answers 404 for our file). The OS assigns a
  # free port instead; override with SL_SMOKE_PORT when a fixed one is needed.
  PORT="${SL_SMOKE_PORT:-0}"
  (cd "$TMPD" && exec python3 -u -m http.server "$PORT" --bind 127.0.0.1 >"$TMPD/http.log" 2>&1) &
  HTTPD=$!
  trap 'kill $HTTPD 2>/dev/null || true; cleanup' EXIT
  BOUND=""
  for _ in $(seq 1 50); do
    BOUND="$(sed -n 's/.*port \([0-9][0-9]*\).*/\1/p' "$TMPD/http.log" | head -n 1)"
    [ -n "$BOUND" ] && break
    sleep 0.1
  done
  [ -n "$BOUND" ] || fail "local http.server did not start"
  AUDIO="http://127.0.0.1:$BOUND/tone.mp3"
  SOURCE_FILE="$TMPD/tone.mp3"
else
  SOURCE_FILE=""
fi

say "addURL $AUDIO (async: 202 + очередь придёт по WebSocket)"
CODE="$(curl -s -o /tmp/sl-smoke-add -w '%{http_code}' -X POST "$S/api/v1/rooms/$RID/tracks/addURL" \
  -H "Authorization: Bearer $HOST" -H 'Content-Type: application/json' \
  -d "{\"url\":\"$AUDIO\"}")"
if [ "$CODE" != "202" ]; then
  case "$CODE" in
    400|502)
      printf '\033[1;33mHINT\033[0m addURL was rejected (%s). A local/private source needs\n' "$CODE" >&2
      printf '      SL_ALLOW_PRIVATE_SOURCES=1 on the server (SSRF guard is on by default).\n' >&2
      ;;
  esac
  fail "addURL returned $CODE: $(cat /tmp/sl-smoke-add)"
fi
TID=""
for _ in $(seq 1 30); do
  TID="$(curl -fsS "$S/api/v1/rooms/$RID" -H "Authorization: Bearer $HOST" \
    | python3 -c 'import sys,json
r=json.load(sys.stdin)["room"]
print(r["queue"][0] if r["queue"] else "")' 2>/dev/null || true)"
  [ -n "$TID" ] && break
  sleep 1
done
[ -n "$TID" ] || fail "track never appeared in the room queue"
say "track $TID"

say "guest: play + seek"
curl -fsS -o /dev/null -X POST "$S/api/v1/rooms/$RID/play" \
  -H "Authorization: Bearer $GUEST" -H 'Content-Type: application/json' -d "{\"trackID\":\"$TID\"}"
curl -fsS -o /dev/null -X POST "$S/api/v1/rooms/$RID/seek" \
  -H "Authorization: Bearer $GUEST" -H 'Content-Type: application/json' -d '{"position":3}'

say "full stream via proxy (ticket only, no Authorization header)"
TICKET="$(curl -fsS "$S/api/v1/rooms/$RID/ticket?trackID=$TID" -H "Authorization: Bearer $GUEST")"
URL="$(printf %s "$TICKET" | python3 -c 'import sys,json;print(json.load(sys.stdin)["url"])')"
CODE="$(curl -s -o /tmp/sl-smoke-full -w '%{http_code}' "$S$URL")"
SIZE="$(wc -c < /tmp/sl-smoke-full | tr -d ' ')"
[ "$CODE" = "200" ] && [ "$SIZE" -gt 0 ] || fail "proxy stream returned $CODE / $SIZE bytes"
say "proxy OK ($CODE, $SIZE bytes)"

if [ -n "$SOURCE_FILE" ]; then
  say "upload (host) + ranged fetch from stored file"
  UP="$(curl -fsS -X POST "$S/api/v1/rooms/$RID/upload?title=upload&duration=5" \
    -H "Authorization: Bearer $HOST" -H 'Content-Type: audio/mpeg' \
    --data-binary "@$SOURCE_FILE")"
  UTID="$(printf %s "$UP" | python3 -c 'import sys,json;print(json.load(sys.stdin)["track"]["id"])')"
  UTICKET="$(curl -fsS "$S/api/v1/rooms/$RID/ticket?trackID=$UTID" -H "Authorization: Bearer $HOST")"
  UURL="$(printf %s "$UTICKET" | python3 -c 'import sys,json;print(json.load(sys.stdin)["url"])')"
  CODE="$(curl -s -o /tmp/sl-smoke-part -w '%{http_code}' -H 'Range: bytes=10-109' "$S$UURL")"
  SIZE="$(wc -c < /tmp/sl-smoke-part | tr -d ' ')"
  [ "$CODE" = "206" ] && [ "$SIZE" = "100" ] || fail "range on upload returned $CODE / $SIZE bytes"
  say "range OK (206, 100 bytes)"
fi

say "foreign token must be rejected (404)"
CODE="$(curl -s -o /dev/null -w '%{http_code}' "$S/api/v1/rooms/$RID" -H 'Authorization: Bearer nope')"
[ "$CODE" = "404" ] || fail "expected 404, got $CODE"

say "ALL GOOD ✔"
