// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import type { DaemonSetUpStep } from "./service.js";

/**
 * This computer's tool is bound to another server. The set-up stops and asks:
 * moving it signs it out there. `setUpDaemon({ switchServer: true })` does it.
 */
export class OtherServerError extends Error {
  constructor(
    readonly boundTo: string,
    readonly appCloudUrl: string
  ) {
    super(`Open Dash on this computer is signed in to ${boundTo}.`);
    this.name = "OtherServerError";
  }
}

export type SetupStatus = { kind: "running"; step: DaemonSetUpStep } | { kind: "failed"; error: unknown } | null;
let status: SetupStatus = null;
const listeners = new Set<() => void>();
export function getSetupStatus(): SetupStatus {
  return status;
}
export function subscribeSetupStatus(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
export function publishSetupStatus(next: SetupStatus): void {
  status = next;
  for (const listener of listeners) listener();
}
