# Verifying a Pi Dash release

Every Pi Dash release is signed with [Sigstore](https://www.sigstore.dev/).
There are two release families, and each is signed only by its own release
workflow running on `main`:

| Family   | Tag                                                                      | What it ships                                | Signed by                                                                                       |
| -------- | ------------------------------------------------------------------------ | -------------------------------------------- | ----------------------------------------------------------------------------------------------- |
| runner   | `opendash-vX.Y.Z` and the legacy `pidash-vX.Y.Z` (each its own manifest) | the `pidash` CLI archives, installers, MSI   | `https://github.com/The-AI-Republic/pi-dash/.github/workflows/release.yml@refs/heads/main`      |
| platform | `vX.Y.Z`                                                                 | `setup.sh`, `docker-compose.yml`, the images | `https://github.com/The-AI-Republic/pi-dash/.github/workflows/build-branch.yml@refs/heads/main` |

Each GitHub Release has two extra assets:

- `release-manifest.json`: the family, the tag, the commit it was built
  from, and the SHA-256 and size of every other asset. A platform manifest
  also lists each Docker image's digest. An `opendash-v` release from 0.1.41
  on names it `opendash-release-manifest.json` (rename design rev 5: runners
  up to 0.1.40 must not find a manifest there); `pidash-v` releases and
  older `opendash-v` ones keep `release-manifest.json`.
- `release-manifest.json.sigstore.json` (`opendash-release-manifest.json.sigstore.json`
  on the opendash line): the Sigstore bundle for that file
  (signature, short-lived certificate naming the workflow, and the
  transparency-log entry). The OIDC issuer is
  `https://token.actions.githubusercontent.com`.

`release_manifest.py verify` checks, in this order, and stops at the first
step that fails:

1. The bundle verifies for the manifest's exact bytes, with a certificate
   for the family's workflow above (`cosign verify-blob`). Nothing in the
   manifest is trusted before this passes.
2. The manifest is for the family you asked for, this repository, and (with
   `--tag`) the tag you meant to download. A runner manifest never passes as
   a platform one, or the reverse, and an older release never passes as a
   newer one.
3. Every asset the manifest lists is in the directory (or only the ones you
   name with `--asset`), each is a regular file, and each matches its signed
   SHA-256 and size.

It exits 0 only if every check passes, and prints `release does NOT verify`
otherwise. Files in the directory that the manifest does not list are
ignored.

## With a container (recommended)

You need only Docker (or Podman: replace `docker` with `podman`). Build the
verifier from the tag you are checking, so the verifier is the code that
release shipped:

```bash
TAG=opendash-v0.1.39   # or its legacy twin pidash-v0.1.39, or v1.4.0 for a platform release
docker build -t pidash-release-verify \
  "https://github.com/The-AI-Republic/pi-dash.git#${TAG}:release/verify"
```

The image is `python:3.12-slim` pinned by digest, plus cosign downloaded
from the Sigstore release and checked against a pinned SHA-256 (see the
`Dockerfile`).

### A runner release

```bash
mkdir pidash-release && cd pidash-release
gh release download "$TAG" --repo The-AI-Republic/pi-dash
# or download the manifest and its bundle (release-manifest.json and
# release-manifest.json.sigstore.json; opendash-release-manifest.json and
# opendash-release-manifest.json.sigstore.json for opendash-v from 0.1.41)
# and the assets you want from the release page into this directory

docker run --rm -v "$PWD:/release:ro" pidash-release-verify \
  --family runner --tag "$TAG" /release
```

To check only what you downloaded, name it:

```bash
docker run --rm -v "$PWD:/release:ro" pidash-release-verify \
  --family runner --tag "$TAG" \
  --asset pidash-x86_64-unknown-linux-gnu.tar.xz /release
```

### A platform release

```bash
TAG=v1.4.0
mkdir pi-dash-platform && cd pi-dash-platform
gh release download "$TAG" --repo The-AI-Republic/pi-dash

docker run --rm -v "$PWD:/release:ro" pidash-release-verify \
  --family platform --tag "$TAG" --print-images /release
```

`--print-images` prints each image as `docker.io/airepublic/<name>@sha256:…`
from the signed manifest. Pull or deploy by those references: a pull by
digest gets exactly the signed image or fails, whatever a tag points at.

## Without a container

With Python 3.9+ and [cosign](https://docs.sigstore.dev/cosign/system_config/installation/)
v3 or later on your `PATH`:

```bash
curl -fsSLO "https://raw.githubusercontent.com/The-AI-Republic/pi-dash/${TAG}/release/verify/release_manifest.py"
python3 -I release_manifest.py verify --family runner --tag "$TAG" .
```

To check the signature by hand with cosign alone (`M=opendash-release-manifest.json`
for an `opendash-v` release from 0.1.41, whose archives are `opendash-<target>`):

```bash
M=release-manifest.json
cosign verify-blob \
  --bundle "$M.sigstore.json" \
  --certificate-identity "https://github.com/The-AI-Republic/pi-dash/.github/workflows/release.yml@refs/heads/main" \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  "$M"
sha256sum pidash-x86_64-unknown-linux-gnu.tar.xz   # compare with the manifest
```

Use `build-branch.yml` in the identity for a platform release.

## Forks

A fork that publishes its own releases signs them with its own workflow
identity. Pass `--repository OWNER/REPO` to verify those; the manifest must
name the same repository.

## For maintainers

The release workflows write the manifest while assembling the candidate, so
it is scanned with everything else by the publication gate
(`.github/publication-gate/README.md`). The protected publisher signs those
exact bytes (keyless, with the job's `id-token: write`), runs this verifier
against the candidate, and only then creates the tag and publishes. The
bundle is the only file added after the scan.

`release-download.sh` is the download and verify step the community
`setup.sh` and `swarm.sh` share. Each script fetches it from its own release
tag and sources it only if it matches the SHA-256 the release stamped into
the script, the same way it pins `release_manifest.py` and the `Dockerfile`.
A change to that file changes the digest stamped into the next release's
scripts, so it is made once, here.

Tests: `python3 -I -m unittest discover -s release/verify/tests`.
`release-download.sh`: `node --test deployments/checks/release-download.test.mjs`.
