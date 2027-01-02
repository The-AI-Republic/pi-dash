// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import * as React from "react";
import { cn } from "../lib/cn";
import { FOCUS_RING } from "../lib/styles";
import { FieldScaffold, fieldInputErrorClasses } from "./FieldScaffold";

export interface TextareaProps extends React.TextareaHTMLAttributes<HTMLTextAreaElement> {
  label: string;
  hint?: string;
  error?: string;
  /** Resize the box to fit its content on every change (bounded by CSS max-height). */
  autoGrow?: boolean;
}

export function Textarea({
  label,
  hint,
  error,
  id,
  rows = 4,
  className,
  autoGrow = false,
  style,
  onInput,
  ...rest
}: TextareaProps): React.ReactElement {
  const generatedId = React.useId();
  const fieldId = id ?? generatedId;
  const ref = React.useRef<HTMLTextAreaElement>(null);
  const value = rest.value ?? rest.defaultValue;
  const resize = React.useCallback((): void => {
    const element = ref.current;
    if (element === null || !autoGrow) return;
    element.style.height = "auto";
    element.style.height = `${element.scrollHeight}px`;
  }, [autoGrow]);
  React.useEffect(() => {
    resize();
  }, [resize, value]);
  return (
    <FieldScaffold label={label} hint={hint} error={error} fieldId={fieldId}>
      {(describedBy) => (
        <textarea
          ref={ref}
          id={fieldId}
          rows={rows}
          aria-invalid={error ? true : undefined}
          aria-describedby={describedBy}
          style={style}
          onInput={(event) => {
            resize();
            onInput?.(event);
          }}
          className={cn(
            "text-body min-h-20 w-full resize-y rounded-(--radius-control) border border-(--border) bg-(--bg) px-(--space-4) py-(--space-3) text-(--text) placeholder:text-(--text-muted) focus:border-(--accent) focus:outline-none disabled:cursor-not-allowed disabled:opacity-50",
            fieldInputErrorClasses(Boolean(error)),
            FOCUS_RING,
            className
          )}
          {...rest}
        />
      )}
    </FieldScaffold>
  );
}
