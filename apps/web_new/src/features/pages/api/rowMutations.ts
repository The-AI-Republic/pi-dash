// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Row state writes (parity/specs/pages.md §2.3, §2.4, §3.8, §11.1,
// PAGE-013–PAGE-017): visibility, lock, shelve/restore, deletion and the
// cross-project move. Each capability has exactly one helper so
// the list row and the detail header (PAGE-057–059) drive the same write
// with different chrome. Optimistic mutations patch the one collection and
// the detail cache, roll back on refusal, notify with the pinned copy and
// publish the protocol event through the shared realtime hub — the
// collaboration channel the old app used to keep other viewers in step.

import { useMutation, useQueryClient, type QueryClient } from "@tanstack/react-query";
import {
  archivePage,
  deletePage,
  lockPage,
  movePageToProject,
  PAGE_ACCESS_PRIVATE,
  PAGE_ACCESS_PUBLIC,
  restorePage,
  setPageAccess,
  unlockPage,
  type PageRow as PageRowData,
} from "@open-dash/api-client";

import { getAppClient } from "../../../core/api/client.js";
import { applyOptimisticUpdate } from "../../../core/query/optimistic.js";
import { getRealtimeHub } from "../../../core/query/realtime.js";
import { notifyError, notifySuccess } from "../../../shared/shell/toaster.js";
import { sidebarKeys } from "../../sidebar/index.js";
import {
  PAGE_ARCHIVED_TITLE,
  PAGE_ARCHIVE_FAILED_TITLE,
  PAGE_DELETED_TITLE,
  PAGE_DELETE_FAILED_TITLE,
  PAGE_LOCKED_TITLE,
  PAGE_LOCK_FAILED_TITLE,
  PAGE_MOVED_TITLE,
  PAGE_MOVE_FAILED_TITLE,
  PAGE_RESTORED_TITLE,
  PAGE_RESTORE_FAILED_TITLE,
  PAGE_UNLOCKED_TITLE,
  PAGE_VISIBILITY_FAILED_TITLE,
  PAGE_VISIBILITY_PUBLIC_SUFFIX,
  PAGE_VISIBILITY_SUFFIX,
} from "../lib/pageActions.js";
import { movedSubtreeIds, pageMoveErrorMessage } from "../lib/pageProjectMove.js";
import { pageKeys } from "./keys.js";
import { pageForestKey, type PageForest } from "./treeQueries.js";
import { PAGE_RESTORE_TO_TOP_TITLE, restoreDetaches } from "../lib/pageNested.js";

/** Topic the pages area publishes state changes on. */
export const PAGES_REALTIME_TOPIC = "pages";

/** Protocol event names the old collaboration channel carried. */
export const PAGE_EVENT_MADE_PRIVATE = "made-private";
export const PAGE_EVENT_MADE_PUBLIC = "made-public";
export const PAGE_EVENT_LOCKED = "locked";
export const PAGE_EVENT_UNLOCKED = "unlocked";
export const PAGE_EVENT_ARCHIVED = "archived";
export const PAGE_EVENT_UNARCHIVED = "unarchived";
export const PAGE_EVENT_DELETED = "deleted";
export const PAGE_EVENT_MOVED = "moved";

export interface PageEventPayload {
  workspaceSlug: string;
  projectId: string;
  pageId: string;
  event: string;
}

/** Publish one page state change for other viewers. */
export function publishPageEvent(payload: PageEventPayload): void {
  getRealtimeHub().publish({ topic: PAGES_REALTIME_TOPIC, payload });
}

/** Replace one row inside a cached collection; other rows keep identity. */
export function patchPageRow<T extends { id: string }>(
  rows: readonly T[] | undefined,
  pageId: string,
  patch: Partial<T>
): T[] | undefined {
  return rows?.map((row) => (row.id === pageId ? { ...row, ...patch } : row));
}

/** Drop one row from a cached collection. */
export function removePageRow<T extends { id: string }>(
  rows: readonly T[] | undefined,
  pageId: string
): T[] | undefined {
  return rows?.filter((row) => row.id !== pageId);
}

/** One page's row shaped for the shared cache patches. */
export interface PageRowTarget {
  workspaceSlug: string;
  projectId: string;
  /** The row's parenthood travels along when the caller knows it, so a restore can say it detached. */
  page: Pick<PageRowData, "id" | "name"> & Partial<Pick<PageRowData, "parent" | "parent_id">>;
}

