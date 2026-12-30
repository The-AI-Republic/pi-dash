// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Agent controls on the issue surface (RUN-046, RUN-048, NEWPIDASH-306).
// The runners area owns dispatch and the grant/refuse contract; this
// chunk exposes the state-aware run row and the re-tick control. The run
// row waits for the workspace id before it can act, and Start/Rework
// wait for the project's In Progress state; both stay inert without
// them. Re-tick follows the server's flag, so a refusal case never shows
// an affordance.

import { Button } from "@open-dash/kit";
import type { Issue } from "@open-dash/api-client";
import { useQueryClient } from "@tanstack/react-query";
import { Play, RotateCcw, RotateCw } from "lucide-react";
import * as React from "react";

import { useReTick, useTriggerAgentRun } from "../../runners/index.js";
import { useUpdateIssue } from "../api/mutations.js";
import { issueKeys } from "../api/keys.js";
import { ISSUE_RUN_ACTION_LABELS, type IssueRunAction } from "./runAction.js";
import { PROPERTY_SAVE_FAILED_TITLE } from "./sidebar/SidebarProperties.js";

interface AgentActionContext {
  workspaceSlug: string;
  workspaceId: string | null;
  projectId: string;
  issue: Issue;
  /** Archived, synced and guest-visible surfaces expose no writes. */
  disabled: boolean;
}

export interface IssueRunRowProps {
  workspaceSlug: string;
  /** Null until the workspace read resolves; the row stays inert without it. */
  workspaceId: string | null;
  projectId: string;
  issueId: string;
  /** The label/action mapping from the issue's state group. */
  mode: IssueRunAction;
  /** The Start/Rework target; null when the project offers no In Progress state. */
  inProgressStateId: string | null;
  /** Archived and non-writable surfaces hand the row a disabled state. */
  disabled: boolean;
}

export interface IssueReTickActionProps extends AgentActionContext {}

function useIssueRefresh(workspaceSlug: string, issueId: string): () => Promise<unknown> {
  const queryClient = useQueryClient();
  return React.useCallback(
    () => queryClient.invalidateQueries({ queryKey: issueKeys.detail(workspaceSlug, issueId) }),
    [issueId, queryClient, workspaceSlug]
  );
}

/**
 * The state-aware run row (NEWPIDASH-306). Start and Rework move the
 * issue to its In Progress state (which dispatches the agent through
 * the state-transition trigger); an extra run dispatches directly
 * without touching the state.
 */
export function IssueRunRow({
  workspaceSlug,
  workspaceId,
  projectId,
  issueId,
  mode,
  inProgressStateId,
  disabled,
}: IssueRunRowProps): React.ReactElement {
  const refresh = useIssueRefresh(workspaceSlug, issueId);
  const { triggerRun, isSubmitting: isRunSubmitting } = useTriggerAgentRun({ onSettledRefresh: refresh });
  const move = useUpdateIssue({
    workspaceSlug,
    projectId,
    issueId,
    failureTitle: PROPERTY_SAVE_FAILED_TITLE,
  });
  // Extra runs need no state target; Start and Rework wait for one.
  const ready = workspaceId !== null && !disabled && (mode === "extra" || inProgressStateId !== null);
  const act =
    ready && workspaceId !== null
      ? (): void => {
          if (mode === "extra") {
            void triggerRun({
              workspaceId,
              workspaceSlug,
              projectId,
              issueId,
              mode: "run_ai",
            });
          } else if (inProgressStateId !== null) {
            move.mutate({ state_id: inProgressStateId });
          }
        }
      : undefined;
  const submitting = isRunSubmitting || move.isPending;

  return (
    <Button
      variant="primary"
      size="medium"
      disabled={act === undefined}
      loading={submitting}
      data-testid="issue-run-ai"
      onClick={act}
    >
      <span className="flex items-center gap-(--space-1)">
        {mode === "rework" ? (
          <RotateCcw size={14} strokeWidth={1.5} aria-hidden="true" />
        ) : (
          <Play size={14} strokeWidth={1.5} aria-hidden="true" />
        )}
        <span>{ISSUE_RUN_ACTION_LABELS[mode]}</span>
      </span>
    </Button>
  );
}

/** Ask for fresh budget when the server says a refill is owed. */
export function IssueReTickAction({
  workspaceSlug,
  workspaceId,
  issue,
  disabled,
}: IssueReTickActionProps): React.ReactElement | null {
  const refresh = useIssueRefresh(workspaceSlug, issue.id);
  const { reTick, isSubmitting } = useReTick({ onSettledRefresh: refresh });
  if (!reTickOffered(issue)) return null;
  // Same readiness rule as the run row: no handler until the
  // workspace id resolves on a writable surface.
  const refillBudget =
    workspaceId === null || disabled
      ? undefined
      : (): void => {
          void reTick(issue.id);
        };

  return (
    <Button
      variant="secondary"
      size="small"
      disabled={refillBudget === undefined}
      loading={isSubmitting}
      data-testid="issue-re-tick"
      onClick={refillBudget}
    >
      <span className="flex items-center gap-(--space-1)">
        <RotateCw size={14} strokeWidth={1.5} aria-hidden="true" />
        <span>Refill budget</span>
      </span>
    </Button>
  );
}

/** The server says a refill is owed; either ticker field may carry it. */
export function reTickOffered(issue: Pick<Issue, "agent_status" | "agent_ticker">): boolean {
  const ticker = issue.agent_status?.ticker ?? issue.agent_ticker;
  return ticker?.can_re_tick === true;
}
