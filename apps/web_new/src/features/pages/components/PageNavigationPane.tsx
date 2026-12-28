// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Navigation pane shell (parity/specs/pages.md §6.5, §6.9, PAGE-045/080;
// tab bodies PAGE-046–050). A right-hand pane that stays mounted and slides
// away by its own width, so the canvas reflows with it on a transition.
// It carries the three tabs in their pinned order and whatever the active
// one shows: the outline, the live statistics with attribution, or the
// assets. While it is shut, the heading preview sits at the canvas edge in
// its place. An edition may swap the whole pane for its own panels.

import { Button, IconButton } from "@open-dash/kit";
import { Link } from "@tanstack/react-router";
import { X } from "lucide-react";
import * as React from "react";

import type { PageVersion } from "@open-dash/api-client";
import { edition, type PageExtraPaneTab } from "../../../core/edition/index.js";
import {
  closeVersionSearch,
  PAGE_PANE_TABS,
  pageDetailDeepHref,
  type PageDetailSearch,
  type PagePaneTab,
} from "../lib/pageDetail.js";
import {
  PAGE_PANE_WIDTH_PX,
  type PageActorMember,
  type PageActorRow,
  type PageDocument,
  type PageHeading,
} from "../lib/pagePane.js";
import { pageVersionEntries, PAGE_CURRENT_VERSION_LABEL, type PageVersionEntry } from "../lib/pageVersions.js";
import { PageActorsInfo } from "./PageActorsInfo.js";
import { PageAssetsPanel } from "./PageAssetsPanel.js";
import { PageDocumentStats } from "./PageDocumentStats.js";
import { PageOutlinePanel } from "./PageOutlinePanel.js";

export const PAGE_PANE_CLOSE = "Close navigation pane";
/** A failed history read keeps the live row and names the failure. */
export const PAGE_VERSIONS_ERROR = "Version history could not be loaded.";
export const PAGE_VERSIONS_RETRY = "Try again";
export { PAGE_CURRENT_VERSION_LABEL };
export const PAGE_NAVIGATION_LABEL = "Navigation pane";

export interface PageNavigationPaneProps {
  workspaceSlug: string;
  projectId: string;
  pageId: string;
  search: PageDetailSearch;
  /** The live document the tabs read (PAGE-046–049). */
  document: PageDocument;
  /** Attribution rows for the info tab (PAGE-050). */
  actors: readonly PageActorRow[];
  /** Version history, newest first; undefined while the read is in flight. */
  versions: readonly PageVersion[] | undefined;
  /**
   * The history read failed. The timeline keeps the live row, drops the
   * skeleton and names the failure instead of loading forever.
   */
  versionsFailed?: boolean | undefined;
  /** Ask for the history again after a failed read. */
  onRetryVersions?: (() => void) | undefined;
  /** Directory-resolved authors for the timeline rows (PAGE-051). */
  versionMembers: readonly PageActorMember[] | undefined;
  onSelectTab: (tab: PagePaneTab) => void;
  onClose: () => void;
  onSelectVersion: (versionId: string) => void;
  /** The live row's action: drop the version key from the address. */
  onSelectCurrentVersion: () => void;
  /** Bring one outline heading into view (PAGE-047). */
  onSelectHeading: (heading: PageHeading) => void;
}

function PaneTabs({
  active,
  extra,
  extraTabs,
  onSelect,
  onSelectExtra,
}: {
  active: PagePaneTab | undefined;
  /** The selected extra tab, if any; it unselects the community tabs. */
  extra: PageExtraPaneTab | null;
  extraTabs: readonly PageExtraPaneTab[];
  onSelect: (tab: PagePaneTab) => void;
  onSelectExtra: (tab: PageExtraPaneTab) => void;
}): React.ReactElement {
  return (
    <div role="tablist" aria-label="Page navigation" className="flex items-center gap-(--space-1)">
      {PAGE_PANE_TABS.map((tab) => {
        const selected = extra === null && tab.value === active;
        return (
          <button
            key={tab.value}
            type="button"
            role="tab"
            aria-selected={selected}
            onClick={() => onSelect(tab.value)}
            className={
              selected
                ? "text-body cursor-pointer rounded-(--radius-control) bg-(--subtle) px-(--space-2) py-(--space-1) font-medium text-(--text)"
                : "text-body cursor-pointer rounded-(--radius-control) px-(--space-2) py-(--space-1) text-(--text-muted) hover:bg-(--subtle) hover:text-(--text)"
            }
          >
            {tab.label}
          </button>
        );
      })}
      {extraTabs.map((tab) => {
        const selected = extra?.value === tab.value;
        return (
          <button
            key={tab.value}
            type="button"
            role="tab"
            aria-selected={selected}
            onClick={() => onSelectExtra(tab)}
            className={
              selected
                ? "text-body cursor-pointer rounded-(--radius-control) bg-(--subtle) px-(--space-2) py-(--space-1) font-medium text-(--text)"
                : "text-body cursor-pointer rounded-(--radius-control) px-(--space-2) py-(--space-1) text-(--text-muted) hover:bg-(--subtle) hover:text-(--text)"
            }
          >
            {tab.label}
          </button>
        );
      })}
    </div>
  );
}

