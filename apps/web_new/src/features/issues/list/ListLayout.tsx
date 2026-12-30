// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// List layout shell (parity/specs/issues.md §2, ISS-007–014). Renders
// one section for the flat list or one per group value; sections collapse
// through the shared stored set, empty sections follow the display flag,
// grouped sections page with an explicit row while the flat list loads
// the next page from a scroll sentinel, and each section ends with its
// quick-add. Rows own peek and expansion.

import { useQuery, useSuspenseQuery } from "@tanstack/react-query";
import type { IssueListItem } from "@open-dash/api-client";
import { Skeleton, VirtualList, type VirtualListHandle } from "@open-dash/kit";
import * as React from "react";

import { getAppClient } from "../../../core/api/client.js";
import { creationBlockedInColumn } from "../edition/workflow.js";
import { usePermissions } from "../../../core/session/index.js";
import { projectDetailsQueryOptions, projectsQueryOptions } from "../../projects/index.js";
import { isCollapsed, readCollapsedGroups, useToggleCollapsedGroup } from "./collapse.js";
import { partitionFresh } from "../freshness/fresh.js";

import {
  creationDisabledForGroup,
  quickAddDisabledReason,
  sectionPrefill,
  type IssueGroupSection,
} from "./grouping.js";
import { GroupHeader } from "./GroupHeader.js";

import { ListRow } from "./ListRow.js";
import {
  BulkToolbar,
  BulkUpgradeBanner,
  isBulkOperationsEnabled,
  selectedStateIds,
  useBulkMutations,
  useBulkSelection,
} from "../bulk/index.js";
import { useListPages } from "./pages.js";

import { useListReferences } from "./reference.js";
import { prefsQueryOptions } from "../prefs/prefsQuery.js";
import type { DisplayPrefs } from "../prefs/displayPrefs.js";
import type { IssuesEntity } from "../prefs/entities.js";
import { useAttachExisting } from "./attach.js";
import type { RichExpression } from "../filters/rich/expression.js";
import type { DisplayFeatureFlags } from "../display/matrix.js";
import type { CreateFormInitialValues } from "../create/createForm.js";
import type { LayoutPeekProps } from "../peek/usePeekAddress.js";
import { usePeekAddress } from "../peek/usePeekAddress.js";

// Overlays load on first use: the list route itself must stay inside the
// initial-JS budget (Quality gates).
const LazyAddExistingModal = React.lazy(() =>
  import("./AddExistingModal.js").then((module) => ({ default: module.AddExistingModal }))
);
const LazyIssuePeek = React.lazy(() =>
  import("../peek/ResolvingIssuePeek.js").then((module) => ({ default: module.ResolvingIssuePeek }))
);
const LazyCreateDialog = React.lazy(() =>
  import("../components/WorkItemCreateDialog.js").then((module) => ({ default: module.WorkItemCreateDialog }))
);
const LazyQuickAdd = React.lazy(() => import("./QuickAdd.js").then((module) => ({ default: module.QuickAdd })));

/** Flat-list sentinel that loads the next page when scrolled into view. */
function useSentinel(onIntersect: () => void, enabled: boolean): React.RefObject<HTMLDivElement | null> {
  const ref = React.useRef<HTMLDivElement | null>(null);
  React.useEffect(() => {
    if (!enabled || ref.current === null) return;
    const node = ref.current;
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) onIntersect();
      },
      { rootMargin: "200px" }
    );
    observer.observe(node);
    return () => observer.disconnect();
  }, [enabled, onIntersect]);
  return ref;
}

/** Grouping title maps keyed by the display dimension. */
/** One-line diagnostic used by the route tests to inspect paging state. */
export function groupLabelsFor(prefs: DisplayPrefs, refs: ReturnType<typeof useListReferences>) {
  return refs.labels[prefs.groupBy ?? ""] ?? new Map<string, string>();
}

const NO_GROUP_ORDER: readonly string[] = [];

/** Explicit section order for the display dimension, when it has one. */
export function groupOrderFor(prefs: DisplayPrefs, refs: Pick<ReturnType<typeof useListReferences>, "orders">) {
  return refs.orders[prefs.groupBy ?? ""] ?? NO_GROUP_ORDER;
}

