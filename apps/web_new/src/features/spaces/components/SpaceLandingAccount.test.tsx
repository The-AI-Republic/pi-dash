// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { createClient, type Transport } from "@open-dash/api-client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import * as React from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

const runtime = vi.hoisted(() => ({ client: null as unknown, queryClient: null as unknown }));
vi.mock("../api/client.js", () => ({ spaceRuntime: runtime }));

const embed = vi.hoisted(() => ({ framed: false }));
vi.mock("../lib/spaceEmbed.js", () => ({ useSpaceEmbedded: () => embed.framed }));

import type { SpaceLandingSearch } from "../lib/returnPath.js";

import { SpaceLandingAccount } from "./SpaceLandingAccount.js";

const ME = {
  id: "11111111-1111-4111-8111-111111111111",
  email: "ada@example.test",
  username: "ada",
  first_name: "Ada",
  last_name: "Lovelace",
  display_name: "Ada",
  avatar: "",
  avatar_url: null,
  cover_image: null,
  cover_image_url: null,
  date_joined: "2026-01-01T00:00:00Z",
  user_timezone: "UTC",
  is_active: true,
  is_bot: false,
  is_email_verified: true,
  is_password_autoset: false,
  last_login_medium: "password",
  last_login_time: null,
};

function reply(status: number, body: unknown): Awaited<ReturnType<Transport>> {
  return {
    status,
    url: "",
    headers: { get: () => "application/json" },
    text: () => Promise.resolve(JSON.stringify(body)),
  };
}

function renderAccount(
  viewer: () => Awaited<ReturnType<Transport>> | Promise<never>,
  search: SpaceLandingSearch = {}
): void {
  const transport: Transport = async (url) => {
    if (url.includes("/api/users/me/")) return viewer();
    if (url.includes("/auth/get-csrf-token/")) return reply(200, { csrf_token: "tok-landing" });
    throw new Error(`unexpected request ${url}`);
  };
  runtime.client = createClient({ baseUrl: "https://api.test", transport });
  runtime.queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={runtime.queryClient as QueryClient}>
      <SpaceLandingAccount search={search} />
    </QueryClientProvider>
  );
}

afterEach(() => {
  embed.framed = false;
  vi.restoreAllMocks();
});

describe("SpaceLandingAccount", () => {
  it("renders nothing inside an embedding frame", () => {
    embed.framed = true;
    renderAccount(() => reply(200, ME));
    expect(screen.queryByTestId("space-account-trigger")).not.toBeInTheDocument();
  });

  it("renders nothing while identity loads", () => {
    renderAccount(() => new Promise<never>(() => undefined));
    expect(screen.queryByTestId("space-account-trigger")).not.toBeInTheDocument();
  });

  it("renders nothing for anonymous visitors once identity settles", async () => {
    renderAccount(() => reply(401, { detail: "anonymous" }));
    await waitFor(() => {
      const cached = (runtime.queryClient as QueryClient).getQueryCache().findAll();
      expect(cached.some((entry) => entry.state.status === "success")).toBe(true);
    });
    expect(screen.queryByTestId("space-account-trigger")).not.toBeInTheDocument();
  });

  it("offers the account menu with the landing return position", async () => {
    renderAccount(() => reply(200, ME), { email: "ada@example.test" });
    fireEvent.click(await screen.findByTestId("space-account-trigger"));
    const form = await screen.findByTestId("space-signout-form");
    expect(form.querySelector('input[name="next_path"]')).toHaveAttribute("value", "/?email=ada%40example.test");
  });
});
