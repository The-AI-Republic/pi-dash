ARG PI_DASH_VERSION=v0.27.1
FROM --platform=$BUILDPLATFORM tonistiigi/binfmt AS binfmt

# Caddy must run on this image's glibc runner, but the published proxy image
# is alpine/musl, so rebuild the same binary here on the glibc builder with
# the same plugins as apps/proxy/Dockerfile.ce (keep the two in step).
FROM caddy:2.10.0-builder AS caddy-builder

RUN xcaddy build \
        --with github.com/caddy-dns/cloudflare@v0.2.1 \
        --with github.com/caddy-dns/digitalocean@04bde2867106aa1b44c2f9da41a285fa02e629c5 \
        --with github.com/mholt/caddy-l4@4d3c80e89c5f80438a3e048a410d5543ff5fb9f4

FROM airepublic/open-dash-api:${PI_DASH_VERSION} AS api-img
FROM airepublic/open-dash-web-new:${PI_DASH_VERSION} AS web-new-img
FROM airepublic/open-dash-live:${PI_DASH_VERSION} AS live-img

# **************************************************
#  STAGE 1: Runner (active system only: no web, space,
#  admin, beat-worker, RabbitMQ or Python)
# **************************************************
FROM node:22-bookworm-slim AS runner

WORKDIR /app

RUN apt-get update && apt-get install -y --no-install-recommends \
    "bash" \
    "ca-certificates" \
    "curl" \
    "hostname" \
    "iproute2" \
    "libssl3" \
    "procps" \
    "supervisor" \
    && rm -rf /var/lib/apt/lists/*

# pidash-api binary and entrypoints: serve, worker, and the native
# migrator (`pidash-api migrate up`, NEWPIDASH-380) start.sh runs first.
COPY --from=api-img /usr/local/bin/pidash-api /usr/local/bin/pidash-api
COPY --from=api-img /code ./api
RUN test -x /usr/local/bin/pidash-api

# web_new static files and the live app (node runs on this glibc base).
COPY --from=web-new-img /usr/share/nginx/html /app/web_new
COPY --from=live-img /app /app/live

# Glibc caddy rebuilt above (plugins match apps/proxy/Dockerfile.ce).
COPY --from=caddy-builder /usr/bin/caddy /usr/bin/caddy
RUN caddy version

COPY dist/Caddyfile /app/proxy/Caddyfile

COPY start.sh /app/start.sh
COPY healthcheck.sh /app/healthcheck.sh
COPY dist/open_dash.env /app/open_dash.env
COPY supervisor.conf /etc/supervisor/conf.d/supervisor.conf

# Contract with docker-compose.yml in this directory (its open-dash-aio-check
# service): this image serves the bundle's MinIO routes and canonical origin.
# Images without the file predate the bundle and are refused there. This
# image carries the bundle's routes (dist/Caddyfile) and the Rust API, which
# signs MinIO URLs path-style for the canonical origin and sends server-side
# storage calls to the internal endpoint (rust-api/crates/storage).
RUN echo 1 > /app/compose-bundle

RUN mkdir -p /app/logs/access && \
    mkdir -p /app/logs/error && \
    mkdir -p /app/data && \
    chmod +x /app/start.sh /app/healthcheck.sh

VOLUME ['/app/data', '/app/logs']

EXPOSE 80 443

# Healthy only once migrations are applied and the services answer; a failed
# migration keeps the container unhealthy until it is fixed.
HEALTHCHECK --interval=30s --timeout=30s --start-period=5m --retries=3 \
    CMD ["/app/healthcheck.sh"]

CMD ["/app/start.sh"] 