interface RowCache {
  queryClient: ReturnType<typeof useQueryClient>;
  listKey: readonly unknown[];
  detailKey: readonly unknown[];
  patch: (patch: Partial<PageRowData>) => Promise<{ rollback: () => void }>;
  /** Drop the row once the server has confirmed it is gone. */
  drop: () => void;
  invalidate: () => void;
}

/** The one cache surface every row write touches. */
function useRowCache(target: PageRowTarget): RowCache {
  const queryClient = useQueryClient();
  const listKey = pageKeys.list(target.workspaceSlug, target.projectId);
  const detailKey = pageKeys.detail(target.workspaceSlug, target.projectId, target.page.id);

  const patch = async (change: Partial<PageRowData>): Promise<{ rollback: () => void }> => {
    await queryClient.cancelQueries({ queryKey: listKey });
    await queryClient.cancelQueries({ queryKey: detailKey });
    const rollbackList = applyOptimisticUpdate(queryClient, listKey, (rows: PageRowData[] | undefined) =>
      patchPageRow(rows, target.page.id, change)
    );
    const rollbackDetail = applyOptimisticUpdate(queryClient, detailKey, (row: PageRowData | undefined) =>
      row?.id === target.page.id ? { ...row, ...change } : row
    );
    return {
      rollback: () => {
        rollbackList();
        rollbackDetail();
      },
    };
  };

  return {
    queryClient,
    listKey,
    detailKey,
    patch,
    drop: () => {
      queryClient.setQueryData<PageRowData[] | undefined>(listKey, (rows) => removePageRow(rows, target.page.id));
      queryClient.removeQueries({ queryKey: detailKey, exact: true });
    },
    invalidate: () => {
      void queryClient.invalidateQueries({ queryKey: listKey });
      void queryClient.invalidateQueries({ queryKey: detailKey });
      // The Archived tab and discovery render from the forest, expanded
      // rows from per-parent children entries: every one of them lives
      // under the pages root, so a row write re-reads the whole subtree,
      // not just the flat list (NEWPIDASH-347).
      void queryClient.invalidateQueries({ queryKey: pageKeys.all(target.workspaceSlug) });
    },
  };
}

function publish(target: PageRowTarget, event: string): void {
  publishPageEvent({
    workspaceSlug: target.workspaceSlug,
    projectId: target.projectId,
    pageId: target.page.id,
    event,
  });
}

/** One page's visibility switch (PAGE-013, shared with PAGE-057). */
export function usePageVisibilityWrite(target: PageRowTarget): {
  pending: boolean;
  setVisibility: (restricted: boolean) => void;
} {
  const cache = useRowCache(target);
  const mutation = useMutation<void, Error, number, { rollback: () => void }>({
    mutationFn: (access) =>
      setPageAccess(getAppClient(), target.workspaceSlug, target.projectId, target.page.id, access),
    onMutate: (access) => cache.patch({ access }),
    onSuccess: (_data, access) => {
      const word = access === PAGE_ACCESS_PRIVATE ? PAGE_VISIBILITY_SUFFIX : PAGE_VISIBILITY_PUBLIC_SUFFIX;
      notifySuccess(`Page ${word}.`);
      publish(target, access === PAGE_ACCESS_PRIVATE ? PAGE_EVENT_MADE_PRIVATE : PAGE_EVENT_MADE_PUBLIC);
    },
    onError: (_error, _access, context) => {
      context?.rollback();
      notifyError(PAGE_VISIBILITY_FAILED_TITLE);
    },
    onSettled: cache.invalidate,
  });
  return {
    pending: mutation.isPending,
    setVisibility: (restricted) => {
      if (mutation.isPending) return;
      mutation.mutate(restricted ? PAGE_ACCESS_PRIVATE : PAGE_ACCESS_PUBLIC);
    },
  };
}

/** One page's lock switch (PAGE-014, shared with PAGE-058). */
export function usePageLockWrite(target: PageRowTarget): {
  pending: boolean;
  toggleLock: (locked: boolean) => void;
} {
  const cache = useRowCache(target);
  const mutation = useMutation<void, Error, boolean, { rollback: () => void }>({
    mutationFn: (locked) =>
      locked
        ? lockPage(getAppClient(), target.workspaceSlug, target.projectId, target.page.id)
        : unlockPage(getAppClient(), target.workspaceSlug, target.projectId, target.page.id),
    onMutate: (locked) => cache.patch({ is_locked: locked }),
    onSuccess: (_data, locked) => {
      notifySuccess(locked ? PAGE_LOCKED_TITLE : PAGE_UNLOCKED_TITLE);
      publish(target, locked ? PAGE_EVENT_LOCKED : PAGE_EVENT_UNLOCKED);
    },
    onError: (_error, _locked, context) => {
      context?.rollback();
      notifyError(PAGE_LOCK_FAILED_TITLE);
    },
    onSettled: cache.invalidate,
  });
  return {
    pending: mutation.isPending,
    toggleLock: (locked) => {
      if (mutation.isPending) return;
      mutation.mutate(locked);
    },
  };
}

