# One-command deployment: SoundLink server behind Caddy (automatic HTTPS).
#
#   ./deploy.sh soundlink.example.com [admin@example.com]
#
# Requirements on the host: docker + docker compose, DNS A/AAAA record of the
# domain pointing at this machine, ports 80/443 free.
set -euo pipefail
cd "$(dirname "$0")"

DOMAIN="${1:?usage: ./deploy.sh <domain> [email]}"
EMAIL="${2:-admin@${DOMAIN}}"
PORT="${SL_PORT:-8090}"

if [ ! -f .env ]; then
  cat > .env <<EOF
SL_DOMAIN=$DOMAIN
SL_ACME_EMAIL=$EMAIL
SL_PORT=$PORT
EOF
  echo "created .env (SL_DOMAIN=$DOMAIN)"
fi

docker compose up -d --build server
echo
echo "SoundLink server is deploying behind Caddy."
echo "Public URL:  https://$DOMAIN"
echo "Logs:        docker compose logs -f"
echo "API info:    curl https://$DOMAIN/api/v1/info"
echo
echo "Enter https://$DOMAIN in the 'Сервер' field of the macOS client."
