// Copyright (c) Pi Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// "This computer" section (PIDESKAPP-225). Inside the current computer's
// expanded row on the AI Dev Machines page, and only in the desktop app:
// the Pi Dash Agent's state on this computer, one fix-it button when it
// was never turned on, signed out or revoked, and the task folder it works
// in. Everything reads from and writes to the daemon; the daemon validates
// the folder and its refusal is shown as-is. Server-side settings stay
// where they are.

import { Badge, Button, type BadgeTone } from "@pidash/kit";
import { useQueryClient } from "@tanstack/react-query";
import * as React from "react";

import { getAppClient } from "../../../core/api/client.js";
import { platform } from "../../../core/platform/index.js";
import type { AgentRuntimeApi } from "../../../core/platform/index.js";
import { isHostedBackend } from "../../auth/index.js";
import { signInPidashAgentExplicitly } from "../runtime/service.js";
import { thisComputerActionLabel, thisComputerStatus, type ThisComputerAction } from "./thisComputer.js";

export const THIS_COMPUTER_HEADING = "This computer";
export const THIS_COMPUTER_LOADING = "Loading this computer…";
export const THIS_COMPUTER_FOLDER_LABEL = "Task folder";
export const THIS_COMPUTER_DEFAULT_SUFFIX = "(the default)";
export const THIS_COMPUTER_CHOOSE_FOLDER_LABEL = "Choose folder…";
export const THIS_COMPUTER_DEFAULT_FOLDER_LABEL = "Use the default folder";
export const THIS_COMPUTER_RETRY_LABEL = "Try again";

