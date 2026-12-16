// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Assistant layout route (parity/specs/agents.md §9/§11). Prefetches the
// conversation list the history dialog renders and mounts the page header
// (history button plus New chat) above the routed landing or conversation.
// The list read is tolerated: guests are refused server-side, and the
// dialog has to render that refusal with neither rows nor the placeholder
// (AGT-041).

import { createFileRoute } from "@tanstack/react-router";
import * as React from "react";

import { platform } from "../../../../core/platform/index.js";
import { AssistantLayout } from "../../../../features/assistant/components/AssistantLayout.js";

export const Route = createFileRoute("/$ws/_gated/assistant")({
  // NOTE (NEWFRONT-852, size gate): the threads read stays behind a
  // dynamic import so the assistant query modules never join the initial
  // bundle — this loader only runs on assistant navigation, after first
  // paint. The loader still resolves before render, as before.
  loader: async ({ context, params }) => {
    // On the desktop the page is the local chat, which reads no server
    // threads (NEWPIDASH-300); prefetching them would still be a wasted
    // server read on every navigation. The check is inline against the
    // platform seam (the same test as core/platform/local-chat.ts) because
    // this loader's module ships with the route tree: a dynamic import of
    // the predicate would cost more eager bytes than the check itself.
    if (platform.localChat !== undefined) return undefined;
    const { assistantThreadsQueryOptions } = await import("../../../../features/assistant/api/queries.js");
    return context.queryClient
      .ensureQueryData(assistantThreadsQueryOptions(context.apiClient, params.ws))
      .catch(() => undefined);
  },
  component: AssistantLayoutComponent,
});

function AssistantLayoutComponent(): React.ReactElement {
  const { ws } = Route.useParams();
  return <AssistantLayout key={ws} workspaceSlug={ws} />;
}
