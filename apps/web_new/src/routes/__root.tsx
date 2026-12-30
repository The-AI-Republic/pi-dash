// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Root route. Owns the app providers (Query + router context) so every
// screen reads data through loaders and feature hooks, the document shell
// defaults (product title, crawler directives, initial theme mark), and
// the illustrated not-found surface. Area epics add their subtrees under
// $ws/, god-mode/ and spaces/.

import type { ApiClient } from "@open-dash/api-client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createRootRouteWithContext, Outlet, useLocation } from "@tanstack/react-router";
import * as React from "react";

import { edition, isEditionProviderFreePath } from "../core/edition/index.js";
import { LanguageProvider } from "../core/i18n/LanguageProvider.js";
import { platform } from "../core/platform/index.js";
import { ThemeProvider } from "../core/theme/ThemeProvider.js";
import { RuntimeSignOutLifecycle } from "../features/runners/runtime/SignOutLifecycle.js";
import { NotFoundPage, markInitialColorScheme, notifyError, useDocumentHead } from "../shared/shell/index.js";

export interface RouterContext {
  queryClient: QueryClient;
  apiClient: ApiClient;
}

// Desktop-only sign-in sync (desktop_unified_signin): lazy so the web build,
// which has no agent runtime, never loads it into the initial chunk.
const AuthSyncSupervisor = React.lazy(() =>
  import("../features/runners/runtime/SyncSupervisor.js").then((module) => ({
    default: module.AuthSyncSupervisor,
  }))
);

function DesktopAuthSync() {
  if (!platform.agentRuntime) return null;
  return (
    <React.Suspense fallback={null}>
      <AuthSyncSupervisor />
    </React.Suspense>
  );
}

export const Route = createRootRouteWithContext<RouterContext>()({
  notFoundComponent: NotFoundPage,
  component: function RootComponent() {
    const context = Route.useRouteContext();
    useDocumentHead({ title: "Open Dash", robots: "index, nofollow", fallback: true });
    React.useEffect(() => {
      markInitialColorScheme();
    }, []);
    // Marketing pages are static content (CLOUD-005): they mount without
    // the authenticated provider stack, which also lets the prerender build
    // render them with no session or query state. Every other route keeps
    // the full stack.
    const { pathname } = useLocation();
    if (isEditionProviderFreePath(edition, pathname)) {
      return <Outlet />;
    }
    return (
      <QueryClientProvider client={context.queryClient}>
        <ThemeProvider notifyError={notifyError}>
          <LanguageProvider notifyError={notifyError}>
            <RuntimeSignOutLifecycle />
            <DesktopAuthSync />
            <Outlet />
          </LanguageProvider>
        </ThemeProvider>
      </QueryClientProvider>
    );
  },
});
