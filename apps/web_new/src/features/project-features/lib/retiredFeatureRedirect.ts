// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Shared beforeLoad for the retired per-feature settings addresses. Route
// definitions (and so beforeLoad) ship in the initial chunk, so the five
// leaves share this one body instead of each inlining its own redirect
// (size gate).

import { redirect } from "@tanstack/react-router";

import { projectFeatureAnchor } from "./anchor.js";
import type { ProjectFeatureKey } from "./registry.js";

/** beforeLoad that forwards a retired feature leaf to its row on the Features page. */
export function retiredFeatureRedirect(key: ProjectFeatureKey) {
  return ({ params }: { params: { ws: string; projectId: string } }): never => {
    throw redirect({
      href: `/${params.ws}/settings/projects/${params.projectId}/features#${projectFeatureAnchor(key)}`,
    });
  };
}
