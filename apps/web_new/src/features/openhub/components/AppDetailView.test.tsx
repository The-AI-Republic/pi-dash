// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { Transport } from "@open-dash/api-client";
import * as React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

// Stand-in for the router Link/useRouter: navigation is TanStack's own
// tested behavior; these suites own the rendered detail content, the
// install/connect flows and the links' destinations.
vi.mock("@tanstack/react-router", () => ({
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
}));

vi.mock("../../../shared/shell/index.js", async (importOriginal) => {
  const original = await importOriginal<typeof import("../../../shared/shell/index.js")>();
  return { ...original, notifyError: vi.fn(), notifyInfo: vi.fn(), notifySuccess: vi.fn() };
});

import { notifyInfo, notifySuccess } from "../../../shared/shell/index.js";
import { createAppClient, resetAppClient } from "../../../core/api/client.js";
import { APPS_STALE_BODY, APPS_STALE_HEADING, APPS_UNAVAILABLE_HEADING } from "./AppsStatusGate.js";
import {
  APP_DETAIL_BACK_LABEL,
  APP_DETAIL_NO_TOOLS,
  APP_DETAIL_NOT_FOUND_TITLE,
  AppDetailView,
} from "./AppDetailView.js";

type Answer = { status: number; body: unknown };

interface Call {
  method: string;
  url: string;
}

interface DetailTransportOptions {
  status?: () => Answer;
  manifest?: (appId: string, call: number) => Answer | Promise<Answer>;
  installations?: (call: number) => Answer;
  marketplace?: (params: URLSearchParams, call: number) => Answer;
  install?: (appId: string) => Answer;
  uninstall?: (appId: string) => Answer;
  authStatus?: () => Answer;
  apiKey?: () => Answer;
}

function detailTransport(options: DetailTransportOptions = {}): { calls: Call[]; transport: Transport } {
  const calls: Call[] = [];
  let manifestCalls = 0;
  let installationCalls = 0;
  let marketCalls = 0;
  let statusCalls = 0;
  const transport: Transport = async (url, init) => {
    calls.push({ method: init.method, url });
    const parsed = new URL(url);
    const answer = (hit: Answer) => ({
      status: hit.status,
      url,
      headers: { get: () => null },
      text: async () => JSON.stringify(hit.body),
    });
    if (parsed.pathname === "/api/openhub/status/") {
      statusCalls += 1;
      return answer(
        options.status?.() ?? {
          status: 200,
          body: { connected: true, has_gateway_scopes: true, hub_url: "https://hub.test" },
        }
      );
    }
    const manifest = /^\/api\/openhub\/apps\/([^/]+)\/manifest\/$/.exec(parsed.pathname);
    if (manifest !== null) {
      manifestCalls += 1;
      const hit = (await options.manifest?.(decodeURIComponent(manifest[1] ?? ""), manifestCalls)) ?? {
        status: 200,
        body: FULL_MANIFEST,
      };
      return answer(hit);
    }
    if (parsed.pathname === "/api/openhub/apps/installations/") {
      installationCalls += 1;
      return answer(
        options.installations?.(installationCalls) ?? { status: 200, body: { items: [], nextCursor: null } }
      );
    }
    if (parsed.pathname === "/api/openhub/apps/marketplace/") {
      marketCalls += 1;
      return answer(
        options.marketplace?.(parsed.searchParams, marketCalls) ?? {
          status: 200,
          body: { items: [], nextCursor: null },
        }
      );
    }
    const install = /^\/api\/openhub\/apps\/([^/]+)\/install\/$/.exec(parsed.pathname);
    if (install !== null) {
      const hit =
        init.method === "POST"
          ? (options.install?.(install[1] ?? "") ?? { status: 200, body: { installed: true } })
          : (options.uninstall?.(install[1] ?? "") ?? { status: 200, body: { installed: false } });
      return answer(hit);
    }
    if (/^\/api\/openhub\/apps\/[^/]+\/auth\/status\/$/.test(parsed.pathname)) {
      return answer(options.authStatus?.() ?? { status: 200, body: { type: "none", status: "active" } });
    }
    if (/^\/api\/openhub\/apps\/[^/]+\/auth\/api-key\/$/.test(parsed.pathname)) {
      return answer(options.apiKey?.() ?? { status: 200, body: { connected: true } });
    }
    throw new Error(`unexpected request ${init.method} ${url}`);
  };
  return { calls, transport };
}

