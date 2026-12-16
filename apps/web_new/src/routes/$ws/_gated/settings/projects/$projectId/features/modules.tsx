// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Retired modules feature leaf: the single-switch pages merged into the
// one Features page, so this address forwards there with an anchor on
// the modules row, keeping bookmarks and deep links working. Nothing
// renders here — the redirect fires before the page paints.

import { createFileRoute } from "@tanstack/react-router";

import { retiredFeatureRedirect } from "../../../../../../../features/project-features/lib/retiredFeatureRedirect.js";

export const Route = createFileRoute("/$ws/_gated/settings/projects/$projectId/features/modules")({
  beforeLoad: retiredFeatureRedirect("modules"),
});
