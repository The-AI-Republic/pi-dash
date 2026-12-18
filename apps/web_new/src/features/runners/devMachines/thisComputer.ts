// Copyright (c) Pi Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// "This computer" section presentation (PIDESKAPP-225). The status line is
// derived from what the daemon reports (`daemon_hello` /
// `daemon_engine_status`): the owner's pause wins, then the server's
// automatic pause (with its reason), then a signed-out or revoked sign-in
// or an engine that was never turned on. Only the last three offer the
// fix-it button. Unknown and unavailable engines show read-only, with no
// button — the section never invents a fix the daemon did not name.

import type { BadgeTone } from "@pidash/kit";

import type { DaemonPidashAgentStatus } from "../../../core/platform/index.js";
import { PIDASH_AGENT_AUTO_PAUSE_TEXT, PIDASH_AGENT_NAME } from "../../../shared/lib/runnerIdentity.js";

/** Which fix the section offers, if any. */
export type ThisComputerAction = "turn_on" | "reconnect";

/** The status line the section shows, with its tone and optional fix. */
export interface ThisComputerStatus {
  label: string;
  tone: BadgeTone;
  action: ThisComputerAction | null;
}

export const THIS_COMPUTER_TURN_ON_LABEL = "Turn on the Pi Dash Agent";
export const THIS_COMPUTER_RECONNECT_LABEL = "Reconnect the Pi Dash Agent";

/** The fix-it button label for an offered action. */
export function thisComputerActionLabel(action: ThisComputerAction): string {
  return action === "turn_on" ? THIS_COMPUTER_TURN_ON_LABEL : THIS_COMPUTER_RECONNECT_LABEL;
}

/**
 * The agent's state on this computer, in the user's words. `null` when the
 * daemon reported no engine detail (an older daemon), so the section shows
 * the folder without a status it cannot know.
 */
export function thisComputerStatus(detail: DaemonPidashAgentStatus | null | undefined): ThisComputerStatus | null {
  if (!detail) return null;
  if (detail.paused_by_owner === true) {
    return { label: `${PIDASH_AGENT_NAME} paused by you`, tone: "warning", action: null };
  }
  const autoReason = detail.auto_pause_reason ?? "";
  if (autoReason !== "") {
    return {
      label: `${PIDASH_AGENT_NAME} paused: ${PIDASH_AGENT_AUTO_PAUSE_TEXT[autoReason] ?? autoReason}`,
      tone: "warning",
      action: null,
    };
  }
  switch (detail.sign_in_state) {
    case "never":
      return { label: `${PIDASH_AGENT_NAME} never turned on`, tone: "neutral", action: "turn_on" };
    case "signed_out":
      return { label: `${PIDASH_AGENT_NAME} signed out`, tone: "neutral", action: "reconnect" };
    case "revoked":
      return { label: `${PIDASH_AGENT_NAME} sign-in revoked`, tone: "neutral", action: "reconnect" };
    default:
      break;
  }
  if (detail.state === "unavailable") {
    const reason = detail.reason_code ?? "";
    return {
      label: reason === "" ? `${PIDASH_AGENT_NAME} unavailable` : `${PIDASH_AGENT_NAME} unavailable: ${reason}`,
      tone: "neutral",
      action: null,
    };
  }
  return { label: `${PIDASH_AGENT_NAME} on`, tone: "success", action: null };
}
