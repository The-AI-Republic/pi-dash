// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// The reusable scheduler template fields (name, handle/slug, description,
// prompt and color) shared by the workspace definition dialog, the project
// author path and the install edit dialog's expanded template section.

import { Input, Textarea } from "@open-dash/kit";
import * as React from "react";

import { SchedulerColorField } from "./SchedulerColorField.js";
import type { SchedulerTemplateErrors, SchedulerTemplateValue } from "./definition.js";

/** The description is optional on the API and the model. */
export const DESCRIPTION_LABEL = "Description (optional)";

export interface SchedulerDefinitionFieldsProps {
  value: SchedulerTemplateValue;
  errors?: SchedulerTemplateErrors | undefined;
  disabled?: boolean;
  /** Lock the handle; existing definitions keep their handle. */
  slugLocked?: boolean;
  /** Label for the handle field; the workspace form calls it "Handle". */
  slugLabel?: string;
  slugHint?: string | undefined;
  /** Label for the prompt field; the workspace form calls it "Base prompt". */
  promptLabel?: string;
  promptHint?: string | undefined;
  autoFocusName?: boolean;
  descriptionRows?: number;
  promptRows?: number;
  onChange: (field: keyof SchedulerTemplateValue, next: string) => void;
}

function errorProp(error: string | undefined): { error?: string } {
  return error === undefined ? {} : { error };
}

export function SchedulerDefinitionFields({
  value,
  errors = {},
  disabled = false,
  slugLocked = false,
  slugLabel = "Handle",
  slugHint,
  promptLabel = "Base prompt",
  promptHint,
  autoFocusName = false,
  descriptionRows = 3,
  promptRows = 6,
  onChange,
}: SchedulerDefinitionFieldsProps): React.ReactElement {
  return (
    <div className="flex flex-col gap-(--space-4)">
      <Input
        label="Name"
        value={value.name}
        disabled={disabled}
        autoFocus={autoFocusName}
        {...errorProp(errors.name)}
        onChange={(event) => onChange("name", event.target.value)}
      />
      <Input
        label={slugLabel}
        value={value.slug}
        disabled={slugLocked || disabled}
        {...(slugHint === undefined ? {} : { hint: slugHint })}
        autoComplete="off"
        {...errorProp(errors.slug)}
        onChange={(event) => onChange("slug", event.target.value.toLowerCase())}
      />
      <Textarea
        label={DESCRIPTION_LABEL}
        value={value.description}
        disabled={disabled}
        rows={descriptionRows}
        {...errorProp(errors.description)}
        onChange={(event) => onChange("description", event.target.value)}
      />
      <Textarea
        label={promptLabel}
        value={value.prompt}
        disabled={disabled}
        rows={promptRows}
        {...(promptHint === undefined ? {} : { hint: promptHint })}
        {...errorProp(errors.prompt)}
        onChange={(event) => onChange("prompt", event.target.value)}
      />
      <SchedulerColorField
        value={value.color}
        disabled={disabled}
        error={errors.color}
        onChange={(color) => onChange("color", color)}
      />
    </div>
  );
}
