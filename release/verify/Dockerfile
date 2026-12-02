# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
#
# Release verifier: release_manifest.py plus a pinned cosign, so a release
# can be checked without installing anything but a container runtime.
# Build it from the release tag you are checking; see README.md.

FROM python:3.12-slim@sha256:5b5fe805d367f8f5a359ded6ab2652b7f9a206453ee6ee789c0045ba6ec15016

ARG TARGETARCH
ARG COSIGN_VERSION=v3.1.6
# SHA-256 of cosign-linux-<arch> from cosign_checksums.txt of that release.
ARG COSIGN_SHA256_AMD64=318a99ade4156a0c4113aa983b46c0a0830fa7896a096c63121ee47b610a94c6
ARG COSIGN_SHA256_ARM64=bbb2ebc765f483cf9fac42da8763dddc2b55b350ee12ea0c44a520a6d6d52334

RUN set -eu; \
    case "${TARGETARCH:-amd64}" in \
      amd64) sum="$COSIGN_SHA256_AMD64" ;; \
      arm64) sum="$COSIGN_SHA256_ARM64" ;; \
      *) echo "no pinned cosign for ${TARGETARCH}" >&2; exit 1 ;; \
    esac; \
    python3 -I -c "import sys, urllib.request; urllib.request.urlretrieve(sys.argv[1], '/usr/local/bin/cosign')" \
      "https://github.com/sigstore/cosign/releases/download/${COSIGN_VERSION}/cosign-linux-${TARGETARCH:-amd64}"; \
    echo "${sum}  /usr/local/bin/cosign" | sha256sum -c -; \
    chmod 0755 /usr/local/bin/cosign; \
    useradd --create-home --uid 10001 verifier

COPY --chmod=0644 release_manifest.py /opt/verify/release_manifest.py

USER verifier
WORKDIR /release
ENTRYPOINT ["python3", "-I", "/opt/verify/release_manifest.py", "verify"]
