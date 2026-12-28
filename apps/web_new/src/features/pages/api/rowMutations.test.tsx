// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Row state writes (parity/specs/pages.md §2.3, §2.4, §3.8, §11.1;
// PAGE-013–017): each write calls its one contract, flips the cached row
// optimistically, rolls back on refusal, notices with the pinned copy and
// publishes the collaboration event on success.

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, renderHook, waitFor } from "@testing-library/react";
import { PAGE_ACCESS_PRIVATE, PAGE_ACCESS_PUBLIC } from "@open-dash/api-client";
import * as React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const contracts = vi.hoisted(() => ({
  setPageAccess: vi.fn(),
  lockPage: vi.fn(),
  unlockPage: vi.fn(),
  archivePage: vi.fn(),
  restorePage: vi.fn(),
  deletePage: vi.fn(),
  movePageToProject: vi.fn(),
}));

const shell = vi.hoisted(() => ({ notifySuccess: vi.fn(), notifyError: vi.fn() }));

vi.mock("@open-dash/api-client", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@open-dash/api-client")>()),
  ...contracts,
}));
vi.mock("../../../shared/shell/toaster.js", () => shell);

import { createAppClient, resetAppClient } from "../../../core/api/client.js";
import { createRealtimeHub, getRealtimeHub, resetRealtimeHub } from "../../../core/query/realtime.js";
import { ApiError } from "@open-dash/api-client";
import { sidebarKeys } from "../../sidebar/index.js";
import { PAGE_RESTORE_TO_TOP_TITLE } from "../lib/pageNested.js";
import { pageKeys } from "./keys.js";
import { pageForestKey } from "./treeQueries.js";
import {
  PAGE_EVENT_ARCHIVED,
  PAGE_EVENT_DELETED,
  PAGE_EVENT_LOCKED,
  PAGE_EVENT_MADE_PRIVATE,
  PAGE_EVENT_MADE_PUBLIC,
  PAGE_EVENT_MOVED,
  PAGE_EVENT_UNARCHIVED,
  PAGE_EVENT_UNLOCKED,
  PAGES_REALTIME_TOPIC,
  dropMovedPages,
  localCalendarDate,
  patchPageRow,
  publishPageEvent,
  removePageRow,
  usePageArchiveWrite,
  usePageDeleteWrite,
  usePageLockWrite,
  usePageMoveWrite,
  usePageVisibilityWrite,
} from "./rowMutations.js";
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
} from "../lib/pageActions.js";
import { PAGES_PAGE_ID, PAGES_PROJECT_ID, makePageRow } from "../testing.js";

const SLUG = "acme";
const OTHER_PROJECT = "723e4567-e89b-12d3-a456-426614174008";
const OTHER_ROW = "823e4567-e89b-12d3-a456-426614174007";
const CHILD_ROW = "923e4567-e89b-12d3-a456-426614174009";
const GRANDCHILD_ROW = "a23e4567-e89b-12d3-a456-42661417400a";
const PARENT_ROW = "923e4567-e89b-12d3-a456-426614174011";

function newClient(): QueryClient {
  return new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
}

function wrapper(queryClient: QueryClient): React.ComponentType<{ children?: unknown }> {
  return function Wrapper({ children }: { children?: unknown }): React.ReactElement {
    return <QueryClientProvider client={queryClient}>{children as never}</QueryClientProvider>;
  };
}

function target() {
  return { workspaceSlug: SLUG, projectId: PAGES_PROJECT_ID, page: makePageRow() };
}

function seed(client: QueryClient, row = makePageRow(), detail = makePageRow()): void {
  client.setQueryData(pageKeys.list(SLUG, PAGES_PROJECT_ID), [row, makePageRow({ id: OTHER_ROW, name: "Other" })]);
  client.setQueryData(pageKeys.detail(SLUG, PAGES_PROJECT_ID, PAGES_PAGE_ID), detail);
}

function cachedList(client: QueryClient) {
  return client.getQueryData<ReturnType<typeof makePageRow>[]>(pageKeys.list(SLUG, PAGES_PROJECT_ID)) ?? [];
}

function cachedDetail(client: QueryClient) {
  return client.getQueryData<ReturnType<typeof makePageRow>>(pageKeys.detail(SLUG, PAGES_PROJECT_ID, PAGES_PAGE_ID));
}

