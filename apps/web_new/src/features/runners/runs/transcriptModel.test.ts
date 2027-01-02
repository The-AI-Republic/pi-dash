// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Transcript viewer model (PDASHOSS01-178): Claude, Codex, Cursor and
// fallback frame parsing, delta filtering and ordering.
import { describe, expect, it } from "vitest";

import { buildTranscriptBlocks, isDeltaMethod } from "./transcriptModel.js";

const frame = (method: string, params: unknown) => ({
  kind: "codex_event",
  ts: "2027-01-02T00:00:00Z",
  method,
  params,
});

describe("Claude frames", () => {
  it("renders prose, thinking, tool calls and results in order", () => {
    const blocks = buildTranscriptBlocks([
      { kind: "header", run_id: "r", prompt_preview: "fix it" },
      frame("assistant/message", {
        role: "assistant",
        content: [
          { type: "thinking", thinking: "let me look" },
          { type: "text", text: "I'll run the tests." },
          { type: "tool_use", id: "tu_1", name: "Bash", input: { command: "pnpm test" } },
        ],
      }),
      frame("user/toolResult", {
        role: "user",
        content: [{ type: "tool_result", tool_use_id: "tu_1", content: "2 passed", is_error: false }],
      }),
      frame("assistant/message", { role: "assistant", content: [{ type: "text", text: "All green." }] }),
    ]);
    expect(blocks.map((block) => block.kind)).toEqual(["thinking", "prose", "toolCall", "toolResult", "prose"]);
    expect(blocks[0]).toMatchObject({ kind: "thinking", text: "let me look" });
    expect(blocks[1]).toMatchObject({ kind: "prose", author: "assistant", text: "I'll run the tests." });
    expect(blocks[2]).toMatchObject({ kind: "toolCall", name: "Bash · pnpm test", input: "pnpm test" });
    expect(blocks[3]).toMatchObject({ kind: "toolResult", name: "Bash", output: "2 passed", isError: false });
    expect(blocks[4]).toMatchObject({ kind: "prose", text: "All green." });
  });

  it("flattens tool_result content blocks and marks errors", () => {
    const blocks = buildTranscriptBlocks([
      frame("assistant/message", {
        content: [{ type: "tool_use", id: "t1", name: "Read", input: { file_path: "/a" } }],
      }),
      frame("user/toolResult", {
        content: [
          {
            type: "tool_result",
            tool_use_id: "t1",
            is_error: true,
            content: [
              { type: "text", text: "no such file" },
              { type: "text", text: "check the path" },
            ],
          },
        ],
      }),
    ]);
    expect(blocks[1]).toMatchObject({
      kind: "toolResult",
      name: "Read",
      isError: true,
      output: "no such file\ncheck the path",
    });
  });
});

