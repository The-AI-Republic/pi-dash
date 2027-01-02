// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Backing stores for the Platform key/value surface. web.ts and tauri.ts
// pick a namespace; the query persistence layer only sees KeyValueStore.
//
// Migration seam (design §5 P6, D9): on first load, entries stored under the
// legacy Pi Dash database (`pidash-web-new`) or namespace (`pidash.web` /
// `pidash.desktop`) are copied into `opendash-web-new` / `opendash.*` before
// any write lands in the new store. The old database and keys are never
// deleted so a downgrade to an older desktop build still finds its data, and
// a failed or partial copy falls back to reading the legacy store directly.

import { INDEXED_DB_NAME, LEGACY_INDEXED_DB_NAME, legacyNamespaceFor, translateLegacyDbKey } from "./storageKeys.js";
import type { KeyValueStore } from "./types.js";

/** Ephemeral store. Used in tests and when no durable store is available. */
export function createMemoryStore(): KeyValueStore {
  const entries = new Map<string, string>();
  return {
    get: (key) => Promise.resolve(entries.get(key) ?? null),
    set: (key, value) => {
      entries.set(key, value);
      return Promise.resolve();
    },
    remove: (key) => {
      entries.delete(key);
      return Promise.resolve();
    },
    clear: () => {
      entries.clear();
      return Promise.resolve();
    },
  };
}

function namespacedKey(namespace: string, key: string): string {
  return `${namespace}:${key}`;
}

function domStorage(): Storage | undefined {
  if (typeof globalThis.window === "undefined") return undefined;
  try {
    const storage = globalThis.window.localStorage;
    const probe = "__opendash_probe__";
    storage.setItem(probe, "1");
    storage.removeItem(probe);
    return storage;
  } catch {
    return undefined;
  }
}

export interface LocalStorageStoreOptions {
  /** Legacy namespace to copy from on first load. Defaults via storageKeys seam. */
  legacyNamespace?: string | null;
}

/** Browser profile store with an in-memory fallback for private modes. */
export function createLocalStorageStore(namespace: string, options: LocalStorageStoreOptions = {}): KeyValueStore {
  const backing = domStorage();
  const memory = createMemoryStore();
  if (!backing) return memory;
  const legacyNamespace =
    options.legacyNamespace !== undefined ? options.legacyNamespace : legacyNamespaceFor(namespace);
  const migrationMarker = `__opendash_migrated__:${namespace}`;

  const migrateLegacy = (): boolean => {
    if (!legacyNamespace || legacyNamespace === namespace) return true;
    if (backing.getItem(migrationMarker) === "1") return true;
    const legacyPrefix = `${legacyNamespace}:`;
    const toCopy: Array<[string, string]> = [];
    for (let index = 0; index < backing.length; index += 1) {
      const found = backing.key(index);
      if (!found?.startsWith(legacyPrefix)) continue;
      const value = backing.getItem(found);
      if (value === null) continue;
      const targetKey = namespacedKey(namespace, found.slice(legacyPrefix.length));
      if (backing.getItem(targetKey) === null) {
        toCopy.push([targetKey, value]);
      }
    }
    for (const [targetKey, value] of toCopy) {
      backing.setItem(targetKey, value);
    }
    backing.setItem(migrationMarker, "1");
    return true;
  };

  return {
    get: (key) => {
      try {
        let migrated = false;
        try {
          migrated = migrateLegacy();
        } catch {
          migrated = false;
        }
        const current = backing.getItem(namespacedKey(namespace, key));
        if (current !== null) return Promise.resolve(current);
        if (!migrated && legacyNamespace) {
          return Promise.resolve(backing.getItem(namespacedKey(legacyNamespace, key)));
        }
        return Promise.resolve(null);
      } catch {
        return memory.get(key);
      }
    },
    set: (key, value) => {
      try {
        migrateLegacy();
        backing.setItem(namespacedKey(namespace, key), value);
        return Promise.resolve();
      } catch {
        return memory.set(key, value);
      }
    },
    remove: (key) => {
      try {
        try {
          migrateLegacy();
        } catch {
          // Proceed with removing the new key even if migration could not write.
        }
        backing.removeItem(namespacedKey(namespace, key));
        return Promise.resolve();
      } catch {
        return memory.remove(key);
      }
    },
    clear: () => {
      try {
        try {
          migrateLegacy();
        } catch {
          // Proceed with clearing the new namespace even if migration could not write.
        }
        const doomed: string[] = [];
        for (let index = 0; index < backing.length; index += 1) {
          const found = backing.key(index);
          if (found?.startsWith(`${namespace}:`)) doomed.push(found);
        }
        for (const found of doomed) backing.removeItem(found);
        return Promise.resolve();
      } catch {
        return memory.clear();
      }
    },
  };
}