async function settle(): Promise<void> {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 30));
  });
}

beforeEach(() => {
  vi.clearAllMocks();
  resetRealtimeHub();
  createAppClient("https://api.test", () => new Promise<never>(() => {}));
});

afterEach(() => {
  resetAppClient();
  resetRealtimeHub();
});

describe("pure cache patches", () => {
  it("patches only the matching row and leaves the collection alone when absent", () => {
    const row = makePageRow();
    expect(patchPageRow([row], OTHER_ROW, { is_locked: true })).toEqual([row]);
    expect(patchPageRow<ReturnType<typeof makePageRow>>(undefined, row.id, { is_locked: true })).toBeUndefined();
    expect(patchPageRow([row], row.id, { is_locked: true })).toEqual([{ ...row, is_locked: true }]);
  });

  it("removes only the matching row", () => {
    const row = makePageRow();
    const other = makePageRow({ id: OTHER_ROW, name: "Other" });
    expect(removePageRow([row, other], row.id)).toEqual([other]);
    expect(removePageRow(undefined, row.id)).toBeUndefined();
  });

  it("publishes onto the shared hub under the pages topic", () => {
    const seen: unknown[] = [];
    const unsubscribe = getRealtimeHub().subscribe(PAGES_REALTIME_TOPIC, (event) => seen.push(event.payload));
    publishPageEvent({ workspaceSlug: SLUG, projectId: PAGES_PROJECT_ID, pageId: PAGES_PAGE_ID, event: "locked" });
    expect(seen).toEqual([
      { workspaceSlug: SLUG, projectId: PAGES_PROJECT_ID, pageId: PAGES_PAGE_ID, event: "locked" },
    ]);
    unsubscribe();
    publishPageEvent({ workspaceSlug: SLUG, projectId: PAGES_PROJECT_ID, pageId: PAGES_PAGE_ID, event: "locked" });
    expect(seen).toHaveLength(1);
    expect(createRealtimeHub).toBeTypeOf("function");
  });
});

describe("usePageVisibilityWrite", () => {
  it("makes the page private, flips both caches and publishes", async () => {
    const client = newClient();
    seed(client);
    contracts.setPageAccess.mockResolvedValue(undefined);
    const events: unknown[] = [];
    getRealtimeHub().subscribe(PAGES_REALTIME_TOPIC, (event) => events.push(event.payload));
    const invalidate = vi.spyOn(client, "invalidateQueries");
    const hook = renderHook(() => usePageVisibilityWrite(target()), { wrapper: wrapper(client) });

    await act(async () => {
      hook.result.current.setVisibility(true);
      await settle();
    });

    expect(contracts.setPageAccess).toHaveBeenCalledWith(
      expect.anything(),
      SLUG,
      PAGES_PROJECT_ID,
      PAGES_PAGE_ID,
      PAGE_ACCESS_PRIVATE
    );
    expect(cachedList(client)[0]?.access).toBe(PAGE_ACCESS_PRIVATE);
    expect(cachedDetail(client)?.access).toBe(PAGE_ACCESS_PRIVATE);
    expect(shell.notifySuccess).toHaveBeenCalledWith("Page marked private.");
    expect(events).toEqual([expect.objectContaining({ event: PAGE_EVENT_MADE_PRIVATE })]);
    expect(invalidate).toHaveBeenCalledWith({ queryKey: pageKeys.list(SLUG, PAGES_PROJECT_ID) });
    expect(invalidate).toHaveBeenCalledWith({ queryKey: pageKeys.detail(SLUG, PAGES_PROJECT_ID, PAGES_PAGE_ID) });
    // Discovery, the Archived tab and child rows read other entries under
    // the pages root, so the whole subtree is re-read (NEWPIDASH-347).
    expect(invalidate).toHaveBeenCalledWith({ queryKey: pageKeys.all(SLUG) });
  });

  it("makes the page public again", async () => {
    const client = newClient();
    seed(client, makePageRow({ access: PAGE_ACCESS_PRIVATE }), makePageRow({ access: PAGE_ACCESS_PRIVATE }));
    contracts.setPageAccess.mockResolvedValue(undefined);
    const events: unknown[] = [];
    getRealtimeHub().subscribe(PAGES_REALTIME_TOPIC, (event) => events.push(event.payload));
    const hook = renderHook(() => usePageVisibilityWrite(target()), { wrapper: wrapper(client) });

    await act(async () => {
      hook.result.current.setVisibility(false);
      await settle();
    });

    expect(contracts.setPageAccess).toHaveBeenLastCalledWith(
      expect.anything(),
      SLUG,
      PAGES_PROJECT_ID,
      PAGES_PAGE_ID,
      PAGE_ACCESS_PUBLIC
    );
    expect(shell.notifySuccess).toHaveBeenCalledWith("Page marked public.");
    expect(events).toEqual([expect.objectContaining({ event: PAGE_EVENT_MADE_PUBLIC })]);
  });

  it("rolls the cached access back when the server refuses", async () => {
    const client = newClient();
    seed(client);
    contracts.setPageAccess.mockRejectedValue(new Error("400"));
    const hook = renderHook(() => usePageVisibilityWrite(target()), { wrapper: wrapper(client) });

    await act(async () => {
      hook.result.current.setVisibility(true);
      await settle();
    });

    expect(cachedList(client)[0]?.access).toBe(0);
    expect(cachedDetail(client)?.access).toBe(0);
    expect(shell.notifyError).toHaveBeenCalledWith(PAGE_VISIBILITY_FAILED_TITLE);
    expect(shell.notifySuccess).not.toHaveBeenCalled();
  });

  it("ignores a second press while the first is in flight", async () => {
    const client = newClient();
    let release: (() => void) | undefined;
    contracts.setPageAccess.mockImplementation(
      () =>
        new Promise<void>((resolve) => {
          release = resolve;
        })
    );
    const hook = renderHook(() => usePageVisibilityWrite(target()), { wrapper: wrapper(client) });
    act(() => {
      hook.result.current.setVisibility(true);
    });
    await settle();
    expect(hook.result.current.pending).toBe(true);
    act(() => {
      hook.result.current.setVisibility(false);
    });
    expect(contracts.setPageAccess).toHaveBeenCalledTimes(1);
    await act(async () => {
      release?.();
      await settle();
    });
  });
});

