// Copyright (c) Pi Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Retired cycles feature leaf: the single-switch pages merged into the
// one Features page, so this address forwards there with an anchor on
// the cycles row, keeping bookmarks and deep links working. Nothing
// renders here — the redirect fires before the page paints.

import { createFileRoute, redirect } from "@tanstack/react-router";

import { projectFeatureAnchor } from "../../../../../../../features/project-features/lib/registry.js";

export const Route = createFileRoute("/$ws/_gated/settings/projects/$projectId/features/cycles")({
  beforeLoad: ({ params }) => {
    throw redirect({
      href: `/${params.ws}/settings/projects/${params.projectId}/features#${projectFeatureAnchor("cycles")}`,
    });
  },
});