const FULL_MANIFEST = {
  name: "Notes Pro",
  slug: "notes",
  appId: "app-notes",
  description: "Write and search notes.",
  publisher: { name: "Notes Labs" },
  trust: { tier: "first_party", namespaceVerified: true },
  auth: {
    type: "oauth2",
    scopes: ["notes:read", "notes:write"],
    redirect: { uri: "http://localhost:18081/auth/callback" },
  },
  tools: [
    { name: "search_notes", actionType: "read", description: "Find notes by text.", inputSchema: { type: "object" } },
    { name: "create_note", actionType: "write", description: "Create a note." },
  ],
  categories: ["Productivity", "Notes"],
  tags: ["notes"],
  capabilities: ["tools"],
  permissions: [{ type: "network", risk: "low" }],
  version: "1.4.2",
  iconUrl: "https://cdn.example.com/notes.png",
  runtime: { endpoint: "http://localhost:18081/runtime", serverName: "notes-hub" },
};

function installedRow(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    appId: "app-notes",
    slug: "notes",
    name: "Notes Pro",
    authType: "oauth2",
    isInstalled: true,
    suggestedAction: "none",
    ...overrides,
  };
}

function renderDetail(transport: Transport, appId = "app-notes"): QueryClient {
  createAppClient("https://api.test", transport);
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queryClient}>
      <AppDetailView workspaceSlug="acme" appId={appId} />
    </QueryClientProvider>
  );
  return queryClient;
}

beforeEach(() => {
  vi.clearAllMocks();
  window.history.replaceState(null, "", "/");
});

afterEach(() => {
  resetAppClient();
});