describe("usePageLockWrite", () => {
  it("locks the page optimistically and publishes", async () => {
    const client = newClient();
    seed(client);
    contracts.lockPage.mockResolvedValue(undefined);
    const events: unknown[] = [];
    getRealtimeHub().subscribe(PAGES_REALTIME_TOPIC, (event) => events.push(event.payload));
    const invalidate = vi.spyOn(client, "invalidateQueries");
    const hook = renderHook(() => usePageLockWrite(target()), { wrapper: wrapper(client) });

    await act(async () => {
      hook.result.current.toggleLock(true);
      await settle();
    });

    expect(contracts.lockPage).toHaveBeenCalledWith(expect.anything(), SLUG, PAGES_PROJECT_ID, PAGES_PAGE_ID);
    expect(cachedList(client)[0]?.is_locked).toBe(true);
    expect(cachedDetail(client)?.is_locked).toBe(true);
    expect(shell.notifySuccess).toHaveBeenCalledWith(PAGE_LOCKED_TITLE);
    expect(events).toEqual([expect.objectContaining({ event: PAGE_EVENT_LOCKED })]);
    // A lock on a search hit or an expanded child row must refresh the
    // forest and children entries too (NEWPIDASH-347).
    expect(invalidate).toHaveBeenCalledWith({ queryKey: pageKeys.all(SLUG) });
  });

  it("unlocks through the delete route", async () => {
    const client = newClient();
    seed(client, makePageRow({ is_locked: true }), makePageRow({ is_locked: true }));
    contracts.unlockPage.mockResolvedValue(undefined);
    const events: unknown[] = [];
    getRealtimeHub().subscribe(PAGES_REALTIME_TOPIC, (event) => events.push(event.payload));
    const hook = renderHook(() => usePageLockWrite(target()), { wrapper: wrapper(client) });

    await act(async () => {
      hook.result.current.toggleLock(false);
      await settle();
    });

    expect(contracts.unlockPage).toHaveBeenCalledWith(expect.anything(), SLUG, PAGES_PROJECT_ID, PAGES_PAGE_ID);
    expect(cachedList(client)[0]?.is_locked).toBe(false);
    expect(shell.notifySuccess).toHaveBeenCalledWith(PAGE_UNLOCKED_TITLE);
    expect(events).toEqual([expect.objectContaining({ event: PAGE_EVENT_UNLOCKED })]);
  });

  it("rolls the lock back and reports a refusal", async () => {
    const client = newClient();
    seed(client);
    contracts.lockPage.mockRejectedValue(new Error("nope"));
    const hook = renderHook(() => usePageLockWrite(target()), { wrapper: wrapper(client) });

    await act(async () => {
      hook.result.current.toggleLock(true);
      await settle();
    });

    expect(cachedList(client)[0]?.is_locked).toBe(false);
    expect(cachedDetail(client)?.is_locked).toBe(false);
    expect(shell.notifyError).toHaveBeenCalledWith(PAGE_LOCK_FAILED_TITLE);
  });

  it("skips a second toggle while locked write is pending", async () => {
    const client = newClient();
    let release: (() => void) | undefined;
    contracts.lockPage.mockImplementation(
      () =>
        new Promise<void>((resolve) => {
          release = resolve;
        })
    );
    const hook = renderHook(() => usePageLockWrite(target()), { wrapper: wrapper(client) });
    act(() => {
      hook.result.current.toggleLock(true);
    });
    await settle();
    act(() => {
      hook.result.current.toggleLock(false);
    });
    expect(contracts.unlockPage).not.toHaveBeenCalled();
    await act(async () => {
      release?.();
      await settle();
    });
  });
});

