#!/bin/bash

BRANCH=${BRANCH:-master}
SCRIPT_DIR=$PWD
SERVICE_FOLDER=open-dash-app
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
DOCKER_ENV_PATH=$PI_DASH_INSTALL_DIR/open_dash.env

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
# compares them). It only pins and loads the shared download logic, which
# lives in release/verify/release-download.sh. The release workflow stamps
# the values below (deployments/cli/community/pin_release.py), so a published
# script installs exactly its own platform release and runs only the
# download library and release verifier it was published with.
PI_DASH_RELEASE_TAG="@PI_DASH_RELEASE_TAG@"
PI_DASH_RELEASE_LIB_SHA256="@PI_DASH_SHA256:release/verify/release-download.sh@"
PI_DASH_VERIFIER_SHA256="@PI_DASH_SHA256:release/verify/release_manifest.py@"
PI_DASH_VERIFIER_DOCKERFILE_SHA256="@PI_DASH_SHA256:release/verify/Dockerfile@"
PI_DASH_IMAGES_FILE=docker-compose.images.yaml

# Print the stamped release tag, or explain how to get a stamped script.
function releaseTag() {
    if [[ ! $PI_DASH_RELEASE_TAG =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z-]+)?$ ]] ||
       [[ ! $PI_DASH_RELEASE_LIB_SHA256 =~ ^[0-9a-f]{64}$ ]] ||
       [[ ! $PI_DASH_VERIFIER_SHA256 =~ ^[0-9a-f]{64}$ ]] ||
       [[ ! $PI_DASH_VERIFIER_DOCKERFILE_SHA256 =~ ^[0-9a-f]{64}$ ]]; then
        local self
        self=$(basename "$0")
        case "$self" in setup.sh|swarm.sh) ;; *) self=setup.sh ;; esac
        echo "This copy of $self is not from an Open Dash release, so it does not know which release to install ❌" >&2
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

