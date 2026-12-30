// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Thin notification-to-issue preview seam (parity/specs/notifications.md
// §5, §6 and §12, NTF-007-009). Notifications own selection and the state
// switch; access and issue data/content stay behind their public features.
// The preview renders inline in the inbox detail pane — never through the
// shared portal overlay — so the pane carries the selected content, the
// notification's own change and the close control (NTF-008, NTF-009).
import { useQuery } from "@tanstack/react-query";
import type { Issue } from "@open-dash/api-client";
import { FileSearch, X } from "lucide-react";
import * as React from "react";

import { Avatar, IconButton, Spinner } from "@open-dash/kit";
import { getAppClient } from "../../../core/api/client.js";
import { ROLE_MEMBER, useMe, useWorkspace } from "../../../core/session/index.js";
import { CopyWorkItemLinkButton } from "../../../shared/shell/CopyWorkItemLinkButton.js";
import { projectMembershipQueryOptions } from "../../auth/index.js";
import {
  IssueReTickActionEntry,
  canRunIssue,
  IssueDetailRoot,
  IssuePropertiesSidebar,
  TriageDetailRoot,
  issueDetailQueryOptions,
} from "../../issues/index.js";
import { projectDetailsQueryOptions } from "../../projects/index.js";
import type { NotificationCardData } from "../lib/card.js";
import { formatNotificationAge } from "../lib/relativeAge.js";

export interface NotificationDetailHostProps {
  workspaceSlug: string;
  selection: NotificationCardData | null;
  onClose: () => void;
}

export function NotificationDetailHost({
  workspaceSlug,
  selection,
  onClose,
}: NotificationDetailHostProps): React.ReactElement {
  if (selection === null) {
    return (
      <div data-testid="notifications-detail-pane" className="grid h-full place-items-center p-(--space-8) text-center">
        <div
          data-testid="notifications-detail-placeholder"
          className="flex max-w-sm flex-col items-center gap-(--space-3)"
        >
          <span
            aria-hidden="true"
            className="grid size-12 place-items-center rounded-(--radius-full) bg-(--subtle) text-(--text-muted)"
          >
            <FileSearch size={22} strokeWidth={1.5} />
          </span>
          <p className="text-emphasis text-(--text)">Choose an update</p>
          <p className="text-body text-(--text-muted)">Its work item overview will open here.</p>
        </div>
      </div>
    );
  }

  return <NotificationDetailPane workspaceSlug={workspaceSlug} selection={selection} onClose={onClose} />;
}

