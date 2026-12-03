#!/bin/bash

BRANCH=${BRANCH:-master}
SERVICE_FOLDER=pi-dash-app
SCRIPT_DIR=$PWD
PI_DASH_INSTALL_DIR=$PWD/$SERVICE_FOLDER
export APP_RELEASE="stable"
export DOCKERHUB_USER=airepublic

export GH_REPO=The-AI-Republic/pi-dash

OS_NAME=$(uname)

# Create necessary directories
mkdir -p $PI_DASH_INSTALL_DIR/archive

DOCKER_FILE_PATH=$PI_DASH_INSTALL_DIR/docker-compose.yml
DOCKER_ENV_PATH=$PI_DASH_INSTALL_DIR/pi_dash.env

function print_header() {
clear

cat <<"EOF"
--------------------------------------------
 ____  _                          ///////// 
|  _ \| | __ _ _ __   ___         ///////// 
| |_) | |/ _` | '_ \ / _ \   /////    ///// 
|  __/| | (_| | | | |  __/   /////    ///// 
|_|   |_|\__,_|_| |_|\___|        ////      
                                  ////      
--------------------------------------------
Project management tool from the future
--------------------------------------------
EOF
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

# The stack's compose files: the release's file, plus the signed image
# digests when the install has them.
function stackFiles() {
    local files="-c $DOCKER_FILE_PATH"
    if [ -f "$PI_DASH_INSTALL_DIR/$PI_DASH_IMAGES_FILE" ]; then
        files+=" -c $PI_DASH_INSTALL_DIR/$PI_DASH_IMAGES_FILE"
    fi
    echo "$files"
}

# Function to read stack name from env file
function readStackName() {
    if [ -f "$DOCKER_ENV_PATH" ]; then
        local saved_stack_name=$(grep "^STACK_NAME=" "$DOCKER_ENV_PATH" | cut -d'=' -f2)
        if [ -n "$saved_stack_name" ]; then
            stack_name=$saved_stack_name
            return 1
        fi
    fi
    return 0
}

# Function to get stack name (either from env or user input)
function getStackName() {
    read -p "Enter stack name [pi-dash]: " input_stack_name
    if [ -z "$input_stack_name" ]; then
        input_stack_name="pi_dash"
    fi
    stack_name=$input_stack_name
    updateEnvFile "STACK_NAME" "$stack_name" "$DOCKER_ENV_PATH"
    echo "Using stack name: $stack_name"
}

function syncEnvFile(){
    echo "Syncing environment variables..." >&2
    if [ -f "$PI_DASH_INSTALL_DIR/pi_dash.env.bak" ]; then        
        # READ keys of pi_dash.env and update the values from pi_dash.env.bak
        while IFS= read -r line
        do
            # ignore if the line is empty or starts with #
            if [ -z "$line" ] || [[ $line == \#* ]]; then
                continue
            fi
            key=$(echo "$line" | cut -d'=' -f1)
            value=$(getEnvValue "$key" "$PI_DASH_INSTALL_DIR/pi_dash.env.bak")
            if [ -n "$value" ]; then
                updateEnvFile "$key" "$value" "$DOCKER_ENV_PATH"
            fi
        done < "$DOCKER_ENV_PATH"

        value=$(getEnvValue "STACK_NAME" "$PI_DASH_INSTALL_DIR/pi_dash.env.bak")
        if [ -n "$value" ]; then
            updateEnvFile "STACK_NAME" "$value" "$DOCKER_ENV_PATH"
        fi
    fi
    echo "Environment variables synced successfully" >&2
    rm -f $PI_DASH_INSTALL_DIR/pi_dash.env.bak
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
            value=$(grep "^$key=" "$file" | cut -d'=' -f2)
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
            if [ "$OS_NAME" == "Darwin" ]; then
                value=$(echo "$value" | sed 's/|/\\|/g')
                sed -i '' "s|^$key=.*|$key=$value|g" "$file"
            else
                sed -i "s/^$key=.*/$key=$value/g" "$file"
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

# download [STAGE]: install the configuration of the release this script was
# published for, verified first (or already verified into STAGE). The compose
# file and variables.env are the exact signed bytes; the image digests go
# into a compose override. A release that does not verify changes nothing.
function download() {
    local tag stage=${1:-}
    cd $SCRIPT_DIR || exit 1
    tag=$(releaseTag) || exit 1
    if [ -z "$stage" ]; then
        stage=$(stageVerifiedRelease) || exit 1
    fi
    local rel=$stage/release
    if ! writeImagesOverride "$rel/docker-compose.yml" "$stage/images.txt" "$stage/$PI_DASH_IMAGES_FILE"; then
        rm -rf "$stage"
        echo "Pi Dash $tag does not verify, so nothing was installed or changed ❌" >&2
        exit 1
    fi
    export APP_RELEASE=$tag
    TS=$(date +%s)
    if [ -f "$DOCKER_FILE_PATH" ]; then
        mv "$DOCKER_FILE_PATH" "$PI_DASH_INSTALL_DIR/archive/$TS.docker-compose.yml" || exit 1
    fi
    cp "$rel/docker-compose.yml" "$DOCKER_FILE_PATH" || exit 1
    mv -f "$stage/$PI_DASH_IMAGES_FILE" "$PI_DASH_INSTALL_DIR/$PI_DASH_IMAGES_FILE" || exit 1
    cp "$rel/variables.env" "$PI_DASH_INSTALL_DIR/variables-upgrade.env" || exit 1
    rm -rf "$stage"

    if [ -f "$DOCKER_ENV_PATH" ];
    then
        cp "$DOCKER_ENV_PATH" "$PI_DASH_INSTALL_DIR/archive/$TS.env"
        cp "$DOCKER_ENV_PATH" "$PI_DASH_INSTALL_DIR/pi_dash.env.bak"
    fi

    mv $PI_DASH_INSTALL_DIR/variables-upgrade.env $DOCKER_ENV_PATH

    syncEnvFile

    # Generate fresh per-install values for any blank secrets. On upgrades
    # syncEnvFile will already have pulled forward the user's existing values,
    # so this only fires on the initial install.
    ensureGeneratedSecret "SECRET_KEY" "$DOCKER_ENV_PATH"
    ensureGeneratedSecret "LIVE_SERVER_SECRET_KEY" "$DOCKER_ENV_PATH"

    updateEnvFile "APP_RELEASE" "$APP_RELEASE" "$DOCKER_ENV_PATH"

}
function deployStack() {   
    # Check if docker compose file and env file exist
    if [ ! -f "$DOCKER_FILE_PATH" ] || [ ! -f "$DOCKER_ENV_PATH" ]; then
        echo "Configuration files not found"
        echo "Downloading it now......"
        download
    fi
    if [ -z "$stack_name" ]; then
        getStackName
    fi
    echo "Starting ${stack_name} stack..."

    # Pull envs 
    if [ -f "$DOCKER_ENV_PATH" ]; then
        set -o allexport; source $DOCKER_ENV_PATH; set +o allexport;
    else
        echo "Environment file not found: $DOCKER_ENV_PATH"
        exit 1
    fi

    # Deploy the stack
    docker stack deploy $(stackFiles) $stack_name

    echo "Waiting for services to be deployed..."
    sleep 10

    # Check migrator service
    local migrator_service=$(docker service ls --filter name=${stack_name}_migrator -q)
    if [ -n "$migrator_service" ]; then
        echo ">> Waiting for Data Migration to finish"
        while docker service ls --filter name=${stack_name}_migrator | grep -q "running"; do
            echo -n "."
            sleep 1
        done
        echo ""
        
        # Get the most recent container for the migrator service
        local migrator_container=$(docker ps -a --filter name=${stack_name}_migrator --latest -q)
        
        if [ -n "$migrator_container" ]; then
            # Get the exit code of the container
            local exit_code=$(docker inspect --format='{{.State.ExitCode}}' $migrator_container)
            
            if [ "$exit_code" != "0" ]; then
                echo "Server failed to start ❌"
                echo "Migration failed with exit code: $exit_code"
                echo "Please check the logs for the 'migrator' service and resolve the issue(s)."
                echo "Stop the services by running the command: ./swarm.sh stop"
                exit 1
            else
                echo "   Data Migration completed successfully ✅"
            fi
        else
            echo "Warning: Could not find migrator container to check exit status"
        fi
    fi

    # Check API service
    local api_service=$(docker service ls --filter name=${stack_name}_api -q)
    while docker service ls --filter name=${stack_name}_api | grep -q "running"; do
        local running_container=$(docker ps --filter "name=${stack_name}_api" --filter "status=running" -q)
        if [ -n "$running_container" ]; then
            if docker container logs $running_container 2>/dev/null | grep -q "Application Startup Complete"; then
                break
            fi
        fi
        sleep 2
    done

    if [ -z "$api_service" ]; then
        echo "Pi Dash Server failed to start ❌"
        echo "Please check the logs for the 'api' service and resolve the issue(s)."
        echo "Stop the services by running the command: ./swarm.sh stop"
        exit 1
    fi
    echo "   Pi Dash Server started successfully ✅"
    echo ""
    echo "   You can access the application at $WEB_URL"
    echo ""
}

function removeStack() {
    if [ -z "$stack_name" ]; then
        echo "Stack name not found"
        exit 1
    fi
    echo "Removing ${stack_name} stack..."
    docker stack rm "$stack_name"
    echo "Waiting for services to be removed..."
    while docker stack ls | grep -q "$stack_name"; do
        sleep 1
    done
    sleep 20
    echo "Services stopped successfully ✅"
}

function viewStatus() {
    echo "Checking status of ${stack_name} stack..."
    if [ -z "$stack_name" ]; then
        echo "Stack name not found"
        exit 1
    fi
    docker stack ps "$stack_name"
}

function redeployStack() {   
    removeStack
    echo "ReDeploying ${stack_name} stack..."
    deployStack
}

# upgrade: move the stack to the release this script was published for. To
# upgrade to a newer release, download that release's swarm.sh. The new
# release is verified before the stack is touched.
function upgrade() {

    echo "Checking status of ${stack_name} stack..."
    if [ -z "$stack_name" ]; then
        echo "Stack name not found"
        exit 1
    fi

    local tag stage
    tag=$(releaseTag) || exit 1

    echo ""
    echo "Current release: $APP_RELEASE"

    if [ "$tag" == "$APP_RELEASE" ]; then
        echo ""
        echo "This swarm.sh installs $tag, which you already run."
        echo "To upgrade, download swarm.sh from a newer release: https://github.com/$GH_REPO/releases"
        exit 0
    fi

    echo "This swarm.sh installs: $tag"
    echo ""

    # Check for confirmation to upgrade
    echo "Do you want to upgrade to $tag?"
    read -p "Continue? [y/N]: " confirm

    if [[ ! "$confirm" =~ ^[Yy]$ ]]; then
        echo "Exiting..."
        exit 0
    fi

    stage=$(stageVerifiedRelease) || exit 1

    # check if stack exists
    echo "Upgrading ${stack_name} stack..."

    # check env file and take backup
    if [ -f "$DOCKER_ENV_PATH" ]; then
        cp "$DOCKER_ENV_PATH" "${DOCKER_ENV_PATH}.bak"
    fi

    download "$stage"
    redeployStack
}

function viewSpecificLogs() {
    local service=$1
    
    # Input validation
    if [ -z "$service" ]; then
        echo "Error: Please specify a service name"
        return 1
    fi

    # Main loop for service logs
    while true; do
        # Get all running containers for the service
        local running_containers=$(docker ps --filter "name=${stack_name}_${service}" --filter "status=running" -q)

        # If no running containers found, try service logs
        if [ -z "$running_containers" ]; then
            echo "No running containers found for ${stack_name}_${service}, checking service logs..."
            if docker service inspect ${stack_name}_${service} >/dev/null 2>&1; then
                echo "Press Ctrl+C or 'q' to exit logs"
                docker service logs ${stack_name}_${service} -f
                break
            else
                echo "Error: No running containers or services found for ${stack_name}_${service}"
                return 1
            fi
            return
        fi

        # If multiple containers are running, let user choose
        if [ $(echo "$running_containers" | grep -v '^$' | wc -l) -gt 1 ]; then
            clear
            echo "Multiple containers found for ${stack_name}_${service}:"
            local i=1
            # Use regular arrays instead of associative arrays
            container_ids=()
            container_names=()
            
            while read -r container_id; do
                if [ -n "$container_id" ]; then
                    local container_name=$(docker inspect --format '{{.Name}}' "$container_id" | sed 's/\///')
                    container_ids[$i]=$container_id
                    container_names[$i]=$container_name
                    echo "[$i] ${container_names[$i]} (${container_ids[$i]})"
                    i=$((i+1))
                fi
            done <<< "$running_containers"
            
            echo -e "\nPlease select a container number:"
            read -r selection

            if [[ "$selection" =~ ^[0-9]+$ ]] && [ -n "${container_ids[$selection]}" ]; then
                local selected_container=${container_ids[$selection]}
                clear
                echo "Showing logs for container: ${container_names[$selection]}"
                echo "Press Ctrl+C or 'q' to return to container selection"
                
                # Start watching logs in the background
                docker container logs -f "$selected_container" &
                local log_pid=$!
                
                while true; do
                    read -r -n 1 input
                    if [[ $input == "q" ]]; then
                        kill $log_pid 2>/dev/null
                        wait $log_pid 2>/dev/null
                        break
                    fi
                done
                clear
            else
                echo "Error: Invalid selection"
                sleep 2
            fi
        else
            # Single container case
            local container_name=$(docker inspect --format '{{.Name}}' "$running_containers" | sed 's/\///')
            echo "Showing logs for container: $container_name"
            echo "Press Ctrl+C or 'q' to exit logs"
            docker container logs -f "$running_containers" &
            local log_pid=$!
            
            while true; do
                read -r -n 1 input
                if [[ $input == "q" ]]; then
                    kill $log_pid 2>/dev/null
                    wait $log_pid 2>/dev/null
                    break
                fi
            done
            break
        fi
    done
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



function askForAction() {
    # Rest of askForAction remains the same but use $stack_name instead of $STACK_NAME
    local DEFAULT_ACTION=$1

    if [ -z "$DEFAULT_ACTION" ]; then
        echo
        echo "Select an Action you want to perform:"
        echo "   1) Deploy Stack"
        echo "   2) Remove Stack"
        echo "   3) View Stack Status"
        echo "   4) Redeploy Stack"
        echo "   5) Upgrade"
        echo "   6) View Logs"
        echo "   7) Exit"
        echo 
        read -p "Action [3]: " ACTION
        until [[ -z "$ACTION" || "$ACTION" =~ ^[1-6]$ ]]; do
            echo "$ACTION: invalid selection."
            read -p "Action [3]: " ACTION
        done

        if [ -z "$ACTION" ]; then
            ACTION=3
        fi
        echo
    fi

    if [ "$ACTION" == "1" ] || [ "$DEFAULT_ACTION" == "deploy" ]; then
        deployStack
    elif [ "$ACTION" == "2" ] || [ "$DEFAULT_ACTION" == "remove" ]; then
        removeStack
    elif [ "$ACTION" == "3" ] || [ "$DEFAULT_ACTION" == "status" ]; then
        viewStatus
    elif [ "$ACTION" == "4" ] || [ "$DEFAULT_ACTION" == "redeploy" ]; then
        redeployStack
    elif [ "$ACTION" == "5" ] || [ "$DEFAULT_ACTION" == "upgrade" ]; then
        upgrade
    elif [ "$ACTION" == "6" ] || [ "$DEFAULT_ACTION" == "logs" ]; then
        viewLogs "$@"
    elif [ "$ACTION" == "7" ] || [ "$DEFAULT_ACTION" == "exit" ]; then
        exit 0
    else
        echo "INVALID ACTION SUPPLIED"
    fi
}

# Initialize stack name at script start

if [ -z "$stack_name" ]; then
    readStackName
fi

# Sync environment variables
if [ -f "$DOCKER_ENV_PATH" ]; then
    DOCKERHUB_USER=$(getEnvValue "DOCKERHUB_USER" "$DOCKER_ENV_PATH")
    APP_RELEASE=$(getEnvValue "APP_RELEASE" "$DOCKER_ENV_PATH")

    if [ -z "$DOCKERHUB_USER" ]; then
        DOCKERHUB_USER=airepublic
        updateEnvFile "DOCKERHUB_USER" "$DOCKERHUB_USER" "$DOCKER_ENV_PATH"
    fi

    if [ -z "$APP_RELEASE" ]; then
        APP_RELEASE=stable
        updateEnvFile "APP_RELEASE" "$APP_RELEASE" "$DOCKER_ENV_PATH"
    fi
fi


# Main execution. Tests source this file for its functions without running
# the menu.
if [ "${SWARM_SH_SOURCE_ONLY:-}" != "1" ]; then
    print_header
    askForAction "$@"
fi
