// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// OpenHub catalog contracts: the cloud Apps catalog behind the workspace
// Apps page (NEWFRONT-641, rows CLOUD-022-031). Pi Dash proxies the Hub —
// the browser never sees the platform credential — so Hub-defined answer
// bodies are captured as the fields the UI reads, with anything else
// stripped. Django-side shapes (status, request validation) come from the
// cloud backend's openhub views; Hub payload keys follow the shapes the
// cloud oracle proved (marketplace pages, app rows, auth states).
import * as z from "zod/mini";
import { ApiClient } from "../client.js";
import { ApiError } from "../errors.js";

/**
 * The catalog gate. `connected` plus `has_gateway_scopes` decide which
 * Apps-page state renders; a disconnected answer carries the server's
 * machine code and detail (or neither, and the UI falls back).
 */
export const OpenhubStatus = z.object({
  connected: z.boolean(),
  has_gateway_scopes: z.boolean(),
  hub_url: z.string(),
  wallet_url: z.optional(z.string()),
  scopes: z.optional(z.array(z.string())),
  credential_type: z.optional(z.nullable(z.string())),
  error: z.optional(z.string()),
  detail: z.optional(z.string()),
});
export type OpenhubStatus = z.infer<typeof OpenhubStatus>;

export async function getOpenhubStatus(client: ApiClient): Promise<OpenhubStatus> {
  const body = await client.getJson<unknown>("/api/openhub/status/");
  return client.parse(OpenhubStatus, body, "GET /api/openhub/status/");
}

/**
 * One catalog row. Identity (`appId`, `slug`, `name`) is always present;
 * install state arrives as the installed flag or an installed status, and
 * the unfinished marker comes from the service's suggested action — never
 * derived locally. Icon sources prefer the self-hosted graphic, then the
 * proxied external address. The Hub sends null for an optional field it
 * has no value for (an app with no icon, say), so every optional field
 * accepts null and consumers treat null like an absent key.
 */
export const OpenhubApp = z.object({
  appId: z.string(),
  slug: z.string(),
  name: z.string(),
  description: z.optional(z.nullable(z.string())),
  authType: z.optional(z.nullable(z.string())),
  isInstalled: z.optional(z.nullable(z.boolean())),
  status: z.optional(z.nullable(z.string())),
  suggestedAction: z.optional(z.nullable(z.string())),
  iconSvgFallback: z.optional(z.nullable(z.string())),
  iconUrl: z.optional(z.nullable(z.string())),
  // Taxonomy the detail page's related-apps filter reads; optional so a
  // catalog row that omits it still parses.
  categories: z.optional(z.nullable(z.array(z.string()))),
  tags: z.optional(z.nullable(z.array(z.string()))),
});
export type OpenhubApp = z.infer<typeof OpenhubApp>;

/** One catalog window: items plus the cursor for the next window. */
export const OpenhubMarketplacePage = z.object({
  items: z.array(OpenhubApp),
  nextCursor: z.optional(z.nullable(z.string())),
  totalCount: z.optional(z.number()),
  userStateAvailable: z.optional(z.boolean()),
});
export type OpenhubMarketplacePage = z.infer<typeof OpenhubMarketplacePage>;

export interface MarketplaceQuery {
  q?: string;
  cursor?: string;
  limit?: number;
  resourceKind?: string;
}

export async function listMarketplaceApps(
  client: ApiClient,
  query: MarketplaceQuery = {}
): Promise<OpenhubMarketplacePage> {
  const body = await client.getJson<unknown>("/api/openhub/apps/marketplace/", {
    query: { q: query.q, cursor: query.cursor, limit: query.limit, resourceKind: query.resourceKind },
  });
  return client.parse(OpenhubMarketplacePage, body, "GET /api/openhub/apps/marketplace/");
}

/**
 * The caller's own installed apps. Personal by design — an installation
 * belongs to the account, not the workspace the page was opened from.
 */
export async function listInstalledApps(client: ApiClient): Promise<OpenhubMarketplacePage> {
  const body = await client.getJson<unknown>("/api/openhub/apps/installations/");
  return client.parse(OpenhubMarketplacePage, body, "GET /api/openhub/apps/installations/");
}

