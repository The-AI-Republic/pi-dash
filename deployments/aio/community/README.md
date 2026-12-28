# Open Dash Community All-In-One (AIO) Docker Image

The Open Dash Community All-In-One Docker image packages all Open Dash services into a single container for easy deployment and testing. This image includes web interface, API server, background workers, live server, and more.

## What's Included

The AIO image contains the following services (the active system only —
no old web/space/admin frontends, no beat worker, no RabbitMQ):

- **Web-New**: Main Open Dash web interface (files at `/app/web_new`, served by the proxy)
- **API Server** (Port 3004): Rust backend API (`pidash-api serve`)
- **Worker**: Background task processing (the scheduler runs inside the worker)
- **Migrator**: One-shot database migration at container start (exits afterwards)
- **Live Server** (Port 3005): Real-time collaboration
- **Proxy** (Port 80, 443): Caddy reverse proxy

## Compose Bundle (no external services)

`docker-compose.yml` in this directory runs the AIO image together with its own PostgreSQL, Valkey and MinIO on a private network, with data in named volumes. Only the proxy is published, on `127.0.0.1:${PI_DASH_HTTP_PORT:-8080}`, which is also the canonical origin (`http://localhost:8080` by default).

```bash
cd deployments/aio/community
# .env (keep it private, e.g. chmod 600): APP_RELEASE plus five secrets
umask 077
{
  echo "APP_RELEASE=<release tag>"
  for key in SECRET_KEY LIVE_SERVER_SECRET_KEY POSTGRES_PASSWORD AWS_SECRET_ACCESS_KEY; do
    echo "$key=$(openssl rand -hex 32)"
  done
  # A Fernet key (urlsafe base64 of 32 random bytes), not hex.
  echo "ASSISTANT_ENCRYPTION_KEY=$(head -c 32 /dev/urandom | base64 | tr '+/' '-_')"
} > .env
docker compose up -d
```

`APP_RELEASE` must name an AIO image built with this bundle. The first supported release is the first one cut after the bundle landed; no published release has it yet. Older images force `USE_MINIO=0` and lack the bucket routes, so uploads would fail: the one-shot `open-dash-aio-check` service refuses any image without `/app/compose-bundle` (written by images built with this bundle) and `aio` does not start (`docker compose logs open-dash-aio-check` says why).

`POSTGRES_PASSWORD`, `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` must be URL-safe (letters, digits, `-`, `_`; hex is): they go unencoded into `DATABASE_URL` and the bucket bootstrap's `mc` URL. There is no message broker: the active system's worker queues in PostgreSQL.

Moving from the all-in-one image on its own (external PostgreSQL, Valkey or Redis, and S3) to this bundle? [MIGRATING.md](./MIGRATING.md) copies the database, the uploaded files, the `SECRET_KEY` and the `ASSISTANT_ENCRYPTION_KEY` across.

On a remote VM, keep the proxy on loopback and forward the same port: `ssh -L 8080:127.0.0.1:8080 <vm>`, then open `http://localhost:8080`.

