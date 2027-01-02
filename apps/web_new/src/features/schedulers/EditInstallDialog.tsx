// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Edit one project install (parity/specs/agents.md §3, AGT-010). The same
// dialog opens from the list row, the install detail and the calendar
// drawer: start, zone, recurrence, project context, enabled flag, what
// runs do with their findings and the execution pod. A workspace admin
// can also expand the shared scheduler template (name, handle, description,
// prompt, color) and save both parts with one submit; the template request
// is sent only when the expanded section changed. It pre-fills from the
// stored binding, leaves itself open with a notice when the server refuses
// (naming which part was saved when one of the two writes fails), and
// refreshes every cached view that shows the template.

import type { Scheduler, SchedulerBinding, SchedulerUpdateInput } from "@open-dash/api-client";
import { isApiError } from "@open-dash/api-client";
import { Button, Dialog, Skeleton } from "@open-dash/kit";
import { useQueryClient } from "@tanstack/react-query";
import * as React from "react";

import { usePermissions } from "../../core/session/index.js";
import { notifyError, notifySuccess } from "../../shared/shell/index.js";
import {
  schedulerFailureMessage,
  schedulerFieldError,
  schedulerKeys,
  useSchedulerDetail,
  useUpdateScheduler,
} from "./api.js";
import {
  validateSchedulerDefinition,
  type SchedulerTemplateErrors,
  type SchedulerTemplateValue,
} from "./definition.js";
import { bindingKeys, schedulerBindingFailure, useUpdateSchedulerBinding } from "./installData.js";
import { occurrenceKeys } from "./occurrences.js";
import { OutcomeModeField } from "./OutcomeModeField.js";
import { PodField } from "./PodField.js";
import { DEFAULT_TZID, isoToLocalStart, localStartToIso, type ScheduleErrors, type ScheduleValue } from "./schedule.js";
import { ScheduleFields, useScheduleDraft } from "./ScheduleFields.js";
import { SchedulerDefinitionFields } from "./SchedulerDefinitionFields.js";

/** The editable draft of one install, ready for the schedule editor. */
export interface InstallDraft {
  schedule: ScheduleValue;
  outcomeMode: SchedulerBinding["outcome_mode"];
  pod: string | null;
}

/** The template fields the install dialog can edit alongside the install. */
export const TEMPLATE_FIELDS = ["name", "slug", "description", "prompt", "color"] as const;

/**
 * The stored row as a draft. The start arrives as a UTC instant and is
 * shown as browser-local wall time; an install that stored no zone reads
 * as the default the server would apply anyway; the rule string is
 * passed through untouched so the builder can decide whether it is
 * expressible.
 */
export function installDraftFromBinding(binding: SchedulerBinding): InstallDraft {
  return {
    schedule: {
      startsAt: isoToLocalStart(binding.dtstart),
      timeZone: binding.tzid || DEFAULT_TZID,
      rrule: binding.rrule,
      projectContext: binding.extra_context,
      enabled: binding.enabled,
    },
    outcomeMode: binding.outcome_mode,
    pod: binding.pod,
  };
}

/**
 * The PATCH payload for a draft; an empty pod means the project default,
 * and a blank zone means the default zone. The rule travels exactly as
 * it sits in the draft: a stored rule the person never edited is saved
 * byte for byte, and a typed one is saved as typed. The stored start
 * travels as `originalDtstart` so an untouched Starts at input saves the
 * stored instant back, even inside a DST repeated hour.
 */
export function installUpdatePayload(
  draft: InstallDraft,
  originalDtstart?: string
): {
  dtstart: string;
  tzid: string;
  rrule: string;
  extra_context: string;
  enabled: boolean;
  outcome_mode: SchedulerBinding["outcome_mode"];
  pod: string | null;
} {
  return {
    dtstart: localStartToIso(draft.schedule.startsAt, originalDtstart),
    tzid: draft.schedule.timeZone.trim() || DEFAULT_TZID,
    rrule: draft.schedule.rrule,
    extra_context: draft.schedule.projectContext.trim(),
    enabled: draft.schedule.enabled,
    outcome_mode: draft.outcomeMode,
    pod: draft.pod,
  };
}

