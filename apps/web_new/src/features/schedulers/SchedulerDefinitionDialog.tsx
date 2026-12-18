// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Shared create/edit dialog for scheduler definitions (AGT-002/003/005).
// The project-side author flow reuses this public component in NEWFRONT-584.

import type { Scheduler } from "@open-dash/api-client";
import { Button, Dialog, Input, Switch, Textarea } from "@open-dash/kit";
import * as React from "react";

import { schedulerFieldError, useCreateScheduler, useUpdateScheduler } from "./api.js";
import { SchedulerColorField } from "./SchedulerColorField.js";
import {
  deriveSchedulerHandle,
  emptySchedulerDefinition,
  hasSchedulerDefinitionErrors,
  validateSchedulerDefinition,
  type SchedulerDefinitionErrors,
  type SchedulerDefinitionValue,
} from "./definition.js";

export interface SchedulerDefinitionDialogProps {
  workspaceSlug: string;
  open: boolean;
  scheduler?: Scheduler | null | undefined;
  onClose: () => void;
}

function valueFromScheduler(scheduler: Scheduler | null): SchedulerDefinitionValue {
  if (scheduler === null) return emptySchedulerDefinition();
  return {
    name: scheduler.name,
    description: scheduler.description,
    prompt: scheduler.prompt,
    color: scheduler.color,
    isEnabled: scheduler.is_enabled,
  };
}

function mergeServerErrors(error: unknown, clientErrors: SchedulerDefinitionErrors): SchedulerDefinitionErrors {
  const merged = { ...clientErrors };
  const fields: Array<[keyof SchedulerDefinitionValue, string]> = [
    ["name", "name"],
    ["description", "description"],
    ["prompt", "prompt"],
    ["color", "color"],
    ["isEnabled", "is_enabled"],
  ];
  for (const [local, remote] of fields) {
    const message = schedulerFieldError(error, remote);
    if (merged[local] === undefined && message !== undefined) merged[local] = message;
  }
  // The server derives the slug from the name (PDASHOSS01-319), so a slug
  // refusal — from an older server — is really about the name typed above.
  if (merged.name === undefined) {
    const slugMessage = schedulerFieldError(error, "slug");
    if (slugMessage !== undefined) merged.name = slugMessage;
  }
  return merged;
}

function errorProp(error: string | undefined): { error?: string } {
  return error === undefined ? {} : { error };
}

interface SchedulerDefinitionFormProps {
  workspaceSlug: string;
  scheduler: Scheduler | null;
  onClose: () => void;
}

function SchedulerDefinitionForm({
  workspaceSlug,
  scheduler,
  onClose,
}: SchedulerDefinitionFormProps): React.ReactElement {
  const editing = scheduler !== null;
  const create = useCreateScheduler(workspaceSlug);
  const update = useUpdateScheduler(workspaceSlug);
  const mutation = editing ? update : create;
  const [value, setValue] = React.useState(() => valueFromScheduler(scheduler));
  const [clientErrors, setClientErrors] = React.useState<SchedulerDefinitionErrors>({});
  const errors = mergeServerErrors(mutation.error, clientErrors);
  // The handle is server-derived from the name (PDASHOSS01-319). Built-in
  // definitions keep their stored handle; everything else takes effect on
  // save, so the preview follows the name being typed.
  const builtinHandle = scheduler !== null && scheduler.is_builtin ? scheduler.slug : null;
  const derivedHandle = deriveSchedulerHandle(value.name);
  const handlePreview = builtinHandle ?? derivedHandle;

  function change<K extends keyof SchedulerDefinitionValue>(field: K, next: SchedulerDefinitionValue[K]): void {
    setValue((current) => ({ ...current, [field]: next }));
    setClientErrors((current) => ({ ...current, [field]: undefined }));
  }

  async function submit(): Promise<void> {
    const nextErrors = validateSchedulerDefinition(value);
    setClientErrors(nextErrors);
    if (hasSchedulerDefinitionErrors(nextErrors)) return;
    if (scheduler === null) {
      await create.mutateAsync({
        name: value.name.trim(),
        description: value.description,
        prompt: value.prompt,
        color: value.color,
        is_enabled: value.isEnabled,
      });
    } else {
      await update.mutateAsync({
        schedulerId: scheduler.id,
        input: {
          name: value.name.trim(),
          description: value.description,
          prompt: value.prompt,
          color: value.color,
          is_enabled: value.isEnabled,
        },
      });
    }
    onClose();
  }

  return (
    <form
      aria-label={editing ? "Edit scheduler" : "Create scheduler"}
      className="flex flex-col gap-(--space-5)"
      onSubmit={(event) => {
        event.preventDefault();
        void submit().catch(() => undefined);
      }}
    >
      <Input
        label="Name"
        value={value.name}
        disabled={mutation.isPending}
        {...errorProp(errors.name)}
        autoFocus
        onChange={(event) => {
          change("name", event.target.value);
        }}
      />
      <p className="text-meta text-(--text-muted)" data-testid="scheduler-handle-preview">
        {builtinHandle !== null ? (
          <>
            Handle <span className="font-mono">{handlePreview}</span> stays the same for built-in schedulers.
          </>
        ) : (
          <>
            Handle <span className="font-mono">{handlePreview === "" ? "—" : handlePreview}</span> is set from
            the name.
          </>
        )}
      </p>
      <Textarea
        label="Description"
        value={value.description}
        disabled={mutation.isPending}
        {...errorProp(errors.description)}
        rows={3}
        onChange={(event) => change("description", event.target.value)}
      />
      <Textarea
        label="Base prompt"
        value={value.prompt}
        disabled={mutation.isPending}
        {...errorProp(errors.prompt)}
        rows={6}
        onChange={(event) => change("prompt", event.target.value)}
      />
      <SchedulerColorField
        value={value.color}
        disabled={mutation.isPending}
        error={errors.color}
        onChange={(color) => change("color", color)}
      />
      <div className="flex items-center justify-between gap-(--space-4) rounded-(--radius-control) border border-(--border) p-(--space-4)">
        <div>
          <p className="text-body font-medium text-(--text)">Enabled</p>
          <p className="text-meta text-(--text-muted)">Allow project installs to fire this definition.</p>
          {errors.isEnabled ? <p className="text-meta text-(--danger)">{errors.isEnabled}</p> : null}
        </div>
        <Switch
          label="Scheduler enabled"
          checked={value.isEnabled}
          disabled={mutation.isPending}
          onCheckedChange={(checked) => change("isEnabled", checked)}
        />
      </div>
      <div className="flex justify-end gap-(--space-3)">
        <Button variant="ghost" disabled={mutation.isPending} onClick={onClose}>
          Cancel
        </Button>
        <Button variant="primary" type="submit" loading={mutation.isPending}>
          {editing ? "Save scheduler" : "Create scheduler"}
        </Button>
      </div>
    </form>
  );
}

export function SchedulerDefinitionDialog({
  workspaceSlug,
  open,
  scheduler = null,
  onClose,
}: SchedulerDefinitionDialogProps): React.ReactElement {
  const editing = scheduler !== null;
  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
      nonDismissable={false}
      title={editing ? "Edit scheduler" : "Create scheduler"}
      description={editing ? "Update the reusable definition." : "Create a definition projects can install."}
    >
      {open ? (
        <SchedulerDefinitionForm
          key={scheduler?.id ?? "create"}
          workspaceSlug={workspaceSlug}
          scheduler={scheduler}
          onClose={onClose}
        />
      ) : null}
    </Dialog>
  );
}
