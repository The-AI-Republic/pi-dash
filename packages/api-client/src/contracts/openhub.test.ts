// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Usage-quota contract against a stub client (no backend, NEWPIDASH-149):
// the path, the verbatim Hub shape, and the optional Apps allowance.
// Catalog rows with null optional fields (PDASHOSS01-505): the Hub sends
// `iconUrl: null` for apps with no icon and `iconSvgFallback: null` for
// some others. A page with such rows must parse; identity stays required.
import { describe, expect, it } from "vitest";
import { ApiClient, type Transport } from "../client.js";
import type { ApiError } from "../errors.js";
import { getUsageQuota, listMarketplaceApps, OpenhubApp, OpenhubMarketplacePage } from "./openhub.js";

const QUOTA_BODY = {
  plan: "free",
  llm: {
    freeTokensUsed: 123_456,
    freeTokensLimit: 2_000_000,
    freeModels: ["openhub_free_llm"],
  },
  apps: { freeCallsUsed: 5, freeCallsLimit: 150 },
  resetsAt: "2026-11-10T00:00:00+00:00",
};

function stubClient(getJson: ApiClient["getJson"]): ApiClient {
  return {
    getJson,
    parse: ((schema: { parse: (value: unknown) => unknown }, value: unknown) =>
      schema.parse(value)) as ApiClient["parse"],
  } as ApiClient;
}

describe("getUsageQuota", () => {
  it("reads the quota on its own path and parses the Hub shape", async () => {
    const calls: string[] = [];
    const client = stubClient((async (path: string) => {
      calls.push(path);
      return QUOTA_BODY;
    }) as ApiClient["getJson"]);
    const quota = await getUsageQuota(client);
    expect(calls).toEqual(["/api/openhub/usage/quota/"]);
    expect(quota.plan).toBe("free");
    expect(quota.llm.freeTokensUsed).toBe(123_456);
    expect(quota.llm.freeTokensLimit).toBe(2_000_000);
    expect(quota.llm.freeModels).toEqual(["openhub_free_llm"]);
    expect(quota.apps).toEqual({ freeCallsUsed: 5, freeCallsLimit: 150 });
    expect(quota.resetsAt).toBe("2026-11-10T00:00:00+00:00");
  });

  it("accepts a Hub answer with no Apps allowance", async () => {
    const client = stubClient((async () => {
      const { apps: _apps, ...withoutApps } = QUOTA_BODY;
      return withoutApps;
    }) as ApiClient["getJson"]);
    const quota = await getUsageQuota(client);
    expect(quota.apps).toBeUndefined();
    expect(quota.plan).toBe("free");
  });

  it("rejects a Hub answer missing the LLM allowance", async () => {
    const client = stubClient((async () => ({ plan: "free", resetsAt: QUOTA_BODY.resetsAt })) as ApiClient["getJson"]);
    await expect(getUsageQuota(client)).rejects.toThrow();
  });
});

function answering(body: unknown): Transport {
  return async (url) => ({
    status: 200,
    url,
    headers: new Headers({ "content-type": "application/json" }),
    text: async () => JSON.stringify(body),
  });
}

const NULL_FIELDS = {
  appId: "com.notion.notion",
  slug: "notion",
  name: "Notion",
  description: null,
  authType: null,
  isInstalled: null,
  status: null,
  suggestedAction: null,
  iconSvgFallback: null,
  iconUrl: null,
};

describe("OpenhubApp null fields", () => {
  it("accepts null for every optional field", () => {
    expect(OpenhubApp.parse(NULL_FIELDS)).toEqual(NULL_FIELDS);
  });

  it("accepts the observed rows: null icon address, null graphic", () => {
    const page = OpenhubMarketplacePage.parse({
      items: [
        { appId: "a1", slug: "notion", name: "Notion", iconUrl: null, iconSvgFallback: "<svg/>" },
        {
          appId: "a2",
          slug: "beeminder",
          name: "Beeminder",
          iconUrl: "https://cdn.example.com/b.png",
          iconSvgFallback: null,
        },
      ],
      nextCursor: null,
    });
    expect(page.items.map((item) => item.iconUrl)).toEqual([null, "https://cdn.example.com/b.png"]);
    expect(page.items[1]?.iconSvgFallback).toBeNull();
  });

  it("still requires the identity fields", () => {
    expect(() => OpenhubApp.parse({ ...NULL_FIELDS, name: null })).toThrow();
    expect(() => OpenhubApp.parse({ ...NULL_FIELDS, appId: undefined })).toThrow();
  });

  it("parses a validated marketplace page with null icons", async () => {
    const client = new ApiClient({
      baseUrl: "https://api.test",
      validate: true,
      transport: answering({ items: [NULL_FIELDS], nextCursor: null, totalCount: 1 }),
    });
    const page = await listMarketplaceApps(client, { limit: 24 });
    expect(page.items[0]?.name).toBe("Notion");
  });

  it("still reports a real contract break", async () => {
    const client = new ApiClient({
      baseUrl: "https://api.test",
      validate: true,
      transport: answering({ items: [{ ...NULL_FIELDS, iconUrl: 42 }] }),
    });
    const error = await listMarketplaceApps(client).catch((e: unknown) => e);
    expect((error as ApiError).code).toBe("contract");
  });
});
