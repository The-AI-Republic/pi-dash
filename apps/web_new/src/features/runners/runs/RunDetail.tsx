// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Run detail pane (NEWFRONT-545, RUN-017–021). One pane for every run:
// identity, status and executor, the scheduler back-link, the full prompt,
// failure diagnostics, result, the cloud-execution panel, the event
// transcript and the cancel control. Data arrives from the parent hook so
// the pane itself stays pure and testable.

import { Badge, Button, Dialog, Spinner } from "@open-dash/kit";
import * as React from "react";

import type { AgentRun, RunTranscript } from "@open-dash/api-client";
import { isTerminalRun } from "../api/runs.js";
import {
  errorKindLabel,
  errorSourceTone,
  eventNarrative,
  eventTime,
  executorLabel,
  executorTone,
  hasFailure,
  resultJson,
  resultSummary,
} from "./runsModel.js";
import { RunStatusBadge } from "./RunStatusBadge.js";
import { TranscriptViewer } from "./TranscriptViewer.js";

export const RUN_DETAIL_NONE_TEXT = "Choose a run from the list to see its transcript.";
export const RUN_DETAIL_LOADING_TEXT = "Fetching this run’s transcript…";
export const RUN_DETAIL_UNAVAILABLE_TEXT =
  "No run with this id is reachable here. Check the address, or pick another run from the list.";
export const RUN_CANCEL_TITLE = "Cancel run?";
export const RUN_CANCEL_LOCAL_BODY =
  "The runner receives a stop request and ends the run as soon as it can acknowledge it.";
export const RUN_CANCEL_FAILED_TITLE = "Couldn't cancel run";
export const RUN_CANCEL_FAILED = "The run is still active. Try again.";

/** Transcript section copy (PDASHOSS01-178). */
export const RUN_VIEW_TRANSCRIPT_TEXT = "View transcript";
export const RUN_TRANSCRIPT_LOADING_TEXT = "Fetching transcript from the runner…";
export const RUN_TRANSCRIPT_ERROR_TEXT = "Couldn't fetch the transcript. Try again.";
export const TRANSCRIPT_OFFLINE_TEXT = "The runner is offline. Try again when the dev machine is online.";
export const TRANSCRIPT_TOO_OLD_TEXT = "The runner is too old to share transcripts. Update the runner and try again.";
export const TRANSCRIPT_TIMED_OUT_TEXT = "The runner did not answer in time. Try again.";
export const TRANSCRIPT_UNAVAILABLE_TEXT = "This transcript is no longer available on the runner.";

/** Cancelling makes sense until the run settles or a request already exists. */
export function canCancelRun(run: Pick<AgentRun, "status">): boolean {
  return !isTerminalRun(run.status) && run.status !== "cancel_requested";
}

function TranscriptResultView({ result, prompt }: { result: RunTranscript; prompt: string }): React.ReactElement {
  switch (result.state) {
    case "available":
      return <TranscriptViewer prompt={prompt} entries={result.entries} truncated={result.truncated} />;
    case "no_longer_available":
      return (
        <p data-testid="transcript-no-longer-available" className="text-body text-(--text-muted)">
          {result.detail ?? TRANSCRIPT_UNAVAILABLE_TEXT}
        </p>
      );
    case "runner_offline":
      return (
        <p data-testid="transcript-runner-offline" className="text-body text-(--text-muted)">
          {TRANSCRIPT_OFFLINE_TEXT}
        </p>
      );
    case "runner_too_old":
      return (
        <p data-testid="transcript-runner-too-old" className="text-body text-(--text-muted)">
          {TRANSCRIPT_TOO_OLD_TEXT}
        </p>
      );
    case "timed_out":
      return (
        <p data-testid="transcript-timed-out" className="text-body text-(--text-muted)">
          {TRANSCRIPT_TIMED_OUT_TEXT}
        </p>
      );
  }
}

export interface RunDetailProps {
  state: "none" | "loading" | "loaded" | "unavailable";
  run: AgentRun | null;
  cancelling: boolean;
  /** Called with the run; resolves true once the server accepts the cancel. */
  onCancel: (run: AgentRun) => Promise<boolean>;
  /** Scheduler base path for the back-link; null hides the row. */
  schedulerHref: (run: AgentRun) => string | null;
  /** Executor badge text from the run's runner; the kind label when absent. */
  executorText?: ((run: AgentRun) => string) | undefined;
  /** Owner-only: show the View transcript button (PDASHOSS01-178). */
  canViewTranscript?: boolean;
  /** Last on-demand transcript result; null until requested. */
  transcript?: RunTranscript | null;
  transcriptLoading?: boolean;
  transcriptError?: boolean;
  onViewTranscript?: (() => void) | undefined;
}

