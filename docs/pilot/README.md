# Pi Dash private pilot: self-host guide

This guide is for the few teams invited to self-host Pi Dash before its first
public release. You install from a source commit that the maintainers pin for
you, and build every image on your own machine. Nothing here needs a
published image, tag or release.

The pilot is not the public release. The public release also needs a signed
release process, the remaining hardening work and a legal notice review, none
of which the pilot waits for. See [Known gaps](#known-gaps-versus-the-public-release).

All commands run from the root of your Pi Dash checkout unless a step says
otherwise.

## Requirements

**Server** (the machine that runs Pi Dash):

- Linux on x86_64 or arm64. A clean VM is ideal.
- Docker Engine with the Compose v2 plugin (`docker compose version` works),
  and your user can run `docker` without `sudo`.
- `git` and `curl`.
- At least 4 GB of memory available to Docker and 10 GB of free disk for
  running Pi Dash; building the images from source needs about 30 GB more
  while it runs, and 8 GB of memory makes the build much faster.
- Ports `8080` (Pi Dash) and `8090` (first-admin setup) free on the loopback
  address. Both are published on `127.0.0.1` only. To use Pi Dash from
  another machine, forward them over SSH (see [Remote access](#remote-access)).

**Runner machine** (the computer where your coding agent works; it can be
the server itself or your laptop):

- Claude Code, installed and signed in.
- A Rust toolchain (`cargo`), to build the `pidash` runner from the same
  commit. No runner release for the pilot is published.

## Install from a pinned commit

The maintainers give you a full 40-character commit id, the **pin**. Every
step below uses it, so the install is the same on every pilot machine.

1. Fetch exactly the pinned commit:

   ```bash
   PIN=<the 40-character commit id you were given>
   git init pi-dash && cd pi-dash
   git remote add origin https://github.com/The-AI-Republic/pi-dash.git
   git fetch --depth 1 origin "$PIN"
   git checkout --detach FETCH_HEAD
   ```

   Check that the pin has everything the pilot needs: the all-in-one compose
   bundle publishing the setup port on `127.0.0.1`, its Dockerfile with the
   readiness `HEALTHCHECK` and `healthcheck.sh`, and `./setup.sh` with its
   `quickstart` subcommand and the script it runs:

   ```bash
   deployments/pilot/smoke.sh --check-prereqs
   ```

   If it lists anything missing, the pin predates the pilot; ask the
   maintainers for a newer one.

2. Build the images from source. This takes a while the first time (often
   30 to 60 minutes):

   ```bash
   deployments/pilot/build-images.sh . "pilot-${PIN:0:12}"
   ```

   The images are tagged `pilot-<first 12 characters of the pin>` on this
   machine only. The script never pushes anything.

3. Start Pi Dash:

   ```bash
   deployments/pilot/quickstart.sh
   ```

   This is `./setup.sh quickstart` running the all-in-one bundle (Pi Dash
   plus its own PostgreSQL, Valkey, RabbitMQ and MinIO) with the images you
   just built. It checks the machine first, then keeps its settings and
   generated secrets in `~/.local/share/pidash/quickstart/pidash.env`
   (owner-only; never share it). It is safe to re-run at any time. Use
   `--port <port>` if 8080 is taken.

4. Wait until Pi Dash is ready. The container reports `healthy` only once the
   database answers, every migration is applied and the API serves requests:

   ```bash
   deployments/pilot/manage.sh check_readiness
   ```

   It prints `ready` when the instance can serve you. If it says `not
ready`, it names the reason (for example an unapplied migration).

5. Claim the first admin. The first admin can only be created on the setup
   listener (`127.0.0.1:8090`), with a one-time setup proof:

   ```bash
   deployments/pilot/manage.sh rotate_setup_proof
   ```

   Run it in an interactive terminal: the proof is shown once and never
   written to a log. Then open <http://localhost:8090/god-mode/>, enter the
   proof and your admin details. A new proof replaces any earlier one; the
   proof is used up by a successful claim.

6. Sign in at <http://localhost:8080> and follow the setup checklist: create
   your workspace and first project, connect a runner (next section), and run
   the sample ticket.

## Connect a runner

On the runner machine, build the runner from the same pin:

```bash
git init pi-dash && cd pi-dash
git remote add origin https://github.com/The-AI-Republic/pi-dash.git
git fetch --depth 1 origin "$PIN" && git checkout --detach FETCH_HEAD
cargo build --release --locked -p pidash
./target/release/pidash auth login --url http://localhost:8080
```

Approve the device code in the browser (type the code the terminal shows),
then let the login register this machine as a runner and pick Claude Code as
its agent. `pidash doctor` shows whether the runner is ready to take work. If
the runner machine is not the server, forward port 8080 first (see
[Remote access](#remote-access)).

Then start the **sample ticket** from the setup checklist. The agent writes
one file, `hello-pidash.txt`, in the runner's working directory; the runner
checks it, and when the check passes the ticket moves to Done on its own.

## Check your install: the smoke test

`deployments/pilot/smoke.sh` runs everything above on the server and checks
each step, timing it. It needs the same pin:

```bash
deployments/pilot/smoke.sh --commit "$PIN" --dry-run   # show the plan; runs nothing
deployments/pilot/smoke.sh --commit "$PIN"             # the real run
```

It builds, starts, waits for readiness, and checks that the public listener
refuses the first-admin sign-up, that the setup listener answers on loopback,
that the setup proof is never printed into a pipe, and that telemetry is off.
For the steps a person does (first admin, checklist, runner, sample ticket)
it prints what to do and waits until the instance shows they are done.
Finally it rehearses a backup and restore and checks the instance comes back
with the same admin. The rehearsal stops the instance and replaces every
volume, so run the full smoke test before your team starts using the
instance; on an instance in use, leave `backup_restore` out of `--only`.
Results, with timings, go to
`~/.local/state/pidash/pilot-smoke/<time>/summary.md` (under
`$XDG_STATE_HOME` when it is set), outside your checkout; `--results <dir>`
puts them elsewhere. If the rehearsal fails, the backup it kept there holds
your secrets: delete it when you are done.

Exit codes: `0` everything passed, `1` a step failed, `2` some steps were
skipped (`--no-operator` skips the person-driven steps; that is not a pass).
To run it on a fresh clone in an empty directory, add `--fresh-clone <dir>`.
See `deployments/pilot/smoke.sh --help` for every option.

## Upgrade by moving the pin

When the maintainers give you a new pin, back up first (next section), then:

```bash
NEW_PIN=<new 40-character commit id>
git fetch --depth 1 origin "$NEW_PIN"
git checkout --detach FETCH_HEAD
deployments/pilot/build-images.sh . "pilot-${NEW_PIN:0:12}"
deployments/pilot/quickstart.sh
deployments/pilot/manage.sh check_readiness
```

`quickstart.sh` keeps your settings, secrets and data and switches the
containers to the new images; migrations run on start. The smoke test can
check the upgrade without touching your data:

```bash
deployments/pilot/smoke.sh --commit "$NEW_PIN" --only preflight,checkout,build,quickstart,readiness
```

Rebuild the runner from the new pin as well. To go back, restore the backup
you took and check out the old pin.

## Backup and restore

Your data lives in Docker volumes of the compose project `pidash-quickstart`
(database, uploads, cache, queue, logs). Your secrets live in `pidash.env`.
They belong together: data restored without its `pidash.env` cannot be
opened.

Back up (Pi Dash is stopped while the copy is made):

```bash
docker compose -p pidash-quickstart stop
deployments/pilot/volumes.sh backup ~/pidash-backup-$(date +%F)
deployments/pilot/quickstart.sh
```

The backup directory holds one archive per volume plus a copy of
`pidash.env`, owner-only. Keep it private and somewhere other than the
server.

Restore (on the same server or a new one with the same pin checked out and
built):

```bash
docker compose -p pidash-quickstart stop     # skip on a new server
deployments/pilot/volumes.sh restore ~/pidash-backup-<date>
deployments/pilot/quickstart.sh
```

Restore replaces the current contents of every volume with the backup.

## Telemetry

Telemetry is **off** unless an instance admin turns it on (pins that carry
the telemetry opt-in change; on older code the first-admin form starts with
it on, and the smoke test's `telemetry` step fails). You can opt in
when you create the first admin, or later in the instance admin settings,
and opt out again the same way. When it is on, the instance shares anonymous
counts (that it is installed, and whether the sample ticket ran); no issue
content, names or e-mail addresses. Leaving it off changes nothing in how
Pi Dash works. The smoke test checks that a fresh install starts with
telemetry off.

## Remote access

Pi Dash and the setup listener only listen on the server's `127.0.0.1`. From
your laptop, forward both ports:

```bash
ssh -L 8080:127.0.0.1:8080 -L 8090:127.0.0.1:8090 <user>@<server>
```

then open <http://localhost:8080> (and <http://localhost:8090/god-mode/> for
the first admin) on your laptop. A runner on your laptop uses the same
forward: `pidash auth login --url http://localhost:8080`.

## Report a problem

Open a GitHub issue with the **Pilot feedback** template:
<https://github.com/The-AI-Republic/pi-dash/issues/new?template=pilot-feedback.yaml>.
Include your pin, the step that went wrong and, if you ran it, the smoke
test's `summary.md`. Never paste `pidash.env`, a setup proof, tokens or
`docker compose logs` output you have not read: logs can carry signed URLs.

Report security problems privately as described in
[SECURITY.md](../../SECURITY.md), not in a public issue.

## Uninstall

```bash
docker compose -p pidash-quickstart down       # stops and removes containers; keeps your data
```

To delete the data as well, back it up if you might want it, then remove the
volumes (`docker volume ls --filter label=com.docker.compose.project=pidash-quickstart`
lists them) and `~/.local/share/pidash/quickstart`. This cannot be undone.

## Known gaps versus the public release

- **Build from source only.** No signed or published images, runner releases
  or release notes exist for the pilot; you build both from the pin.
- **No signed release or publication gate yet.** The process that signs and
  publishes releases is still being built.
- **Hardening still in progress.** Some hardening work planned for the public
  release, and a legal notice review, are not done yet.
- **HTTP on loopback only.** The pilot runs plain HTTP behind SSH forwards.
  Serving Pi Dash on a public domain over HTTPS is not covered here.
- **No automatic upgrade path.** You upgrade by moving the pin; there are no
  release channels or upgrade notices.
- **Checked on Linux with Docker only.** The wider hardware and OS matrix and
  the Codex runner smoke run that gate the public release have not run.
