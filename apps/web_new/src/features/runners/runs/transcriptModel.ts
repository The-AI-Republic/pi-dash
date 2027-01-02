// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Pure rendering model for the on-demand run transcript (PDASHOSS01-178).
// The runner's local history JSONL holds `codex_event` frames for every
// agent, plus lifecycle/approval/footer entries. Claude, Codex and Cursor
// frames are parsed into prose, tool calls and tool results; other agents
// fall back to a readable method + body block.

import type { RunTranscriptEntry } from "@open-dash/api-client";

export type TranscriptBlock =
  | { kind: "prose"; author: "assistant" | "user"; text: string }
  | { kind: "thinking"; text: string }
  | { kind: "toolCall"; name: string; input: string }
  | { kind: "toolResult"; name: string | null; output: string; isError: boolean }
  | { kind: "lifecycle"; state: string; detail: string | null }
  | { kind: "approval"; status: string; body: string }
  | { kind: "fallback"; label: string; body: string };

type JsonRecord = Record<string, unknown>;

const MAX_FALLBACK_BODY = 8_000;

function asRecord(value: unknown): JsonRecord | null {
  return typeof value === "object" && value !== null && !Array.isArray(value) ? (value as JsonRecord) : null;
}

function asString(value: unknown): string | null {
  return typeof value === "string" ? value : null;
}

function pretty(value: unknown): string {
  if (typeof value === "string") return value;
  try {
    return JSON.stringify(value, null, 2) ?? String(value);
  } catch {
    return String(value);
  }
}

function truncateBody(text: string): string {
  return text.length > MAX_FALLBACK_BODY ? `${text.slice(0, MAX_FALLBACK_BODY)}\n…` : text;
}

/** High-frequency delta streams are partial output; completed frames carry the final text. */
export function isDeltaMethod(method: string): boolean {
  if (method === "stream_event" || method.startsWith("stream_event/")) return true;
  const lower = method.toLowerCase();
  return lower.endsWith("delta") || lower.endsWith("/delta");
}

const NOISE_METHODS = new Set([
  "turn/started",
  "turn/completed",
  "turn/diff/updated",
  "turn/plan/updated",
  "thread/status/changed",
  "thread/tokenUsage/updated",
  "codex/event/token_count",
  "account/reauthRequired",
]);

function isNoiseMethod(method: string): boolean {
  if (method === "unknown") return true;
  if (method.startsWith("system/")) return true;
  // Muse passthrough records are session bookkeeping; its transcript-bearing
  // frames use the shared assistant/message + tool_call shapes.
  if (method.startsWith("muse/")) return true;
  return NOISE_METHODS.has(method);
}

function flattenContent(content: unknown): string {
  if (typeof content === "string") return content;
  if (Array.isArray(content)) {
    return content
      .map((part) => {
        const record = asRecord(part);
        if (record === null) return typeof part === "string" ? part : "";
        const text = asString(record["text"]);
        if (text !== null) return text;
        const inner = asString(record["content"]);
        if (inner !== null) return inner;
        return record["type"] === "tool_result" ? flattenContent(record["content"]) : pretty(part);
      })
      .filter((part) => part.trim() !== "")
      .join("\n");
  }
  if (content === null || content === undefined) return "";
  return pretty(content);
}

function formatToolInput(input: unknown): string {
  const record = asRecord(input);
  if (record !== null) {
    const command = record["command"];
    if (typeof command === "string") return command;
    if (Array.isArray(command)) return command.map((part) => String(part)).join(" ");
  }
  return pretty(input);
}

function toolInputName(toolName: string, input: unknown): string {
  const record = asRecord(input);
  const command = record?.["command"];
  if (typeof command === "string" && command.trim() !== "") return `${toolName} · ${command.trim()}`;
  return toolName;
}

function claudeMessageBlocks(
  params: JsonRecord,
  defaultAuthor: "assistant" | "user",
  toolNames: Map<string, string>
): TranscriptBlock[] {
  const role = asString(params["role"]);
  const author: "assistant" | "user" = role === "user" ? "user" : role === "assistant" ? "assistant" : defaultAuthor;
  const content = params["content"];
  if (typeof content === "string") {
    const text = content.trim();
    return text === "" ? [] : [{ kind: "prose", author, text: content }];
  }
  if (!Array.isArray(content)) {
    return content === undefined || content === null ? [] : [{ kind: "prose", author, text: pretty(content) }];
  }
  const blocks: TranscriptBlock[] = [];
  for (const part of content) {
    const record = asRecord(part);
    if (record === null) {
      if (typeof part === "string" && part.trim() !== "") blocks.push({ kind: "prose", author, text: part });
      continue;
    }
    const type = asString(record["type"]);
    switch (type) {
      case "text": {
        const text = asString(record["text"]);
        if (text !== null && text.trim() !== "") blocks.push({ kind: "prose", author, text });
        break;
      }
      case "thinking": {
        const text = asString(record["thinking"]) ?? asString(record["text"]);
        if (text !== null && text.trim() !== "") blocks.push({ kind: "thinking", text });
        break;
      }
      case "tool_use": {
        const id = asString(record["id"]);
        const name = asString(record["name"]) ?? "tool";
        if (id !== null) toolNames.set(id, name);
        blocks.push({
          kind: "toolCall",
          name: toolInputName(name, record["input"]),
          input: formatToolInput(record["input"]),
        });
        break;
      }
      case "tool_result": {
        const toolUseId = asString(record["tool_use_id"]);
        const name = asString(record["tool_name"]) ?? (toolUseId === null ? null : (toolNames.get(toolUseId) ?? null));
        const isError = record["is_error"] === true;
        blocks.push({
          kind: "toolResult",
          name,
          output: flattenContent(record["content"]),
          isError,
        });
        break;
      }
      default: {
        // Unknown content block: readable fallback.
        blocks.push({
          kind: "fallback",
          label: type === null ? "content block" : type,
          body: truncateBody(pretty(record)),
        });
        break;
      }
    }
  }
  return blocks;
}