const INDEXED_DB_STORE = "keyvalue";
const MIGRATION_MARKER_KEY = "__opendash_migrated_v1__";

function openDatabase(dbName: string): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const request = globalThis.indexedDB.open(dbName, 1);
    request.onupgradeneeded = () => {
      if (!request.result.objectStoreNames.contains(INDEXED_DB_STORE)) {
        request.result.createObjectStore(INDEXED_DB_STORE);
      }
    };
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error ?? new Error("IndexedDB open failed"));
  });
}

function openExistingDatabase(dbName: string): Promise<IDBDatabase | null> {
  return new Promise((resolve, reject) => {
    let createdFresh = false;
    const request = globalThis.indexedDB.open(dbName);
    request.onupgradeneeded = (event) => {
      // oldVersion === 0 means the legacy database did not exist. Abort the
      // upgrade so we do not create an empty legacy database on new installs.
      if (event.oldVersion === 0) {
        createdFresh = true;
        try {
          request.transaction?.abort();
        } catch {
          // Minimal mocks may omit transaction.abort(); handled in onsuccess.
        }
      }
    };
    request.onsuccess = () => {
      const db = request.result;
      if (createdFresh) {
        db.close();
        resolve(null);
        return;
      }
      resolve(db);
    };
    request.onerror = () => {
      if (createdFresh) {
        resolve(null);
        return;
      }
      reject(request.error ?? new Error("Legacy IndexedDB open failed"));
    };
  });
}

async function legacyDatabaseExists(dbName: string): Promise<boolean | "unknown"> {
  const factory = globalThis.indexedDB as IDBFactory & {
    databases?: () => Promise<Array<{ name?: string | null }>>;
  };
  if (typeof factory.databases !== "function") return "unknown";
  try {
    const dbs = await factory.databases();
    if (!Array.isArray(dbs)) return "unknown";
    return dbs.some((info) => info?.name === dbName);
  } catch {
    return "unknown";
  }
}

function readAllStoreEntries(db: IDBDatabase): Promise<Array<[IDBValidKey, unknown]>> {
  if (!db.objectStoreNames.contains(INDEXED_DB_STORE)) return Promise.resolve([]);
  return new Promise((resolve, reject) => {
    const entries: Array<[IDBValidKey, unknown]> = [];
    const tx = db.transaction(INDEXED_DB_STORE, "readonly");
    const store = tx.objectStore(INDEXED_DB_STORE);
    const cursorReq = store.openCursor();
    cursorReq.onsuccess = () => {
      const cursor = cursorReq.result;
      if (cursor) {
        entries.push([cursor.key, cursor.value]);
        cursor.continue();
      }
    };
    cursorReq.onerror = () => reject(cursorReq.error ?? new Error("IndexedDB cursor failed"));
    tx.oncomplete = () => resolve(entries);
    tx.onerror = () => reject(tx.error ?? new Error("IndexedDB read transaction failed"));
    tx.onabort = () => reject(tx.error ?? new Error("IndexedDB read transaction aborted"));
  });
}

