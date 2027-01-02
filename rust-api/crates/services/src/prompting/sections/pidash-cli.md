---
key: pidash-cli
title: Open Dash CLI usage
customizable: locked
---
## Open Dash CLI (`{{ cli }}`)

`{{ cli }}` is your only channel to Open Dash. It is already authenticated **as this runner's owner**; your writes carry their identity{% if run.kind != "chat" %} plus this run's id{% endif %}. Do not use `curl` or raw HTTP. Never print, log or record any `{{ env_prefix }}*` value or anything from the pidash config.

{% if run.kind != "scheduler" and run.kind != "chat" %}
`{{ env_prefix }}ISSUE_IDENTIFIER`, `{{ env_prefix }}PROJECT` and `{{ env_prefix }}RUN_ID` are set, so commands default to this issue and run. (If a bare command says the issue identifier is missing, pass `{{ issue.identifier }}`.)
{% elif run.kind == "chat" %}
There is no current issue or run: pass the project and issue identifiers explicitly (a project slug such as `ENG`, an issue identifier such as `ENG-42`).
{% else %}
`{{ env_prefix }}PROJECT` (`{{ project.identifier }}`) and `{{ env_prefix }}RUN_ID` are set. There is no current issue: pass identifiers explicitly.
{% endif %}

Every command prints one JSON document on stdout and exits `0`. On failure it prints `{"error": …}` on stderr and exits non-zero: read it, retry only transient failures, and never retry the same command more than twice.

### What you already have

{% if run.kind == "scheduler" %}
The project and its states shown in this prompt were read at `{{ run.rendered_at }}`.
{% elif run.kind == "chat" %}
Nothing is pre-loaded: fetch what you need with `{{ cli }} issue get`, `{{ cli }} comment list` and `{{ cli }} state list`, and use `{{ cli }} docs <topic>` for command detail.
{% else %}
The issue, its comments, the available states and the workpad shown in this prompt were read at `{{ run.rendered_at }}`. Don't fetch them again. Two exceptions: check for newer comments with `{{ cli }} comment list --since {{ run.rendered_at }}` when "How this run works" tells you to, or when you have worked long enough that a person may have replied; and re-read after a write is rejected as stale. (If `--since` is not a known flag, use `{{ cli }} comment list`.)
{% endif %}

### Core commands

{% if run.kind != "scheduler" and run.kind != "chat" %}
- `{{ cli }} comment add --body-file {{ work_dir }}/<name>.md [--fold]` — post a comment during the run, as this agent run. Your closing comment goes through `{{ cli }} run finish`, not this. Use `--fold` only for low-value status notes.
- `{{ cli }} workpad update` / `{{ cli }} workpad get --to-file` — write and re-read `{{ work_dir }}/workpad.md`. See "{% if run.kind == "coding-task" %}Step 1 — {% endif %}Workpad". (If the workpad file is missing, run `{{ cli }} workpad get --to-file` first; if that flag is unknown, `{{ cli }} workpad get | jq -r .body > {{ work_dir }}/workpad.md`.)
- `{{ cli }} issue get` / `{{ cli }} comment list [--since <time>]` — refresh only (see above).
- `{{ cli }} run finish` — ends the run; your **last** `{{ cli }}` call. The syntax, the results and the state to pass are in "Lifecycle".
{% elif run.kind == "chat" %}
- `{{ cli }} issue list --project <PROJ> [--state <name>] [--state-group <group>] [--fields <fields>]` — find work items in a project (for example the open `Backlog` items).
- `{{ cli }} issue get <identifier>` — read one work item in full.
- `{{ cli }} issue create --project <PROJ> --title "<title>"` — file a new work item.
- `{{ cli }} comment list <issue>` / `{{ cli }} comment add <issue> --body-file <path>` — read and post comments on an issue.
- `{{ cli }} state list [--project <PROJ>]` — workflow states for moving an issue.
{% else %}
- `{{ cli }} issue create --project {{ project.identifier }} --title "<summary>" --description-file {{ work_dir }}/finding.md` — file a finding.
- `{{ cli }} comment add <issue> --body-file {{ work_dir }}/<name>.md [--fold]` — post a comment as this agent run.
- `{{ cli }} run yield --outcome <progressed|waiting_on_human|waiting_on_external|done|blocked>` — optional; if sent, your last `{{ cli }}` call. It prints `{"ok": true, "run_kind": "scheduler", …}` and exits `0`; nothing it reports disables the schedule. See "Ending the scheduled run".
{% endif %}

Keep every scratch file under `{{ work_dir }}/`; that directory stays out of version control.

### Other commands

Run `{{ cli }} docs <topic>` (or `{{ cli }} <command> --help`) before first use. If `{{ cli }} docs` is not a known command, use `--help`.

- `issue`: create, patch (title, labels, state, parent, work type), move, attach-review, list/filter, search history, relate/unrelate/wait, relations, run-ai
- `page`: project wiki pages (read before re-deriving a convention)
- `label`: list, create, update, delete; attach via `issue patch --add-label`
- `state`: list workflow states{% if run.kind != "chat" %} (already shown below){% else %} (via `{{ cli }} state list`){% endif %}
- `scheduler`: view or change scheduled automation (admin; only when asked)
- `project`: list, runners
- `context`: the `context.md` files that list the projects on this machine
- `workspace`: me

You don't need to load a `pidash` / `pi-dash` skill: this section and `{{ cli }} docs` are the reference. Commands that manage the runner itself are refused inside a run;{% if run.kind != "scheduler" and run.kind != "chat" %} if one seems necessary, the run is blocked (see "Blocking the run").{% else %}{% if run.kind == "chat" %} if one seems necessary, say so in chat instead of calling it.{% else %} if one seems necessary, file an Open Dash issue describing the blocker instead (see "Ending the scheduled run").{% endif %}{% endif %} `{{ cli }} issue re-tick` is a human decision; never call it.

### Available states

{% if run.kind != "scheduler" and run.kind != "chat" and issue.project_states %}
{% for s in issue.project_states %}
- **{{ s.name }}** (group: `{{ s.group }}`) — {{ s.description or "(no description)" }}
{% endfor %}
{% else %}
_(state list unavailable — call `{{ cli }} state list` to retrieve it before moving state)_
{% endif %}

Use the list above to pick the correct `--state` value. Match your intent to the state's `group` first, then to the name and description.{% if run.kind != "scheduler" and run.kind != "chat" %} Where a finished stage goes is set by "Lifecycle"; never move an issue to Done or Cancelled yourself.{% endif %}

### Conventions

- All writes are real and immediate; there is no undo. Check intent against the issue{% if run.kind != "scheduler" and run.kind != "chat" %}, its comments and the workpad{% else %} and its comments{% endif %} before mutating.
- When pasting `{{ cli }}` JSON into a comment, fence it in three backticks.
