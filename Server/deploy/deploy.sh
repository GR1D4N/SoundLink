#!/usr/bin/env bash
# One-command deployment: SoundLink server behind Caddy (automatic HTTPS).
#
#   ./deploy.sh soundlink.example.com [admin@example.com]
#
# Requirements on the host: docker + docker compose, DNS A/AAAA record of the
# domain pointing at this machine, ports 80/443 free.
set -euo pipefail
cd "$(dirname "$0")"

USAGE="usage: ./deploy.sh <domain> [email]"
DOMAIN="${1:?$USAGE}"
DOMAIN="$(printf '%s' "$DOMAIN" | tr '[:upper:]' '[:lower:]')"
EMAIL="${2:-admin@${DOMAIN}}"

# Reserved documentation domains never resolve to a real host and cannot get
# a certificate; catch the copy-paste mistake before building anything.
case "$DOMAIN" in
  example.com|*.example.com|example.net|*.example.net|example.org|*.example.org)
    echo "refusing to deploy: $DOMAIN is a reserved example domain" >&2
    echo "pass the real domain, e.g. ./deploy.sh soundlink.mydomain.tld" >&2
    exit 1
    ;;
  *.*) ;;
  *)
    echo "not a domain name: $DOMAIN" >&2
    exit 1
    ;;
esac

command -v docker >/dev/null 2>&1 || { echo "docker is not installed" >&2; exit 1; }
docker compose version >/dev/null 2>&1 || { echo "docker compose v2 is required" >&2; exit 1; }

if [ ! -f .env ]; then
  cat > .env <<EOF
SL_DOMAIN=$DOMAIN
SL_ACME_EMAIL=$EMAIL
EOF
  echo "created .env (SL_DOMAIN=$DOMAIN)"
else
  ENV_DOMAIN="$(sed -n 's/^SL_DOMAIN=//p' .env | tail -n 1)"
  if [ "$ENV_DOMAIN" != "$DOMAIN" ]; then
    echo "error: .env has SL_DOMAIN='$ENV_DOMAIN', but '$DOMAIN' was requested" >&2
    echo "edit .env (or remove it) and run again" >&2
    exit 1
  fi
  echo "using existing .env (SL_DOMAIN=$DOMAIN)"
  if grep -q '^SL_PORT=' .env; then
    echo "note: SL_PORT in .env is ignored — the server always listens on :8090 inside the compose network"
  fi
fi

# Both services: the server has a healthcheck, Caddy is the public edge.
echo "building and starting server + caddy…"
docker compose up -d --build --remove-orphans

wait_healthy() {
  service="$1"
  timeout="${2:-180}"
  cid="$(docker compose ps -q "$service")"
  if [ -z "$cid" ]; then
    echo "error: no container for service '$service'" >&2
    return 1
  fi
  waited=0
  while :; do
    state="$(docker inspect -f '{{if .State.Health}}{{.State.Health.Status}}{{else}}{{.State.Status}}{{end}}' "$cid" 2>/dev/null || echo unknown)"
    case "$state" in
      healthy|running)
        echo "  $service: $state"
        return 0
        ;;
      unhealthy|exited|dead)
        echo "error: $service is $state" >&2
        docker compose logs --tail=40 "$service" >&2 || true
        return 1
        ;;
    esac
    if [ "$waited" -ge "$timeout" ]; then
      echo "error: $service did not become healthy within ${timeout}s (state: $state)" >&2
      docker compose logs --tail=40 "$service" >&2 || true
      return 1
    fi
    sleep 2
    waited=$((waited + 2))
  done
}

echo "waiting for the server healthcheck…"
wait_healthy server 180

# Caddy starts once the server is healthy; give it a moment and fail fast if it
# exits (usually a broken Caddyfile or ports 80/443 already taken).
echo "waiting for caddy…"
CADDY_WAITED=0
while :; do
  CADDY_CID="$(docker compose ps -q caddy 2>/dev/null || true)"
  if [ -n "$CADDY_CID" ]; then
    CADDY_STATE="$(docker inspect -f '{{.State.Status}}' "$CADDY_CID" 2>/dev/null || echo unknown)"
    case "$CADDY_STATE" in
      running)
        echo "  caddy: running"
        break
        ;;
      exited|dead)
        echo "error: caddy is $CADDY_STATE — check the Caddyfile and ports 80/443" >&2
        docker compose logs --tail=40 caddy >&2 || true
        exit 1
        ;;
    esac
  fi
  if [ "$CADDY_WAITED" -ge 60 ]; then
    echo "error: caddy did not start within 60s" >&2
    docker compose logs --tail=40 caddy >&2 || true
    exit 1
  fi
  sleep 2
  CADDY_WAITED=$((CADDY_WAITED + 2))
done

docker compose ps

cat <<EOF

SoundLink is up.

  Public URL:  https://$DOMAIN
  API info:    curl -fsS https://$DOMAIN/api/v1/info
  Logs:        docker compose logs -f
  Restart:     docker compose restart server
  Stop:        docker compose down

TLS terminates at Caddy; the Go server speaks plain HTTP on :8090 inside the
compose network. Only Caddy is trusted to set X-Forwarded-* headers
(SL_TRUSTED_PROXIES=172.16.0.0/12 in docker-compose.yml). If you put another
load balancer or CDN in front of Caddy, add its CIDRs to SL_TRUSTED_PROXIES,
otherwise client IPs and public links will be built from the wrong headers.

Enter https://$DOMAIN in the 'Сервер' field of the macOS client.
EOF