/** The template values held by a scheduler definition row. */
export function templateValueFromScheduler(scheduler: Scheduler): SchedulerTemplateValue {
  return {
    name: scheduler.name,
    slug: scheduler.slug,
    description: scheduler.description,
    prompt: scheduler.prompt,
    color: scheduler.color,
  };
}

/**
 * The template PATCH payload: only fields that differ from the baseline,
 * and never the immutable handle. Null when nothing changed, so an
 * untouched or closed template section sends no request at all.
 */
export function templateUpdatePayload(
  baseline: SchedulerTemplateValue,
  draft: SchedulerTemplateValue
): SchedulerUpdateInput | null {
  const input: SchedulerUpdateInput = {};
  const name = draft.name.trim();
  if (name !== baseline.name) input.name = name;
  if (draft.description !== baseline.description) input.description = draft.description;
  if (draft.prompt !== baseline.prompt) input.prompt = draft.prompt;
  if (draft.color !== baseline.color) input.color = draft.color;
  return Object.keys(input).length === 0 ? null : input;
}

/** Local validation for the template fields; the handle stays locked. */
export function templateValidationErrors(draft: SchedulerTemplateValue, lockedSlug: string): SchedulerTemplateErrors {
  const errors = validateSchedulerDefinition({
    ...draft,
    slug: lockedSlug,
    isEnabled: true,
  });
  const mapped: SchedulerTemplateErrors = {};
  for (const field of TEMPLATE_FIELDS) {
    if (errors[field] !== undefined) mapped[field] = errors[field];
  }
  return mapped;
}

/** Server field errors for a refused template PATCH, keyed like the fields. */
export function templateServerErrors(error: unknown): SchedulerTemplateErrors {
  const mapped: SchedulerTemplateErrors = {};
  for (const field of TEMPLATE_FIELDS) {
    const message = schedulerFieldError(error, field);
    if (message !== undefined) mapped[field] = message;
  }
  return mapped;
}

function templateFailureDetail(error: unknown): string {
  const mapped = templateServerErrors(error);
  for (const field of TEMPLATE_FIELDS) {
    const message = mapped[field];
    if (message !== undefined) return message;
  }
  return schedulerFailureMessage(error);
}

/** Server field errors for a refused install PATCH, mapped onto the schedule fields. */
export function bindingServerScheduleErrors(error: unknown): { schedule: ScheduleErrors; pod: string | undefined } {
  if (!isApiError(error)) return { schedule: {}, pod: undefined };
  const fields = error.fields ?? {};
  const message = (name: string): string | undefined => {
    const messages = fields[name];
    return messages === undefined || messages.length === 0 ? undefined : messages.join(" ");
  };
  const schedule: ScheduleErrors = {};
  const startsAt = message("dtstart");
  if (startsAt !== undefined) schedule.startsAt = startsAt;
  const rrule = message("rrule");
  if (rrule !== undefined) schedule.rrule = rrule;
  const timeZone = message("tzid");
  if (timeZone !== undefined) schedule.timeZone = timeZone;
  const projectContext = message("extra_context");
  if (projectContext !== undefined) schedule.projectContext = projectContext;
  const enabled = message("enabled");
  if (enabled !== undefined) schedule.enabled = enabled;
  return { schedule, pod: message("pod") };
}

export interface EditInstallDialogProps {
  workspaceSlug: string;
  projectId: string;
  /** The install being edited; null keeps the dialog closed. */
  binding: SchedulerBinding | null;
  onClose: () => void;
  /** Runs after a successful save so each caller can settle its own view. */
  onSaved?: (() => void) | undefined;
}

interface EditFormProps {
  workspaceSlug: string;
  projectId: string;
  binding: SchedulerBinding;
  onClose: () => void;
  onSaved: (() => void) | undefined;
}

interface SaveNotice {
  title: string;
  message: string;
}