function formatChanges(changes: unknown): string {
  if (!Array.isArray(changes)) return pretty(changes);
  return changes
    .map((change) => {
      const record = asRecord(change);
      if (record === null) return pretty(change);
      const path = asString(record["path"]) ?? "file";
      const kind = asString(record["kind"]);
      const diff = asString(record["diff"]);
      return [kind === null ? path : `${kind} ${path}`, diff ?? ""].filter((part) => part !== "").join("\n");
    })
    .join("\n\n");
}

function codexItemBlocks(
  phase: "started" | "completed",
  params: JsonRecord,
  seenToolCalls: Set<string>
): TranscriptBlock[] {
  const item = asRecord(params["item"]);
  if (item === null) {
    return phase === "completed" ? [{ kind: "fallback", label: "item", body: truncateBody(pretty(params)) }] : [];
  }
  const id = asString(item["id"]);
  const itemType = asString(item["type"]) ?? "item";
  const status = asString(item["status"]);
  switch (itemType) {
    case "agentMessage": {
      if (phase !== "completed") return [];
      const text = asString(item["text"]);
      return text !== null && text.trim() !== "" ? [{ kind: "prose", author: "assistant", text }] : [];
    }
    case "reasoning": {
      if (phase !== "completed") return [];
      const text = asString(item["text"]) ?? asString(item["summary"]) ?? flattenContent(item["content"]);
      return text.trim() !== "" ? [{ kind: "thinking", text }] : [];
    }
    case "commandExecution": {
      const commandValue = item["command"];
      const command = Array.isArray(commandValue)
        ? commandValue.map((part) => String(part)).join(" ")
        : (asString(commandValue) ?? "");
      const cwd = asString(item["cwd"]);
      const input = cwd !== null && cwd !== "" ? `${command}\n\ncwd: ${cwd}` : command;
      const blocks: TranscriptBlock[] = [];
      if (phase === "started") {
        if (id !== null) seenToolCalls.add(id);
        if (command !== "" || input !== "") blocks.push({ kind: "toolCall", name: "Command", input });
        return blocks;
      }
      if (id === null || !seenToolCalls.has(id)) {
        blocks.push({ kind: "toolCall", name: "Command", input });
      }
      const output =
        asString(item["aggregatedOutput"]) ?? asString(item["output"]) ?? flattenContent(item["content"]) ?? "";
      const exitCode = item["exitCode"];
      const isError = status === "failed" || status === "errored" || (typeof exitCode === "number" && exitCode !== 0);
      const suffix = typeof exitCode === "number" ? `\n[exit code ${exitCode}]` : "";
      blocks.push({
        kind: "toolResult",
        name: "Command",
        output: `${output}${suffix}`.trimStart(),
        isError,
      });
      return blocks;
    }
    case "fileChange": {
      const body = formatChanges(item["changes"]);
      if (phase === "started") {
        if (id !== null) seenToolCalls.add(id);
        return [{ kind: "toolCall", name: "File change", input: body }];
      }
      const blocks: TranscriptBlock[] = [];
      if (id === null || !seenToolCalls.has(id)) {
        blocks.push({ kind: "toolCall", name: "File change", input: body });
      }
      blocks.push({ kind: "toolResult", name: "File change", output: body, isError: status === "failed" });
      return blocks;
    }
    case "mcpToolCall": {
      const server = asString(item["server"]) ?? "mcp";
      const tool = asString(item["tool"]) ?? "tool";
      const name = `${server}.${tool}`;
      const input = pretty(item["arguments"] ?? {});
      if (phase === "started") {
        if (id !== null) seenToolCalls.add(id);
        return [{ kind: "toolCall", name, input }];
      }
      const blocks: TranscriptBlock[] = [];
      if (id === null || !seenToolCalls.has(id)) blocks.push({ kind: "toolCall", name, input });
      const error = item["error"];
      const result = item["result"];
      blocks.push({
        kind: "toolResult",
        name,
        output: error !== undefined && error !== null ? pretty(error) : pretty(result ?? ""),
        isError: error !== undefined && error !== null ? true : status === "failed",
      });
      return blocks;
    }
    case "webSearch": {
      const query = asString(item["query"]) ?? pretty(item);
      if (phase === "started") {
        if (id !== null) seenToolCalls.add(id);
        return [{ kind: "toolCall", name: "Web search", input: query }];
      }
      const blocks: TranscriptBlock[] = [];
      if (id === null || !seenToolCalls.has(id)) blocks.push({ kind: "toolCall", name: "Web search", input: query });
      blocks.push({
        kind: "toolResult",
        name: "Web search",
        output: pretty(item["result"] ?? ""),
        isError: status === "failed",
      });
      return blocks;
    }
    default: {
      if (phase === "started") {
        if (id !== null) seenToolCalls.add(id);
        return [{ kind: "toolCall", name: itemType, input: pretty(item) }];
      }
      return [{ kind: "toolResult", name: itemType, output: truncateBody(pretty(item)), isError: status === "failed" }];
    }
  }
}

