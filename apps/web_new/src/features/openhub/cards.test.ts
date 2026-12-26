// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import type { OpenhubApp } from "@open-dash/api-client";
import { describe, expect, it } from "vitest";

import {
  appAuthLabel,
  appCardActions,
  appCardBadge,
  appIconSource,
  appLetter,
  appNeedsConnection,
  firstIconStage,
  isAppInstalled,
  isDarkIconPixels,
  nextIconStage,
  svgGraphicSource,
} from "./lib/cards.js";

function card(overrides: Partial<OpenhubApp> = {}): OpenhubApp {
  return { appId: "app-fresh", slug: "fresh", name: "Fresh App", ...overrides };
}

describe("isAppInstalled / appNeedsConnection / appCardBadge", () => {
  it("reads installed from the flag or the status, unfinished from the suggested action (CLOUD-028)", () => {
    const fresh = card();
    expect(isAppInstalled(fresh)).toBe(false);
    expect(appNeedsConnection(fresh)).toBe(false);
    expect(appCardBadge(fresh)).toBeNull();

    const pending = card({ isInstalled: true, suggestedAction: "connect_auth" });
    expect(isAppInstalled(pending)).toBe(true);
    expect(appNeedsConnection(pending)).toBe(true);
    expect(appCardBadge(pending)).toBe("needs-connection");

    const ready = card({ isInstalled: true, suggestedAction: "none" });
    expect(isAppInstalled(ready)).toBe(true);
    expect(appNeedsConnection(ready)).toBe(false);
    expect(appCardBadge(ready)).toBe("installed");

    expect(appCardBadge(card({ status: "installed", suggestedAction: "none" }))).toBe("installed");
    expect(appCardBadge(card({ isInstalled: true, suggestedAction: "connect_oauth" }))).toBe("needs-connection");
    expect(appCardBadge(card({ isInstalled: true }))).toBe("installed");
    expect(appCardBadge(card({ suggestedAction: "connect_auth" }))).toBeNull();
  });
});

describe("appCardActions", () => {
  it("offers Install, Connect+Uninstall, or Uninstall by state (CLOUD-028)", () => {
    expect(appCardActions(card())).toEqual(["Install"]);
    expect(appCardActions(card({ isInstalled: true, suggestedAction: "connect_auth" }))).toEqual([
      "Connect",
      "Uninstall",
    ]);
    expect(appCardActions(card({ isInstalled: true, suggestedAction: "none" }))).toEqual(["Uninstall"]);
    expect(appCardActions(card({ status: "installed" }))).toEqual(["Uninstall"]);
  });
});

describe("appLetter", () => {
  it("tiles the first letter of the name (CLOUD-028)", () => {
    expect(appLetter("Fresh App")).toBe("F");
    expect(appLetter("  padded")).toBe("P");
    expect(appLetter("lower")).toBe("L");
    expect(appLetter("")).toBe("?");
    expect(appLetter("   ")).toBe("?");
  });
});

describe("firstIconStage / nextIconStage", () => {
  const svg = '<svg xmlns="http://www.w3.org/2000/svg"></svg>';

  it("prefers the graphic, then the proxy, then the tile (CLOUD-028)", () => {
    expect(firstIconStage(card({ iconSvgFallback: svg, iconUrl: "https://cdn.example.com/ignored.png" }))).toBe(
      "graphic"
    );
    expect(firstIconStage(card({ iconUrl: "https://cdn.example.com/icon.png" }))).toBe("proxy");
    expect(firstIconStage(card())).toBe("tile");
    expect(firstIconStage(card({ iconSvgFallback: "", iconUrl: "" }))).toBe("tile");
    expect(firstIconStage(card({ iconSvgFallback: null, iconUrl: null }))).toBe("tile");
    expect(firstIconStage(card({ iconSvgFallback: null, iconUrl: "https://cdn.example.com/icon.png" }))).toBe("proxy");
    expect(firstIconStage(card({ iconSvgFallback: "", iconUrl: "https://cdn.example.com/icon.png" }))).toBe("proxy");
  });

  it("falls from the graphic to the proxy, then lands on the tile (CLOUD-028)", () => {
    const both = card({ iconSvgFallback: svg, iconUrl: "https://cdn.example.com/icon.png" });
    expect(nextIconStage(both, "graphic")).toBe("proxy");
    expect(nextIconStage(both, "proxy")).toBe("tile");
    expect(nextIconStage(card({ iconSvgFallback: svg }), "graphic")).toBe("tile");
    expect(nextIconStage(card({ iconSvgFallback: svg, iconUrl: "" }), "graphic")).toBe("tile");
    expect(nextIconStage(card({ iconSvgFallback: svg, iconUrl: null }), "graphic")).toBe("tile");
    expect(nextIconStage(card(), "tile")).toBe("tile");
  });
});