Uploads go to the bundled MinIO (`USE_MINIO=1`). A one-shot `open-dash-bucket` service creates the private bucket and is safe to re-run. The API signs browser upload and download URLs path-style for the canonical origin, the proxy forwards upload POSTs to `/<bucket>` and signed GETs under `/<bucket>/` there to MinIO unchanged (every other path, a workspace named like the bucket included, stays the web app's), and serves objects with a sandboxing `Content-Security-Policy`; server-side calls use MinIO's internal address (`http://open-dash-minio:9000`). The proxy redirects GET and HEAD on `http://127.0.0.1:<port>` to the canonical origin (`REDIRECT_LOOPBACK_IP=1`), so browsers use that origin and the API signs URLs for it. Checks: `tests/` (`test_bundle.py`, and `e2e.sh` with Docker).

### Moving to HTTPS

Once the bundle should be reached on a public domain, switch it with one command. DNS for the domain must point at this host, and ports 80 and 443 must be reachable from the internet so the proxy can obtain a certificate.

```bash
cd deployments/aio/community
./https-cutover.sh pidash.example.com --email ops@example.com
```

The script writes `DOMAIN_NAME` (and `CERT_EMAIL`) to `.env` and recreates the stack with `docker-compose.https.yml`, so `https://<domain>` becomes the canonical origin. Session cookies become `Secure` and upload URLs are signed for `https://`. It then runs `pidash-api ops https_cutover --yes` in the AIO container (the image has no Python). Anything issued over plain HTTP may have been read on the network, so that command ends all of it:

- every browser session (everyone signs in again);
- pending approvals (runs waiting on one are cancelled);
- machine tokens, engine credentials, unredeemed desktop hand-off codes and legacy runner tokens;
- open runner and machine connections. Runners go offline and get no work until their computer signs in again.

On each computer running the Open Dash daemon, sign in to the new origin and answer yes when asked to replace the computer's previous entry, so its runners carry over:

```bash
pidash auth login --url https://pidash.example.com --force
```

The command refuses to run while `WEB_URL` is still `http://`, and running it again is harmless.

## Prerequisites

The rest of this page covers running the AIO image on its own, against external services.

### Required External Services

The AIO image requires these external services to be running:

- **PostgreSQL Database**: For data storage
- **Redis**: For caching and session management
- **S3-Compatible Storage**: For file uploads (AWS S3 or MinIO)

### Required Environment Variables

You must provide these environment variables:

#### Core Configuration

- `DOMAIN_NAME`: Your domain name or IP address
- `DATABASE_URL`: PostgreSQL connection string
- `REDIS_URL`: Redis connection string

#### Storage Configuration

- `AWS_REGION`: AWS region (e.g., us-east-1)
- `AWS_ACCESS_KEY_ID`: S3 access key
- `AWS_SECRET_ACCESS_KEY`: S3 secret key
- `AWS_S3_BUCKET_NAME`: S3 bucket name
- `AWS_S3_ENDPOINT_URL`: S3 endpoint (optional, defaults to AWS)

#### Security & Secrets

Generate the hex secrets with `openssl rand -hex 32`:

- `SECRET_KEY`: API session signing key
- `LIVE_SERVER_SECRET_KEY`: Live server signing key

Generate the Fernet key with python3 (the `cryptography` format the API reads):

- `ASSISTANT_ENCRYPTION_KEY`: AI Assistant BYOK encryption key (`python3 -c "from cryptography.fernet import Fernet; print(Fernet.generate_key().decode())"`)

## Quick Start

### Basic Usage

```bash
docker run --name open-dash-aio --rm -it \
    -p 80:80 \
    -e DOMAIN_NAME=your-domain.com \
    -e DATABASE_URL=postgresql://user:pass@host:port/database \
    -e REDIS_URL=redis://host:port \
    -e AWS_REGION=us-east-1 \
    -e AWS_ACCESS_KEY_ID=your-access-key \
    -e AWS_SECRET_ACCESS_KEY=your-secret-key \
    -e AWS_S3_BUCKET_NAME=your-bucket \
    -e SECRET_KEY=$(openssl rand -hex 32) \
    -e LIVE_SERVER_SECRET_KEY=$(openssl rand -hex 32) \
    -e ASSISTANT_ENCRYPTION_KEY=$(python3 -c "from cryptography.fernet import Fernet; print(Fernet.generate_key().decode())") \
    airepublic/open-dash-aio-community:latest
```

### Example with IP Address

```bash
MYIP=192.168.68.169
docker run --name myaio --rm -it \
    -p 80:80 \
    -e DOMAIN_NAME=${MYIP} \
    -e DATABASE_URL=postgresql://open-dash:open-dash@${MYIP}:15432/open-dash \
    -e REDIS_URL=redis://${MYIP}:16379 \
    -e AWS_REGION=us-east-1 \
    -e AWS_ACCESS_KEY_ID=YOUR_ACCESS_KEY \
    -e AWS_SECRET_ACCESS_KEY=YOUR_SECRET_KEY \
    -e AWS_S3_BUCKET_NAME=open-dash-app \
    -e AWS_S3_ENDPOINT_URL=http://${MYIP}:19000 \
    -e FILE_SIZE_LIMIT=10485760 \
    -e SECRET_KEY=$(openssl rand -hex 32) \
    -e LIVE_SERVER_SECRET_KEY=$(openssl rand -hex 32) \
    -e ASSISTANT_ENCRYPTION_KEY=$(python3 -c "from cryptography.fernet import Fernet; print(Fernet.generate_key().decode())") \
    airepublic/open-dash-aio-community:latest
```

### First Admin Setup

The first person to submit the admin sign-up form becomes the instance admin, so the form also asks for a one-time setup proof that only someone with access to the server can read. Without it, anyone who reached a fresh instance first could take it over.

1. Issue a setup proof. It is printed once, to an interactive terminal only, and replaces any earlier proof:

   ```bash
   docker exec -it open-dash-aio pidash-api ops instance rotate-setup-proof
   ```

2. Open `http://<your-domain>/god-mode/` and enter the proof together with the admin's details. A successful claim uses the proof up, and once an admin exists the form accepts no further claims. If the proof may have been seen by someone else, run the command again: the old proof stops working.

## Configuration Options

### Optional Environment Variables

#### Network & Protocol

- `SITE_ADDRESS`: Server bind address (default: `:80`)

#### File Handling

- `FILE_SIZE_LIMIT`: Maximum file upload size in bytes (default: `5242880` = 5MB)

#### API Configuration

- `API_KEY_RATE_LIMIT`: API key rate limit (default: `120/minute`)

## Port Mapping

The following ports are exposed:

- `80`: Main web interface (HTTP)
- `443`: HTTPS (if SSL configured)

## Volume Mounts

### Recommended Persistent Volumes

```bash
-v /path/to/logs:/app/logs \
-v /path/to/data:/app/data
```

## Building the Image

To build the AIO image yourself:

```bash
cd deployments/aio/community
IMAGE_NAME=mypidash-aio ./build.sh --release=v0.27.1 [--platform=linux/amd64]
```

Available build options:

- `--release`: Open Dash version to build (required)
- `--image-name`: Custom image name (default: `open-dash-aio-community`)

## Troubleshooting

### Logs

All service logs are available in `/app/logs/`:

- Access logs: `/app/logs/access/`
- Error logs: `/app/logs/error/`

### Health Checks

The container runs multiple services managed by Supervisor. Check service status:

```bash
docker exec -it <container-name> supervisorctl status
```

The image's Docker health check reports `healthy` only when the database
answers, every migration is applied, the cache answers and the API serves
requests. A failed migration keeps the container `unhealthy`; it turns
`healthy` on the next check after the cause is fixed. To see why it is not
ready:

```bash
docker exec <container-name> /app/healthcheck.sh
```

### Common Issues

1. **Database Connection Failed**: Ensure PostgreSQL is accessible and credentials are correct
2. **Redis Connection Failed**: Verify Redis server is running and URL is correct
3. **File Upload Issues**: Check S3 credentials and bucket permissions

### Environment Validation

The container will validate required environment variables on startup and display helpful error messages if any are missing.

## Production Considerations

- Use proper SSL certificates for HTTPS
- Configure proper backup strategies for data
- Monitor resource usage and scale accordingly
- Use external load balancer for high availability
- Regularly update to latest versions
- Secure your environment variables and secrets

## Support

For issues and support, please refer to the official Open Dash documentation.
