# Copyright (c) Open Dash contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
#
# The verified release download shared by the community setup.sh and
# swarm.sh. Not run on its own: each script fetches this file from the same
# platform release tag it was stamped with
# (raw.githubusercontent.com/<repo>/<tag>/release/verify/release-download.sh),
# checks it against the SHA-256 stamped into the script
# (PI_DASH_RELEASE_LIB_SHA256, by deployments/cli/community/pin_release.py)
# and only then sources it (loadReleaseLib in the scripts). Because it is
# fetched as committed, it cannot carry stamped values: it uses the caller's
# PI_DASH_RELEASE_TAG, PI_DASH_VERIFIER_SHA256,
# PI_DASH_VERIFIER_DOCKERFILE_SHA256, GH_REPO and PI_DASH_INSTALL_DIR, and
# its releaseTag, releaseSha256 and releaseFetch.
#
# Nothing is installed until the signed release manifest, the assets and the
# image digests have been checked; there is no "latest release" lookup and no
# fallback to files from a branch. Tests: deployments/checks/release-download.test.mjs.

PI_DASH_RELEASE_ASSETS="docker-compose.yml variables.env"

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