/**
 * One app's Hub manifest, typed for the fields the detail page displays.
 * The Hub payload is sparse and grows over time: every field is optional
 * and accepts null, and unknown keys are stripped rather than rejected so
 * a manifest that omits any piece still parses. Internal gateway and
 * redirect addresses (`runtime.*`, `auth.redirect.uri`) are parsed only
 * so they stay out of the contract's error paths — no surface renders
 * them.
 */
export const OpenhubManifestPublisher = z.object({
  name: z.optional(z.nullable(z.string())),
});
export type OpenhubManifestPublisher = z.infer<typeof OpenhubManifestPublisher>;

export const OpenhubManifestTrust = z.object({
  tier: z.optional(z.nullable(z.string())),
  namespaceVerified: z.optional(z.nullable(z.boolean())),
});
export type OpenhubManifestTrust = z.infer<typeof OpenhubManifestTrust>;

export const OpenhubManifestRedirect = z.object({
  uri: z.optional(z.nullable(z.string())),
});
export type OpenhubManifestRedirect = z.infer<typeof OpenhubManifestRedirect>;

export const OpenhubManifestAuth = z.object({
  type: z.optional(z.nullable(z.string())),
  scopes: z.optional(z.nullable(z.array(z.string()))),
  redirect: z.optional(z.nullable(OpenhubManifestRedirect)),
});
export type OpenhubManifestAuth = z.infer<typeof OpenhubManifestAuth>;

export const OpenhubManifestTool = z.object({
  name: z.optional(z.nullable(z.string())),
  actionType: z.optional(z.nullable(z.string())),
  description: z.optional(z.nullable(z.string())),
  inputSchema: z.optional(z.nullable(z.unknown())),
});
export type OpenhubManifestTool = z.infer<typeof OpenhubManifestTool>;

export const OpenhubManifestPermission = z.object({
  type: z.optional(z.nullable(z.string())),
  risk: z.optional(z.nullable(z.string())),
});
export type OpenhubManifestPermission = z.infer<typeof OpenhubManifestPermission>;

export const OpenhubManifestRuntime = z.object({
  endpoint: z.optional(z.nullable(z.string())),
  serverName: z.optional(z.nullable(z.string())),
});
export type OpenhubManifestRuntime = z.infer<typeof OpenhubManifestRuntime>;

export const OpenhubAppManifest = z.object({
  appId: z.optional(z.nullable(z.string())),
  slug: z.optional(z.nullable(z.string())),
  name: z.optional(z.nullable(z.string())),
  description: z.optional(z.nullable(z.string())),
  publisher: z.optional(z.nullable(OpenhubManifestPublisher)),
  trust: z.optional(z.nullable(OpenhubManifestTrust)),
  auth: z.optional(z.nullable(OpenhubManifestAuth)),
  tools: z.optional(z.nullable(z.array(OpenhubManifestTool))),
  categories: z.optional(z.nullable(z.array(z.string()))),
  tags: z.optional(z.nullable(z.array(z.string()))),
  capabilities: z.optional(z.nullable(z.array(z.string()))),
  permissions: z.optional(z.nullable(z.array(OpenhubManifestPermission))),
  version: z.optional(z.nullable(z.string())),
  iconUrl: z.optional(z.nullable(z.string())),
  runtime: z.optional(z.nullable(OpenhubManifestRuntime)),
});
export type OpenhubAppManifest = z.infer<typeof OpenhubAppManifest>;

export async function getAppManifest(client: ApiClient, appId: string): Promise<OpenhubAppManifest> {
  const body = await client.getJson<unknown>(`/api/openhub/apps/${encodeURIComponent(appId)}/manifest/`);
  return client.parse(OpenhubAppManifest, body, `GET /api/openhub/apps/${appId}/manifest/`);
}

/**
 * The install/remove answer. Hub-defined; the observed bodies echo the
 * installed flag, and anything else strips away — success is the 2xx.
 */
export const OpenhubInstallResult = z.object({
  installed: z.optional(z.boolean()),
});
export type OpenhubInstallResult = z.infer<typeof OpenhubInstallResult>;

export async function installApp(client: ApiClient, appId: string): Promise<OpenhubInstallResult> {
  const envelope = await client.sendJson<unknown>("POST", `/api/openhub/apps/${encodeURIComponent(appId)}/install/`, {
    json: {},
  });
  return client.parse(OpenhubInstallResult, envelope.data, `POST /api/openhub/apps/${appId}/install/`);
}

