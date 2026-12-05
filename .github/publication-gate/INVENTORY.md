<!-- Copyright (c) 2023-present Pi Dash Software, Inc. and contributors -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# History and artifact inventory

A one-time review of everything this repository has already made public,
run before the project is promoted. The scanner is the publication gate's
(`gate.py`); `inventory.py` applies it to history and to the tracked tree.
Findings name a rule and a location, never a value.

Inventory taken 2026-12-02 against `main` at `8c0f42ee1`.

**Scope of this pass.** Every scan below used the gate's generic credential
rules. The private denylist (`PUBLICATION_DENYLIST`) is held by the release
owners and was not available to this pass. Re-running each scan with
`--denylist-env PUBLICATION_DENYLIST` is open; record its result here.

## Reachable history

`inventory.py history` over every branch, tag and pull request head fetched
from the public remote on 2026-12-02 (265 branches, 47 tags, 3,577 pull
request heads): 54,298 distinct blobs, every one scanned, archives and
compressed blobs opened. The counts are this pass's record; rerunning
`inventory.py history` after fetching the same refs reproduces the scan.
Since this pass the tool also scans blobs a ref points at directly, applies
only digest allowlist entries to history, and refuses a shallow clone.

Result: no findings.

**Disposition:** clean under the generic rules; no history rewrite needed.
Pull request heads cannot be deleted from GitHub, so any later finding in
history is handled by rotating the credential, not by rewriting.

## Public refs

The 265 branches, 47 tags and 3,577 pull request heads above are all covered
by the history scan. Branch and tag names, and the release notes and titles
of all 48 GitHub releases, were exported as text and scanned with `gate.py
scan` during this pass: clean. `inventory.py` does not repeat these scans,
nor scan commit messages.

Four public branches carry the cloud edition's internal project key in
their names (three have open pull requests from September 2026, one was
closed in May 2026). Their content passed the scan.

**Disposition:** clean. New tags are now limited to the publisher by the
tag ruleset (README, "What enforces it"). Deleting the four branches named
above, and other stale branches, is left to the repository owners.

## Releases

All 48 GitHub releases (`v0.1.0` through `pidash-v0.1.37`, 937 assets,
about 9.5 GB) were downloaded and scanned with `gate.py scan`, which opens
the runner archives, zips and installers. Windows MSI installers were opened
with 7-Zip.

Result: no findings. All 48 releases scanned clean; the 43 MSI installers
(one per release from `pidash-v0.1.4-rc.1` on) were opened and every file
inside them scanned clean.

**Disposition:** clean under the generic rules; nothing to withdraw. Future
releases go through the gate.

## Images

Docker Hub lists six public images under `airepublic/` (`pi-dash-backend`,
`-frontend`, `-space`, `-admin`, `-live`, `-proxy`), each with tags `main`
and `main-a99e736`, which point at the same digest. Every layer and config
blob of each (linux/amd64) was pulled from the registry and scanned.
`pi-dash-web-new` and `pi-dash-aio-community` have no published tags.

Result: five images clean. `pi-dash-backend` has two `aws-access-key`
matches, both in botocore's bundled API examples
(`botocore/data/iam/2010-05-08/examples-1.json`,
`botocore/data/sts/2011-06-15/examples-1.json`).

**Disposition:** not credentials. They are AWS's documented placeholder keys
(each ends in `EXAMPLE`), shipped by the botocore package. The next platform
release will match them too; allow those two files by content digest in
`allowlist.txt` when that release is staged, since the digest depends on the
botocore version built.

## Design docs

Every file under `.ai_design/` was read for private implementation detail.

- **keep**: public as is. "No private detail", or (N) the doc names the
  cloud edition, its overlay directories or the private repository only.
  Public code, workflows and the frozen Django tree already name these, so
  the names alone disclose nothing new.
- **redacted** (R): private source paths with line numbers, private commit
  hashes, private issue keys and deployment details (secret-store paths,
  compose files) were replaced by neutral wording. The design text stays.
  `inventory.py design-docs` fails when a kept or redacted doc still carries
  a private issue key, a source line in the cloud overlay or a named
  secret-store parameter.
- **removed**: moved out of the public tree. None in this pass.

The full documents, before redaction, remain in public history, which the
history scan covers.

New design docs default to the private repository. `test_inventory.py`
fails for any file under `.ai_design/` without a row below, so a doc is
public only once it is reviewed and marked `keep` here.

