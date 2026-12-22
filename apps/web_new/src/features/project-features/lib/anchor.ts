// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Kept apart from the registry: the retired per-feature routes import it
// from their eager beforeLoad, and the registry must stay out of the
// initial chunk (size gate). The type import is erased at build.

import type { ProjectFeatureKey } from "./registry.js";

/**
 * Anchor id of one feature row on the merged Features page. The retired
 * per-feature addresses forward here with this fragment, so bookmarks and
 * deep links keep working.
 */
export function projectFeatureAnchor(key: ProjectFeatureKey): string {
  return `feature-${key}`;
}
