// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Prerender entry for the public marketing pages (CLOUD-005). The build
// script loads this module through Vite, renders each page to static
// markup with the real frame and sections, and injects the crawler head.
// It deliberately composes the page components directly (not through the
// router) so no session stores, query client or browser APIs are needed.
import * as React from "react";
import { renderToStaticMarkup } from "react-dom/server";

import { MarketingDocs } from "./components/MarketingDocs.js";
import { MarketingDownloads } from "./components/MarketingDownloads.js";
import { MarketingFrame } from "./components/MarketingFrame.js";
import { MarketingHome } from "./components/MarketingHome.js";
import { MarketingPricing } from "./components/MarketingPricing.js";
import { bakedPublicSiteOrigin } from "../../core/platform/publicSiteOrigin.js";
import { metaFor, type MarketingPageMeta } from "./content.js";

export interface PrerenderedPage {
  path: string;
  markup: string;
  meta: MarketingPageMeta;
  canonical: string;
}

/** The static pages the cloud build writes, in sitemap order plus root. */
export const PRERENDER_PATHS = ["/", "/home", "/docs", "/downloads", "/pricing"] as const;

function PageBody({ path }: { path: string }): React.ReactElement {
  if (path === "/home" || path === "/") return <MarketingHome />;
  if (path === "/docs") return <MarketingDocs />;
  if (path === "/downloads") return <MarketingDownloads />;
  if (path === "/pricing") return <MarketingPricing />;
  throw new Error(`No prerender body for ${path}`);
}

export function canonicalFor(path: string, origin: string = bakedPublicSiteOrigin()): string {
  // The signed-out root is a forward to the marketing home; its canonical
  // address is the home page (CLOUD-005 root scenario).
  return `${origin.replace(/\/+$/, "")}${path === "/" ? "/home" : path}`;
}

export function renderMarketingPage(path: string, origin: string = bakedPublicSiteOrigin()): PrerenderedPage {
  const meta = path === "/" ? metaFor("/home") : metaFor(path);
  return {
    path,
    meta,
    canonical: canonicalFor(path, origin),
    markup: renderToStaticMarkup(
      <MarketingFrame>
        <PageBody path={path} />
      </MarketingFrame>
    ),
  };
}

export function renderAllMarketingPages(origin: string = bakedPublicSiteOrigin()): PrerenderedPage[] {
  return PRERENDER_PATHS.map((path) => renderMarketingPage(path, origin));
}
