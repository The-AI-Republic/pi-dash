// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Detail sidebar, property rows (parity/specs/issues.md §13,
// ISS-148–159). Rows A: state, assignees, runs on, priority, created by.
// Rows B: start and due dates, estimate, modules, cycle, parent and
// labels. Each editable row writes one property with an optimistic
// PATCH; guests and archived items render the same rows with every
// control disabled (the archived pattern from §17, ISS-220). Synced
// items keep their workflow rows editable; only title/description lock.
// The pickers read lazily on open, except that a row already carrying a
// value preloads the list that names it so the first paint is accurate.
// The workspace directory loads eagerly when a creator or an assignee
// has to be named; the project states decide the overdue highlight.

import { Skeleton, type ButtonVariant } from "@open-dash/kit";
import type { Issue } from "@open-dash/api-client";
import * as React from "react";

import {
  MemberPicker,
  PodPicker,
  PriorityPicker,
  StatePicker,
  EXECUTION_TARGET_LABEL,
  executionTargetPatch,
  usePickerStates,
  usePickerWorkspaceMembers,
  type ExecutionSelection,
  type PriorityLevel,
} from "../../../../shared/pickers/index.js";
import { useUpdateExecutionTarget } from "../../api/executionTarget.js";
import { useUpdateIssue } from "../../api/mutations.js";
import { IssueRunRowEntry } from "../lazyAgentActions.js";
import { selectInProgressStateId, selectIssueRunAction } from "../runAction.js";
import { stateOptionGate } from "../../edition/workflow.js";
import { selectWaitingBadge } from "../waiting/waiting.js";
import { CreatedByRow } from "./CreatedByRow.js";
import { DetailTypeProperties } from "../../edition/DetailTypeSlots.js";
import { selectCreator } from "./creator.js";
import { isWorklogEnabled } from "../widgets/worklog/worklog.js";
import { WorklogSidebarSection } from "../widgets/worklog/WorklogSidebarSection.js";
import { RUN_POLICY_BLOCKED_REASON } from "../../runPolicy.js";
import type { SidebarProject } from "./IssuePropertiesSidebar.js";
import { SIDEBAR_ROW_CLASS, SIDEBAR_ROW_LABEL_CLASS, SidebarRow } from "./SidebarRow.js";
import { SidebarPropertiesB } from "./SidebarPropertiesB.js";

/** Notice title when a sidebar property write is refused. */
export const PROPERTY_SAVE_FAILED_TITLE = "Couldn't update the work item";

/** Row controls sit inline and read as text until hovered. */
const ROW_VARIANT: ButtonVariant = "ghost";

/**
 * The issue's current execution target. Runner is the only executor
 * (Pi Dash Agent design §6), so a legacy executor value on the issue
 * or the project never renders as an agent: the row shows the pinned
 * runner, else the pinned pod, and no pin means the project's default
 * pod.
 */
export function selectExecutionSelection(
  issue: Pick<Issue, "assigned_pod_id" | "assigned_runner_id">
): ExecutionSelection | null {
  const runnerId = issue.assigned_runner_id ?? null;
  if (runnerId !== null) return { type: "runner", runnerId, podId: issue.assigned_pod_id ?? "" };
  const podId = issue.assigned_pod_id ?? null;
  return podId === null ? null : { type: "pod", podId };
}

export interface SidebarPropertiesProps {
  workspaceSlug: string;
  /** Null until the workspace read resolves; the run row stays inert without it. */
  workspaceId?: string | null | undefined;
  projectId: string;
  issue: Issue;
  /** Project row carrying the agent options and the feature switches. */
  project: SidebarProject;
  /** Project member/admin on a live project. Archived items always read. */
  editable: boolean;
  /** May move the issue's state under the project's run policy. */
  canRun: boolean;
}

