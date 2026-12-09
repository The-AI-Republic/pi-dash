/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import { useCallback, useState } from "react";
import { useTranslation } from "@pi-dash/i18n";
import { TOAST_TYPE, setToast } from "@pi-dash/propel/toast";
// hooks
import { useIssueDetail } from "@/hooks/store/use-issue-detail";
import { useWorkspace } from "@/hooks/store/use-workspace";
// services
import { AgentRunService, type TRunRefusal } from "@/services/runner";
import { prepareAgentRun } from "@/services/agent-runtime";

const agentRunService = new AgentRunService();

type CreateRunArgs = {
  workspaceSlug: string;
  projectId: string;
  issueId: string;
  /** Selects the dispatch path. Both modes have the prompt rendered
   * server-side from the issue's phase template (``coding-task`` for
   * In Progress, ``review`` for In Review, default otherwise) so the
   * agent receives the same prompt a state transition / tick produces.
   * - ``"run_ai"``: the "Run AI" button — no comment is posted first.
   * - ``"comment_and_run"``: the Comment & Run modal — caller has just
   *   posted a comment on the issue. */
  mode: "run_ai" | "comment_and_run";
  /** Retry as pod_once (§23.3) after a dedicated-runner refusal. */
  pin?: "pod_once";
};

function isRunRefusal(err: unknown): err is TRunRefusal {
  if (!err || typeof err !== "object") return false;
  const e = err as Record<string, unknown>;
  return typeof e.reason === "string";
}

export function useCreateAgentRun() {
  const workspaceStore = useWorkspace();
  const { fetchIssue } = useIssueDetail();
  const { t } = useTranslation();
  const [isSubmitting, setIsSubmitting] = useState(false);

  const triggerRun = useCallback(
    async ({ workspaceSlug, projectId, issueId, mode, pin }: CreateRunArgs) => {
      const workspace = workspaceStore.getWorkspaceBySlug(workspaceSlug);
      if (!workspace?.id) {
        setToast({
          type: TOAST_TYPE.ERROR,
          title: t("Could not start agent run"),
          message: t("Workspace not found."),
        });
        return null;
      }

      setIsSubmitting(true);
      try {
        await prepareAgentRun({ workspaceSlug, projectId, issueId });
        const run =
          mode === "run_ai"
            ? await agentRunService.runAi({
                workspace: workspace.id,
                work_item: issueId,
                ...(pin ? { pin } : {}),
              })
            : await agentRunService.commentAndRun({
                workspace: workspace.id,
                work_item: issueId,
                ...(pin ? { pin } : {}),
              });
        if (run && "queued" in run && run.queued) {
          setToast({
            type: TOAST_TYPE.INFO,
            title: t("Agent run queued"),
            message: t("A run is already active on this work item. The next run starts as soon as it ends."),
          });
        } else {
          setToast({
            type: TOAST_TYPE.SUCCESS,
            title: t("Agent run started"),
            message: t("The AI agent will pick up this work item shortly."),
          });
        }
        // Re-fetch the issue so the AgentRun status card reflects the run we
        // just started (it lands as ``queued`` — an active status — which also
        // kicks off the card's live poller). Best-effort: a refresh failure
        // must not turn the successful trigger into an error.
        try {
          await fetchIssue(workspaceSlug, projectId, issueId);
        } catch {
          // ignore — the card will catch up on its next scheduled refresh
        }
        return run;
      } catch (error: unknown) {
        if (isRunRefusal(error)) {
          const podName = error.pod_name ?? error.pod ?? "pod";
          const msg = error.error ?? t("The dedicated runner is unavailable.");
          // For dedicated-runner refusals, surface the in-place options in
          // the toast; the caller re-invokes with pin pod_once or opens the
          // runner picker ("Change runner").
          const hint =
            error.reason === "assigned_runner_offline" || error.reason === "assigned_runner_paused"
              ? t("You can run on any runner in {pod} once, or change the issue's runner.", { pod: podName })
              : error.reason === "assigned_runner_not_owner"
                ? t("You can run on any runner in {pod} once, on your own runner, or change the issue's runner.", {
                    pod: podName,
                  })
                : msg;
          setToast({
            type: TOAST_TYPE.ERROR,
            title: t("Run refused"),
            message: `${msg} ${hint}`,
          });
          return error;
        }
        const message =
          (error as { error?: string; message?: string })?.error ??
          (error as Error)?.message ??
          t("Could not start the agent run. Please try again.");
        setToast({
          type: TOAST_TYPE.ERROR,
          title: t("Failed to start agent run"),
          message,
        });
        return null;
      } finally {
        setIsSubmitting(false);
      }
    },
    [workspaceStore, fetchIssue, t]
  );

  return { triggerRun, isSubmitting };
}
