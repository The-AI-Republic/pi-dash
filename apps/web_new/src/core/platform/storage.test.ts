// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { afterEach, describe, expect, it, vi } from "vitest";

import { createIndexedDbStore, createLocalStorageStore } from "./storage.js";
import {
  BUILTIN_CHAT_ID,
  canonicalBuiltinRunnerId,
  clearEphemeralStorageItem,
  DESKTOP_STORAGE_NAMESPACE,
  INDEXED_DB_NAME,
  isBuiltinChatId,
  LEGACY_BUILTIN_CHAT_ID,
  LEGACY_DESKTOP_STORAGE_NAMESPACE,
  LEGACY_INDEXED_DB_NAME,
  LEGACY_WEB_STORAGE_NAMESPACE,
  legacyNamespaceFor,
  legacyStorageKey,
  readStorageItem,
  removeStorageItem,
  storageKey,
  translateLegacyDbKey,
  WEB_STORAGE_NAMESPACE,
  writeStorageItem,
} from "./storageKeys.js";

/** Faithful in-memory IndexedDB fake supporting multiple DBs, cursors, and atomic tx rollback. */
interface FakeIdbHarness {
  factory: IDBFactory;
  dbs: Map<string, { version: number; stores: Map<string, Map<string, unknown>> }>;
  seed: (dbName: string, entries: Record<string, unknown>, storeName?: string) => void;
  failNextWriteTx: (dbName: string) => void;
  failOpen: (dbName: string, enabled: boolean) => void;
}

