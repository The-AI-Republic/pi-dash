// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Project-settings Issue Execution tab
// (parity/specs/project-settings-general.md §PSET-009). One form reads the
// project row behind a skeleton, dims and disables itself for non-admins,
// validates the run budget per field and writes only the execution
// policy: the automated-runs switch, the run budget and no-cap memory,
// the run cadence and the stage setting. Written from the General tab it
// replaces; the moved section behaves exactly as it did there.

import { Button, Skeleton } from "@open-dash/kit";
import { useQueryClient } from "@tanstack/react-query";
import * as React from "react";

import type { ProjectSettingsDetail } from "@open-dash/api-client";
import { notifyError } from "../../../shared/shell/index.js";
import { useProjectSettings } from "../components/ProjectSettingsLayout.js";
import { ExecutionSection } from "./components/ExecutionSection.js";
import { PROJECT_SAVE_FAILED_TITLE, useSaveProjectGeneral } from "../general/api/mutations.js";
import { seedProjectRow, useGeneralDetail } from "../general/api/queries.js";
import { saveFailureMessage } from "../general/rules.js";
import {
  buildIssueExecutionPayload,
  issueExecutionFormFrom,
  reseatIssueExecutionForm,
  stagesChanged,
  validateIssueExecutionFields,
  type IssueExecutionFieldErrors,
  type IssueExecutionFormValues,
} from "./rules.js";

/** Save control copy at rest and while the write is in flight. */
export const SAVE_LABEL = "Save changes";
export const SAVING_LABEL = "Saving";

export interface IssueExecutionTabProps {
  workspaceSlug: string;
  projectId: string;
}

/** The form part that only exists once the stored row resolves. */
function IssueExecutionTabBody({
  workspaceSlug,
  projectId,
  stored,
  canEdit,
}: IssueExecutionTabProps & { stored: ProjectSettingsDetail; canEdit: boolean }): React.ReactElement {
  const [values, setValues] = React.useState<IssueExecutionFormValues>(() => issueExecutionFormFrom(stored));
  const [errors, setErrors] = React.useState<IssueExecutionFieldErrors>({});
  const [cadenceDirty, setCadenceDirty] = React.useState(false);
  // True from submit until the write settles: the control must never read
  // "at rest" while a submit is still in flight.
  const [submitting, setSubmitting] = React.useState(false);
  const save = useSaveProjectGeneral(workspaceSlug, projectId);

  // A stored row arriving after the first render (or replaced by a save)
  // wins over the draft; a save in flight never resets the form. Comparing
  // the whole row, not just `updated_at`, keeps a write whose answer carries
  // the same timestamp from being dropped.
  const lastStored = React.useRef(stored);
  React.useEffect(() => {
    if (lastStored.current === stored || save.isPending) return;
    lastStored.current = stored;
    setValues((current) => reseatIssueExecutionForm(stored, current));
  }, [stored, save.isPending]);

  const update = React.useCallback((patch: Partial<IssueExecutionFormValues>): void => {
    if (patch.cadence !== undefined) setCadenceDirty(true);
    setValues((current) => ({ ...current, ...patch }));
    setErrors((current) => {
      const remaining = { ...current };
      for (const field of Object.keys(patch) as Array<keyof IssueExecutionFormValues>) {
        if (field in remaining) delete remaining[field as keyof IssueExecutionFieldErrors];
      }
      return remaining;
    });
  }, []);

  const submit = (event: React.FormEvent<HTMLFormElement>): void => {
    event.preventDefault();
    if (!canEdit || save.isPending || submitting) return;
    const fieldErrors = validateIssueExecutionFields(values);
    setErrors(fieldErrors);
    if (Object.keys(fieldErrors).length > 0) return;

    setSubmitting(true);
    save
      .mutateAsync(buildIssueExecutionPayload({ values, cadenceDirty, stagesDirty: stagesChanged(values, stored) }))
      .then(
        (saved) => {
          lastStored.current = saved;
          setValues((current) => reseatIssueExecutionForm(saved, current));
          if (cadenceDirty) setCadenceDirty(true);
        },
        (error: unknown) => {
          notifyError(PROJECT_SAVE_FAILED_TITLE, saveFailureMessage(error));
        }
      )
      .finally(() => {
        setSubmitting(false);
      });
  };

  const formClass = canEdit ? "flex flex-col gap-(--space-6)" : "flex flex-col gap-(--space-6) opacity-60";
  return (
    <form
      data-testid="project-settings-issue-execution"
      aria-label="Issue Execution settings"
      className={formClass}
      onSubmit={submit}
    >
      <ExecutionSection values={values} errors={errors} disabled={!canEdit} onChange={update} />
      {canEdit ? (
        <div className="flex justify-end">
          <Button type="submit" loading={submitting || save.isPending}>
            {submitting || save.isPending ? SAVING_LABEL : SAVE_LABEL}
          </Button>
        </div>
      ) : null}
    </form>
  );
}

/** Skeleton shaped like the execution policy and save control. */
export function IssueExecutionSkeleton(): React.ReactElement {
  return (
    <div data-testid="project-settings-issue-execution-skeleton" className="flex flex-col gap-(--space-6)">
      <div className="flex flex-col gap-(--space-2)">
        <Skeleton className="h-4 w-48" />
        <Skeleton className="h-(--control-height-large) w-full" />
      </div>
      <div className="grid grid-cols-1 gap-(--space-6) md:grid-cols-2">
        <Skeleton className="h-(--control-height-large) w-full" />
        <Skeleton className="h-(--control-height-large) w-full" />
      </div>
      <Skeleton className="h-(--control-height) w-32 self-end" />
    </div>
  );
}

/**
 * The tab. The shell resolves the project row first; this screen waits for
 * its own settings read (skeleton) and seeds the shell's row from it so a
 * direct visit paints the header. Who can see it and who can edit it
 * matches General: every member reads, only admins write.
 */
export function ProjectSettingsIssueExecutionTab({
  workspaceSlug,
  projectId,
}: IssueExecutionTabProps): React.ReactElement {
  const { role } = useProjectSettings();
  const queryClient = useQueryClient();
  const detail = useGeneralDetail(workspaceSlug, projectId);
  const seeded = React.useRef(false);
  React.useEffect(() => {
    if (detail.data === undefined || seeded.current) return;
    seeded.current = true;
    seedProjectRow(queryClient, workspaceSlug, projectId, detail.data);
  }, [detail.data, projectId, queryClient, workspaceSlug]);

  if (detail.data === undefined) return <IssueExecutionSkeleton />;
  return (
    <IssueExecutionTabBody
      workspaceSlug={workspaceSlug}
      projectId={projectId}
      stored={detail.data}
      canEdit={role === 20}
    />
  );
}