function cursorToolCallBlocks(phase: "started" | "completed", params: JsonRecord): TranscriptBlock[] {
  const toolCall = asRecord(params["tool_call"]);
  const [rawName, payload] =
    toolCall === null || Object.keys(toolCall).length === 0 ? ["tool", null] : Object.entries(toolCall)[0]!;
  const payloadRecord = asRecord(payload);
  const name = (asString(payloadRecord?.["name"]) ?? rawName) || "tool";
  if (phase === "started") {
    const input =
      payloadRecord?.["args"] ?? payloadRecord?.["arguments"] ?? payloadRecord?.["input"] ?? payloadRecord ?? params;
    return [{ kind: "toolCall", name, input: pretty(input) }];
  }
  const result = payloadRecord?.["result"] ?? payload;
  const isError = asRecord(result)?.["error"] !== undefined || payloadRecord?.["isError"] === true;
  return [{ kind: "toolResult", name, output: truncateBody(pretty(result ?? "")), isError }];
}

function fallbackBlock(method: string, params: unknown): TranscriptBlock {
  return {
    kind: "fallback",
    label: method === "" ? "frame" : method,
    body: truncateBody(pretty(params)),
  };
}

function frameBlocks(
  method: string,
  params: unknown,
  toolNames: Map<string, string>,
  seenToolCalls: Set<string>
): TranscriptBlock[] {
  if (isDeltaMethod(method) || isNoiseMethod(method)) return [];
  const record = asRecord(params) ?? {};
  switch (method) {
    case "assistant/message":
      return claudeMessageBlocks(record, "assistant", toolNames);
    case "user/toolResult":
    case "user/message":
      return claudeMessageBlocks(record, "user", toolNames);
    case "item/started":
      return codexItemBlocks("started", record, seenToolCalls);
    case "item/completed":
      return codexItemBlocks("completed", record, seenToolCalls);
    case "tool_call/started":
      return cursorToolCallBlocks("started", record);
    case "tool_call/completed":
      return cursorToolCallBlocks("completed", record);
    default:
      return [fallbackBlock(method, params)];
  }
}

/**
 * Turn the runner's raw history entries (JSONL records) into ordered,
 * renderable blocks. Unknown entries are skipped; unknown frames become
 * a readable fallback block.
 */
export function buildTranscriptBlocks(entries: readonly RunTranscriptEntry[]): TranscriptBlock[] {
  const blocks: TranscriptBlock[] = [];
  const toolNames = new Map<string, string>();
  const seenToolCalls = new Set<string>();
  for (const entry of entries) {
    const record = asRecord(entry);
    if (record === null) continue;
    const kind = asString(record["kind"]);
    if (kind === "header") continue;
    if (kind === "lifecycle") {
      const state = asString(record["state"]) ?? "lifecycle";
      blocks.push({ kind: "lifecycle", state, detail: asString(record["detail"]) });
      continue;
    }
    if (kind === "approval") {
      blocks.push({
        kind: "approval",
        status: asString(record["status"]) ?? "approval",
        body: truncateBody(pretty(record["payload"] ?? {})),
      });
      continue;
    }
    if (kind === "footer") {
      const finalStatus = asString(record["final_status"]) ?? "finished";
      const error = asString(record["error"]);
      blocks.push({ kind: "lifecycle", state: `completed: ${finalStatus}`, detail: error });
      continue;
    }
    if (kind === "codex_event") {
      const method = asString(record["method"]) ?? "";
      blocks.push(...frameBlocks(method, record["params"], toolNames, seenToolCalls));
      continue;
    }
    // Unrecognized history record: show a compact readable line.
    blocks.push({ kind: "fallback", label: kind === null ? "entry" : kind, body: truncateBody(pretty(record)) });
  }
  return blocks;
}
