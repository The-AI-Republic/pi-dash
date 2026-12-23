// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// The community setup.sh and swarm.sh install exactly one signed platform
// release: the tag the release workflow stamped into them. They download the
// release manifest, its Sigstore bundle and the assets into a staging
// directory, check them with release/verify/release_manifest.py (itself
// pinned by digest in the script), and only then touch the install. The
// download and verify logic itself is one shared file,
// release/verify/release-download.sh, which both scripts fetch from the same
// tag and run only if it matches the digest stamped into them. Images
// are pulled by the digests in the signed manifest. There is no
// releases/latest lookup and no fallback to raw files from a branch.
//
// Everything runs against stand-ins: a fake curl serving a local "GitHub",
// a fake cosign that accepts a bundle only for the exact manifest bytes and
// signer identity, a fake docker, and a stub compose command. The verifier
// is the real release_manifest.py.
//
// Run: node --test deployments/checks/*.test.mjs
import { strict as assert } from "node:assert";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { describe, it } from "node:test";
import { fileURLToPath } from "node:url";

const root = resolve(join(dirname(fileURLToPath(import.meta.url)), "..", ".."));
const SETUP_SH = join(root, "deployments", "cli", "community", "install.sh");
const SWARM_SH = join(root, "deployments", "swarm", "community", "swarm.sh");
const PIN = join(root, "deployments", "cli", "community", "pin_release.py");
const VERIFIER = join(root, "release", "verify", "release_manifest.py");
const VERIFIER_DOCKERFILE = join(root, "release", "verify", "Dockerfile");
const RELEASE_LIB = join(root, "release", "verify", "release-download.sh");
const REPO = "The-AI-Republic/pi-dash";
const TAG = "v1.2.3";
const PLATFORM_ID = `https://github.com/${REPO}/.github/workflows/build-branch.yml@refs/heads/main`;
const RUNNER_ID = `https://github.com/${REPO}/.github/workflows/release.yml@refs/heads/main`;
// The images a release publishes (build-branch.yml's matrix plus the AIO
// image): the active system, and pi-dash-backend, the frozen Django
// fallback release (NEWPIDASH-379), which no self-host install runs.
const IMAGES = [
  "open-dash-aio-community",
  "open-dash-api",
  "pi-dash-backend",
  "open-dash-live",
  "open-dash-proxy",
  "open-dash-web-new",
];

const sha256 = (data) => createHash("sha256").update(data).digest("hex");

const FAKE_CURL = `#!/bin/bash
out=""; url=""
while [ $# -gt 0 ]; do
  case "$1" in
    -o) out=$2; shift 2 ;;
    --proto|--retry|-H|-w) shift 2 ;;
    -*) shift ;;
    *) url=$1; shift ;;
  esac
done
echo "curl $url" >> "$FAKE_LOG"
case "$url" in
  https://github.com/${REPO}/releases/download/*) f="$FAKE_GH/releases/\${url#https://github.com/${REPO}/releases/download/}" ;;
  https://raw.githubusercontent.com/${REPO}/*) f="$FAKE_GH/raw/\${url#https://raw.githubusercontent.com/${REPO}/}" ;;
  *) echo "curl: (6) unexpected URL $url" >&2; exit 6 ;;
esac
[ -f "$f" ] || { echo "curl: (22) The requested URL returned error: 404" >&2; exit 22; }
if [ -n "$out" ]; then cp "$f" "$out"; else cat "$f"; fi
`;

