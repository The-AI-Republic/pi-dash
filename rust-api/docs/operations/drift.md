# Drift ledger

One row for every difference found between frontend copies of an in-scope
action. The classes are:

- **Wire** — field names, body shape, status code or error text for the same
  outcome. Each frontend keeps its own.
- **Caller context** — true of the caller rather than the frontend (an agent
  run, a form body). Carried on `Actor` or the typed input.
- **Intended policy** — a deliberate non-access difference, with a maintainer
  decision recorded here.
- **Drift** — an accidental rule or bug difference. Converges under the default
  rules in `recipe.md`; a behaviour change gets a `DIFF-n` row.
- **Fix** — a correctness or security repair identified while comparing copies.

Rows are added by the pilot and family issues. Change only the rows of your own
actions. The initial rows below record the differences known before the pilots:
the update-issue differences, and the validation and permission differences in
the existing action copies. `DIFF-n` identifies a behaviour change that a
contract test or fixture may pin; all other rows must leave behaviour as it is.
The DIFF cell stays empty until the PR that makes the behaviour change adds the
`DIFF-n` row to the differences ledger and cites it there.

| Row | Action(s) | Difference between copies | Class | Rule applied / decision | DIFF | PB |
| --- | --- | --- | --- | --- | --- | --- |
| DR-01 | `issue.update` | Run-policy gate on a state change is enforced on web and v1, not MCP. | Drift | Default: a permission or policy check applies on every frontend. | | |
| DR-02 | `issue.update` | Work-type lock and own-issue-run refusal exist only on v1. | Caller context | Keep keyed on a run id and move into the operation unchanged; no new run header is added to web or MCP. | | |
| DR-03 | `issue.update`, `issue.delete` | Creator and workspace-admin bypasses exist on web, not v1 or MCP. | Drift | Default: the exception applies on every frontend; the web copy is the reference for user access. | | |
| DR-04 | `issue.create`, `issue.update` | External-id duplicate guard exists on v1 and MCP, not web. | Drift | Default: the stricter validation applies everywhere. | | |
| DR-05 | `issue.update` | Git-sync lock on name and description exists on web, not v1 or MCP. | Drift | Default: the stricter validation applies everywhere. | | |
| DR-06 | `issue.update` | Pod reassignment is refused on any change on v1 but only when a pod is already set on web. | Drift | Decided 2026-12-25: the v1 rule applies everywhere — refuse any pod reassignment while a run is active. | | |
| DR-07 | All authenticated actions | Deactivated users are refused on session paths but served on API-token paths (v1); MCP checks only on the session-JWT path. | Drift (security) | Default: refuse a deactivated user on every path. Fixed on `main` ahead of the project. | DIFF-83 | |
| DR-08 | `issue.update` (PUT) | Web `PUT .../issues/<pk>/` has no role gate and no archived check. | Drift (security) | Decided 2026-12-25: apply PATCH's role gate and archived check. Fixed on `main` ahead of the project. | DIFF-82 | |
| DR-09 | `issue.create`, `issue.update` | Two independent validation errors are reported in a different order on web and v1. | Drift | Default: the operation's order wins; add a `DIFF-n` row when a contract test pins the old order. | | |
| DR-10 | `issue.update` | On web the run-policy gate ran after field validation, so a request failing both answered 400; the operation checks the gate first and answers 403. | Drift | Default: the operation's order wins. | | |
| DR-11 | `issue.update` | On web a missing issue with an unreadable body answered 415 or 400; the operation resolves the issue first and answers 404. | Drift | Default: the operation's order wins. | | |
| DR-12 | `issue.update` | Two concurrent updates to different fields of one issue could lose one write. | Fix | The operation locks the row and builds the write from the locked row; both updates take effect. | | |
| DR-13 | `issue.update` | Assignee and label rows were written on another connection before the issue save, so they stayed written if the save failed. | Fix | Approved 2026-12-25: write them on the transaction's connection and roll them back with the issue. | | |
| DR-14 | `issue.update` | An issue moved to another project between `open` and `apply` could still be written through the old grant. | Fix | Re-read under the grant's scope in the transaction; a moved or deleted issue is not found. | | |
| DR-15 | `issue.update` | A creator grant could be applied to a row whose creator had changed after `open`. | Fix | Re-check the creator exception against the locked row; refuse when the creator differs. | | |
| DR-16 | `issue.update` | A transition effect overtaken by a later state change could run last and leave a running issue with scheduling off, or create two runs. | Fix | Under an ordering lock, read the issue's current state and drop an overtaken transition; fixed on `main` ahead of the project. | | |
| DR-17 | `issue.update` | Changing `created_by` on v1 requires a project admin or member role; the creator and workspace-admin exceptions do not cover it. | Caller context | Keep the role-only rule: a change to `created_by` needs a role-earned grant on every frontend. | | |
| DR-18 | `issue.update`, `issue.delete` | Field names, 204 vs 200, and error text differ between web, v1 and MCP. | Wire | Each frontend keeps its own adapter and renderer. | | |
| DR-19 | `issue.create`, `issue.update` | Assignee and label keys differ: web sends `assignee_ids` and `label_ids`; v1 sends `assignees` and `labels`. | Wire | Each frontend adapter maps its own keys to the typed change. | | |
| DR-20 | `issue.create`, `issue.update` | State and parent keys differ: web sends `state_id` and `parent_id`; v1 sends `state` and `parent`. | Wire | Each frontend adapter maps its own keys to the typed change. | | |
| DR-21 | `issue.create`, `issue.update` | Pod key and deleted-pod message differ: web sends `assigned_pod_id`; v1 sends `assigned_pod`; the messages differ. | Wire | Each frontend adapter maps its own key and renders its own message. | | |
| DR-22 | `issue.create`, `issue.update` | v1 accepts `description_markdown` and `description`, converting markdown to HTML; web accepts `description_json`; the accepted description fields differ. | Caller context | Keep each frontend's extra input fields on its adapter only; the typed change carries the decoded description form. | | |
| DR-23 | `issue.create`, `issue.update` | HTML checking differs: web uses the sanitizer only; v1 runs an lxml round-trip and then the sanitizer, skipping both for markdown input. | Drift | Default: the stricter validation applies everywhere unless the web frontend demonstrably sends looser input; pin the checker's result on both sides. | | |
| DR-24 | `issue.create`, `issue.update` | `created_by` and `created_at` overrides: web ignores them; v1 accepts them. | Caller context | Keep them on the v1 adapter; `created_by` stays role-only as in DR-17. | | |
| DR-25 | `issue.create` | When no issue type is supplied, v1 falls back to the project's default issue type; web does not. | Drift | Default rule does not decide a product default; file a decision issue before changing it. | | |
| DR-26 | `issue.create`, `issue.update` | Validation rule order differs: web runs sync lock, dates, pod, runner, executor, work type, sanitize, assignees, labels, state, parent, estimate; v1 runs dates, executor, pod, runner, lxml, work type, sanitize, assignees and labels, state, parent, estimate. | Drift | Default: the operation's order wins; pin error order with the coverage unit. | | |
| DR-27 | All in-scope actions | Authentication resolves the caller differently: web and v1 reduce to a user id plus timezone; MCP has a principal; the credential kind is discarded after resolution and run context exists only on v1. | Drift | Use one `Actor` with user id, timezone, credential, surface and run context; surface is audit-only and no rule depends on it. | | |
| DR-28 | All in-scope actions | Permission checks are duplicated across gate tables and inline facts builders; role constants are repeated; MCP uses its own write-role list and project-archived check. | Drift | Replace with the single authorization table and facts loader; the generated permission matrix must show no access change except the rows above. | | |
| DR-29 | All in-scope actions | Project-archived check ordering differs: web and v1 return 409 after the role gate; MCP answers the archived error before the role check. | Drift | Default: the operation's order wins — authorize, then check archived. | | |
| DR-30 | All in-scope reads | Reads have no shared operation; frontends load entities and apply scope in their handlers. | Drift | Move the read into an operation with one authorization rule and read scope; serializers remain per frontend. | | |
| DR-31 | `project.update`, `project.delete`, `state.update`, `project_member.update`, `workspace_invitation.update`, `cycle.update`, `module.update`, `page.update` | Existing web and v1 write paths duplicate validation, archived checks and role decisions in their handlers. | Drift | Move each shared rule into its operation and the single authorization table; pin any difference found with a new row. | | |