function readSingleValue(db: IDBDatabase, key: string): Promise<unknown> {
  if (!db.objectStoreNames.contains(INDEXED_DB_STORE)) return Promise.resolve(undefined);
  return new Promise((resolve, reject) => {
    const tx = db.transaction(INDEXED_DB_STORE, "readonly");
    const req = tx.objectStore(INDEXED_DB_STORE).get(key);
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error ?? new Error("IndexedDB get failed"));
    tx.onerror = () => reject(tx.error ?? new Error("IndexedDB read transaction failed"));
    tx.onabort = () => reject(tx.error ?? new Error("IndexedDB read transaction aborted"));
  });
}

function commitLegacyEntries(
  targetDb: IDBDatabase,
  entries: ReadonlyArray<[IDBValidKey, unknown]>,
  namespace: string,
  legacyNamespace: string | null
): Promise<void> {
  return new Promise((resolve, reject) => {
    const tx = targetDb.transaction(INDEXED_DB_STORE, "readwrite");
    const store = tx.objectStore(INDEXED_DB_STORE);
    const markerReq = store.get(MIGRATION_MARKER_KEY);
    markerReq.onsuccess = () => {
      if (markerReq.result === "1") return;
      for (const [rawKey, value] of entries) {
        const targetKey =
          typeof rawKey === "string" ? translateLegacyDbKey(rawKey, legacyNamespace, namespace) : rawKey;
        const existingReq = store.get(targetKey);
        existingReq.onsuccess = () => {
          if (existingReq.result === undefined) {
            store.put(value, targetKey);
          }
        };
      }
      store.put("1", MIGRATION_MARKER_KEY);
    };
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error ?? new Error("IndexedDB migration transaction failed"));
    tx.onabort = () => reject(tx.error ?? new Error("IndexedDB migration transaction aborted"));
  });
}

function indexedDbAvailable(): boolean {
  return typeof globalThis.indexedDB !== "undefined";
}

export interface IndexedDbStoreOptions extends LocalStorageStoreOptions {
  /** Override target IndexedDB name (tests only). */
  dbName?: string;
  /** Override legacy IndexedDB name (tests only). */
  legacyDbName?: string | null;
}

/**
 * Larger-quota store for the query cache. Falls back to the profile store,
 * then memory, so callers never branch on availability.
 */
