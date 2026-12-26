#!/usr/bin/env bash
# Container probe without curl/wget: /healthz must answer 200 and /readyz must
# answer at all (200 ready, 503 not ready). Uses bash's /dev/tcp, present in
# the debian-slim runtime image.
set -euo pipefail

host="${HEALTHCHECK_HOST:-127.0.0.1}"
port="${SEARXNG_PORT:-29483}"

request() {
  timeout 4 bash -c '
    exec 3<>"/dev/tcp/$1/$2"
    printf "GET /%s HTTP/1.0\r\nHost: %s\r\n\r\n" "$3" "$1" >&3
    head -n 1 <&3
    exec 3<&- 3>&-
  ' _ "$host" "$port" "$1"
}

status=$(request healthz)
if [[ "$status" != *" 200 "* ]]; then
  echo "healthz answered: $status" >&2
  exit 1
fi

status=$(request readyz)
case "$status" in
  *" 200 "* | *" 503 "*) ;;
  *)
    echo "readyz answered: $status" >&2
    exit 1
    ;;
esac