export interface ListLayoutProps extends LayoutPeekProps {
  workspaceSlug: string;
  entity: IssuesEntity;
  projectId: string;
  /** Project identifier prefix for row keys. */
  projectIdentifier: string;
  prefs: DisplayPrefs;
  /** Cycle target for creation inside a cycle page. */
  cycleId?: string | undefined;
  /** Module target for creation inside a module page. */
  moduleId?: string | undefined;
  /** Completed cycle pages render read-only. */
  completedCycle?: boolean | undefined;
  /** Completed module pages render read-only. */
  completedModule?: boolean | undefined;
  /** Compact density from the layout search param. */
  compact?: boolean | undefined;
  /**
   * Host entries the empty card below the list reaches, so it opens the
   * same create and add-existing dialogs the group headers do (ISS-069/070).
   */
  onRegisterOverlays?: ((overlays: ListLayoutOverlays) => void) | undefined;
  /** Stored rich filters scoping every page (ISS-095–099). */
  richFilters?: RichExpression | undefined;
  /** Whether this view offers inline quick-add (ISS-011). */
  enableQuickAdd?: boolean | undefined;
  /**
   * Project-aware edit permission from the host route. Archived projects
   * and project guests are read-only even when the workspace role allows
   * edits; absent falls back to the workspace role alone.
   */
  canEdit?: boolean | undefined;
  /**
   * Reason edition workflow rules block creation. OSS never supplies one;
   * the cloud workflow layer injects its reason here.
   */
  creationBlockedReason?: string | undefined;
  /** Whether this list offers multi-select (ISS-108); defaults on. */
  enableSelection?: boolean | undefined;
  /** Profile week start for the bulk date pickers. */
  weekStart?: number | undefined;
}

/** Entries the empty card can reach through this layout. */
export interface ListLayoutOverlays {
  openCreate: () => void;
  openAddExisting: () => void;
}

/**
 * Virtualized flat rows (ISS-010). The perf budget pins the issue list at
 * 2,000 rows with every frame under 50 ms, so only the viewport window
 * mounts; grouped sections stay unvirtualized because each bucket is
 * paged to fifty. The kit's VirtualList owns the scroll region.
 */
function FlatRows({
  rows,
  renderRow,
  rowHeight,
  footer,
  listRef,
}: {
  rows: IssueListItem[];
  renderRow: (issue: IssueListItem) => React.ReactNode;
  rowHeight: number;
  footer?: React.ReactNode;
  listRef: React.Ref<VirtualListHandle>;
}): React.ReactElement {
  return (
    <VirtualList
      label="Issues"
      items={rows}
      estimateSize={rowHeight}
      getKey={(issue) => issue.id}
      overscan={4}
      className="h-full"
      listRef={listRef}
      renderRow={(issue) => renderRow(issue)}
      footer={footer}
    />
  );
}

/** Create-modal state owned by the layout. */
interface CreateModalState {
  open: boolean;
  initialValues: CreateFormInitialValues;
}

/** Section grouping value → the shared create form's initial fields. */
function createInitialValues(prefill: Record<string, string | string[]>): CreateFormInitialValues {
  return {
    ...(typeof prefill["state_id"] === "string" ? { stateId: prefill["state_id"] } : {}),
    ...(typeof prefill["priority"] === "string" ? { priority: prefill["priority"] } : {}),
    ...(Array.isArray(prefill["assignee_ids"]) ? { assigneeIds: prefill["assignee_ids"] } : {}),
    ...(Array.isArray(prefill["label_ids"]) ? { labelIds: prefill["label_ids"] } : {}),
    ...(typeof prefill["cycle_id"] === "string" ? { cycleId: prefill["cycle_id"] } : {}),
    ...(Array.isArray(prefill["module_ids"]) ? { moduleIds: prefill["module_ids"] } : {}),
  };
}

