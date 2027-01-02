// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Run payloads as the backends produce them. Migration runner/0032
// dropped AgentRun.queue_position, so neither the issue detail's embedded
// run nor a runs-list item carries it; the contracts keep it optional for
// older servers. The guard fails when a contract requires a key either
// backend no longer sends, which is how the issue page and the Runs list
// broke.
//
// Every key list comes from the serializer sources, and every value from
// output captured off them:
// - Django runs list: `AgentRunSerializer.Meta.fields` (apps/api
//   pi_dash/runner/serializers.py), valued from the DRF rows captured in
//   fixture FX-RUN-08. A field the serializer drops leaves the row; a
//   field it adds without a refreshed capture fails the suite. The nested
//   `pod_detail` is keyed by `PodMiniSerializer.Meta.fields`.
// - Rust runs list: the keys of `RUN_WIRE_FIELDS` (runner_runs/shape.rs),
//   which the Rust tests pin to the handler's output, with `pod_detail`
//   keyed by `POD_MINI_WIRE_FIELDS` (runner_enroll/serializers/shapes.rs).
//   Its values are the Django capture's plus `capacity_wait: null`, not
//   Rust handler output.
// The parsers read the source formatting black and rustfmt produce today;
// a reformat that hides a key throws "could not read every key/field"
// instead of passing silently.
// - Rust issue run: the bytes `agent_run_to_representation` must emit in
//   serializers_detail.rs `run_replays_bytes_with_diagnostic_and_live_state`.
// - Django issue run: the keys of the dict `_serialize_agent_run` returns
//   (apps/api app/serializers/issue.py), valued from the Django capture
//   first and the Rust replay for keys only the issue run has; its
//   `live_state` keys come from `_serialize_agent_live_state`, valued
//   from the Rust replay.
// - Queued pinned runs: `dispatch_wait` keyed by the dict Django's
//   `build_dispatch_wait` returns (runner/services/issue_assignment.py)
//   and by the `json!` objects Rust's `build_dispatch_wait` returns
//   (domain/issue_assignment.rs); every returned branch is read and must
//   carry the same key set. Only the keys come from the builders; the
//   values are hand-written for two states, a dedicated pin queued behind
//   a busy runner and a locality pin on a paused runner (`expires_at:
//   null`, string `pause_reason`), and are not what the builders would
//   compute. The captures only hold `dispatch_wait: null`, so the guard
//   also reads that each covered serializer serves the builder's object:
//   Django's `AgentRunSerializer.get_dispatch_wait` and the issue run's
//   `"dispatch_wait"` entry call `build_dispatch_wait`, and Rust's list row
//   copies `extras.dispatch_wait`, which `extras_for` (api runner_runs/
//   runs.rs) builds with it. A serializer that keeps the field but serves
//   `None` for queued pins fails the suite.
// The guard checks keys and value types as captured. Value-level drift
// between the backends, and a Django type change in a key the capture
// does not refresh, are out of its reach (contract tests cover values).
// When a serializer's key list changes, this file reads the new version.
import { describe, expect, it } from "vitest";
import { z } from "zod/mini";

import webNewWorkflow from "../../../../.github/workflows/web-new.yml?raw";
import djangoIssueSerializer from "../../../../apps/api/pi_dash/app/serializers/issue.py?raw";
import djangoRunSerializer from "../../../../apps/api/pi_dash/runner/serializers.py?raw";
import djangoAssignment from "../../../../apps/api/pi_dash/runner/services/issue_assignment.py?raw";
import runsCapture from "../../../../rust-api/fixtures/runner_runs/fx-run-08-handlers-web.golden.json";
import rustRunsHandler from "../../../../rust-api/crates/api/src/runner_runs/runs.rs?raw";
import rustAssignment from "../../../../rust-api/crates/services/src/domain/issue_assignment.rs?raw";
import rustIssueSerializer from "../../../../rust-api/crates/services/src/app_issues/serializers_detail.rs?raw";
import rustPodShape from "../../../../rust-api/crates/services/src/runner_enroll/serializers/shapes.rs?raw";
import rustRunShape from "../../../../rust-api/crates/services/src/runner_runs/shape.rs?raw";
import apiClientTurbo from "../../turbo.json";
// `?raw` yields this file's text; the rule reads the module's exports instead.
// oxlint-disable-next-line import/default
import guardSource from "./agent-run-wire.test.ts?raw";
import { AgentLiveState, AgentRunSummary } from "./issue-agent.js";
import { AgentRun } from "./runs.js";

type Payload = Record<string, unknown>;
type Schema = { shape: Record<string, z.ZodMiniType> };

/** The string items of `pub const <name>: [&str; N] = [...]`, checked against N. */
function rustConstKeys(source: string, name: string): string[] {
  const match = new RegExp(`pub const ${name}: \\[&str; (\\d+)\\] =\\s*\\[([^\\]]*)\\];`).exec(source);
  if (!match?.[1] || match[2] === undefined) throw new Error(`${name} not found`);
  const keys = [...match[2].matchAll(/"([a-z_]+)"/g)].map((item) => item[1] ?? "");
  expect(keys).toHaveLength(Number(match[1]));
  return keys;
}