export function RunDetail({
  state,
  run,
  cancelling,
  onCancel,
  schedulerHref,
  executorText,
  canViewTranscript = false,
  transcript = null,
  transcriptLoading = false,
  transcriptError = false,
  onViewTranscript,
}: RunDetailProps): React.ReactElement {
  const [cancelOpen, setCancelOpen] = React.useState(false);
  if (state === "none") {
    return (
      <p data-testid="run-detail-none" className="text-body text-(--text-muted)">
        {RUN_DETAIL_NONE_TEXT}
      </p>
    );
  }
  if (state === "unavailable") {
    return (
      <p data-testid="run-detail-unavailable" className="text-body text-(--danger)">
        {RUN_DETAIL_UNAVAILABLE_TEXT}
      </p>
    );
  }
  if (state === "loading" || run === null) {
    return (
      <p data-testid="run-detail-loading" className="text-body flex items-center gap-(--space-2) text-(--text-muted)">
        <Spinner size="small" />
        {RUN_DETAIL_LOADING_TEXT}
      </p>
    );
  }
  const scheduler = schedulerHref(run);
  const summary = resultSummary(run);
  return (
    <div className="flex flex-col gap-(--space-4)" data-testid="run-detail">
      <header className="flex items-start justify-between gap-(--space-4)">
        <div>
          <div className="font-mono text-meta text-(--text-muted)" data-testid="run-detail-id">
            {run.id}
          </div>
          <div className="mt-(--space-1) flex flex-wrap items-center gap-(--space-2)">
            <span data-testid="run-status">
              <RunStatusBadge status={run.status} />
            </span>
            <span data-testid="run-executor">
              <Badge tone={executorTone(run.executor_kind)}>
                {executorText === undefined ? executorLabel(run.executor_kind) : executorText(run)}
              </Badge>
            </span>
          </div>
        </div>
        {canCancelRun(run) ? (
          <Button variant="danger" size="small" data-testid="run-cancel" onClick={() => setCancelOpen(true)}>
            Cancel run
          </Button>
        ) : null}
      </header>

      {scheduler === null ? null : (
        <p className="text-body">
          <span className="text-(--text-muted)">Scheduler: </span>
          <a href={scheduler} data-testid="run-scheduler-link" className="font-medium text-(--accent) hover:underline">
            {run.scheduler_binding_detail?.scheduler_name ?? ""}
          </a>
        </p>
      )}

      <section aria-label="Prompt">
        <h2 className="text-meta text-(--text-muted)">Prompt</h2>
        <pre
          data-testid="run-prompt"
          className="text-body mt-(--space-1) rounded-(--radius-control) bg-(--subtle) p-(--space-2) whitespace-pre-wrap text-(--text)"
        >
          {run.prompt}
        </pre>
      </section>

      {hasFailure(run) ? (
        <section aria-label="Error">
          <h2 className="text-meta text-(--danger)">Error</h2>
          {run.error_diagnostic === null ? null : (
            <div
              data-testid="run-error-diagnostic"
              className="mt-(--space-1) flex flex-col gap-(--space-1) rounded-(--radius-control) border border-(--warning) p-(--space-3)"
            >
              <div className="flex flex-wrap items-center gap-(--space-2)">
                <span className="text-meta text-(--text-muted)">Failure source</span>
                <span data-testid="run-error-source">
                  <Badge tone={errorSourceTone(run.error_diagnostic.source)}>{run.error_diagnostic.source_label}</Badge>
                </span>
                <span className="text-meta text-(--text-muted)" data-testid="run-error-kind">
                  {errorKindLabel(run.error_diagnostic.kind)}
                </span>
              </div>
              <p className="text-body text-(--text)" data-testid="run-error-summary">
                {run.error_diagnostic.summary}
              </p>
              {run.error_diagnostic.action === "" ? null : (
                <p className="text-meta text-(--text-muted)" data-testid="run-error-action">
                  {run.error_diagnostic.action}
                </p>
              )}
            </div>
          )}
          <pre
            data-testid="run-error"
            className="text-meta mt-(--space-1) rounded-(--radius-control) bg-(--subtle) p-(--space-2) whitespace-pre-wrap text-(--danger)"
          >
            {run.error}
          </pre>
        </section>
      ) : null}

      {run.done_payload === null ? null : (
        <section aria-label="Result">
          <h2 className="text-meta text-(--text-muted)">Result</h2>
          {summary === null ? null : (
            <div
              data-testid="run-result-summary"
              className="text-body mt-(--space-1) rounded-(--radius-control) bg-(--subtle) p-(--space-3) whitespace-pre-wrap"
            >
              {summary}
            </div>
          )}
          <pre
            data-testid="run-result"
            className="text-meta mt-(--space-1) rounded-(--radius-control) bg-(--subtle) p-(--space-2) whitespace-pre-wrap"
          >
            {resultJson(run.done_payload)}
          </pre>
        </section>
      )}

      {run.executor_kind === "cloud_agent" ? (
        <section
          aria-label="Cloud execution"
          data-testid="run-cloud-panel"
          className="flex flex-col gap-(--space-2) rounded-(--radius-control) border border-(--border) p-(--space-3)"
        >
          <h2 className="text-emphasis text-(--text)">Cloud execution</h2>
          <p className="text-meta text-(--text-muted)">
            A cloud agent runs without a development machine. It can only use the tools shown here and has no filesystem
            or shell access.
          </p>
          <div className="flex flex-wrap gap-(--space-1)" data-testid="run-cloud-tools">
            {(run.tool_plan.tools ?? []).map((tool) => (
              <span key={tool} data-testid="run-cloud-tool">
                <Badge tone="neutral">{tool}</Badge>
              </span>
            ))}
          </div>
          {run.tool_calls.length === 0 ? null : (
            <ul className="flex flex-col gap-(--space-1)" data-testid="run-cloud-calls">
              {run.tool_calls.map((call) => (
                <li
                  key={call.id}
                  data-testid="run-cloud-call"
                  className="text-meta flex items-center justify-between gap-(--space-2) rounded-(--radius-control) bg-(--subtle) px-(--space-2) py-(--space-1)"
                >
                  <span className="font-mono" data-testid="run-cloud-call-name">
                    {call.tool_name}
                  </span>
                  <span data-testid="run-cloud-call-meta">
                    {call.risk} · {call.status}
                  </span>
                </li>
              ))}
            </ul>
          )}
        </section>
      ) : null}

      {canViewTranscript ? (
        <section aria-label="Transcript" data-testid="run-transcript-section" className="flex flex-col gap-(--space-2)">
          <div className="flex items-center justify-between gap-(--space-2)">
            <h2 className="text-meta text-(--text-muted)">Transcript</h2>
            <Button
              size="small"
              data-testid="run-view-transcript"
              loading={transcriptLoading}
              disabled={transcriptLoading}
              onClick={() => onViewTranscript?.()}
            >
              {RUN_VIEW_TRANSCRIPT_TEXT}
            </Button>
          </div>
          {transcriptLoading ? (
            <p
              data-testid="transcript-loading"
              className="text-body flex items-center gap-(--space-2) text-(--text-muted)"
            >
              {RUN_TRANSCRIPT_LOADING_TEXT}
            </p>
          ) : null}
          {transcriptError ? (
            <p role="alert" data-testid="transcript-error" className="text-body text-(--danger)">
              {RUN_TRANSCRIPT_ERROR_TEXT}
            </p>
          ) : null}
          {transcript === null ? null : <TranscriptResultView result={transcript} prompt={run.prompt} />}
        </section>
      ) : null}

      <section aria-label="Events">
        <h2 className="text-meta text-(--text-muted)">Events ({run.events?.length ?? 0})</h2>
        <div className="mt-(--space-1) max-h-96 overflow-auto rounded-(--radius-control) border border-(--border)">
          <table data-testid="run-events" className="text-meta w-full text-left">
            <thead className="bg-(--subtle) text-(--text-muted)">
              <tr>
                <th scope="col" className="px-(--space-2) py-(--space-1) font-medium">
                  seq
                </th>
                <th scope="col" className="px-(--space-2) py-(--space-1) font-medium">
                  kind
                </th>
                <th scope="col" className="px-(--space-2) py-(--space-1) font-medium">
                  at
                </th>
              </tr>
            </thead>
            <tbody>
              {(run.events ?? []).map((event) => {
                const narrative = eventNarrative(event);
                return (
                  <React.Fragment key={event.id}>
                    <tr data-testid="run-event-row" className="border-t border-(--border)">
                      <td className="font-mono px-(--space-2) py-(--space-1)">{event.seq}</td>
                      <td className="font-mono px-(--space-2) py-(--space-1)">{event.kind}</td>
                      <td className="px-(--space-2) py-(--space-1) whitespace-nowrap">{eventTime(event.created_at)}</td>
                    </tr>
                    {narrative === null ? null : (
                      <tr data-testid="run-event-narrative-row">
                        <td />
                        <td colSpan={2} className="px-(--space-2) pt-0 pb-(--space-2)">
                          <pre
                            data-testid="run-event-narrative"
                            className="text-body m-0 rounded-(--radius-control) bg-(--subtle) p-(--space-2) whitespace-pre-wrap text-(--text)"
                          >
                            {narrative}
                          </pre>
                        </td>
                      </tr>
                    )}
                  </React.Fragment>
                );
              })}
            </tbody>
          </table>
        </div>
      </section>

      <Dialog
        open={cancelOpen}
        onOpenChange={(next) => {
          if (!next && !cancelling) setCancelOpen(false);
        }}
        title={RUN_CANCEL_TITLE}
        nonDismissable={cancelling}
        bodyClassName="mt-(--space-2)"
        actions={
          <>
            <Button
              variant="ghost"
              aria-disabled={cancelling || undefined}
              onClick={() => !cancelling && setCancelOpen(false)}
            >
              Cancel
            </Button>
            <Button
              variant="danger"
              loading={cancelling}
              data-testid="run-cancel-confirm"
              onClick={() => {
                if (!cancelling) {
                  void onCancel(run).then((accepted) => {
                    if (accepted) setCancelOpen(false);
                  });
                }
              }}
            >
              Cancel run
            </Button>
          </>
        }
      >
        <div data-testid="run-cancel-body">
          <p className="text-body text-(--text-muted)">{RUN_CANCEL_LOCAL_BODY}</p>
        </div>
      </Dialog>
    </div>
  );
}
