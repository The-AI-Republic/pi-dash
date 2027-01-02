// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Catalog app card (written from parity/specs/cloud.md §6,
// CLOUD-028): the installed and unfinished markers, state-driven
// actions behind a per-card busy guard, and the self-hosted-graphic
// to proxy to letter-tile icon chain. The identity half of the row links
// to the app detail page; the action buttons stay outside the link so
// they act in place without navigating.
import type { OpenhubApp } from "@open-dash/api-client";
import { Button } from "@open-dash/kit";
import { Link, useRouter } from "@tanstack/react-router";
import * as React from "react";

import { appCardActions, appAuthLabel, appCardBadge, hasText, type AppCardAction } from "../lib/cards.js";
import { AppIcon } from "./AppIcon.js";

export const APP_INSTALLED_BADGE = "Installed";
export const APP_NEEDS_CONNECTION_BADGE = "Needs connection";

/**
 * The row's link. Inside the router it navigates client-side; rendered
 * bare (component tests, isolated previews) it falls back to a plain
 * anchor so the row still carries its destination.
 */
function AppCardLink({
  workspaceSlug,
  appId,
  children,
}: {
  workspaceSlug: string;
  appId: string;
  children: React.ReactNode;
}): React.ReactElement {
  const router = useRouter({ warn: false }) as unknown;
  const className = "flex min-w-0 flex-1 items-center gap-(--space-6)";
  if (router === undefined || router === null) {
    return (
      <a
        href={`/${encodeURIComponent(workspaceSlug)}/apps/${encodeURIComponent(appId)}`}
        data-testid="app-card-link"
        className={className}
      >
        {children}
      </a>
    );
  }
  return (
    <Link to="/$ws/apps/$appId" params={{ ws: workspaceSlug, appId }} data-testid="app-card-link" className={className}>
      {children}
    </Link>
  );
}

export interface AppCardProps {
  workspaceSlug: string;
  app: OpenhubApp;
  onInstall: (app: OpenhubApp) => Promise<void>;
  onConnect: (app: OpenhubApp) => Promise<void>;
  onUninstall: (app: OpenhubApp) => Promise<void>;
}

export function AppCard({ workspaceSlug, app, onInstall, onConnect, onUninstall }: AppCardProps): React.ReactElement {
  const [busy, setBusy] = React.useState(false);
  const badge = appCardBadge(app);
  const actions = appCardActions(app);
  const handlers: Record<AppCardAction, (target: OpenhubApp) => Promise<void>> = {
    Install: onInstall,
    Connect: onConnect,
    Uninstall: onUninstall,
  };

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

  return (
    <li data-testid="app-card" data-app-id={app.appId} className="flex min-w-0 items-start">
      <div className="flex min-w-0 flex-1 items-center gap-(--space-6) border-b border-(--border) py-(--space-6)">
        <AppCardLink workspaceSlug={workspaceSlug} appId={app.appId}>
          <AppIcon app={app} iconTestId="app-card-icon" tileTestId="app-card-tile" />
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
        </AppCardLink>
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
