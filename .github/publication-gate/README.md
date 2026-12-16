# Publication gate

Nothing reaches the public repository or a public registry without passing
this gate. It covers release tags, GitHub Releases, runner archives and
installers, the self-host assets and the Docker images.

## The flow

1. **Stage.** A release starts from `workflow_dispatch` on `Release`
   (runner) or `Branch Build CE` (platform), with the full SHA of a commit
   that is already on `main`. Code reaches `main` only through reviewed pull
   requests, so the candidate is always built from a gated ref. The run
   must itself be started from `main` (`refs/heads/main`): its first step
   refuses any other ref, because `workflow_dispatch` runs the workflow file
   from the chosen ref and a branch's copy could drop these checks. It also
   refuses a SHA that is not on `main` and a tag that already exists.
2. **Build.** Every artifact is built from that SHA. Docker images are built
   into OCI archives; nothing is pushed.
3. **Finish.** Every transformation happens before the scan: the install
   wrappers are pinned to the release, `docker-compose.yml` is pinned to the
   image tag, and the release title and notes are written to files.
   `gate.py build-manifest` records the SHA-256 of every file and prints the
   manifest digest, which the scan job checks. A symlink or other non-regular
   file in the candidate is refused, since it could point outside it.
4. **Scan and test.** The `publication-scan` job checks the manifest, runs a
   self-test that plants a synthetic leak and fails unless the scanner
   rejects it, then scans the candidate (opening archives, compressed blobs
   and image layers) and the source tree of the SHA. It looks for credential
   shapes and for every marker in the `PUBLICATION_DENYLIST` secret, in
   UTF-8 and as UTF-16 text (markers also as UTF-32), since Windows binaries
   keep their strings as UTF-16. The self-test plants both forms. The
   runner workflow also runs the Linux binary and checks its version and
   checksums. The job's output is the digest of the approved manifest.
5. **Publish.** The `publish` job runs in the `release-publisher`
   environment, after a required reviewer approves it. It refuses to run
   unless the downloaded candidate matches the approved manifest digest file
   for file, then checks that the live tag ruleset still enforces the gate,
   then creates the release tag at the scanned SHA and publishes exactly the
   scanned files and image digests. A runner release gets two tags at that
   SHA, `opendash-vX.Y.Z` and the legacy `pidash-vX.Y.Z`: the shared assets
   are scanned once, and each tag's own wrappers and manifest are scanned
   with them (`docs/wiki/15-releasing.md`). Images get their version tag first and
   `:stable` / `:latest` last. Its `if:` requires the scan job's success and
   never uses `always()`.

The gate itself (`gate.py` and `allowlist.txt`) always comes from the
commit the run was dispatched on, which the first step requires to be on
`main`: every job that runs it checks out `${{ github.sha }}` into `gate/`
and runs it from there with `python3 -I`. The staged SHA is used only for
the build and the source tree that is scanned, so releasing an older `main`
commit still runs the current scanner, allowlist and ruleset check.

No workflow starts on a tag push, a ref creation or a release event, so
creating a release tag, by the publisher or anyone else, publishes nothing.

## What enforces it

| Promise                                                 | Enforced by                                                                                                                                                                                                    |
| ------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Ordinary identities cannot create, move or delete a tag | The tag ruleset in `ruleset.json` (every tag, `~ALL`), whose only bypass actor is the publisher GitHub App                                                                                                     |
| Publish credentials exist only in the publisher         | Registry, cloud and App credentials are secrets of the `release-publisher` environment; no repository-level publish secrets                                                                                    |
| An unscanned ref or artifact cannot be published        | The publisher needs the scan job and verifies the approved manifest digest before any publishing step                                                                                                          |
| Workflows cannot drift from the above                   | `gate.py check-policy`, run on every pull request by `publication-gate.yml`: the base branch's checker, checked out into its own directory and run with `python -I`, with no pull request code run in that job |
| The checker and workflows cannot be changed quietly     | `CODEOWNERS` covers this directory, every workflow and the image build action                                                                                                                                  |

`gate.py check-policy` checks every workflow. It fails a pull request that
adds a tag, release, `pull_request_target` or `workflow_run` trigger, reads
a publish secret (or the whole `secrets` context) outside the publisher,
grants publishing write scopes outside it, runs a publishing action or
command (`git push`, `gh release`, `gh api .../releases`, `skopeo copy`,
`docker push`, `docker buildx --push`, `oras push`, `aws s3`, ...) outside
it, uses a protected environment outside `release.yml` and
`build-branch.yml`, or weakens the ruleset. The policy job passes
`--base-root base`, so the ruleset is read from the base branch and the
pull request's `ruleset.json` may only tighten it: no dropped or changed
rule, no extra tag exclusion and no bypass actor the base does not have. In those two workflows it also
requires third-party actions pinned to a commit SHA, keeps `inputs`, `env`
and event expressions out of `run` scripts, and checks that the publisher
runs nothing but checkout and download before `verify-manifest
--expect-digest`, that this step has no `if:` or `continue-on-error`, and
that no secret sits in the publisher's job-level `env`. Every gate step in those
workflows must run the checker from the `gate/` checkout of `${{ github.sha }}`. Other workflows may keep their own test secrets and write
non-publishing scopes (checks, pull request comments, code scanning).

