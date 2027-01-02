// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// App detail derivation: folds the manifest, the caller's installed
// apps and any cached catalog row into the state-driven app shape the
// card helpers already understand, picks the related-app search term,
// and filters the catalog answer down to apps sharing the first category
// or a tag.
import type { QueryClient } from "@tanstack/react-query";
import {
  isApiError,
  type OpenhubApp,
  type OpenhubAppManifest,
  type OpenhubMarketplacePage,
} from "@open-dash/api-client";

import { openhubKeys } from "../api/keys.js";
import { hasText, isAppInstalled } from "./cards.js";

/** First non-blank string among the candidates, or null. */
export function firstText(...values: Array<string | null | undefined>): string | null {
  for (const value of values) {
    if (typeof value === "string" && value.trim() !== "") return value;
  }
  return null;
}

/** Trimmed, non-blank strings from an optional list. */
function textList(values: readonly string[] | null | undefined): string[] {
  return (values ?? []).map((value) => value.trim()).filter((value) => value !== "");
}

export interface DetailAppSources {
  appId: string;
  manifest: OpenhubAppManifest;
  /** Rows from the caller's installed list once that read has answered. */
  installedItems: readonly OpenhubApp[] | undefined;
  /** A catalog row seen in the marketplace cache, when one is around. */
  catalogRow: OpenhubApp | undefined;
}

/**
 * The app shape the card helpers (actions, badge, icon) consume. Once
 * the installed list answers, it owns install state; before it lands
 * (or when it failed) the cached catalog row still says what the catalog
 * card knew.
 */
export function detailApp({ appId, manifest, installedItems, catalogRow }: DetailAppSources): OpenhubApp {
  const installedRow = installedItems === undefined ? undefined : installedItems.find((item) => item.appId === appId);
  const stateRow = installedItems !== undefined ? installedRow : catalogRow;
  const installed =
    installedRow !== undefined ||
    (installedItems === undefined && catalogRow !== undefined && isAppInstalled(catalogRow));
  const suggestedAction = stateRow?.suggestedAction ?? catalogRow?.suggestedAction ?? null;
  return {
    appId,
    slug: firstText(manifest.slug, stateRow?.slug, catalogRow?.slug) ?? appId,
    name: firstText(manifest.name, stateRow?.name, catalogRow?.name) ?? appId,
    description: firstText(manifest.description, stateRow?.description, catalogRow?.description) ?? null,
    authType: firstText(manifest.auth?.type, stateRow?.authType, catalogRow?.authType) ?? null,
    iconUrl: firstText(manifest.iconUrl, stateRow?.iconUrl, catalogRow?.iconUrl) ?? null,
    iconSvgFallback: stateRow?.iconSvgFallback ?? catalogRow?.iconSvgFallback ?? null,
    isInstalled: installed,
    suggestedAction,
  };
}

/** The first cached marketplace row carrying the app, if any. */
export function findCatalogApp(queryClient: QueryClient, workspaceSlug: string, appId: string): OpenhubApp | undefined {
  const pages = queryClient.getQueriesData<OpenhubMarketplacePage>({
    queryKey: openhubKeys.marketplace(workspaceSlug),
  });
  for (const [, page] of pages) {
    const hit = page?.items?.find((item) => item.appId === appId);
    if (hit !== undefined) return hit;
  }
  return undefined;
}

/** Search term for related apps: the first category, else the first tag. */
export function relatedSearchTerm(manifest: OpenhubAppManifest): string | null {
  const categories = textList(manifest.categories);
  if (categories[0] !== undefined) return categories[0];
  const tags = textList(manifest.tags);
  return tags[0] ?? null;
}

/**
 * Up to four catalog apps related to this one: same first category or a
 * shared tag, never the app itself. A row that carries no taxonomy can
 * only have arrived because the server answered the category/tag search,
 * so it counts as a match.
 */
export function filterRelatedApps(
  appId: string,
  manifest: OpenhubAppManifest,
  items: readonly OpenhubApp[]
): OpenhubApp[] {
  const firstCategory = textList(manifest.categories)[0] ?? null;
  const tags = new Set(textList(manifest.tags));
  return items
    .filter((item) => {
      if (item.appId === appId) return false;
      const rowCategories = textList(item.categories);
      const rowTags = textList(item.tags);
      if (rowCategories.length === 0 && rowTags.length === 0) return true;
      const sharesCategory = firstCategory !== null && rowCategories.includes(firstCategory);
      const sharesTag = rowTags.some((tag) => tags.has(tag));
      return sharesCategory || sharesTag;
    })
    .slice(0, 4);
}

/** Human marker for a tool's action type: read, write, or the raw type. */
export function toolActionLabel(actionType: string | null | undefined): string | null {
  if (!hasText(actionType)) return null;
  const trimmed = actionType.trim();
  const kind = trimmed.toLowerCase();
  if (kind.startsWith("read")) return "Read";
  if (kind.startsWith("write")) return "Write";
  return trimmed;
}

/** True when the manifest read answered 404 (unknown app). */
export function isManifestNotFound(error: unknown): boolean {
  return isApiError(error) && error.status === 404;
}