describe("svgGraphicSource / appIconSource", () => {
  const svg = '<svg xmlns="http://www.w3.org/2000/svg"><rect width="32" height="32"/></svg>';

  it("serves the self-hosted graphic as script-free data (CLOUD-028)", () => {
    const source = svgGraphicSource(svg);
    expect(source.startsWith("data:image/svg+xml,")).toBe(true);
    expect(decodeURIComponent(source.slice("data:image/svg+xml,".length))).toBe(svg);
  });

  it("resolves each stage to its source, proxying external addresses (CLOUD-028)", () => {
    const app = card({ iconSvgFallback: svg, iconUrl: "https://cdn.example.com/icon.png" });
    expect(appIconSource(app, "graphic", "https://api.test")).toBe(svgGraphicSource(svg));
    expect(appIconSource(app, "proxy", "https://api.test")).toBe(
      "https://api.test/api/openhub/apps/icon/?url=https%3A%2F%2Fcdn.example.com%2Ficon.png"
    );
    expect(appIconSource(app, "tile", "https://api.test")).toBeNull();
    expect(appIconSource(card(), "graphic", "https://api.test")).toBeNull();
    expect(appIconSource(card(), "proxy", "https://api.test")).toBeNull();
    expect(appIconSource(card({ iconSvgFallback: "" }), "graphic", "https://api.test")).toBeNull();
    expect(appIconSource(card({ iconUrl: "" }), "proxy", "https://api.test")).toBeNull();
    expect(appIconSource(card({ iconSvgFallback: null }), "graphic", "https://api.test")).toBeNull();
    expect(appIconSource(card({ iconUrl: null }), "proxy", "https://api.test")).toBeNull();
  });
});

describe("appAuthLabel", () => {
  it("names the sign-in kinds the Hub sends and nothing else", () => {
    expect(appAuthLabel("oauth2")).toBe("OAuth");
    expect(appAuthLabel("api_key")).toBe("API key");
    expect(appAuthLabel("pat")).toBe("Access token");
    expect(appAuthLabel("none")).toBe("No sign-in");
    expect(appAuthLabel("something_new")).toBeNull();
    expect(appAuthLabel("")).toBeNull();
    expect(appAuthLabel(null)).toBeNull();
    expect(appAuthLabel(undefined)).toBeNull();
  });
});

describe("isDarkIconPixels", () => {
  const pixels = (...rgba: number[][]): number[] => rgba.flat();
  it("calls a black logo on a transparent background dark", () => {
    expect(isDarkIconPixels(pixels([0, 0, 0, 255], [20, 20, 20, 255], [0, 0, 0, 0]))).toBe(true);
  });
  it("leaves light, coloured and invisible icons alone", () => {
    expect(isDarkIconPixels(pixels([255, 255, 255, 255], [240, 240, 240, 255]))).toBe(false);
    expect(isDarkIconPixels(pixels([255, 80, 0, 255], [0, 120, 255, 255]))).toBe(false);
    expect(isDarkIconPixels(pixels([0, 0, 0, 0], [0, 0, 0, 40]))).toBe(false);
    expect(isDarkIconPixels([])).toBe(false);
  });
});
