// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

export type OpenDashTarget = "web" | "desktop";

/** Build target for this bundle. Set at build time via PIDASH_TARGET. */
export const OPENDASH_TARGET: OpenDashTarget =
  typeof __OPENDASH_TARGET__ === "string" && __OPENDASH_TARGET__ === "desktop" ? "desktop" : "web";

/** Parse a raw PIDASH_TARGET value (env, CLI) into a build target. */
export function resolveOpenDashTarget(raw: string | undefined): OpenDashTarget {
  return raw === "desktop" ? "desktop" : "web";
}