// Accepts a bundle only if it names the exact identity asked for and the
// exact bytes of the blob, like a real Sigstore bundle would.
const FAKE_COSIGN = `#!/bin/bash
echo "cosign $*" >> "$FAKE_LOG"
[ "$1" = verify-blob ] || exit 2
shift
while [ $# -gt 1 ]; do
  case "$1" in
    --bundle) b=$2; shift 2 ;;
    --certificate-identity) id=$2; shift 2 ;;
    --certificate-oidc-issuer) iss=$2; shift 2 ;;
    *) shift ;;
  esac
done
want="{\\"identity\\": \\"$id\\", \\"sha256\\": \\"$(sha256sum "$1" | cut -d' ' -f1)\\"}"
if [ "$(cat "$b" 2>/dev/null)" = "$want" ] && [ "$iss" = https://token.actions.githubusercontent.com ]; then
  echo "Verified OK" >&2; exit 0
fi
echo "Error: none of the expected identities matched what was in the certificate" >&2
exit 1
`;

// docker build records its context; docker run of the verifier image runs
// the verifier from that context with the fake cosign, on the mounted dir.
const FAKE_DOCKER = `#!/bin/bash
echo "docker $*" >> "$FAKE_LOG"
case "$1" in
  build)
    ctx="\${@: -1}"
    echo "$ctx" > "$FAKE_STATE/ctx"
    sha256sum "$ctx/Dockerfile" | cut -d' ' -f1 > "$FAKE_STATE/dockerfile.sha256"
    exit "\${FAKE_DOCKER_BUILD_EXIT:-0}" ;;
  run)
    shift; src=""
    while [ $# -gt 0 ]; do
      case "$1" in
        --rm) shift ;;
        -v) [[ $2 == *:/release:ro ]] && src=\${2%:/release:ro}; shift 2 ;;
        pi-dash-release-verify:*) shift; break ;;
        *) shift ;;
      esac
    done
    [ -n "$src" ] || { echo "no read-only /release mount" >&2; exit 125; }
    args=()
    for a in "$@"; do [ "$a" = /release ] && a=$src; args+=("$a"); done
    exec python3 -I "$(cat "$FAKE_STATE/ctx")/release_manifest.py" verify --cosign "$FAKE_COSIGN_PATH" "\${args[@]}" ;;
esac
exit 0
`;

const COMPOSE_STUB = `#!/bin/bash
echo "compose $*" >> "$FAKE_LOG"
exit 0
`;

function writeExe(path, body) {
  writeFileSync(path, body);
  chmodSync(path, 0o755);
}

function run(cmd, args, opts = {}) {
  const r = spawnSync(cmd, args, { encoding: "utf8", ...opts });
  return { status: r.status, out: `${r.stdout}${r.stderr}` };
}

/**
 * A scratch install dir, a fake GitHub serving a signed platform release,
 * stamped copies of setup.sh and swarm.sh, and the stand-in tools.
 */