function createFakeIndexedDb(options: { includeDatabasesApi?: boolean } = {}): FakeIdbHarness {
  const dbs = new Map<string, { version: number; stores: Map<string, Map<string, unknown>> }>();
  const failWriteOnce = new Set<string>();
  const failOpenSet = new Set<string>();

  const seed = (dbName: string, entries: Record<string, unknown>, storeName = "keyvalue"): void => {
    const store = new Map<string, unknown>(Object.entries(entries));
    dbs.set(dbName, { version: 1, stores: new Map([[storeName, store]]) });
  };

  const makeDbHandle = (dbName: string, record: { version: number; stores: Map<string, Map<string, unknown>> }) =>
    ({
      name: dbName,
      objectStoreNames: {
        contains: (name: string) => record.stores.has(name),
      },
      close: () => undefined,
      createObjectStore: (name: string) => {
        if (!record.stores.has(name)) record.stores.set(name, new Map());
        return {};
      },
      transaction: (storeName: string, mode: IDBTransactionMode) => {
        const live = record.stores.get(storeName);
        if (!live) throw new Error(`Missing object store ${storeName}`);
        const working = mode === "readwrite" ? new Map(live) : live;
        const shouldAbort = mode === "readwrite" && failWriteOnce.delete(dbName);
        let pending = 0;
        let finished = false;

        const tx: {
          error: Error | null;
          oncomplete: (() => void) | null;
          onerror: (() => void) | null;
          onabort: (() => void) | null;
          objectStore: (name: string) => unknown;
        } = {
          error: null,
          oncomplete: null,
          onerror: null,
          onabort: null,
          objectStore: () => ({
            get: (key: string) => {
              const req: { result?: unknown; error?: Error | null; onsuccess?: () => void; onerror?: () => void } = {};
              schedule(() => {
                req.result = working.get(key);
                req.onsuccess?.();
              });
              return req;
            },
            put: (value: unknown, key: string) => {
              const req: { result?: unknown; error?: Error | null; onsuccess?: () => void; onerror?: () => void } = {};
              schedule(() => {
                if (shouldAbort) {
                  tx.error = new Error("Simulated quota/abort failure");
                  finished = true;
                  tx.onabort?.();
                  return;
                }
                working.set(key, value);
                req.result = key;
                req.onsuccess?.();
              });
              return req;
            },
            delete: (key: string) => {
              const req: { result?: unknown; error?: Error | null; onsuccess?: () => void; onerror?: () => void } = {};
              schedule(() => {
                working.delete(key);
                req.onsuccess?.();
              });
              return req;
            },
            openCursor: () => {
              const req: { result?: unknown; error?: Error | null; onsuccess?: () => void; onerror?: () => void } = {};
              const items = [...working.entries()];
              let index = 0;
              const emitNext = (): void => {
                schedule(() => {
                  if (index < items.length) {
                    const [key, value] = items[index]!;
                    index += 1;
                    req.result = { key, value, continue: emitNext };
                  } else {
                    req.result = null;
                  }
                  req.onsuccess?.();
                });
              };
              emitNext();
              return req;
            },
          }),
        };

        const schedule = (fn: () => void): void => {
          pending += 1;
          queueMicrotask(() => {
            pending -= 1;
            if (finished) return;
            fn();
            if (!finished && pending === 0) {
              finished = true;
              if (shouldAbort) {
                tx.error = new Error("Simulated quota/abort failure");
                tx.onabort?.();
                return;
              }
              if (mode === "readwrite") {
                record.stores.set(storeName, working);
              }
              tx.oncomplete?.();
            }
          });
        };

        return tx;
      },
    }) as unknown as IDBDatabase;

  const factory: Record<string, unknown> = {
    open: (dbName: string, version?: number) => {
      const request: {
        result?: IDBDatabase;
        error?: Error | null;
        transaction?: { abort: () => void };
        onupgradeneeded?: (event: { oldVersion: number }) => void;
        onsuccess?: () => void;
        onerror?: () => void;
      } = {};
      queueMicrotask(() => {
        if (failOpenSet.has(dbName)) {
          request.error = new Error(`Failed to open ${dbName}`);
          request.onerror?.();
          return;
        }
        const existing = dbs.get(dbName);
        if (!existing) {
          const targetVersion = version ?? 1;
          const draft = { version: targetVersion, stores: new Map<string, Map<string, unknown>>() };
          let aborted = false;
          request.result = makeDbHandle(dbName, draft);
          request.transaction = {
            abort: () => {
              aborted = true;
            },
          };
          request.onupgradeneeded?.({ oldVersion: 0 });
          if (aborted) {
            request.error = new Error("AbortError");
            request.onerror?.();
            return;
          }
          dbs.set(dbName, draft);
          request.onsuccess?.();
          return;
        }
        request.result = makeDbHandle(dbName, existing);
        request.onsuccess?.();
      });
      return request;
    },
  };

  if (options.includeDatabasesApi !== false) {
    factory["databases"] = async () => [...dbs.keys()].map((name) => ({ name, version: dbs.get(name)?.version ?? 1 }));
  }

  return {
    factory: factory as unknown as IDBFactory,
    dbs,
    seed,
    failNextWriteTx: (dbName) => {
      failWriteOnce.add(dbName);
    },
    failOpen: (dbName, enabled) => {
      if (enabled) failOpenSet.add(dbName);
      else failOpenSet.delete(dbName);
    },
  };
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  globalThis.localStorage.clear();
});