function EditForm({ workspaceSlug, projectId, binding, onClose, onSaved }: EditFormProps): React.ReactElement {
  const queryClient = useQueryClient();
  const permissions = usePermissions(workspaceSlug);
  const canEditTemplate = permissions.isAdmin;
  const updateBinding = useUpdateSchedulerBinding(workspaceSlug, { silent: true });
  const updateTemplate = useUpdateScheduler(workspaceSlug, { silent: true });
  const [draft] = React.useState<InstallDraft>(() => installDraftFromBinding(binding));
  const schedule = useScheduleDraft(draft.schedule);
  const [outcomeMode, setOutcomeMode] = React.useState(draft.outcomeMode);
  const [pod, setPod] = React.useState<string | null>(draft.pod);
  const [installErrors, setInstallErrors] = React.useState<ScheduleErrors>({});
  const [podError, setPodError] = React.useState<string | undefined>();
  const [templateOpen, setTemplateOpen] = React.useState(false);
  const templateDetail = useSchedulerDetail(workspaceSlug, binding.scheduler, templateOpen && canEditTemplate);
  const [templateBaseline, setTemplateBaseline] = React.useState<SchedulerTemplateValue | null>(null);
  const [templateDraft, setTemplateDraft] = React.useState<SchedulerTemplateValue | null>(null);
  const [templateErrors, setTemplateErrors] = React.useState<SchedulerTemplateErrors>({});
  const [confirmDiscard, setConfirmDiscard] = React.useState(false);
  const [saveNotice, setSaveNotice] = React.useState<SaveNotice | null>(null);
  const [submitting, setSubmitting] = React.useState(false);
  const submittingRef = React.useRef(false);
  const initializedTemplate = React.useRef<string | null>(null);

  // Fill the template draft once per scheduler from the detail read; a
  // background refresh after a save must not overwrite the open form.
  React.useEffect(() => {
    if (!templateOpen || templateDetail.data === undefined) return;
    if (initializedTemplate.current === templateDetail.data.id) return;
    initializedTemplate.current = templateDetail.data.id;
    const value = templateValueFromScheduler(templateDetail.data);
    setTemplateBaseline(value);
    setTemplateDraft(value);
    setTemplateErrors({});
  }, [templateOpen, templateDetail.data]);

  const templateLoading =
    templateOpen && (templateDetail.isPending || (templateDetail.isSuccess && templateDraft === null));
  const saving = submitting || updateBinding.isPending || updateTemplate.isPending;
  const saveDisabled = saving || templateLoading;
  const templateChanged =
    templateBaseline !== null &&
    templateDraft !== null &&
    templateUpdatePayload(templateBaseline, templateDraft) !== null;
  const idPrefix = `edit-install-${binding.id}`;

  function changeSchedule<K extends keyof ScheduleValue>(field: K, next: ScheduleValue[K]): void {
    schedule.change(field, next);
    setInstallErrors((current) => {
      if (current[field] === undefined) return current;
      const updated: ScheduleErrors = { ...current };
      delete updated[field];
      return updated;
    });
    setSaveNotice(null);
  }

  function changeTemplate(field: keyof SchedulerTemplateValue, next: string): void {
    setTemplateDraft((current) => (current === null ? current : { ...current, [field]: next }));
    setTemplateErrors((current) => {
      if (current[field] === undefined) return current;
      const updated: SchedulerTemplateErrors = { ...current };
      delete updated[field];
      return updated;
    });
    setSaveNotice(null);
  }

  function closeTemplateSection(): void {
    setTemplateOpen(false);
    setTemplateDraft(templateBaseline);
    setTemplateErrors({});
    setConfirmDiscard(false);
  }

  function toggleTemplate(): void {
    if (saving) return;
    if (templateOpen) {
      if (templateChanged) {
        setConfirmDiscard(true);
        return;
      }
      closeTemplateSection();
      return;
    }
    setConfirmDiscard(false);
    setTemplateOpen(true);
  }

  async function submit(): Promise<void> {
    if (saveDisabled || submittingRef.current) return;
    const scheduleValid = schedule.validate();
    let nextTemplatePayload: SchedulerUpdateInput | null = null;
    let nextTemplateErrors: SchedulerTemplateErrors = {};
    if (templateOpen && templateBaseline !== null && templateDraft !== null) {
      nextTemplatePayload = templateUpdatePayload(templateBaseline, templateDraft);
      if (nextTemplatePayload !== null) {
        nextTemplateErrors = templateValidationErrors(templateDraft, templateBaseline.slug);
      }
    }
    setTemplateErrors(nextTemplateErrors);
    const templateValid = Object.values(nextTemplateErrors).every((message) => message === undefined);
    if (!scheduleValid || !templateValid) return;

    const payload = installUpdatePayload({ schedule: schedule.value, outcomeMode, pod }, binding.dtstart);
    setInstallErrors({});
    setPodError(undefined);
    setSaveNotice(null);
    submittingRef.current = true;
    setSubmitting(true);

    let templateSaved = false;
    let templateFailure: unknown;
    let installSaved = false;
    let installFailure: unknown;

    try {
      if (nextTemplatePayload !== null && templateBaseline !== null && templateDraft !== null) {
        try {
          const updated = await updateTemplate.mutateAsync({
            schedulerId: binding.scheduler,
            input: nextTemplatePayload,
          });
          templateSaved = true;
          const savedValue = templateValueFromScheduler(updated);
          setTemplateBaseline(savedValue);
          setTemplateDraft(savedValue);
          setTemplateErrors({});
        } catch (error) {
          templateFailure = error;
        }
      }

      try {
        await updateBinding.mutateAsync({ projectId, bindingId: binding.id, input: payload });
        installSaved = true;
      } catch (error) {
        installFailure = error;
      }

      // Refresh every view that renders the template's name, color,
      // description or prompt, whichever part actually landed.
      const refreshes: Array<Promise<void>> = [];
      if (templateSaved) {
        refreshes.push(
          queryClient.invalidateQueries({ queryKey: schedulerKeys.detail(workspaceSlug, binding.scheduler) }),
          queryClient.invalidateQueries({ queryKey: bindingKeys.list(workspaceSlug, projectId) }),
          queryClient.invalidateQueries({ queryKey: bindingKeys.detail(workspaceSlug, projectId, binding.id) }),
          queryClient.invalidateQueries({ queryKey: occurrenceKeys.all(workspaceSlug, projectId) })
        );
      } else if (installSaved) {
        refreshes.push(queryClient.invalidateQueries({ queryKey: occurrenceKeys.all(workspaceSlug, projectId) }));
      }
      if (refreshes.length > 0) await Promise.all(refreshes);
    } finally {
      submittingRef.current = false;
      setSubmitting(false);
    }

    if (installSaved && templateFailure === undefined) {
      notifySuccess(
        templateSaved ? "Install and scheduler template updated" : "Install updated",
        "Subsequent runs use the new settings."
      );
      onSaved?.();
      onClose();
      return;
    }

    if (templateFailure !== undefined) {
      const fieldErrors = templateServerErrors(templateFailure);
      if (Object.keys(fieldErrors).length > 0) {
        setTemplateErrors((current) => ({ ...current, ...fieldErrors }));
      }
    }
    if (installFailure !== undefined) {
      const mapped = bindingServerScheduleErrors(installFailure);
      if (Object.keys(mapped.schedule).length > 0) setInstallErrors(mapped.schedule);
      if (mapped.pod !== undefined) setPodError(mapped.pod);
    }

    const templateDetailText = templateFailure === undefined ? "" : templateFailureDetail(templateFailure);
    const installDetailText = installFailure === undefined ? "" : schedulerBindingFailure(installFailure);

    if (installSaved && templateFailure !== undefined) {
      const title = "Scheduler template not saved";
      const message = `The install settings were saved. The scheduler template was not saved: ${templateDetailText}`;
      setSaveNotice({ title, message });
      notifyError(title, message);
    } else if (templateSaved && installFailure !== undefined) {
      const title = "Install settings not saved";
      const message = `The scheduler template was saved. The install settings were not saved: ${installDetailText}`;
      setSaveNotice({ title, message });
      notifyError(title, message);
    } else if (templateFailure !== undefined && installFailure !== undefined) {
      const title = "Nothing was saved";
      const message = `Install settings: ${installDetailText} Scheduler template: ${templateDetailText}`;
      setSaveNotice({ title, message });
      notifyError(title, message);
    } else {
      notifyError("Something went wrong", installFailure === undefined ? templateDetailText : installDetailText);
    }
  }

  return (
    <form
      className="flex flex-col gap-(--space-5)"
      onSubmit={(event) => {
        event.preventDefault();
        void submit();
      }}
    >
      <ScheduleFields
        idPrefix={idPrefix}
        value={schedule.value}
        errors={{ ...schedule.errors, ...installErrors }}
        disabled={saving}
        onChange={changeSchedule}
      />
      <OutcomeModeField value={outcomeMode} disabled={saving} onChange={setOutcomeMode} />
      <PodField
        workspaceSlug={workspaceSlug}
        projectId={projectId}
        value={pod}
        disabled={saving}
        error={podError}
        onChange={(next) => {
          setPod(next);
          setPodError(undefined);
          setSaveNotice(null);
        }}
      />

      {canEditTemplate ? (
        <div className="flex flex-col gap-(--space-4) border-t border-(--border) pt-(--space-4)">
          <div>
            <Button
              type="button"
              variant="secondary"
              aria-expanded={templateOpen}
              loading={templateLoading}
              disabled={saving || templateLoading}
              onClick={toggleTemplate}
            >
              Edit scheduler template
            </Button>
          </div>

          {confirmDiscard ? (
            <div
              role="alert"
              className="flex flex-wrap items-center justify-between gap-(--space-3) rounded-(--radius-control) border border-(--border) bg-(--subtle) p-(--space-3)"
            >
              <span className="text-body text-(--text)">Discard your unsaved scheduler template changes?</span>
              <div className="flex gap-(--space-2)">
                <Button type="button" variant="secondary" size="small" onClick={() => setConfirmDiscard(false)}>
                  Keep editing
                </Button>
                <Button type="button" variant="danger" size="small" onClick={closeTemplateSection}>
                  Discard changes
                </Button>
              </div>
            </div>
          ) : null}

          {templateOpen ? (
            templateDetail.isError ? (
              <div
                role="alert"
                className="flex flex-col items-start gap-(--space-2) rounded-(--radius-control) border border-(--danger) bg-(--surface) p-(--space-3)"
              >
                <p className="text-body text-(--danger)">Could not load the scheduler template.</p>
                <p className="text-meta text-(--text-muted)">{schedulerFailureMessage(templateDetail.error)}</p>
                <Button type="button" variant="secondary" size="small" onClick={() => void templateDetail.refetch()}>
                  Try again
                </Button>
              </div>
            ) : templateLoading ? (
              <div role="status" aria-label="Loading scheduler template" className="flex flex-col gap-(--space-2)">
                <Skeleton width="100%" height="16px" />
                <Skeleton width="100%" height="56px" />
              </div>
            ) : templateDraft !== null && templateDetail.data !== undefined ? (
              <>
                <p
                  role="note"
                  className="text-meta rounded-(--radius-control) border border-(--border) bg-(--subtle) p-(--space-3) text-(--text-muted)"
                >
                  {`This template is shared. Changes apply to every project where this scheduler is installed (${
                    templateDetail.data.active_binding_count
                  } active install${templateDetail.data.active_binding_count === 1 ? "" : "s"}).`}
                </p>
                <SchedulerDefinitionFields
                  value={templateDraft}
                  errors={templateErrors}
                  disabled={saving}
                  slugLocked
                  slugLabel="Slug"
                  promptLabel="Prompt"
                  slugHint="Handles cannot change after creation."
                  descriptionRows={3}
                  promptRows={6}
                  onChange={changeTemplate}
                />
              </>
            ) : null
          ) : null}
        </div>
      ) : null}

      {saveNotice === null ? null : (
        <div role="alert" className="rounded-(--radius-control) border border-(--danger) bg-(--surface) p-(--space-3)">
          <p className="text-body font-medium text-(--danger)">{saveNotice.title}</p>
          <p className="text-meta text-(--text)">{saveNotice.message}</p>
        </div>
      )}

      <div className="flex justify-end gap-(--space-3)">
        <Button variant="ghost" disabled={saving} onClick={onClose}>
          Cancel
        </Button>
        <Button type="submit" variant="primary" loading={saving} disabled={saveDisabled}>
          {saving ? "Saving…" : "Save changes"}
        </Button>
      </div>
    </form>
  );
}

export function EditInstallDialog({
  workspaceSlug,
  projectId,
  binding,
  onClose,
  onSaved,
}: EditInstallDialogProps): React.ReactElement {
  return (
    <Dialog
      open={binding !== null}
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
      title="Edit scheduler install"
      description={
        binding === null
          ? ""
          : `${binding.scheduler_name} on this project. Saving changes the schedule of every later run.`
      }
      className="max-w-3xl"
    >
      {binding === null ? null : (
        <EditForm
          key={binding.id}
          workspaceSlug={workspaceSlug}
          projectId={projectId}
          binding={binding}
          onClose={onClose}
          onSaved={onSaved}
        />
      )}
    </Dialog>
  );
}
