/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/admin) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import React from "react";
import { Button } from "@pi-dash/propel/button";

type Props = {
  title: string;
  description?: React.ReactNode;
  image?: string;
  primaryButton?: {
    icon?: any;
    text: string;
    onClick: () => void;
  };
  secondaryButton?: React.ReactNode;
  disabled?: boolean;
};

export function EmptyState({ title, description, image, primaryButton, secondaryButton, disabled = false }: Props) {
  return (
    <div className={`flex h-full w-full items-center justify-center`}>
      <div className="flex w-full flex-col items-center text-center">
        {image && <img src={image} className="w-52 sm:w-60" alt={primaryButton?.text || "button image"} />}
        <h6 className="mt-6 mb-3 text-18 font-semibold sm:mt-8">{title}</h6>
        {description && <p className="mb-7 px-5 text-tertiary sm:mb-8">{description}</p>}
        <div className="flex items-center gap-4">
          {primaryButton && (
            <Button
              variant="primary"
              prependIcon={primaryButton.icon}
              onClick={primaryButton.onClick}
              disabled={disabled}
              size="lg"
            >
              {primaryButton.text}
            </Button>
          )}
          {secondaryButton}
        </div>
      </div>
    </div>
  );
}