The publisher also holds `id-token: write`, which it uses only to sign the
scanned `release-manifest.json` with Sigstore (one per tag for a runner
release). The signature bundle is the one file it adds after the scan; it verifies that bundle with
`release/verify/release_manifest.py` before it creates the tag
(`release/verify/README.md`).

## One-time setup (repository admin)

These are repository settings, not code, so this change does not apply them.
Until they are in place, the publisher job fails closed: it has no
credentials and the live ruleset check fails.

1. **Publisher GitHub App** (runner releases do not use it: since
   2026-12-16 `release.yml` publishes with the workflow's own token, with
   `contents: write` held only by the `publish` job in the protected
   `release-publisher` environment, after the scan and `verify-manifest`;
   `build-branch.yml` still expects the App). Create an App owned by the organization with
   repository permissions _Contents: read and write_ and _Administration:
   read_ (to read the ruleset), install it on this repository only, and note
   its App ID.
2. **Environments.**
   - `release-publisher`: required reviewers (the release owners), _Prevent
     self-review_ on, deployment branches limited to `main` (_Selected
     branches and tags_, one rule for the branch `main`, so only runs whose
     ref is `refs/heads/main` can deploy). Variable
     `PUBLISHER_APP_ID`; secrets `PUBLISHER_APP_PRIVATE_KEY`,
     `DOCKERHUB_USERNAME`, `DOCKERHUB_TOKEN`, `AWS_ACCESS_KEY_ID`,
     `AWS_SECRET_ACCESS_KEY`.
   - `publication-scan`: deployment branches limited to `main`, the same
     way. Secret
     `PUBLICATION_DENYLIST`: base64 of a text file with one literal marker per
     line (names and strings that must never appear in public output). The
     list stays out of this repository so the markers stay private. The scan
     refuses to run with an empty list.
3. **Retire the old credentials.** Delete the repository-level secrets
   `DOCKERHUB_USERNAME`, `DOCKERHUB_TOKEN`, `AWS_ACCESS_KEY_ID` and
   `AWS_SECRET_ACCESS_KEY`, and rotate the Docker Hub token and AWS key that
   they held, since earlier workflows exposed them to any job.
4. **Tag ruleset.** Substitute the App ID and create the ruleset:

   ```bash
   sed "s/\"PUBLISHER_APP_ID\"/<app-id>/" .github/publication-gate/ruleset.json \
     | gh api -X POST repos/The-AI-Republic/pi-dash/rulesets --input -
   ```

   The ruleset covers every tag (`~ALL`), not only the release shapes, so a
   new tag shape cannot slip past it. Then confirm an ordinary push is
   refused:
   `git push origin <any-sha>:refs/tags/v0.0.0-gate-check` must fail.

5. **Make the checks required** on `main` (`publication gate policy` and
   `publication gate tests`), and turn on _Require review from Code Owners_
   so the `CODEOWNERS` entries for the gate and the workflows apply.
6. **Default workflow permissions**: _Read repository contents_ (Settings →
   Actions → General), since workflows other than the publishing ones need
   not declare top-level permissions.

## Scanner allowlist

No path is skipped. Every file, archive member and image layer gets every
generic credential rule and the denylist, whatever its path: installed
package trees (`node_modules`, `site-packages`, `dist-packages`), `.cargo`,
web bundles under `usr/share/nginx/html` and application code alike.