describe("localCalendarDate", () => {
  it("renders the local calendar date with padded month and day", () => {
    expect(localCalendarDate(new Date(2026, 0, 5, 23, 59))).toBe("2026-01-05");
    expect(localCalendarDate(new Date(2026, 9, 25, 0, 0))).toBe("2026-10-25");
    expect(localCalendarDate(new Date(2026, 11, 31, 12, 0))).toBe("2026-12-31");
  });
});

describe("usePageArchiveWrite", () => {
  it("shelves the page, drops its favourite and publishes", async () => {
    const client = newClient();
    seed(client, makePageRow({ is_favorite: true }), makePageRow({ is_favorite: true }));
    contracts.archivePage.mockResolvedValue({ archived_at: "2026-10-25 10:00:00.123456" });
    const events: unknown[] = [];
    getRealtimeHub().subscribe(PAGES_REALTIME_TOPIC, (event) => events.push(event.payload));
    const hook = renderHook(() => usePageArchiveWrite(target()), { wrapper: wrapper(client) });

    await act(async () => {
      hook.result.current.toggleArchive(true);
      await settle();
    });

    expect(contracts.archivePage).toHaveBeenCalledWith(expect.anything(), SLUG, PAGES_PROJECT_ID, PAGES_PAGE_ID);
    const archived = cachedList(client)[0];
    // The optimistic stamp mirrors the row's calendar-date shape, not a
    // timestamp: the cached collection must stay parseable.
    expect(archived?.archived_at).toMatch(/^\d{4}-\d{2}-\d{2}$/);
    expect(archived?.is_favorite).toBe(false);
    expect(shell.notifySuccess).toHaveBeenCalledWith(PAGE_ARCHIVED_TITLE);
    expect(events).toEqual([expect.objectContaining({ event: PAGE_EVENT_ARCHIVED })]);
  });

  it("restores a shelved page", async () => {
    const client = newClient();
    seed(client, makePageRow({ archived_at: "2026-10-01" }), makePageRow({ archived_at: "2026-10-01" }));
    contracts.restorePage.mockResolvedValue(undefined);
    const events: unknown[] = [];
    getRealtimeHub().subscribe(PAGES_REALTIME_TOPIC, (event) => events.push(event.payload));
    const hook = renderHook(() => usePageArchiveWrite(target()), { wrapper: wrapper(client) });

    await act(async () => {
      hook.result.current.toggleArchive(false);
      await settle();
    });

    expect(contracts.restorePage).toHaveBeenCalledWith(expect.anything(), SLUG, PAGES_PROJECT_ID, PAGES_PAGE_ID);
    expect(cachedList(client)[0]?.archived_at).toBeNull();
    expect(shell.notifySuccess).toHaveBeenCalledWith(PAGE_RESTORED_TITLE);
    expect(events).toEqual([expect.objectContaining({ event: PAGE_EVENT_UNARCHIVED })]);
  });

  it("re-reads the pages subtree and the sidebar favourites when shelving", async () => {
    const client = newClient();
    seed(client, makePageRow({ is_favorite: true }), makePageRow({ is_favorite: true }));
    contracts.archivePage.mockResolvedValue({ archived_at: "2026-10-25 10:00:00.123456" });
    const invalidate = vi.spyOn(client, "invalidateQueries");
    const hook = renderHook(() => usePageArchiveWrite(target()), { wrapper: wrapper(client) });

    await act(async () => {
      hook.result.current.toggleArchive(true);
      await settle();
    });

    expect(invalidate).toHaveBeenCalledWith({ queryKey: pageKeys.all(SLUG) });
    // Shelving clears the favourite, so the sidebar favourites the old app
    // drops at once must be re-read too (NEWPIDASH-347).
    expect(invalidate).toHaveBeenCalledWith({ queryKey: sidebarKeys.favorites(SLUG) });
  });

  it("leaves the sidebar favourites alone when restoring", async () => {
    const client = newClient();
    seed(client, makePageRow({ archived_at: "2026-10-01" }), makePageRow({ archived_at: "2026-10-01" }));
    contracts.restorePage.mockResolvedValue(undefined);
    const invalidate = vi.spyOn(client, "invalidateQueries");
    const hook = renderHook(() => usePageArchiveWrite(target()), { wrapper: wrapper(client) });

    await act(async () => {
      hook.result.current.toggleArchive(false);
      await settle();
    });

    expect(invalidate).toHaveBeenCalledWith({ queryKey: pageKeys.all(SLUG) });
    expect(invalidate).not.toHaveBeenCalledWith({ queryKey: sidebarKeys.favorites(SLUG) });
  });

  it("announces the top-level detach when restoring under a shelved parent", async () => {
    const parent = makePageRow({ id: PARENT_ROW, name: "Shelved parent", archived_at: "2026-10-01" });
    const child = makePageRow({
      archived_at: "2026-10-01",
      parent: PARENT_ROW,
      parent_id: PARENT_ROW,
    });
    const client = newClient();
    seed(client, child, child);
    contracts.restorePage.mockResolvedValue(undefined);
    const hook = renderHook(
      () =>
        usePageArchiveWrite(
          { workspaceSlug: SLUG, projectId: PAGES_PROJECT_ID, page: child },
          { rows: [parent, child] }
        ),
      { wrapper: wrapper(client) }
    );

    await act(async () => {
      hook.result.current.toggleArchive(false);
      await settle();
    });

    expect(shell.notifySuccess).toHaveBeenCalledWith(PAGE_RESTORE_TO_TOP_TITLE);
  });

  it("keeps the plain restore notice when the parent is not shelved", async () => {
    const parent = makePageRow({ id: PARENT_ROW, name: "Live parent" });
    const child = makePageRow({
      archived_at: "2026-10-01",
      parent: PARENT_ROW,
      parent_id: PARENT_ROW,
    });
    const client = newClient();
    seed(client, child, child);
    contracts.restorePage.mockResolvedValue(undefined);
    const hook = renderHook(
      () =>
        usePageArchiveWrite(
          { workspaceSlug: SLUG, projectId: PAGES_PROJECT_ID, page: child },
          { rows: [parent, child] }
        ),
      { wrapper: wrapper(client) }
    );

    await act(async () => {
      hook.result.current.toggleArchive(false);
      await settle();
    });

    expect(shell.notifySuccess).toHaveBeenCalledWith(PAGE_RESTORED_TITLE);
    expect(shell.notifySuccess).not.toHaveBeenCalledWith(PAGE_RESTORE_TO_TOP_TITLE);
  });

  it("rolls the archive stamp back on refusal", async () => {
    const client = newClient();
    seed(client);
    contracts.archivePage.mockRejectedValue(new Error("nope"));
    const hook = renderHook(() => usePageArchiveWrite(target()), { wrapper: wrapper(client) });

    await act(async () => {
      hook.result.current.toggleArchive(true);
      await settle();
    });

    expect(cachedList(client)[0]?.archived_at).toBeNull();
    expect(cachedDetail(client)?.archived_at).toBeNull();
    expect(shell.notifyError).toHaveBeenCalledWith(PAGE_ARCHIVE_FAILED_TITLE);
  });

  it("reports a failed restore with its own copy", async () => {
    const client = newClient();
    seed(client, makePageRow({ archived_at: "2026-10-01" }), makePageRow({ archived_at: "2026-10-01" }));
    contracts.restorePage.mockRejectedValue(new Error("nope"));
    const hook = renderHook(() => usePageArchiveWrite(target()), { wrapper: wrapper(client) });

    await act(async () => {
      hook.result.current.toggleArchive(false);
      await settle();
    });

    expect(cachedList(client)[0]?.archived_at).toBe("2026-10-01");
    expect(shell.notifyError).toHaveBeenCalledWith(PAGE_RESTORE_FAILED_TITLE);
  });

  it("skips a second archive toggle while the first flies", async () => {
    const client = newClient();
    let release: (() => void) | undefined;
    contracts.archivePage.mockImplementation(
      () =>
        new Promise<void>((resolve) => {
          release = resolve;
        })
    );
    const hook = renderHook(() => usePageArchiveWrite(target()), { wrapper: wrapper(client) });
    act(() => {
      hook.result.current.toggleArchive(true);
    });
    await settle();
    act(() => {
      hook.result.current.toggleArchive(false);
    });
    expect(contracts.restorePage).not.toHaveBeenCalled();
    await act(async () => {
      release?.();
      await settle();
    });
  });
});

