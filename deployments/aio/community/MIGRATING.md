# Moving an AIO install onto the compose bundle

This guide moves the data of an all-in-one container that runs against your own PostgreSQL, Valkey (or Redis) and S3 storage (the `docker run` setup in [README.md](./README.md#quick-start)) into the [compose bundle](./README.md#compose-bundle-no-external-services), which runs those services itself, with their data in Docker volumes.

What moves:

| Data                       | How                                                                        |
| -------------------------- | -------------------------------------------------------------------------- |
| PostgreSQL database        | `pg_dump` from the old server, `pg_restore` into the bundle's `open-dash-db` |
| Uploaded files             | `mc mirror` from the old bucket into the bundle's MinIO                    |
| `SECRET_KEY`               | copied into the bundle's `.env`, then checked inside the container         |
| `ASSISTANT_ENCRYPTION_KEY` | copied into the bundle's `.env`, then checked inside the container         |

Valkey (or Redis) holds only caches, not records, so nothing is copied from it. Background jobs queue in PostgreSQL, so jobs still queued when you stop the old container move with the database.

**Keep the old `SECRET_KEY` and `ASSISTANT_ENCRYPTION_KEY`.** Open Dash encrypts some stored secrets with `SECRET_KEY` and derives runner tokens from it, and it encrypts the AI assistant's stored model API keys with `ASSISTANT_ENCRYPTION_KEY`. With new keys the database restores without error, but those secrets can no longer be read: every runner has to be added again and every assistant API key entered again.

The old services are only read, never changed. Until you remove them, you can go back by starting the old container again.

## Before you start

- **Release.** Pick the bundle's `APP_RELEASE` at the same release as the old container, or newer (see the [bundle notes](./README.md#compose-bundle-no-external-services) for the first release that supports it). The bundle applies any newer database migrations when it starts. Never move to an older release.
- **PostgreSQL version.** The bundle runs PostgreSQL 15. The old server must be version 15 or older: a dump made from a newer server does not restore into 15.
- **Space.** You need disk space for the database dump and for a second copy of every uploaded file.
- **Old settings.** Write down the old container's `DATABASE_URL`, `SECRET_KEY`, `ASSISTANT_ENCRYPTION_KEY`, storage settings (`AWS_S3_ENDPOINT_URL`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_S3_BUCKET_NAME`), `DOMAIN_NAME` and `FILE_SIZE_LIMIT` **before step 1**, with `docker inspect <old-container>` while it runs. The quick-start `docker run` uses `--rm`, so stopping the container deletes it and its settings with it. Keep the full `docker run` command too: you need it to go back.
- **Address.** The bundle publishes Open Dash on `127.0.0.1` only (port 8080 by default). If people reached the old container from other machines, they need an SSH forward or a reverse proxy of your own in front of the bundle (see the [bundle notes](./README.md#compose-bundle-no-external-services)).

From step 3 on, each command block starts from the repository root, with its own `cd`. The commands below put secrets in environment variables, not on command lines, so they don't appear in `ps` or your shell history. Start a shell whose history you don't keep, or clear it afterwards.

## 1. Stop the old container

Stop it so nothing writes while you copy:

```bash
docker stop open-dash-aio
```

Use your container's name if you didn't call it `open-dash-aio`. Leave the old database and storage running. A container started with `--rm` is deleted here; that is expected, its data is in the old database and storage.

## 2. Dump the database

From any directory with enough space:

```bash
umask 077
export OLD_DATABASE_URL='postgresql://user:password@db-host:5432/database'
docker run --rm --network host --user "$(id -u):$(id -g)" -e OLD_DATABASE_URL -v "$PWD:/backup" postgres:15.7-alpine \
  sh -c 'umask 077 && pg_dump --format=custom --no-owner --no-acl --file /backup/pidash.dump "$OLD_DATABASE_URL"'
```

`--user` and the `umask` inside the container make `pidash.dump` yours and readable only by you (the host's `umask` does not reach the container). `--network host` lets the dump reach a database on this machine's `localhost`. On Docker Desktop, use `host.docker.internal` as the host in `OLD_DATABASE_URL` instead.

## 3. Write the bundle's `.env`

From the repository root, change into `deployments/aio/community/` and write the `.env` the same way the [bundle notes](./README.md#compose-bundle-no-external-services) do, with three changes: `SECRET_KEY` and `ASSISTANT_ENCRYPTION_KEY` are the old ones, and `AWS_S3_BUCKET_NAME` is the old bucket's name, so object keys stay the same.

```bash
cd deployments/aio/community
umask 077
export APP_RELEASE='<release tag>'
export OLD_BUCKET='<the old bucket name>'
export OLD_SECRET_KEY='<the old SECRET_KEY>'
export OLD_ASSISTANT_KEY='<the old ASSISTANT_ENCRYPTION_KEY>'
if [ -e .env ]; then
  echo "A .env already exists here; it was not changed (see below)." >&2; false
elif case "$APP_RELEASE$OLD_BUCKET" in *"<"*|*">"*) true ;; *) false ;; esac \
  || [ "$OLD_SECRET_KEY" = '<the old SECRET_KEY>' ] \
  || [ "$OLD_ASSISTANT_KEY" = '<the old ASSISTANT_ENCRYPTION_KEY>' ]; then
  echo "Set APP_RELEASE, OLD_BUCKET, OLD_SECRET_KEY and OLD_ASSISTANT_KEY to real values first; .env was not written." >&2; false
else case "$OLD_SECRET_KEY" in
  *"'"*) echo "The old SECRET_KEY contains a single quote; .env was not written (see below)." >&2; false ;;
  *) {
    echo "APP_RELEASE=$APP_RELEASE"
    printf "SECRET_KEY='%s'\n" "$OLD_SECRET_KEY"
    echo "ASSISTANT_ENCRYPTION_KEY=$OLD_ASSISTANT_KEY"
    echo "AWS_S3_BUCKET_NAME=$OLD_BUCKET"
    for key in LIVE_SERVER_SECRET_KEY POSTGRES_PASSWORD AWS_SECRET_ACCESS_KEY; do
      echo "$key=$(openssl rand -hex 32)"
    done
  } > .env ;;
esac; fi
```

Replace the four placeholders in the `export` lines first. `APP_RELEASE` is the bundle's release tag (see the [bundle notes](./README.md#compose-bundle-no-external-services)); the block stops without writing anything while it or the bucket name still reads `<...>`, or either key is still its placeholder.

The block never overwrites an existing `.env`. If you already started the bundle on this machine, its database and storage volumes were created with the passwords in that `.env`, and new random ones would no longer match them. Either keep that `.env` and change only its `SECRET_KEY`, `ASSISTANT_ENCRYPTION_KEY` and `AWS_S3_BUCKET_NAME` lines by hand, or remove the bundle and its volumes (`docker compose down -v`, which deletes the bundle's data) and the `.env` before you run the block.

The key is written in single quotes because Docker Compose reads anything else in `.env` differently: it expands `$name` and drops everything after ` #`, and keys generated by older releases often contain `$` and `#`. Inside single quotes Compose takes the value as written. A key that itself contains a single quote can't be written this way: the block writes no `.env` then, and you need to write that line by hand with Compose's escaping rules.

`AWS_SECRET_ACCESS_KEY` here is the password of the bundle's own MinIO, not the old storage's. The bucket name must be URL-safe, like the passwords. If the old install served a domain other than `localhost`, also add `DOMAIN_NAME=<domain>` (see `docker-compose.yml`). If the old container set `FILE_SIZE_LIMIT`, add the same `FILE_SIZE_LIMIT=<bytes>`: the bundle's default is 5242880 bytes (5 MiB), and larger uploads that worked before would be refused.

When `.env` is complete, check that the bundle sees exactly the old keys. This runs the `aio` image without starting Open Dash, and prints only whether the keys match:

```bash
cd deployments/aio/community
docker compose run --rm --no-deps -e OLD_SECRET_KEY -e OLD_ASSISTANT_KEY --entrypoint sh aio \
  -c '[ "$SECRET_KEY" = "$OLD_SECRET_KEY" ] && echo "SECRET_KEY matches" || { echo "SECRET_KEY differs" >&2; exit 1; }
      [ "$ASSISTANT_ENCRYPTION_KEY" = "$OLD_ASSISTANT_KEY" ] && echo "ASSISTANT_ENCRYPTION_KEY matches" || { echo "ASSISTANT_ENCRYPTION_KEY differs" >&2; exit 1; }'
```

If either key differs, fix its line in `.env` before you go on. Starting with a different key leaves the stored secrets unreadable, every runner signed out and every assistant API key lost.

## 4. Start the data services only

```bash
cd deployments/aio/community
docker compose up -d --wait open-dash-db open-dash-minio
docker compose up open-dash-bucket
```

Open Dash itself (`aio`) is not started yet, so the database is still empty, and the bucket exists but has no files.

## 5. Restore the database

```bash
cd deployments/aio/community
docker compose exec -T open-dash-db pg_restore --no-owner --no-acl --exit-on-error --single-transaction \
  -U open_dash -d open_dash < /path/to/pidash.dump
```

With `--single-transaction`, a failed restore leaves the database empty. To try again from scratch, run `docker compose down` and then `docker volume rm open-dash-aio_pgdata`. Only do this before step 7: that volume is the bundle's database.

## 6. Copy the uploaded files

Pass the old storage's address and keys through the environment. Use the old `AWS_S3_ENDPOINT_URL`, or `https://s3.amazonaws.com` for AWS S3:

```bash
cd deployments/aio/community
export OLD_S3_URL='https://s3.example.com'
export OLD_S3_KEY='<old access key>'
export OLD_S3_SECRET='<old secret key>'
export OLD_BUCKET='<the old bucket name>'
docker compose run --rm --no-deps -e OLD_S3_URL -e OLD_S3_KEY -e OLD_S3_SECRET -e OLD_BUCKET \
  --entrypoint sh open-dash-bucket \
  -c 'mc alias set old "$OLD_S3_URL" "$OLD_S3_KEY" "$OLD_S3_SECRET" > /dev/null && mc mirror --preserve old/"$OLD_BUCKET" local/"$BUCKET"'
```

This runs `mc` in the bundle's network, where `local` is already the bundle's MinIO and `BUCKET` is the bucket from `.env`. The old storage must be reachable from a container. A MinIO on this machine's `localhost` is not: use the host's LAN address instead. If the copy stops partway, run the same command again; `mc mirror` skips the files it has already copied.

## 7. Start Open Dash

```bash
cd deployments/aio/community
docker compose up -d
docker compose logs -f aio
```

The `aio` container applies any database migrations newer than the old release, then starts the app. Open `http://localhost:8080` (or your `DOMAIN_NAME` and `PI_DASH_HTTP_PORT`) and sign in with your existing account.

## 8. Check, then clean up

- Open a few work items that have attachments and images, and download one. A broken image means its file is missing from the bucket: run step 6 again.
- If the address people use for Open Dash changed, point every runner at the new one with `pidash auth login --url <new address> --force` on each runner machine. Runner tokens stay valid because `SECRET_KEY` didn't change.
- Delete `pidash.dump` once you are happy: it holds all your data, unencrypted.
- Back up the bundle's volumes (`pgdata` and `uploads`) from now on. `docker compose down` keeps them. `docker compose down -v` deletes them.

When everything works, you can retire the old database, Valkey (or Redis) and bucket.

## Going back

Until you remove them, the old services hold the data as it was at step 1. To go back, stop the bundle with `docker compose down` and start the old container again (`docker start <old-container>`, or your original `docker run` command if it was started with `--rm`). If you pointed runners at a new address in step 8, point them back with `pidash auth login --url <old address> --force`. Anything created in the bundle since then exists only in the bundle.