export function ListLayout({
  workspaceSlug,
  entity,
  projectId,
  projectIdentifier,
  prefs,
  cycleId,
  moduleId,
  completedCycle = false,
  completedModule = false,
  peekKey,
  peekProjectId,
  onPeekChange,
  compact = false,
  onRegisterOverlays,
  richFilters = {},
  enableQuickAdd = true,
  canEdit,
  creationBlockedReason,
  enableSelection = true,
  weekStart = 0,
}: ListLayoutProps): React.ReactElement {
  const client = getAppClient();
  const permissions = usePermissions(workspaceSlug);
  const { data: prefsRecord } = useSuspenseQuery(prefsQueryOptions(client, workspaceSlug, entity));
  const collapsedState = readCollapsedGroups(prefsRecord.filters);
  const collapse = useToggleCollapsedGroup(workspaceSlug, entity);
  const refs = useListReferences({ workspaceSlug, projectId, dimension: prefs.groupBy });
  const labels = groupLabelsFor(prefs, refs);
  const pages = useListPages(
    workspaceSlug,
    entity,
    prefs.groupBy,
    prefs.orderBy,
    labels,
    prefs.showEmptyGroups,
    prefs.showSubIssues,
    richFilters,
    groupOrderFor(prefs, refs)
  );
  const { data: projects } = useQuery(projectsQueryOptions(client, workspaceSlug));
  const { data: details } = useQuery(projectDetailsQueryOptions(client, workspaceSlug));
  const project = projects?.find((row) => row.id === projectId) ?? null;
  const projectDetails = details?.find((row) => row.id === projectId) ?? null;
  const estimateEnabled = projectDetails !== null && projectDetails.estimate !== null;
  const peek = usePeekAddress({ projectId, peekKey, peekProjectId, onPeekChange });
  const [createState, setCreateState] = React.useState<CreateModalState | null>(null);
  const [addExistingOpen, setAddExistingOpen] = React.useState(false);
  const editAllowed = permissions.canEdit && (canEdit ?? true);
  const completedContext = completedCycle || completedModule;
  const readOnly = !editAllowed || completedContext;
  const flags: DisplayFeatureFlags = {
    hideCycle: !project?.cycle_view,
    hideModule: !project?.module_view,
  };

  /**
   * Recency bypass (ISS-006): fresh rows mount in an unvirtualized strip
   * above the flat list so a create lands without scrolling. The bypass
   * is capped (bug NEWFRONT-1014): overflow fresh rows virtualize with
   * the rest, so a screenful of fresh rows cannot squeeze the region to
   * zero height. Grouped sections mount every row already, so they
   * bypass nothing.
   */
  const flatBypass = React.useMemo(
    () => partitionFresh(pages.grouped ? [] : (pages.sections[0]?.rows ?? [])),
    [pages.grouped, pages.sections]
  );

  const allRows = pages.sections.flatMap((section) => section.rows);
  const [expandedSelectionIds, setExpandedSelectionIds] = React.useState<ReadonlySet<string>>(() => new Set());
  const [childrenByParent, setChildrenByParent] = React.useState<ReadonlyMap<string, readonly IssueListItem[]>>(
    () => new Map()
  );
  /** Rows the peek can resolve without a read: pages plus expanded children. */
  const heldRows = React.useMemo(
    () => [...allRows, ...[...childrenByParent.values()].flat()],
    [allRows, childrenByParent]
  );
  const onExpandedChange = React.useCallback((id: string, expanded: boolean) => {
    setExpandedSelectionIds((current) => {
      if (current.has(id) === expanded) return current;
      const next = new Set(current);
      if (expanded) next.add(id);
      else next.delete(id);
      return next;
    });
    if (!expanded) {
      setChildrenByParent((current) => {
        if (!current.has(id)) return current;
        const next = new Map(current);
        next.delete(id);
        return next;
      });
    }
  }, []);
  const onChildrenChange = React.useCallback((id: string, children: readonly IssueListItem[]) => {
    setChildrenByParent((current) => {
      if (current.get(id) === children) return current;
      const next = new Map(current);
      if (children.length === 0) next.delete(id);
      else next.set(id, children);
      return next;
    });
  }, []);
  const selectionTree = React.useMemo(
    () => ({ expanded: expandedSelectionIds, children: childrenByParent }),
    [expandedSelectionIds, childrenByParent]
  );
  const selectionItems = React.useMemo(
    () => flattenSectionSelection(pages.sections, projectId, expandedSelectionIds, childrenByParent),
    [pages.sections, projectId, expandedSelectionIds, childrenByParent]
  );
  const listRef = React.useRef<VirtualListHandle | null>(null);
  const selectionRowIndex = React.useMemo(() => {
    const indexes = new Map<string, number>();
    let rowIndex = 0;
    const visit = (issue: IssueListItem): void => {
      indexes.set(issue.id, rowIndex);
      if (expandedSelectionIds.has(issue.id)) {
        for (const child of childrenByParent.get(issue.id) ?? []) visit(child);
      }
    };
    // The flat virtualizer owns only the unbypassed rows, so revealed
    // indexes count those; grouped sections mount every row.
    const rowLists: ReadonlyArray<readonly IssueListItem[]> = pages.grouped
      ? pages.sections.map((section) => section.rows)
      : [flatBypass.rest];
    for (const rows of rowLists) {
      for (const issue of rows) {
        visit(issue);
        rowIndex += 1;
      }
    }
    return indexes;
  }, [pages.sections, pages.grouped, flatBypass, expandedSelectionIds, childrenByParent]);
  const revealSelectionRow = React.useCallback(
    (id: string) => {
      const index = selectionRowIndex.get(id);
      // Bypassed fresh rows mount above the virtualizer and stay visible,
      // so only virtualized rows need a scroll reveal.
      if (index === undefined) return;
      if (listRef.current !== null) listRef.current.scrollToIndex(index);
    },
    [selectionRowIndex]
  );
  const selection = useBulkSelection(selectionItems, enableSelection, pages.grouped ? undefined : revealSelectionRow);
  const bulk = useBulkMutations({ workspaceSlug, projectId });
  const bulkEnabled = isBulkOperationsEnabled();
  const selectedCount = selection.selectedIds.size;
  /** A row opens its own project, which a cross-project child keeps (ISS-167). */
  const openPeek = React.useCallback(
    (issueId: string): void => {
      const row = heldRows.find((entry) => entry.id === issueId);
      peek.open({ issueId, projectId: row?.project_id ?? projectId, nestingLevel: 0 });
    },
    [heldRows, peek, projectId]
  );

  /**
   * Creation's reason in one section. The host may name a reason for the
   * whole list; otherwise the workflow gate answers per section, which in
   * the community build is nothing at all (ISS-233).
   */
  function creationReasonFor(sectionKey: string): string | undefined {
    if (creationBlockedReason !== undefined) return creationBlockedReason;
    return creationBlockedInColumn({ projectId, groupDimension: prefs.groupBy, columnKey: sectionKey });
  }
  const quickAddReason = quickAddDisabledReason({
    canEdit: editAllowed,
    completedCycle,
    completedModule,
    enableQuickAdd,
    groupBy: prefs.groupBy,
  });
  const quickAddDisabled = quickAddReason !== undefined;
  const canAdd = editAllowed && !completedContext && !creationDisabledForGroup(prefs.groupBy);
  const menu = cycleId !== undefined || moduleId !== undefined;

  function openCreate(prefill: Record<string, string | string[]>): void {
    const initialValues = createInitialValues(prefill);
    // A cycle/module page creates into that entity even when the list is
    // grouped by some other dimension. The shared dialog attaches these
    // memberships after the create lands (ISS-012).
    if (cycleId !== undefined) initialValues.cycleId = cycleId;
    if (moduleId !== undefined) initialValues.moduleIds = [moduleId];
    setCreateState({ open: true, initialValues });
  }

  function closeCreate(): void {
    setCreateState(null);
  }

  function openCreateBlank(): void {
    openCreate({});
  }

  const { attach } = useAttachExisting({
    workspaceSlug,
    projectId,
    entity,
    ...(cycleId === undefined ? {} : { cycleId }),
    ...(moduleId === undefined ? {} : { moduleId }),
  });
  async function attachExisting(ids: string[]): Promise<void> {
    if (await attach(ids)) setAddExistingOpen(false);
  }

  // The host's empty card opens the same two overlays the headers do. The
  // callbacks read state through setters, so the registration stays stable
  // across renders and cannot loop the host's effect.
  const overlayRegistration = onRegisterOverlays;
  React.useEffect(() => {
    overlayRegistration?.({
      openCreate: () => {
        openCreateBlank();
      },
      openAddExisting: () => {
        setAddExistingOpen(true);
      },
    });
  }, [overlayRegistration]);

  function hrefFor(issue: IssueListItem): string {
    return `/${workspaceSlug}/browse/${projectIdentifier}-${issue.sequence_id}`;
  }

  const sentinelRef = useSentinel(pages.loadMore, !pages.grouped && pages.hasMore);

  if (pages.isPending) {
    return (
      <div data-testid="list-loading" className="flex flex-col gap-(--space-2) p-(--space-3)">
        {Array.from({ length: 6 }, (_, index) => (
          <Skeleton key={index} height="32px" />
        ))}
      </div>
    );
  }

  const sectionGroups = pages.sections;

  function renderListRow(issue: IssueListItem): React.ReactElement {
    return (
      <ListRow
        key={issue.id}
        workspaceSlug={workspaceSlug}
        projectId={projectId}
        projectIdentifier={projectIdentifier}
        projectIdentifierFor={(row) =>
          row.project_id === projectId
            ? projectIdentifier
            : (projects?.find((item) => item.id === row.project_id)?.identifier ?? projectIdentifier)
        }
        issue={issue}
        depth={1}
        properties={prefs.properties}
        flags={flags}
        readOnly={readOnly}
        states={refs.stateRows}
        stateNames={refs.stateNames}
        assigneeNames={refs.assigneeNames}
        labelNames={refs.labelNames}
        cycleNames={refs.cycleNames}
        moduleNames={refs.moduleNames}
        openCycleIds={refs.openCycleIds}
        estimateEnabled={estimateEnabled}
        highlightedId={null}
        onOpenPeek={openPeek}
        hrefFor={hrefFor}
        selected={selection.isSelected(issue.id)}
        active={selection.isActive(issue.id)}
        selectionSelectedFor={selection.isSelected}
        selectionActiveFor={selection.isActive}
        onSelectionToggle={enableSelection ? selection.onRowToggle : undefined}
        selectionAvailable={issue.project_id === projectId}
        onExpandedChange={onExpandedChange}
        onChildrenChange={onChildrenChange}
        selectionTree={selectionTree}
        compact={compact}
        deferPickers={!pages.grouped}
        showSubIssues={prefs.showSubIssues}
        timeZone={projectDetails?.timezone ?? null}
        menuContext={cycleId !== undefined ? "cycle" : moduleId !== undefined ? "module" : "project"}
        menuCycleId={cycleId ?? null}
        menuModuleId={moduleId ?? null}
        menuCanWrite={!readOnly}
      />
    );
  }

  return (
    <div
      {...(pages.grouped ? { role: "region", "aria-label": "Issues" } : { "data-testid": "list-scroll" })}
      className="relative flex h-full flex-col overflow-auto pb-16"
    >
      {peek.peeked === null ? null : (
        <React.Suspense fallback={null}>
          <LazyIssuePeek
            workspaceSlug={workspaceSlug}
            projectId={projectId}
            projectIdentifier={projectIdentifier}
            peeked={peek.peeked}
            peekProjectId={peek.peekProjectId}
            rows={heldRows}
            onPeekChange={peek.report}
            onClose={peek.close}
          />
        </React.Suspense>
      )}
      {sectionGroups.map((section) => {
        const sectionCollapsed = isCollapsed(collapsedState, "group_by", section.key);
        return (
          <section
            key={section.key}
            data-drop-target-for-element="true"
            className={pages.grouped ? undefined : "flex h-full min-h-0 flex-col overflow-hidden"}
          >
            <GroupHeader
              section={section}
              dimension={prefs.groupBy}
              collapsed={sectionCollapsed}
              onToggle={() => collapse.toggleCollapsedGroup("group_by", section.key)}
              canAdd={canAdd && creationReasonFor(section.key) === undefined}
              menu={menu}
              onCreate={() => openCreate({ ...sectionPrefill(prefs.groupBy, section) })}
              onAddExisting={() => setAddExistingOpen(true)}
              selection={enableSelection ? selection.groupState(section.key) : undefined}
              onSelectionToggle={() => selection.onGroupToggle(section.key)}
            />
            {sectionCollapsed ? null : (
              <>
                {pages.grouped ? (
                  section.rows.map((issue) => renderListRow(issue))
                ) : (
                  <>
                    {flatBypass.fresh.length > 0 ? (
                      <div data-testid="issues-fresh-strip" className="shrink-0">
                        {flatBypass.fresh.map((issue) => renderListRow(issue))}
                      </div>
                    ) : null}
                    <FlatRows
                      rows={flatBypass.rest}
                      renderRow={renderListRow}
                      rowHeight={compact ? 32 : 44}
                      listRef={listRef}
                      footer={
                        pages.hasMore ? (
                          <div
                            ref={sentinelRef}
                            data-testid="list-sentinel"
                            className="flex flex-col gap-(--space-2) p-(--space-3)"
                          >
                            {Array.from({ length: 3 }, (_, index) => (
                              <Skeleton key={index} height="32px" />
                            ))}
                          </div>
                        ) : null
                      }
                    />
                  </>
                )}
                {pages.grouped && pages.sectionFetching(section) ? (
                  <div data-testid="section-loading" className="flex flex-col gap-(--space-2) p-(--space-3)">
                    {Array.from({ length: 3 }, (_, index) => (
                      <Skeleton key={index} height="32px" />
                    ))}
                  </div>
                ) : pages.grouped && pages.sectionMore(section) ? (
                  <button
                    type="button"
                    onClick={() => pages.loadMoreSection(section)}
                    className="text-body w-full border-b border-(--border) px-(--space-3) py-(--space-2) text-left text-(--accent) hover:bg-(--subtle)"
                  >
                    Load more
                  </button>
                ) : null}
                <React.Suspense fallback={null}>
                  <LazyQuickAdd
                    workspaceSlug={workspaceSlug}
                    projectId={projectId}
                    projectIdentifier={projectIdentifier}
                    cycleId={cycleId}
                    moduleId={moduleId}
                    prefill={sectionPrefill(prefs.groupBy, section)}
                    {...(pages.grouped ? { groupKey: section.key } : {})}
                    defaultStateId={projectDetails?.default_state ?? null}
                    disabled={quickAddDisabled || creationReasonFor(section.key) !== undefined}
                    disabledReason={quickAddReason ?? creationReasonFor(section.key)}
                  />
                </React.Suspense>
              </>
            )}
          </section>
        );
      })}
      {selectedCount === 0 ? null : bulkEnabled && editAllowed ? (
        <BulkToolbar
          workspaceSlug={workspaceSlug}
          projectId={projectId}
          count={selectedCount}
          fromStateIds={selectedStateIds(selectionItems, selection.selectedIds)}
          hideCycle={flags.hideCycle}
          hideModule={flags.hideModule}
          hideEstimate={!estimateEnabled}
          weekStart={weekStart}
          busy={bulk.update.isPending || bulk.remove.isPending || bulk.archive.isPending || bulk.subscribe.isPending}
          onClear={selection.clear}
          onUpdate={(properties) => {
            void bulk.update
              .mutateAsync({ issueIds: [...selection.selectedIds], properties })
              .then(() => selection.clear())
              .catch(() => undefined);
          }}
          onDelete={() => {
            void bulk.remove
              .mutateAsync([...selection.selectedIds])
              .then(() => selection.clear())
              .catch(() => undefined);
          }}
          onArchive={() => {
            void bulk.archive
              .mutateAsync([...selection.selectedIds])
              .then(() => selection.clear())
              .catch(() => undefined);
          }}
          onSubscribe={() => {
            void bulk.subscribe
              .mutateAsync([...selection.selectedIds])
              .then(() => selection.clear())
              .catch(() => undefined);
          }}
        />
      ) : bulkEnabled ? null : (
        <BulkUpgradeBanner count={selectedCount} />
      )}
      {addExistingOpen ? (
        <React.Suspense fallback={null}>
          <LazyAddExistingModal
            open
            onOpenChange={(open) => {
              if (!open) setAddExistingOpen(false);
            }}
            workspaceSlug={workspaceSlug}
            projectId={projectId}
            excludeCycleMembers={cycleId !== undefined}
            {...(moduleId !== undefined ? { excludeModuleId: moduleId } : {})}
            onAttach={(ids) => attachExisting(ids)}
          />
        </React.Suspense>
      ) : null}
      {createState === null ? null : (
        <React.Suspense fallback={null}>
          <LazyCreateDialog
            open={createState.open}
            onOpenChange={(open) => {
              if (!open) closeCreate();
            }}
            workspaceSlug={workspaceSlug}
            projects={
              project === null
                ? []
                : [
                    {
                      id: project.id,
                      name: project.name,
                      identifier: project.identifier,
                      memberRole: project.member_role,
                      archived: project.archived_at !== null,
                    },
                  ]
            }
            initialProjectId={projectId}
            projectIdentifier={projectIdentifier}
            initialValues={createState.initialValues}
            onCreated={closeCreate}
          />
        </React.Suspense>
      )}
    </div>
  );
}

/**
 * Ordered selectable rows for a grouped list: each section in render order,
 * with expanded children inserted directly after their parent. Foreign-project
 * rows stay visible but are omitted so ranges and group toggles skip them.
 */
export function flattenSectionSelection(
  sections: readonly IssueGroupSection[],
  projectId: string,
  expanded: ReadonlySet<string>,
  childrenByParent: ReadonlyMap<string, readonly IssueListItem[]>
): Array<{ id: string; groupKey: string; stateId: string | null }> {
  const out: Array<{ id: string; groupKey: string; stateId: string | null }> = [];
  const visit = (rows: readonly IssueListItem[], groupKey: string): void => {
    for (const row of rows) {
      if (row.project_id === projectId) out.push({ id: row.id, groupKey, stateId: row.state_id });
      if (expanded.has(row.id)) visit(childrenByParent.get(row.id) ?? [], groupKey);
    }
  };
  for (const section of sections) visit(section.rows, section.key);
  return out;
}
