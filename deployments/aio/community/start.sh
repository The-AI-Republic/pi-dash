#!/bin/bash -e

print_header(){
    # Only on a terminal: `docker compose up -d` gives no TTY and no TERM,
    # and a failing `clear` would end this `bash -e` entrypoint.
    if [ -t 1 ]; then
        clear || true
    fi
    echo "------------------------------------------------"
    echo "Pi Dash Community (All-In-One)"
    echo "------------------------------------------------"
    echo ""
    echo "You are required to pass below environment variables to the script"
    echo "    DOMAIN_NAME, DATABASE_URL, REDIS_URL"
    echo "    AWS_REGION, AWS_ACCESS_KEY_ID"
    echo "    AWS_SECRET_ACCESS_KEY, AWS_S3_BUCKET_NAME"
    echo "    SECRET_KEY, LIVE_SERVER_SECRET_KEY  (generate with: openssl rand -hex 32)"
    echo "    ASSISTANT_ENCRYPTION_KEY  (generate with: python3 -c \"from cryptography.fernet import Fernet; print(Fernet.generate_key().decode())\")"
    echo ""
    echo "Other optional environment variables: "
    echo "    SITE_ADDRESS (default: ':80')"
    echo "    SETUP_SITE_ADDRESS (default: ':8090')"
    echo "    SETUP_ALLOWED_PEERS (default: 'private_ranges')"
    echo "    SETUP_BASE_URL (default: 'http://localhost:8090')"
    echo "    FILE_SIZE_LIMIT (default: 5242880)"
    echo "    APP_PROTOCOL (http or https)"
    echo "    WEB_URL (canonical origin, default: APP_PROTOCOL://DOMAIN_NAME)"
    echo "    USE_MINIO (1 for the bundled MinIO, AWS_S3_ENDPOINT_URL being its internal URL)"
    echo ""
    echo ""
}

