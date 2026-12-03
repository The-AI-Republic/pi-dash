#!/bin/bash

BRANCH=${BRANCH:-master}
SCRIPT_DIR=$PWD
SERVICE_FOLDER=pi-dash-app
PI_DASH_INSTALL_DIR=$PWD/$SERVICE_FOLDER
export APP_RELEASE=stable
export DOCKERHUB_USER=airepublic
export PULL_POLICY=${PULL_POLICY:-if_not_present}
export GH_REPO=The-AI-Republic/pi-dash

CPU_ARCH=$(uname -m)
OS_NAME=$(uname)
UPPER_CPU_ARCH=$(tr '[:lower:]' '[:upper:]' <<< "$CPU_ARCH")

mkdir -p $PI_DASH_INSTALL_DIR/archive
DOCKER_FILE_PATH=$PI_DASH_INSTALL_DIR/docker-compose.yaml
DOCKER_ENV_PATH=$PI_DASH_INSTALL_DIR/pi_dash.env

function print_header() {
clear

cat <<"EOF"
##+.    ##+    .##-                  
 ######+.######-.######.              
 #######.   -###    +#####+.          
 #######.      +       +######.       
 #######.              .#######       
 #######.              .#######       
  #######       +      .#######       
    .+#####+    ###-   .#######       
        .######.-#####+.+######       
            -##.    -##    .+##
EOF
}

function spinner() {
    local pid=$1
    local delay=.5
    local spinstr='|/-\'

    if ! ps -p "$pid" > /dev/null; then  
        echo "Invalid PID: $pid"  
        return 1  
    fi  
    while ps -p "$pid" > /dev/null; do  
        local temp=${spinstr#?}
        printf " [%c]  " "$spinstr" >&2
        local spinstr=$temp${spinstr%"$temp"}
        sleep $delay
        printf "\b\b\b\b\b\b" >&2
    done
    printf "    \b\b\b\b" >&2
}

# >>> verified release download >>>
# Kept identical in setup.sh and swarm.sh (deployments/checks/release-download.test.mjs
# compares them). The release workflow stamps the three values below
# (deployments/cli/community/pin_release.py), so a published script installs
# exactly its own platform release and runs only the release verifier it was
# published with. Nothing is installed until the signed release manifest,
# the assets and the image digests have been checked; there is no
# "latest release" lookup and no fallback to files from a branch.
PI_DASH_RELEASE_TAG="@PI_DASH_RELEASE_TAG@"
PI_DASH_VERIFIER_SHA256="@PI_DASH_SHA256:release/verify/release_manifest.py@"
PI_DASH_VERIFIER_DOCKERFILE_SHA256="@PI_DASH_SHA256:release/verify/Dockerfile@"
PI_DASH_RELEASE_ASSETS="docker-compose.yml variables.env"
PI_DASH_IMAGES_FILE=docker-compose.images.yaml

# Print the stamped release tag, or explain how to get a stamped script.
function releaseTag() {
    if [[ ! $PI_DASH_RELEASE_TAG =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z-]+)?$ ]] ||
       [[ ! $PI_DASH_VERIFIER_SHA256 =~ ^[0-9a-f]{64}$ ]] ||
       [[ ! $PI_DASH_VERIFIER_DOCKERFILE_SHA256 =~ ^[0-9a-f]{64}$ ]]; then
        local self
        self=$(basename "$0")
        case "$self" in setup.sh|swarm.sh) ;; *) self=setup.sh ;; esac
        echo "This copy of $self is not from a Pi Dash release, so it does not know which release to install ❌" >&2
        echo "Download it from the release you want (a vX.Y.Z tag, not pidash-v...):" >&2
        echo "   https://github.com/$GH_REPO/releases/download/vX.Y.Z/$self" >&2
        echo "Releases: https://github.com/$GH_REPO/releases" >&2
        return 1
    fi
    echo "$PI_DASH_RELEASE_TAG"
}

function releaseSha256() {
    if command -v sha256sum > /dev/null 2>&1; then
        sha256sum "$1" | cut -d' ' -f1
    else
        shasum -a 256 "$1" | cut -d' ' -f1
    fi
}

function releaseFetch() {
    curl -fsSL --proto '=https' --tlsv1.2 --retry 3 -o "$2" "$1"
}

# fetchVerifiedRelease DIR: download the stamped release into DIR/release and
# verify it; on success write the signed image references to DIR/images.txt.
# Uses a local cosign and python3 when both are on PATH, otherwise the
# verifier container built from the digest-checked release/verify files
# (PI_DASH_VERIFY_WITH=local|container forces one).
function fetchVerifiedRelease() {
    local stage=$1 tag name out
    tag=$(releaseTag) || return 1
    mkdir -p "$stage/release" "$stage/verifier" || return 1

    echo "Downloading Pi Dash $tag..." >&2
    for name in release-manifest.json release-manifest.json.sigstore.json $PI_DASH_RELEASE_ASSETS; do
        if ! releaseFetch "https://github.com/$GH_REPO/releases/download/$tag/$name" "$stage/release/$name"; then
            echo "Could not download $name from release $tag ❌" >&2
            return 1
        fi
    done
    for name in release_manifest.py Dockerfile; do
        if ! releaseFetch "https://raw.githubusercontent.com/$GH_REPO/$tag/release/verify/$name" "$stage/verifier/$name"; then
            echo "Could not download the release verifier ($name) for $tag ❌" >&2
            return 1
        fi
    done
    if [ "$(releaseSha256 "$stage/verifier/release_manifest.py")" != "$PI_DASH_VERIFIER_SHA256" ] ||
       [ "$(releaseSha256 "$stage/verifier/Dockerfile")" != "$PI_DASH_VERIFIER_DOCKERFILE_SHA256" ]; then
        echo "The release verifier for $tag is not the one this script was published with ❌" >&2
        return 1
    fi

    local args=(--family platform --tag "$tag" --repository "$GH_REPO" --print-images)
    for name in $PI_DASH_RELEASE_ASSETS; do
        args+=(--asset "$name")
    done
    local mode=${PI_DASH_VERIFY_WITH:-}
    if [ -z "$mode" ]; then
        if command -v cosign > /dev/null 2>&1 && command -v python3 > /dev/null 2>&1; then
            mode=local
        else
            mode=container
        fi
    fi
    echo "Verifying the signature and digests of Pi Dash $tag ($mode verifier)..." >&2
    case "$mode" in
        local)
            out=$(python3 -I "$stage/verifier/release_manifest.py" verify "${args[@]}" "$stage/release") || return 1
            ;;
        container)
            if ! docker build -q -t "pi-dash-release-verify:$tag" "$stage/verifier" > /dev/null; then
                echo "Could not build the release verifier image ❌" >&2
                return 1
            fi
            # The verifier runs as an unprivileged user; it only reads.
            chmod -R a+rX "$stage/release" || return 1
            out=$(docker run --rm -v "$stage/release:/release:ro" "pi-dash-release-verify:$tag" "${args[@]}" /release) || return 1
            ;;
        *)
            echo "PI_DASH_VERIFY_WITH must be local or container ❌" >&2
            return 1
            ;;
    esac
    printf '%s\n' "$out" | grep -E '^[A-Za-z0-9.-]+(/[A-Za-z0-9._-]+)+@sha256:[0-9a-f]{64}$' > "$stage/images.txt"
    if [ ! -s "$stage/images.txt" ]; then
        echo "The signed manifest of $tag lists no images ❌" >&2
        return 1
    fi
    echo "Pi Dash $tag verifies ✅" >&2
}

