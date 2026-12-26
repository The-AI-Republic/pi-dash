// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Catalog app card (written from parity/specs/cloud.md §6,
// CLOUD-028): the installed and unfinished markers, state-driven
// actions behind a per-card busy guard, and the self-hosted-graphic
// to proxy to letter-tile icon chain.
import type { OpenhubApp } from "@open-dash/api-client";
import { Button } from "@open-dash/kit";
import * as React from "react";

import { getAppClient } from "../../../core/api/client.js";
import { useResolvedScheme } from "../../../core/theme/index.js";
import {
  appCardActions,
  appAuthLabel,
  appCardBadge,
  appIconSource,
  appLetter,
  firstIconStage,
  hasText,
  isDarkIconImage,
  nextIconStage,
  type AppCardAction,
  type AppIconStage,
} from "../lib/cards.js";

export const APP_INSTALLED_BADGE = "Installed";
export const APP_NEEDS_CONNECTION_BADGE = "Needs connection";

export interface AppCardProps {
  app: OpenhubApp;
  onInstall: (app: OpenhubApp) => Promise<void>;
  onConnect: (app: OpenhubApp) => Promise<void>;
  onUninstall: (app: OpenhubApp) => Promise<void>;
}

export function AppCard({ app, onInstall, onConnect, onUninstall }: AppCardProps): React.ReactElement {
  const [busy, setBusy] = React.useState(false);
  const [icon, setIcon] = React.useState(() => ({ forApp: app.appId, stage: firstIconStage(app) }));
  // Same slot, new row: restart the chain (the pager's render-time
  // reset pattern — the effect-free way to follow a prop change).
  const stage: AppIconStage = icon.forApp === app.appId ? icon.stage : firstIconStage(app);
  if (icon.forApp !== app.appId) {
    setIcon({ forApp: app.appId, stage });
  }
  const badge = appCardBadge(app);
  const actions = appCardActions(app);
  const handlers: Record<AppCardAction, (target: OpenhubApp) => Promise<void>> = {
    Install: onInstall,
    Connect: onConnect,
    Uninstall: onUninstall,
  };
  const iconSource = appIconSource(app, stage, getAppClient().baseUrl);

  const run = (action: (target: OpenhubApp) => Promise<void>) => (): void => {
    if (busy) return;
    setBusy(true);
    void (async () => {
      try {
        await action(app);
      } finally {
        setBusy(false);
      }
    })();
  };

  const auth = appAuthLabel(app.authType);
  // A black logo on a transparent background disappears on a dark
  // theme: those icons sit on a white plate there (checked per image).
  const { scheme, customDark } = useResolvedScheme();
  const darkTheme = scheme === "dark" || scheme === "dark-contrast" || (scheme === "custom" && customDark);
  const [darkIcon, setDarkIcon] = React.useState<{ src: string; dark: boolean } | null>(null);
  const plated = darkTheme && darkIcon !== null && darkIcon.src === iconSource && darkIcon.dark;

  return (
    <li data-testid="app-card" data-app-id={app.appId} className="flex min-w-0 items-start gap-(--space-8)">
      {iconSource === null ? (
        <span
          aria-hidden="true"
          data-testid="app-card-tile"
          className="text-emphasis mt-(--space-6) inline-flex size-10 shrink-0 items-center justify-center rounded-(--radius-control) bg-(--subtle) font-medium text-(--text-muted) select-none"
        >
          {appLetter(app.name)}
        </span>
      ) : (
        <img
          src={iconSource}
          alt=""
          data-testid="app-card-icon"
          data-plated={plated ? "true" : undefined}
          className={
            plated
              ? "mt-(--space-6) size-10 shrink-0 rounded-(--radius-control) bg-white object-contain p-(--space-2)"
              : "mt-(--space-6) size-10 shrink-0 rounded-(--radius-control) object-contain"
          }
          onLoad={(event) => setDarkIcon({ src: iconSource, dark: isDarkIconImage(event.currentTarget) })}
          onError={() => setIcon({ forApp: app.appId, stage: nextIconStage(app, stage) })}
        />
      )}
      <div className="flex min-w-0 flex-1 items-center gap-(--space-6) border-b border-(--border) py-(--space-6)">
        <div className="flex min-w-0 flex-1 flex-col gap-(--space-1)">
          <h3 data-testid="app-card-name" className="text-emphasis truncate text-(--text)">
            {app.name}
          </h3>
          {hasText(app.description) ? (
            <p className="text-body truncate text-(--text-muted)" title={app.description}>
              {app.description}
            </p>
          ) : null}
          {badge === null && auth === null ? null : (
            <p className="text-meta flex flex-wrap items-center gap-x-(--space-2) text-(--text-muted)">
              {badge === null ? null : (
                <span className="inline-flex items-center gap-(--space-2)">
                  <span
                    aria-hidden="true"
                    className={
                      badge === "installed"
                        ? "size-1.5 rounded-(--radius-full) bg-(--success)"
                        : "size-1.5 rounded-(--radius-full) bg-(--warning)"
                    }
                  />
                  <span>{badge === "installed" ? APP_INSTALLED_BADGE : APP_NEEDS_CONNECTION_BADGE}</span>
                </span>
              )}
              {badge !== null && auth !== null ? <span aria-hidden="true">·</span> : null}
              {auth === null ? null : <span>{auth}</span>}
            </p>
          )}
        </div>
        <div className="flex shrink-0 gap-(--space-2)">
          {actions.map((action) => (
            <Button
              key={action}
              size="small"
              variant={action === "Uninstall" ? "ghost" : action === "Connect" ? "primary" : "secondary"}
              loading={busy}
              onClick={run(handlers[action])}
            >
              {action}
            </Button>
          ))}
        </div>
      </div>
    </li>
  );
}
