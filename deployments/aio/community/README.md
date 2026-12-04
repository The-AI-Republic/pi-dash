# Pi Dash Community All-In-One (AIO) Docker Image

The Pi Dash Community All-In-One Docker image packages all Pi Dash services into a single container for easy deployment and testing. This image includes web interface, API server, background workers, live server, and more.

## What's Included

The AIO image contains the following services:

- **Web App** (Port 3001): Main Pi Dash web interface
- **Space** (Port 3002): Public project spaces
- **Admin** (Port 3003): Administrative interface
- **API Server** (Port 3004): Backend API
- **Live Server** (Port 3005): Real-time collaboration
- **Proxy** (Port 80, 443): Caddy reverse proxy
- **Worker & Beat**: Background task processing

## Prerequisites

### Required External Services

The AIO image requires these external services to be running:

- **PostgreSQL Database**: For data storage
- **Redis**: For caching and session management
- **RabbitMQ**: For message queuing
- **S3-Compatible Storage**: For file uploads (AWS S3 or MinIO)

### Required Environment Variables

You must provide these environment variables:

#### Core Configuration

- `DOMAIN_NAME`: Your domain name or IP address
- `DATABASE_URL`: PostgreSQL connection string
- `REDIS_URL`: Redis connection string
- `AMQP_URL`: RabbitMQ connection string

#### Storage Configuration

- `AWS_REGION`: AWS region (e.g., us-east-1)
- `AWS_ACCESS_KEY_ID`: S3 access key
- `AWS_SECRET_ACCESS_KEY`: S3 secret key
- `AWS_S3_BUCKET_NAME`: S3 bucket name
- `AWS_S3_ENDPOINT_URL`: S3 endpoint (optional, defaults to AWS)

#### Security & Secrets

Generate each with `openssl rand -hex 32`:

- `SECRET_KEY`: Django signing key
- `LIVE_SERVER_SECRET_KEY`: Live server signing key

## Quick Start

### Basic Usage

```bash
docker run --name pi-dash-aio --rm -it \
    -p 80:80 \
    -p 127.0.0.1:8090:8090 \
    -e DOMAIN_NAME=your-domain.com \
    -e DATABASE_URL=postgresql://user:pass@host:port/database \
    -e REDIS_URL=redis://host:port \
    -e AMQP_URL=amqp://user:pass@host:port/vhost \
    -e AWS_REGION=us-east-1 \
    -e AWS_ACCESS_KEY_ID=your-access-key \
    -e AWS_SECRET_ACCESS_KEY=your-secret-key \
    -e AWS_S3_BUCKET_NAME=your-bucket \
    -e SECRET_KEY=$(openssl rand -hex 32) \
    -e LIVE_SERVER_SECRET_KEY=$(openssl rand -hex 32) \
    airepublic/pi-dash-aio-community:latest
```

### Example with IP Address

```bash
MYIP=192.168.68.169
docker run --name myaio --rm -it \
    -p 80:80 \
    -p 127.0.0.1:8090:8090 \
    -e DOMAIN_NAME=${MYIP} \
    -e DATABASE_URL=postgresql://pi-dash:pi-dash@${MYIP}:15432/pi-dash \
    -e REDIS_URL=redis://${MYIP}:16379 \
    -e AMQP_URL=amqp://pi-dash:pi-dash@${MYIP}:15673/pi-dash \
    -e AWS_REGION=us-east-1 \
    -e AWS_ACCESS_KEY_ID=YOUR_ACCESS_KEY \
    -e AWS_SECRET_ACCESS_KEY=YOUR_SECRET_KEY \
    -e AWS_S3_BUCKET_NAME=pi-dash-app \
    -e AWS_S3_ENDPOINT_URL=http://${MYIP}:19000 \
    -e FILE_SIZE_LIMIT=10485760 \
    -e SECRET_KEY=$(openssl rand -hex 32) \
    -e LIVE_SERVER_SECRET_KEY=$(openssl rand -hex 32) \
    airepublic/pi-dash-aio-community:latest
```

### First Admin Setup

The first instance admin is claimed on the setup listener (container port `8090`), never on the public one: the public listener answers `403` to `/api/instances/admins/sign-up`. Publish the setup port on the host's loopback address only (`-p 127.0.0.1:8090:8090`); from another machine, forward it with `ssh -L 8090:127.0.0.1:8090 <host>`.

Publishing on `127.0.0.1` is the control that keeps the claim off the network. The `SETUP_ALLOWED_PEERS` filter is only a second line: its default, `private_ranges`, admits any host on a private network, and with a non-loopback publish (`-p 8090:8090`) Docker may present a LAN client to the container as a private address. If the port is published beyond loopback, the one-time setup proof is all that stands between a network peer and the admin account.

1. Issue a one-time setup proof. It is printed once, to an interactive terminal only, and replaces any earlier proof:

   ```bash
   docker exec -it -w /app/backend pi-dash-aio python manage.py rotate_setup_proof
   ```

2. Open `http://localhost:8090/god-mode/` on the host (or through the SSH forward) and enter the proof together with the admin's details. The proof is used up by a successful claim.

   The claim redirects to `SETUP_BASE_URL` (default `http://localhost:8090`), so a rejected claim returns to the setup form and a successful one signs you in on the setup listener. If you forward a different local port, set `-e SETUP_BASE_URL=http://localhost:<port>`.

## Configuration Options

### Optional Environment Variables

#### Network & Protocol

- `SITE_ADDRESS`: Server bind address (default: `:80`)
- `SETUP_SITE_ADDRESS`: Setup listener bind address, the only listener that serves the first-admin claim (default: `:8090`)
- `SETUP_ALLOWED_PEERS`: Space-separated CIDR ranges (or `private_ranges`) a connection to the setup listener may come from; checked against the socket address, not forwarded headers (default: `private_ranges`). A second line of defence only: it does not replace the loopback publish
- `SETUP_BASE_URL`: Where the first-admin claim redirects: the setup listener's address as your browser reaches it (default: `http://localhost:8090`)

#### File Handling

- `FILE_SIZE_LIMIT`: Maximum file upload size in bytes (default: `5242880` = 5MB)

#### API Configuration

- `API_KEY_RATE_LIMIT`: API key rate limit (default: `120/minute`)

## Port Mapping

The following ports are exposed:

- `80`: Main web interface (HTTP)
- `443`: HTTPS (if SSL configured)
- `8090`: Setup listener for the first-admin claim (publish on `127.0.0.1` only)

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

- `--release`: Pi Dash version to build (required)
- `--image-name`: Custom image name (default: `pi-dash-aio-community`)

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

For issues and support, please refer to the official Pi Dash documentation.
