// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Workspace app detail route: thin mount with the same edition gate as
// the catalog route; a connected status seeds the detail view.
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import type { OpenhubAppManifest, OpenhubMarketplacePage } from "@open-dash/api-client";
import * as React from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("@tanstack/react-router", async (importOriginal) => {
  const original = await importOriginal<typeof import("@tanstack/react-router")>();
  return {
    ...original,
    Link: (props: {
      to: string;
      params?: Record<string, string>;
      children?: React.ReactNode;
      className?: string;
      ["data-testid"]?: string;
    }) => {
      let href = props.to;
      for (const [key, value] of Object.entries(props.params ?? {})) {
        href = href.replace(`$${key}`, encodeURIComponent(value));
      }
      return (
        <a href={href} className={props.className} data-testid={props["data-testid"]}>
          {props.children}
        </a>
      );
    },
    useRouter: () => null,
  };
});

import { createAppClient, resetAppClient } from "../../../../core/api/client.js";
import { edition } from "../../../../core/edition/index.js";
import { openhubKeys } from "../../../../features/openhub/index.js";
import { APP_DETAIL_BACK_LABEL } from "../../../../features/openhub/components/AppDetailView.js";
import { Route } from "./$appId.js";

function seedDetail(queryClient: QueryClient): void {
  queryClient.setQueryData(openhubKeys.status("acme"), {
    connected: true,
    has_gateway_scopes: true,
    hub_url: "https://hub.test",
  });
  queryClient.setQueryData(openhubKeys.manifest("acme", "app-notes"), {
    name: "Notes Pro",
    slug: "notes",
    appId: "app-notes",
    description: "Write and search notes.",
    publisher: { name: "Notes Labs" },
    auth: { type: "oauth2" },
    categories: ["Productivity"],
    version: "1.2.0",
  } as OpenhubAppManifest);
  queryClient.setQueryData(openhubKeys.installations("acme"), {
    items: [],
    nextCursor: null,
  } as OpenhubMarketplacePage);
  queryClient.setQueryData(openhubKeys.marketplacePage("acme", "Productivity", null), {
    items: [],
    nextCursor: null,
  } as OpenhubMarketplacePage);
}

afterEach(() => {
  delete edition.routes;
  resetAppClient();
  vi.restoreAllMocks();
});

describe("app detail route", () => {
  it("mounts the detail view for the workspace on cloud editions", () => {
    edition.routes = [{ path: "apps" }];
    vi.spyOn(Route, "useParams").mockReturnValue({ ws: "acme", appId: "app-notes" });
    createAppClient("https://api.test", () => new Promise<never>(() => {}));
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    seedDetail(queryClient);
    const Component = Route.options.component;
    if (!Component) throw new Error("app detail route has no component");
    render(
      <QueryClientProvider client={queryClient}>
        <Component />
      </QueryClientProvider>
    );
    expect(screen.getByRole("heading", { name: "Notes Pro", level: 1 })).toBeInTheDocument();
    expect(screen.getByRole("link", { name: APP_DETAIL_BACK_LABEL })).toHaveAttribute("href", "/acme/apps");
  });

  it("renders not-found without the edition route (OSS build)", () => {
    vi.spyOn(Route, "useParams").mockReturnValue({ ws: "acme", appId: "app-notes" });
    createAppClient("https://api.test", () => new Promise<never>(() => {}));
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const Component = Route.options.component;
    if (!Component) throw new Error("app detail route has no component");
    render(
      <QueryClientProvider client={queryClient}>
        <Component />
      </QueryClientProvider>
    );
    expect(screen.getByRole("heading", { name: "That page does not exist" })).toBeInTheDocument();
  });
});