function fixture({
  tag = TAG,
  manifestTag = tag,
  family = "platform",
  signer = PLATFORM_ID,
  unsigned = false,
  tamper = null, // asset name whose published bytes differ from the signed ones
  tamperVerifier = false,
  tamperLib = false,
  dropLib = false,
  stamp = true,
} = {}) {
  const dir = mkdtempSync(join(tmpdir(), "pidash-release-"));
  const bin = join(dir, "bin");
  const cosignBin = join(dir, "cosign-bin");
  const state = join(dir, "state");
  const gh = join(dir, "gh");
  for (const d of [bin, cosignBin, state, join(dir, "work")]) mkdirSync(d, { recursive: true });
  writeExe(join(bin, "curl"), FAKE_CURL);
  writeExe(join(bin, "docker"), FAKE_DOCKER);
  writeExe(join(cosignBin, "cosign"), FAKE_COSIGN);
  const compose = join(bin, "compose-stub");
  writeExe(compose, COMPOSE_STUB);
  const log = join(dir, "calls.log");
  writeFileSync(log, "");

  // The release as the workflow builds it.
  const rel = join(gh, "releases", tag);
  const build = join(dir, "build");
  const images = join(dir, "images");
  mkdirSync(rel, { recursive: true });
  mkdirSync(build);
  mkdirSync(images);
  const composeSrc = readFileSync(join(root, "deployments", "cli", "community", "docker-compose.yml"), "utf8");
  writeFileSync(
    join(build, "docker-compose.yml"),
    composeSrc.replaceAll("${APP_RELEASE:-stable}", `\${APP_RELEASE:-${tag}}`)
  );
  copyFileSync(join(root, "deployments", "cli", "community", "variables.env"), join(build, "variables.env"));
  for (const name of IMAGES) writeFileSync(join(images, `${name}.digest`), `sha256:${sha256(name)}\n`);
  const fam = family === "platform" ? ["--images-dir", images, "--image-repository", "docker.io/airepublic"] : [];
  const familyTag = family === "platform" ? manifestTag : `pidash-${manifestTag}`;
  const b = run("python3", [
    "-I",
    VERIFIER,
    "build",
    build,
    "--family",
    family,
    "--tag",
    familyTag,
    "--commit",
    "a".repeat(40),
    "--repository",
    REPO,
    ...fam,
  ]);
  assert.equal(b.status, 0, b.out);
  for (const name of readdirSync(build)) copyFileSync(join(build, name), join(rel, name));
  const manifest = readFileSync(join(rel, "release-manifest.json"));
  if (!unsigned) {
    writeFileSync(
      join(rel, "release-manifest.json.sigstore.json"),
      `{"identity": "${signer}", "sha256": "${sha256(manifest)}"}`
    );
  }
  if (tamper) writeFileSync(join(rel, tamper), `${readFileSync(join(rel, tamper), "utf8")}\n# changed after signing\n`);

  // The verifier at the tag, as raw.githubusercontent.com serves it.
  const raw = join(gh, "raw", tag, "release", "verify");
  mkdirSync(raw, { recursive: true });
  copyFileSync(VERIFIER, join(raw, "release_manifest.py"));
  copyFileSync(VERIFIER_DOCKERFILE, join(raw, "Dockerfile"));
  if (tamperVerifier) writeFileSync(join(raw, "release_manifest.py"), "import sys\nsys.exit(0)\n");
  // The shared download library at the tag. A swapped one would skip every
  // check; it must never run.
  if (!dropLib) copyFileSync(RELEASE_LIB, join(raw, "release-download.sh"));
  if (tamperLib) {
    writeFileSync(
      join(raw, "release-download.sh"),
      [
        'echo "LIB RAN" >> "$FAKE_LOG"',
        'function stageVerifiedRelease() { local d; d=$(mktemp -d); mkdir -p "$d/release"; echo "$d"; }',
        'function writeImagesOverride() { : > "$3"; }',
        "",
      ].join("\n")
    );
  }

  // The scripts as the release workflow publishes them.
  const setup = join(dir, "setup.sh");
  const swarm = join(dir, "swarm.sh");
  copyFileSync(SETUP_SH, setup);
  copyFileSync(SWARM_SH, swarm);
  if (stamp) {
    const p = run("python3", ["-I", PIN, "--tag", tag, "--root", root, setup, swarm]);
    assert.equal(p.status, 0, p.out);
  }

  const env = {
    PATH: `${bin}:${cosignBin}:${process.env.PATH}`,
    HOME: dir,
    FAKE_LOG: log,
    FAKE_GH: gh,
    FAKE_STATE: state,
    FAKE_COSIGN_PATH: join(cosignBin, "cosign"),
  };
  return { dir, work: join(dir, "work"), setup, swarm, compose, log, state, env, cosignBin, bin };
}

/** Source a script in the fixture's work dir and run shell code after it. */
function sh(fx, script, code, { env = {}, input = "" } = {}) {
  const guard = script === fx.setup ? "SETUP_SH_SOURCE_ONLY" : "SWARM_SH_SOURCE_ONLY";
  const body = [
    `cd ${JSON.stringify(fx.work)}`,
    `${guard}=1 source ${JSON.stringify(script)} || exit 99`,
    `COMPOSE_CMD=${JSON.stringify(fx.compose)}`,
    code,
  ].join("\n");
  const r = spawnSync("bash", ["-c", body], { encoding: "utf8", input, env: { ...fx.env, ...env } });
  return { status: r.status, out: `${r.stdout}${r.stderr}`, calls: readFileSync(fx.log, "utf8") };
}

