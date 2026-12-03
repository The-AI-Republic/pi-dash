ARG PI_DASH_VERSION=v0.27.1
FROM --platform=$BUILDPLATFORM tonistiigi/binfmt AS binfmt

# **************************************************
#  STAGE 0: Image Loading
# **************************************************
FROM node:22-alpine AS node

FROM airepublic/pi-dash-frontend:${PI_DASH_VERSION} AS web-img
FROM airepublic/pi-dash-web-new:${PI_DASH_VERSION} AS web-new-img
FROM airepublic/pi-dash-backend:${PI_DASH_VERSION} AS backend-img
FROM airepublic/pi-dash-space:${PI_DASH_VERSION} AS space-img
FROM airepublic/pi-dash-admin:${PI_DASH_VERSION} AS admin-img
FROM airepublic/pi-dash-live:${PI_DASH_VERSION} AS live-img
FROM airepublic/pi-dash-proxy:${PI_DASH_VERSION} AS proxy-img

# **************************************************
#  STAGE 1: Runner
# **************************************************
FROM python:3.12.10-alpine AS runner

WORKDIR /app

RUN apk add --no-cache \
    "libpq" \
    "libxslt" \
    "xmlsec"


COPY --from=node /usr/lib /usr/lib
COPY --from=node /usr/local/lib /usr/local/lib
COPY --from=node /usr/local/include /usr/local/include
COPY --from=node /usr/local/bin /usr/local/bin

COPY --from=web-img /usr/share/nginx/html /app/web
COPY --from=web-new-img /usr/share/nginx/html /app/web_new
COPY --from=space-img /app /app/space
COPY --from=admin-img /usr/share/nginx/html/god-mode /app/admin
COPY --from=live-img /app /app/live

RUN rm -rf /app/space/apps/space/.next/cache

COPY --from=proxy-img /usr/bin/caddy /usr/bin/caddy
COPY dist/Caddyfile /app/proxy/Caddyfile

COPY --from=backend-img /code /app/backend
COPY --from=backend-img /usr/local/lib/python3.12/site-packages/ /usr/local/lib/python3.12/site-packages/
COPY --from=backend-img /usr/local/bin/ /usr/local/bin/

RUN apk add --no-cache nss-tools bash curl uuidgen ncdu vim

RUN pip install supervisor
RUN mkdir -p /etc/supervisor/conf.d

COPY start.sh /app/start.sh
COPY healthcheck.sh /app/healthcheck.sh
COPY dist/pi_dash.env /app/pi_dash.env
COPY supervisor.conf /etc/supervisor/conf.d/supervisor.conf

# Contract with docker-compose.yml in this directory (its pi-dash-aio-check
# service): this image serves the bundle's MinIO routes and canonical origin.
# Images without the file predate the bundle and are refused there. The
# contract is taken from the copied backend's capability file (it sends
# server-side storage calls to the internal endpoint), so a wrapper rebuilt on
# an older PI_DASH_VERSION is refused too.
RUN if [ "$(cat /app/backend/pi_dash/aio_compose_bundle 2>/dev/null)" = "1" ]; then echo 1 > /app/compose-bundle; else echo "backend predates the AIO compose bundle: /app/compose-bundle not written" >&2; fi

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
