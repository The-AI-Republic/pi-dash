// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Card derivation (written from parity/specs/cloud.md §6, CLOUD-028):
// the installed and unfinished markers from the marketplace payload
// alone, the state-driven actions, the letter-tile initial, and the
// self-hosted-graphic to proxy to tile icon chain.
import { appIconUrl, type OpenhubApp } from "@open-dash/api-client";

export type AppCardBadge = "installed" | "needs-connection" | null;

/**
 * A usable text field: the Hub sends null for an optional value it
 * doesn't have, and null, a missing key and "" all mean "nothing here".
 */
export function hasText(value: string | null | undefined): value is string {
  return typeof value === "string" && value !== "";
}

/** Installed from the payload alone — explicit flag or status, no extra fetch. */
export function isAppInstalled(app: OpenhubApp): boolean {
  return app.isInstalled === true || app.status === "installed";
}

/**
 * Installed but credentialless, exposing no tools at all: the
 * unfinished state comes from the service's own suggested action —
 * never derived locally — which names a connect leg.
 */
export function appNeedsConnection(app: OpenhubApp): boolean {
  return isAppInstalled(app) && typeof app.suggestedAction === "string" && app.suggestedAction.startsWith("connect");
}

/** The marker a card carries: unfinished wins over installed. */
export function appCardBadge(app: OpenhubApp): AppCardBadge {
  if (appNeedsConnection(app)) return "needs-connection";
  if (isAppInstalled(app)) return "installed";
  return null;
}

export type AppCardAction = "Install" | "Connect" | "Uninstall";

/**
 * Actions follow state: uninstalled cards offer installation,
 * unfinished ones connecting plus removal, connected ones removal
 * only.
 */
export function appCardActions(app: OpenhubApp): AppCardAction[] {
  if (!isAppInstalled(app)) return ["Install"];
  if (appNeedsConnection(app)) return ["Connect", "Uninstall"];
  return ["Uninstall"];
}

/**
 * How the app signs in, as the card's meta line names it: OAuth apps
 * send the user to the provider, key apps take credentials in the
 * dialog, keyless apps need nothing. Unknown kinds show nothing rather
 * than a guess.
 */
export function appAuthLabel(authType: string | null | undefined): string | null {
  if (!hasText(authType)) return null;
  const kind = authType.toLowerCase();
  if (kind.startsWith("oauth")) return "OAuth";
  if (kind.includes("key")) return "API key";
  if (kind === "pat") return "Access token";
  if (kind === "none") return "No sign-in";
  return null;
}

/** Letter-tile initial: the first letter of the name, uppercased. */
export function appLetter(name: string): string {
  const trimmed = name.trim();
  if (trimmed === "") return "?";
  return trimmed.slice(0, 1).toUpperCase();
}

/** Icon fallback stages: self-hosted graphic, proxy, letter tile. */
export type AppIconStage = "graphic" | "proxy" | "tile";

/** First stage: the self-hosted graphic, else the proxy, else the tile. */
export function firstIconStage(app: OpenhubApp): AppIconStage {
  if (hasText(app.iconSvgFallback)) return "graphic";
  if (hasText(app.iconUrl)) return "proxy";
  return "tile";
}

/**
 * Next stage after a load failure: a failed graphic falls to the proxy
 * when the row carries an external address, anything else lands on the
 * always-rendered tile.
 */
export function nextIconStage(app: OpenhubApp, failed: AppIconStage): AppIconStage {
  if (failed === "graphic" && hasText(app.iconUrl)) return "proxy";
  return "tile";
}

/**
 * Self-hosted graphic as an image source. Served as data, never parsed
 * as markup: an <img> cannot run the scripts an inline SVG could
 * carry.
 */
export function svgGraphicSource(svg: string): string {
  return `data:image/svg+xml,${encodeURIComponent(svg)}`;
}

/**
 * Image source for one stage, or null for the tile: the self-hosted
 * graphic first, then the proxied external address (never the raw
 * CDN URL).
 */
export function appIconSource(app: OpenhubApp, stage: AppIconStage, apiBase: string): string | null {
  if (stage === "graphic" && hasText(app.iconSvgFallback)) {
    return svgGraphicSource(app.iconSvgFallback);
  }
  if (stage === "proxy" && hasText(app.iconUrl)) {
    return appIconUrl(apiBase, app.iconUrl);
  }
  return null;
}

/**
 * Whether an icon's visible pixels are mostly dark — a black logo on a
 * transparent background, which vanishes on a dark theme. Takes RGBA
 * pixel data; only pixels that are mostly opaque count, and an icon
 * with almost no visible pixels is never called dark.
 */
export function isDarkIconPixels(data: ArrayLike<number>): boolean {
  let visible = 0;
  let luminance = 0;
  for (let i = 0; i + 3 < data.length; i += 4) {
    const alpha = data[i + 3] ?? 0;
    if (alpha < 128) continue;
    const r = data[i] ?? 0;
    const g = data[i + 1] ?? 0;
    const b = data[i + 2] ?? 0;
    luminance += (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255;
    visible += 1;
  }
  const total = data.length / 4;
  if (visible === 0 || visible < total * 0.02) return false;
  return luminance / visible < 0.25;
}

/** Side of the square an icon is sampled at for the dark check. */
const ICON_SAMPLE_SIZE = 24;

/**
 * Sample a loaded icon and tell whether it is a dark logo. Any failure
 * (no canvas, a cross-origin image that taints it) answers false: the
 * icon then simply renders as it is.
 */
export function isDarkIconImage(image: HTMLImageElement): boolean {
  try {
    const canvas = document.createElement("canvas");
    canvas.width = ICON_SAMPLE_SIZE;
    canvas.height = ICON_SAMPLE_SIZE;
    const context = canvas.getContext("2d", { willReadFrequently: true });
    if (context === null) return false;
    context.drawImage(image, 0, 0, ICON_SAMPLE_SIZE, ICON_SAMPLE_SIZE);
    return isDarkIconPixels(context.getImageData(0, 0, ICON_SAMPLE_SIZE, ICON_SAMPLE_SIZE).data);
  } catch {
    return false;
  }
}
