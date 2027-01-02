// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// On-demand run transcript viewer (PDASHOSS01-178). Renders the runner's
// local history entries as prompt, agent prose, thinking, tool calls and
// tool results in order. Pure presentation over `transcriptModel`.

import type { RunTranscriptEntry } from "@open-dash/api-client";
import * as React from "react";

import { buildTranscriptBlocks, type TranscriptBlock } from "./transcriptModel.js";

export const TRANSCRIPT_TRUNCATED_TEXT = "This transcript was truncated because it is too large.";
export const TRANSCRIPT_EMPTY_TEXT = "No transcript frames were recorded for this run.";

export interface TranscriptViewerProps {
  prompt: string;
  entries: readonly RunTranscriptEntry[];
  truncated: boolean;
}

function BlockBody({ block }: { block: TranscriptBlock }): React.ReactElement {
  switch (block.kind) {
    case "prose":
      return (
        <div data-testid="transcript-block-prose" data-author={block.author} className="flex flex-col gap-(--space-1)">
          <span className="text-meta text-(--text-muted)">{block.author === "user" ? "User" : "Agent"}</span>
          <pre className="text-body m-0 rounded-(--radius-control) bg-(--subtle) p-(--space-2) whitespace-pre-wrap text-(--text)">
            {block.text}
          </pre>
        </div>
      );
    case "thinking":
      return (
        <details
          data-testid="transcript-block-thinking"
          className="rounded-(--radius-control) border border-(--border) p-(--space-2)"
        >
          <summary className="text-meta cursor-pointer text-(--text-muted)">Thinking</summary>
          <pre className="text-meta m-0 mt-(--space-1) whitespace-pre-wrap text-(--text-muted)">{block.text}</pre>
        </details>
      );
    case "toolCall":
      return (
        <div data-testid="transcript-block-tool-call" className="flex flex-col gap-(--space-1)">
          <span className="text-meta font-medium text-(--text)" data-testid="transcript-tool-call-name">
            Tool call · {block.name}
          </span>
          <pre className="text-meta m-0 rounded-(--radius-control) bg-(--subtle) p-(--space-2) whitespace-pre-wrap text-(--text)">
            {block.input}
          </pre>
        </div>
      );
    case "toolResult":
      return (
        <div data-testid="transcript-block-tool-result" className="flex flex-col gap-(--space-1)">
          <span
            className={block.isError ? "text-meta font-medium text-(--danger)" : "text-meta font-medium text-(--text)"}
            data-testid="transcript-tool-result-name"
          >
            Tool result{block.name === null ? "" : ` · ${block.name}`}
            {block.isError ? " (error)" : ""}
          </span>
          <pre className="text-meta m-0 rounded-(--radius-control) bg-(--subtle) p-(--space-2) whitespace-pre-wrap text-(--text)">
            {block.output === "" ? "(no output)" : block.output}
          </pre>
        </div>
      );
    case "lifecycle":
      return (
        <p data-testid="transcript-block-lifecycle" className="text-meta text-(--text-muted)">
          {block.state}
          {block.detail === null ? "" : ` — ${block.detail}`}
        </p>
      );
    case "approval":
      return (
        <details
          data-testid="transcript-block-approval"
          className="rounded-(--radius-control) border border-(--border) p-(--space-2)"
        >
          <summary className="text-meta cursor-pointer text-(--text-muted)">Approval · {block.status}</summary>
          <pre className="text-meta m-0 mt-(--space-1) whitespace-pre-wrap">{block.body}</pre>
        </details>
      );
    case "fallback":
      return (
        <details
          data-testid="transcript-block-fallback"
          className="rounded-(--radius-control) border border-(--border) p-(--space-2)"
        >
          <summary className="text-meta font-mono cursor-pointer text-(--text-muted)">{block.label}</summary>
          <pre className="text-meta m-0 mt-(--space-1) whitespace-pre-wrap text-(--text)">{block.body}</pre>
        </details>
      );
  }
}

export function TranscriptViewer({ prompt, entries, truncated }: TranscriptViewerProps): React.ReactElement {
  const blocks = React.useMemo(() => buildTranscriptBlocks(entries), [entries]);
  return (
    <div data-testid="run-transcript" className="flex flex-col gap-(--space-3)">
      {truncated ? (
        <p data-testid="transcript-truncated" className="text-meta text-(--warning)">
          {TRANSCRIPT_TRUNCATED_TEXT}
        </p>
      ) : null}
      {prompt.trim() === "" ? null : (
        <section aria-label="Prompt">
          <h3 className="text-meta text-(--text-muted)">Prompt</h3>
          <pre
            data-testid="transcript-prompt"
            className="text-body m-0 mt-(--space-1) rounded-(--radius-control) bg-(--subtle) p-(--space-2) whitespace-pre-wrap text-(--text)"
          >
            {prompt}
          </pre>
        </section>
      )}
      {blocks.length === 0 ? (
        <p data-testid="transcript-empty" className="text-body text-(--text-muted)">
          {TRANSCRIPT_EMPTY_TEXT}
        </p>
      ) : (
        <ol data-testid="transcript-blocks" className="flex list-none flex-col gap-(--space-3) p-0">
          {blocks.map((block, index) => (
            <li key={index}>
              <BlockBody block={block} />
            </li>
          ))}
        </ol>
      )}
    </div>
  );
}