function NotificationDetailPane({
  workspaceSlug,
  selection,
  onClose,
}: {
  workspaceSlug: string;
  selection: NotificationCardData;
  onClose: () => void;
}): React.ReactElement {
  const me = useMe();
  // The access read is per project and per selection, never the warmed
  // workspace role map: its own fetch runs while the pane shows the
  // loading state, and a triage item then embeds the issues-owned
  // triage content (spec §5, §12).
  const access = useQuery({
    ...projectMembershipQueryOptions(getAppClient(), workspaceSlug, selection.projectId),
    enabled: true,
  });
  const issue = useQuery({
    ...issueDetailQueryOptions(getAppClient(), workspaceSlug, selection.projectId, selection.issueId),
    enabled: !access.isPending,
  });
  const projectQuery = useQuery(projectDetailsQueryOptions(getAppClient(), workspaceSlug));
  const project = Array.isArray(projectQuery.data)
    ? projectQuery.data.find((row) => row.id === selection.projectId)
    : undefined;
  // The run row waits for the workspace id, like the agent actions it replaces.
  const { workspace } = useWorkspace(workspaceSlug);

  if (access.isPending || issue.isPending) {
    return (
      <div data-testid="notifications-detail-pane" className="grid h-full place-items-center p-(--space-8)">
        <div data-testid="notifications-detail-loading">
          <Spinner label="Loading work item access" />
        </div>
      </div>
    );
  }

  const role = access.data?.role ?? null;
  const variant = selection.triage ? "triage" : "peek";
  const editable = !selection.triage && role !== null && role >= ROLE_MEMBER;

  return (
    <div
      data-testid="notifications-detail-pane"
      data-detail-variant={variant}
      className="flex h-full min-h-0 flex-col overflow-y-auto"
    >
      <header className="sticky top-0 z-10 flex items-center justify-between gap-(--space-3) border-b border-(--border) bg-(--surface) px-(--space-5) py-(--space-3)">
        <div className="min-w-0">
          <p className="text-meta font-medium text-(--text)">{selection.reference}</p>
          <p className="text-caption text-(--text-muted)">
            {selection.triage ? "Triage work item" : "Work item preview"}
          </p>
        </div>
        <IconButton
          label="Close notification details"
          size="small"
          onClick={onClose}
          data-testid="notifications-detail-close"
        >
          <X size={16} strokeWidth={1.5} aria-hidden="true" />
        </IconButton>
      </header>

      <section
        data-testid="notifications-detail-change"
        aria-label="Notification change"
        className="flex gap-(--space-3) border-b border-(--border) px-(--space-5) py-(--space-4)"
      >
        <Avatar
          name={selection.actorName}
          {...(selection.actorAvatarUrl === null ? {} : { src: selection.actorAvatarUrl })}
          size="small"
        />
        <div className="min-w-0 flex-1">
          <p data-testid="notifications-detail-summary" className="text-body text-(--text)">
            {selection.summary}
          </p>
          <p className="text-caption text-(--text-muted)">
            <span data-testid="notifications-detail-actor">{selection.actorName}</span>
            {" · "}
            <time dateTime={selection.createdAt}>{formatNotificationAge(selection.createdAt)}</time>
          </p>
        </div>
      </section>

      {issue.data === undefined ? (
        <div className="p-(--space-5)">
          <p className="text-emphasis text-(--text)">{selection.title}</p>
          <p className="text-body text-(--text-muted)">The work item details could not be loaded.</p>
        </div>
      ) : selection.triage ? (
        <TriageDetailRoot
          workspaceSlug={workspaceSlug}
          projectId={selection.projectId}
          issue={issue.data}
          reference={selection.reference}
        />
      ) : (
        <IssuePreviewDetail
          workspaceSlug={workspaceSlug}
          projectId={selection.projectId}
          issue={issue.data}
          editable={editable}
          topSlot={
            <div className="flex items-center gap-(--space-2)">
              <span className="text-meta text-(--text-muted)">{selection.reference}</span>
              <CopyWorkItemLinkButton workspaceSlug={workspaceSlug} issueKey={selection.reference} />
            </div>
          }
          sidebar={
            <IssuePropertiesSidebar
              workspaceSlug={workspaceSlug}
              workspaceId={workspace?.id ?? null}
              projectId={selection.projectId}
              issue={issue.data}
              editable={editable}
              canRun={canRunIssue({
                policy: project?.settings?.issue_run_policy,
                viewerId: me.data?.id ?? null,
                creatorId: issue.data.created_by,
                assigneeIds: issue.data.assignee_ids,
                memberRole: project?.member_role ?? null,
              })}
            />
          }
        />
      )}
    </div>
  );
}

/** The peek mounts the workspace read only once it actually renders. */
function IssuePreviewDetail(props: {
  workspaceSlug: string;
  projectId: string;
  issue: Issue;
  editable: boolean;
  topSlot: React.ReactNode;
  sidebar: React.ReactNode;
}): React.ReactElement {
  const { workspace } = useWorkspace(props.workspaceSlug);
  // The browse detail's writable rule: member standing plus a live
  // row. Archived items keep their agent controls inert here just as
  // they do on the full detail; synced items stay writable.
  const writable = props.editable && props.issue.archived_at === null;
  return (
    <IssueDetailRoot
      workspaceSlug={props.workspaceSlug}
      projectId={props.projectId}
      issue={props.issue}
      editable={props.editable}
      agentActions={
        <IssueReTickActionEntry
          workspaceSlug={props.workspaceSlug}
          workspaceId={workspace?.id ?? null}
          projectId={props.projectId}
          issue={props.issue}
          disabled={!writable}
        />
      }
      topSlot={props.topSlot}
      sidebar={props.sidebar}
    />
  );
}
