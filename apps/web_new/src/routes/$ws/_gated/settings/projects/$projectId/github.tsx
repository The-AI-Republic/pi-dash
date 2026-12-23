// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Retired Repository tab address (NEWPIDASH-442): the Repository settings
// page is gone, so the old /github address forwards to the project's
// General settings page instead of returning a 404.

import { createFileRoute, redirect } from "@tanstack/react-router";

export const Route = createFileRoute("/$ws/_gated/settings/projects/$projectId/github")({
  beforeLoad: ({ params }) => {
    throw redirect({
      href: `/${params.ws}/settings/projects/${params.projectId}/`,
    });
  },
});