export async function uninstallApp(client: ApiClient, appId: string): Promise<OpenhubInstallResult> {
  const envelope = await client.sendJson<unknown>("DELETE", `/api/openhub/apps/${encodeURIComponent(appId)}/install/`);
  return client.parse(OpenhubInstallResult, envelope.data, `DELETE /api/openhub/apps/${appId}/install/`);
}

/**
 * The activation-toggle answer. Hub-defined and opaque (no control in the
 * UI reads it); parsed as an object so a non-JSON answer fails loudly.
 */
export const OpenhubActivationResult = z.record(z.string(), z.unknown());
export type OpenhubActivationResult = z.infer<typeof OpenhubActivationResult>;

export async function setAppActivation(
  client: ApiClient,
  appId: string,
  activate: boolean
): Promise<OpenhubActivationResult> {
  const envelope = await client.sendJson<unknown>(
    "POST",
    `/api/openhub/apps/${encodeURIComponent(appId)}/activation/`,
    { json: { activate } }
  );
  return client.parse(OpenhubActivationResult, envelope.data, `POST /api/openhub/apps/${appId}/activation/`);
}

/** One credential field of the key-setup manifest. */
export const OpenhubCredentialField = z.object({
  key: z.string(),
  label: z.string(),
  type: z.string(),
  placeholder: z.optional(z.string()),
  validation: z.optional(z.string()),
});
export type OpenhubCredentialField = z.infer<typeof OpenhubCredentialField>;

/** The key-setup manifest behind the generic credential dialog. */
export const OpenhubManualSetup = z.object({
  setupUrl: z.optional(z.string()),
  instructions_md: z.optional(z.string()),
  fields: z.optional(z.array(OpenhubCredentialField)),
});
export type OpenhubManualSetup = z.infer<typeof OpenhubManualSetup>;

/**
 * Per-app connection state. Key-based apps carry the setup manifest; a
 * bare key type with no manifest falls back to a single secret field.
 */
export const OpenhubAuthStatus = z.object({
  type: z.string(),
  status: z.string(),
  manualSetup: z.optional(OpenhubManualSetup),
});
export type OpenhubAuthStatus = z.infer<typeof OpenhubAuthStatus>;

export async function getAppAuthStatus(client: ApiClient, appId: string): Promise<OpenhubAuthStatus> {
  const body = await client.getJson<unknown>(`/api/openhub/apps/${encodeURIComponent(appId)}/auth/status/`);
  return client.parse(OpenhubAuthStatus, body, `GET /api/openhub/apps/${appId}/auth/status/`);
}

/**
 * The OAuth-start answer: the provider authorize URL the handoff tab
 * navigates to. The server validates it is a plain credentialless HTTPS
 * address before answering, so it is always present on success.
 */
export const OpenhubOAuthStart = z.object({
  authorizationUrl: z.string(),
});
export type OpenhubOAuthStart = z.infer<typeof OpenhubOAuthStart>;

export async function startAppOAuth(client: ApiClient, appId: string, returnPath?: string): Promise<OpenhubOAuthStart> {
  const envelope = await client.sendJson<unknown>(
    "POST",
    `/api/openhub/apps/${encodeURIComponent(appId)}/auth/oauth/start/`,
    { json: { return_path: returnPath } }
  );
  return client.parse(OpenhubOAuthStart, envelope.data, `POST /api/openhub/apps/${appId}/auth/oauth/start/`);
}

/**
 * The consent-handoff address. Navigated to, never fetched: the UI points
 * its synchronously pre-opened tab here and the server 302s to provider
 * consent (or back to the return path with an error when the handoff
 * cannot start).
 */
export function appOAuthBeginUrl(apiBase: string, appId: string, returnPath: string): string {
  const base = apiBase.replace(/\/+$/, "");
  return `${base}/api/openhub/apps/${encodeURIComponent(appId)}/auth/oauth/begin/?return_path=${encodeURIComponent(returnPath)}`;
}

export interface AppApiKeyInput {
  fields: Record<string, string>;
  accountHint?: string;
}

/**
 * The credential-submit answer. Hub-defined; the observed bodies echo the
 * connected flag — success is the 2xx, failures stay in the dialog with
 * the server's rejection.
 */
export const OpenhubApiKeyResult = z.object({
  connected: z.optional(z.boolean()),
});
export type OpenhubApiKeyResult = z.infer<typeof OpenhubApiKeyResult>;