check_required_env(){
    echo "Checking required environment variables..."
    local keys=("DOMAIN_NAME" "DATABASE_URL" "REDIS_URL"
                "AWS_REGION" "AWS_ACCESS_KEY_ID" "AWS_SECRET_ACCESS_KEY" "AWS_S3_BUCKET_NAME"
                "SECRET_KEY" "LIVE_SERVER_SECRET_KEY" "ASSISTANT_ENCRYPTION_KEY")
    
    local missing_keys=()
    # Check if the environment variable is set and not empty
    for key in "${keys[@]}"; do
        if [ -z "${!key}" ]; then
            echo "  ❌  '$key' is not set or is empty"
            missing_keys+=("$key")
        fi
    done

    if [ ${#missing_keys[@]} -gt 0 ]; then
        echo ""
        exit 1
    fi
    # add checkmark
    echo "✅ Required environment variables are available"
    echo ""
}

update_env_value(){
    local key="$1"
    local value="$2"

    # check if the file exists
    if [ ! -f "pi_dash.env" ]; then
        echo "pi_dash.env file not found"
        exit 1
    fi

    # check if the key exists and add it if it doesn't
    if ! grep -q "^$key=.*" pi_dash.env; then
        echo "${key}=${value}" >> pi_dash.env
        return 0
    fi

    # if key and value are not empty, update the value. Escape the
    # characters sed treats specially in the replacement (\\, & and the |
    # delimiter) so the value is written verbatim.
    if [ -n "$key" ] && [ -n "$value" ]; then
        local escaped
        escaped=$(printf '%s' "$value" | sed -e 's/[\\&|]/\\&/g')
        sed -i "s|^$key=.*|$key=$escaped|" pi_dash.env
        return 0
    fi

}

check_pre_requisites(){
    check_required_env

    # check if the file exists
    if [ ! -f "pi_dash.env" ]; then
        echo "pi_dash.env file not found"
        exit 1
    fi
    # add a new line to the end of the file
    echo "" >> pi_dash.env
    echo "" >> pi_dash.env
    echo "✅ Pre-requisites checked"
    echo ""
    
}

validate_domain_name() {
    local domain="$1"
    
    # Check if it's an IP address first
    if [[ "$domain" =~ ^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
        echo "IP"
        return 0
    fi
    
    # FQDN validation regex
    local fqdn_regex='^[a-zA-Z0-9]([a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?(\.[a-zA-Z0-9]([a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?)*\.?$'
    
    if [[ "$domain" =~ $fqdn_regex ]]; then
        # Additional checks
        if [[ ${#domain} -le 253 ]] && [[ ! "$domain" =~ \.\. ]] && [[ ! "$domain" =~ ^- ]] && [[ ! "$domain" =~ -\. ]]; then
            echo "FQDN"
            return 0
        fi
    fi
    
    echo "INVALID"
    return 1
}

update_env_file(){
    echo "Updating environment file..."
    # check if DOMAIN_NAME is valid IP address
    local domain_type=$(validate_domain_name "$DOMAIN_NAME")
    if [ "$domain_type" == "INVALID" ]; then
        echo "DOMAIN_NAME is not a valid FQDN or IP address"
        exit 1
    fi

    local app_protocol=${APP_PROTOCOL:-http}
    # The canonical origin; it carries the port when it is not the default.
    local web_url=${WEB_URL:-$app_protocol://$DOMAIN_NAME}
    # It is written with sed and becomes a CORS origin: scheme://host[:port] only.
    if ! [[ "$web_url" =~ ^https?://(\[[0-9A-Fa-f:.]+\]|[A-Za-z0-9.-]+)(:[0-9]+)?$ ]]; then
        echo "WEB_URL must be an origin like http://localhost:8080 (no path), got '$web_url'" >&2
        exit 1
    fi
    
    update_env_value "APP_PROTOCOL" "$app_protocol"
    update_env_value "DOMAIN_NAME" "$DOMAIN_NAME"
    update_env_value "APP_DOMAIN" "$DOMAIN_NAME"
    if [ -n "$SITE_ADDRESS" ]; then
        update_env_value "SITE_ADDRESS" "$SITE_ADDRESS"
    else
        update_env_value "SITE_ADDRESS" ":80"
    fi
    update_env_value "WEB_URL" "$web_url"
    # Setup listener settings: an operator's -e value replaces the file's
    # default, which the export in main would otherwise put back. The
    # first-admin claim redirects to SETUP_BASE_URL, so setup stays on the
    # setup listener; match the address the operator's browser uses for it.
    local setup_key
    for setup_key in SETUP_SITE_ADDRESS SETUP_ALLOWED_PEERS SETUP_BASE_URL; do
        if [ -n "${!setup_key}" ]; then
            update_env_value "$setup_key" "${!setup_key}"
        fi
    done
    update_env_value "CORS_ALLOWED_ORIGINS" "$web_url,http://$DOMAIN_NAME,https://$DOMAIN_NAME"

    # update database url
    update_env_value "DATABASE_URL" "$DATABASE_URL"
    update_env_value "REDIS_URL" "$REDIS_URL"

    # update aws credentials
    update_env_value "AWS_REGION" "$AWS_REGION"
    update_env_value "AWS_ACCESS_KEY_ID" "$AWS_ACCESS_KEY_ID"
    update_env_value "AWS_SECRET_ACCESS_KEY" "$AWS_SECRET_ACCESS_KEY"
    update_env_value "AWS_S3_BUCKET_NAME" "$AWS_S3_BUCKET_NAME"
    update_env_value "AWS_S3_ENDPOINT_URL" "${AWS_S3_ENDPOINT_URL:-https://s3.${AWS_REGION}.amazonaws.com}"
    update_env_value "BUCKET_NAME" "$AWS_S3_BUCKET_NAME"
    # 1 with the bundled MinIO (docker-compose.yml); external S3 otherwise.
    update_env_value "USE_MINIO" "${USE_MINIO:-0}"

    update_env_value "SECRET_KEY" "$SECRET_KEY"
    update_env_value "LIVE_SERVER_SECRET_KEY" "$LIVE_SERVER_SECRET_KEY"
    update_env_value "ASSISTANT_ENCRYPTION_KEY" "$ASSISTANT_ENCRYPTION_KEY"

    # Optional environment variables
    local file_size_limit=${FILE_SIZE_LIMIT:-5242880}
    update_env_value "FILE_SIZE_LIMIT" "$file_size_limit"
    # The proxy's cap on a browser upload request: the file plus 1 MiB for
    # the multipart boundaries and signed form fields. The signed policy
    # still caps the file itself at FILE_SIZE_LIMIT.
    # 10#: decimal like Django, even with a leading zero.
    case "$file_size_limit" in
        ''|*[!0-9]*) echo "FILE_SIZE_LIMIT must be a whole number of bytes, got '$file_size_limit'" >&2; exit 1 ;;
    esac
    update_env_value "OBJECT_UPLOAD_MAX_SIZE" "$((10#$file_size_limit + 1048576))"

    update_env_value "API_KEY_RATE_LIMIT" "${API_KEY_RATE_LIMIT:-120/minute}"

    echo "✅ Environment file updated"
    echo ""
}

# Migration is an install/upgrade step that runs once, before any service
# starts: if it fails, the container exits nonzero and starts nothing.
# The native Rust migrator (NEWPIDASH-380): no Python. A database migrated
# by the old Django stack is adopted in place.
run_migrations(){
    echo "Running database migrations..."
    # `migrate up` runs DDL only with MIGRATOR_DATABASE_URL (never the
    # runtime URL); the AIO install uses the same user for both by default.
    if pidash-api ops wait_for_db \
        && MIGRATOR_DATABASE_URL="${MIGRATOR_DATABASE_URL:-$DATABASE_URL}" pidash-api migrate up; then
        echo "✅ Migrations completed"
    else
        echo ""
        echo "❌ Migration failed — fix the error above and restart. Nothing was started."
        exit 1
    fi
    echo ""
}

main(){
    print_header
    check_pre_requisites
    update_env_file

    # load pi_dash.env as exported variables (the migrator reads them too). SETUP_ALLOWED_PEERS may hold
    # space-separated ranges, which the word-split export would break, so it
    # is exported verbatim on its own.
    export $(grep -v -e '^#' -e '^SETUP_ALLOWED_PEERS=' pi_dash.env | xargs)
    local setup_allowed_peers
    setup_allowed_peers=$(sed -n 's/^SETUP_ALLOWED_PEERS=//p' pi_dash.env | tail -n 1)
    if [ -n "$setup_allowed_peers" ]; then
        export SETUP_ALLOWED_PEERS="$setup_allowed_peers"
    fi

    run_migrations

    /usr/bin/supervisord -c /etc/supervisor/conf.d/supervisor.conf
}

# Sourcing (the bundle tests) only defines the functions.
if [ "${BASH_SOURCE[0]}" == "$0" ]; then
    main "$@"
fi