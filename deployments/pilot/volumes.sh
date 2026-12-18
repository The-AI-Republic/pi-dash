#!/bin/bash
# Copyright (c) Pi Dash contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
#
# Back up or restore the data of a quickstart installation.
#
#   deployments/pilot/volumes.sh backup  <dir>
#   deployments/pilot/volumes.sh restore <dir>
#
# backup  writes one <volume>.tgz per Docker volume of the compose project
#         plus a copy of the quickstart settings file (pidash.env, which holds
#         the secrets the data was made with) into <dir>, owner-only.
# restore replaces the contents of those volumes with the archives in <dir>
#         (creating a missing volume, e.g. on a new machine) and puts
#         pidash.env back. The archives and pidash.env belong together:
#         restoring data without its pidash.env locks the data out.
#
# Both refuse while any container of the project is running, so the database
# is never copied mid-write. Stop first:
#   docker compose -p pidash-quickstart stop        (or: docker stop ...)
#
# Environment: PIDASH_QUICKSTART_PROJECT (default pidash-quickstart),
# PIDASH_QUICKSTART_HOME (default $XDG_DATA_HOME/pidash/quickstart),
# PIDASH_BACKUP_IMAGE (default alpine:3.20, used to read and write volumes).

set -euo pipefail
umask 077

die() { printf 'volumes: %s\n' "$*" >&2; exit 1; }

PROJECT="${PIDASH_QUICKSTART_PROJECT:-pidash-quickstart}"
QS_HOME="${PIDASH_QUICKSTART_HOME:-${XDG_DATA_HOME:-$HOME/.local/share}/pidash/quickstart}"
IMAGE="${PIDASH_BACKUP_IMAGE:-alpine:3.20}"
LABEL="com.docker.compose.project=$PROJECT"

[ $# -eq 2 ] || die "usage: volumes.sh backup|restore <dir>"
ACTION="$1"
DIR="$2"

if [ -n "$(docker ps -q --filter "label=$LABEL")" ]; then
  die "containers of '$PROJECT' are running; stop them first (docker compose -p $PROJECT stop)."
fi

case "$ACTION" in
  backup)
    volumes="$(docker volume ls -q --filter "label=$LABEL")"
    [ -n "$volumes" ] || die "compose project '$PROJECT' has no volumes to back up."
    mkdir -p "$DIR"
    chmod 700 "$DIR"
    DIR="$(cd "$DIR" && pwd -P)"
    rm -f "$DIR/volumes.list.tmp"   # left by an earlier failed backup
    for vol in $volumes; do
      short="$(docker volume inspect -f '{{index .Labels "com.docker.compose.volume"}}' "$vol")"
      printf 'volumes: backing up %s\n' "$vol"
      # The archive streams out of the container and this shell writes it,
      # so it belongs to the operator (umask 077: mode 600), not to the
      # container's root as a file written into a bind mount would.
      rm -f "$DIR/$vol.tgz.partial"
      docker run --rm -v "$vol:/data:ro" "$IMAGE" tar -C /data -czf - . > "$DIR/$vol.tgz.partial" \
        || { rm -f "$DIR/$vol.tgz.partial"; die "backing up $vol failed; the backup in $DIR is incomplete"; }
      chmod 600 "$DIR/$vol.tgz.partial" || die "cannot make $DIR/$vol.tgz.partial owner-only"
      mv -f "$DIR/$vol.tgz.partial" "$DIR/$vol.tgz"
      printf '%s %s\n' "$vol" "$short" >> "$DIR/volumes.list.tmp"
    done
    mv -f "$DIR/volumes.list.tmp" "$DIR/volumes.list"
    if [ -f "$QS_HOME/pidash.env" ]; then
      cp "$QS_HOME/pidash.env" "$DIR/pidash.env"
      chmod 600 "$DIR/pidash.env"
    else
      printf 'volumes: warning: %s not found; keep your settings file with this backup yourself.\n' "$QS_HOME/pidash.env" >&2
    fi
    printf 'volumes: backup written to %s (keep it private: it holds your secrets)\n' "$DIR"
    ;;
  restore)
    [ -f "$DIR/volumes.list" ] || die "$DIR has no volumes.list; is it a backup made by volumes.sh?"
    DIR="$(cd "$DIR" && pwd -P)"
    # Read every archive through before any volume is emptied, so a missing
    # or damaged backup leaves the current data alone.
    while read -r vol short; do
      [ -n "$vol" ] || continue
      [ -f "$DIR/$vol.tgz" ] || die "missing archive $DIR/$vol.tgz; nothing was restored"
      docker run --rm -v "$DIR:/backup:ro" "$IMAGE" tar -tzf "/backup/$vol.tgz" > /dev/null \
        || die "archive $DIR/$vol.tgz is unreadable or damaged; nothing was restored"
    done < "$DIR/volumes.list"
    while read -r vol short; do
      [ -n "$vol" ] || continue
      if ! docker volume inspect "$vol" > /dev/null 2>&1; then
        docker volume create --label "$LABEL" --label "com.docker.compose.volume=$short" "$vol" > /dev/null
      fi
      printf 'volumes: restoring %s\n' "$vol"
      # Extract beside the current data first; only a complete extraction
      # replaces it, so a failure (a full disk, say) leaves the volume as it was.
      docker run --rm -v "$vol:/data" -v "$DIR:/backup:ro" "$IMAGE" sh -c '
        set -e
        t=/data/.pidash-restore
        rm -rf "$t"; mkdir "$t"
        tar -C "$t" -xzf "$1" || { rm -rf "$t"; exit 1; }
        find /data -mindepth 1 -maxdepth 1 ! -name .pidash-restore -exec rm -rf {} \;
        find "$t" -mindepth 1 -maxdepth 1 -exec mv {} /data/ \;
        rmdir "$t"' _ "/backup/$vol.tgz" \
        || die "restoring $vol failed; volumes listed before it in volumes.list were already restored. Fix the cause and run restore again"
    done < "$DIR/volumes.list"
    if [ -f "$DIR/pidash.env" ]; then
      mkdir -p "$QS_HOME"
      chmod 700 "$QS_HOME"
      cp "$DIR/pidash.env" "$QS_HOME/pidash.env"
      chmod 600 "$QS_HOME/pidash.env"
    fi
    printf 'volumes: restored from %s; start Pi Dash again with deployments/pilot/quickstart.sh\n' "$DIR"
    ;;
  *) die "unknown action '$ACTION' (use backup or restore)" ;;
esac