When a known, harmless match (a package's test fixture, say) blocks a
release, `allowlist.txt` can let that one file through. Each line names one
generic rule and either the SHA-256 of the exact content that matched or the
exact scanned path, with a reason in a comment above it:

```text
# pkg 1.2.3 ships a throwaway test key in its fixtures
private-key sha256:<64 hex digits of the file's content>
```

Path patterns, a `*` rule and denylist entries are refused. A digest entry
is the one to use for image layers, whose paths include the layer digest;
it stops matching as soon as the file changes. Prefer fixing the file;
never allowlist a real credential.

A finding names the rule, the path and the line. A denylist finding gives
only the marker's position in the private list (`marker #3`), never a hash
of it. File and archive member paths are checked against the denylist too.
A blob the scanner cannot open (zstd, lz4, 7z, rar, ...) or a corrupt one is
reported as `unreadable`, never passed as clean. An MSI installer or a
cabinet keeps its files compressed, so the scanner has 7-Zip (`7zz` or `7z`,
preinstalled on the GitHub Ubuntu runners) extract it and scans every file
inside; without 7-Zip, or if 7-Zip cannot open it, the file is `unreadable`.

## Bootstrap

The `publication gate policy` check runs the checker from the base branch
and never the pull request's own; when the base branch has no checker it
fails. So the pull request that first adds the gate cannot pass that check:
a release owner runs `check-policy` and the gate tests on it by hand, merges
it with code-owner review, and only then makes the check required (step 5).

## Recovering from a partial publish

The publisher creates the tag before it pushes images or creates the
release, and tags are never moved. If a later step fails, re-running the
publisher fails at tag creation because the tag exists. Do not delete or
move the tag. Fix the cause and release the next version; that version is
burned. If the images and release for it are already complete apart from
the failed step, a release owner may finish that one step by hand from the
approved candidate artifact (the files `verify-manifest` accepted), never
from a rebuild.

Before the first release, confirm the `release-publisher` environment
limits deployments to `main` and requires reviewers: `workflow_dispatch`
runs the workflow file from the chosen ref, so those settings, which
`check-policy` cannot see, are what keep a branch's edited workflow away
from the publisher's credentials.

## Maintainer pre-push scanner

The gate guards releases. Pull request branches and their commits are
public as soon as they are pushed, so a maintainer who also works with
private material can have `prepush.py` check every push first. It refuses a
push when anything the push would publish holds a credential shape or a
marker from the private denylist:

- every new commit, not only the tip: a leak added in one commit and
  deleted in the next is still in the history, and still refused;
- commit messages and author and committer identities;
- path names in every new tree, so a rename to a leaky name is caught even
  when the file's content is already public;
- every new file, with the same content scanner as the release scan:
  archives, compressed data and image layers (Docker and OCI) are opened,
  and UTF-16 text is matched;
- annotated tags (name, message, tagger) and the name of every pushed ref.

Objects the remote already has are not scanned again. What it has is asked
of the remote itself (`git ls-remote` on the push URL, the same refs
`git push` negotiates with), not read from your remote-tracking refs, which
still name commits that someone else has since force-pushed away. If the
remote cannot be listed, only the old value of each pushed ref counts, and
the rest of the history is scanned (a few minutes for this repository). A
blob the scanner cannot open is refused, as in the release scan.

Turn it on in your clone (contributors who do not are unaffected; the
husky hook in `.husky/pre-push` exits at once for them):

```bash
git config publication-gate.prePush true
# One marker per line, kept outside the repository.
git config publication-gate.denylistFile ~/.config/pi-dash/denylist.txt
```

Until you do, nothing scans your branch pushes: the server-side gate above
guards tags and release artifacts only, not branches.

The hook runs only through husky: `pnpm install` sets
`core.hooksPath` to `.husky/_`, and `HUSKY=0` in the environment skips
every hook. Without that the setting above does nothing; check that
`git config core.hooksPath` prints `.husky/_`.

The hook does not run the scanner in your working tree, which a checked-out
contributor branch could have edited into a no-op. It extracts
`.github/publication-gate/` (scanner, gate and allowlist) from a trusted
ref, `refs/remotes/origin/main` by default, and runs that copy. Point it
elsewhere with `git config publication-gate.trustedRef <ref>`; if the ref
holds no scanner, the push is refused. The hook file itself is still read
from the working tree, so a branch that edits `.husky/pre-push` changes
what runs: review such edits before you check the branch out, or call the
same commands from a hook kept outside the repository.

The denylist can also come from `--denylist-file` or from
`PUBLICATION_DENYLIST` (base64, the same form as the CI secret). Without one
the scanner refuses the push rather than run with credential rules alone.
It runs a self-test first (the gate's, plus leaks planted in a commit, a tag
and a tree entry name), so a scanner that stopped matching refuses too, and
so does any error while scanning.

To check before you push (this runs the copy in your checkout):

```bash
python3 -I .github/publication-gate/prepush.py --ref HEAD:refs/heads/my-branch origin
```

A finding names the rule and the object (`blob 1a2b3c4d5e6f`, `commit …`,
`tag …`, `a name in tree …`); a denylist finding hides the path, as in CI.
`git log --all --find-object=<id>` shows where a blob or tree came in. Fix
it by rewriting the unpushed history (an interactive rebase or a fresh
branch): a commit that deletes the leak does not unpublish it.
`git push --no-verify` skips the hook; do not use it for public remotes.

## History and artifact inventory

The gate covers what a release will publish. `inventory.py` runs the same
scanner over what is already public, and `INVENTORY.md` records the result
and a disposition for each finding:

```bash
python3 -I .github/publication-gate/inventory.py tree          # tracked tree
python3 -I .github/publication-gate/inventory.py history       # every blob on every local ref
python3 -I .github/publication-gate/inventory.py design-docs   # .ai_design/ dispositions
```

Both scans take `--denylist-env PUBLICATION_DENYLIST` to add the private
markers. `test_inventory.py` fails when a file under `.ai_design/` has no
row in `INVENTORY.md`, so a new design doc is public only once someone
marks it `keep` there; design docs belong in the private repository by
default.

## Running it locally

```bash
python3 -m pip install pyyaml
python3 -m unittest discover -s .github/publication-gate/tests
python3 .github/publication-gate/gate.py check-policy
python3 .github/publication-gate/gate.py scan <dir-or-file>...
```