describe("storageKeys seam", () => {
  it("derives legacy counterparts for Open Dash keys and namespaces", () => {
    expect(storageKey("rail")).toBe("opendash:rail");
    expect(legacyStorageKey("opendash:rail")).toBe("pidash:rail");
    expect(legacyStorageKey("unrelated")).toBeNull();
    expect(legacyNamespaceFor(WEB_STORAGE_NAMESPACE)).toBe(LEGACY_WEB_STORAGE_NAMESPACE);
    expect(legacyNamespaceFor(DESKTOP_STORAGE_NAMESPACE)).toBe(LEGACY_DESKTOP_STORAGE_NAMESPACE);
    expect(legacyNamespaceFor("other")).toBeNull();
    expect(translateLegacyDbKey(`${LEGACY_WEB_STORAGE_NAMESPACE}:tanstack-query-cache`)).toBe(
      `${WEB_STORAGE_NAMESPACE}:tanstack-query-cache`
    );
    expect(translateLegacyDbKey(`${LEGACY_DESKTOP_STORAGE_NAMESPACE}:tanstack-query-cache`)).toBe(
      `${DESKTOP_STORAGE_NAMESPACE}:tanstack-query-cache`
    );
    expect(isBuiltinChatId(BUILTIN_CHAT_ID)).toBe(true);
    expect(isBuiltinChatId(LEGACY_BUILTIN_CHAT_ID)).toBe(true);
    expect(isBuiltinChatId("runner-1")).toBe(false);
    expect(canonicalBuiltinRunnerId(LEGACY_BUILTIN_CHAT_ID)).toBe(BUILTIN_CHAT_ID);
    expect(canonicalBuiltinRunnerId("runner-1")).toBe("runner-1");
  });

  it("copies old -> new on load without deleting the old key, and prefers new when both exist", () => {
    globalThis.localStorage.setItem("pidash:rail", '{"density":"icons"}');
    expect(readStorageItem(globalThis.localStorage, "opendash:rail")).toBe('{"density":"icons"}');
    expect(globalThis.localStorage.getItem("opendash:rail")).toBe('{"density":"icons"}');
    expect(globalThis.localStorage.getItem("pidash:rail")).toBe('{"density":"icons"}');

    writeStorageItem(globalThis.localStorage, "opendash:rail", '{"density":"labeled"}');
    expect(readStorageItem(globalThis.localStorage, "opendash:rail")).toBe('{"density":"labeled"}');
    expect(globalThis.localStorage.getItem("pidash:rail")).toBe('{"density":"icons"}');
  });

  it("falls back to reading the legacy value when copying throws", () => {
    const readOnly = {
      getItem: (key: string) => (key === "pidash:rail" ? '{"density":"icons"}' : null),
      setItem: () => {
        throw new Error("quota exceeded");
      },
    };
    expect(readStorageItem(readOnly, "opendash:rail")).toBe('{"density":"icons"}');
  });

  it("does not resurrect a removed key from its legacy copy, while keeping the legacy copy for downgrade", () => {
    globalThis.localStorage.setItem("pidash:work-item-draft:acme", '{"title":"Old"}');
    expect(readStorageItem(globalThis.localStorage, "opendash:work-item-draft:acme")).toBe('{"title":"Old"}');

    removeStorageItem(globalThis.localStorage, "opendash:work-item-draft:acme");
    expect(globalThis.localStorage.getItem("opendash:work-item-draft:acme")).toBeNull();
    expect(globalThis.localStorage.getItem("pidash:work-item-draft:acme")).toBe('{"title":"Old"}');
    expect(readStorageItem(globalThis.localStorage, "opendash:work-item-draft:acme")).toBeNull();

    writeStorageItem(globalThis.localStorage, "opendash:work-item-draft:acme", '{"title":"Fresh"}');
    expect(readStorageItem(globalThis.localStorage, "opendash:work-item-draft:acme")).toBe('{"title":"Fresh"}');
  });

  it("clears both keys for ephemeral sessionStorage items", () => {
    globalThis.localStorage.setItem("opendash:explicitly-logged-out", "1");
    globalThis.localStorage.setItem("pidash:explicitly-logged-out", "1");
    clearEphemeralStorageItem(globalThis.localStorage, "opendash:explicitly-logged-out");
    expect(globalThis.localStorage.getItem("opendash:explicitly-logged-out")).toBeNull();
    expect(globalThis.localStorage.getItem("pidash:explicitly-logged-out")).toBeNull();
  });
});