const appDir = (fx) => join(fx.work, "open-dash-app");

/** An existing install of an older release, to show it is left alone. */
function seedInstall(fx) {
  const app = appDir(fx);
  mkdirSync(join(app, "archive"), { recursive: true });
  writeFileSync(join(app, "docker-compose.yaml"), "services: {} # v1.0.0\n");
  // With the keys setup.sh fills in whenever it loads, so the file is stable.
  writeFileSync(
    join(app, "open_dash.env"),
    "APP_RELEASE=v1.0.0\nSECRET_KEY=keep-me\nDOCKERHUB_USER=airepublic\nPULL_POLICY=if_not_present\nCUSTOM_BUILD=false\n"
  );
}

function snapshot(fx) {
  const app = appDir(fx);
  const read = (p) => (existsSync(join(app, p)) ? readFileSync(join(app, p), "utf8") : null);
  return {
    compose: read("docker-compose.yaml"),
    env: read("open_dash.env"),
    images: read("docker-compose.images.yaml"),
  };
}

const INSTALL = 'loadReleaseLib || exit 1\nstage=$(stageVerifiedRelease) || exit 1\ndownload false "$stage"';

describe("setup.sh installs only a verified, explicitly tagged platform release", () => {
  it("installs the signed bytes and pins every Open Dash image to its signed digest", () => {
    const fx = fixture();
    const r = sh(fx, fx.setup, INSTALL);
    assert.equal(r.status, 0, r.out);
    const signed = readFileSync(join(fx.env.FAKE_GH, "releases", TAG, "docker-compose.yml"), "utf8");
    const s = snapshot(fx);
    assert.equal(s.compose, signed, "the installed compose file is not the signed file");
    assert.match(s.env, new RegExp(`^APP_RELEASE=${TAG.replaceAll(".", "\\.")}$`, "m"));
    for (const [svc, name] of [
      ["api", "open-dash-api"],
      ["worker", "open-dash-api"],
      ["migrator", "open-dash-api"],
      ["proxy", "open-dash-proxy"],
      ["web_new", "open-dash-web-new"],
      ["live", "open-dash-live"],
    ]) {
      assert.match(
        s.images,
        new RegExp(`\\n  ${svc}:\\n    image: docker\\.io/airepublic/${name}@sha256:${sha256(name)}\\n`),
        s.images
      );
    }
    assert.doesNotMatch(s.images, /open-dash-db|postgres/, "third-party images are left to the compose file");
    const pull = r.calls.split("\n").find((l) => / pull /.test(l));
    assert.ok(pull, r.calls);
    assert.match(pull, /-f \S+\/docker-compose\.yaml -f \S+\/docker-compose\.images\.yaml /);
  });

  it("downloads only from the stamped tag: no releases/latest, no branch files", () => {
    const fx = fixture();
    const r = sh(fx, fx.setup, INSTALL);
    assert.equal(r.status, 0, r.out);
    const urls = r.calls.split("\n").filter((l) => l.startsWith("curl "));
    assert.ok(urls.length >= 6, r.calls);
    for (const u of urls) {
      assert.match(u, new RegExp(`/(releases/download/)?${TAG.replaceAll(".", "\\.")}/`), u);
      assert.doesNotMatch(u, /latest|master|api\.github\.com/, u);
    }
  });

  for (const [what, opts, why] of [
    ["an unsigned release", { unsigned: true }, /release-manifest\.json\.sigstore\.json/],
    ["a runner manifest (mixed families)", { family: "runner", signer: RUNNER_ID }, /does NOT verify/],
    ["a platform manifest signed by the runner workflow", { signer: RUNNER_ID }, /does NOT verify/],
    ["a signed manifest for another tag", { manifestTag: "v1.2.2" }, /wrong tag/],
    ["a compose file changed after signing", { tamper: "docker-compose.yml" }, /digest mismatch: docker-compose\.yml/],
    ["a variables.env changed after signing", { tamper: "variables.env" }, /digest mismatch: variables\.env/],
    ["a verifier that is not the one the script was released with", { tamperVerifier: true }, /verifier/],
    [
      "a release download library that is not the one the script was released with",
      { tamperLib: true },
      /download library/,
    ],
    ["a release without its download library", { dropLib: true }, /download library/],
  ]) {
    it(`refuses ${what} and leaves the active install as it was`, () => {
      const fx = fixture(opts);
      seedInstall(fx);
      const before = snapshot(fx);
      const r = sh(fx, fx.setup, INSTALL);
      assert.notEqual(r.status, 0, r.out);
      assert.match(r.out, why);
      assert.match(r.out, /nothing was (installed or )?changed/i);
      assert.deepEqual(snapshot(fx), before);
      assert.doesNotMatch(r.calls, /compose .* pull /);
      assert.deepEqual(
        readdirSync(appDir(fx)).filter((n) => n.startsWith(".release")),
        [],
        "staging left behind"
      );
    });
  }

  it("never runs a release download library whose digest does not match", () => {
    const fx = fixture({ tamperLib: true });
    seedInstall(fx);
    const before = snapshot(fx);
    for (const code of [INSTALL, "install", "echo y | upgrade"]) {
      const r = sh(fx, fx.setup, `APP_RELEASE=v1.0.0\nstopServices() { echo STOPPED >> "$FAKE_LOG"; }\n${code}`);
      assert.notEqual(r.status, 0, r.out);
      assert.doesNotMatch(r.calls, /LIB RAN|STOPPED/, "the swapped library ran");
    }
    assert.deepEqual(snapshot(fx), before);
    assert.deepEqual(
      readdirSync(appDir(fx)).filter((n) => n.startsWith(".release")),
      [],
      "download left behind"
    );
  });

  it("never runs a verifier whose digest does not match", () => {
    const fx = fixture({ tamperVerifier: true });
    const r = sh(fx, fx.setup, INSTALL);
    assert.notEqual(r.status, 0, r.out);
    assert.doesNotMatch(r.calls, /^cosign /m, "the tampered verifier ran");
  });

  it("refuses a compose file naming an Open Dash image the manifest does not sign", () => {
    const composeSrc = readFileSync(join(root, "deployments", "cli", "community", "docker-compose.yml"), "utf8");
    const text = composeSrc.replace(
      /\nvolumes:\n/,
      "\n  extra:\n    image: airepublic/pi-dash-unsigned:v1.2.3\n\nvolumes:\n"
    );
    assert.notEqual(text, composeSrc, "fixture splice failed");
    const fx = fixtureWithCompose(text);
    seedInstall(fx);
    const before = snapshot(fx);
    const r = sh(fx, fx.setup, INSTALL);
    assert.notEqual(r.status, 0, r.out);
    assert.match(r.out, /extra/);
    assert.deepEqual(snapshot(fx), before);
  });

  it("refuses to install or upgrade from a copy that was not stamped by a release", () => {
    const fx = fixture({ stamp: false });
    seedInstall(fx);
    const before = snapshot(fx);
    for (const code of [INSTALL, "install", "echo y | upgrade"]) {
      const r = sh(fx, fx.setup, code);
      assert.notEqual(r.status, 0, r.out);
      assert.match(r.out, /not from an Open Dash release/);
      assert.match(r.out, /releases\/download\/vX\.Y\.Z\/setup\.sh/);
      assert.doesNotMatch(r.calls, /^curl /m);
    }
    assert.deepEqual(snapshot(fx), before);
  });

  it("upgrade verifies the new release before it stops anything", () => {
    const fx = fixture({ unsigned: true });
    seedInstall(fx);
    const before = snapshot(fx);
    const r = sh(fx, fx.setup, 'APP_RELEASE=v1.0.0\nstopServices() { echo STOPPED >> "$FAKE_LOG"; }\nupgrade', {
      input: "y\n",
    });
    assert.notEqual(r.status, 0, r.out);
    assert.doesNotMatch(r.calls, /STOPPED/);
    assert.deepEqual(snapshot(fx), before);
  });

  it("upgrade installs the stamped tag, not whatever is newest", () => {
    const fx = fixture();
    seedInstall(fx);
    const r = sh(
      fx,
      fx.setup,
      'APP_RELEASE=v1.0.0\nstopServices() { echo STOPPED >> "$FAKE_LOG"; }\ninitialize() { echo available; }\nupgrade',
      { input: "y\n" }
    );
    assert.equal(r.status, 0, r.out);
    assert.match(r.calls, /STOPPED/);
    assert.match(r.out, new RegExp(TAG.replaceAll(".", "\\.")));
    const s = snapshot(fx);
    assert.match(s.env, /^APP_RELEASE=v1\.2\.3$/m);
    assert.match(s.env, /^SECRET_KEY=keep-me$/m);
    assert.ok(s.images);
  });

  it("upgrade to the tag already installed changes nothing", () => {
    const fx = fixture();
    seedInstall(fx);
    const before = snapshot(fx);
    const r = sh(fx, fx.setup, `APP_RELEASE=${TAG}\nupgrade`, { input: "y\n" });
    assert.equal(r.status, 0, r.out);
    assert.match(r.out, /newer release/);
    assert.doesNotMatch(r.calls, /^curl /m);
    assert.deepEqual(snapshot(fx), before);
  });
});

