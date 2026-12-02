#!/usr/bin/env bash
# Copyright (c) Pi Dash contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
#
# Move the compose bundle from plain HTTP to HTTPS on a public domain.
#
#   ./https-cutover.sh <domain> [--email <address>]
#
# 1. Writes DOMAIN_NAME (and CERT_EMAIL) to .env next to this script.
# 2. Recreates the stack with docker-compose.https.yml: the canonical origin
#    becomes https://<domain> and the proxy obtains a certificate for it.
# 3. Runs `manage.py https_cutover --yes` in the AIO container: every browser
#    session, pending approval, machine credential and runner connection
#    issued over HTTP ends. Users sign in again; each computer runs
#    `pidash auth login --url https://<domain> --force`.
#
# DNS for <domain> must point at this host and ports 80 and 443 must be
# reachable, or no certificate can be issued. Safe to re-run.
set -euo pipefail

usage() {
    echo "usage: $0 <domain> [--email <address>]" >&2
    exit 2
}

domain=""
email=""
while [ $# -gt 0 ]; do
    case "$1" in
        --email)
            [ $# -ge 2 ] || usage
            email="$2"
            shift 2
            ;;
        -h | --help) usage ;;
        -*) usage ;;
        *)
            [ -z "$domain" ] || usage
            domain="$1"
            shift
            ;;
    esac
done

# A certificate needs a public DNS name: not localhost, not an IP address.
fqdn='^([A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?\.)+[A-Za-z]{2,63}$'
if [ -z "$domain" ] || ! [[ "$domain" =~ $fqdn ]] || [[ "$domain" == *localhost ]]; then
    echo "error: '$domain' is not a public domain name (example: pidash.example.com)" >&2
    exit 2
fi
if [ -n "$email" ] && ! [[ "$email" =~ ^[^[:space:]@]+@[^[:space:]@]+$ ]]; then
    echo "error: '$email' is not an email address" >&2
    exit 2
fi

cd "${PI_DASH_BUNDLE_DIR:-$(dirname "$0")}"
if [ ! -f .env ]; then
    echo "error: no .env here; set up the bundle first (README.md)" >&2
    exit 1
fi

set_env() {
    local key="$1" value="$2" tmp
    tmp="$(mktemp .env.XXXXXX)"
    grep -v "^${key}=" .env > "$tmp" || true
    echo "${key}=${value}" >> "$tmp"
    chmod 600 "$tmp"
    mv "$tmp" .env
}

set_env DOMAIN_NAME "$domain"
if [ -n "$email" ]; then
    set_env CERT_EMAIL "email $email"
fi

compose=(docker compose -f docker-compose.yml -f docker-compose.https.yml)
"${compose[@]}" up -d

# The API restarts with the new origin and may still be migrating.
for attempt in $(seq 1 60); do
    if "${compose[@]}" exec -T aio sh -c 'cd /app/backend && python manage.py https_cutover --yes'; then
        echo ""
        echo "Pi Dash now answers on https://$domain. Every user signs in again there."
        echo "On each computer running the Pi Dash daemon, run:"
        echo "  pidash auth login --url https://$domain --force"
        exit 0
    fi
    [ "$attempt" -lt 60 ] && sleep 5
done
echo "error: https_cutover did not complete; see: ${compose[*]} logs aio" >&2
exit 1