interface VersionTimelineProps {
  workspaceSlug: string;
  projectId: string;
  pageId: string;
  search: PageDetailSearch;
  versions: readonly PageVersion[] | undefined;
  /** The history read failed; the live row stays and the skeleton goes. */
  failed: boolean;
  /** Ask for the history again after a failed read. */
  onRetry?: (() => void) | undefined;
  /** Directory-resolved authors for the dated rows (PAGE-051). */
  members: readonly PageActorMember[] | undefined;
  onSelectVersion: (versionId: string) => void;
  /** The live row's own action: close any snapshot the address names. */
  onSelectCurrent: () => void;
}

/** The live row while the history is unknown: plain text, never a link. */
function CurrentVersionRow(): React.ReactElement {
  return (
    <li className="min-w-0">
      <p className="text-body flex items-center justify-between rounded-(--radius-control) bg-(--subtle) px-(--space-2) py-(--space-1) text-(--text)">
        {PAGE_CURRENT_VERSION_LABEL}
      </p>
    </li>
  );
}

/** Loading placeholders for a history read that has not answered yet. */
function VersionTimelineSkeleton(): React.ReactElement {
  return (
    <>
      {[0, 1, 2].map((index) => (
        <li key={index} className="min-w-0">
          <span
            role="status"
            aria-label="Loading versions"
            className="block h-8 animate-pulse rounded-(--radius-control) bg-(--subtle)"
          />
        </li>
      ))}
    </>
  );
}

function VersionEntryRow({
  entry,
  href,
  onSelect,
}: {
  entry: PageVersionEntry;
  href: string;
  onSelect: () => void;
}): React.ReactElement {
  return (
    <li className="min-w-0">
      <Link
        to={href}
        {...(entry.id === null ? {} : { "data-version-id": entry.id })}
        aria-current={entry.active ? "true" : undefined}
        onClick={(event) => {
          event.preventDefault();
          onSelect();
        }}
        className={
          entry.active
            ? "flex min-w-0 items-start justify-between gap-(--space-2) rounded-(--radius-control) bg-(--subtle) px-(--space-2) py-(--space-1) text-(--text)"
            : "flex min-w-0 items-start justify-between gap-(--space-2) rounded-(--radius-control) px-(--space-2) py-(--space-1) text-(--text-muted) hover:bg-(--subtle) hover:text-(--text)"
        }
      >
        <p className={entry.id === null ? "text-body min-w-0 truncate" : "text-body min-w-0"}>{entry.label}</p>
        {entry.author === "" ? null : <span className="text-caption min-w-0 truncate">{entry.author}</span>}
      </Link>
    </li>
  );
}

function VersionTimeline({
  workspaceSlug,
  projectId,
  pageId,
  search,
  versions,
  failed,
  onRetry,
  members,
  onSelectVersion,
  onSelectCurrent,
}: VersionTimelineProps): React.ReactElement {
  const entries = pageVersionEntries({
    versions,
    activeVersionId: search.version,
    members,
  });
  return (
    <section aria-label="Version history" className="flex flex-col gap-(--space-1)">
      <h3 className="text-caption mb-(--space-2) tracking-wide text-(--text-muted) uppercase">Version history</h3>
      <ul className="flex flex-col gap-(--space-1)">
        {versions === undefined ? (
          failed ? (
            <>
              <CurrentVersionRow />
              <li data-testid="page-versions-error" className="min-w-0">
                <p className="text-body px-(--space-2) py-(--space-1) text-(--text-muted)">{PAGE_VERSIONS_ERROR}</p>
                {onRetry === undefined ? null : (
                  <Button variant="secondary" size="small" type="button" onClick={onRetry}>
                    {PAGE_VERSIONS_RETRY}
                  </Button>
                )}
              </li>
            </>
          ) : (
            <>
              <CurrentVersionRow />
              <VersionTimelineSkeleton />
            </>
          )
        ) : (
          entries.map((entry) =>
            entry.id === null ? (
              <VersionEntryRow
                key="current"
                entry={entry}
                href={pageDetailDeepHref(workspaceSlug, projectId, pageId, closeVersionSearch(search))}
                onSelect={onSelectCurrent}
              />
            ) : (
              <VersionEntryRow
                key={entry.id}
                entry={entry}
                href={pageDetailDeepHref(workspaceSlug, projectId, pageId, { paneTab: "info", version: entry.id })}
                onSelect={() => onSelectVersion(entry.id as string)}
              />
            )
          )
        )}
      </ul>
    </section>
  );
}

