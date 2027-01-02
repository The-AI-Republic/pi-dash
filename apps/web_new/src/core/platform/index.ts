// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Build-time platform selection. The bundler (and vitest) resolve
// @open-dash/platform-target to web.ts or tauri.ts, so the web bundle never
// contains desktop code. Features import { platform } from here and never
// branch on the target themselves.

export type {
  AboutApi,
  AboutInfo,
  AgentAppIdentity,
  AgentRuntimeApi,
  AuthSyncEvent,
  AuthSyncRecord,
  BundledNotice,
  DesktopNotices,
  CliInstallProgress,
  CliSetupApi,
  CliStatus,
  DaemonAuthEvent,
  DaemonAuthState,
  DaemonCliInfo,
  DaemonDiscovery,
  DaemonOpenDashAgentRunner,
  DaemonOpenDashAgentSignInState,
  DaemonOpenDashAgentState,
  DaemonOpenDashAgentStatus,
  DaemonHello,
  DaemonLocalRunner,
  DeepLinkApi,
  LegacyOpenDashAgentRunner,
  LegacyFolderNotice,
  LegacyTree,
  NoticesView,
  PodMemberNotice,
  EventStream,
  FetchInit,
  KeyValueStore,
  LocalChatApi,
  LocalChatDecision,
  LocalChatEventRecord,
  LocalChatFrame,
  LocalChatNewSession,
  LocalChatSessionRecord,
  MenuApi,
  MenuCommand,
  PendingUpdate,
  Platform,
  PlatformFetch,
  SessionTeardownApi,
  ShellSignInApi,
  StreamInit,
  StreamMessage,
  TitleBarApi,
  Unsubscribe,
  UpdaterApi,
} from "./types.js";
export { platform } from "@open-dash/platform-target";

export {
  bakedHostedOrigin,
  desktopShareUrl,
  HOSTED_ORIGIN_REQUIRED,
  HOSTED_ORIGIN_SCHEME,
  pageOrigin,
  parseHostedOrigin,
  resolveShareUrl,
  webShareUrl,
} from "./shareUrl.js";
export { toApiTransport } from "./transport.js";
export { isWebAddress } from "./urls.js";
export { createIndexedDbStore, createLocalStorageStore, createMemoryStore, createPersistentStore } from "./storage.js";
export {
  BUILTIN_CHAT_ID,
  canonicalBuiltinRunnerId,
  clearEphemeralStorageItem,
  CLI_INSTALL_LOG_EVENT,
  DESKTOP_STORAGE_NAMESPACE,
  INDEXED_DB_NAME,
  isBuiltinChatId,
  LEGACY_BUILTIN_CHAT_ID,
  LEGACY_CLI_INSTALL_LOG_EVENT,
  LEGACY_DESKTOP_STORAGE_NAMESPACE,
  LEGACY_INDEXED_DB_NAME,
  LEGACY_STORAGE_KEY_PREFIX,
  LEGACY_WEB_STORAGE_NAMESPACE,
  legacyNamespaceFor,
  legacyStorageKey,
  readStorageItem,
  removeStorageItem,
  STORAGE_KEY_PREFIX,
  storageKey,
  translateLegacyDbKey,
  WEB_STORAGE_NAMESPACE,
  writeStorageItem,
} from "./storageKeys.js";
export type { SeamStorage } from "./storageKeys.js";