function message(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export interface ThisComputerSectionProps {
  /** The expanded row's machine id; the section shows only on a match. */
  machineId: string;
  /**
   * Desktop runtime. Defaults to the platform capability, which is absent
   * on web builds — so the section never renders outside the desktop app.
   * Tests inject a fake.
   */
  runtime?: AgentRuntimeApi | undefined;
  /** Hosted-backend flag; detected from the session cache when omitted. */
  cloud?: boolean | undefined;
}

/**
 * The daemon-backed panel for the computer the app runs on. Returns null on
 * web builds (no runtime) and on rows the daemon does not identify as this
 * computer — including when the daemon cannot be reached at all, since then
 * no row can be attributed to it.
 *
 * The gate lives outside the panel so expanded rows on web builds (and in
 * tests without a query client) never reach a hook: without a runtime the
 * section returns null before touching anything.
 */
export function ThisComputerSection({
  machineId,
  runtime = platform.agentRuntime,
  cloud,
}: ThisComputerSectionProps): React.ReactElement | null {
  if (runtime === undefined) return null;
  return <ThisComputerSectionPanel machineId={machineId} runtime={runtime} cloud={cloud} />;
}

function ThisComputerSectionPanel({
  machineId,
  runtime,
  cloud,
}: {
  machineId: string;
  runtime: AgentRuntimeApi;
  cloud?: boolean | undefined;
}): React.ReactElement | null {
  const queryClient = useQueryClient();
  const hosted = cloud ?? isHostedBackend(queryClient);
  const [matched, setMatched] = React.useState(false);
  const [statusLabel, setStatusLabel] = React.useState<string | null>(null);
  const [statusTone, setStatusTone] = React.useState<BadgeTone>("neutral");
  const [action, setAction] = React.useState<ThisComputerAction | null>(null);
  const [taskRoot, setTaskRoot] = React.useState<string | null>(null);
  const [taskRootIsDefault, setTaskRootIsDefault] = React.useState(true);
  const [warnings, setWarnings] = React.useState<string[]>([]);
  const [busy, setBusy] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  /**
   * A second click while an action is in flight is ignored: without the
   * ref the two runs would interleave (two sign-ins, a cleared refusal),
   * since the disabling render lands after both handlers read `busy`.
   */
  const busyRef = React.useRef(false);

  /** Attribute the row: true only when the daemon names this machine. */
  const matchRow = React.useCallback(async (): Promise<boolean> => {
    if (!runtime) return false;
    const hello = await runtime.daemonHello();
    const match = hello.machine_id === machineId;
    setMatched(match);
    return match;
  }, [machineId, runtime]);

  /** Re-read the status line and the task folder after a match. */
  const refresh = React.useCallback(async (): Promise<void> => {
    if (!runtime) return;
    const hello = await runtime.daemonHello();
    const detail = await runtime.engineStatus().catch(() => hello.engine_detail ?? null);
    const status = thisComputerStatus(detail ?? hello.engine_detail ?? null);
    setStatusLabel(status?.label ?? "Pi Dash Agent status unknown");
    setStatusTone(status?.tone ?? "neutral");
    setAction(status?.action ?? null);
    const settings = await runtime.engineSettings();
    setTaskRoot(settings.task_root);
    setTaskRootIsDefault(settings.task_root_is_default);
    setWarnings(settings.warnings ?? []);
  }, [runtime]);

  const reload = React.useCallback(async (): Promise<void> => {
    if (await matchRow()) await refresh();
  }, [matchRow, refresh]);

  React.useEffect(() => {
    if (!runtime) return;
    let live = true;
    matchRow()
      .then(async (match) => {
        if (!match || !live) return;
        try {
          await refresh();
        } catch (cause) {
          if (live) setError(message(cause));
        }
      })
      .catch(() => {
        // The daemon cannot be reached (or names another computer): no row
        // can be attributed to it, so the section stays hidden.
        if (live) setMatched(false);
      });
    return () => {
      live = false;
    };
  }, [matchRow, refresh, runtime]);

  async function run(work: () => Promise<void>): Promise<void> {
    if (!runtime || busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    setError(null);
    try {
      await work();
      await reload();
    } catch (cause) {
      // Every failure surfaces in the section: a refused folder shows the
      // daemon's reason as-is, and a failed write keeps the last folder on
      // screen under it. Nothing is silently dropped.
      setError(message(cause));
    } finally {
      busyRef.current = false;
      setBusy(false);
    }
  }

  if (!runtime || !matched) return null;
  if (statusLabel === null) {
    return (
      <section
        aria-label={THIS_COMPUTER_HEADING}
        data-testid="this-computer-section"
        className="flex flex-col gap-(--space-2) pt-(--space-3)"
      >
        <h3 className="text-meta font-medium text-(--text-muted)">{THIS_COMPUTER_HEADING}</h3>
        {error === null ? (
          <p role="status" className="text-meta text-(--text-muted)">
            {THIS_COMPUTER_LOADING}
          </p>
        ) : (
          <>
            <p role="alert" className="text-body text-(--danger)">
              {error}
            </p>
            <div>
              <Button size="small" variant="secondary" disabled={busy} onClick={() => void run(() => reload())}>
                {THIS_COMPUTER_RETRY_LABEL}
              </Button>
            </div>
          </>
        )}
      </section>
    );
  }
  if (taskRoot === null) {
    return (
      <section
        aria-label={THIS_COMPUTER_HEADING}
        data-testid="this-computer-section"
        className="flex flex-col gap-(--space-2) pt-(--space-3)"
      >
        <h3 className="text-meta font-medium text-(--text-muted)">{THIS_COMPUTER_HEADING}</h3>
        <span data-testid="this-computer-status" className="inline-flex">
          <Badge tone={statusTone}>{statusLabel}</Badge>
        </span>
        <p role="alert" className="text-body text-(--danger)">
          {error ?? "Could not read the task folder."}
        </p>
        <div>
          <Button size="small" variant="secondary" disabled={busy} onClick={() => void run(() => reload())}>
            {THIS_COMPUTER_RETRY_LABEL}
          </Button>
        </div>
      </section>
    );
  }

  return (
    <section
      aria-label={THIS_COMPUTER_HEADING}
      data-testid="this-computer-section"
      className="flex flex-col gap-(--space-2) pt-(--space-3)"
    >
      <h3 className="text-meta font-medium text-(--text-muted)">{THIS_COMPUTER_HEADING}</h3>
      <span data-testid="this-computer-status" className="inline-flex">
        <Badge tone={statusTone}>{statusLabel}</Badge>
      </span>
      {action === null ? null : (
        <div>
          <Button
            size="small"
            variant="secondary"
            disabled={busy}
            onClick={() =>
              void run(() => signInPidashAgentExplicitly({ client: getAppClient(), runtime, cloud: hosted }))
            }
          >
            {thisComputerActionLabel(action)}
          </Button>
        </div>
      )}
      <p data-testid="this-computer-folder" className="text-body text-(--text)">
        {THIS_COMPUTER_FOLDER_LABEL}: <code className="font-mono">{taskRoot}</code>
        {taskRootIsDefault ? ` ${THIS_COMPUTER_DEFAULT_SUFFIX}` : ""}
      </p>
      {warnings.map((warning) => (
        <p key={warning} className="text-meta text-(--warning)">
          {warning}
        </p>
      ))}
      <div className="flex flex-wrap gap-(--space-2)">
        <Button
          size="small"
          variant="secondary"
          disabled={busy}
          onClick={() =>
            void run(async () => {
              const picked = await runtime.pickFolder(taskRoot);
              if (picked !== null) await runtime.setEngineSettings({ taskRoot: picked });
            })
          }
        >
          {THIS_COMPUTER_CHOOSE_FOLDER_LABEL}
        </Button>
        {taskRootIsDefault ? null : (
          <Button
            size="small"
            variant="secondary"
            disabled={busy}
            onClick={() => void run(() => runtime.setEngineSettings({ taskRoot: null }).then(() => undefined))}
          >
            {THIS_COMPUTER_DEFAULT_FOLDER_LABEL}
          </Button>
        )}
      </div>
      {error === null ? null : (
        <p role="alert" className="text-body text-(--danger)">
          {error}
        </p>
      )}
    </section>
  );
}
