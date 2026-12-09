/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

// pi dash imports
import type { IFavorite } from "@pi-dash/types";
// components
import { getFavoriteItemIcon } from "@/components/workspace/sidebar/favorites/favorite-items/common";

export const useAdditionalFavoriteItemDetails = () => {
  const getAdditionalFavoriteItemDetails = (_workspaceSlug: string, favorite: IFavorite) => {
    const { entity_type: favoriteItemEntityType } = favorite;
    const favoriteItemName = favorite?.entity_data?.name || favorite?.name;

    let itemIcon;
    let itemTitle;

    switch (favoriteItemEntityType) {
      default:
        itemTitle = favoriteItemName;
        itemIcon = getFavoriteItemIcon(favoriteItemEntityType);
        break;
    }
    return { itemIcon, itemTitle };
  };

  return {
    getAdditionalFavoriteItemDetails,
  };
};