describe("createLocalStorageStore migration", () => {
  it("copies legacy namespace entries on first load without deleting the legacy keys", async () => {
    globalThis.localStorage.setItem(`${LEGACY_WEB_STORAGE_NAMESPACE}:tanstack-query-cache`, '{"v":2}');
    const store = createLocalStorageStore(WEB_STORAGE_NAMESPACE);

    expect(await store.get("tanstack-query-cache")).toBe('{"v":2}');
    expect(globalThis.localStorage.getItem(`${WEB_STORAGE_NAMESPACE}:tanstack-query-cache`)).toBe('{"v":2}');
    expect(globalThis.localStorage.getItem(`${LEGACY_WEB_STORAGE_NAMESPACE}:tanstack-query-cache`)).toBe('{"v":2}');
  });

  it("does not resurrect removed or cleared entries from the preserved legacy keys", async () => {
    globalThis.localStorage.setItem(`${LEGACY_DESKTOP_STORAGE_NAMESPACE}:tanstack-query-cache`, '{"v":2}');
    const store = createLocalStorageStore(DESKTOP_STORAGE_NAMESPACE);

    expect(await store.get("tanstack-query-cache")).toBe('{"v":2}');
    await store.remove("tanstack-query-cache");
    expect(await store.get("tanstack-query-cache")).toBeNull();
    expect(globalThis.localStorage.getItem(`${LEGACY_DESKTOP_STORAGE_NAMESPACE}:tanstack-query-cache`)).toBe('{"v":2}');
  });

  it("keeps existing new-namespace entries ahead of stale legacy entries", async () => {
    globalThis.localStorage.setItem(`${LEGACY_WEB_STORAGE_NAMESPACE}:tanstack-query-cache`, "stale");
    globalThis.localStorage.setItem(`${WEB_STORAGE_NAMESPACE}:tanstack-query-cache`, "fresh");
    const store = createLocalStorageStore(WEB_STORAGE_NAMESPACE);

    expect(await store.get("tanstack-query-cache")).toBe("fresh");
  });
});