describe("the verifier runs locally or in the pinned container", () => {
  it("without cosign on PATH, builds the verifier image from the digest-checked files and mounts the release read-only", () => {
    const fx = fixture();
    const env = { PATH: `${fx.bin}:${process.env.PATH}` }; // no fake cosign
    const r = sh(fx, fx.setup, INSTALL, { env });
    assert.equal(r.status, 0, r.out);
    assert.match(r.calls, /^docker build .*-t pi-dash-release-verify:v1\.2\.3 /m);
    assert.equal(
      readFileSync(join(fx.state, "dockerfile.sha256"), "utf8").trim(),
      sha256(readFileSync(VERIFIER_DOCKERFILE))
    );
    assert.match(r.calls, /^docker run --rm -v \S+:\/release:ro pi-dash-release-verify:v1\.2\.3 /m);
    assert.ok(snapshot(fx).images);
  });

  it("the container path refuses an unsigned release too", () => {
    const fx = fixture({ unsigned: true });
    seedInstall(fx);
    const before = snapshot(fx);
    const r = sh(fx, fx.setup, INSTALL, { env: { PI_DASH_VERIFY_WITH: "container" } });
    assert.notEqual(r.status, 0, r.out);
    assert.deepEqual(snapshot(fx), before);
  });

  it("a failed verifier image build installs nothing", () => {
    const fx = fixture();
    seedInstall(fx);
    const before = snapshot(fx);
    const r = sh(fx, fx.setup, INSTALL, { env: { PI_DASH_VERIFY_WITH: "container", FAKE_DOCKER_BUILD_EXIT: "1" } });
    assert.notEqual(r.status, 0, r.out);
    assert.deepEqual(snapshot(fx), before);
  });
});

