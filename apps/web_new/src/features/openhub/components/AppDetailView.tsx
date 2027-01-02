// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// App detail page (cloud Apps catalog). The shared status gate answers
// the session and connection states; behind it the manifest read fills
// the header, description, tools, and right-hand metadata column. It
// never renders the manifest's internal runtime or redirect addresses.
// The header actions share the card flow and the app's install state
// comes from the caller's installed list (with the cached catalog row
// covering the moment before that read lands). A 404 manifest renders
// an App not found panel with a way back to the catalog; any other
// failure renders the existing retry panel. Related apps search the
// catalog by the first category or tag.
import type { OpenhubApp, OpenhubAppManifest, OpenhubManifestTool } from "@open-dash/api-client";
import { Button, Spinner } from "@open-dash/kit";
import { useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import * as React from "react";

import { useAppCardActions, type AppCardActions } from "../api/actions.js";
import { useAppManifest, useInstalledApps, useRelatedApps } from "../api/queries.js";
import { appAuthLabel, appCardActions, appCardBadge, hasText, type AppCardAction } from "../lib/cards.js";
import {
  detailApp,
  filterRelatedApps,
  findCatalogApp,
  firstText,
  isManifestNotFound,
  relatedSearchTerm,
  toolActionLabel,
} from "../lib/detail.js";
import { catalogFailureMessage } from "../lib/errors.js";
import { APP_INSTALLED_BADGE, APP_NEEDS_CONNECTION_BADGE, AppCard } from "./AppCard.js";
import { AppIcon } from "./AppIcon.js";
import { AppsStatusGate, StatusErrorPanel } from "./AppsStatusGate.js";
import { ConnectDialog } from "./ConnectDialog.js";

export const APP_DETAIL_BACK_LABEL = "← Apps";
export const APP_DETAIL_NOT_FOUND_TITLE = "App not found";
export const APP_DETAIL_NOT_FOUND_BODY = "This app could not be found. It may have been removed from the catalog.";
export const APP_DETAIL_TOOLS_HEADING = "Tools";
export const APP_DETAIL_NO_TOOLS = "No tools listed.";
export const APP_DETAIL_RELATED_HEADING = "Related apps";

function BackToAppsLink({ workspaceSlug }: { workspaceSlug: string }): React.ReactElement {
  return (
    <Link
      to="/$ws/apps"
      params={{ ws: workspaceSlug }}
      className="text-body inline-flex items-center gap-(--space-1) font-medium text-(--accent) hover:underline"
    >
      {APP_DETAIL_BACK_LABEL}
    </Link>
  );
}

function AppNotFoundPanel({ workspaceSlug }: { workspaceSlug: string }): React.ReactElement {
  return (
    <section aria-label={APP_DETAIL_NOT_FOUND_TITLE} className="flex flex-col items-start gap-(--space-3)">
      <h2 className="text-h3 text-(--text)">{APP_DETAIL_NOT_FOUND_TITLE}</h2>
      <p className="text-body text-(--text-muted)">{APP_DETAIL_NOT_FOUND_BODY}</p>
      <BackToAppsLink workspaceSlug={workspaceSlug} />
    </section>
  );
}

function DetailActions({ app, cardActions }: { app: OpenhubApp; cardActions: AppCardActions }): React.ReactElement {
  const [busy, setBusy] = React.useState(false);
  const actions = appCardActions(app);
  const handlers: Record<AppCardAction, (target: OpenhubApp) => Promise<void>> = {
    Install: cardActions.install,
    Connect: cardActions.connect,
    Uninstall: cardActions.remove,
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
  return (
    <div className="flex flex-wrap justify-end gap-(--space-2)">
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
  );
}

function ToolsSection({ tools }: { tools: readonly OpenhubManifestTool[] }): React.ReactElement {
  return (
    <section aria-labelledby="app-tools-heading" className="flex flex-col gap-(--space-4)">
      <h2 id="app-tools-heading" className="text-h2 text-(--text)">
        {APP_DETAIL_TOOLS_HEADING}
      </h2>
      {tools.length === 0 ? (
        <p className="text-body text-(--text-muted)">{APP_DETAIL_NO_TOOLS}</p>
      ) : (
        <ul data-testid="app-detail-tools" className="flex flex-col gap-(--space-3)">
          {tools.map((tool, index) => {
            const name = firstText(tool.name) ?? "Untitled tool";
            const action = toolActionLabel(tool.actionType);
            return (
              <li
                key={`${name}-${index}`}
                data-testid="app-tool"
                className="flex flex-col gap-(--space-1) rounded-(--radius-control) border border-(--border) p-(--space-4)"
              >
                <div className="flex flex-wrap items-center gap-(--space-2)">
                  <span className="text-emphasis text-(--text)">{name}</span>
                  {action === null ? null : (
                    <span
                      data-testid="app-tool-action"
                      className="text-meta rounded-(--radius-full) bg-(--subtle) px-(--space-2) py-px text-(--text-muted)"
                    >
                      {action}
                    </span>
                  )}
                </div>
                {hasText(tool.description) ? <p className="text-body text-(--text-muted)">{tool.description}</p> : null}
              </li>
            );
          })}
        </ul>
      )}
    </section>
  );
}

function MetaRow({ label, children }: { label: string; children: React.ReactNode }): React.ReactElement {
  return (
    <div className="flex flex-col gap-(--space-1)">
      <dt className="text-meta text-(--text-muted)">{label}</dt>
      <dd className="text-body min-w-0 text-(--text)">{children}</dd>
    </div>
  );
}

function DetailMeta({ manifest }: { manifest: OpenhubAppManifest }): React.ReactElement {
  const publisherName = firstText(manifest.publisher?.name);
  const verified = manifest.trust?.namespaceVerified === true;
  const signIn = appAuthLabel(manifest.auth?.type);
  const scopes = (manifest.auth?.scopes ?? []).filter((scope) => hasText(scope));
  const categories = (manifest.categories ?? []).filter((category) => hasText(category));
  const permissions = (manifest.permissions ?? []).filter(
    (permission) => hasText(permission.type) || hasText(permission.risk)
  );
  const version = firstText(manifest.version);
  return (
    <aside aria-label="App details" className="flex min-w-0 flex-col">
      <dl className="flex flex-col gap-(--space-4)">
        <MetaRow label="Developer">
          <span className="inline-flex flex-wrap items-center gap-(--space-2)">
            <span>{publisherName ?? "—"}</span>
            {verified ? (
              <span
                data-testid="app-detail-verified"
                className="text-meta rounded-(--radius-full) bg-(--subtle) px-(--space-2) py-px text-(--success)"
              >
                Verified
              </span>
            ) : null}
          </span>
        </MetaRow>
        <MetaRow label="Sign-in">
          <span className="flex flex-col gap-(--space-1)">
            <span>{signIn ?? "—"}</span>
            {scopes.length === 0 ? null : (
              <span data-testid="app-detail-scopes" className="text-meta text-(--text-muted)">
                Scopes: {scopes.join(", ")}
              </span>
            )}
          </span>
        </MetaRow>
        <MetaRow label="Categories">
          <span data-testid="app-detail-categories">{categories.length === 0 ? "—" : categories.join(", ")}</span>
        </MetaRow>
        {permissions.length === 0 ? null : (
          <MetaRow label="Permissions">
            <ul data-testid="app-detail-permissions" className="flex flex-col gap-(--space-1)">
              {permissions.map((permission, index) => (
                <li
                  key={`${permission.type ?? "permission"}-${index}`}
                  className="flex flex-wrap items-center gap-(--space-2)"
                >
                  <span>{hasText(permission.type) ? permission.type : "Permission"}</span>
                  {hasText(permission.risk) ? (
                    <span className="text-meta text-(--text-muted)">{permission.risk}</span>
                  ) : null}
                </li>
              ))}
            </ul>
          </MetaRow>
        )}
        <MetaRow label="Version">
          <span data-testid="app-detail-version">{version ?? "—"}</span>
        </MetaRow>
      </dl>
    </aside>
  );
}

function AppDetailContent({ workspaceSlug, appId }: { workspaceSlug: string; appId: string }): React.ReactElement {
  const queryClient = useQueryClient();
  const manifest = useAppManifest(workspaceSlug, appId);
  const installations = useInstalledApps(workspaceSlug);
  const cardActions = useAppCardActions(workspaceSlug);
  const data = manifest.data;
  const catalogRow = findCatalogApp(queryClient, workspaceSlug, appId);
  const relatedTerm = data === undefined ? "" : (relatedSearchTerm(data) ?? "");
  const related = useRelatedApps(workspaceSlug, relatedTerm);

  if (manifest.isPending) {
    return <Spinner label="Loading app" />;
  }
  if (manifest.isError) {
    if (isManifestNotFound(manifest.error)) {
      return <AppNotFoundPanel workspaceSlug={workspaceSlug} />;
    }
    return <StatusErrorPanel message={catalogFailureMessage(manifest.error)} onRetry={() => void manifest.refetch()} />;
  }
  if (data === undefined) {
    return <Spinner label="Loading app" />;
  }

  const app = detailApp({
    appId,
    manifest: data,
    installedItems: installations.data?.items,
    catalogRow,
  });
  const publisherName = firstText(data.publisher?.name);
  const badge = appCardBadge(app);
  const description = firstText(data.description, app.description);
  const tools = data.tools ?? [];
  const relatedApps = filterRelatedApps(appId, data, related.data?.items ?? []);
  const dialog = cardActions.dialog;

  return (
    <div className="@container flex flex-col gap-(--space-8)">
      <BackToAppsLink workspaceSlug={workspaceSlug} />
      <header className="flex flex-col gap-(--space-6)">
        <div className="flex items-start gap-(--space-6)">
          <AppIcon app={app} iconTestId="app-detail-icon" tileTestId="app-detail-tile" sizeClassName="size-12" />
          <div className="flex min-w-0 flex-1 flex-col gap-(--space-1)">
            <h1 className="text-h1 text-(--text)">{app.name}</h1>
            {publisherName === null ? null : <p className="text-body text-(--text-muted)">By {publisherName}</p>}
          </div>
          <div className="flex shrink-0 flex-col items-end gap-(--space-3)">
            {badge === null ? null : (
              <span
                data-testid="app-detail-state"
                className="text-meta inline-flex items-center gap-(--space-2) text-(--text-muted)"
              >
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
            <DetailActions app={app} cardActions={cardActions} />
          </div>
        </div>
      </header>
      <div className="grid grid-cols-1 gap-(--space-16) @3xl:grid-cols-[minmax(0,1fr)_minmax(0,18rem)]">
        <div className="flex min-w-0 flex-col gap-(--space-8)">
          {description === null ? null : <p className="text-body text-(--text)">{description}</p>}
          <ToolsSection tools={tools} />
        </div>
        <DetailMeta manifest={data} />
      </div>
      {relatedApps.length === 0 ? null : (
        <section
          aria-labelledby="app-related-heading"
          data-testid="app-related-apps"
          className="flex flex-col gap-(--space-4)"
        >
          <h2 id="app-related-heading" className="text-h2 text-(--text)">
            {APP_DETAIL_RELATED_HEADING}
          </h2>
          <ul aria-label="Related apps" className="grid grid-cols-1 gap-x-(--space-24) @3xl:grid-cols-2">
            {relatedApps.map((item) => (
              <AppCard
                key={item.appId}
                workspaceSlug={workspaceSlug}
                app={item}
                onInstall={cardActions.install}
                onConnect={cardActions.connect}
                onUninstall={cardActions.remove}
              />
            ))}
          </ul>
        </section>
      )}
      {dialog === null ? null : (
        <ConnectDialog
          app={dialog.app}
          auth={dialog.auth}
          onSubmit={(fields) => cardActions.submitCredentials(dialog.app, fields)}
          onClose={cardActions.closeDialog}
        />
      )}
    </div>
  );
}

export function AppDetailView({ workspaceSlug, appId }: { workspaceSlug: string; appId: string }): React.ReactElement {
  return (
    <AppsStatusGate workspaceSlug={workspaceSlug}>
      <AppDetailContent workspaceSlug={workspaceSlug} appId={appId} />
    </AppsStatusGate>
  );
}