# loadReleaseLib: fetch release/verify/release-download.sh from the stamped
# tag and source it (stageVerifiedRelease, writeImagesOverride) only if it
# matches the stamped digest. Call it in the shell that uses them.
function loadReleaseLib() {
    local tag lib
    [ -n "${PI_DASH_RELEASE_LIB_LOADED:-}" ] && return 0
    tag=$(releaseTag) || return 1
    mkdir -p "$PI_DASH_INSTALL_DIR" || return 1
    lib=$(mktemp "$PI_DASH_INSTALL_DIR/.release-download.XXXXXX") || return 1
    if ! releaseFetch "https://raw.githubusercontent.com/$GH_REPO/$tag/release/verify/release-download.sh" "$lib"; then
        rm -f "$lib"
        echo "Could not download the release download library for $tag, so nothing was installed or changed ❌" >&2
        return 1
    fi
    if [ "$(releaseSha256 "$lib")" != "$PI_DASH_RELEASE_LIB_SHA256" ]; then
        rm -f "$lib"
        echo "The release download library for $tag is not the one this script was published with, so nothing was installed or changed ❌" >&2
        return 1
    fi
    # shellcheck source=/dev/null
    source "$lib" || { rm -f "$lib"; return 1; }
    rm -f "$lib"
    PI_DASH_RELEASE_LIB_LOADED=1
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

    local IMAGE_NAME=airepublic/open-dash-proxy
    local IMAGE_TAG=${APP_RELEASE}
    docker manifest inspect "${IMAGE_NAME}:${IMAGE_TAG}" | grep -q "\"architecture\": \"${CPU_ARCH}\"" &
    local pid=$!
    spinner "$pid"
    
    echo "" >&2

    wait "$pid"

    if [ $? -eq 0 ]; then
        echo "Open Dash supports ${CPU_ARCH}" >&2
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
            if ! tmp=$(mktemp "$(dirname "$file")/.open_dash.env.XXXXXX") || [ -z "$tmp" ]; then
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

# Fernet keys are urlsafe-base64 32-byte secrets (the `cryptography` format
# the Rust api reads), NOT hex: reuse setup.sh's generation (prefer python3
# cryptography, else openssl base64 translated to the urlsafe alphabet).
function generateFernetKey() {
    if python3 -c "import cryptography.fernet" 2>/dev/null; then
        python3 -c "from cryptography.fernet import Fernet; print(Fernet.generate_key().decode())"
    else
        # openssl emits standard base64; Fernet needs the urlsafe alphabet.
        openssl rand -base64 32 2>/dev/null | tr '+/' '-_'
    fi
}

function ensureFernetSecret() {
    local key=$1
    local file=$2

    if [ -z "$key" ] || [ -z "$file" ]; then
        echo "ensureFernetSecret: invalid arguments" >&2
        exit 1
    fi

    local current
    current=$(getEnvValue "$key" "$file")

    if [ -z "$current" ]; then
        local generated
        generated=$(generateFernetKey)
        if [ -z "$generated" ]; then
            echo "Failed to auto-generate a Fernet value for $key (install python3-cryptography or openssl)." >&2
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
    # Merge into $1 (default: the active open_dash.env).
    local target=${1:-$DOCKER_ENV_PATH}
    echo "Syncing environment variables..." >&2
    if [ -f "$PI_DASH_INSTALL_DIR/open_dash.env.bak" ]; then
        updateCustomVariables "$target" || return 1

        # READ keys of the target and update the values from open_dash.env.bak.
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
            value=$(getEnvValue "$key" "$PI_DASH_INSTALL_DIR/open_dash.env.bak")
            if [ -n "$value" ]; then
                updateEnvFile "$key" "$value" "$target" || failed+=" $key"
            fi
        done <<< "$current"
        if [ -n "$failed" ]; then
            echo "Could not carry over:$failed from $PI_DASH_INSTALL_DIR/open_dash.env.bak into $target ❌" >&2
            return 1
        fi
    fi
    echo "Environment variables synced successfully" >&2
}

# Upgrade: back up the active open_dash.env, merge its values into the staged
# template $1, and only then make the merged template the active file. A
# failed merge leaves open_dash.env (and so the next run's backup) unchanged.
function installUpgradeEnvFile(){
    local staged=$1
    if [ -f "$DOCKER_ENV_PATH" ]; then
        cp "$DOCKER_ENV_PATH" "$PI_DASH_INSTALL_DIR/archive/$TS.env" &&
        cp "$DOCKER_ENV_PATH" "$PI_DASH_INSTALL_DIR/open_dash.env.bak" || {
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
    echo "Begin Installing Open Dash"
    echo ""

    local tag stage=${1:-}
    tag=$(releaseTag) || exit 1
    export APP_RELEASE=$tag
    loadReleaseLib || exit 1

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
    loadReleaseLib || exit 1

    if [ "$LOCAL_BUILD" != "true" ]; then
        if ! writeImagesOverride "$rel/docker-compose.yml" "$stage/images.txt" "$stage/$PI_DASH_IMAGES_FILE"; then
            rm -rf "$stage"
            echo "Open Dash $APP_RELEASE does not verify, so nothing was installed or changed ❌" >&2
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
    ensureFernetSecret "ASSISTANT_ENCRYPTION_KEY" "$DOCKER_ENV_PATH"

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
    echo "Open Dash $APP_RELEASE is now available for you to use"
    echo ""
    echo "In case of 'Upgrade', please check the 'open_dash.env 'file for any new variables and update them accordingly"
    echo ""
}
# How long `start` waits for the instance to become ready before failing.
READINESS_TIMEOUT=${READINESS_TIMEOUT:-300}
READINESS_INTERVAL=${READINESS_INTERVAL:-5}

# Ask the API container whether the instance is ready: database reachable,
# all migrations applied and the API answering HTTP. Prints the reason on
# failure. The Rust image has no Python, curl or wget (NEWPIDASH-383), so
# this uses its own read-only `pidash-api migrate check` (the gate the api
# entrypoint runs, NEWPIDASH-380) and bash's /dev/tcp against /healthz, the
# same probe as the compose healthcheck.
function checkReadiness() {
    local api_container_id=$1
    local output
    output=$(docker exec "$api_container_id" pidash-api migrate check 2>&1) || {
        echo "not ready: $(tail -n 1 <<< "$output")"
        return 1
    }
    docker exec "$api_container_id" bash -c 'exec 3<>/dev/tcp/127.0.0.1/8000 && printf "GET /healthz HTTP/1.0\r\n\r\n" >&3 && head -c 64 <&3 | grep -q " 200 "' > /dev/null 2>&1 || {
        echo "not ready: API is not answering HTTP"
        return 1
    }
    return 0
}

function migrationFailed() {
    printf "\r\033[K"
    echo ""
    echo "   Data migration failed ❌"
    echo "   Open Dash Server is not ready."
    echo
    echo "   Check the 'migrator' service logs: ./setup.sh logs"
    echo "   After fixing the cause, run ./setup.sh start again."
    exit 1
}

# Credential probe, run in a one-off `api` container by
# checkBundledCredentials (bash, fed on stdin).
IFS= read -r -d '' CREDENTIAL_PROBE <<'PROBE' || true
# Runs inside a one-off `api` container: the app's image, environment and
# network, so the login is the app's own (`pidash-api migrate status`, a
# read-only probe that connects with DATABASE_URL) over the app's network
# path. Prints one "credential-check<TAB>STATUS<TAB>SERVICE<TAB>DETAIL"
# line; STATUS is OK, SKIP, MISMATCH or NOTREADY. (The active system has no
# message broker, so PostgreSQL is the only bundled service checked.)
say() { printf 'credential-check\t%s\t%s\t%s\n' "$1" "$2" "$3"; }
case " ${CREDENTIAL_CHECK_SERVICES:-} " in *" db "*) ;; *) exit 0 ;; esac
seconds=${CREDENTIAL_CHECK_SECONDS:-120}
# scheme://[user[:password]@]host[:port]/db: the host is after the last "@".
authority=${DATABASE_URL:-}
authority=${authority#*://}
authority=${authority%%/*}
authority=${authority##*@}
host=${authority%%:*}
if [ -z "$host" ]; then
    say SKIP PostgreSQL "no host set"
    exit 0
fi
if [ "$host" != "open-dash-db" ]; then
    say SKIP PostgreSQL "external host $host"
    exit 0
fi
# The server's own login rejections. Client-side failures (a refused
# connection, a name that does not resolve yet) are not about the volume's
# credentials and must not match: they are retried.
refusals='password authentication failed for user "[^"]*"|role "[^"]*" does not exist|database "[^"]*" does not exist|role "[^"]*" is not permitted to log in|no pg_hba\.conf entry for [^,]*|permission denied for database "[^"]*"'
not_yet='[Cc]onnection refused|could not translate host|failed to lookup address|[Nn]ame or service not known|[Tt]emporary failure in name resolution|timed out|starting up|shutting down|[Cc]onnection reset|No route to host'
deadline=$((SECONDS + seconds))
while :; do
    if out=$(pidash-api migrate status 2>&1); then
        say OK PostgreSQL ""
        exit 0
    fi
    # The CLI prints its error in Debug form, quotes escaped (\"): unescape.
    out=${out//\\\"/\"}
    refusal=$(grep -oE -- "$refusals" <<< "$out" | head -n 1)
    if [ -n "$refusal" ]; then
        say MISMATCH PostgreSQL "$refusal"
        exit 0
    fi
    if ! grep -qE -- "$not_yet" <<< "$out"; then
        # Logged in, but the status itself failed (for example a database
        # migrated by a newer release): not a credential problem.
        say OK PostgreSQL ""
        exit 0
    fi
    if [ "$SECONDS" -ge "$deadline" ]; then
        say NOTREADY PostgreSQL "no answer within ${seconds}s"
        exit 0
    fi
    sleep 2
done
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
    echo "   created with, then start again. See \"Database credentials\"" >&2
    echo "   in the self-hosting README." >&2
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

# Postgres only takes its credentials from the environment when its volume
# is first created. Before the app starts, check that the bundled database
# accepts the credentials the app will connect with, so an old volume fails
# here with a clear message instead of an auth error in the API logs. The
# probe runs in a one-off `api` container: the app's image, resolved
# environment and network (see CREDENTIAL_PROBE). An external database
# (another host in the URL) is skipped. Only a refused login stops the
# start; a slow database or a probe that cannot run only warns.
function checkBundledCredentials() {
    local seconds=${CREDENTIAL_CHECK_SECONDS:-120}
    local compose="$COMPOSE_CMD $(composeFiles) --env-file=$DOCKER_ENV_PATH"
    local services check=""
    services=$($compose config --services 2>/dev/null)
    grep -qx "open-dash-db" <<< "$services" && check+=" db"
    if [ -z "$check" ] || ! grep -qx "api" <<< "$services"; then
        return 0
    fi

    local out run_status
    out=$(printf '%s\n' "$CREDENTIAL_PROBE" | $compose run --rm --no-deps -T \
        -e CREDENTIAL_CHECK_SERVICES="${check# }" -e CREDENTIAL_CHECK_SECONDS="$seconds" \
        api bash -s 2>&1)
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
                else
                    credentialMismatch "$service" "$detail" "DATABASE_URL"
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
    data_services=$($COMPOSE_CMD $(composeFiles) --env-file=$DOCKER_ENV_PATH config --services 2>/dev/null | grep -xE "open-dash-db" | tr '\n' ' ')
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
    echo "   Waiting for Open Dash to be ready..."
    until reason=$(checkReadiness "$api_container_id"); do
        elapsed_time=$(( $(date +%s) - start_time ))
        if [ $elapsed_time -ge $READINESS_TIMEOUT ]; then
            printf "\r\033[K"
            echo ""
            echo "   Open Dash Server is not ready after ${READINESS_TIMEOUT}s ❌"
            echo "   Reason: ${reason:-no answer from the API container}"
            echo
            echo "   Check the service logs: ./setup.sh logs"
            echo "   After fixing the cause, run ./setup.sh start again."
            exit 1
        fi
        echo -ne "\r>> Waiting for Open Dash to be ready (${elapsed_time}s)"
        sleep "$READINESS_INTERVAL"
    done
    printf "\r\033[K"
    echo "   API Service started successfully ✅"
    source "${DOCKER_ENV_PATH}"
    echo "   Open Dash Server started successfully ✅"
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

    loadReleaseLib || exit 1
    stage=$(stageVerifiedRelease) || exit 1
    export APP_RELEASE=$tag

    echo "Upgrading Open Dash to $tag..."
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
        echo "   1) Web-New"
        echo "   2) API"
        echo "   3) Worker"
        echo "   4) Migrator"
        echo "   5) Live"
        echo "   6) Proxy"
        echo "   7) Redis"
        echo "   8) Postgres"
        echo "   9) Minio"
        echo "   0) Back to Main Menu"
        echo
        read -p "Service: " DOCKER_SERVICE_NAME

        until (( DOCKER_SERVICE_NAME >= 0 && DOCKER_SERVICE_NAME <= 9 )); do
            echo "Invalid selection. Please enter a number between 0 and 9."
            read -p "Service: " DOCKER_SERVICE_NAME
        done

        if [ -z "$DOCKER_SERVICE_NAME" ];
        then
            echo "INVALID SERVICE NAME SUPPLIED"
        else
            case $DOCKER_SERVICE_NAME in
                1) viewSpecificLogs "web_new";;
                2) viewSpecificLogs "api";;
                3) viewSpecificLogs "worker";;
                4) viewSpecificLogs "migrator";;
                5) viewSpecificLogs "live";;
                6) viewSpecificLogs "proxy";;
                7) viewSpecificLogs "open-dash-redis";;
                8) viewSpecificLogs "open-dash-db";;
                9) viewSpecificLogs "open-dash-minio";;
                0) askForAction;;
                *) echo "INVALID SERVICE NAME SUPPLIED";;
            esac
        fi
    elif [ -n "$ARG_SERVICE_NAME" ];
    then
        ARG_SERVICE_NAME=$(echo "$ARG_SERVICE_NAME" | tr '[:upper:]' '[:lower:]')
        case $ARG_SERVICE_NAME in
            web-new|web_new) viewSpecificLogs "web_new";;
            api) viewSpecificLogs "api";;
            worker) viewSpecificLogs "worker";;
            migrator) viewSpecificLogs "migrator";;
            live) viewSpecificLogs "live";;
            proxy) viewSpecificLogs "proxy";;
            redis) viewSpecificLogs "open-dash-redis";;
            postgres) viewSpecificLogs "open-dash-db";;
            minio) viewSpecificLogs "open-dash-minio";;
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

    backup_container_dir "$BACKUP_FOLDER" "open-dash-db" "/var/lib/postgresql/data" "pgdata" || exit 1
    backup_container_dir "$BACKUP_FOLDER" "open-dash-minio" "/export" "uploads" || exit 1
    # (No RabbitMQ: the Rust worker queues in Postgres, so there is no
    # rabbitmq_data volume to back up.)
    backup_container_dir "$BACKUP_FOLDER" "open-dash-redis" "/data" "redisdata" || exit 1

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