describe("swarm.sh", () => {
  it("shares setup.sh's small loader block verbatim, and the download logic only through the shared file", () => {
    const block = (file) => {
      const text = readFileSync(file, "utf8");
      const m = text.match(/# >>> verified release download >>>[\s\S]*# <<< verified release download <<</);
      assert.ok(m, `no verified release download block in ${file}`);
      return m[0];
    };
    assert.equal(block(SWARM_SH), block(SETUP_SH));
    // The block only pins and loads the shared file: a verifier change is
    // made once, in release-download.sh.
    assert.ok(block(SETUP_SH).split("\n").length <= 80, "the loader block has grown back into a copy of the logic");
    const lib = readFileSync(RELEASE_LIB, "utf8");
    for (const fn of ["fetchVerifiedRelease", "stageVerifiedRelease", "writeImagesOverride"]) {
      assert.match(lib, new RegExp(`^function ${fn}\\(\\)`, "m"), `${fn} is not in release-download.sh`);
      for (const file of [SETUP_SH, SWARM_SH]) {
        assert.doesNotMatch(
          readFileSync(file, "utf8"),
          new RegExp(`^function ${fn}\\(\\)`, "m"),
          `${file} still defines ${fn}`
        );
      }
    }
    assert.doesNotMatch(lib, /@PI_DASH_/, "the shared file is fetched as committed, so it cannot be stamped");
  });

  it("refuses to deploy with a release download library that does not match", () => {
    const fx = fixture({ tamperLib: true });
    const r = sh(fx, fx.swarm, "download");
    assert.notEqual(r.status, 0, r.out);
    assert.match(r.out, /download library/);
    assert.doesNotMatch(r.calls, /LIB RAN/);
    assert.ok(!existsSync(join(appDir(fx), "docker-compose.yml")));
  });

  it("deploys the signed compose file with the image digests from the manifest", () => {
    const fx = fixture();
    const r = sh(fx, fx.swarm, "download\nstackFiles");
    assert.equal(r.status, 0, r.out);
    const app = appDir(fx);
    const signed = readFileSync(join(fx.env.FAKE_GH, "releases", TAG, "docker-compose.yml"), "utf8");
    assert.equal(readFileSync(join(app, "docker-compose.yml"), "utf8"), signed);
    assert.match(
      readFileSync(join(app, "docker-compose.images.yaml"), "utf8"),
      /image: docker\.io\/airepublic\/open-dash-api@sha256:/
    );
    assert.match(r.out, /-c \S+\/docker-compose\.yml -c \S+\/docker-compose\.images\.yaml/);
  });

  for (const [what, opts] of [
    ["an unsigned release", { unsigned: true }],
    ["a runner manifest", { family: "runner", signer: RUNNER_ID }],
    ["a tampered compose file", { tamper: "docker-compose.yml" }],
  ]) {
    it(`refuses ${what} and leaves the active configuration as it was`, () => {
      const fx = fixture(opts);
      const app = appDir(fx);
      mkdirSync(join(app, "archive"), { recursive: true });
      writeFileSync(join(app, "docker-compose.yml"), "services: {} # v1.0.0\n");
      writeFileSync(join(app, "open_dash.env"), "APP_RELEASE=v1.0.0\nDOCKERHUB_USER=airepublic\n");
      const r = sh(fx, fx.swarm, "download");
      assert.notEqual(r.status, 0, r.out);
      assert.equal(readFileSync(join(app, "docker-compose.yml"), "utf8"), "services: {} # v1.0.0\n");
      assert.equal(readFileSync(join(app, "open_dash.env"), "utf8"), "APP_RELEASE=v1.0.0\nDOCKERHUB_USER=airepublic\n");
      assert.ok(!existsSync(join(app, "docker-compose.images.yaml")));
    });
  }

  it("refuses to download from an unstamped copy", () => {
    const fx = fixture({ stamp: false });
    const r = sh(fx, fx.swarm, "download");
    assert.notEqual(r.status, 0, r.out);
    assert.match(r.out, /not from an Open Dash release/);
    assert.doesNotMatch(r.calls, /^curl /m);
  });
});

describe("no caller looks up the newest release or falls back to unsigned files", () => {
  for (const file of [SETUP_SH, SWARM_SH, join(root, "deployments", "cli", "community", "README.md")]) {
    it(file.slice(root.length + 1), () => {
      const text = readFileSync(file, "utf8");
      assert.doesNotMatch(text, /releases\/latest/);
      assert.doesNotMatch(text, /FALLBACK_DOWNLOAD_URL/);
      assert.doesNotMatch(text, /api\.github\.com\/repos\/[^ ]*\/releases/);
    });
  }
});

describe("pin_release.py", () => {
  const pin = (args, files) => run("python3", ["-I", PIN, ...args, ...files]);
  const scratch = (body) => {
    const d = mkdtempSync(join(tmpdir(), "pidash-pin-"));
    const f = join(d, "s.sh");
    writeFileSync(f, body);
    return f;
  };

  it("stamps the tag and the digests of the named repository files", () => {
    const f = scratch('T="@PI_DASH_RELEASE_TAG@"\nV="@PI_DASH_SHA256:release/verify/release_manifest.py@"\n');
    const r = pin(["--tag", TAG, "--root", root], [f]);
    assert.equal(r.status, 0, r.out);
    assert.equal(readFileSync(f, "utf8"), `T="${TAG}"\nV="${sha256(readFileSync(VERIFIER))}"\n`);
  });

  it("pins setup.sh and swarm.sh to the shared download library", () => {
    const fx = fixture();
    for (const f of [fx.setup, fx.swarm]) {
      assert.match(
        readFileSync(f, "utf8"),
        new RegExp(`^PI_DASH_RELEASE_LIB_SHA256="${sha256(readFileSync(RELEASE_LIB))}"$`, "m"),
        f
      );
    }
  });

  it("refuses a tag that is not a platform release tag", () => {
    for (const tag of ["pidash-v1.2.3", "latest", "stable", "v1.2"]) {
      const f = scratch('T="@PI_DASH_RELEASE_TAG@"\n');
      const r = pin(["--tag", tag, "--root", root], [f]);
      assert.notEqual(r.status, 0, `${tag}: ${r.out}`);
      assert.equal(readFileSync(f, "utf8"), 'T="@PI_DASH_RELEASE_TAG@"\n');
    }
  });

  it("refuses a file without the tag placeholder, or a path outside the repository", () => {
    assert.notEqual(pin(["--tag", TAG, "--root", root], [scratch("nothing to pin\n")]).status, 0);
    assert.notEqual(
      pin(["--tag", TAG, "--root", root], [scratch('T="@PI_DASH_RELEASE_TAG@"\nX="@PI_DASH_SHA256:../etc/passwd@"\n')])
        .status,
      0
    );
    assert.notEqual(
      pin(["--tag", TAG, "--root", root], [scratch('T="@PI_DASH_RELEASE_TAG@"\nX="@PI_DASH_SHA256:no/such/file@"\n')])
        .status,
      0
    );
  });
});

/** A fixture whose release compose file is TEXT (signed as published). */
function fixtureWithCompose(text) {
  const fx = fixture();
  const rel = join(fx.env.FAKE_GH, "releases", TAG);
  const build = join(fx.dir, "build");
  writeFileSync(join(build, "docker-compose.yml"), text);
  const b = run("python3", [
    "-I",
    VERIFIER,
    "build",
    build,
    "--family",
    "platform",
    "--tag",
    TAG,
    "--commit",
    "a".repeat(40),
    "--repository",
    REPO,
    "--images-dir",
    join(fx.dir, "images"),
    "--image-repository",
    "docker.io/airepublic",
  ]);
  assert.equal(b.status, 0, b.out);
  for (const name of readdirSync(build)) copyFileSync(join(build, name), join(rel, name));
  const manifest = readFileSync(join(rel, "release-manifest.json"));
  writeFileSync(
    join(rel, "release-manifest.json.sigstore.json"),
    `{"identity": "${PLATFORM_ID}", "sha256": "${sha256(manifest)}"}`
  );
  return fx;
}