export function createIndexedDbStore(namespace: string, options: IndexedDbStoreOptions = {}): KeyValueStore {
  const legacyNamespace =
    options.legacyNamespace !== undefined ? options.legacyNamespace : legacyNamespaceFor(namespace);
  const dbName = options.dbName ?? INDEXED_DB_NAME;
  const legacyDbName = options.legacyDbName !== undefined ? options.legacyDbName : LEGACY_INDEXED_DB_NAME;
  const fallback = createLocalStorageStore(namespace, { legacyNamespace });
  if (!indexedDbAvailable()) return fallback;

  let database: Promise<IDBDatabase> | undefined;
  const db = (): Promise<IDBDatabase> => {
    if (!database) {
      database = openDatabase(dbName).catch((error) => {
        database = undefined;
        throw error;
      });
    }
    return database;
  };

  let migration: Promise<void> | undefined;
  const ensureMigrated = (): Promise<void> => {
    if (!migration) {
      migration = (async () => {
        const opened = await db();
        const alreadyMigrated = await readSingleValue(opened, MIGRATION_MARKER_KEY);
        if (alreadyMigrated === "1") return;
        let legacyEntries: Array<[IDBValidKey, unknown]> = [];
        if (legacyDbName && legacyDbName !== dbName) {
          const exists = await legacyDatabaseExists(legacyDbName);
          if (exists !== false) {
            const legacyDb = await openExistingDatabase(legacyDbName);
            if (legacyDb) {
              try {
                legacyEntries = await readAllStoreEntries(legacyDb);
              } finally {
                legacyDb.close();
              }
            }
          }
        }
        await commitLegacyEntries(opened, legacyEntries, namespace, legacyNamespace);
      })().catch((error) => {
        migration = undefined;
        throw error;
      });
    }
    return migration;
  };

  const readFromLegacyDb = async (key: string): Promise<string | null> => {
    if (!legacyDbName || legacyDbName === dbName) return null;
    const exists = await legacyDatabaseExists(legacyDbName);
    if (exists === false) return null;
    const legacyDb = await openExistingDatabase(legacyDbName);
    if (!legacyDb) return null;
    try {
      const legacyKey = legacyNamespace ? namespacedKey(legacyNamespace, key) : namespacedKey(namespace, key);
      const value = await readSingleValue(legacyDb, legacyKey);
      return typeof value === "string" ? value : null;
    } finally {
      legacyDb.close();
    }
  };

  const runRead = (key: string): Promise<string | null> =>
    db().then((opened) =>
      readSingleValue(opened, namespacedKey(namespace, key)).then((value) => (typeof value === "string" ? value : null))
    );

  const runWrite = (task: (store: IDBObjectStore) => void): Promise<void> =>
    db().then(
      (opened) =>
        new Promise<void>((resolve, reject) => {
          const tx = opened.transaction(INDEXED_DB_STORE, "readwrite");
          task(tx.objectStore(INDEXED_DB_STORE));
          tx.oncomplete = () => resolve();
          tx.onerror = () => reject(tx.error ?? new Error("IndexedDB write transaction failed"));
          tx.onabort = () => reject(tx.error ?? new Error("IndexedDB write transaction aborted"));
        })
    );

  const withFallback = <T>(task: () => Promise<T>, local: () => Promise<T>): Promise<T> => task().catch(() => local());

  return {
    get: (key) =>
      withFallback(
        async () => {
          try {
            await ensureMigrated();
            return await runRead(key);
          } catch (migrationError) {
            // Copy failed or could not be confirmed: try any existing new-DB
            // value first, then fall back to reading the legacy DB directly,
            // and finally let withFallback consult localStorage / memory.
            const directNew = await runRead(key).catch(() => null);
            if (directNew !== null) return directNew;
            const legacyValue = await readFromLegacyDb(key).catch(() => null);
            if (legacyValue !== null) return legacyValue;
            throw migrationError;
          }
        },
        () => fallback.get(key)
      ),
    set: (key, value) =>
      withFallback(
        async () => {
          // Only write to opendash-web-new after legacy copy is confirmed.
          await ensureMigrated();
          await runWrite((store) => {
            store.put(value, namespacedKey(namespace, key));
          });
        },
        () => fallback.set(key, value)
      ),
    remove: (key) =>
      withFallback(
        async () => {
          await ensureMigrated();
          await runWrite((store) => {
            store.delete(namespacedKey(namespace, key));
          });
        },
        () => fallback.remove(key)
      ),
    clear: async () => {
      try {
        await ensureMigrated();
        const opened = await db();
        const entries = await readAllStoreEntries(opened);
        const prefix = `${namespace}:`;
        const doomed = entries
          .map(([entryKey]) => entryKey)
          .filter((entryKey): entryKey is string => typeof entryKey === "string" && entryKey.startsWith(prefix));
        if (doomed.length > 0) {
          await runWrite((store) => {
            for (const entryKey of doomed) store.delete(entryKey);
          });
        }
      } catch {
        // Fall through to clearing the localStorage fallback.
      }
      await fallback.clear();
    },
  };
}

/**
 * Default durable store for a platform implementation: the larger-quota
 * store first, degrading silently to profile storage, then memory.
 */
export function createPersistentStore(namespace: string, options: IndexedDbStoreOptions = {}): KeyValueStore {
  return createIndexedDbStore(namespace, options);
}