describe("usePageDeleteWrite", () => {
  it("removes the row once confirmed and calls back", async () => {
    const client = newClient();
    seed(client);
    contracts.deletePage.mockResolvedValue(undefined);
    const events: unknown[] = [];
    getRealtimeHub().subscribe(PAGES_REALTIME_TOPIC, (event) => events.push(event.payload));
    const invalidate = vi.spyOn(client, "invalidateQueries");
    const onDeleted = vi.fn();
    const hook = renderHook(() => usePageDeleteWrite(target()), { wrapper: wrapper(client) });

    await act(async () => {
      hook.result.current.remove({ onDeleted });
      await settle();
    });

    expect(contracts.deletePage).toHaveBeenCalledWith(expect.anything(), SLUG, PAGES_PROJECT_ID, PAGES_PAGE_ID);
    expect(cachedList(client).map((row) => row.id)).toEqual([OTHER_ROW]);
    expect(cachedDetail(client)).toBeUndefined();
    expect(shell.notifySuccess).toHaveBeenCalledWith(PAGE_DELETED_TITLE);
    expect(onDeleted).toHaveBeenCalledTimes(1);
    expect(events).toEqual([expect.objectContaining({ event: PAGE_EVENT_DELETED })]);
    // The Archived tab renders from the forest and the sidebar owns the
    // favourites: both are re-read so neither keeps the ghost row
    // (NEWPIDASH-347).
    expect(invalidate).toHaveBeenCalledWith({ queryKey: pageKeys.all(SLUG) });
    expect(invalidate).toHaveBeenCalledWith({ queryKey: sidebarKeys.favorites(SLUG) });
  });

  it("leaves the row in place when the delete is refused", async () => {
    const client = newClient();
    seed(client);
    contracts.deletePage.mockRejectedValue(new Error("400"));
    const onDeleted = vi.fn();
    const hook = renderHook(() => usePageDeleteWrite(target()), { wrapper: wrapper(client) });

    await act(async () => {
      hook.result.current.remove({ onDeleted });
      await settle();
    });

    expect(cachedList(client).map((row) => row.id)).toEqual([PAGES_PAGE_ID, OTHER_ROW]);
    expect(cachedDetail(client)?.id).toBe(PAGES_PAGE_ID);
    expect(onDeleted).not.toHaveBeenCalled();
    expect(shell.notifyError).toHaveBeenCalledWith(PAGE_DELETE_FAILED_TITLE);
  });

  it("works without a callback and ignores a press while pending", async () => {
    const client = newClient();
    let reject: ((error: Error) => void) | undefined;
    contracts.deletePage.mockImplementation(
      () =>
        new Promise<void>((_resolve, fail) => {
          reject = fail;
        })
    );
    const hook = renderHook(() => usePageDeleteWrite(target()), { wrapper: wrapper(client) });
    act(() => {
      hook.result.current.remove();
    });
    await settle();
    expect(hook.result.current.pending).toBe(true);
    act(() => {
      hook.result.current.remove();
    });
    expect(contracts.deletePage).toHaveBeenCalledTimes(1);
    await act(async () => {
      reject?.(new Error("nope"));
      await settle();
    });
    expect(shell.notifyError).toHaveBeenCalledWith(PAGE_DELETE_FAILED_TITLE);
  });
});