/**
 * The local calendar date as `YYYY-MM-DD` — the shape `archived_at` carries on
 * a page row (the column is a date, not a timestamp).
 */
export function localCalendarDate(date: Date): string {
  const year = date.getFullYear();
  const month = `${date.getMonth() + 1}`.padStart(2, "0");
  const day = `${date.getDate()}`.padStart(2, "0");
  return `${year}-${month}-${day}`;
}

/**
 * One page's shelve/restore switch (PAGE-015, shared with PAGE-059).
 *
 * Restoring under a still-archived parent detaches the page to the top
 * level (PAGE-088): when the caller hands over the pool it already holds,
 * the restore notice says so, mirroring the subtree hook. Without a pool
 * the notice stays the plain restored one.
 */
export function usePageArchiveWrite(
  target: PageRowTarget,
  options?: { rows?: readonly PageRowData[] | undefined }
): {
  pending: boolean;
  toggleArchive: (archived: boolean) => void;
} {
  const cache = useRowCache(target);
  const mutation = useMutation<void, Error, boolean, { rollback: () => void }>({
    mutationFn: async (archived) => {
      if (archived) {
        await archivePage(getAppClient(), target.workspaceSlug, target.projectId, target.page.id);
        return;
      }
      await restorePage(getAppClient(), target.workspaceSlug, target.projectId, target.page.id);
    },
    onMutate: (archived) =>
      cache.patch({
        // The row's stamp is a calendar date, like the column it mirrors; the
        // tab predicate only reads null vs not-null, but the optimistic row
        // must still be the shape the contract accepts.
        archived_at: archived ? localCalendarDate(new Date()) : null,
        ...(archived ? { is_favorite: false } : {}),
      }),
    onSuccess: (_data, archived) => {
      if (archived) {
        notifySuccess(PAGE_ARCHIVED_TITLE);
        // Shelving clears the favourite alongside the page, so the sidebar
        // favourites the old app drops at once must be re-read too.
        void cache.queryClient.invalidateQueries({ queryKey: sidebarKeys.favorites(target.workspaceSlug) });
      } else if (
        options?.rows !== undefined &&
        restoreDetaches(options.rows, {
          parent: target.page.parent ?? null,
          parent_id: target.page.parent_id,
        })
      ) {
        notifySuccess(PAGE_RESTORE_TO_TOP_TITLE);
      } else {
        notifySuccess(PAGE_RESTORED_TITLE);
      }
      publish(target, archived ? PAGE_EVENT_ARCHIVED : PAGE_EVENT_UNARCHIVED);
    },
    onError: (_error, archived, context) => {
      context?.rollback();
      notifyError(archived ? PAGE_ARCHIVE_FAILED_TITLE : PAGE_RESTORE_FAILED_TITLE);
    },
    onSettled: cache.invalidate,
  });
  return {
    pending: mutation.isPending,
    toggleArchive: (archived) => {
      if (mutation.isPending) return;
      mutation.mutate(archived);
    },
  };
}

/** Delete one already-shelved page (PAGE-016, shared with the detail). */
export function usePageDeleteWrite(target: PageRowTarget): {
  pending: boolean;
  remove: (options?: { onDeleted?: () => void }) => void;
} {
  const cache = useRowCache(target);
  const mutation = useMutation<void, Error, void>({
    mutationFn: () => deletePage(getAppClient(), target.workspaceSlug, target.projectId, target.page.id),
    // The row stays whole while the dialog holds its busy state; it leaves
    // only once the server confirms the page is gone.
    onSuccess: () => {
      cache.drop();
      notifySuccess(PAGE_DELETED_TITLE);
      publish(target, PAGE_EVENT_DELETED);
      // Deleting drops the favourite with the page, so the sidebar must be
      // re-read or the ghost row lingers until a reload.
      void cache.queryClient.invalidateQueries({ queryKey: sidebarKeys.favorites(target.workspaceSlug) });
    },
    onError: () => {
      notifyError(PAGE_DELETE_FAILED_TITLE);
    },
    onSettled: cache.invalidate,
  });
  return {
    pending: mutation.isPending,
    remove: (options) => {
      if (mutation.isPending) return;
      mutation.mutate(undefined, {
        onSuccess: () => {
          options?.onDeleted?.();
        },
      });
    },
  };
}

