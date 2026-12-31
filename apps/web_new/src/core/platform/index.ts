// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Build-time platform selection. The bundler (and vitest) resolve
// @pidash/platform-target to web.ts or tauri.ts, so the web bundle never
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
  DaemonPidashAgentRunner,
  DaemonPidashAgentSignInState,
  DaemonPidashAgentState,
  DaemonPidashAgentStatus,
  DaemonHello,
  DaemonLocalRunner,
  DeepLinkApi,
  LegacyPidashAgentRunner,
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
export { platform } from "@pidash/platform-target";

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
export { isSystemHandlerAddress, isWebAddress } from "./urls.js";
export { createIndexedDbStore, createLocalStorageStore, createMemoryStore, createPersistentStore } from "./storage.js";