describe("usePageMoveWrite", () => {
  it("moves the page out of the collection and publishes", async () => {
    const client = newClient();
    seed(client);
    contracts.movePageToProject.mockResolvedValue(undefined);
    const events: unknown[] = [];
    getRealtimeHub().subscribe(PAGES_REALTIME_TOPIC, (event) => events.push(event.payload));
    const invalidate = vi.spyOn(client, "invalidateQueries");
    const hook = renderHook(() => usePageMoveWrite(target()), { wrapper: wrapper(client) });

    await act(async () => {
      hook.result.current.move(OTHER_PROJECT);
      await settle();
    });

    expect(contracts.movePageToProject).toHaveBeenCalledWith(expect.anything(), SLUG, PAGES_PROJECT_ID, PAGES_PAGE_ID, {
      project_id: OTHER_PROJECT,
    });
    expect(cachedList(client).map((row) => row.id)).toEqual([OTHER_ROW]);
    expect(shell.notifySuccess).toHaveBeenCalledWith(PAGE_MOVED_TITLE);
    expect(events).toEqual([expect.objectContaining({ event: PAGE_EVENT_MOVED })]);
    // The moved page leaves every surface at once, including the forest
    // and child rows (NEWPIDASH-347).
    expect(invalidate).toHaveBeenCalledWith({ queryKey: pageKeys.all(SLUG) });
  });

  it("drops the moved page's sub-pages and detail, then hands the target to the caller", async () => {
    const client = newClient();
    seed(client);
    const child = makePageRow({ id: CHILD_ROW, name: "Child", parent: PAGES_PAGE_ID, parent_id: PAGES_PAGE_ID });
    client.setQueryData(pageKeys.children(SLUG, PAGES_PROJECT_ID, PAGES_PAGE_ID), [child]);
    client.setQueryData(pageForestKey(SLUG, PAGES_PROJECT_ID), {
      rows: [makePageRow(), child, makePageRow({ id: OTHER_ROW, name: "Other" })],
      complete: true,
    });
    client.setQueryData(pageKeys.detail(SLUG, PAGES_PROJECT_ID, CHILD_ROW), child);
    contracts.movePageToProject.mockResolvedValue(undefined);
    const onMoved = vi.fn();
    const hook = renderHook(() => usePageMoveWrite(target()), { wrapper: wrapper(client) });

    await act(async () => {
      hook.result.current.move(OTHER_PROJECT, { onMoved });
      await settle();
    });

    expect(onMoved).toHaveBeenCalledWith(OTHER_PROJECT);
    expect(cachedList(client).map((row) => row.id)).toEqual([OTHER_ROW]);
    expect(
      client.getQueryData<{ rows: { id: string }[] }>(pageForestKey(SLUG, PAGES_PROJECT_ID))?.rows.map((row) => row.id)
    ).toEqual([OTHER_ROW]);
    expect(client.getQueryData(pageKeys.children(SLUG, PAGES_PROJECT_ID, PAGES_PAGE_ID))).toBeUndefined();
    expect(cachedDetail(client)).toBeUndefined();
    expect(client.getQueryData(pageKeys.detail(SLUG, PAGES_PROJECT_ID, CHILD_ROW))).toBeUndefined();
  });

  it("names the server's reason when the move is refused", async () => {
    const client = newClient();
    seed(client);
    contracts.movePageToProject.mockRejectedValue(
      new ApiError({
        status: 403,
        code: "http",
        message: "Only a project admin can move a page to another project",
        body: { error: "Only a project admin can move a page to another project" },
      })
    );
    const onMoved = vi.fn();
    const hook = renderHook(() => usePageMoveWrite(target()), { wrapper: wrapper(client) });

    await act(async () => {
      hook.result.current.move(OTHER_PROJECT, { onMoved });
      await settle();
    });

    expect(onMoved).not.toHaveBeenCalled();
    expect(cachedList(client).map((row) => row.id)).toEqual([PAGES_PAGE_ID, OTHER_ROW]);
    expect(shell.notifyError).toHaveBeenCalledWith(
      PAGE_MOVE_FAILED_TITLE,
      "Only a project admin can move a page to another project"
    );
  });

  it("keeps the row when the move fails", async () => {
    const client = newClient();
    seed(client);
    contracts.movePageToProject.mockRejectedValue(new Error("404"));
    const hook = renderHook(() => usePageMoveWrite(target()), { wrapper: wrapper(client) });

    await act(async () => {
      hook.result.current.move(OTHER_PROJECT);
      await settle();
    });

    expect(cachedList(client).map((row) => row.id)).toEqual([PAGES_PAGE_ID, OTHER_ROW]);
    expect(shell.notifyError).toHaveBeenCalledWith(PAGE_MOVE_FAILED_TITLE);
  });

  it("ignores a second move while one is in flight", async () => {
    const client = newClient();
    let release: (() => void) | undefined;
    contracts.movePageToProject.mockImplementation(
      () =>
        new Promise<void>((resolve) => {
          release = resolve;
        })
    );
    const hook = renderHook(() => usePageMoveWrite(target()), { wrapper: wrapper(client) });
    act(() => {
      hook.result.current.move(OTHER_PROJECT);
    });
    await settle();
    act(() => {
      hook.result.current.move(OTHER_PROJECT);
    });
    expect(contracts.movePageToProject).toHaveBeenCalledTimes(1);
    await act(async () => {
      release?.();
      await settle();
    });
    await waitFor(() => expect(shell.notifySuccess).toHaveBeenCalled());
  });
});