export async function submitAppApiKey(
  client: ApiClient,
  appId: string,
  input: AppApiKeyInput
): Promise<OpenhubApiKeyResult> {
  const envelope = await client.sendJson<unknown>(
    "POST",
    `/api/openhub/apps/${encodeURIComponent(appId)}/auth/api-key/`,
    { json: { fields: input.fields, account_hint: input.accountHint } }
  );
  return client.parse(OpenhubApiKeyResult, envelope.data, `POST /api/openhub/apps/${appId}/auth/api-key/`);
}

/**
 * The icon-proxy address for an external icon URL. Built, never fetched
 * here — it is an image source; the server validates the shape before
 * fetching and answers 400/404 otherwise.
 */
export function appIconUrl(apiBase: string, iconUrl: string): string {
  const base = apiBase.replace(/\/+$/, "");
  return `${base}/api/openhub/apps/icon/?url=${encodeURIComponent(iconUrl)}`;
}

/**
 * Free-quota proxy path (NEWPIDASH-149/150, PRIVATEPI1-137). The cloud
 * backend proxies the Hub's `GET /usage/quota` at this Pi Dash address.
 * Single constant on purpose: when PRIVATEPI1-137 lands its final path,
 * only this line changes and every picker consumer follows. Until then the
 * 404 reads as "quota unavailable" and the picker degrades to its prior
 * behavior (no badges, every model selectable).
 */
export const FREE_QUOTA_PATH = "/api/openhub/usage/quota/";

/** Freshness for the free-quota read: short, never blocking a turn. */
export const FREE_QUOTA_STALE_TIME_MS = 45_000;

/**
 * One free-quota answer, normalized. `freeModels` is the server-declared
 * free catalog (led by OpenHub's virtual `openhub_free_llm`, on every plan);
 * `plan` is the normalized plan id (`"free"`, `"payg"`, `"member"`).
 * Token counters are `null` when the proxy omits them (the picker only
 * needs `freeModels` + `plan`, but both surfaces share this read).
 */
export interface FreeQuota {
  freeModels: readonly string[];
  plan: string;
  freeTokensUsed: number | null;
  freeTokensLimit: number | null;
  resetsAt: string | null;
}

/** Normalize a plan value to its id. Unknown values stay usable, never "free". */
export function normalizePlanId(raw: unknown): string {
  if (typeof raw === "number") {
    if (raw === 0) return "free";
    if (raw === 5) return "payg";
    if (raw === 6) return "member";
    return "";
  }
  if (typeof raw !== "string") return "";
  const value = raw.trim().toLowerCase().replace(/_/g, "-").replace(/\s+/g, "-");
  if (value === "free") return "free";
  if (value === "payg" || value === "pay-as-you-go" || value === "pay-as-you-go-plan") return "payg";
  if (value === "member" || value === "member+payg" || value === "member-payg" || value === "member+pay-as-you-go") {
    return "member";
  }
  if (value.startsWith("free")) return "free";
  if (value.startsWith("member")) return "member";
  if (value.startsWith("pay")) return "payg";
  return value;
}

/** True only for the integer-free plan; unknown plans never block a model. */
export function isFreePlan(plan: string | null | undefined): boolean {
  if (plan === null || plan === undefined) return false;
  return normalizePlanId(plan) === "free";
}

function quotaRecord(value: unknown): Record<string, unknown> | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return null;
  return value as Record<string, unknown>;
}

function readNumber(record: Record<string, unknown>, keys: readonly string[]): number | null {
  for (const key of keys) {
    const value = record[key];
    if (typeof value === "number" && Number.isFinite(value)) return value;
    if (typeof value === "string" && value.trim() !== "" && Number.isFinite(Number(value))) return Number(value);
  }
  return null;
}

function readString(record: Record<string, unknown>, keys: readonly string[]): string | null {
  for (const key of keys) {
    const value = record[key];
    if (typeof value === "string" && value.trim() !== "") return value;
  }
  return null;
}

function readModels(record: Record<string, unknown>): readonly string[] | null {
  for (const key of ["freeModels", "free_models", "free-models"]) {
    const value = record[key];
    if (Array.isArray(value)) {
      return value.filter((entry): entry is string => typeof entry === "string" && entry.trim() !== "");
    }
  }
  return null;
}