export function SidebarProperties({
  workspaceSlug,
  workspaceId = null,
  projectId,
  issue,
  project,
  editable,
  canRun,
}: SidebarPropertiesProps): React.ReactElement {
  const disabled = !editable || issue.archived_at !== null;
  const update = useUpdateIssue({
    workspaceSlug,
    projectId,
    issueId: issue.id,
    failureTitle: PROPERTY_SAVE_FAILED_TITLE,
  });
  const targetUpdate = useUpdateExecutionTarget(workspaceSlug, projectId, issue.id);
  const directory = usePickerWorkspaceMembers(
    workspaceSlug,
    issue.created_by !== null || issue.assignee_ids.length > 0
  );
  const creator = selectCreator(directory.data, issue.created_by);
  // The directory read names the creator; until it lands, the row shows a
  // neutral placeholder rather than an "unknown" verdict.
  const creatorPending = issue.created_by !== null && directory.isPending;
  const selection = selectExecutionSelection(issue);

  // The overdue highlight reads the state's group, so the project states
  // load with the panel rather than waiting for the state picker. The
  // run row reads the same list for its label/action mapping.
  const states = usePickerStates(workspaceSlug, projectId, true);
  const stateGroup = states.data?.find((state) => state.id === issue.state_id)?.group ?? null;
  const runMode = states.data === undefined ? undefined : selectIssueRunAction(stateGroup);
  const inProgressStateId = states.data === undefined ? undefined : selectInProgressStateId(states.data);

  return (
    <div className="flex flex-col gap-(--space-1)">
      <SidebarRow label="Agent run">
        {runMode === undefined || inProgressStateId === undefined ? (
          <Skeleton height="var(--control-height)" />
        ) : (
          <span {...(canRun ? {} : { title: RUN_POLICY_BLOCKED_REASON })}>
            <IssueRunRowEntry
              workspaceSlug={workspaceSlug}
              workspaceId={workspaceId}
              projectId={projectId}
              issueId={issue.id}
              mode={runMode}
              inProgressStateId={inProgressStateId}
              disabled={disabled || !canRun}
            />
          </span>
        )}
      </SidebarRow>
      <SidebarRow label="State">
        <span {...(canRun ? {} : { title: RUN_POLICY_BLOCKED_REASON })}>
          <StatePicker
            workspaceSlug={workspaceSlug}
            projectId={projectId}
            value={issue.state_id}
            disabled={disabled || !canRun}
            variant={ROW_VARIANT}
            placeholder="Set state"
            preload={issue.state_id !== null}
            optionGate={stateOptionGate(projectId, issue.state_id)}
            onChange={(stateId) => update.mutate({ state_id: stateId })}
          />
        </span>
      </SidebarRow>
      <SidebarRow label="Assignees">
        <MemberPicker
          workspaceSlug={workspaceSlug}
          projectId={projectId}
          multiple
          value={issue.assignee_ids}
          disabled={disabled}
          variant={ROW_VARIANT}
          placeholder="Add assignees"
          preload={issue.assignee_ids.length > 0}
          onChange={(ids) => update.mutate({ assignee_ids: ids })}
        />
      </SidebarRow>
      <SidebarRow label={EXECUTION_TARGET_LABEL}>
        <PodPicker
          workspaceSlug={workspaceSlug}
          projectId={projectId}
          value={selection}
          disabled={disabled}
          variant={ROW_VARIANT}
          placeholder="Select target"
          preload={selection !== null}
          assignableFor={issue.id}
          waitingLabel={selectWaitingBadge(issue)}
          saveError={targetUpdate.validationError}
          onChange={(picked) => targetUpdate.updateExecutionTarget(executionTargetPatch(picked))}
        />
      </SidebarRow>
      <SidebarRow label="Priority">
        <PriorityPicker
          value={issue.priority as PriorityLevel}
          disabled={disabled}
          variant={ROW_VARIANT}
          onChange={(level) => update.mutate({ priority: level })}
        />
      </SidebarRow>
      <CreatedByRow creator={creator} pending={creatorPending} />
      <SidebarPropertiesB
        workspaceSlug={workspaceSlug}
        projectId={projectId}
        identifier={project.identifier}
        issue={issue}
        project={project}
        stateGroup={stateGroup}
        editable={editable}
      />
      <DetailTypeProperties
        workspaceSlug={workspaceSlug}
        projectId={projectId}
        issueId={issue.id}
        editable={editable}
      />
      {isWorklogEnabled() ? (
        <WorklogSidebarSection
          workspaceSlug={workspaceSlug}
          projectId={projectId}
          issueId={issue.id}
          memberRole={project.member_role}
          archived={issue.archived_at !== null}
        />
      ) : null}
    </div>
  );
}

/** Placeholder rows while the project row that shapes runs-on hydrates. */
export function SidebarPropertiesSkeleton(): React.ReactElement {
  return (
    <div className="flex flex-col gap-(--space-2)" role="status" aria-label="Loading properties">
      {[0, 1, 2, 3, 4].map((index) => (
        <div key={index} className={SIDEBAR_ROW_CLASS}>
          <span className={SIDEBAR_ROW_LABEL_CLASS} />
          <Skeleton height="20px" />
        </div>
      ))}
    </div>
  );
}

export type { ExecutionSelection };
