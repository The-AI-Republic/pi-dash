# Agent run transcript on demand

Status: implemented (2027-01-02, PDASHOSS01-178). Product decision from the
product owner (2027-01-02) is authoritative: the cloud only relays, never
stores or caches the transcript; only the runner owner may view it.

## Goal

The AgentRun page shows an Event table (seq / kind / time) and the agent's
prose. The full transcript — every raw agent frame with tool calls, command
output and tool results — lives only on the runner machine in
`<runner data dir>/history/runs/<run_id>.jsonl`. Add a **View transcript**
button on the AgentRun detail page that fetches that file on demand through
the connected runner and renders it in the browser.

Out of scope: local retention pruning (do not delete files on users'
machines), secret redaction, live streaming of an in-progress run.

## Flow

```
browser ──POST /api/runners/runs/{run_id}/transcript/──▶ API process A
                                                         │ 1. session auth + owner check
                                                         │ 2. SUBSCRIBE transcript:reply:{request_id}
                                                         │ 3. XADD transcript_request to runner outbox
                                                         ▼
runner ──long-poll poll──▶ outbox ──▶ ServerMsg::TranscriptRequest{request_id, run_id}
runner reads <data dir>/history/runs/<run_id>.jsonl
       filters, caps, gzips, base64
       POST /api/v1/runner/runs/{run_id}/transcript/  (ClientMsg::TranscriptReply)
                                                         │
API process B ── PUBLISH transcript:reply:{request_id} ──▶ (pub/sub, no storage)
                                                         │
API process A wakes, verifies runner_id + run_id, decodes,
returns {state:"available", truncated, entries:[...]} to the browser
```

No transcript bytes are written to Postgres, Redis keys, object storage or
logs. The only Redis use is the existing runner outbox (request metadata:
request_id + run_id) and a `PUBLISH`/`SUBSCRIBE` channel keyed by a random
UUID that dies with the request. Pub/sub delivers across API processes and
retains nothing if no waiter is subscribed (e.g. after a timeout or browser
disconnect).

## Wire contract

### Cloud → runner (per-runner outbox)

`ServerMsg::TranscriptRequest` (new variant, outbox type
`transcript_request`):

```json
{ "type": "transcript_request", "mid": "<request_id>", "request_id": "<uuid>", "run_id": "<uuid>" }
```

`transcript_request` is added to `VALID_TYPES_RUNNER` and
`OFFLINE_REJECT_RUNNER`: an offline runner rejects the enqueue with
`RunnerOffline` instead of buffering it, which maps directly to the
**runner offline** state. (Django's frozen outbox is untouched; the Rust
lists are the new-system contract.)

### Runner → cloud

`ClientMsg::TranscriptReply`, POSTed to
`POST /api/v1/runner/runs/{run_id}/transcript/` with the runner's normal
bearer token and `X-Runner-Id` header:

```json
{
  "type": "transcript_reply",
  "request_id": "<uuid>",
  "run_id": "<uuid>",
  "status": "available | not_found | disabled",
  "truncated": false,
  "data": "<base64 of gzip-compressed filtered JSONL>"
}
```

The endpoint authenticates the runner (`authenticate_daemon`) and checks
`resolve_runner_for_run` (the run belongs to that runner), then publishes
`{runner_id, run_id, request_id, status, truncated, data}` on
`transcript:reply:{request_id}`. Nothing is persisted.

### Runner-side filtering and size cap

- Drop high-frequency token-delta frames: `codex_event` entries whose
  `method` is `stream_event`, starts with `stream_event/`, or equals
  `item/agentMessage/delta`.
- Keep every other line (header, lifecycle, approvals, raw frames, footer).
- Hard cap: at most 4 MiB of filtered JSONL; stop at a line boundary and
  set `truncated: true`. After gzip, if the compressed payload exceeds
  3 MiB (base64 ≈ 4 MiB, under the API's 5 MiB request limit), drop trailing
  lines until it fits and keep `truncated: true`.
- Runner opt-out: `[daemon] allow_transcript_requests = false` in
  `config.toml` replies `status: "disabled"` without reading the file.
- Missing file → `status: "not_found"`.

### Web API

`POST /api/runners/runs/{run_id}/transcript/` (session auth):

- `401` unauthenticated, `404` unknown run.
- `403 {"error":"forbidden"}` unless the caller owns the runner **and** its
  dev machine (when one is attached). The runner is never contacted on 403.
- `runner_version` below `0.1.44` → `200 {"state":"runner_too_old"}`.
- Runner row missing (removed runner, its data dir deleted) → `200
{"state":"no_longer_available"}`.
- No active runner session (outbox `RunnerOffline`) → `200
{"state":"runner_offline"}`.
- Reply `not_found` → `{"state":"no_longer_available"}`; reply `disabled` →
  `{"state":"no_longer_available","detail":"Transcript sharing is turned
off on this runner."}`; reply `available` →
  `{"state":"available","truncated":<bool>,"entries":[<parsed JSONL
lines>]}`.
- No reply within 45 s → `{"state":"timed_out"}`.

The five UI states are available, no longer available, runner offline,
runner too old and timed out.

### Access control

Server-side, owner-only: `runner.owner_id == actor.id` and, when
`runner.dev_machine_id` is set, `dev_machine.owner_id == actor.id`.
Workspace admins and the run creator get 403 unless they own the runner.
The web button is rendered only when the signed-in user matches the
runner's owner.

### Web viewer

- Button: **View transcript** on the AgentRun detail pane (local runs with
  a runner owned by the user).
- Viewer renders entries in order: prompt (from the run detail, since the
  history header only stores a 160-char preview), agent prose, tool calls,
  tool results, lifecycle/footer rows.
- Claude (`assistant/message`, `user/toolResult` with `text`, `thinking`,
  `tool_use`, `tool_result` blocks) and Codex (`item/started`,
  `item/completed` with `agentMessage`, `commandExecution`, `fileChange`,
  `mcpToolCall`, `reasoning`, ...) render properly.
- Cursor (`assistant/message`, `user/message`, `tool_call/started|completed`)
  and Muse (`assistant/message`, `user/toolResult`, `muse/*` bookkeeping
  skipped) frames use the same block renderer or a simple readable fallback
  (method + JSON body). Delta frames (`stream_event/*`,
  `item/agentMessage/delta`) are ignored if an older runner sends them.

### Known gaps / follow-ups

- **No secret redaction.** The runner has no existing secret-redaction
  step; transcripts are sent as recorded and may contain command output or
  file contents with secrets. A runner-side redaction pass is a follow-up.
- **No local pruning.** History files are never deleted by this feature;
  a 30-day default retention is a follow-up.
- Transcripts for in-progress runs reflect what has been flushed to the
  JSONL so far; live streaming is out of scope.
