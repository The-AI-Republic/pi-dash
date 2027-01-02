// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Wording for the Pi Dash Agent's approvals and availability
// (NEWFRONT-553, RUN-033-035). Kept in one pure module so the prompt, the
// mode control and the contact entry all speak with the same voice.

import type { ChatApprovalKind } from "@open-dash/api-client";

import {
  BUILTIN_CHAT_ID,
  canonicalBuiltinRunnerId,
  isBuiltinChatId,
  LEGACY_BUILTIN_CHAT_ID,
  LEGACY_STORAGE_KEY_PREFIX,
  readStorageItem,
  storageKey,
  writeStorageItem,
} from "../../../core/platform/storageKeys.js";

/** The three modes, most cautious first. */
export const APPROVAL_MODES = ["ask", "workspace", "full_access"] as const;
export type ApprovalMode = (typeof APPROVAL_MODES)[number];

/** One mode's button label and the sentence behind its tooltip. */
export interface ApprovalModeCopy {
  label: string;
  help: string;
}

export const APPROVAL_MODE_COPY: Record<ApprovalMode, ApprovalModeCopy> = {
  ask: {
    label: "Ask every time",
    help: "Approve each command, edit and network call before it runs.",
  },
  workspace: {
    label: "Working copy",
    help: "Edits inside the working copy run freely; anything outside still asks.",
  },
  full_access: {
    label: "Full access",
    help: "Run everything without asking. Commands Open Dash Agent blocks stay blocked.",
  },
};

/** True for a value the mode control accepts. */
export function isApprovalMode(value: unknown): value is ApprovalMode {
  return typeof value === "string" && (APPROVAL_MODES as readonly string[]).includes(value);
}

/** Read a stored mode, falling back to full access for anything unfamiliar. */
export function readApprovalMode(value: string | null | undefined): ApprovalMode {
  return isApprovalMode(value) ? value : "full_access";
}

/** The storage key a runner's mode lives under. */
export const APPROVAL_MODE_KEY_PREFIX = storageKey("chat-approval-mode:");

export function approvalModeKey(runnerId: string): string {
  return `${APPROVAL_MODE_KEY_PREFIX}${canonicalBuiltinRunnerId(runnerId)}`;
}

function legacyApprovalModeKeys(runnerId: string): string[] {
  if (isBuiltinChatId(runnerId)) {
    return [
      `${APPROVAL_MODE_KEY_PREFIX}${LEGACY_BUILTIN_CHAT_ID}`,
      `${LEGACY_STORAGE_KEY_PREFIX}chat-approval-mode:${BUILTIN_CHAT_ID}`,
      `${LEGACY_STORAGE_KEY_PREFIX}chat-approval-mode:${LEGACY_BUILTIN_CHAT_ID}`,
    ];
  }
  return [`${LEGACY_STORAGE_KEY_PREFIX}chat-approval-mode:${runnerId}`];
}

/** The slice of Storage this module needs; injectable for tests. */
export type ApprovalModeStorage = Pick<Storage, "getItem" | "setItem"> | undefined;

/**
 * Read the mode a runner was last set to. Browsers refuse storage in
 * private or locked-down profiles, so an unreadable profile reads as the
 * engine's default instead of failing the page.
 */
export function storedApprovalMode(
  runnerId: string,
  storage: ApprovalModeStorage = globalThis.localStorage
): ApprovalMode {
  try {
    return readApprovalMode(readStorageItem(storage, approvalModeKey(runnerId), legacyApprovalModeKeys(runnerId)));
  } catch {
    return "full_access";
  }
}

/** Persist a runner's mode; a refused write leaves the in-memory choice in effect. */
export function rememberApprovalMode(
  runnerId: string,
  mode: ApprovalMode,
  storage: ApprovalModeStorage = globalThis.localStorage
): void {
  try {
    writeStorageItem(storage, approvalModeKey(runnerId), mode);
  } catch {
    /* storage can be unavailable; the in-memory value still applies */
  }
}

/** The activity sentence for one kind of approval request. */
export const APPROVAL_KIND_TEXT: Record<ChatApprovalKind, string> = {
  command_execution: "wants to run a command",
  file_change: "wants to change a file",
  network_access: "wants to reach the network",
  other: "wants your permission",
};

/** Read a kind string as the contract's vocabulary, anything else as other. */
export function approvalKindOf(kind: string): ChatApprovalKind {
  return kind === "command_execution" || kind === "file_change" || kind === "network_access" ? kind : "other";
}

/** One parked approval, as the prompt needs it. */
export interface PendingApproval {
  localApprovalId: string;
  kind: ChatApprovalKind;
  reason: string;
  payload: Record<string, unknown>;
  expiresAt: string | null;
}

function textOf(value: unknown): string | null {
  return typeof value === "string" && value !== "" ? value : null;
}

/**
 * The narrowest thing the request names, for the prompt's headline: a
 * command, then a path, then an address or host.
 */
export function approvalTarget(request: PendingApproval): string | null {
  const payload = request.payload;
  return (
    textOf(payload["command"]) ??
    textOf(payload["path"]) ??
    textOf(payload["url"]) ??
    textOf(payload["destination"]) ??
    textOf(payload["host"])
  );
}

/** Project a translated `chat_approval_request` frame onto the prompt's shape. */
export function pendingApprovalFromEvent(payload: Record<string, unknown>): PendingApproval | null {
  const localApprovalId = payload["local_approval_id"];
  if (typeof localApprovalId !== "string") return null;
  const rest: Record<string, unknown> = { ...payload };
  delete rest["local_approval_id"];
  delete rest["approval_kind"];
  delete rest["reason"];
  delete rest["expires_at"];
  return {
    localApprovalId,
    kind: approvalKindOf(typeof payload["approval_kind"] === "string" ? payload["approval_kind"] : ""),
    reason: typeof payload["reason"] === "string" ? payload["reason"] : "",
    payload: rest,
    expiresAt: typeof payload["expires_at"] === "string" ? payload["expires_at"] : null,
  };
}
