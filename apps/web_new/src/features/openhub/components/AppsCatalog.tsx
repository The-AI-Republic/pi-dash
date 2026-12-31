// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Connected catalog (written from parity/specs/cloud.md §5,
// CLOUD-022/023/030, and §6, CLOUD-024/027/028): viewer-ownership
// intro, debounced search, card grid, cursor
// pager, the inline catalog states, and the install/connect/remove
// card flows with the credential dialog. Mounted only behind a
// connected status read (AppsView gates).
import { Button, EmptyState, Spinner } from "@open-dash/kit";
import { Blocks, Search, SearchX } from "lucide-react";
import * as React from "react";

import { useDebouncedValue } from "../../../shared/commands/index.js";
import { useAppCardActions } from "../api/actions.js";
import { APPS_SEARCH_DEBOUNCE_MS, useMarketplacePage } from "../api/queries.js";
import { catalogFailureMessage } from "../lib/errors.js";
import { useCatalogPager } from "../lib/pager.js";
import { AppCard } from "./AppCard.js";
import { ConnectDialog } from "./ConnectDialog.js";

/**
 * Viewer-ownership intro. The oracle pins the yours/teammates wording
 * (apps-shell.spec.ts): two viewers on one URL see different lists.
 */
export const APPS_CATALOG_INTRO =
  "Apps you install are yours: they extend your assistant automatically, " +
  "and teammates opening this page see their own apps instead.";

export const APPS_SEARCH_LABEL = "Search";
export const APPS_SEARCH_PLACEHOLDER = "Search apps";

export const APPS_EMPTY_TITLE = "No apps available";
export const APPS_EMPTY_DESCRIPTION = "There are no apps in the catalog yet. Check back later.";
export const APPS_NO_MATCHES_TITLE = "No matching apps";

/** No-matches line, echoing the query (CLOUD-030). */
export function appsNoMatchesDescription(query: string): string {
  return `No apps match "${query}". Try a different search.`;
}

/**
 * The line above the list: what it shows. The Hub's total counts the
 * whole active catalog and ignores the search, so it is shown only for
 * the unfiltered list.
 */
export function catalogLabel(query: string, totalCount: number | undefined): string {
  if (query !== "") return `Results for "${query}"`;
  return totalCount === undefined ? "All apps" : `All apps · ${totalCount}`;
}

export function AppsCatalog({ workspaceSlug }: { workspaceSlug: string }): React.ReactElement {
  const [draft, setDraft] = React.useState("");
  const settled = useDebouncedValue(draft, APPS_SEARCH_DEBOUNCE_MS).trim();
  const pager = useCatalogPager(settled);
  const marketplace = useMarketplacePage(workspaceSlug, { query: settled, cursor: pager.cursor });
  const cardActions = useAppCardActions(workspaceSlug);
  const dialog = cardActions.dialog;
  const nextCursor = marketplace.data?.nextCursor ?? null;
  const pagerVisible = pager.page > 1 || nextCursor !== null;

  return (
    <div className="@container flex flex-col gap-(--space-8)">
      <header className="flex flex-col gap-(--space-4)">
        <h1 className="text-h1 text-(--text)">Apps</h1>
        <p className="text-body text-(--text-muted)">{APPS_CATALOG_INTRO}</p>
      </header>
      <div role="search" className="relative">
        <Search
          size={16}
          strokeWidth={1.5}
          aria-hidden="true"
          className="pointer-events-none absolute top-1/2 left-(--space-6) -translate-y-1/2 text-(--text-muted)"
        />
        <input
          type="search"
          aria-label={APPS_SEARCH_LABEL}
          placeholder={APPS_SEARCH_PLACEHOLDER}
          value={draft}
          onChange={(event) => setDraft(event.target.value)}
          className="text-body h-(--space-20) w-full rounded-(--radius-control) border border-transparent bg-(--subtle) pr-(--space-6) pl-(--space-16) text-(--text) placeholder:text-(--text-muted) focus:border-(--accent) focus:outline-none"
        />
      </div>
      {marketplace.isError ? (
        <div role="alert" className="flex flex-col items-start gap-(--space-3)">
          <p className="text-body text-(--text)">{catalogFailureMessage(marketplace.error)}</p>
          <Button onClick={() => void marketplace.refetch()}>Retry</Button>
        </div>
      ) : marketplace.data === undefined ? (
        <Spinner label="Loading apps" />
      ) : marketplace.data.items.length === 0 ? (
        settled === "" ? (
          <EmptyState
            variant="section"
            title={APPS_EMPTY_TITLE}
            description={APPS_EMPTY_DESCRIPTION}
            icon={<Blocks size={20} strokeWidth={1.5} aria-hidden="true" />}
          />
        ) : (
          <EmptyState
            variant="section"
            title={APPS_NO_MATCHES_TITLE}
            description={appsNoMatchesDescription(settled)}
            icon={<SearchX size={20} strokeWidth={1.5} aria-hidden="true" />}
          />
        )
      ) : (
        <>
          <p className="text-body text-(--text-muted)">{catalogLabel(settled, marketplace.data.totalCount)}</p>
          <ul
            data-testid="apps-catalog-grid"
            aria-label="Apps"
            aria-busy={marketplace.isFetching}
            className="-mt-(--space-4) grid grid-cols-1 gap-x-(--space-24) @3xl:grid-cols-2"
          >
            {marketplace.data.items.map((app) => (
              <AppCard
                key={app.appId}
                workspaceSlug={workspaceSlug}
                app={app}
                onInstall={cardActions.install}
                onConnect={cardActions.connect}
                onUninstall={cardActions.remove}
              />
            ))}
          </ul>
          {pagerVisible ? (
            <nav aria-label="Catalog pages" className="flex items-center justify-center gap-(--space-3)">
              <Button variant="ghost" onClick={pager.goPrevious} disabled={pager.page === 1 || marketplace.isFetching}>
                Previous
              </Button>
              <p data-testid="apps-page-indicator" className="text-body text-(--text-muted)">
                Page {pager.page}
              </p>
              <Button
                variant="ghost"
                onClick={() => pager.goNext(nextCursor)}
                disabled={nextCursor === null || marketplace.isFetching}
              >
                Next
              </Button>
            </nav>
          ) : null}
        </>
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