describe("createIndexedDbStore migration", () => {
  it("copies legacy pidash-web-new entries into opendash-web-new on load and preserves the legacy DB", async () => {
    const fake = createFakeIndexedDb();
    fake.seed(LEGACY_INDEXED_DB_NAME, {
      [`${LEGACY_DESKTOP_STORAGE_NAMESPACE}:tanstack-query-cache`]: '{"cached":"desktop"}',
      [`${LEGACY_WEB_STORAGE_NAMESPACE}:tanstack-query-cache`]: '{"cached":"web"}',
    });
    vi.stubGlobal("indexedDB", fake.factory);

    const store = createIndexedDbStore(DESKTOP_STORAGE_NAMESPACE);
    expect(await store.get("tanstack-query-cache")).toBe('{"cached":"desktop"}');

    const newEntries = fake.dbs.get(INDEXED_DB_NAME)?.stores.get("keyvalue");
    expect(newEntries?.get(`${DESKTOP_STORAGE_NAMESPACE}:tanstack-query-cache`)).toBe('{"cached":"desktop"}');
    expect(newEntries?.get(`${WEB_STORAGE_NAMESPACE}:tanstack-query-cache`)).toBe('{"cached":"web"}');

    // Legacy DB stays completely intact for downgrades.
    const legacyEntries = fake.dbs.get(LEGACY_INDEXED_DB_NAME)?.stores.get("keyvalue");
    expect(legacyEntries?.get(`${LEGACY_DESKTOP_STORAGE_NAMESPACE}:tanstack-query-cache`)).toBe('{"cached":"desktop"}');
  });

  it("copies legacy entries before writing new data on first set", async () => {
    const fake = createFakeIndexedDb();
    fake.seed(LEGACY_INDEXED_DB_NAME, {
      [`${LEGACY_DESKTOP_STORAGE_NAMESPACE}:existing`]: "kept",
    });
    vi.stubGlobal("indexedDB", fake.factory);

    const store = createIndexedDbStore(DESKTOP_STORAGE_NAMESPACE);
    await store.set("added", "new-value");

    expect(await store.get("existing")).toBe("kept");
    expect(await store.get("added")).toBe("new-value");
  });

  it("does not overwrite newer values already present in opendash-web-new", async () => {
    const fake = createFakeIndexedDb();
    fake.seed(LEGACY_INDEXED_DB_NAME, {
      [`${LEGACY_WEB_STORAGE_NAMESPACE}:tanstack-query-cache`]: "old-payload",
    });
    fake.seed(INDEXED_DB_NAME, {
      [`${WEB_STORAGE_NAMESPACE}:tanstack-query-cache`]: "new-payload",
    });
    vi.stubGlobal("indexedDB", fake.factory);

    const store = createIndexedDbStore(WEB_STORAGE_NAMESPACE);
    expect(await store.get("tanstack-query-cache")).toBe("new-payload");
  });

  it("falls back to reading the legacy DB on an aborted copy and retries cleanly once healthy", async () => {
    const fake = createFakeIndexedDb();
    fake.seed(LEGACY_INDEXED_DB_NAME, {
      [`${LEGACY_DESKTOP_STORAGE_NAMESPACE}:tanstack-query-cache`]: "saved-before-update",
    });
    fake.failNextWriteTx(INDEXED_DB_NAME);
    vi.stubGlobal("indexedDB", fake.factory);

    const store = createIndexedDbStore(DESKTOP_STORAGE_NAMESPACE);
    // Copy transaction aborts: read must still return the legacy value and
    // leave the legacy DB untouched with no partial commit in opendash-web-new.
    expect(await store.get("tanstack-query-cache")).toBe("saved-before-update");
    expect(fake.dbs.get(INDEXED_DB_NAME)?.stores.get("keyvalue")?.size ?? 0).toBe(0);
    expect(
      fake.dbs
        .get(LEGACY_INDEXED_DB_NAME)
        ?.stores.get("keyvalue")
        ?.get(`${LEGACY_DESKTOP_STORAGE_NAMESPACE}:tanstack-query-cache`)
    ).toBe("saved-before-update");

    // Next read retries migration and commits cleanly.
    expect(await store.get("tanstack-query-cache")).toBe("saved-before-update");
    expect(
      fake.dbs.get(INDEXED_DB_NAME)?.stores.get("keyvalue")?.get(`${DESKTOP_STORAGE_NAMESPACE}:tanstack-query-cache`)
    ).toBe("saved-before-update");
  });

  it("does not create an empty legacy database on fresh installs (with or without databases() API)", async () => {
    const fakeWithApi = createFakeIndexedDb({ includeDatabasesApi: true });
    vi.stubGlobal("indexedDB", fakeWithApi.factory);
    const store1 = createIndexedDbStore(WEB_STORAGE_NAMESPACE);
    expect(await store1.get("tanstack-query-cache")).toBeNull();
    expect(fakeWithApi.dbs.has(LEGACY_INDEXED_DB_NAME)).toBe(false);

    const fakeWithoutApi = createFakeIndexedDb({ includeDatabasesApi: false });
    vi.stubGlobal("indexedDB", fakeWithoutApi.factory);
    const store2 = createIndexedDbStore(WEB_STORAGE_NAMESPACE);
    expect(await store2.get("tanstack-query-cache")).toBeNull();
    expect(fakeWithoutApi.dbs.has(LEGACY_INDEXED_DB_NAME)).toBe(false);
  });

  it("does not resurrect removed or cleared entries from the preserved legacy DB", async () => {
    const fake = createFakeIndexedDb();
    fake.seed(LEGACY_INDEXED_DB_NAME, {
      [`${LEGACY_DESKTOP_STORAGE_NAMESPACE}:tanstack-query-cache`]: "old-session",
    });
    vi.stubGlobal("indexedDB", fake.factory);

    const store = createIndexedDbStore(DESKTOP_STORAGE_NAMESPACE);
    expect(await store.get("tanstack-query-cache")).toBe("old-session");

    await store.remove("tanstack-query-cache");
    expect(await store.get("tanstack-query-cache")).toBeNull();
    // Legacy DB still retains the key for downgrade.
    expect(
      fake.dbs
        .get(LEGACY_INDEXED_DB_NAME)
        ?.stores.get("keyvalue")
        ?.get(`${LEGACY_DESKTOP_STORAGE_NAMESPACE}:tanstack-query-cache`)
    ).toBe("old-session");

    await store.set("tanstack-query-cache", "new-session");
    await store.clear();
    expect(await store.get("tanstack-query-cache")).toBeNull();
  });
});