# stageVerifiedRelease: download and verify into a new directory under the
# install directory and print its path; on failure remove it.
function stageVerifiedRelease() {
    local stage
    mkdir -p "$PI_DASH_INSTALL_DIR" || return 1
    stage=$(mktemp -d "$PI_DASH_INSTALL_DIR/.release.XXXXXX") || return 1
    if ! fetchVerifiedRelease "$stage"; then
        rm -rf "$stage"
        echo "Pi Dash ${PI_DASH_RELEASE_TAG} does not verify, so nothing was installed or changed ❌" >&2
        return 1
    fi
    echo "$stage"
}

# writeImagesOverride COMPOSE IMAGES OUT: a compose override that pins every
# Pi Dash service image in COMPOSE to its signed digest from IMAGES. Fails if
# COMPOSE names a Pi Dash image the manifest does not sign.
function writeImagesOverride() {
    local compose=$1 images=$2 out=$3 svc image name ref line missing=""
    {
        echo "# Written by setup.sh or swarm.sh from the signed release manifest of Pi Dash ${PI_DASH_RELEASE_TAG}:"
        echo "# each Pi Dash image is pulled by its signed digest. Do not edit."
        echo "services:"
        while read -r svc image; do
            image=${image//\"/}
            image=${image//\'/}
            image=${image#docker.io/}
            case "$image" in airepublic/*) ;; *) continue ;; esac
            name=${image#airepublic/}
            name=${name%%[:@]*}
            ref=""
            while IFS= read -r line; do
                # docker.io/airepublic/<name>@sha256:...
                if [ "${line%@*}" = "${line%/*}/$name" ]; then
                    ref=$line
                    break
                fi
            done < "$images"
            if [ -z "$ref" ]; then
                missing+=" $svc ($image)"
                continue
            fi
            printf '  %s:\n    image: %s\n' "$svc" "$ref"
        done < <(awk '
            /^services:[[:space:]]*$/ { s = 1; next }
            /^[^[:space:]#]/ { s = 0 }
            s && /^  [A-Za-z0-9_.-]+:[[:space:]]*$/ { svc = $1; sub(/:$/, "", svc) }
            s && /^    image:/ { print svc, $2 }
        ' "$compose")
    } > "$out" || return 1
    if [ -n "$missing" ]; then
        rm -f "$out"
        echo "The signed manifest has no digest for:$missing ❌" >&2
        return 1
    fi
}
# <<< verified release download <<<

# The compose files of the install: the release's file, plus the signed image
# digests when the install has them.
function composeFiles() {
    local files="-f $DOCKER_FILE_PATH"
    if [ -f "$PI_DASH_INSTALL_DIR/$PI_DASH_IMAGES_FILE" ]; then
        files+=" -f $PI_DASH_INSTALL_DIR/$PI_DASH_IMAGES_FILE"
    fi
    echo "$files"
}

function initialize(){
    printf "Please wait while we check the availability of Docker images for the selected release ($APP_RELEASE) with ${UPPER_CPU_ARCH} support." >&2

    if [ "$CUSTOM_BUILD" == "true" ]; then
        echo "" >&2
        echo "" >&2
        echo "${UPPER_CPU_ARCH} images are not available for selected release ($APP_RELEASE)." >&2
        echo "build"
        return 1
    fi

    local IMAGE_NAME=airepublic/pi-dash-proxy
    local IMAGE_TAG=${APP_RELEASE}
    docker manifest inspect "${IMAGE_NAME}:${IMAGE_TAG}" | grep -q "\"architecture\": \"${CPU_ARCH}\"" &
    local pid=$!
    spinner "$pid"
    
    echo "" >&2

    wait "$pid"

    if [ $? -eq 0 ]; then
        echo "Pi Dash supports ${CPU_ARCH}" >&2
        echo "available"
        return 0
    else
        echo "" >&2
        echo "" >&2
        echo "${UPPER_CPU_ARCH} images are not available for selected release ($APP_RELEASE)." >&2
        echo "" >&2
        echo "build"
        return 1
    fi
}
function getEnvValue() {
    local key=$1
    local file=$2

    if [ -z "$key" ] || [ -z "$file" ]; then
        echo "Invalid arguments supplied"
        exit 1
    fi

    if [ -f "$file" ]; then
        grep -q "^$key=" "$file"
        if [ $? -eq 0 ]; then
            local value
            # Everything after the first "=": URLs and secrets may contain "=".
            value=$(grep "^$key=" "$file" | cut -d'=' -f2-)
            echo "$value"
        else
            echo ""
        fi
    fi
}
function updateEnvFile() {
    local key=$1
    local value=$2
    local file=$3

    if [ -z "$key" ] || [ -z "$value" ] || [ -z "$file" ]; then
        echo "Invalid arguments supplied"
        exit 1
    fi

    if [ -f "$file" ]; then
        # check if key exists in the file
        grep -q "^$key=" "$file"
        if [ $? -ne 0 ]; then
            echo "$key=$value" >> "$file"
            return
        else
            # Rewrite the line in bash, not with a sed replacement, where
            # "&", "\\" and the delimiter are special: the value is kept
            # byte for byte. The original is only replaced, by a rename,
            # once a complete copy is written beside it with the same mode.
            local tmp line
            if ! tmp=$(mktemp "$(dirname "$file")/.pi_dash.env.XXXXXX") || [ -z "$tmp" ]; then
                echo "Could not update $key in $file: no temporary file" >&2
                return 1
            fi
            if ! cp -p "$file" "$tmp" 2>/dev/null; then
                rm -f "$tmp"
                echo "Could not update $key in $file: copying its mode failed" >&2
                return 1
            fi
            # Stop at the first failed write (exit leaves only the subshell):
            # the loop's own status is only its last command's.
            if ! (while IFS= read -r line || [ -n "$line" ]; do
                if [[ $line == "$key="* ]]; then
                    printf '%s=%s\n' "$key" "$value" || exit 1
                else
                    printf '%s\n' "$line" || exit 1
                fi
            done < "$file") > "$tmp" 2>/dev/null; then
                rm -f "$tmp"
                echo "Could not update $key in $file: writing a temporary copy failed" >&2
                return 1
            fi
            if ! mv -f "$tmp" "$file"; then
                rm -f "$tmp"
                echo "Could not update $key in $file" >&2
                return 1
            fi
        fi
    else
        echo "File not found: $file"
        exit 1
    fi
}

function generateSecret() {
    if command -v openssl >/dev/null 2>&1; then
        openssl rand -hex 32
    elif [ -r /dev/urandom ]; then
        LC_ALL=C tr -dc 'a-f0-9' < /dev/urandom | head -c 64
    else
        echo ""
    fi
}

function ensureGeneratedSecret() {
    local key=$1
    local file=$2

    if [ -z "$key" ] || [ -z "$file" ]; then
        echo "ensureGeneratedSecret: invalid arguments" >&2
        exit 1
    fi

    local current
    current=$(getEnvValue "$key" "$file")

    if [ -z "$current" ]; then
        local generated
        generated=$(generateSecret)
        if [ -z "$generated" ]; then
            echo "Failed to auto-generate a value for $key (install openssl or ensure /dev/urandom is readable)." >&2
            echo "Set $key manually in $file and re-run." >&2
            exit 1
        fi
        updateEnvFile "$key" "$generated" "$file"
        echo "Generated a unique $key and stored it in $file" >&2
    fi
}

function updateCustomVariables(){
    local file=${1:-$DOCKER_ENV_PATH}
    echo "Updating custom variables..." >&2
    updateEnvFile "DOCKERHUB_USER" "$DOCKERHUB_USER" "$file" &&
    updateEnvFile "APP_RELEASE" "$APP_RELEASE" "$file" &&
    updateEnvFile "PULL_POLICY" "$PULL_POLICY" "$file" &&
    updateEnvFile "CUSTOM_BUILD" "$CUSTOM_BUILD" "$file" || return 1
    echo "Custom variables updated successfully" >&2
}

function syncEnvFile(){
    # Merge into $1 (default: the active pi_dash.env).
    local target=${1:-$DOCKER_ENV_PATH}
    echo "Syncing environment variables..." >&2
    if [ -f "$PI_DASH_INSTALL_DIR/pi_dash.env.bak" ]; then
        updateCustomVariables "$target" || return 1

        # READ keys of the target and update the values from pi_dash.env.bak.
        # Read a snapshot: updateEnvFile rewrites the target in place.
        local current failed=""
        current=$(cat "$target") || return 1
        while IFS= read -r line
        do
            # ignore is the line is empty or starts with #
            if [ -z "$line" ] || [[ $line == \#* ]]; then
                continue
            fi
            key=$(echo "$line" | cut -d'=' -f1)
            value=$(getEnvValue "$key" "$PI_DASH_INSTALL_DIR/pi_dash.env.bak")
            if [ -n "$value" ]; then
                updateEnvFile "$key" "$value" "$target" || failed+=" $key"
            fi
        done <<< "$current"
        if [ -n "$failed" ]; then
            echo "Could not carry over:$failed from $PI_DASH_INSTALL_DIR/pi_dash.env.bak into $target ❌" >&2
            return 1
        fi
    fi
    echo "Environment variables synced successfully" >&2
}

# Upgrade: back up the active pi_dash.env, merge its values into the staged
# template $1, and only then make the merged template the active file. A
# failed merge leaves pi_dash.env (and so the next run's backup) unchanged.
function installUpgradeEnvFile(){
    local staged=$1
    if [ -f "$DOCKER_ENV_PATH" ]; then
        cp "$DOCKER_ENV_PATH" "$PI_DASH_INSTALL_DIR/archive/$TS.env" &&
        cp "$DOCKER_ENV_PATH" "$PI_DASH_INSTALL_DIR/pi_dash.env.bak" || {
            echo "Could not back up $DOCKER_ENV_PATH; it was left unchanged ❌" >&2
            return 1
        }
        # The template was downloaded under the caller's umask. Give it the
        # active file's mode before any credentials are merged into it
        # (cp -p is portable; chmod --reference is GNU-only).
        cp -p "$DOCKER_ENV_PATH" "$staged.tmp" &&
        cat "$staged" > "$staged.tmp" &&
        mv -f "$staged.tmp" "$staged" || {
            rm -f "$staged.tmp"
            echo "Could not restrict $staged; $DOCKER_ENV_PATH was left unchanged ❌" >&2
            return 1
        }
    fi
    if ! syncEnvFile "$staged"; then
        echo "$DOCKER_ENV_PATH was left unchanged; the partly merged template is $staged ❌" >&2
        return 1
    fi
    if ! mv -f "$staged" "$DOCKER_ENV_PATH"; then
        echo "Could not replace $DOCKER_ENV_PATH; it was left unchanged ❌" >&2
        return 1
    fi
}

function buildYourOwnImage(){
    echo "Building images locally..."

    export DOCKERHUB_USER="mypidash"
    export APP_RELEASE="local"
    export PULL_POLICY="never"
    CUSTOM_BUILD="true"

    # checkout the code to ~/tmp/pi_dash folder and build the images
    local PI_DASH_TEMP_CODE_DIR=~/tmp/pi_dash
    rm -rf $PI_DASH_TEMP_CODE_DIR
    mkdir -p $PI_DASH_TEMP_CODE_DIR
    REPO=https://github.com/$GH_REPO.git
    git clone "$REPO" "$PI_DASH_TEMP_CODE_DIR"  --branch "$BRANCH" --single-branch --depth 1

    cp "$PI_DASH_TEMP_CODE_DIR/deployments/cli/community/build.yml" "$PI_DASH_TEMP_CODE_DIR/build.yml"

    cd "$PI_DASH_TEMP_CODE_DIR" || exit

    /bin/bash -c "$COMPOSE_CMD -f build.yml build --no-cache"  >&2
    if [ $? -ne 0 ]; then
        echo "Build failed. Exiting..."
        exit 1
    fi
    echo "Build completed successfully"
    echo ""
    echo "You can now start the services by running the command: ./setup.sh start"
    echo ""
}

# install [STAGE]: install the release this script was published for, from
# STAGE when the caller already verified it (upgrade does).
function install() {
    echo "Begin Installing Pi Dash"
    echo ""

    local tag stage=${1:-}
    tag=$(releaseTag) || exit 1
    export APP_RELEASE=$tag

    if [ -z "$stage" ]; then
        stage=$(stageVerifiedRelease) || exit 1
    fi
    RELEASE_STAGE=$stage
    trap 'rm -rf "$RELEASE_STAGE"' EXIT

    local build_image=$(initialize)

    if [ "$build_image" == "build" ]; then
        # ask for confirmation to continue building the images
        echo "Do you want to continue with building the Docker images locally?"
        read -p "Continue? [y/N]: " confirm
        if [[ ! "$confirm" =~ ^[Yy]$ ]]; then
            echo "Exiting..."
            exit 0
        fi
    fi

    if [ "$build_image" == "build" ]; then
        download "true" "$stage"
    else
        download "false" "$stage"
    fi
}

# download LOCAL_BUILD STAGE: install the release verified into STAGE (see
# stageVerifiedRelease). The compose file and variables.env are the exact
# signed bytes; the image digests go into a compose override.
function download() {
    local LOCAL_BUILD=$1 stage=$2
    local rel=$stage/release
    cd $SCRIPT_DIR
    TS=$(date +%s)
    if [ -z "$stage" ] || [ ! -f "$rel/docker-compose.yml" ] || [ ! -f "$stage/images.txt" ]; then
        echo "No verified release to install ❌" >&2
        exit 1
    fi
    export APP_RELEASE
    APP_RELEASE=$(releaseTag) || exit 1

    if [ "$LOCAL_BUILD" != "true" ]; then
        if ! writeImagesOverride "$rel/docker-compose.yml" "$stage/images.txt" "$stage/$PI_DASH_IMAGES_FILE"; then
            rm -rf "$stage"
            echo "Pi Dash $APP_RELEASE does not verify, so nothing was installed or changed ❌" >&2
            exit 1
        fi
    fi

    cp "$rel/variables.env" "$PI_DASH_INSTALL_DIR/variables-upgrade.env" || exit 1
    installUpgradeEnvFile "$PI_DASH_INSTALL_DIR/variables-upgrade.env" || exit 1

    if [ -f "$DOCKER_FILE_PATH" ]; then
        mv "$DOCKER_FILE_PATH" "$PI_DASH_INSTALL_DIR/archive/$TS.docker-compose.yaml" || exit 1
    fi
    cp "$rel/docker-compose.yml" "$DOCKER_FILE_PATH" || exit 1
    if [ "$LOCAL_BUILD" == "true" ]; then
        rm -f "$PI_DASH_INSTALL_DIR/$PI_DASH_IMAGES_FILE"
    else
        mv -f "$stage/$PI_DASH_IMAGES_FILE" "$PI_DASH_INSTALL_DIR/$PI_DASH_IMAGES_FILE" || exit 1
    fi
    rm -rf "$stage"

    # Generate fresh per-install values for any blank secrets. On upgrades
    # syncEnvFile will already have pulled forward the user's existing values,
    # so this only fires on the initial install.
    ensureGeneratedSecret "SECRET_KEY" "$DOCKER_ENV_PATH"
    ensureGeneratedSecret "LIVE_SERVER_SECRET_KEY" "$DOCKER_ENV_PATH"

    if [ "$LOCAL_BUILD" == "true" ]; then
        export DOCKERHUB_USER="mypidash"
        export APP_RELEASE="local"
        export PULL_POLICY="never"
        CUSTOM_BUILD="true"

        buildYourOwnImage

        if [ $? -ne 0 ]; then
            echo ""
            echo "Build failed. Exiting..."
            exit 1
        fi
        updateCustomVariables
    else
        CUSTOM_BUILD="false"
        updateCustomVariables
        /bin/bash -c "$COMPOSE_CMD $(composeFiles) --env-file=$DOCKER_ENV_PATH pull --policy always"

        if [ $? -ne 0 ]; then
            echo ""
            echo "Failed to pull the images. Exiting..."
            exit 1
        fi
    fi
    
    echo ""
    echo "Pi Dash $APP_RELEASE is now available for you to use"
    echo ""
    echo "In case of 'Upgrade', please check the 'pi_dash.env 'file for any new variables and update them accordingly"
    echo ""
}
# How long `start` waits for the instance to become ready before failing.
READINESS_TIMEOUT=${READINESS_TIMEOUT:-300}
READINESS_INTERVAL=${READINESS_INTERVAL:-5}

# Ask the API container whether the instance is ready: database reachable, all
# migrations applied, cache reachable and the API answering HTTP. Prints the
# reason on failure. Images that predate `check_readiness` get the same
# migration and HTTP checks through stock Django and Python.
function checkReadiness() {
    local api_container_id=$1
    local output
    output=$(docker exec "$api_container_id" python manage.py check_readiness --http http://localhost:8000/ 2>&1)
    local status=$?
    if [ $status -ne 0 ] && grep -q "Unknown command" <<< "$output"; then
        output=$(docker exec "$api_container_id" python manage.py migrate --check 2>&1) || {
            echo "unapplied migrations"
            return 1
        }
        output=$(docker exec "$api_container_id" python3 -c "import urllib.request; urllib.request.urlopen('http://localhost:8000/', timeout=3)" 2>&1) || {
            echo "API is not answering HTTP"
            return 1
        }
        return 0
    fi
    [ $status -eq 0 ] && return 0
    # The last line carries the reason ("not ready: ...").
    tail -n 1 <<< "$output"
    return 1
}

function migrationFailed() {
    printf "\r\033[K"
    echo ""
    echo "   Data migration failed ❌"
    echo "   Pi Dash Server is not ready."
    echo
    echo "   Check the 'migrator' service logs: ./setup.sh logs"
    echo "   After fixing the cause, run ./setup.sh start again."
    exit 1
}

# Credential probe, run in a one-off `api` container by checkBundledCredentials
# (Python, so its source is kept at column 0).
IFS= read -r -d '' CREDENTIAL_PROBE <<'PROBE' || true
# Runs inside a one-off `api` container: same image, environment and
# network as the app, so URLs are parsed by the app's own libraries
# (dj-database-url, Kombu) and logins take the app's network path.
# Prints one "credential-check<TAB>STATUS<TAB>SERVICE<TAB>DETAIL" line per
# bundled service; STATUS is OK, SKIP, MISMATCH or NOTREADY.
import os
import re
import signal
import time

SERVICES = os.environ.get("CREDENTIAL_CHECK_SERVICES", "").split()
SECONDS = max(1, int(os.environ.get("CREDENTIAL_CHECK_SECONDS") or "120"))
INTERVAL = float(os.environ.get("CREDENTIAL_CHECK_INTERVAL") or "2")
TIMEOUT = 5


def say(status, service, detail=""):
    detail = " ".join(str(detail).split())
    print(f"credential-check\t{status}\t{service}\t{detail}", flush=True)


class Deadline(BaseException):
    """Raised by the alarm when one attempt hangs past every client timeout.
    A BaseException, so an attempt's `except Exception` cannot swallow it."""


def give_up(signum, frame):
    raise Deadline()


def retry(service, attempt):
    """Run attempt() until it returns a result or the deadline passes."""
    end = time.monotonic() + SECONDS
    signal.signal(signal.SIGALRM, give_up)
    signal.alarm(SECONDS + 3 * TIMEOUT)
    last = ""
    try:
        while True:
            result = attempt()
            if result[0] != "RETRY":
                say(result[0], service, result[1])
                return
            last = result[1]
            if time.monotonic() + INTERVAL >= end:
                say("NOTREADY", service, last)
                return
            time.sleep(INTERVAL)
    except Deadline:
        # Ends this service's check only; the next one still runs.
        say("NOTREADY", service, f"no answer within {SECONDS}s")
    finally:
        signal.alarm(0)


# The server's own login rejections, as libpq reports them ("FATAL:  ...").
# Client-side failures (a missing TLS file, a refused connection) are not
# about the volume's credentials and must not match.
POSTGRES_REFUSAL = re.compile(
    r"FATAL:\s+("
    r"password authentication failed for user "
    r'|role "[^"]*" does not exist'
    r'|database "[^"]*" does not exist'
    r'|role "[^"]*" is not permitted to log in'
    r"|no pg_hba\.conf entry for "
    r'|permission denied for database "'
    r")"
)


def postgres_refusal(text):
    return POSTGRES_REFUSAL.search(text) is not None


def django_connection_params(cfg):
    """libpq parameters as Django 4.2's PostgreSQL backend builds them:
    OPTIONS override the database name; USER, PASSWORD, HOST and PORT
    override OPTIONS. Django-only options are dropped."""
    options = {k: v for k, v in (cfg.get("OPTIONS") or {}).items() if isinstance(v, (str, int))}
    name = cfg.get("NAME")
    if name:
        params = {"dbname": name, **options}
    elif name is None:
        options.pop("service", None)
        params = {"dbname": "postgres", **options}
    else:
        params = dict(options)
    for key in ("assume_role", "isolation_level", "server_side_binding", "prepare_threshold", "pool", "cursor_factory"):
        params.pop(key, None)
    params["client_encoding"] = "UTF8"
    for setting, key in (("USER", "user"), ("PASSWORD", "password"), ("HOST", "host"), ("PORT", "port")):
        if cfg.get(setting):
            params[key] = str(cfg[setting])
    return params


def check_postgres():
    import dj_database_url
    import psycopg

    # As pi_dash/settings/common.py: DATABASE_URL, else the POSTGRES_* values.
    if os.environ.get("DATABASE_URL"):
        cfg = dj_database_url.parse(os.environ["DATABASE_URL"])
    else:
        cfg = {
            "NAME": os.environ.get("POSTGRES_DB"),
            "USER": os.environ.get("POSTGRES_USER"),
            "PASSWORD": os.environ.get("POSTGRES_PASSWORD"),
            "HOST": os.environ.get("POSTGRES_HOST"),
            "PORT": os.environ.get("POSTGRES_PORT", "5432"),
        }
    params = django_connection_params(cfg)
    # With no host in the URL or POSTGRES_HOST, libpq connects to PGHOST,
    # which the community Compose file sets to pi-dash-db.
    host = str(params.get("host") or os.environ.get("PGHOST") or "")
    if not host:
        say("SKIP", "PostgreSQL", "no host set")
        return
    if host != "pi-dash-db":
        say("SKIP", "PostgreSQL", f"external host {host}")
        return
    params["connect_timeout"] = TIMEOUT

    def attempt():
        try:
            psycopg.connect(**params).close()
            return ("OK", "")
        except psycopg.OperationalError as error:
            text = str(error)
            # Over TCP these only come from the final server: the image's
            # first-boot init server listens on the socket only.
            if postgres_refusal(text):
                return ("MISMATCH", text.split("FATAL:")[-1].strip())
            return ("RETRY", text)

    retry("PostgreSQL", attempt)


def rabbit_refusal(text):
    """The 530 replies to connection.open that mean the vhost is missing or
    closed to the user (rabbit_reader.erl and rabbit_access_control.erl,
    3.13.6). The limit replies add ": ..." after the user, so the anchored
    end keeps them out."""
    return bool(
        re.search(r"NOT_ALLOWED - vhost .* not found$", text)
        or re.search(r"NOT_ALLOWED - access to vhost '.*' refused for user '[^']*'$", text)
    )


def check_rabbitmq():
    import amqp.exceptions
    from kombu import Connection

    # As pi_dash/settings/common.py: AMQP_URL, else the RABBITMQ_* values.
    url = os.environ.get("AMQP_URL") or "amqp://{}:{}@{}:{}/{}".format(
        os.environ.get("RABBITMQ_USER", "guest"),
        os.environ.get("RABBITMQ_PASSWORD", "guest"),
        os.environ.get("RABBITMQ_HOST"),
        os.environ.get("RABBITMQ_PORT", "5672"),
        os.environ.get("RABBITMQ_VHOST", "/"),
    )
    conn = Connection(
        url,
        connect_timeout=TIMEOUT,
        transport_options={"read_timeout": TIMEOUT, "write_timeout": TIMEOUT},
    )
    if conn.hostname != "pi-dash-mq":
        say("SKIP", "RabbitMQ", f"external host {conn.hostname}")
        return

    def attempt():
        try:
            conn.connect()
            conn.release()
            return ("OK", "")
        except Exception as error:
            chain, seen = error, set()
            while chain is not None and id(chain) not in seen:
                seen.add(id(chain))
                # 403 ACCESS_REFUSED: bad user or password. 530 NOT_ALLOWED
                # is a refusal only for a missing vhost or no permissions on
                # it; RabbitMQ also sends 530 for connection limits and a
                # limit lookup timeout, which stay on the retry path.
                code = getattr(chain, "code", None)
                if isinstance(chain, amqp.exceptions.AccessRefused) or code == 403:
                    return ("MISMATCH", f"{chain} (user {conn.userid!r}, vhost {conn.virtual_host!r})")
                if isinstance(chain, amqp.exceptions.NotAllowed) or code == 530:
                    if rabbit_refusal(str(getattr(chain, "reply_text", "") or chain)):
                        return ("MISMATCH", f"{chain} (user {conn.userid!r}, vhost {conn.virtual_host!r})")
                    break
                chain = chain.__cause__ or chain.__context__
            return ("RETRY", f"{type(error).__name__}: {error}")

    retry("RabbitMQ", attempt)


def guarded(service, variable, check):
    """A crash in one check must not hide another's result. Its message is
    not printed: URL parsers quote their input, which holds the password."""
    try:
        check()
    except Exception as error:
        say(
            "ERROR",
            service,
            f"{type(error).__name__} while reading {variable}; check its format and"
            " percent-encode special characters in the user and password",
        )


if "db" in SERVICES:
    guarded("PostgreSQL", "DATABASE_URL", check_postgres)
if "mq" in SERVICES:
    guarded("RabbitMQ", "AMQP_URL", check_rabbitmq)
PROBE

function credentialMismatch() {
    local service=$1 detail=$2 variable=$3
    echo "" >&2
    echo "   $service: $detail ❌" >&2
    echo "" >&2
    echo "   $service only reads its user, password and database when its volume" >&2
    echo "   is first created, so this volume was created with other values." >&2
    echo "   Installs created from older templates used 'pi dash' for all of them." >&2
    echo "   Set $variable in $DOCKER_ENV_PATH to the credentials the volume was" >&2
    echo "   created with, then start again. See \"Database and RabbitMQ" >&2
    echo "   credentials\" in the self-hosting README." >&2
    echo "   Stop the data services with: ./setup.sh stop" >&2
}

# Not a credential problem: warn and let the app retry its own connection.
function credentialCheckSkipped() {
    local what=$1 detail=$2
    echo "" >&2
    echo "   $what; skipping its credential check ⚠️" >&2
    [ -n "$detail" ] && echo "   ($detail)" >&2
    echo "" >&2
}

# Postgres and RabbitMQ only take their credentials from the environment
# when their volume is first created. Before the app starts, check that the
# bundled services accept the credentials the app will connect with, so an
# old volume fails here with a clear message instead of an auth error in
# the API logs. The probe runs in a one-off `api` container: the app's
# image, resolved environment, network and client libraries. External
# services (another host in the URL) are skipped. Only a refused login
# stops the start; a slow service or a probe that cannot run only warns.
function checkBundledCredentials() {
    local seconds=${CREDENTIAL_CHECK_SECONDS:-120}
    local compose="$COMPOSE_CMD $(composeFiles) --env-file=$DOCKER_ENV_PATH"
    local services check=""
    services=$($compose config --services 2>/dev/null)
    grep -qx "pi-dash-db" <<< "$services" && check+=" db"
    grep -qx "pi-dash-mq" <<< "$services" && check+=" mq"
    if [ -z "$check" ] || ! grep -qx "api" <<< "$services"; then
        return 0
    fi

    local out run_status
    out=$(printf '%s\n' "$CREDENTIAL_PROBE" | $compose run --rm --no-deps -T \
        -e CREDENTIAL_CHECK_SERVICES="${check# }" -e CREDENTIAL_CHECK_SECONDS="$seconds" \
        api python3 - 2>&1)
    run_status=$?

    # Act on every result the probe reported, even if the container failed
    # afterwards: a reported refusal still stops the start.
    local tag status service detail failed=0 reported=0
    while IFS=$'\t' read -r tag status service detail; do
        [ "$tag" == "credential-check" ] || continue
        reported=1
        case $status in
            MISMATCH)
                if [[ $service == "PostgreSQL" && $detail == *"permission denied for database"* ]]; then
                    # The login works; the role lacks CONNECT on the database.
                    echo "" >&2
                    echo "   $service: $detail ❌" >&2
                    echo "   Run GRANT CONNECT ON DATABASE <name> TO <role> as the database owner," >&2
                    echo "   or set DATABASE_URL in $DOCKER_ENV_PATH to a role that may connect." >&2
                elif [[ $service == "RabbitMQ" && $detail == *"NOT_ALLOWED - access to vhost"* ]]; then
                    # The login works; the user has no permissions on the vhost.
                    echo "" >&2
                    echo "   $service: $detail ❌" >&2
                    echo "   Grant the user access to the vhost, for example:" >&2
                    echo "   $COMPOSE_CMD $(composeFiles) --env-file=$DOCKER_ENV_PATH exec -u rabbitmq pi-dash-mq rabbitmqctl set_permissions -p <vhost> <user> '.*' '.*' '.*'" >&2
                    echo "   or set AMQP_URL in $DOCKER_ENV_PATH to a vhost the user may use." >&2
                elif [ "$service" == "PostgreSQL" ]; then
                    credentialMismatch "$service" "$detail" "DATABASE_URL"
                else
                    credentialMismatch "$service" "$detail" "AMQP_URL"
                fi
                failed=1
                ;;
            NOTREADY)
                credentialCheckSkipped "$service is not ready yet" "$detail"
                ;;
            ERROR)
                credentialCheckSkipped "$service could not be checked" "$detail"
                ;;
            OK)
                echo "   $service accepts the app's credentials ✅"
                ;;
        esac
    done <<< "$out"
    if [ $run_status -ne 0 ]; then
        if [ $reported -eq 0 ]; then
            credentialCheckSkipped "The credential check could not run" "$(tail -n 1 <<< "$out")"
        else
            credentialCheckSkipped "The credential check did not finish" "$(tail -n 1 <<< "$out")"
        fi
    fi
    return $failed
}

function startServices() {
    # Data services first: their volumes must accept the app's credentials.
    # Only the bundled ones this compose file still defines.
    local data_services
    data_services=$($COMPOSE_CMD $(composeFiles) --env-file=$DOCKER_ENV_PATH config --services 2>/dev/null | grep -xE "pi-dash-db|pi-dash-mq" | tr '\n' ' ')
    if [ -n "$data_services" ]; then
        if ! /bin/bash -c "$COMPOSE_CMD $(composeFiles) --env-file=$DOCKER_ENV_PATH up -d --pull if_not_present --quiet-pull $data_services"; then
            echo "" >&2
            echo "   Failed to start the data services ($data_services) ❌" >&2
            exit 1
        fi
        checkBundledCredentials || exit 1
    fi

    /bin/bash -c "$COMPOSE_CMD $(composeFiles) --env-file=$DOCKER_ENV_PATH up -d --pull if_not_present --quiet-pull"

    local migrator_container_id=$(docker container ls -aq -f "name=$SERVICE_FOLDER-migrator")
    if [ -n "$migrator_container_id" ]; then
        local idx=0
        local status
        while true; do
            status=$(docker inspect --format='{{.State.Status}}' $migrator_container_id)
            # A migrator that is being restarted has already failed once.
            if [ "$status" = "restarting" ]; then
                migrationFailed
            fi
            if [ "$status" != "running" ] && [ "$status" != "created" ]; then
                break
            fi
            local message=">> Waiting for Data Migration to finish"
            local dots=$(printf '%*s' $idx | tr ' ' '.')
            echo -ne "\r$message$dots"
            ((idx++))
            sleep 1
        done
        local migrator_exit_code=$(docker inspect --format='{{.State.ExitCode}}' $migrator_container_id)
        if [ "$migrator_exit_code" != "0" ]; then
            migrationFailed
        fi
        printf "\r\033[K"
        echo ""
        echo "   Data Migration completed successfully ✅"
    fi

    local api_container_id=$(docker container ls -q -f "name=$SERVICE_FOLDER-api")

    # Verify container exists
    if [ -z "$api_container_id" ]; then
        echo "   Error: API container not found. Please check if services are running."
        exit 1
    fi

    # Ready only when migrations are applied and the services answer. A
    # timeout is a failure: the URL is printed only for a ready instance.
    local start_time=$(date +%s)
    local elapsed_time=0
    local reason
    echo "   Waiting for Pi Dash to be ready..."
    until reason=$(checkReadiness "$api_container_id"); do
        elapsed_time=$(( $(date +%s) - start_time ))
        if [ $elapsed_time -ge $READINESS_TIMEOUT ]; then
            printf "\r\033[K"
            echo ""
            echo "   Pi Dash Server is not ready after ${READINESS_TIMEOUT}s ❌"
            echo "   Reason: ${reason:-no answer from the API container}"
            echo
            echo "   Check the service logs: ./setup.sh logs"
            echo "   After fixing the cause, run ./setup.sh start again."
            exit 1
        fi
        echo -ne "\r>> Waiting for Pi Dash to be ready (${elapsed_time}s)"
        sleep "$READINESS_INTERVAL"
    done
    printf "\r\033[K"
    echo "   API Service started successfully ✅"
    source "${DOCKER_ENV_PATH}"
    echo "   Pi Dash Server started successfully ✅"
    echo ""
    echo "   You can access the application at $WEB_URL"
    echo ""

}
function stopServices() {
    /bin/bash -c "$COMPOSE_CMD $(composeFiles) --env-file=$DOCKER_ENV_PATH down"
}
function restartServices() {
    stopServices
    startServices
}
# upgrade: move the install to the release this script was published for.
# To upgrade to a newer release, download that release's setup.sh. The new
# release is verified before anything is stopped.
function upgrade() {
    local tag stage
    tag=$(releaseTag) || exit 1

    echo ""
    echo "Current release: $APP_RELEASE"

    if [ "$tag" == "$APP_RELEASE" ]; then
        echo ""
        echo "This setup.sh installs $tag, which you already run."
        echo "To upgrade, download setup.sh from a newer release: https://github.com/$GH_REPO/releases"
        exit 0
    fi

    echo "This setup.sh installs: $tag"
    echo ""

    # Check for confirmation to upgrade
    echo "Do you want to upgrade to $tag?"
    read -p "Continue? [y/N]: " confirm

    if [[ ! "$confirm" =~ ^[Yy]$ ]]; then
        echo "Exiting..."
        exit 0
    fi

    stage=$(stageVerifiedRelease) || exit 1
    export APP_RELEASE=$tag

    echo "Upgrading Pi Dash to $tag..."
    echo ""

    echo "***** STOPPING SERVICES ****"
    stopServices

    echo
    echo "***** INSTALLING $tag ****"
    install "$stage"

    echo "***** PLEASE VALIDATE AND START SERVICES ****"
}
function viewSpecificLogs(){
    local SERVICE_NAME=$1

    if /bin/bash -c "$COMPOSE_CMD $(composeFiles) ps | grep -q '$SERVICE_NAME'"; then
        echo "Service '$SERVICE_NAME' is running."
    else
        echo "Service '$SERVICE_NAME' is not running."
    fi

    /bin/bash -c "$COMPOSE_CMD $(composeFiles) logs -f $SERVICE_NAME"
}
function viewLogs(){
    
    ARG_SERVICE_NAME=$2

    if [ -z "$ARG_SERVICE_NAME" ];
    then
        echo
        echo "Select a Service you want to view the logs for:"
        echo "   1) Web"
        echo "   2) Space"
        echo "   3) API"
        echo "   4) Worker"
        echo "   5) Beat-Worker"
        echo "   6) Migrator"
        echo "   7) Proxy"
        echo "   8) Redis"
        echo "   9) Postgres"
        echo "   10) Minio"
        echo "   11) RabbitMQ"
        echo "   0) Back to Main Menu"
        echo 
        read -p "Service: " DOCKER_SERVICE_NAME

        until (( DOCKER_SERVICE_NAME >= 0 && DOCKER_SERVICE_NAME <= 11 )); do
            echo "Invalid selection. Please enter a number between 0 and 11."
            read -p "Service: " DOCKER_SERVICE_NAME
        done

        if [ -z "$DOCKER_SERVICE_NAME" ];
        then
            echo "INVALID SERVICE NAME SUPPLIED"
        else
            case $DOCKER_SERVICE_NAME in
                1) viewSpecificLogs "web";;
                2) viewSpecificLogs "space";;
                3) viewSpecificLogs "api";;
                4) viewSpecificLogs "worker";;
                5) viewSpecificLogs "beat-worker";;
                6) viewSpecificLogs "migrator";;
                7) viewSpecificLogs "proxy";;
                8) viewSpecificLogs "pi-dash-redis";;
                9) viewSpecificLogs "pi-dash-db";;
                10) viewSpecificLogs "pi-dash-minio";;
                11) viewSpecificLogs "pi-dash-mq";;
                0) askForAction;;
                *) echo "INVALID SERVICE NAME SUPPLIED";;
            esac
        fi
    elif [ -n "$ARG_SERVICE_NAME" ];
    then
        ARG_SERVICE_NAME=$(echo "$ARG_SERVICE_NAME" | tr '[:upper:]' '[:lower:]')
        case $ARG_SERVICE_NAME in
            web) viewSpecificLogs "web";;
            space) viewSpecificLogs "space";;
            api) viewSpecificLogs "api";;
            worker) viewSpecificLogs "worker";;
            beat-worker) viewSpecificLogs "beat-worker";;
            migrator) viewSpecificLogs "migrator";;
            proxy) viewSpecificLogs "proxy";;
            redis) viewSpecificLogs "pi-dash-redis";;
            postgres) viewSpecificLogs "pi-dash-db";;
            minio) viewSpecificLogs "pi-dash-minio";;
            rabbitmq) viewSpecificLogs "pi-dash-mq";;
            *) echo "INVALID SERVICE NAME SUPPLIED";;
        esac
    else
        echo "INVALID SERVICE NAME SUPPLIED"
    fi
}
function backup_container_dir() {
    local BACKUP_FOLDER=$1
    local CONTAINER_NAME=$2
    local CONTAINER_DATA_DIR=$3
    local SERVICE_FOLDER=$4

    echo "Backing up $CONTAINER_NAME data..."
    local CONTAINER_ID=$(/bin/bash -c "$COMPOSE_CMD $(composeFiles) ps -q $CONTAINER_NAME")
    if [ -z "$CONTAINER_ID" ]; then
        echo "Error: $CONTAINER_NAME container not found. Make sure the services are running."
        return 1
    fi

    # Create a temporary directory for the backup
    mkdir -p "$BACKUP_FOLDER/$SERVICE_FOLDER"

    # Copy the data directory from the running container
    echo "Copying $CONTAINER_NAME data directory..."
    docker cp -q "$CONTAINER_ID:$CONTAINER_DATA_DIR/." "$BACKUP_FOLDER/$SERVICE_FOLDER/"
    local cp_status=$?

    if [ $cp_status -ne 0 ]; then
        echo "Error: Failed to copy $SERVICE_FOLDER data"
        rm -rf $BACKUP_FOLDER/$SERVICE_FOLDER
        return 1
    fi

    # Create tar.gz of the data
    cd "$BACKUP_FOLDER"
    tar -czf "${SERVICE_FOLDER}.tar.gz" "$SERVICE_FOLDER/"
    local tar_status=$?
    if [ $tar_status -eq 0 ]; then
        rm -rf "$SERVICE_FOLDER/"
    fi
    cd - > /dev/null

    if [ $tar_status -ne 0 ]; then
        echo "Error: Failed to create tar archive"
        return 1
    fi

    echo "Successfully backed up $SERVICE_FOLDER data"
}

function backupData() {
    local datetime=$(date +"%Y%m%d-%H%M")
    local BACKUP_FOLDER=$PI_DASH_INSTALL_DIR/backup/$datetime
    mkdir -p "$BACKUP_FOLDER"

    # Check if docker-compose.yml exists
    if [ ! -f "$DOCKER_FILE_PATH" ]; then
        echo "Error: docker-compose.yml not found at $DOCKER_FILE_PATH"
        exit 1
    fi

    backup_container_dir "$BACKUP_FOLDER" "pi-dash-db" "/var/lib/postgresql/data" "pgdata" || exit 1
    backup_container_dir "$BACKUP_FOLDER" "pi-dash-minio" "/export" "uploads" || exit 1
    backup_container_dir "$BACKUP_FOLDER" "pi-dash-mq" "/var/lib/rabbitmq" "rabbitmq_data" || exit 1
    backup_container_dir "$BACKUP_FOLDER" "pi-dash-redis" "/data" "redisdata" || exit 1

    echo ""
    echo "Backup completed successfully. Backup files are stored in $BACKUP_FOLDER"
    echo ""
}
function askForAction() {
    local DEFAULT_ACTION=$1

    if [ -z "$DEFAULT_ACTION" ];
    then
        echo
        echo "Select a Action you want to perform:"
        echo "   1) Install"
        echo "   2) Start"
        echo "   3) Stop"
        echo "   4) Restart"
        echo "   5) Upgrade"
        echo "   6) View Logs"
        echo "   7) Backup Data"
        echo "   8) Exit"
        echo 
        read -p "Action [2]: " ACTION
        until [[ -z "$ACTION" || "$ACTION" =~ ^[1-8]$ ]]; do
            echo "$ACTION: invalid selection."
            read -p "Action [2]: " ACTION
        done

        if [ -z "$ACTION" ];
        then
            ACTION=2
        fi
        echo
    fi

    if [ "$ACTION" == "1" ] || [ "$DEFAULT_ACTION" == "install" ];
    then
        install
        # askForAction
    elif [ "$ACTION" == "2" ] || [ "$DEFAULT_ACTION" == "start" ];
    then
        startServices
        # askForAction
    elif [ "$ACTION" == "3" ] || [ "$DEFAULT_ACTION" == "stop" ];
    then
        stopServices
        # askForAction
    elif [ "$ACTION" == "4" ] || [ "$DEFAULT_ACTION" == "restart" ];
    then
        restartServices
        # askForAction
    elif [ "$ACTION" == "5" ]  || [ "$DEFAULT_ACTION" == "upgrade" ];
    then
        upgrade
        # askForAction
    elif [ "$ACTION" == "6" ]  || [ "$DEFAULT_ACTION" == "logs" ];
    then
        viewLogs "$@"
        askForAction
    elif [ "$ACTION" == "7" ]  || [ "$DEFAULT_ACTION" == "backup" ];
    then
        backupData
    elif [ "$ACTION" == "8" ]
    then
        exit 0
    else
        echo "INVALID ACTION SUPPLIED"
    fi
}

# if docker-compose is installed
if command -v docker-compose &> /dev/null
then
    COMPOSE_CMD="docker-compose"
else
    COMPOSE_CMD="docker compose"
fi

if [ "$CPU_ARCH" == "x86_64" ] || [ "$CPU_ARCH" == "amd64" ]; then
    CPU_ARCH="amd64"
elif [ "$CPU_ARCH" == "aarch64" ] || [ "$CPU_ARCH" == "arm64" ]; then
    CPU_ARCH="arm64"
fi

if [ -f "$DOCKER_ENV_PATH" ]; then
    DOCKERHUB_USER=$(getEnvValue "DOCKERHUB_USER" "$DOCKER_ENV_PATH")
    APP_RELEASE=$(getEnvValue "APP_RELEASE" "$DOCKER_ENV_PATH")
    PULL_POLICY=$(getEnvValue "PULL_POLICY" "$DOCKER_ENV_PATH")
    CUSTOM_BUILD=$(getEnvValue "CUSTOM_BUILD" "$DOCKER_ENV_PATH")

    if [ -z "$DOCKERHUB_USER" ]; then
        DOCKERHUB_USER=airepublic
        updateEnvFile "DOCKERHUB_USER" "$DOCKERHUB_USER" "$DOCKER_ENV_PATH"
    fi

    if [ -z "$APP_RELEASE" ]; then
        APP_RELEASE=stable
        updateEnvFile "APP_RELEASE" "$APP_RELEASE" "$DOCKER_ENV_PATH"
    fi

    if [ -z "$PULL_POLICY" ]; then
        PULL_POLICY=if_not_present
        updateEnvFile "PULL_POLICY" "$PULL_POLICY" "$DOCKER_ENV_PATH"
    fi

    if [ -z "$CUSTOM_BUILD" ]; then
        CUSTOM_BUILD=false
        updateEnvFile "CUSTOM_BUILD" "$CUSTOM_BUILD" "$DOCKER_ENV_PATH"
    fi
fi

# Tests source this file for its functions without running the menu.
if [ "${SETUP_SH_SOURCE_ONLY:-}" != "1" ]; then
    print_header
    askForAction "$@"
fi
