// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Storage-key seam for the Pi Dash -> Open Dash rename (design §5 P6, D9).
// Every new Open Dash storage name and its legacy Pi Dash counterpart live
// here so readers copy old -> new on load and keep reading the old name as
// a fallback until P6 step 3 (OPENDASH-503) drops the legacy constants.
// Old keys are never deleted on upgrade so a downgrade to an older desktop
// build still finds its data.

/** IndexedDB database for platform.storage (query cache). */
export const INDEXED_DB_NAME = "opendash-web-new";
export const LEGACY_INDEXED_DB_NAME = "pidash-web-new";

/** Storage namespaces for web and desktop persistent stores. */
export const WEB_STORAGE_NAMESPACE = "opendash.web";
export const LEGACY_WEB_STORAGE_NAMESPACE = "pidash.web";

export const DESKTOP_STORAGE_NAMESPACE = "opendash.desktop";
export const LEGACY_DESKTOP_STORAGE_NAMESPACE = "pidash.desktop";

/** Key prefix for web_new localStorage and sessionStorage entries. */
export const STORAGE_KEY_PREFIX = "opendash:";
export const LEGACY_STORAGE_KEY_PREFIX = "pidash:";

/** Route and storage id of the bundled desktop Open Dash Agent. */
export const BUILTIN_CHAT_ID = "opendash-builtin";
export const LEGACY_BUILTIN_CHAT_ID = "pidash-builtin";

/** Native Tauri event carrying CLI install and setup log lines. */
export const CLI_INSTALL_LOG_EVENT = "opendash-install-log";
export const LEGACY_CLI_INSTALL_LOG_EVENT = "pidash-install-log";

const CLEARED_MARKER_PREFIX = "__opendash_cleared__:";

/** Build an Open Dash namespaced storage key (`opendash:<suffix>`). */
export function storageKey(suffix: string): string {
  return `${STORAGE_KEY_PREFIX}${suffix}`;
}

/** Legacy `pidash:*` counterpart for an `opendash:*` key, or null for any other key. */
export function legacyStorageKey(key: string): string | null {
  if (!key.startsWith(STORAGE_KEY_PREFIX)) return null;
  return `${LEGACY_STORAGE_KEY_PREFIX}${key.slice(STORAGE_KEY_PREFIX.length)}`;
}

/** Legacy persistent-store namespace for a known Open Dash namespace, or null. */
export function legacyNamespaceFor(namespace: string): string | null {
  if (namespace === WEB_STORAGE_NAMESPACE) return LEGACY_WEB_STORAGE_NAMESPACE;
  if (namespace === DESKTOP_STORAGE_NAMESPACE) return LEGACY_DESKTOP_STORAGE_NAMESPACE;
  return null;
}

/** Translate a legacy IndexedDB key (`pidash.web:*` / `pidash.desktop:*`) to its Open Dash name. */
export function translateLegacyDbKey(
  rawKey: string,
  extraLegacyNamespace?: string | null,
  targetNamespace?: string
): string {
  const webPrefix = `${LEGACY_WEB_STORAGE_NAMESPACE}:`;
  if (rawKey.startsWith(webPrefix)) {
    return `${WEB_STORAGE_NAMESPACE}:${rawKey.slice(webPrefix.length)}`;
  }
  const desktopPrefix = `${LEGACY_DESKTOP_STORAGE_NAMESPACE}:`;
  if (rawKey.startsWith(desktopPrefix)) {
    return `${DESKTOP_STORAGE_NAMESPACE}:${rawKey.slice(desktopPrefix.length)}`;
  }
  if (extraLegacyNamespace && targetNamespace) {
    const extraPrefix = `${extraLegacyNamespace}:`;
    if (rawKey.startsWith(extraPrefix)) {
      return `${targetNamespace}:${rawKey.slice(extraPrefix.length)}`;
    }
  }
  return rawKey;
}

/** True for either the current or legacy built-in desktop agent id. */
export function isBuiltinChatId(runnerId: string | null | undefined): boolean {
  return runnerId === BUILTIN_CHAT_ID || runnerId === LEGACY_BUILTIN_CHAT_ID;
}

/** Map the legacy built-in agent id onto the Open Dash id; leave all other ids untouched. */
export function canonicalBuiltinRunnerId(runnerId: string): string {
  return isBuiltinChatId(runnerId) ? BUILTIN_CHAT_ID : runnerId;
}

/** Minimal synchronous storage surface needed by read/copy/remove helpers. */
export interface SeamStorage {
  getItem: (key: string) => string | null;
  setItem?: ((key: string, value: string) => void) | undefined;
  removeItem?: ((key: string) => void) | undefined;
}

function candidateLegacyKeys(key: string, legacyKeys?: readonly string[]): readonly string[] {
  if (legacyKeys !== undefined) return legacyKeys;
  const derived = legacyStorageKey(key);
  return derived === null ? [] : [derived];
}

/**
 * Read a storage item under `key`. When missing (and not explicitly cleared),
 * fall back to its legacy key(s), copying old -> new while leaving the old
 * key intact so downgrades still find their data.
 */
export function readStorageItem(
  storage: SeamStorage | null | undefined,
  key: string,
  legacyKeys?: readonly string[]
): string | null {
  if (!storage) return null;
  const current = storage.getItem(key);
  if (current !== null) return current;
  const candidates = candidateLegacyKeys(key, legacyKeys);
  if (candidates.length === 0) return null;
  if (storage.getItem(`${CLEARED_MARKER_PREFIX}${key}`) === "1") return null;
  for (const legacyKey of candidates) {
    const legacyValue = storage.getItem(legacyKey);
    if (legacyValue !== null) {
      try {
        storage.setItem?.(key, legacyValue);
      } catch {
        // Read-only or full storage still serves the legacy value as fallback.
      }
      return legacyValue;
    }
  }
  return null;
}

/**
 * Write a storage item under `key` and drop any cleared marker so later reads
 * resolve the newly written value.
 */
export function writeStorageItem(storage: SeamStorage | null | undefined, key: string, value: string): void {
  if (!storage) return;
  storage.setItem?.(key, value);
  try {
    const marker = `${CLEARED_MARKER_PREFIX}${key}`;
    if (storage.getItem(marker) !== null) {
      storage.removeItem?.(marker);
    }
  } catch {
    // Best-effort cleanup of the cleared marker.
  }
}

/**
 * Remove `key`. If a legacy counterpart still exists, leave it untouched for
 * downgrades and record a cleared marker so later reads do not resurrect it.
 */
export function removeStorageItem(
  storage: SeamStorage | null | undefined,
  key: string,
  legacyKeys?: readonly string[]
): void {
  if (!storage) return;
  storage.removeItem?.(key);
  const candidates = candidateLegacyKeys(key, legacyKeys);
  if (candidates.length === 0) return;
  try {
    if (candidates.some((legacyKey) => storage.getItem(legacyKey) !== null)) {
      storage.setItem?.(`${CLEARED_MARKER_PREFIX}${key}`, "1");
    }
  } catch {
    // Best-effort marker write; removal already succeeded.
  }
}

/**
 * Remove both `key` and its legacy counterpart(s). Reserved for ephemeral
 * tab-scoped sessionStorage markers that never survive a downgrade.
 */
export function clearEphemeralStorageItem(
  storage: Pick<Storage, "removeItem"> | null | undefined,
  key: string,
  legacyKeys?: readonly string[]
): void {
  if (!storage) return;
  storage.removeItem(key);
  for (const legacyKey of candidateLegacyKeys(key, legacyKeys)) {
    storage.removeItem(legacyKey);
  }
}
