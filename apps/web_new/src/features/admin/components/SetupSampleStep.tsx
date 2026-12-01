// Copyright (c) Pi Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Setup checklist, step 4: run the sample on a runner in the setup
// project and show what the runner verified. setupSample.ts holds the
// rules and setupSampleApi.ts the reads and the start.
import type { RunnerSampleStart } from "@pidash/api-client";
import { Button, Spinner } from "@pidash/kit";
import * as React from "react";

import { deriveSampleView, sampleStartRefusalMessage, SAMPLE_START_FAILED_MESSAGE } from "../setupSample.js";
import {
  SampleStartRefusedError,
  useSampleIssueState,
  useSampleRun,
  useSampleRunners,
  useStartSample,
  type SampleScope,
} from "../setupSampleApi.js";

const MUTED = "text-body text-(--text-muted)";

export const SAMPLE_BOUNDARY_NOTE =
  "The agent works in the runner's working directory. That directory is where the run happens; it is not a security boundary.";

interface SetupSampleStepProps {
  scope: SampleScope;
  projectIdentifier: string;
  /** Called once the server has accepted the sample's result. */
  onVerified: () => void;
}

export function SetupSampleStep({ scope, projectIdentifier, onVerified }: SetupSampleStepProps): React.ReactElement {
  const runners = useSampleRunners(scope);
  const start = useStartSample();
  const [runnerId, setRunnerId] = React.useState<string | null>(null);
  const started = start.data;

  if (runners.isPending) return <Spinner label="Looking for runners in this project" />;
  if (runners.isError) {
    return (
      <div role="alert" className="flex flex-col items-start gap-(--space-3)">
        <p className="text-body text-(--text)">The runners in this project could not be read.</p>
        <Button type="button" variant="secondary" size="small" onClick={() => void runners.refetch()}>
          Try again
        </Button>
      </div>
    );
  }

  const choices = runners.data;
  if (choices.length === 0 && started === undefined) {
    return (
      <div className="flex flex-col items-start gap-(--space-3)">
        <p className={MUTED}>
          No runner in this project is connected. Enroll a runner on a machine with Claude Code or Codex, start it, and
          check again.
        </p>
        <Button
          type="button"
          variant="secondary"
          size="small"
          loading={runners.isFetching}
          onClick={() => void runners.refetch()}
        >
          Check again
        </Button>
      </div>
    );
  }

  const selected = choices.find((row) => row.id === runnerId) ?? choices[0] ?? null;
  const refusal =
    start.error instanceof SampleStartRefusedError
      ? sampleStartRefusalMessage(start.error.code)
      : start.error !== null
        ? SAMPLE_START_FAILED_MESSAGE
        : null;

  const run = (): void => {
    if (selected === null || start.isPending) return;
    start.mutate(selected.id);
  };

  return (
    <div className="flex flex-col items-start gap-(--space-3)">
      <p className={MUTED}>
        The sample asks the runner&apos;s agent to write one short file, hello-pidash.txt, and the runner checks it.
        Starting it again while it runs, or after it passed, shows the same run instead of starting another.
      </p>
      <p className={MUTED} data-testid="setup-sample-boundary">
        {SAMPLE_BOUNDARY_NOTE}
      </p>
      {choices.length > 1 ? (
        <label className="text-body flex flex-col gap-(--space-1) text-(--text)">
          Runner
          <select
            value={selected?.id ?? ""}
            onChange={(event) => {
              setRunnerId(event.target.value);
              start.reset();
            }}
            className="rounded-(--radius-control) border border-(--border) bg-(--surface) px-(--space-3) py-(--space-2)"
          >
            {choices.map((row) => (
              <option key={row.id} value={row.id}>
                {row.name}
              </option>
            ))}
          </select>
        </label>
      ) : selected !== null ? (
        <p className={MUTED}>Runs on {selected.name}.</p>
      ) : null}
      {refusal !== null ? (
        <p role="alert" className="text-body text-(--danger)">
          {refusal}
        </p>
      ) : null}
      {started === undefined ? (
        <Button type="button" variant="primary" size="medium" loading={start.isPending} onClick={run}>
          Run the sample
        </Button>
      ) : (
        <SampleProgress
          key={started.run.id}
          scope={scope}
          started={started}
          projectIdentifier={projectIdentifier}
          retrying={start.isPending}
          onRetry={run}
          onVerified={onVerified}
        />
      )}
    </div>
  );
}

interface SampleProgressProps {
  scope: SampleScope;
  started: RunnerSampleStart;
  projectIdentifier: string;
  retrying: boolean;
  onRetry: () => void;
  onVerified: () => void;
}

function SampleProgress({
  scope,
  started,
  projectIdentifier,
  retrying,
  onRetry,
  onVerified,
}: SampleProgressProps): React.ReactElement {
  const runQuery = useSampleRun(started.run.id);
  const run = runQuery.data ?? started.run;
  const issueState = useSampleIssueState(scope, started.issue.id, run);
  // Pending while the read (and its retries) runs; an error means the
  // issue never reached a completed state, so the result stands unaccepted.
  const issueGroup = issueState.isSuccess ? issueState.data : issueState.isError ? null : undefined;
  const view = deriveSampleView(run, issueGroup);
  const issueKey = `${projectIdentifier}-${started.issue.sequence_id}`;
  const verified = view.kind === "verified";

  React.useEffect(() => {
    if (verified) onVerified();
  }, [verified, onVerified]);

  if (view.kind === "running") {
    return (
      <div role="status" data-testid="setup-sample-progress" className="flex items-center gap-(--space-2)">
        <Spinner label="Sample running" />
        <p className={MUTED}>
          {issueKey} is {view.status === "completed" ? "being checked" : view.status.replaceAll("_", " ")}.
        </p>
      </div>
    );
  }
  if (view.kind === "verified") {
    return (
      <div role="status" data-testid="setup-sample-verified" className="flex w-full flex-col gap-(--space-2)">
        <p className="text-body text-(--text)">
          The runner wrote {view.result.file_name} and the server accepted it. {issueKey} is done.
        </p>
        <pre className="text-body w-full overflow-x-auto rounded-(--radius-control) border border-(--border) bg-(--surface) p-(--space-3)">
          {view.result.content}
        </pre>
        <p className={MUTED}>
          sha256 <code className="break-all">{view.result.sha256}</code>
        </p>
      </div>
    );
  }
  const message =
    view.kind === "failed"
      ? view.message
      : `The run finished, but its result was not accepted. ${issueKey} has a comment saying why.`;
  return (
    <div role="alert" data-testid="setup-sample-failed" className="flex flex-col items-start gap-(--space-3)">
      <p className="text-body text-(--text)">{message}</p>
      <Button type="button" variant="secondary" size="small" loading={retrying} onClick={onRetry}>
        Run it again
      </Button>
    </div>
  );
}