describe("Codex frames", () => {
  it("renders agent messages, commands and their output in order", () => {
    const blocks = buildTranscriptBlocks([
      frame("item/started", {
        item: { id: "it_1", type: "commandExecution", command: "git status", cwd: "/repo", status: "inProgress" },
      }),
      frame("item/completed", {
        item: {
          id: "it_1",
          type: "commandExecution",
          command: "git status",
          status: "completed",
          aggregatedOutput: "On branch main",
          exitCode: 0,
        },
      }),
      frame("item/completed", {
        item: { id: "it_2", type: "agentMessage", text: "Clean tree." },
      }),
    ]);
    expect(blocks.map((block) => block.kind)).toEqual(["toolCall", "toolResult", "prose"]);
    expect(blocks[0]).toMatchObject({ kind: "toolCall", name: "Command" });
    expect((blocks[0] as { input: string }).input).toContain("git status");
    expect(blocks[1]).toMatchObject({ kind: "toolResult", name: "Command", isError: false });
    expect((blocks[1] as { output: string }).output).toContain("On branch main");
    expect(blocks[2]).toMatchObject({ kind: "prose", author: "assistant", text: "Clean tree." });
  });

  it("emits a tool call from item/completed when item/started is absent", () => {
    const blocks = buildTranscriptBlocks([
      frame("item/completed", {
        item: { id: "it_9", type: "commandExecution", command: "ls", status: "failed", exitCode: 2, output: "boom" },
      }),
    ]);
    expect(blocks.map((block) => block.kind)).toEqual(["toolCall", "toolResult"]);
    expect(blocks[1]).toMatchObject({ kind: "toolResult", isError: true });
    expect((blocks[1] as { output: string }).output).toContain("boom");
  });

  it("renders file changes, MCP tool calls and reasoning", () => {
    const blocks = buildTranscriptBlocks([
      frame("item/started", {
        item: {
          id: "f1",
          type: "fileChange",
          status: "inProgress",
          changes: [{ path: "src/a.ts", kind: "update", diff: "@@ -1 +1 @@" }],
        },
      }),
      frame("item/completed", {
        item: { id: "f1", type: "fileChange", status: "completed", changes: [{ path: "src/a.ts" }] },
      }),
      frame("item/started", {
        item: { id: "m1", type: "mcpToolCall", server: "github", tool: "search", arguments: { q: "x" } },
      }),
      frame("item/completed", {
        item: { id: "m1", type: "mcpToolCall", server: "github", tool: "search", status: "completed", result: "1 hit" },
      }),
      frame("item/completed", { item: { id: "r1", type: "reasoning", text: "why" } }),
    ]);
    expect(blocks.map((block) => block.kind)).toEqual(["toolCall", "toolResult", "toolCall", "toolResult", "thinking"]);
    expect(blocks[0]).toMatchObject({ kind: "toolCall", name: "File change" });
    expect(blocks[2]).toMatchObject({ kind: "toolCall", name: "github.search" });
    expect(blocks[3]).toMatchObject({ kind: "toolResult", name: "github.search", output: "1 hit" });
    expect(blocks[4]).toMatchObject({ kind: "thinking", text: "why" });
  });
});

describe("Cursor and fallback frames", () => {
  it("renders Cursor tool_call frames", () => {
    const blocks = buildTranscriptBlocks([
      frame("assistant/message", { role: "assistant", content: [{ type: "text", text: "Reading." }] }),
      frame("tool_call/started", { call_id: "c1", tool_call: { readToolCall: { path: "README.md" } } }),
      frame("tool_call/completed", {
        call_id: "c1",
        tool_call: { readToolCall: { result: { success: { content: "hello" } } } },
      }),
    ]);
    expect(blocks.map((block) => block.kind)).toEqual(["prose", "toolCall", "toolResult"]);
    expect(blocks[1]).toMatchObject({ kind: "toolCall", name: "readToolCall" });
    expect((blocks[1] as { input: string }).input).toContain("README.md");
    expect((blocks[2] as { output: string }).output).toContain("hello");
  });

  it("skips delta and bookkeeping frames and falls back for unknown ones", () => {
    const blocks = buildTranscriptBlocks([
      frame("stream_event/content_block_delta", { event: { delta: { text: "x" } } }),
      frame("item/agentMessage/delta", { delta: "y" }),
      frame("item/commandExecution/outputDelta", { delta: "z" }),
      frame("turn/started", {}),
      frame("system/init", {}),
      frame("muse/session.run.linked", { event: "x" }),
      frame("someAgent/customFrame", { hello: "world" }),
      { kind: "lifecycle", state: "running", detail: "workspace ready" },
      { kind: "footer", final_status: "completed", error: null },
    ]);
    expect(blocks.map((block) => block.kind)).toEqual(["fallback", "lifecycle", "lifecycle"]);
    expect(blocks[0]).toMatchObject({ kind: "fallback", label: "someAgent/customFrame" });
    expect((blocks[0] as { body: string }).body).toContain("world");
    expect(blocks[1]).toMatchObject({ kind: "lifecycle", state: "running", detail: "workspace ready" });
    expect(blocks[2]).toMatchObject({ kind: "lifecycle", state: "completed: completed" });
  });

  it("recognises every delta spelling", () => {
    expect(isDeltaMethod("stream_event")).toBe(true);
    expect(isDeltaMethod("stream_event/content_block_delta")).toBe(true);
    expect(isDeltaMethod("item/agentMessage/delta")).toBe(true);
    expect(isDeltaMethod("item/reasoning/textDelta")).toBe(true);
    expect(isDeltaMethod("assistant/message")).toBe(false);
    expect(isDeltaMethod("item/completed")).toBe(false);
  });
});