describe("AppDetailView", () => {
  it("shows a loading state while the manifest is in flight", async () => {
    let resolveManifest!: (answer: Answer) => void;
    const { transport, calls } = detailTransport({
      manifest: () =>
        new Promise<Answer>((resolve) => {
          resolveManifest = resolve;
        }),
    });
    renderDetail(transport);
    expect(await screen.findByText("Loading app")).toBeInTheDocument();
    expect(calls.some((call) => call.url.endsWith("/manifest/"))).toBe(true);

    resolveManifest({ status: 200, body: FULL_MANIFEST });
    expect(await screen.findByRole("heading", { name: "Notes Pro", level: 1 })).toBeInTheDocument();
  });

  it("renders the detail header, description, tools and right column", async () => {
    const { transport } = detailTransport();
    renderDetail(transport);

    expect(await screen.findByRole("heading", { name: "Notes Pro", level: 1 })).toBeInTheDocument();
    const back = screen.getByRole("link", { name: APP_DETAIL_BACK_LABEL });
    expect(back).toHaveAttribute("href", "/acme/apps");
    expect(screen.getByText("By Notes Labs")).toBeInTheDocument();
    expect(screen.getByText("Write and search notes.")).toBeInTheDocument();

    const tools = screen.getByTestId("app-detail-tools");
    expect(within(tools).getAllByTestId("app-tool")).toHaveLength(2);
    expect(within(tools).getByText("search_notes")).toBeInTheDocument();
    expect(within(tools).getByText("Find notes by text.")).toBeInTheDocument();
    expect(within(tools).getByText("create_note")).toBeInTheDocument();
    expect(
      within(tools)
        .getAllByTestId("app-tool-action")
        .map((node) => node.textContent)
    ).toEqual(["Read", "Write"]);

    expect(screen.getByText("Developer")).toBeInTheDocument();
    expect(screen.getByTestId("app-detail-verified")).toHaveTextContent("Verified");
    expect(screen.getByText("OAuth")).toBeInTheDocument();
    expect(screen.getByTestId("app-detail-scopes")).toHaveTextContent("Scopes: notes:read, notes:write");
    expect(screen.getByTestId("app-detail-categories")).toHaveTextContent("Productivity, Notes");
    expect(screen.getByTestId("app-detail-permissions")).toHaveTextContent("network");
    expect(screen.getByTestId("app-detail-permissions")).toHaveTextContent("low");
    expect(screen.getByTestId("app-detail-version")).toHaveTextContent("1.4.2");

    // Internal gateway and redirect addresses never reach the page.
    const text = document.body.textContent ?? "";
    expect(text).not.toContain("localhost:18081");
    expect(text).not.toContain("/auth/callback");
    expect(text).not.toContain("notes-hub");
  });

  it("shows a short empty line when the manifest has no tools", async () => {
    const { transport } = detailTransport({
      manifest: () => ({ status: 200, body: { ...FULL_MANIFEST, tools: null, trust: { namespaceVerified: false } } }),
    });
    renderDetail(transport);

    expect(await screen.findByText(APP_DETAIL_NO_TOOLS)).toBeInTheDocument();
    expect(screen.queryByTestId("app-detail-tools")).not.toBeInTheDocument();
    expect(screen.queryByTestId("app-detail-verified")).not.toBeInTheDocument();
  });

  it("renders the retry panel for a failed manifest read and recovers on retry", async () => {
    const { transport, calls } = detailTransport({
      manifest: (_appId, call) =>
        call === 1
          ? { status: 500, body: { error: "openhub_error", detail: "Manifest blew up." } }
          : { status: 200, body: FULL_MANIFEST },
    });
    renderDetail(transport);

    expect(await screen.findByText("Manifest blew up.")).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: APPS_UNAVAILABLE_HEADING })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));

    expect(await screen.findByRole("heading", { name: "Notes Pro", level: 1 })).toBeInTheDocument();
    expect(calls.filter((call) => call.url.includes("/manifest/"))).toHaveLength(2);
  });

  it("renders App not found with a link back to the catalog on a manifest 404", async () => {
    const { transport } = detailTransport({
      manifest: () => ({ status: 404, body: { error: "not_found", detail: "App does not exist." } }),
    });
    renderDetail(transport);

    expect(await screen.findByRole("heading", { name: APP_DETAIL_NOT_FOUND_TITLE })).toBeInTheDocument();
    const back = screen.getByRole("link", { name: APP_DETAIL_BACK_LABEL });
    expect(back).toHaveAttribute("href", "/acme/apps");
    expect(screen.queryByRole("button", { name: "Retry" })).not.toBeInTheDocument();
  });

  it("shows the stale-session panel behind the shared gate", async () => {
    const { transport, calls } = detailTransport({
      status: () => ({
        status: 200,
        body: { connected: false, has_gateway_scopes: false, hub_url: "https://hub.test" },
      }),
    });
    renderDetail(transport);

    expect(await screen.findByText(APPS_STALE_BODY)).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: APPS_STALE_HEADING })).toBeInTheDocument();
    expect(calls.some((call) => call.url.includes("/manifest/"))).toBe(false);
  });

  it("shows the disconnected panel with the server detail behind the shared gate", async () => {
    const { transport } = detailTransport({
      status: () => ({
        status: 200,
        body: {
          connected: false,
          has_gateway_scopes: true,
          hub_url: "https://hub.test",
          detail: "Hub is down for maintenance.",
        },
      }),
    });
    renderDetail(transport);

    expect(await screen.findByText("Hub is down for maintenance.")).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: APPS_UNAVAILABLE_HEADING })).toBeInTheDocument();
  });

  it("searches the catalog by the first category and renders up to four related apps", async () => {
    const { transport, calls } = detailTransport({
      marketplace: (params) => {
        expect(params.get("q")).toBe("Productivity");
        return {
          status: 200,
          body: {
            items: [
              { appId: "app-notes", slug: "notes", name: "Notes Pro", categories: ["Productivity"] },
              { appId: "app-crm", slug: "crm", name: "CRM Thing", categories: ["Productivity", "CRM"] },
              { appId: "app-tag", slug: "tag", name: "Tag Mate", categories: ["CRM"], tags: ["notes"] },
              { appId: "app-other", slug: "other", name: "Unrelated", categories: ["CRM"], tags: ["sales"] },
              { appId: "app-more-1", slug: "m1", name: "More One", categories: ["Productivity"] },
              { appId: "app-more-2", slug: "m2", name: "More Two", categories: ["Productivity"] },
              { appId: "app-more-3", slug: "m3", name: "More Three", categories: ["Productivity"] },
            ],
            nextCursor: null,
          },
        };
      },
    });
    renderDetail(transport);

    const related = await screen.findByTestId("app-related-apps");
    expect(within(related).getByRole("heading", { name: "Related apps" })).toBeInTheDocument();
    const names = within(related)
      .getAllByTestId("app-card-name")
      .map((node) => node.textContent ?? "");
    expect(names).toEqual(["CRM Thing", "Tag Mate", "More One", "More Two"]);
    expect(names).not.toContain("Notes Pro");
    expect(names).not.toContain("Unrelated");
    expect(calls.some((call) => call.url.includes("/marketplace/"))).toBe(true);
  });

  it("hides related apps when the search comes back empty", async () => {
    const { transport } = detailTransport();
    renderDetail(transport);

    expect(await screen.findByRole("heading", { name: "Notes Pro", level: 1 })).toBeInTheDocument();
    await waitFor(() => expect(screen.queryByRole("button", { name: "Install" })).toBeInTheDocument());
    expect(screen.queryByTestId("app-related-apps")).not.toBeInTheDocument();
  });

  it("installs from the detail header and updates the detail state and catalog queries", async () => {
    let installed = false;
    const { transport, calls } = detailTransport({
      manifest: () => ({
        status: 200,
        body: { ...FULL_MANIFEST, auth: { type: "none" } },
      }),
      installations: () => ({
        status: 200,
        body: {
          items: installed ? [installedRow()] : [],
          nextCursor: null,
        },
      }),
      install: () => {
        installed = true;
        return { status: 200, body: { installed: true } };
      },
    });
    renderDetail(transport);

    const installButton = await screen.findByRole("button", { name: "Install" });
    expect(screen.queryByTestId("app-detail-state")).not.toBeInTheDocument();
    fireEvent.click(installButton);

    await waitFor(() => expect(notifySuccess).toHaveBeenCalledWith("Installed Notes Pro"));
    expect(await screen.findByTestId("app-detail-state")).toHaveTextContent("Installed");
    expect(await screen.findByRole("button", { name: "Uninstall" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Install" })).not.toBeInTheDocument();
    expect(calls.some((call) => call.method === "POST" && call.url.endsWith("/install/"))).toBe(true);
    // Installing refreshed the catalog search window as well as the detail reads.
    await waitFor(() => expect(calls.filter((call) => call.url.includes("/marketplace/")).length).toBeGreaterThan(1));
  });

  it("uninstalls from the detail header and falls back to Install", async () => {
    let installed = true;
    const { transport } = detailTransport({
      installations: () => ({
        status: 200,
        body: {
          items: installed ? [installedRow()] : [],
          nextCursor: null,
        },
      }),
      uninstall: () => {
        installed = false;
        return { status: 200, body: { installed: false } };
      },
    });
    renderDetail(transport);

    expect(await screen.findByTestId("app-detail-state")).toHaveTextContent("Installed");
    fireEvent.click(screen.getByRole("button", { name: "Uninstall" }));

    await waitFor(() => expect(notifyInfo).toHaveBeenCalledWith("Uninstalled Notes Pro"));
    expect(await screen.findByRole("button", { name: "Install" })).toBeInTheDocument();
    expect(screen.queryByTestId("app-detail-state")).not.toBeInTheDocument();
  });

  it("connects a key app through the credential dialog from the detail header", async () => {
    const { transport } = detailTransport({
      manifest: () => ({
        status: 200,
        body: { ...FULL_MANIFEST, auth: { type: "api_key" } },
      }),
      installations: () => ({
        status: 200,
        body: { items: [installedRow({ authType: "api_key", suggestedAction: "connect_auth" })], nextCursor: null },
      }),
      authStatus: () => ({
        status: 200,
        body: {
          type: "api_key",
          status: "needs_auth",
          manualSetup: {
            fields: [{ key: "api_key", label: "API key", type: "secret", placeholder: "sk-..." }],
          },
        },
      }),
    });
    renderDetail(transport);

    expect(await screen.findByTestId("app-detail-state")).toHaveTextContent("Needs connection");
    fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    const dialog = await screen.findByRole("dialog", { name: "Connect Notes Pro" });
    fireEvent.change(within(dialog).getByLabelText("API key"), { target: { value: "sk-abcd99" } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Connect" }));

    await waitFor(() => expect(notifySuccess).toHaveBeenCalledWith("Connected Notes Pro"));
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Connect Notes Pro" })).not.toBeInTheDocument());
  });
});