describe("dropMovedPages", () => {
  it("removes the whole cached subtree and leaves unrelated rows and lists alone", () => {
    const client = newClient();
    const root = makePageRow();
    const child = makePageRow({ id: CHILD_ROW, parent: PAGES_PAGE_ID, parent_id: PAGES_PAGE_ID });
    const grandchild = makePageRow({ id: GRANDCHILD_ROW, parent: CHILD_ROW, parent_id: CHILD_ROW });
    const other = makePageRow({ id: OTHER_ROW, name: "Other" });
    const otherChild = makePageRow({
      id: "b23e4567-e89b-12d3-a456-42661417400b",
      parent: OTHER_ROW,
      parent_id: OTHER_ROW,
    });
    client.setQueryData(pageKeys.list(SLUG, PAGES_PROJECT_ID), [root, other]);
    client.setQueryData(pageKeys.children(SLUG, PAGES_PROJECT_ID, PAGES_PAGE_ID), [child]);
    client.setQueryData(pageKeys.children(SLUG, PAGES_PROJECT_ID, CHILD_ROW, true), [grandchild]);
    client.setQueryData(pageKeys.children(SLUG, PAGES_PROJECT_ID, OTHER_ROW), [otherChild]);
    client.setQueryData(pageForestKey(SLUG, PAGES_PROJECT_ID, true), {
      rows: [root, child, grandchild, other, otherChild],
      complete: true,
    });
    // Another project's identical keys are never touched.
    client.setQueryData(pageKeys.list(SLUG, OTHER_PROJECT), [root]);

    const moved = dropMovedPages(client, SLUG, PAGES_PROJECT_ID, PAGES_PAGE_ID);

    expect([...moved].sort()).toEqual([PAGES_PAGE_ID, CHILD_ROW, GRANDCHILD_ROW].sort());
    expect(cachedList(client).map((row) => row.id)).toEqual([OTHER_ROW]);
    expect(client.getQueryData(pageKeys.children(SLUG, PAGES_PROJECT_ID, PAGES_PAGE_ID))).toBeUndefined();
    expect(client.getQueryData(pageKeys.children(SLUG, PAGES_PROJECT_ID, CHILD_ROW, true))).toBeUndefined();
    expect(client.getQueryData(pageKeys.children(SLUG, PAGES_PROJECT_ID, OTHER_ROW))).toEqual([otherChild]);
    expect(
      client
        .getQueryData<{ rows: { id: string }[] }>(pageForestKey(SLUG, PAGES_PROJECT_ID, true))
        ?.rows.map((row) => row.id)
    ).toEqual([OTHER_ROW, otherChild.id]);
    expect(client.getQueryData(pageKeys.list(SLUG, OTHER_PROJECT))).toEqual([root]);
  });

  it("still drops the page itself when nothing about it is cached", () => {
    const client = newClient();
    expect([...dropMovedPages(client, SLUG, PAGES_PROJECT_ID, PAGES_PAGE_ID)]).toEqual([PAGES_PAGE_ID]);
    expect(cachedList(client)).toEqual([]);
  });
});