/** The JSON a Rust test asserts `serde_json::to_string(...)` produces. */
function rustReplayedJson(source: string, testName: string): Payload {
  const start = source.indexOf(`fn ${testName}()`);
  if (start < 0) throw new Error(`${testName} not found`);
  const literal = /"(\{\\"id\\".*?\})",\n/s.exec(source.slice(start));
  if (!literal?.[1]) throw new Error(`${testName} has no replayed JSON`);
  const text = literal[1].replaceAll(/\\\n\s*/g, "").replaceAll(/\\(["\\])/g, "$1");
  return JSON.parse(text) as Payload;
}

/** The text of the Python block opened by `header` (`def f(`, `class C(`), up to the end of its body. */
function pythonBlock(source: string, header: string): string {
  const start = source.indexOf(header);
  if (start < 0) throw new Error(`${header} not found`);
  const indent = start - source.lastIndexOf("\n", start) - 1;
  // The body ends at the first non-blank line indented no deeper than the header.
  const rest = source.slice(start);
  const end = new RegExp(`\\n {0,${indent}}\\S`).exec(rest.slice(1));
  return end ? rest.slice(0, end.index + 1) : rest;
}

/**
 * The keys of every dict literal a Python function or method returns, in
 * order. Every `return {` in its body is read, and all must carry the same
 * key set (order is not part of the wire); any other non-None return throws.
 */
function pythonReturnedKeys(source: string, method: string): string[] {
  const body = pythonBlock(source, `def ${method}(`);
  // Every other return must be `return None` (or bare): a dict built
  // elsewhere and returned by name cannot be read, so it is not skipped.
  for (const line of body.matchAll(/^\s*return\b(.*)$/gm))
    if (!/^( \{| None)?\s*$/.test(line[1] ?? ""))
      throw new Error(`${method}: cannot inspect \`${line[0].trim()}\`; return a dict literal`);
  const returns = [...body.matchAll(/^\s*return \{/gm)];
  if (returns.length === 0) throw new Error(`${method} returns no dict literal`);
  return sameKeySet(
    method,
    returns.map((item) => objectKeys(method, bracedBody(body, (item.index ?? 0) + item[0].length - 1)))
  );
}

/** The `Meta.fields` list of a DRF serializer class, on one line or many. */
function pythonMetaFields(source: string, className: string): string[] {
  const start = source.indexOf(`class ${className}(`);
  if (start < 0) throw new Error(`${className} not found`);
  const fields = /\n\s+class Meta:\n[^]*?\n\s+fields = \[([^\]]*)\]/.exec(source.slice(start));
  if (!fields?.[1]) throw new Error(`${className} has no Meta.fields list`);
  const items = fields[1]
    .split(/[,\n]/)
    .map((item) => item.trim())
    .filter(Boolean);
  const keys = items.map((item) => /^"(\w+)"$/.exec(item)?.[1]);
  if (keys.length === 0 || keys.some((key) => key === undefined))
    throw new Error(`${className}: could not read every field`);
  return keys as string[];
}

/** A Django runs-list row: the serializers' current fields, valued from a capture. */
function djangoRunRow(serializerSource: string, capture: Payload): Payload {
  const row = assemble(pythonMetaFields(serializerSource, "AgentRunSerializer"), capture);
  // pod_detail is PodMiniSerializer's own row: its keys come from that
  // class, only its values from the capture.
  const podFields = pythonMetaFields(serializerSource, "PodMiniSerializer");
  return { ...row, pod_detail: assemble(podFields, capture.pod_detail as Payload) };
}

/** A payload with exactly `keys`, each value taken from the first source that has it. */
function assemble(keys: readonly string[], ...sources: Payload[]): Payload {
  return Object.fromEntries(
    keys.map((key) => {
      const source = sources.find((candidate) => key in candidate);
      if (!source) throw new Error(`no captured value for ${key}`);
      return [key, source[key]];
    })
  );
}

/** The text inside the braces of the `{` at `open`, matched by depth. */
function bracedBody(source: string, open: number): string {
  let depth = 0;
  for (let index = open; index < source.length; index += 1) {
    if (source[index] === "{") depth += 1;
    if (source[index] === "}") depth -= 1;
    if (depth === 0) return source.slice(open + 1, index);
  }
  throw new Error("unbalanced braces");
}

/**
 * The keys of a `{"a": x, "b": y}` body, on one line or many. Every
 * top-level entry must be a plain `"key": value`; any other form (such as
 * `("key"): value`) is a parse miss, not a skipped entry.
 */
function objectKeys(owner: string, body: string): string[] {
  return objectEntries(owner, body).map(([key]) => key);
}

/** The `[key, value expression]` entries of a `{"a": x, "b": y}` body, read as `objectKeys` reads them. */
function objectEntries(owner: string, body: string): [string, string][] {
  const items: string[] = [];
  let depth = 0;
  let quoted = false;
  let item = "";
  const code = body.replaceAll(/^\s*(#|\/\/).*$/gm, "");
  for (let index = 0; index < code.length; index += 1) {
    const char = code[index] ?? "";
    if (quoted && char === "\\") {
      item += char + (code[index + 1] ?? "");
      index += 1;
      continue;
    }
    if (char === '"') quoted = !quoted;
    if (!quoted && "([{".includes(char)) depth += 1;
    if (!quoted && ")]}".includes(char)) depth -= 1;
    if (!quoted && char === "," && depth === 0) {
      items.push(item);
      item = "";
    } else item += char;
  }
  items.push(item);
  const entries = items.filter((entry) => entry.trim()).map((entry) => /^\s*"(\w+)":\s+([^]*?)\s*$/.exec(entry));
  if (entries.length === 0 || entries.some((entry) => !entry)) throw new Error(`${owner}: could not read every key`);
  return entries.map((entry) => [entry?.[1] ?? "", entry?.[2] ?? ""]);
}

/** The first key list, once every list carries the same key set. */
function sameKeySet(owner: string, keyLists: string[][]): string[] {
  const [first] = keyLists as [string[]];
  const expected = [...first].sort().join();
  for (const keys of keyLists)
    if ([...keys].sort().join() !== expected)
      throw new Error(`${owner}: branch keys [${[...keys].sort().join(", ")}] differ from [${expected}]`);
  return first;
}

/**
 * The keys of every `json!({...})` object a Rust fn returns, one-line or
 * rustfmt's multiline form. Every `json!` in the fn must be read, and all
 * must carry the same key set (order is not part of the wire).
 */
function rustReturnedJsonKeys(source: string, fnName: string): string[] {
  const start = source.indexOf(`pub async fn ${fnName}(`);
  if (start < 0) throw new Error(`${fnName} not found`);
  const fnBody = source.slice(start, source.indexOf("\n}\n", start));
  // Every `json!` must be the `json!({...})` form; any other delimiter
  // (`json! {...}`, `json![...]`) is rejected, not skipped.
  const calls = [...fnBody.matchAll(/json!/g)];
  if (calls.length === 0) throw new Error(`${fnName} returns no json! object`);
  const keyLists = calls.map((call) => {
    const open = (call.index ?? 0) + call[0].length + 1;
    if (fnBody.slice(open - 1, open + 1) !== "({")
      throw new Error(`${fnName}: cannot inspect json! at ${open}; use json!({...})`);
    return objectKeys(fnName, bracedBody(fnBody, open));
  });
  return sameKeySet(fnName, keyLists);
}

/** `payload` with `values` written over only the keys it already has. */
function overwritePresent(payload: Payload, values: Payload): Payload {
  return Object.fromEntries(Object.entries(payload).map(([key, value]) => [key, key in values ? values[key] : value]));
}

/** Keys the schema rejects when absent. */
function requiredKeys(schema: Schema): string[] {
  return Object.entries(schema.shape)
    .filter(([, field]) => !field.safeParse(undefined).success)
    .map(([key]) => key);
}

/** Wire keys the schema does not model (parsing drops them). */
function unmodelledKeys(schema: Schema, payload: Payload): string[] {
  return Object.keys(payload).filter((key) => !(key in schema.shape));
}

const djangoRunFields = pythonMetaFields(djangoRunSerializer, "AgentRunSerializer");
const capturedRows: Payload[] = [runsCapture.list.golden_row, runsCapture.detail.ok.body];
const djangoListRows = capturedRows.map((row) => djangoRunRow(djangoRunSerializer, row));
const [djangoListRow] = djangoListRows as [Payload];

const rustListKeys = rustConstKeys(rustRunShape, "RUN_WIRE_FIELDS");

/** A Rust runs-list row: `RUN_WIRE_FIELDS`, with `pod_detail` keyed by `POD_MINI_WIRE_FIELDS`. */
function rustRunRow(podShapeSource: string): Payload {
  const row = assemble(rustListKeys, capturedRows[0] as Payload, { capacity_wait: null });
  const podFields = rustConstKeys(podShapeSource, "POD_MINI_WIRE_FIELDS");
  return { ...row, pod_detail: assemble(podFields, row.pod_detail as Payload) };
}

const rustListRow = rustRunRow(rustPodShape);

const rustIssueKeys = rustConstKeys(rustIssueSerializer, "AGENT_RUN_FIELDS");

/** The Rust issue run as the serializer test `testName` replays it. */
function rustIssueRunFrom(
  serializerSource: string,
  testName = "run_replays_bytes_with_diagnostic_and_live_state"
): Payload {
  // The Rust test uses synthetic ids (5555…) that are not RFC 4122 UUIDs;
  // swap in the captured Django ids so only the shape is under test. Only
  // keys the replay has are swapped: a key it drops stays missing.
  const replayed = rustReplayedJson(serializerSource, testName);
  const run = overwritePresent(replayed, { id: djangoListRow.id, runner: djangoListRow.pod });
  // A missing or null live_state stays as the replay has it.
  if (typeof replayed.live_state !== "object" || replayed.live_state === null) return run;
  return {
    ...run,
    live_state: overwritePresent(replayed.live_state as Payload, { observed_run_id: djangoListRow.id }),
  };
}

const rustIssueRun = rustIssueRunFrom(rustIssueSerializer);

/**
 * A Django issue-detail run, keyed by the serializer's returned dicts and
 * valued from `rustRun` where the runs list has no value. A live_state the
 * Rust sample nulls stays null; a populated one is keyed by
 * `_serialize_agent_live_state`.
 */
function djangoIssueRunFrom(serializerSource: string, rustRun: Payload = rustIssueRun): Payload {
  const run = assemble(pythonReturnedKeys(serializerSource, "_serialize_agent_run"), djangoListRow, rustRun);
  // Only a key the dict still returns is filled, so a dropped one stays dropped.
  if (run.live_state === null || typeof run.live_state !== "object") return run;
  // live_state is its own Django dict: take its keys from that method and
  // only its values from the Rust replay.
  const liveStateKeys = pythonReturnedKeys(serializerSource, "_serialize_agent_live_state");
  return { ...run, live_state: assemble(liveStateKeys, run.live_state as Payload) };
}

const djangoIssueKeys = pythonReturnedKeys(djangoIssueSerializer, "_serialize_agent_run");
const djangoIssueRun = djangoIssueRunFrom(djangoIssueSerializer);

// The issue run with live state disabled: get_agent_status serializes the
// latest run that way whenever an active run exists. The Rust sample is the
// bytes `agent_run_to_representation(.., false)` must emit, so an omitted
// key fails the guard as surely as a wrong type.
const rustRunWithoutLiveStateTest = "run_replays_bytes_without_live_state";
const rustIssueRunNoLive = rustIssueRunFrom(rustIssueSerializer, rustRunWithoutLiveStateTest);
// Django returns `"live_state": self._serialize_agent_live_state(...)`, so the
// key list pins the key; "pins how Django nulls live state" pins the value.
const djangoIssueRunNoLive = djangoIssueRunFrom(djangoIssueSerializer, rustIssueRunNoLive);

// A dedicated pin queued behind a busy runner: every dispatch_wait key
// populated, as both builders emit it in that state.
const pinnedRunner = djangoListRow.pod;
const queuedAt = djangoListRow.created_at;
const busyRunnerWait: Payload = {
  reason: "runner_busy",
  pin_kind: "dedicated",
  runner: pinnedRunner,
  runner_name: "gpu-box",
  queued_at: queuedAt,
  runner_last_seen_at: queuedAt,
  runs_ahead: 1,
  pause_reason: null,
  expires_at: queuedAt,
  releasable: false,
};
const queuedPin: Payload = {
  status: "queued",
  pinned_runner: pinnedRunner,
  pinned_runner_name: "gpu-box",
  pin_kind: "dedicated",
};

// A locality pin whose runner is paused: the builders' other value forms,
// `expires_at: null` (locality pins never expire) and a string
// `pause_reason` (set only with `runner_paused`).
const pausedLocalityWait: Payload = {
  ...busyRunnerWait,
  reason: "runner_paused",
  pin_kind: "locality",
  pause_reason: "paused by owner",
  expires_at: null,
  releasable: true,
};
const queuedLocalityPin: Payload = { ...queuedPin, pin_kind: "locality" };

/**
 * Python source with the layout a formatter or a person may change taken
 * out: comments dropped, single quotes made double, whitespace runs
 * collapsed to one space, no space inside brackets or before `,` and `:`,
 * and no trailing comma before a closing bracket. Code that reads the same
 * to Python reads the same here, so a pin on this text survives a reformat.
 */
function pythonLayoutFree(source: string): string {
  return source
    .replaceAll(/(^|\s)#[^\n]*/g, "$1")
    .replaceAll("'", '"')
    .replaceAll(/\s+/g, " ")
    .replaceAll(/([([{]) /g, "$1")
    .replaceAll(/ ([)\]},:])/g, "$1")
    .replaceAll(/,([)\]}])/g, "$1");
}

/**
 * How Django nulls the issue run's live state when it is disabled: the
 * latest run is serialized with `include_live_state=active_run is None`,
 * `_serialize_agent_run` leaves `live_state = None` unless the flag is on,
 * and `_serialize_agent_live_state` turns `None` into a `null` entry.
 * Returns the pins the source no longer carries; layout is not part of a pin.
 */
function djangoLiveStateNullPins(source: string): string[] {
  const code = pythonLayoutFree(source);
  const pins: [string, string][] = [
    [
      "latest_run is serialized with include_live_state=active_run is None",
      '"latest_run": self._serialize_agent_run(latest_run, include_live_state=active_run is None)',
    ],
    ["_serialize_agent_run starts live_state at None", "live_state = None if include_live_state and "],
    ["the live_state entry is built from live_state", '"live_state": self._serialize_agent_live_state(live_state)'],
    [
      "_serialize_agent_live_state returns None for None",
      "def _serialize_agent_live_state(self, state): if state is None: return None",
    ],
  ];
  const missing = pins.filter(([, pin]) => !code.includes(pin)).map(([name]) => name);
  // With line breaks gone, a conditional expression reads like the
  // statement followed by an `if` block; the block has a `:` before any
  // `else`, the expression does not.
  if (/live_state = None if include_live_state and [^:]* else /.test(code)) {
    missing.push("_serialize_agent_run starts live_state at None");
  }
  return missing;
}

/**
 * Django's run serializers serve build_dispatch_wait's object as
 * dispatch_wait: `AgentRunSerializer.dispatch_wait` is a method field whose
 * every return is `build_dispatch_wait(run, ...)`, and the issue run's
 * `"dispatch_wait"` entry is that call in every returned dict. A field kept
 * but filled with `None` (or anything else) for queued pins throws.
 */
function djangoDispatchWaitWired(runSerializerSource: string, issueSerializerSource: string): void {
  const classBody = pythonBlock(runSerializerSource, "class AgentRunSerializer(");
  if (!/\n\s+dispatch_wait = serializers\.SerializerMethodField\(\)\n/.test(classBody))
    throw new Error("AgentRunSerializer.dispatch_wait is not a SerializerMethodField");
  const getter = pythonBlock(classBody, "def get_dispatch_wait(");
  const returns = [...getter.matchAll(/^\s*return\b(.*)$/gm)].map((line) => (line[1] ?? "").trim());
  if (returns.length === 0 || returns.some((value) => !value.startsWith("build_dispatch_wait(run,")))
    throw new Error(`get_dispatch_wait must return build_dispatch_wait(run, ...) only: [${returns.join("; ")}]`);
  const issueRun = pythonBlock(issueSerializerSource, "def _serialize_agent_run(");
  const dicts = [...issueRun.matchAll(/^\s*return \{/gm)];
  if (dicts.length === 0) throw new Error("_serialize_agent_run returns no dict literal");
  for (const dict of dicts) {
    const entries = objectEntries("_serialize_agent_run", bracedBody(issueRun, (dict.index ?? 0) + dict[0].length - 1));
    const value = entries.find(([key]) => key === "dispatch_wait")?.[1] ?? "";
    if (!value.startsWith("build_dispatch_wait(run,"))
      throw new Error(`_serialize_agent_run serves dispatch_wait as \`${value}\`, not build_dispatch_wait(run, ...)`);
  }
}

/**
 * Rust's runs-list row serves build_dispatch_wait's object as
 * dispatch_wait: the shape copies `extras.dispatch_wait`, and the handler's
 * `extras_for` (which both run renderers call) fills it from the builder.
 */
function rustDispatchWaitWired(shapeSource: string, handlerSource: string): void {
  if (!/\n\s+dispatch_wait: extras\.dispatch_wait\.clone\(\),\n/.test(shapeSource))
    throw new Error("run_to_representation does not copy extras.dispatch_wait");
  const start = handlerSource.indexOf("async fn extras_for(");
  if (start < 0) throw new Error("extras_for not found");
  const extrasFor = handlerSource.slice(start, handlerSource.indexOf("\n}\n", start));
  if (!/\n\s+let dispatch_wait =\s+pidash_services::domain::issue_assignment::build_dispatch_wait\(/.test(extrasFor))
    throw new Error("extras_for does not build dispatch_wait with build_dispatch_wait");
  if (!/Ok\(shape::AgentRunExtras \{[^}]*\n\s+dispatch_wait,\n\s*\}\)/.test(extrasFor))
    throw new Error("extras_for does not return the built dispatch_wait");
  for (const renderer of ["render_detail", "render_list_row"]) {
    const at = handlerSource.indexOf(`async fn ${renderer}(`);
    const body = at < 0 ? "" : handlerSource.slice(at, handlerSource.indexOf("\n}\n", at));
    if (!/let extras = extras_for\(/.test(body))
      throw new Error(`${renderer} does not take its extras from extras_for`);
  }
}

/** The queued pinned runs-list row and issue run Django serves. */
function djangoQueuedPinnedRuns(
  assignmentSource: string,
  wait: Payload = busyRunnerWait,
  pin: Payload = queuedPin
): { listRow: Payload; issueRun: Payload } {
  const dispatchWait = assemble(pythonReturnedKeys(assignmentSource, "build_dispatch_wait"), wait);
  djangoDispatchWaitWired(djangoRunSerializer, djangoIssueSerializer);
  return {
    listRow: { ...djangoListRow, ...pin, dispatch_wait: dispatchWait },
    issueRun: { ...djangoIssueRun, ...pin, status: "queued", dispatch_wait: dispatchWait },
  };
}

/** The queued pinned runs-list row Rust serves. */
function rustQueuedPinnedRow(
  assignmentSource: string,
  wait: Payload = busyRunnerWait,
  pin: Payload = queuedPin
): Payload {
  const dispatchWait = assemble(rustReturnedJsonKeys(assignmentSource, "build_dispatch_wait"), wait);
  rustDispatchWaitWired(rustRunShape, rustRunsHandler);
  return { ...rustListRow, ...pin, dispatch_wait: dispatchWait };
}

const djangoQueued = djangoQueuedPinnedRuns(djangoAssignment);
const rustQueuedRow = rustQueuedPinnedRow(rustAssignment);
const djangoPaused = djangoQueuedPinnedRuns(djangoAssignment, pausedLocalityWait, queuedLocalityPin);
const rustPausedRow = rustQueuedPinnedRow(rustAssignment, pausedLocalityWait, queuedLocalityPin);
// Every issue run and runs-list row under test: issue runs with and
// without live state, null waits, a busy
// dedicated wait and a paused locality wait. (Rust's issue run has no
// dispatch_wait.)
const issueRuns = [
  djangoIssueRun,
  rustIssueRun,
  djangoIssueRunNoLive,
  rustIssueRunNoLive,
  djangoQueued.issueRun,
  djangoPaused.issueRun,
];
const listRows = [
  ...djangoListRows,
  rustListRow,
  djangoQueued.listRow,
  rustQueuedRow,
  djangoPaused.listRow,
  rustPausedRow,
];

describe("run payloads as the serializers produce them", () => {
  it("drops a field from the Django runs-list row when AgentRunSerializer drops it", () => {
    const withoutPrompt = djangoRunSerializer.replace(/(class AgentRunSerializer\b[\s\S]*?)\n\s+"prompt",/, "$1");
    expect(withoutPrompt).not.toBe(djangoRunSerializer);
    const row = djangoRunRow(withoutPrompt, djangoListRow);
    expect(row).not.toHaveProperty("prompt");
    expect(AgentRun.safeParse(row).success).toBe(false);
  });

  it("drops a pod_detail field from the Django runs-list row when PodMiniSerializer drops it", () => {
    const withoutIdentifier = djangoRunSerializer.replace(
      /(class PodMiniSerializer\b[\s\S]*?fields = \[[^\]]*?), "project_identifier"/,
      "$1"
    );
    expect(withoutIdentifier).not.toBe(djangoRunSerializer);
    const row = djangoRunRow(withoutIdentifier, djangoListRow);
    expect(row.pod_detail).not.toHaveProperty("project_identifier");
    expect(AgentRun.safeParse(row).success).toBe(false);
  });

  it("drops a pod_detail field from the Rust runs-list row when POD_MINI_WIRE_FIELDS drops it", () => {
    const withoutIdentifier = rustPodShape.replace(
      /(pub const POD_MINI_WIRE_FIELDS: \[&str; )5(\] =\s*\[[^\]]*?), "project_identifier"/,
      (_, head: string, list: string) => `${head}4${list}`
    );
    expect(withoutIdentifier).not.toBe(rustPodShape);
    const row = rustRunRow(withoutIdentifier);
    expect(row.pod_detail).not.toHaveProperty("project_identifier");
    expect(AgentRun.safeParse(row).success).toBe(false);
  });

  it("drops a live-state key from the Django issue run when its serializer drops it", () => {
    const withoutSummary = djangoIssueSerializer.replace(
      /(def _serialize_agent_live_state\b[\s\S]*?)\n\s+"last_event_summary": [^\n]*/,
      "$1"
    );
    expect(withoutSummary).not.toBe(djangoIssueSerializer);
    const run = djangoIssueRunFrom(withoutSummary);
    expect(run.live_state).not.toHaveProperty("last_event_summary");
    expect(AgentRunSummary.safeParse(run).success).toBe(false);
  });

  it("pins how Django nulls live state when it is disabled", () => {
    expect(djangoLiveStateNullPins(djangoIssueSerializer)).toEqual([]);
    // These pins read source text, so they cannot see every widened
    // condition. What Django and Rust actually send is checked by the
    // contract test app_issues/test_issue_agent_health.py
    // test_issue_detail_latest_run_nulls_live_state_when_it_is_active and
    // the Django test
    // test_issue_agent_status_nulls_latest_run_live_state_when_it_is_the_active_run.
    const widened = djangoIssueSerializer.replace(
      "include_live_state=active_run is None)",
      "include_live_state=active_run is None or latest_run is not None)"
    );
    expect(widened).not.toBe(djangoIssueSerializer);
    expect(djangoLiveStateNullPins(widened)).toEqual([
      "latest_run is serialized with include_live_state=active_run is None",
    ]);
    // Each pin still fails on a change Python would run differently.
    const changes: [string, string, string][] = [
      ["live_state = None\n", "live_state = run.runner\n", "_serialize_agent_run starts live_state at None"],
      [
        "live_state = None\n        if include_live_state and run.runner_id is not None:",
        "live_state = None if include_live_state and run.runner_id is not None else run.runner\n        if False:",
        "_serialize_agent_run starts live_state at None",
      ],
      [
        "self._serialize_agent_live_state(live_state)",
        "self._serialize_agent_live_state(run.runner.live_state)",
        "the live_state entry is built from live_state",
      ],
      [
        "if state is None:\n            return None",
        "if state is None:\n            return {}",
        "_serialize_agent_live_state returns None for None",
      ],
    ];
    for (const [before, after, pin] of changes) {
      const changed = djangoIssueSerializer.replace(before, after);
      expect(changed, before).not.toBe(djangoIssueSerializer);
      expect(djangoLiveStateNullPins(changed)).toEqual([pin]);
    }
  });

  it("keeps the live-state null pins through a reformat of issue.py", () => {
    // What black emits for the same code at a narrower line length, with
    // magic trailing commas, single quotes and comments: the behaviour is
    // unchanged, so every pin must still hold.
    const reformats: [string, string][] = [
      [
        '"latest_run": self._serialize_agent_run(latest_run, include_live_state=active_run is None),',
        "'latest_run': self._serialize_agent_run(\n                latest_run,\n                include_live_state=active_run  is  None,  # disabled while a run is active\n            ),",
      ],
      [
        "live_state = None\n        if include_live_state and ",
        "live_state = None  # off unless asked\n\n        if include_live_state and ",
      ],
      [
        '"live_state": self._serialize_agent_live_state(live_state),',
        '"live_state": self._serialize_agent_live_state(\n                live_state,\n            ),',
      ],
      [
        "def _serialize_agent_live_state(self, state):\n        if state is None:\n            return None",
        "def _serialize_agent_live_state(\n        self,\n        state,\n    ):\n        if state is None:\n            return None  # nothing observed",
      ],
    ];
    for (const [before, after] of reformats) {
      const reformatted = djangoIssueSerializer.replace(before, after);
      expect(reformatted, before).not.toBe(djangoIssueSerializer);
      expect(djangoLiveStateNullPins(reformatted), before).toEqual([]);
    }
  });

  it("sends live_state as an explicit null from both backends when it is disabled", () => {
    for (const run of [djangoIssueRunNoLive, rustIssueRunNoLive]) {
      expect(run).toHaveProperty("live_state", null);
      expect(AgentRunSummary.safeParse(run).error?.issues).toBeUndefined();
      // A client that made live_state non-nullable must fail this guard.
      const strict = z.extend(AgentRunSummary, { live_state: AgentLiveState });
      expect(strict.safeParse(run).success).toBe(false);
    }
    expect(Object.keys(rustIssueRunNoLive)).toEqual(rustIssueKeys);
  });

  it("fails when the Rust replay without live state omits the key", () => {
    // What `skip_serializing_if = "Option::is_none"` on live_state would emit.
    const omitted = rustIssueSerializer.replace(
      new RegExp(`(fn ${rustRunWithoutLiveStateTest}\\(\\)[\\s\\S]*?),\\\\"live_state\\\\":null`),
      "$1"
    );
    expect(omitted).not.toBe(rustIssueSerializer);
    const run = rustIssueRunFrom(omitted, rustRunWithoutLiveStateTest);
    expect(run).not.toHaveProperty("live_state");
    expect(AgentRunSummary.safeParse(run).success).toBe(false);
  });

  it("drops a live-state key from the Rust issue run when its replay drops it", () => {
    const withoutObserved = rustIssueSerializer.replace(/\\"observed_run_id\\":\\"[0-9a-f-]+\\",/, "");
    expect(withoutObserved).not.toBe(rustIssueSerializer);
    const run = rustIssueRunFrom(withoutObserved);
    expect(run.live_state).not.toHaveProperty("observed_run_id");
    expect(AgentRunSummary.safeParse(run).success).toBe(false);
  });

  it("drops a dispatch_wait key from Django's queued pinned run when build_dispatch_wait drops it", () => {
    const withoutName = djangoAssignment.replace(/(def build_dispatch_wait\b[\s\S]*?)\n\s+"runner_name": [^\n]*/, "$1");
    expect(withoutName).not.toBe(djangoAssignment);
    const { listRow, issueRun } = djangoQueuedPinnedRuns(withoutName);
    expect(listRow.dispatch_wait).not.toHaveProperty("runner_name");
    expect(AgentRun.safeParse(listRow).success).toBe(false);
    expect(AgentRunSummary.safeParse(issueRun).success).toBe(false);
  });

  it("drops a dispatch_wait key from Rust's queued pinned row when build_dispatch_wait drops it", () => {
    // Matches rustfmt's one-key-per-line form, `        "runner_name": runner_name,`,
    // in both json! branches; a reformat makes the not.toBe check below throw.
    const withoutName = rustAssignment.replaceAll(/\n\s+"runner_name": runner_name,/g, "");
    expect(withoutName).not.toBe(rustAssignment);
    const row = rustQueuedPinnedRow(withoutName);
    expect(row.dispatch_wait).not.toHaveProperty("runner_name");
    expect(AgentRun.safeParse(row).success).toBe(false);
  });

  it("fails when Django's runs-list serializer stops taking dispatch_wait from build_dispatch_wait", () => {
    // The field stays listed, but get_dispatch_wait no longer serves the
    // builder's object, so a queued pin would reach the client as null.
    const returnsNone = djangoRunSerializer.replace(
      /(def get_dispatch_wait\b[\s\S]*?)return build_dispatch_wait\(run, viewer=viewer\)/,
      "$1return None"
    );
    expect(returnsNone).not.toBe(djangoRunSerializer);
    expect(() => djangoDispatchWaitWired(returnsNone, djangoIssueSerializer)).toThrow();
    const earlyNone = djangoRunSerializer.replace(
      /(def get_dispatch_wait\(self, run: AgentRun\):\n)/,
      '$1        if run.pin_kind == "dedicated":\n            return None\n'
    );
    expect(earlyNone).not.toBe(djangoRunSerializer);
    expect(() => djangoDispatchWaitWired(earlyNone, djangoIssueSerializer)).toThrow();
  });

  it("fails when Django's issue serializer stops taking dispatch_wait from build_dispatch_wait", () => {
    const nulled = djangoIssueSerializer.replace(
      /"dispatch_wait": build_dispatch_wait\(run, viewer=viewer\),/,
      '"dispatch_wait": None,'
    );
    expect(nulled).not.toBe(djangoIssueSerializer);
    expect(() => djangoDispatchWaitWired(djangoRunSerializer, nulled)).toThrow();
  });

  it("fails when Rust's runs-list row stops taking dispatch_wait from build_dispatch_wait", () => {
    // The shape keeps the key, but renders null instead of the extras value.
    const shapeNulled = rustRunShape.replace(
      /dispatch_wait: extras\.dispatch_wait\.clone\(\),/,
      "dispatch_wait: Value::Null,"
    );
    expect(shapeNulled).not.toBe(rustRunShape);
    expect(() => rustDispatchWaitWired(shapeNulled, rustRunsHandler)).toThrow();
    // The handler fills the extras with null instead of the builder's object.
    const handlerNulled = rustRunsHandler.replace(
      /(Ok\(shape::AgentRunExtras \{[^}]*?)dispatch_wait,/,
      "$1dispatch_wait: serde_json::Value::Null,"
    );
    expect(handlerNulled).not.toBe(rustRunsHandler);
    expect(() => rustDispatchWaitWired(rustRunShape, handlerNulled)).toThrow();
  });

  it("reads a one-line Rust build_dispatch_wait branch and fails its key-set check", () => {
    // The locality branch shortened to a valid one-line object: it must be
    // read (and fail the key check), not skipped in favour of the other branch.
    const oneLine = rustAssignment.replace(
      /(pub async fn build_dispatch_wait\([\s\S]*?)return Ok\(json!\(\{\n[\s\S]*?\n\s*\}\)\);/,
      '$1return Ok(json!({"reason": reason}));'
    );
    expect(oneLine).not.toBe(rustAssignment);
    expect(() => rustReturnedJsonKeys(oneLine, "build_dispatch_wait")).toThrow();
  });

  it("fails when a later Django build_dispatch_wait return drops a key", () => {
    // build_dispatch_wait split into a locality return and a dedicated
    // return: the first keeps every key, the later one omits runner_name.
    const builder = djangoAssignment.slice(djangoAssignment.indexOf("def build_dispatch_wait("));
    const full = /\n {4}return \{\n[\s\S]*?\n {4}\}\n/.exec(builder)?.[0];
    if (!full) throw new Error("build_dispatch_wait has no multiline return");
    const early = full.replaceAll("\n    ", "\n        ");
    const late = full.replace(/\n\s+"runner_name": [^\n]*/, "");
    expect(late).not.toBe(full);
    const split = djangoAssignment.replace(full, `\n    if run.pin_kind != PinKind.DEDICATED:${early}${late}`);
    expect(split).not.toBe(djangoAssignment);
    expect(() => pythonReturnedKeys(split, "build_dispatch_wait")).toThrow();
  });

  it("fails when a Django build_dispatch_wait branch returns a dict it cannot inspect", () => {
    // A locality return that builds its payload in a variable (and omits
    // runner_name): it must be rejected, not skipped in favour of the literal.
    const builder = djangoAssignment.slice(djangoAssignment.indexOf("def build_dispatch_wait("));
    const full = /\n {4}return \{\n[\s\S]*?\n {4}\}\n/.exec(builder)?.[0];
    if (!full) throw new Error("build_dispatch_wait has no multiline return");
    const payload = full.replace(/\n\s+"runner_name": [^\n]*/, "").replaceAll("\n    ", "\n        ");
    const viaVariable = payload.replace("\n        return {", "\n        payload = {") + "        return payload\n";
    const split = djangoAssignment.replace(full, `\n    if run.pin_kind != PinKind.DEDICATED:${viaVariable}${full}`);
    expect(split).not.toBe(djangoAssignment);
    expect(() => pythonReturnedKeys(split, "build_dispatch_wait")).toThrow(/cannot inspect/);
  });

  it("fails when a Rust build_dispatch_wait branch uses brace-delimited json! {}", () => {
    // `json! {{...}}` is valid Rust; it must be rejected, not skipped.
    const braced = rustAssignment.replace(
      /(pub async fn build_dispatch_wait\([\s\S]*?)return Ok\(json!\(\{\n([\s\S]*?)\n(\s*)\}\)\);/,
      (_, head: string, entries: string, indent: string) =>
        `${head}return Ok(json! {{\n${entries.replace(/\n\s+"runner_name": runner_name,/, "")}\n${indent}}});`
    );
    expect(braced).not.toBe(rustAssignment);
    expect(() => rustReturnedJsonKeys(braced, "build_dispatch_wait")).toThrow(/cannot inspect/);
  });

  it("fails when a multiline Rust json! entry uses key syntax it cannot read", () => {
    const parenthesised = rustAssignment.replace(/(\n(\s+)"releasable": releasable,\n)/, '$1$2("extra"): false,\n');
    expect(parenthesised).not.toBe(rustAssignment);
    expect(() => rustReturnedJsonKeys(parenthesised, "build_dispatch_wait")).toThrow();
  });

  it("accepts Rust build_dispatch_wait branches that list the same keys in another order", () => {
    const reordered = rustAssignment.replace(
      /(return Ok\(json!\(\{\n)(\s+"reason": reason,\n)(\s+"pin_kind": run\.pin_kind,\n)/,
      "$1$3$2"
    );
    expect(reordered).not.toBe(rustAssignment);
    expect([...rustReturnedJsonKeys(reordered, "build_dispatch_wait")].sort()).toEqual(
      [...rustReturnedJsonKeys(rustAssignment, "build_dispatch_wait")].sort()
    );
  });

  it("both builders serve runner_name: null for a pin whose runner was deleted", () => {
    // Rust's "dispatching" arm; Django's `runner_name = None` branch.
    expect(djangoAssignment).toMatch(/runner_name = None/);
    expect(rustAssignment).toMatch(/None => \(None, "dispatching"/);
  });

  // Known gap, tracked as a follow-up: DispatchWait.runner_name is required
  // non-null, so a deleted-runner pin fails parsing. `it.fails` states the
  // wanted behaviour; once the contract accepts null this reports an
  // unexpected pass and must become a plain `it`.
  it("parses a pin whose runner was deleted (runner_name: null)", () => {
    const deletedRunnerRow = { ...rustQueuedRow, dispatch_wait: { ...busyRunnerWait, runner_name: null } };
    expect(AgentRun.safeParse(deletedRunnerRow).error?.issues).toBeUndefined();
  });

  it("values the paused locality wait the way both builders emit it", () => {
    // Locality branch: expires_at is null (Django `expires_at = None`, Rust
    // `Value::Null`); pause_reason is passed through only with runner_paused.
    expect(djangoAssignment).toMatch(/expires_at = None\n/);
    expect(djangoAssignment).toMatch(/"pause_reason": pause_reason if reason == "runner_paused" else None,/);
    expect(rustAssignment).toMatch(/"expires_at": Value::Null,/);
    expect(rustAssignment).toMatch(/"pause_reason": pause_reason\.filter\(\|_\| reason == "runner_paused"\),/);
    for (const wait of [djangoPaused.listRow.dispatch_wait, rustPausedRow.dispatch_wait] as Payload[]) {
      expect(wait).toMatchObject({ reason: "runner_paused", pin_kind: "locality", expires_at: null });
      expect(typeof wait.pause_reason).toBe("string");
    }
  });

  it("reads every serializer source", () => {
    // The capture is current: it has exactly the serializer's fields.
    // Field order is not part of the wire, so compare sorted keys.
    for (const row of capturedRows) expect(Object.keys(row).sort()).toEqual([...djangoRunFields].sort());
    expect(Object.keys(rustIssueRun)).toEqual(rustIssueKeys);
    expect(djangoIssueKeys).toContain("live_state");
    expect(Object.keys(djangoIssueRun.live_state as Payload).sort()).toEqual(
      Object.keys(rustIssueRun.live_state as Payload).sort()
    );
    expect(djangoIssueKeys).not.toContain("queue_position");
    for (const row of djangoListRows) expect(row).not.toHaveProperty("queue_position");
    expect(rustListKeys).not.toContain("queue_position");
    expect(rustIssueKeys).not.toContain("queue_position");
  });

  it("parses the issue detail's embedded run from both backends", () => {
    for (const run of issueRuns) {
      const parsed = AgentRunSummary.safeParse(run);
      expect(parsed.error?.issues).toBeUndefined();
      expect(parsed.data?.dispatch_wait, "dispatch_wait survives parsing").toEqual(run.dispatch_wait);
    }
  });

  it("parses a runs-list item from both backends", () => {
    for (const row of listRows) {
      const parsed = AgentRun.safeParse(row);
      expect(parsed.error?.issues).toBeUndefined();
      expect(parsed.data?.dispatch_wait, "dispatch_wait survives parsing").toEqual(row.dispatch_wait);
    }
  });

  it("requires no key either backend does not send", () => {
    const missing = (schema: Schema, payload: Payload) => requiredKeys(schema).filter((key) => !(key in payload));
    for (const run of issueRuns) expect(missing(AgentRunSummary, run)).toEqual([]);
    for (const row of listRows) expect(missing(AgentRun, row)).toEqual([]);
  });

  it("models every key the backends send except the known ones it ignores", () => {
    // failure_reason drives the server's error_diagnostic; the issue-run
    // summary reads the diagnostic, while the run detail models the reason
    // too (the setup sample explains its own failure reasons). A new key
    // in this list must be modelled or listed here on purpose.
    const ignored = ["failure_reason"];
    for (const run of issueRuns) expect(unmodelledKeys(AgentRunSummary, run)).toEqual(ignored);
    for (const row of listRows) expect(unmodelledKeys(AgentRun, row)).toEqual([]);
  });

  // The files this guard imports from outside the package, repo-relative.
  const outside = [...guardSource.matchAll(/from "\.\.\/\.\.\/\.\.\/\.\.\/([^"?]+)(?:\?raw)?";/g)].map(
    (item) => item[1] ?? ""
  );

  it("makes Turbo re-run the test when a source it reads changes", () => {
    // These files live outside this package, so Turbo's default inputs
    // would replay a cached pass after a backend-only edit.
    expect(outside).toHaveLength(10);
    expect(apiClientTurbo.tasks.test.inputs).toEqual(
      expect.arrayContaining(["$TURBO_DEFAULT$", ...outside.map((path) => `$TURBO_ROOT$/${path}`)])
    );
  });

  it("makes web-new CI run the guard when a source it reads changes", () => {
    const pushPaths = [...webNewWorkflow.matchAll(/^ {6}- "([^"]+)"$/gm)].map((item) => item[1]);
    const prPattern = /pattern='([^']+)'/.exec(webNewWorkflow)?.[1];
    if (!prPattern) throw new Error("web-new.yml has no pull_request path pattern");
    const prFilter = new RegExp(prPattern);
    // The workflow file itself is matched by its own web-new*.yml entry.
    for (const path of outside.filter((item) => !item.startsWith(".github/"))) {
      expect(pushPaths).toContain(path);
      expect(prFilter.test(path), path).toBe(true);
    }
    expect(prFilter.test(".github/workflows/web-new.yml")).toBe(true);
  });

  it("does not require queue_position but still accepts it from older servers", () => {
    expect(requiredKeys(AgentRunSummary)).not.toContain("queue_position");
    expect(requiredKeys(AgentRun)).not.toContain("queue_position");
    expect(AgentRunSummary.safeParse({ ...djangoIssueRun, queue_position: 3 }).success).toBe(true);
    expect(AgentRun.safeParse({ ...djangoListRow, queue_position: null }).success).toBe(true);
  });
});
