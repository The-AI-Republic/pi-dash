// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Speech configuration for dictation controls (RUN-027, target per
// main#586). A composer offers dictation only when the account's speech
// endpoint is saved and the operator's switch is on, so the control has
// to know both; while the read is in flight or after it fails there is
// nothing to offer and the control stays hidden.

import { queryOptions, useQuery } from "@tanstack/react-query";
import { getSttConfig, type ApiClient } from "@open-dash/api-client";

import { getAppClient } from "../../core/api/client.js";

/**
 * Product switch for every dictation surface: the composer microphones,
 * their setup hints, and the voice section in assistant settings. Dictation
 * is not ready to ship, so the UI stays hidden until this flips back on;
 * the capture and config code underneath is kept intact.
 */
export const DICTATION_UI_ENABLED = false;

/** Cache key for the signed-in account's speech configuration. */
export const sttConfigKeys = {
  all: () => ["assistant", "stt-config"] as const,
};

export function sttConfigQueryOptions(client: ApiClient) {
  return queryOptions({
    queryKey: sttConfigKeys.all(),
    queryFn: () => getSttConfig(client),
    staleTime: 60_000,
    // The operator can flip the kill switch without a web rebuild. This is
    // the one read the composer and the settings page share, so a refocus
    // is how a tab that stayed open learns the switch moved (AGT-064).
    // Other reads keep the app-wide no-focus-refetch policy.
    refetchOnWindowFocus: "always",
  });
}

/**
 * Whether a dictation control should exist. The switch is carried by the
 * speech read, so an absent `enabled` means a server older than it, not a
 * server that turned it off: only an explicit off removes the control
 * (AGT-064). A saved key is required, so an empty setup never offers a
 * control that could only fail.
 */
export function dictationOffered(config: { enabled?: boolean | undefined; has_api_key: boolean } | undefined): boolean {
  if (config === undefined) return false;
  return config.enabled !== false && config.has_api_key;
}

/** The speech configuration, or undefined while it loads or after a failure. */
export function useDictationConfig(enabled = true) {
  return useQuery({ ...sttConfigQueryOptions(getAppClient()), enabled });
}
