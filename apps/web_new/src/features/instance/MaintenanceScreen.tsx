// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Full-screen maintenance state (parity/specs/workspace-settings.md §34,
// WSET-034). The instance-info read failed before the app could start;
// this replaces every route, including god-mode. The illustration swaps
// with the resolved color scheme, the message explains the container is
// likely still starting, and support is reachable without exposing any
// workspace chrome underneath.

import * as React from "react";

import { ApiError } from "@open-dash/api-client";

import { platform } from "../../core/platform/index.js";
import { useResolvedScheme } from "../../core/theme/index.js";
import { useDocumentHead } from "../../shared/shell/index.js";

export const MAINTENANCE_ARM_LIGHT = "/illustrations/maintenance-mode-light.svg";
export const MAINTENANCE_ARM_DARK = "/illustrations/maintenance-mode-dark.svg";
export const MAINTENANCE_HEADING = "We can't reach your Open Dash instance";
export const MAINTENANCE_SUPPORT_HREF = "mailto:support@airepublic.com";

/**
 * The server the desktop app could not connect to, when the startup read
 * failed without an HTTP response (proxy or VPN blocking the private
 * server). Undefined in browsers and for errors the server itself
 * returned, which keep the maintenance message.
 */
export function unreachableDesktopServer(error: unknown): string | undefined {
  if (platform.kind !== "desktop" || !platform.apiOrigin) return undefined;
  if (!(error instanceof ApiError)) return undefined;
  if (error.code !== "network" && error.code !== "timeout") return undefined;
  try {
    return new URL(platform.apiOrigin).host;
  } catch {
    return undefined;
  }
}

/** The artwork for a resolved scheme; custom schemes follow their dark half. */
export function maintenanceIllustration(dark: boolean): string {
  return dark ? MAINTENANCE_ARM_DARK : MAINTENANCE_ARM_LIGHT;
}

export function MaintenanceScreen({
  unreachableServer,
}: {
  unreachableServer?: string | undefined;
}): React.ReactElement {
  const { scheme, customDark } = useResolvedScheme();
  const dark = scheme === "dark" || scheme === "dark-contrast" || (scheme === "custom" && customDark);
  useDocumentHead({ title: "Open Dash - Maintenance", robots: "noindex, nofollow" });
  return (
    <main
      data-testid="instance-maintenance"
      className="flex min-h-screen flex-col items-center justify-center gap-(--space-6) bg-(--bg) px-(--space-6) py-(--space-12) text-center text-(--text)"
    >
      <img
        src={maintenanceIllustration(dark)}
        alt=""
        width={288}
        height={176}
        className="h-44 w-72"
        data-maintenance-illustration
      />
      <div className="flex max-w-lg flex-col items-center gap-(--space-3)">
        {unreachableServer ? (
          <>
            <h1 className="text-h2">Open Dash could not reach {unreachableServer}</h1>
            <p className="text-body text-(--text-muted)">
              The server did not respond. Check that you are connected to the network or VPN it is on, and that your
              system proxy settings allow connections to it, then try again.
            </p>
          </>
        ) : (
          <>
            <h1 className="text-h2">{MAINTENANCE_HEADING}</h1>
            <p className="text-body text-(--text-muted)">
              The services may not have finished starting. Check the container logs for errors; this page rechecks on
              its own while the instance is unavailable.
            </p>
          </>
        )}
      </div>
      {unreachableServer ? (
        <button
          type="button"
          onClick={() => globalThis.window.location.reload()}
          className="text-body rounded-(--radius-control) border border-(--border) px-(--space-4) py-(--space-2) hover:bg-(--subtle)"
        >
          Try again
        </button>
      ) : null}
      <a
        href={MAINTENANCE_SUPPORT_HREF}
        className="text-body rounded-(--radius-control) border border-(--border) px-(--space-4) py-(--space-2) hover:bg-(--subtle)"
      >
        Contact Support
      </a>
    </main>
  );
}