**Disposition:** 22 docs redacted, 155 kept, none removed.

| Path                                                                                       | Disposition | Reason                           |
| ------------------------------------------------------------------------------------------ | ----------- | -------------------------------- |
| `.ai_design/agent_naming_convention/design.md`                                             | redacted    | Private internals removed (R)    |
| `.ai_design/agent_naming_convention/p1_cleanup.sql`                                        | keep        | No private detail                |
| `.ai_design/agent_naming_convention/p1_data_check.sql`                                     | keep        | No private detail                |
| `.ai_design/built_engine_as_runner/design.md`                                              | redacted    | Private internals removed (R)    |
| `.ai_design/create_review_state/design.md`                                                 | keep        | No private detail                |
| `.ai_design/create_review_state/tasks.md`                                                  | keep        | No private detail                |
| `.ai_design/create_test_state/design.md`                                                   | keep        | No private detail                |
| `.ai_design/create_test_state/tasks.md`                                                    | keep        | No private detail                |
| `.ai_design/dedicated_runner_assignment/design.md`                                         | redacted    | Private internals removed (R)    |
| `.ai_design/desktop_unified_signin/design.md`                                              | redacted    | Private internals removed (R)    |
| `.ai_design/dev_machine_run_queue/README.md`                                               | redacted    | Private internals removed (R)    |
| `.ai_design/dev_machine_run_queue/design.md`                                               | redacted    | Private internals removed (R)    |
| `.ai_design/dev_machine_run_queue/implementation.md`                                       | redacted    | Private internals removed (R)    |
| `.ai_design/dev_machine_run_queue/review.md`                                               | redacted    | Private internals removed (R)    |
| `.ai_design/dev_machine_run_queue/tasks.md`                                                | redacted    | Private internals removed (R)    |
| `.ai_design/engine_shared_app_server/spikes.md`                                            | keep        | No private detail                |
| `.ai_design/git_support_generalization/design.md`                                          | keep        | No private detail                |
| `.ai_design/git_support_generalization/tasks.md`                                           | keep        | No private detail                |
| `.ai_design/github_deep_integration/design.md`                                             | keep        | No private detail                |
| `.ai_design/github_pr_issue_link/design.md`                                                | keep        | No private detail                |
| `.ai_design/github_sync/design.md`                                                         | keep        | No private detail                |
| `.ai_design/github_sync/tasks.md`                                                          | keep        | No private detail                |
| `.ai_design/implement_runner/github-runner-architecture.md`                                | keep        | No private detail                |
| `.ai_design/implement_runner/implementation-tasks.md`                                      | keep        | No private detail                |
| `.ai_design/implement_runner/observability.md`                                             | keep        | No private detail                |
| `.ai_design/implement_runner/operator-guide.md`                                            | keep        | No private detail                |
| `.ai_design/implement_runner/runner-design.md`                                             | keep        | No private detail                |
| `.ai_design/implement_runner/tui-design.md`                                                | keep        | No private detail                |
| `.ai_design/implement_runner/user-guide.md`                                                | keep        | No private detail                |
| `.ai_design/inhouse_runner/design.md`                                                      | keep        | Names the cloud edition only (N) |
| `.ai_design/integrate_ai_agent/01-overview.md`                                             | redacted    | Private internals removed (R)    |
| `.ai_design/integrate_ai_agent/02-backend.md`                                              | redacted    | Private internals removed (R)    |
| `.ai_design/integrate_ai_agent/03-frontend.md`                                             | keep        | No private detail                |
| `.ai_design/integrate_ai_agent/04-cloud.md`                                                | redacted    | Private internals removed (R)    |
| `.ai_design/integrate_ai_agent/05-rollout.md`                                              | redacted    | Private internals removed (R)    |
| `.ai_design/integrate_ai_agent/06-chat-ui-refactor.md`                                     | keep        | No private detail                |
| `.ai_design/integrate_ai_agent/README.md`                                                  | keep        | No private detail                |
| `.ai_design/issue_run_improve/design.md`                                                   | keep        | No private detail                |
| `.ai_design/issue_runner/design.md`                                                        | keep        | No private detail                |
| `.ai_design/issue_ticking_system/design.md`                                                | keep        | No private detail                |
| `.ai_design/issue_ticking_system/tasks.md`                                                 | keep        | No private detail                |
| `.ai_design/lean_agent_workflow/design.md`                                                 | keep        | No private detail                |
| `.ai_design/loop_project_management/design.md`                                             | redacted    | Private internals removed (R)    |
| `.ai_design/loop_project_management/tasks.md`                                              | keep        | No private detail                |
| `.ai_design/make_chat_issue_parallel_working/design.md`                                    | keep        | No private detail                |
| `.ai_design/make_chat_issue_parallel_working/tasks.md`                                     | keep        | No private detail                |
| `.ai_design/make_e2e_ready/implementation-plan.md`                                         | keep        | No private detail                |
| `.ai_design/managed_runner/design.md`                                                      | redacted    | Private internals removed (R)    |
| `.ai_design/move_to_https/daemon_module.md`                                                | keep        | No private detail                |
| `.ai_design/move_to_https/design.md`                                                       | keep        | No private detail                |
| `.ai_design/move_to_https/tasks.md`                                                        | keep        | No private detail                |
| `.ai_design/n_runners_in_same_machine/decisions.md`                                        | keep        | No private detail                |
| `.ai_design/n_runners_in_same_machine/design.md`                                           | keep        | No private detail                |
| `.ai_design/n_runners_in_same_machine/implementation-plan.md`                              | keep        | No private detail                |
| `.ai_design/n_runners_in_same_machine/new_pod_project_relationship/decisions.md`           | keep        | No private detail                |
| `.ai_design/n_runners_in_same_machine/new_pod_project_relationship/design.md`              | keep        | No private detail                |
| `.ai_design/n_runners_in_same_machine/new_pod_project_relationship/tasks.md`               | keep        | No private detail                |
| `.ai_design/n_runners_in_same_machine/tasks.md`                                            | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/design.md`                                         | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/api-client-contracts.md`                    | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/cloud-oracle.md`                            | redacted    | Private internals removed (R)    |
| `.ai_design/new_frontend_implementation/parity/coverage-audit.md`                          | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/inventory/admin.md`                         | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/inventory/agents.md`                        | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/inventory/analytics.md`                     | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/inventory/archives.md`                      | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/inventory/auth.md`                          | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/inventory/cloud.md`                         | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/inventory/comments.md`                      | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/inventory/cycles.md`                        | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/inventory/desktop.md`                       | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/inventory/drafts.md`                        | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/inventory/estimates.md`                     | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/inventory/exports.md`                       | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/inventory/intake.md`                        | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/inventory/issues.md`                        | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/inventory/modules.md`                       | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/inventory/notifications.md`                 | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/inventory/pages.md`                         | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/inventory/profile.md`                       | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/inventory/project-settings.md`              | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/inventory/runners.md`                       | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/inventory/shell.md`                         | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/inventory/space.md`                         | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/inventory/stickies.md`                      | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/inventory/views.md`                         | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/inventory/workspace-settings.md`            | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/specs/admin.md`                             | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/specs/agents.md`                            | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/specs/analytics.md`                         | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/specs/archives.md`                          | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/specs/auth-invitations-onboarding-start.md` | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/specs/auth.md`                              | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/specs/cloud.md`                             | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/specs/comments.md`                          | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/specs/cycles.md`                            | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/specs/desktop.md`                           | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/specs/drafts.md`                            | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/specs/estimates.md`                         | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/specs/exports.md`                           | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/specs/f06-vertical-slice.md`                | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/specs/intake.md`                            | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/specs/issues-filters-display.md`            | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/specs/issues-layouts-a.md`                  | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/specs/issues-layouts-kanban-gantt.md`       | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/specs/issues.md`                            | redacted    | Private internals removed (R)    |
| `.ai_design/new_frontend_implementation/parity/specs/kit.md`                               | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/specs/modules.md`                           | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/specs/notifications.md`                     | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/specs/pages.md`                             | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/specs/profile.md`                           | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/specs/project-settings-ai-workers.md`       | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/specs/project-settings-general.md`          | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/specs/project-settings-labels.md`           | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/specs/project-settings-lifecycle.md`        | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/specs/project-settings-members.md`          | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/specs/project-settings-part-f.md`           | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/specs/project-settings-shell.md`            | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/specs/project-settings-states.md`           | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/specs/runners.md`                           | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/specs/shell.md`                             | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/specs/space-auth.md`                        | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/specs/space-board-access.md`                | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/specs/space-board-chrome.md`                | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/specs/space-engagement-comments.md`         | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/specs/space-filters-peek.md`                | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/specs/space-layouts-cards.md`               | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/parity/specs/space.md`                             | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/specs/views.md`                             | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/parity/specs/workspace-settings.md`                | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/wiki/00-start-here.md`                             | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/wiki/01-reference-not-source.md`                   | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/wiki/02-parity.md`                                 | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/wiki/03-architecture.md`                           | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/wiki/04-stack-and-dependencies.md`                 | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/wiki/05-data-layer.md`                             | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/wiki/06-ui-kit-and-editor.md`                      | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/wiki/07-platform-and-editions.md`                  | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/wiki/08-quality-gates.md`                          | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/wiki/09-phases-and-migration.md`                   | redacted    | Private internals removed (R)    |
| `.ai_design/new_frontend_implementation/wiki/10-decisions-and-open-questions.md`           | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/wiki/11-old-frontend-overview.md`                  | redacted    | Private internals removed (R)    |
| `.ai_design/new_frontend_implementation/wiki/coordinator-prompt.md`                        | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/wiki/decisions/NEWFRONT-3-counsel-brief.md`        | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/wiki/decisions/NEWFRONT-5-visual-direction.md`     | keep        | No private detail                |
| `.ai_design/new_frontend_implementation/wiki/issue-map.md`                                 | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/wiki/project-description.txt`                      | keep        | Names the cloud edition only (N) |
| `.ai_design/new_frontend_implementation/wiki/rulebook-NEWFRONT-1.md`                       | keep        | Names the cloud edition only (N) |
| `.ai_design/optimize_model_selection/design.md`                                            | redacted    | Private internals removed (R)    |
| `.ai_design/optimize_pidash_cli_prompt/design.md`                                          | keep        | Names the cloud edition only (N) |
| `.ai_design/optimize_pidash_cli_prompt/review.md`                                          | keep        | No private detail                |
| `.ai_design/pidash_refactor_muse/python_rust/docs/00-inventory-and-slices.md`              | keep        | Names the cloud edition only (N) |
| `.ai_design/pidash_refactor_muse/python_rust/docs/01-dead-code.md`                         | keep        | No private detail                |
| `.ai_design/project_issue_git_fields/design.md`                                            | keep        | No private detail                |
| `.ai_design/project_scheduler/design.md`                                                   | keep        | No private detail                |
| `.ai_design/project_scheduler/tasks.md`                                                    | keep        | No private detail                |
| `.ai_design/prompt_section_system/customization-ui.md`                                     | keep        | No private detail                |
| `.ai_design/prompt_section_system/design.md`                                               | keep        | No private detail                |
| `.ai_design/prompt_section_system/tasks.md`                                                | keep        | No private detail                |
| `.ai_design/prompt_system/prompt-system-design.md`                                         | keep        | No private detail                |
| `.ai_design/prompt_system/tasks.md`                                                        | keep        | No private detail                |
| `.ai_design/prompt_system/workflow-handbook.md`                                            | keep        | No private detail                |
| `.ai_design/runner_agent_bridge/design.md`                                                 | keep        | No private detail                |
| `.ai_design/runner_agent_bridge/tasks.md`                                                  | keep        | No private detail                |
| `.ai_design/runner_direct_chat/design.md`                                                  | keep        | Names the cloud edition only (N) |
| `.ai_design/runner_direct_chat/tasks.md`                                                   | keep        | No private detail                |
| `.ai_design/runner_install_ux/cli-restructure-and-install-flow.md`                         | keep        | No private detail                |
| `.ai_design/rust_orm/design.md`                                                            | keep        | Names the cloud edition only (N) |
| `.ai_design/schema_ownership/design.md`                                                    | redacted    | Private internals removed (R)    |
| `.ai_design/ticking_optimization/design.md`                                                | keep        | No private detail                |
| `.ai_design/ticking_relevance/design.md`                                                   | keep        | No private detail                |
| `.ai_design/tui_refactor/design.md`                                                        | keep        | No private detail                |
| `.ai_design/tui_refactor/tasks.md`                                                         | keep        | No private detail                |
| `.ai_design/unified_workpad/design.md`                                                     | keep        | No private detail                |
| `.ai_design/validation/differences.md`                                                     | redacted    | Private internals removed (R)    |
| `.ai_design/worktree_pooling/design.md`                                                    | keep        | No private detail                |
| `.ai_design/worktree_pooling/implementation-plan.md`                                       | keep        | No private detail                |