/**
 * Normalize one Hub quota body. Accepts the documented shapes: nested
 * `llm` (`llm.freeTokensUsed`, `llm.freeTokensLimit`, `llm.freeModels`),
 * flat camelCase, and snake_case dialects. Returns `null` when neither
 * `freeModels` nor `plan` can be read — the caller treats that as quota
 * unavailable rather than guessing.
 */
export function normalizeFreeQuota(body: unknown): FreeQuota | null {
  const root = quotaRecord(body);
  if (root === null) return null;
  const llm = quotaRecord(root["llm"]) ?? quotaRecord(root["llm_quota"]) ?? {};
  const models = readModels(llm) ?? readModels(root) ?? readModels(quotaRecord(root["free-quota"]) ?? {});
  const plan = readString(llm, ["plan"]) ?? readString(root, ["plan", "plan_name", "planName", "user_type"]);
  if (models === null || plan === null) return null;
  return {
    freeModels: models,
    plan: normalizePlanId(plan),
    freeTokensUsed:
      readNumber(llm, ["freeTokensUsed", "free_tokens_used"]) ??
      readNumber(root, ["freeTokensUsed", "free_tokens_used"]),
    freeTokensLimit:
      readNumber(llm, ["freeTokensLimit", "free_tokens_limit"]) ??
      readNumber(root, ["freeTokensLimit", "free_tokens_limit"]),
    resetsAt:
      readString(llm, ["resetsAt", "resets_at"]) ??
      readString(root, ["resetsAt", "resets_at", "resetAt", "reset_at"]) ??
      readString(quotaRecord(root["free-quota"]) ?? {}, ["resetsAt", "resets_at"]),
  };
}

/** True when the model slug is server-declared free on every plan. */
export function isFreeModel(model: string, freeModels: readonly string[]): boolean {
  return freeModels.includes(model.trim());
}

/**
 * Picker rule: a model is selectable when the plan can pay for it. Free
 * plans may select only server-declared free models; paid plans
 * (`payg`, `member`, and any unknown plan) may select every model.
 */
export function isModelSelectableForPlan(
  plan: string | null | undefined,
  model: string,
  freeModels: readonly string[]
): boolean {
  if (!isFreePlan(plan)) return true;
  return isFreeModel(model, freeModels);
}

/** Read the signed-in user's free quota. Throws on transport failure; callers degrade. */
export async function getFreeQuota(client: ApiClient): Promise<FreeQuota> {
  const body = await client.getJson<unknown>(FREE_QUOTA_PATH);
  const normalized = normalizeFreeQuota(body);
  if (normalized === null) {
    throw new ApiError({ code: "contract", message: "Free quota response could not be read." });
  }
  return normalized;
}

/**
 * The free-lane LLM allowance behind `GET /api/openhub/usage/quota/`
 * (NEWPIDASH-149). The proxy answers the Hub's quota payload verbatim,
 * so the LLM fields arrive nested here; `plan` (free, PAYG, Member) and
 * `freeModels` are the two the model picker reuses (NEWPIDASH-150).
 */
export const OpenhubUsageQuotaLlm = z.object({
  freeTokensUsed: z.number(),
  freeTokensLimit: z.number(),
  freeModels: z.array(z.string()),
});
export type OpenhubUsageQuotaLlm = z.infer<typeof OpenhubUsageQuotaLlm>;

/** The Hub's free-lane Apps allowance; present when the Hub reports it. */
export const OpenhubUsageQuotaApps = z.object({
  freeCallsUsed: z.number(),
  freeCallsLimit: z.number(),
});
export type OpenhubUsageQuotaApps = z.infer<typeof OpenhubUsageQuotaApps>;

/**
 * One usage-quota answer. `resetsAt` is the ISO instant the daily
 * allowance rolls over (midnight UTC); the UI renders it in local time.
 * Failures surface as taxonomy ApiErrors (openhub_reauth_required and
 * friends), so a caller that cannot read it hides rather than blocks.
 */
export const OpenhubUsageQuota = z.object({
  plan: z.string(),
  llm: OpenhubUsageQuotaLlm,
  apps: z.optional(OpenhubUsageQuotaApps),
  resetsAt: z.string(),
});
export type OpenhubUsageQuota = z.infer<typeof OpenhubUsageQuota>;

export async function getUsageQuota(client: ApiClient): Promise<OpenhubUsageQuota> {
  const body = await client.getJson<unknown>("/api/openhub/usage/quota/");
  return client.parse(OpenhubUsageQuota, body, "GET /api/openhub/usage/quota/");
}