/**
 * Drop a moved page and every sub-page the caller has read from the source
 * project's caches: the collection, both forest walks and each cached child
 * list. Child lists hung under a moved page and the moved pages' detail
 * reads go entirely; the server moved the whole live subtree, so none of
 * them belongs to the source project any more.
 */
export function dropMovedPages(
  queryClient: QueryClient,
  workspaceSlug: string,
  projectId: string,
  pageId: string
): Set<string> {
  const listKey = pageKeys.list(workspaceSlug, projectId);
  const forestKeys = [pageForestKey(workspaceSlug, projectId, false), pageForestKey(workspaceSlug, projectId, true)];
  const childrenScope = [...pageKeys.all(workspaceSlug), "children", projectId] as const;
  const childLists = queryClient.getQueriesData<PageRowData[]>({ queryKey: childrenScope });

  const known: PageRowData[] = [...(queryClient.getQueryData<PageRowData[]>(listKey) ?? [])];
  for (const key of forestKeys) known.push(...(queryClient.getQueryData<PageForest>(key)?.rows ?? []));
  for (const [, rows] of childLists) known.push(...(rows ?? []));
  const moved = movedSubtreeIds(known, pageId);
  const keep = <T extends { id: string }>(rows: readonly T[] | undefined): T[] | undefined =>
    rows?.filter((row) => !moved.has(row.id));

  queryClient.setQueryData<PageRowData[] | undefined>(listKey, (rows) => keep(rows));
  for (const key of forestKeys) {
    queryClient.setQueryData<PageForest | undefined>(key, (forest) =>
      forest === undefined ? forest : { ...forest, rows: keep(forest.rows) ?? [] }
    );
  }
  for (const [key, rows] of childLists) {
    // The child key is [...scope, parentId, live|archived].
    const parentId = key[childrenScope.length];
    if (typeof parentId === "string" && moved.has(parentId)) {
      queryClient.removeQueries({ queryKey: key, exact: true });
    } else {
      queryClient.setQueryData<PageRowData[] | undefined>(key, keep(rows));
    }
  }
  for (const id of moved) {
    queryClient.removeQueries({ queryKey: pageKeys.detail(workspaceSlug, projectId, id), exact: true });
  }
  return moved;
}

export interface PageMoveOptions {
  /** Runs once the server has moved the page, before the source caches drop. */
  onMoved?: (targetProjectId: string) => void;
}

interface PageMoveVariables {
  targetProjectId: string;
  onMoved: ((targetProjectId: string) => void) | undefined;
}

/**
 * Move one page, with its sub-pages, into another project (PAGE-017,
 * PDASHOSS01-347). The row stays put until the server confirms; then the
 * subtree leaves this project's caches, the target's reads refresh and the
 * caller can follow the page (its id is unchanged). A refusal names the
 * server's reason, e.g. a page locked since the menu opened.
 */
export function usePageMoveWrite(target: PageRowTarget): {
  pending: boolean;
  move: (targetProjectId: string, options?: PageMoveOptions) => void;
} {
  const cache = useRowCache(target);
  const mutation = useMutation<void, Error, PageMoveVariables>({
    mutationFn: ({ targetProjectId }) =>
      movePageToProject(getAppClient(), target.workspaceSlug, target.projectId, target.page.id, {
        project_id: targetProjectId,
      }),
    onSuccess: (_data, { targetProjectId, onMoved }) => {
      onMoved?.(targetProjectId);
      dropMovedPages(cache.queryClient, target.workspaceSlug, target.projectId, target.page.id);
      notifySuccess(PAGE_MOVED_TITLE);
      publish(target, PAGE_EVENT_MOVED);
      // The target's collection gains the page and the server dropped any
      // favourite in the source project, so both reads refresh.
      void cache.queryClient.invalidateQueries({ queryKey: pageKeys.all(target.workspaceSlug) });
      void cache.queryClient.invalidateQueries({ queryKey: sidebarKeys.favorites(target.workspaceSlug) });
    },
    onError: (error) => {
      const reason = pageMoveErrorMessage(error);
      if (reason === undefined) notifyError(PAGE_MOVE_FAILED_TITLE);
      else notifyError(PAGE_MOVE_FAILED_TITLE, reason);
      cache.invalidate();
    },
  });
  return {
    pending: mutation.isPending,
    move: (targetProjectId, options) => {
      if (mutation.isPending) return;
      mutation.mutate({ targetProjectId, onMoved: options?.onMoved });
    },
  };
}