interface PaneBodyProps {
  tab: PagePaneTab;
  document: PageDocument;
  actors: readonly PageActorRow[];
  onSelectHeading: (heading: PageHeading) => void;
}

// Non-image attachments show only their name here: the built-in body is the
// community rendering (§6.7), and an edition that renders attachment kinds
// itself replaces this body through the `pageNavigationPane` slot.
function PaneBody({ tab, document, actors, onSelectHeading }: PaneBodyProps): React.ReactElement {
  if (tab === "outline") return <PageOutlinePanel headings={document.headings} onSelectHeading={onSelectHeading} />;
  if (tab === "assets") return <PageAssetsPanel assets={document.assets} />;
  return (
    <div className="flex flex-col gap-(--space-6)">
      <PageDocumentStats stats={document.stats} />
      <PageActorsInfo rows={actors} />
    </div>
  );
}

export function PageNavigationPane(props: PageNavigationPaneProps): React.ReactElement {
  const {
    workspaceSlug,
    projectId,
    pageId,
    search,
    document,
    actors,
    versions,
    versionsFailed,
    onRetryVersions,
    versionMembers,
    onSelectTab,
    onClose,
    onSelectVersion,
    onSelectCurrentVersion,
  } = props;
  const open = search.paneTab !== undefined;
  // An edition's replacement body takes over the tab area only; the shell,
  // the tabs and the close control stay the app's (PAGE-045, §9.4).
  const EditionBody = edition.slots?.pageNavigationPane;
  // Extra cloud tabs ride after the community tabs (PAGE-078). Their
  // selection is pane-local and never touches the address, so the
  // community deep-link contract is unaffected; closing the pane clears
  // it. The community edition leaves the slot absent.
  const extraTabs = edition.slots?.["page.extraPaneTabs"]?.tabs ?? [];
  const [extraTab, setExtraTab] = React.useState<PageExtraPaneTab | null>(null);
  React.useEffect(() => {
    if (search.paneTab === undefined) setExtraTab(null);
  }, [search.paneTab]);
  const selectTab = (tab: PagePaneTab): void => {
    setExtraTab(null);
    onSelectTab(tab);
  };
  return (
    <aside
      aria-label={PAGE_NAVIGATION_LABEL}
      data-testid="page-navigation-pane"
      data-open={open ? "true" : "false"}
      style={{
        width: `${PAGE_PANE_WIDTH_PX}px`,
        // Sliding out by the pane's own width keeps it out of the layout's
        // way while it is shut; the transition makes the canvas reflow.
        marginRight: open ? "0px" : `-${PAGE_PANE_WIDTH_PX}px`,
      }}
      className="flex h-full shrink-0 flex-col overflow-hidden border-l border-(--border) bg-(--bg) transition-[margin] duration-(--motion-duration) ease-(--motion-easing)"
    >
      <div className="flex items-center justify-between border-b border-(--border) px-(--space-4) py-(--space-2)">
        {open ? (
          <PaneTabs
            active={search.paneTab}
            extra={extraTab}
            extraTabs={extraTabs}
            onSelect={selectTab}
            onSelectExtra={setExtraTab}
          />
        ) : null}
        <span className="flex-1" aria-hidden="true" />
        <IconButton label={PAGE_PANE_CLOSE} size="small" onClick={onClose}>
          <X size={16} strokeWidth={1.5} aria-hidden="true" />
        </IconButton>
      </div>
      {search.paneTab === undefined ? null : (
        <div className="min-h-0 flex-1 overflow-y-auto p-(--space-4)">
          {extraTab === null ? (
            EditionBody === undefined ? (
              <PaneBody
                tab={search.paneTab}
                document={document}
                actors={actors}
                onSelectHeading={props.onSelectHeading}
              />
            ) : (
              <EditionBody tab={search.paneTab} workspaceSlug={workspaceSlug} projectId={projectId} pageId={pageId} />
            )
          ) : (
            <extraTab.Body workspaceSlug={workspaceSlug} projectId={projectId} pageId={pageId} />
          )}
          {search.paneTab === "info" && extraTab === null ? (
            <div className="mt-(--space-6)">
              <VersionTimeline
                workspaceSlug={workspaceSlug}
                projectId={projectId}
                pageId={pageId}
                search={search}
                versions={versions}
                failed={versionsFailed === true}
                {...(onRetryVersions === undefined ? {} : { onRetry: onRetryVersions })}
                members={versionMembers}
                onSelectVersion={onSelectVersion}
                onSelectCurrent={onSelectCurrentVersion}
              />
            </div>
          ) : null}
        </div>
      )}
    </aside>
  );
}
