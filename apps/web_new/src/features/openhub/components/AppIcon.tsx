// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Shared app icon chain (written from parity/specs/cloud.md §6,
// CLOUD-028): self-hosted graphic first, then the proxied external
// address, then the letter tile; a dark logo on a dark theme sits on a
// white plate so it stays visible. The card row and the detail header
// render the same chain.
import type { OpenhubApp } from "@open-dash/api-client";
import { cn } from "@open-dash/kit";
import * as React from "react";

import { getAppClient } from "../../../core/api/client.js";
import { useResolvedScheme } from "../../../core/theme/index.js";
import {
  appIconSource,
  appLetter,
  firstIconStage,
  isDarkIconImage,
  nextIconStage,
  type AppIconStage,
} from "../lib/cards.js";

export interface AppIconProps {
  app: OpenhubApp;
  iconTestId: string;
  tileTestId: string;
  /** Size utility shared by the image and the letter tile. */
  sizeClassName?: string;
  className?: string;
}

export function AppIcon({
  app,
  iconTestId,
  tileTestId,
  sizeClassName = "size-10",
  className,
}: AppIconProps): React.ReactElement {
  const [icon, setIcon] = React.useState(() => ({ forApp: app.appId, stage: firstIconStage(app) }));
  // Same slot, new row: restart the chain (the pager's render-time
  // reset pattern — the effect-free way to follow a prop change).
  const stage: AppIconStage = icon.forApp === app.appId ? icon.stage : firstIconStage(app);
  if (icon.forApp !== app.appId) {
    setIcon({ forApp: app.appId, stage });
  }
  const iconSource = appIconSource(app, stage, getAppClient().baseUrl);
  // A black logo on a transparent background disappears on a dark
  // theme: those icons sit on a white plate there (checked per image).
  const { scheme, customDark } = useResolvedScheme();
  const darkTheme = scheme === "dark" || scheme === "dark-contrast" || (scheme === "custom" && customDark);
  const [darkIcon, setDarkIcon] = React.useState<{ src: string; dark: boolean } | null>(null);
  const plated = darkTheme && darkIcon !== null && darkIcon.src === iconSource && darkIcon.dark;

  if (iconSource === null) {
    return (
      <span
        aria-hidden="true"
        data-testid={tileTestId}
        className={cn(
          "text-emphasis inline-flex shrink-0 items-center justify-center rounded-(--radius-control) bg-(--subtle) font-medium text-(--text-muted) select-none",
          sizeClassName,
          className
        )}
      >
        {appLetter(app.name)}
      </span>
    );
  }
  return (
    <img
      src={iconSource}
      alt=""
      data-testid={iconTestId}
      data-plated={plated ? "true" : undefined}
      className={cn(
        "shrink-0 rounded-(--radius-control) object-contain",
        plated && "bg-white p-(--space-2)",
        sizeClassName,
        className
      )}
      onLoad={(event) => setDarkIcon({ src: iconSource, dark: isDarkIconImage(event.currentTarget) })}
      onError={() => setIcon({ forApp: app.appId, stage: nextIconStage(app, stage) })}
    />
  );
}
