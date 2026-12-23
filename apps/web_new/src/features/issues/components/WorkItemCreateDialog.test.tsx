// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Create-dialog behavior (parity/specs/issues.md §11, ISS-117–123). The
// transport stub answers every read the dialog opens plus the writes it
// makes, so each case drives the real composition: project selector,
// title rules and fake-timer generation, Create more, the discard guard,
// the OSS duplicate seam, project-change resets and the submit payload.

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import * as React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ToastHost } from "@open-dash/kit";
import { generateAssistantTitle } from "@open-dash/api-client";

import { createAppClient, resetAppClient } from "../../../core/api/client.js";
import { setSessionClient } from "../../../core/session/queries.js";
import { edition } from "../../../core/edition/index.js";
import { FULL_RUN_TEST_TIMEOUT_MS } from "../../../testing/testBudget.js";
import { pickerKeys } from "../../../shared/pickers/reference.js";
import { useSessionStore } from "../../../core/session/store.js";
import { withTimeout } from "../create/createApi.js";
import { ISSUE_DEDUPE_FLAG } from "../create/dedupe.js";
import { WORKFLOW_FLAG } from "../edition/flags.js";
import { registerEditionIssuesProviders, resetEditionIssuesProviders } from "../edition/providers.js";
import {
  registerIssueTypeExtension,
  resetIssueTypeExtension,
  type IssueTypeExtensionProps,
} from "../create/issueTypeSeam.js";
import { loadWorkItemDraft } from "../lib/createDraft.js";
import { AI_BUTTON_LABEL } from "../create/ModalDescription.js";
import { draftKeys } from "../drafts/api.js";
import { CREATE_DIALOG_TITLE, WorkItemCreateDialog, type WorkItemCreateProject } from "./WorkItemCreateDialog.js";

// These cases drive the whole strip through real menus, calendars and a
// debounced editor; each interaction is a full popover round trip. Under a
// loaded CI worker a single case can need well over the 5 s default, so
// use the measured full-run budget without relaxing any assertion.
vi.setConfig({ testTimeout: FULL_RUN_TEST_TIMEOUT_MS });

// The real editor is a lazy tiptap surface with its own suite. The dialog
// only composes it, so a textarea stands in and reports HTML through the
// same callbacks; the sanitizer helpers stay real. Both editor variants
// share the stand-in because the modal swaps to the mention-aware one.
vi.mock("../../../shared/editor/index.js", async (importOriginal) => {
  const original = await importOriginal<typeof import("../../../shared/editor/index.js")>();
  // Mirrors the real editor: the starting HTML is read once, at mount,
  // so a caller that wants a cleared surface must remount this.
  function StandInEditor({
    onChange,
    label,
    initialHtml,
    onReady,
    onMentionQuery,
    handleKeyDown,
    tabIndex,
  }: {
    onChange: (html: string) => void;
    label: string;
    initialHtml: string;
    onReady?: ((handle: unknown) => void) | undefined;
    onMentionQuery?: ((query: string | null) => void) | undefined;
    handleKeyDown?: ((event: KeyboardEvent) => boolean) | undefined;
    tabIndex?: number | undefined;
  }) {
    const [value, setValue] = React.useState(() => initialHtml.replace(/^<p>/, "").replace(/<\/p>$/, ""));
    const valueRef = React.useRef(value);
    valueRef.current = value;
    React.useEffect(() => {
      onReady?.({
        insertImage: (src: string) => {
          // The real editor reports the inserted image through onChange;
          // the stand-in does the same so a payload round-trip is real.
          const html = `<img src="${src}">`;
          setValue((current) => `${current}${html}`);
          onChange(html);
        },
        insertMention: (target: { id: string; name: string }) => {
          setValue((current) => `${current}@${target.name}`);
        },
        insertHtml: (html: string) => {
          setValue((current) => `${current}${html}`);
        },
        textBeforeCaret: () => valueRef.current,
      });
    }, [onReady]);
    return (
      <textarea
        aria-label={label}
        {...(tabIndex === undefined ? {} : { tabIndex })}
        value={value}
        onChange={(event) => {
          const next = event.target.value;
          setValue(next);
          onChange(next === "" ? "" : `<p>${next}</p>`);
          const at = next.lastIndexOf("@");
          const tail = at === -1 ? "" : next.slice(at + 1);
          onMentionQuery?.(at !== -1 && !/\s/.test(tail) ? tail : null);
        }}
        onKeyDown={(event) => {
          if (handleKeyDown?.(event.nativeEvent) === true) event.preventDefault();
        }}
      />
    );
  }
  return { ...original, RichTextEditor: StandInEditor, IssueDescriptionEditor: StandInEditor };
});

vi.mock("@open-dash/api-client", async (importOriginal) => {
  const original = await importOriginal<typeof import("@open-dash/api-client")>();
  return { ...original, generateAssistantTitle: vi.fn() };
});

vi.mock("../../../shared/shell/index.js", async (importOriginal) => {
  const original = await importOriginal<typeof import("../../../shared/shell/index.js")>();
  return { ...original, notifyError: vi.fn(), notifySuccess: vi.fn() };
});

import { getToastManager, notifyError, notifySuccess } from "../../../shared/shell/index.js";

const SLUG = "acme";
const PROJECT_ATLAS = "223e4567-e89b-12d3-a456-426614174001";
const PROJECT_BEACON = "323e4567-e89b-12d3-a456-426614174002";
const PROJECT_GUEST = "423e4567-e89b-12d3-a456-426614174003";
const WORKSPACE_ID = "523e4567-e89b-12d3-a456-426614174004";
const CREATED_ID = "623e4567-e89b-12d3-a456-426614174005";
const STATE_ID = "723e4567-e89b-12d3-a456-426614174006";
const PARENT_ID = "823e4567-e89b-12d3-a456-426614174007";
const TYPE_ONE = "923e4567-e89b-12d3-a456-426614174008";
const TYPE_TWO = "a23e4567-e89b-12d3-a456-426614174009";
const TYPE_NINE = "b23e4567-e89b-12d3-a456-42661417400a";
/** What a create carries once the stub's default pod is preselected (NEWPIDASH-23). */
const DEFAULT_TARGET = { assigned_pod_id: PARENT_ID, assigned_runner_id: null, agent_executor: "local_runner" };

const PROJECTS: WorkItemCreateProject[] = [
  { id: PROJECT_ATLAS, name: "Atlas", identifier: "ATL", memberRole: 15, archived: false },
  { id: PROJECT_BEACON, name: "Beacon", identifier: "BCN", memberRole: 20, archived: false },
  { id: PROJECT_GUEST, name: "Guestland", identifier: "GST", memberRole: 5, archived: false },
];

function projectRow(
  id: string,
  name: string,
  identifier: string,
  role: number | null,
  overrides: Record<string, unknown> = {}
) {
  return {
    id,
    name,
    identifier,
    sort_order: 1,
    logo_props: {},
    member_role: role,
    intake_count: 0,
    archived_at: null,
    workspace: WORKSPACE_ID,
    cycle_view: false,
    issue_views_view: false,
    module_view: false,
    page_view: false,
    inbox_view: false,
    is_default: false,
    guest_view_all_features: false,
    project_lead: null,
    network: 0,
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:00Z",
    created_by: null,
    updated_by: null,
    ...overrides,
  };
}

function projectDetail(id: string, name: string, overrides: Record<string, unknown> = {}) {
  const { intake_count: _count, ...row } = projectRow(id, name, name.slice(0, 3).toUpperCase(), 15);
  return {
    ...row,
    description: "",
    description_text: null,
    description_html: null,
    default_assignee: null,
    emoji: null,
    icon_prop: null,
    intake_view: false,
    is_time_tracking_enabled: false,
    is_issue_type_enabled: false,
    members_can_edit_states: false,
    cover_image: null,
    cover_image_asset: null,
    cover_image_url: null,
    estimate: null,
    archive_in: 0,
    close_in: 0,
    default_state: null,
    timezone: "UTC",
    external_source: null,
    external_id: null,
    repo_url: "",
    base_branch: "main",
    is_favorite: false,
    anchor: null,
    members: [],
    next_work_item_sequence: 1,
    agent_executor_options: [],
    default_agent_executor: "local_runner",
    deleted_at: null,
    ...overrides,
  };
}

/** A thin project cycle row the picker lists. */
function cycleRow(id: string, name: string) {
  return {
    id,
    name,
    project_id: PROJECT_ATLAS,
    is_favorite: false,
    status: "ACTIVE",
  };
}

/** A thin project module row the picker lists. */
function moduleRow(id: string, name: string) {
  return {
    id,
    name,
    project_id: PROJECT_ATLAS,
    status: "in-progress",
    is_favorite: false,
  };
}

function createdRow(projectId: string, name: string): Record<string, unknown> {
  return {
    id: CREATED_ID,
    name,
    state_id: null,
    sort_order: 65535,
    completed_at: null,
    estimate_point: null,
    priority: "none",
    start_date: null,
    target_date: null,
    sequence_id: 7,
    project_id: projectId,
    parent_id: null,
    cycle_id: null,
    module_ids: [],
    label_ids: [],
    assignee_ids: [],
    sub_issues_count: null,
    attachment_count: null,
    link_count: null,
    created_at: "2024-01-02T03:04:05Z",
    updated_at: "2024-02-03T04:05:06Z",
    created_by: null,
    updated_by: null,
    is_draft: false,
    archived_at: null,
    deleted_at: null,
  };
}

/** The create serializer's row, as the promote endpoint answers it. */
function promotedRow(projectId: string, name: string): Record<string, unknown> {
  return {
    id: CREATED_ID,
    name,
    project_id: projectId,
    sequence_id: 8,
    state_id: null,
    priority: "none",
    sort_order: 65535,
    parent_id: null,
    description_html: "",
    created_at: "2024-01-02T03:04:05Z",
    updated_at: "2024-02-03T04:05:06Z",
    deleted_at: null,
  };
}

interface StubOptions {
  createStatus?: number;
  createDelayMs?: number;
  createErrorBody?: unknown;
  editStatus?: number;
  editErrorBody?: unknown;
  runners?: unknown[];
  /** Replace the project pods the execution picker lists. */
  pods?: unknown[];
  /** Per-project pods, keyed by project id; wins over `pods`. */
  podsByProject?: Record<string, unknown[]>;
  publishStatus?: number;
  assistant?: { model_name: string; has_api_key: boolean };
  generate?: { status: number; body: unknown; delayMs?: number };
  draftStatus?: number;
  membershipStatus?: number;
  projects?: Record<string, Record<string, unknown>>;
  role?: number;
  estimateSystem?: boolean;
  /** The detail row an issue edit reads; absent answers 404. */
  issueDetail?: Record<string, unknown>;
  /** Hold the detail read until this settles, so a test can edit first. */
  issueDetailGate?: Promise<void>;
  /** Hold a description image upload so the editor's busy state shows. */
  uploadDelayMs?: number;
  /** The instance bootstrap's editor-AI flag; unset answers keyless. */
  instanceLlm?: boolean;
  /** Answer the bootstrap as an unprovisioned instance (no envelope). */
  instanceUnprovisioned?: boolean;
  /** Replace the project workflow states the picker lists. */
  states?: unknown[];
  /** Answer the joined-project read with this status (200 when unset). */
  projectsStatus?: number;
}

interface Call {
  url: string;
  method: string;
  body: unknown;
}

function stubTransport(options: StubOptions = {}) {
  const calls: Call[] = [];
  const sent: unknown[] = [];
  const details: Record<string, Record<string, unknown>> = options.projects ?? {
    [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas"),
    [PROJECT_BEACON]: projectDetail(PROJECT_BEACON, "Beacon"),
  };
  const client = createAppClient("https://api.test", (async (url: string, init: { method?: string; body?: string }) => {
    const method = init.method ?? "GET";
    const body: unknown = init.body === undefined ? undefined : JSON.parse(init.body);
    calls.push({ url, method, body });
    const json = (status: number, payload: unknown) => ({
      status,
      url,
      headers: { get: () => null },
      text: async () => JSON.stringify(payload),
    });
    if (new URL(url).pathname === "/api/runners/" && method === "GET") {
      return json(200, options.runners ?? []);
    }
    if (url.endsWith("/auth/get-csrf-token/")) return json(200, { csrf_token: "csrf" });
    if (url.endsWith("/api/users/me/workspaces/")) {
      return json(200, [
        { id: WORKSPACE_ID, name: "Acme", slug: SLUG, logo_url: null, total_members: 3, role: options.role ?? 15 },
      ]);
    }
    if (url.endsWith("/api/users/me/")) {
      return json(200, {
        id: WORKSPACE_ID,
        email: "pilot@example.com",
        username: "pilot",
        first_name: "Pilot",
        last_name: "User",
        display_name: "Pilot User",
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
        last_login_medium: "email",
        last_login_time: null,
      });
    }
    if (url.endsWith("/api/users/me/profile/")) {
      return json(200, {
        id: WORKSPACE_ID,
        user: WORKSPACE_ID,
        theme: {},
        is_app_rail_docked: false,
        is_tour_completed: true,
        onboarding_step: {},
        use_case: null,
        role: null,
        is_onboarded: true,
        last_workspace_id: WORKSPACE_ID,
        billing_address_country: "US",
        billing_address: null,
        has_billing_address: false,
        company_name: "",
        notification_view_mode: "inline",
        is_smooth_cursor_enabled: false,
        is_mobile_onboarded: true,
        mobile_onboarding_step: {},
        mobile_timezone_auto_set: false,
        language: "en",
        start_of_the_week: 0,
        goals: {},
        background_color: "",
        is_navigation_tour_completed: true,
        has_marketing_email_consent: false,
        is_subscribed_to_changelog: false,
        product_tour: {},
        settings: {},
        created_at: "2026-01-01T00:00:00Z",
        updated_at: "2026-01-01T00:00:00Z",
      });
    }
    if (url.includes("/workspace-members/me/")) {
      return json(200, {
        id: WORKSPACE_ID,
        workspace: WORKSPACE_ID,
        member: WORKSPACE_ID,
        role: options.role ?? 15,
        company_role: null,
        view_props: {},
        default_props: {},
        issue_props: {},
        is_active: true,
        getting_started_checklist: {},
        tips: {},
        explored_features: {},
        draft_issue_count: 0,
        created_by: null,
        updated_by: null,
        created_at: "2026-01-01T00:00:00Z",
        updated_at: "2026-01-01T00:00:00Z",
      });
    }
    if (url.endsWith("/api/instances/")) {
      if (options.instanceUnprovisioned === true) {
        return json(200, { is_activated: false, is_setup_done: false });
      }
      return json(200, {
        config: {
          enable_signup: false,
          is_workspace_creation_disabled: false,
          is_google_enabled: false,
          is_github_enabled: false,
          is_gitlab_enabled: false,
          is_gitea_enabled: false,
          is_magic_login_enabled: false,
          is_email_password_enabled: true,
          is_smtp_configured: false,
          is_self_managed: true,
          instance_changelog_url: "",
          has_llm_configured: options.instanceLlm ?? false,
        },
        instance: {
          id: "33333333-3333-4333-8333-333333333333",
          created_at: "2026-01-01T00:00:00Z",
          updated_at: "2026-01-01T00:00:00Z",
          created_by: null,
          updated_by: null,
          deleted_at: null,
          instance_name: "test",
          whitelist_emails: null,
          instance_id: "test",
          current_version: "1.0.0",
          latest_version: null,
          edition: "oss",
          domain: "test",
          last_checked_at: "2026-01-01T00:00:00Z",
          namespace: null,
          is_telemetry_enabled: false,
          is_support_required: false,
          is_setup_done: true,
          is_signup_screen_visited: true,
          is_verified: false,
          is_test: true,
          is_current_version_deprecated: false,
          workspaces_exist: true,
        },
      });
    }
    if (url.endsWith("/api/users/me/ai-assistant/config/")) {
      const assistant = options.assistant ?? { model_name: "", has_api_key: false };
      return json(200, {
        provider_kind: "openai",
        base_url: "",
        model_name: assistant.model_name,
        has_api_key: assistant.has_api_key,
        last_verified_at: null,
      });
    }
    if (url.endsWith("/ai-assistant/generate-title/")) {
      const generate = options.generate ?? { status: 200, body: { title: "Generated title" } };
      if (generate.delayMs !== undefined) {
        await new Promise((resolve) => globalThis.setTimeout(resolve, generate.delayMs));
      }
      return json(generate.status, generate.body);
    }
    if (url.endsWith("/draft-issues/") && method === "POST") {
      sent.push(body);
      const status = options.draftStatus ?? 201;
      return json(
        status,
        status === 201
          ? {
              id: CREATED_ID,
              name: "Draft",
              state_id: null,
              sort_order: 1,
              completed_at: null,
              priority: "none",
              project_id: null,
              parent_id: null,
              cycle_id: null,
              module_ids: [],
              label_ids: [],
              assignee_ids: [],
              created_at: "2026-01-01T00:00:00Z",
              updated_at: "2026-01-01T00:00:00Z",
              created_by: null,
              updated_by: null,
              type_id: null,
              description_html: "",
            }
          : {}
      );
    }
    if (url.includes("/search-issues/")) {
      return json(200, [
        {
          name: "Parent work",
          id: PARENT_ID,
          start_date: null,
          sequence_id: 12,
          project__name: "Atlas",
          project__identifier: "ATL",
          project_id: PROJECT_ATLAS,
          workspace__slug: SLUG,
          state__name: "In Progress",
          state__group: "started",
          state__color: "#d9912b",
        },
      ]);
    }
    if (url.endsWith("/states/")) {
      return json(
        200,
        options.states ?? [
          {
            id: STATE_ID,
            project_id: PROJECT_ATLAS,
            workspace_id: WORKSPACE_ID,
            name: "Todo",
            color: "#5e6ad2",
            group: "unstarted",
            default: true,
            description: "",
            sequence: 1,
          },
        ]
      );
    }
    if (url.endsWith("/runners/pods/") || /\/runners\/pods\/\?/.test(url)) {
      const podProject = new URL(url).searchParams.get("project") ?? "";
      const scoped = options.podsByProject?.[podProject];
      if (scoped !== undefined) return json(200, scoped);
      if (options.pods !== undefined) return json(200, options.pods);
      return json(200, [
        {
          id: PARENT_ID,
          name: "Local pod",
          description: "",
          is_default: true,
          workspace: WORKSPACE_ID,
          project: PROJECT_ATLAS,
          project_identifier: "ATL",
          created_by: null,
          runner_count: 1,
          created_at: "2026-01-01T00:00:00Z",
          updated_at: "2026-01-01T00:00:00Z",
        },
      ]);
    }
    if (url.endsWith("/issue-labels/")) {
      return json(200, [
        {
          id: STATE_ID,
          project_id: PROJECT_ATLAS,
          workspace_id: WORKSPACE_ID,
          name: "Bug",
          color: "#eb5757",
          parent: null,
          sort_order: 1,
        },
      ]);
    }
    if (url.endsWith(`/projects/${PROJECT_ATLAS}/members/`)) {
      return json(200, [
        {
          id: STATE_ID,
          role: 15,
          member: WORKSPACE_ID,
          project: PROJECT_ATLAS,
          original_role: 15,
          created_at: "2026-01-01T00:00:00Z",
        },
      ]);
    }
    if (url.includes("/workspace-members/")) {
      return json(200, []);
    }
    if (url.endsWith("/members/") && url.includes("/workspaces/")) {
      return json(200, [
        {
          id: STATE_ID,
          member: {
            id: WORKSPACE_ID,
            first_name: "Pilot",
            last_name: "User",
            avatar: "",
            avatar_url: null,
            display_name: "Pilot User",
            is_bot: false,
          },
          role: 15,
          is_active: true,
        },
      ]);
    }
    if (url.endsWith("/cycles/") && method === "GET") {
      return json(200, [
        { id: PARENT_ID, project_id: PROJECT_ATLAS, name: "Sprint 4", is_favorite: false, status: "ACTIVE" },
      ]);
    }
    if (url.endsWith("/modules/") && method === "GET") {
      return json(200, [
        { id: PARENT_ID, project_id: PROJECT_ATLAS, name: "Checkout", status: "in-progress", is_favorite: false },
      ]);
    }
    if (url.endsWith("/estimates/")) {
      return json(
        200,
        options.estimateSystem === true
          ? [
              {
                id: STATE_ID,
                workspace: WORKSPACE_ID,
                project: PROJECT_ATLAS,
                name: "Points",
                description: "",
                type: "points",
                last_used: true,
                points: [{ id: PARENT_ID, key: 1, value: "3", description: "" }],
                created_at: "2026-01-01T00:00:00Z",
                updated_at: "2026-01-01T00:00:00Z",
                created_by: null,
                updated_by: null,
              },
            ]
          : []
      );
    }
    const detailMatch = /\/projects\/([^/]+)\/$/.exec(url);
    if (detailMatch && method === "GET") {
      const row = details[detailMatch[1] ?? ""];
      return row === undefined ? json(404, {}) : json(200, row);
    }
    if (url.endsWith("/projects/") && method === "GET") {
      if (options.projectsStatus !== undefined && options.projectsStatus !== 200) {
        return json(options.projectsStatus, { detail: "refused" });
      }
      // A cold picker cache reads the joined list; serve the same rows the
      // dialog filters so choosing a project after an edit still works.
      return json(
        200,
        PROJECTS.map((project) =>
          projectRow(
            project.id,
            project.name,
            project.identifier ?? project.name.slice(0, 3),
            project.memberRole ?? null
          )
        )
      );
    }
    if (url.endsWith("/issues/") && method === "POST") {
      sent.push(body);
      const projectMatch = /\/projects\/([^/]+)\/issues\/$/.exec(url);
      if (options.createDelayMs !== undefined) {
        await new Promise((resolve) => globalThis.setTimeout(resolve, options.createDelayMs));
      }
      const status = options.createStatus ?? 201;
      const name = (body as { name?: string } | undefined)?.name ?? "Created";
      return json(
        status,
        status === 201 ? createdRow(projectMatch?.[1] ?? PROJECT_ATLAS, name) : (options.createErrorBody ?? {})
      );
    }
    if (url.includes("/cycle-issues/") && method === "POST") {
      const status = options.membershipStatus ?? 201;
      return json(status, status === 201 ? { message: "ok" } : {});
    }
    if (url.includes("/cycle-issues/") && method === "DELETE") {
      return json(204, {});
    }
    if (/\/issues\/[^/]+\/$/.test(url) && method === "PATCH") {
      sent.push(body);
      const status = options.editStatus ?? 200;
      return json(status, status === 200 ? createdRow(PROJECT_ATLAS, "Edited") : (options.editErrorBody ?? {}));
    }
    if (/\/issues\/[^/]+\/$/.test(url) && method === "GET") {
      const row = options.issueDetail;
      if (row === undefined) return json(404, {});
      if (options.issueDetailGate !== undefined) await options.issueDetailGate;
      return json(200, row);
    }
    if (/\/draft-issues\/[^/]+\/$/.test(url) && method === "PATCH") {
      sent.push(body);
      const status = options.editStatus ?? 200;
      return json(status, { id: "draft-1", name: "Draft" });
    }
    if (/\/draft-to-issue\/[^/]+\/$/.test(url) && method === "POST") {
      const status = options.publishStatus ?? 200;
      return json(status, status === 200 ? promotedRow(PROJECT_ATLAS, "Published") : {});
    }
    if (url.includes("/api/assets/v2/") && method === "POST") {
      if (options.uploadDelayMs !== undefined) {
        await new Promise((resolve) => globalThis.setTimeout(resolve, options.uploadDelayMs));
      }
      return json(200, {
        asset_id: "asset-1",
        asset_url: "https://cdn.test/asset-1.png",
        upload_data: { url: "https://s3.test/upload", fields: {} },
      });
    }
    if (url.includes("/api/assets/v2/")) {
      return json(204, {});
    }
    if (/\/issues\/[^/]+\/modules\/$/.test(url) && method === "POST") {
      const status = options.membershipStatus ?? 201;
      return json(status, status === 201 ? { message: "ok" } : {});
    }
    if (url.endsWith(`/projects/${PROJECT_ATLAS}/cycles/`)) {
      return json(200, [cycleRow(PARENT_ID, "Sprint 4")]);
    }
    if (url.endsWith(`/projects/${PROJECT_ATLAS}/modules/`)) {
      return json(200, [moduleRow(PARENT_ID, "Checkout")]);
    }
    return json(200, {});
  }) as never);
  setSessionClient(client);
  return { calls, sent };
}

function setup(
  options: StubOptions = {},
  props: Partial<React.ComponentProps<typeof WorkItemCreateDialog>> = {},
  testOptions: { seedPicker?: boolean } = {}
) {
  const stub = stubTransport(options);
  const onOpenChange = vi.fn();
  const onCreated = vi.fn();
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  // The project picker reads its own joined-project list; seed it from
  // the same rows the dialog filters. A cold-cache case skips this so
  // the trigger must name the project from the dialog's own rows.
  if (testOptions.seedPicker !== false) {
    queryClient.setQueryData(pickerKeys.projects(SLUG), [
      ...PROJECTS.map((project) =>
        projectRow(project.id, project.name, project.identifier ?? project.name.slice(0, 3), project.memberRole ?? null)
      ),
      projectRow("923e4567-e89b-12d3-a456-426614174009", "Archived Atlas", "ARC", 15, {
        archived_at: "2026-01-01T00:00:00Z",
      }),
    ]);
  }
  // The cycle and module pickers list the seeded rows; their triggers name
  // the rows a stored edit holds, so the cached lists must carry them.
  queryClient.setQueryData(pickerKeys.cycles(SLUG, PROJECT_ATLAS), [cycleRow(PARENT_ID, "Sprint 4")]);
  queryClient.setQueryData(pickerKeys.modules(SLUG, PROJECT_ATLAS), [moduleRow(PARENT_ID, "Checkout")]);
  // The execution-target picker resolves the workspace id for its runner
  // read through the session; seed it so no session fetch fires.
  queryClient.setQueryData(
    ["session", "workspaces"],
    [{ id: WORKSPACE_ID, name: "Atlas", slug: SLUG, logo_url: null, total_members: 1, role: 20 }]
  );
  const view = render(
    <QueryClientProvider client={queryClient}>
      <WorkItemCreateDialog
        open
        workspaceSlug={SLUG}
        projects={PROJECTS}
        onOpenChange={onOpenChange}
        onCreated={onCreated}
        {...props}
      />
      <ToastHost manager={getToastManager()} />
    </QueryClientProvider>
  );
  return { ...stub, onOpenChange, onCreated, queryClient, view };
}

function titleField(): HTMLInputElement {
  return screen.getByPlaceholderText("Title") as HTMLInputElement;
}

/** The dialog's submit button lives in the footer, outside the form. */
function save(): void {
  // The form's own submit: a draft entry names it "Save to Drafts", every
  // other entry "Save" (the issue entry also carries the inline shortcut).
  const form = document.getElementById("work-item-create-form");
  const submit = form?.querySelector('button[type="submit"]');
  if (submit) fireEvent.click(submit);
  else fireEvent.click(screen.getAllByRole("button", { name: /^(Save|Save to Drafts)$/ }).at(-1)!);
}

/** Type into the rich description; the editor's own content node takes
 * the keystrokes so its change callback fires with real HTML. */
/** Type into the stand-in description field. */
async function typeDescription(_user: ReturnType<typeof userEvent.setup>, text: string): Promise<void> {
  const field = await screen.findByRole("textbox", { name: "Description" });
  fireEvent.change(field, { target: { value: text } });
  expect(field).toHaveValue(text);
}

function posts(sent: unknown[]): Array<Record<string, unknown>> {
  return sent.filter((entry): entry is Record<string, unknown> => typeof entry === "object" && entry !== null);
}

beforeEach(() => {
  vi.clearAllMocks();
  vi.mocked(generateAssistantTitle).mockReset();
});

afterEach(() => {
  resetAppClient();
  useSessionStore.setState({ status: "unknown", returnUrl: null });
  resetEditionIssuesProviders();
  delete edition.flags[WORKFLOW_FLAG];
  globalThis.localStorage.clear();
  vi.useRealTimers();
});

describe("WorkItemCreateDialog core form", () => {
  it("focuses the title and shows the full field strip", async () => {
    setup();
    await waitFor(() => expect(titleField()).toHaveFocus());
    expect(screen.getByRole("dialog", { name: "Create new work item" })).toBeInTheDocument();
    // The properties render as chips without captions (NEWPIDASH-10):
    // each chip names its property to assistive tech.
    expect(await screen.findByRole("button", { name: "State: Todo" })).toBeInTheDocument();
    // A create starts on the project's default pod (NEWPIDASH-23).
    expect(await screen.findByRole("button", { name: "Runs on: Local pod" })).toBeInTheDocument();
    for (const name of ["Priority: None", "Assignees", "Labels", "Start date", "Due date", "Add parent"]) {
      expect(screen.getByRole("button", { name })).toBeInTheDocument();
    }
    expect(screen.getByRole("group", { name: "Labels" })).toBeInTheDocument();
  });

  it("shows the properties as one chip row in the old form's order", async () => {
    // NEWPIDASH-10: a single wrapping row, state first and parent last,
    // with no caption repeating the chip's own text.
    setup({
      projects: {
        [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas", {
          cycle_view: true,
          module_view: true,
          estimate: STATE_ID,
        }),
      },
    });
    // The states read and the project detail read resolve
    // independently; wait for both before reading the row.
    for (const name of ["State: Todo", "Runs on: Local pod", "Cycle", "Modules", "Estimate"]) {
      await waitFor(() => expect(screen.getByRole("button", { name })).toBeInTheDocument());
    }
    const row = screen.getByTestId("property-chips");
    const chips = within(row)
      .getAllByRole("button")
      .map((chip) => chip.getAttribute("aria-label") ?? chip.textContent ?? "");
    expect(chips).toEqual([
      "State: Todo",
      "Runs on: Local pod",
      "Priority: None",
      "Assignees",
      "Labels",
      "Start date",
      "Due date",
      "Cycle",
      "Modules",
      "Estimate",
      "Add parent",
    ]);
    for (const caption of ["State", "Priority", "Parent"]) {
      expect(screen.queryByText(caption)).not.toBeInTheDocument();
    }
  });

  it("keeps the project field captioned above the chipless strip", () => {
    // NEWFRONT-1039: the selector keeps its caption; the property chips
    // below it carry no captions of their own (NEWPIDASH-10).
    setup();
    const caption = screen.getByText("Project");
    const projectSlot = caption.parentElement as HTMLElement;
    expect(within(projectSlot).getAllByRole("button").length).toBeGreaterThan(0);
    expect(screen.queryByText("Parent")).not.toBeInTheDocument();
  });

  it("leaves focus in the description while the user types there", async () => {
    const user = userEvent.setup();
    setup();
    await waitFor(() => expect(titleField()).toHaveFocus());
    await user.type(titleField(), "Has a title");
    const description = await screen.findByRole("textbox", { name: "Description" });
    await user.click(description);
    await user.keyboard("abc");
    expect(description).toHaveValue("abc");
    expect(description).toHaveFocus();
    expect(titleField()).toHaveValue("Has a title");
    expect(titleField()).not.toHaveFocus();
  });

  it("offers only create-permission projects and pre-selects the requested one", async () => {
    const user = userEvent.setup();
    setup({}, { initialProjectId: PROJECT_BEACON });
    await waitFor(() => expect(screen.getByText("Beacon")).toBeInTheDocument());
    void user;
  });

  it("shows the no-project notice when nothing is creatable", () => {
    setup({}, { projects: [PROJECTS[2]!] });
    expect(screen.getByText(/Join a project as a member or admin/)).toBeInTheDocument();
    expect(screen.queryByPlaceholderText("Title")).not.toBeInTheDocument();
  });

  it("refuses guests through the shell standing flag", () => {
    setup({}, { canCreate: false });
    expect(screen.getByText(/Join a project as a member or admin/)).toBeInTheDocument();
  });

  it("closes the no-project notice from its Close button", async () => {
    const user = userEvent.setup();
    const h = setup({}, { projects: [PROJECTS[2]!] });
    await user.click(screen.getByRole("button", { name: "Close" }));
    expect(h.onOpenChange).toHaveBeenCalledWith(false);
  });

  it("closes the no-project notice from Escape as well", async () => {
    const h = setup({}, { projects: [PROJECTS[2]!] });
    fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
  });

  it("keeps the kept title when the dialog opens again", async () => {
    globalThis.localStorage.setItem(
      "pidash:work-item-draft:acme",
      JSON.stringify({ title: "Half typed", projectId: PROJECT_BEACON })
    );
    setup({}, { initialProjectId: PROJECT_BEACON });
    await waitFor(() => expect(titleField()).toHaveValue("Half typed"));
    expect(loadWorkItemDraft(SLUG)?.title).toBe("Half typed");
  });

  it("treats a role-bearing row without identifier or archive flag as creatable", async () => {
    const h = setup(
      {},
      {
        projects: [{ id: PROJECT_BEACON, name: "Beacon", memberRole: 15 }],
        initialProjectId: PROJECT_BEACON,
      }
    );
    await userEvent.setup().type(titleField(), "Bare row");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(h.calls.some((call) => call.url.endsWith(`/projects/${PROJECT_BEACON}/issues/`))).toBe(true);
  });

  it("omits a row that carries no role at all from the create list", async () => {
    const h = setup({}, { projects: [{ id: PROJECT_ATLAS, name: "Atlas" }] });
    expect(screen.getByText(/Join a project as a member or admin/)).toBeInTheDocument();
    await waitFor(() => expect(h.sent).toHaveLength(0));
  });

  it("keeps the same visit when its own state changes while open", async () => {
    const user = userEvent.setup();
    const h = setup();
    await user.type(titleField(), "Still here");
    // A state change re-runs the effect with the same visit key; the
    // typed title must survive rather than reset to the kept draft.
    await user.click(await screen.findByRole("button", { name: "Runs on: Local pod" }));
    await waitFor(() => expect(titleField()).toHaveValue("Still here"));
    expect(h.onOpenChange).not.toHaveBeenCalled();
  });

  it("keeps the typed title when the parent re-renders with a fresh projects array", async () => {
    const user = userEvent.setup();
    const h = setup();
    await user.type(titleField(), "Untouched");
    // The shell rebuilds the project list on every poll; a new array
    // identity re-runs the visit effect without starting a new visit.
    h.view.rerender(
      <QueryClientProvider client={h.queryClient}>
        <WorkItemCreateDialog
          open
          workspaceSlug={SLUG}
          projects={PROJECTS.map((project) => ({ ...project }))}
          onOpenChange={h.onOpenChange}
        />
      </QueryClientProvider>
    );
    await waitFor(() => expect(titleField()).toHaveValue("Untouched"));
    expect(screen.getByRole("dialog", { name: "Create new work item" })).toBeInTheDocument();
  });

  it("hides the form again when the parent closes the dialog", () => {
    const h = setup();
    expect(screen.getByPlaceholderText("Title")).toBeInTheDocument();
    h.view.rerender(
      <QueryClientProvider client={h.queryClient}>
        <WorkItemCreateDialog open={false} workspaceSlug={SLUG} projects={PROJECTS} onOpenChange={h.onOpenChange} />
      </QueryClientProvider>
    );
    expect(screen.queryByPlaceholderText("Title")).not.toBeInTheDocument();
  });
});

describe("WorkItemCreateDialog title rules (ISS-118)", () => {
  it("blocks an empty or whitespace title with an inline error", async () => {
    const user = userEvent.setup();
    const h = setup();
    save();
    expect(await screen.findByText("Give the work item a title.")).toBeInTheDocument();
    await user.type(titleField(), "   ");
    save();
    expect(screen.getByText("Give the work item a title.")).toBeInTheDocument();
    expect(h.sent).toHaveLength(0);
  });

  it("rejects a 256-character title", async () => {
    setup();
    fireEvent.change(titleField(), { target: { value: "n".repeat(256) } });
    save();
    expect(await screen.findByText(/255/)).toBeInTheDocument();
    expect(screen.getByRole("dialog", { name: "Create new work item" })).toBeInTheDocument();
  });

  it("posts the trimmed title and the set fields, then closes", async () => {
    const user = userEvent.setup();
    const h = setup();
    await user.type(titleField(), "  Fresh report  ");
    save();
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    expect(posts(h.sent)[0]).toEqual({ name: "Fresh report", ...DEFAULT_TARGET });
    expect(h.onCreated).toHaveBeenCalledWith(CREATED_ID);
    // ISS-131: the landed create announces itself with its action toast.
    expect(await screen.findByText("Work item created successfully")).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "View work item" })).toHaveAttribute("href", "/acme/browse/ATL-7/");
    expect(h.calls.some((call) => call.url.endsWith(`/projects/${PROJECT_ATLAS}/issues/`))).toBe(true);
  });

  it("submits once while the first create is still in flight", async () => {
    const user = userEvent.setup();
    const h = setup({ createDelayMs: 60 });
    await user.type(titleField(), "One request only");
    // Click Save twice in the same tick: the second submit arrives while
    // the first write is pending and must not queue another create.
    const saveButton = screen.getByRole("button", { name: "Save" });
    fireEvent.click(saveButton);
    fireEvent.click(saveButton);
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    expect(posts(h.sent)).toHaveLength(1);
  });

  it("offers the created item as a new-tab view and a copy action", async () => {
    const user = userEvent.setup();
    setup({}, { projectIdentifier: "ATL" });
    await user.type(titleField(), "Linked report");
    save();
    expect(await screen.findByRole("link", { name: "View work item" })).toHaveAttribute("href", "/acme/browse/ATL-7/");
    expect(screen.getByRole("button", { name: "Copy link" })).toBeInTheDocument();
  });

  it("accepts the next submit once the in-flight create failed", async () => {
    const user = userEvent.setup();
    const h = setup({ createStatus: 400 });
    await user.type(titleField(), "Try again");
    save();
    await waitFor(() => expect(notifyError).toHaveBeenCalled());
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(2));
  });

  it("re-arms submit after an inline title refusal", async () => {
    const user = userEvent.setup();
    const h = setup();
    // A blank title is refused without writing; typing a title and
    // submitting again must go through (the in-flight guard resets).
    save();
    expect(await screen.findByText("Give the work item a title.")).toBeInTheDocument();
    await user.type(titleField(), "Second try");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toEqual({ name: "Second try", ...DEFAULT_TARGET });
  });

  it("keeps the form open and toasts when the create fails", async () => {
    const user = userEvent.setup();
    const h = setup({ createStatus: 400 });
    await user.type(titleField(), "Fresh report");
    save();
    await waitFor(() => expect(notifyError).toHaveBeenCalled());
    expect(h.onOpenChange).not.toHaveBeenCalled();
    expect(titleField()).toHaveValue("Fresh report");
  });

  it("shows an execution-target refusal in place without toasting", async () => {
    const user = userEvent.setup();
    setup({
      createStatus: 400,
      createErrorBody: {
        assigned_runner_id: ["That runner belongs to another project."],
        code: "runner_wrong_project",
      },
      runners: [DIALOG_RUNNER],
    });
    await user.type(titleField(), "Needs a runner");
    await user.click(await screen.findByRole("button", { name: "Runs on: Local pod" }));
    await user.click(await screen.findByRole("option", { name: /gpu-box/ }));
    save();
    await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("That runner belongs to another project."));
    expect(notifyError).not.toHaveBeenCalled();
  });

  it("clears the execution refusal once the target changes", async () => {
    const user = userEvent.setup();
    setup({
      createStatus: 400,
      createErrorBody: {
        assigned_runner_id: ["That runner belongs to another project."],
        code: "runner_wrong_project",
      },
      runners: [DIALOG_RUNNER],
    });
    await user.type(titleField(), "Needs a runner");
    await user.click(await screen.findByRole("button", { name: "Runs on: Local pod" }));
    await user.click(await screen.findByRole("option", { name: /gpu-box/ }));
    save();
    await waitFor(() => expect(screen.getByRole("alert")).toBeInTheDocument());
    await user.click(screen.getByRole("button", { name: /gpu-box/ }));
    await user.click(await screen.findByRole("option", { name: /Local pod/ }));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("clears the execution refusal when the project changes", async () => {
    const user = userEvent.setup();
    setup({
      createStatus: 400,
      createErrorBody: {
        assigned_runner_id: ["That runner belongs to another project."],
        code: "runner_wrong_project",
      },
      runners: [DIALOG_RUNNER],
    });
    await user.type(titleField(), "Needs a runner");
    await user.click(await screen.findByRole("button", { name: "Runs on: Local pod" }));
    await user.click(await screen.findByRole("option", { name: /gpu-box/ }));
    save();
    await waitFor(() => expect(screen.getByRole("alert")).toBeInTheDocument());
    await user.click(screen.getByRole("button", { name: "Atlas" }));
    await user.click(await screen.findByRole("option", { name: "Beacon" }));
    await waitFor(() => expect(screen.getByText("Beacon")).toBeInTheDocument());
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });
});

describe("WorkItemCreateDialog full field strip (ISS-117)", () => {
  it("posts the state, target, priority, member and label strip", async () => {
    const user = userEvent.setup();
    const h = setup({
      estimateSystem: true,
      projects: {
        [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas", {
          cycle_view: true,
          module_view: true,
          estimate: STATE_ID,
        }),
        [PROJECT_BEACON]: projectDetail(PROJECT_BEACON, "Beacon"),
      },
    });
    await waitFor(() => expect(screen.getByRole("button", { name: "Cycle" })).toBeInTheDocument());
    await waitFor(() => expect(screen.getByText("Estimate")).toBeInTheDocument());
    await user.type(titleField(), "Everything at once");

    await user.click(await screen.findByRole("button", { name: "State: Todo" }));
    await user.click(await screen.findByRole("option", { name: "Todo" }));

    await user.click(await screen.findByRole("button", { name: "Runs on: Local pod" }));
    await user.click(await screen.findByRole("option", { name: /Local pod/ }));

    await user.click(screen.getByRole("button", { name: "Priority: None" }));
    await user.click(await screen.findByRole("option", { name: "High" }));

    await user.click(screen.getByRole("button", { name: "Assignees" }));
    // The seeded directory member is the signed-in user.
    await user.click(await screen.findByRole("option", { name: "You" }));

    await user.click(screen.getByRole("button", { name: "Labels" }));
    await user.click(await screen.findByTestId(/label-picker-option/));

    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toMatchObject({
      name: "Everything at once",
      state_id: STATE_ID,
      priority: "high",
      assignee_ids: [WORKSPACE_ID],
      label_ids: [STATE_ID],
    });
  });

  it("posts the dates and the estimate from the strip", async () => {
    const user = userEvent.setup();
    const h = setup({
      estimateSystem: true,
      projects: {
        [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas", {
          cycle_view: true,
          module_view: true,
          estimate: STATE_ID,
        }),
        [PROJECT_BEACON]: projectDetail(PROJECT_BEACON, "Beacon"),
      },
    });
    await waitFor(() => expect(screen.getByText("Estimate")).toBeInTheDocument());
    await user.type(titleField(), "Placed and estimated");

    await user.click(await screen.findByRole("button", { name: "Runs on: Local pod" }));
    await user.click(await screen.findByRole("option", { name: /Local pod/ }));

    const inMonthDays = (): HTMLButtonElement[] =>
      Array.from(document.querySelectorAll<HTMLButtonElement>('[data-day][data-in-month="true"]'));
    await user.click(screen.getByRole("button", { name: "Start date" }));
    await waitFor(() => expect(inMonthDays().length).toBeGreaterThan(12));
    const startDay = inMonthDays()[3]!;
    const startIso = startDay.dataset.day as string;
    await user.click(startDay);

    await user.click(screen.getByRole("button", { name: "Due date" }));
    await waitFor(() => expect(inMonthDays().length).toBeGreaterThan(12));
    const dueDay = inMonthDays().find((day) => (day.dataset.day as string) > startIso)!;
    const dueIso = dueDay.dataset.day as string;
    await user.click(dueDay);

    await user.click(screen.getByRole("button", { name: "Estimate" }));
    await user.click(await screen.findByRole("option", { name: "3" }));

    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toMatchObject({
      name: "Placed and estimated",
      start_date: startIso,
      target_date: dueIso,
      estimate_point: PARENT_ID,
      assigned_pod_id: PARENT_ID,
      agent_executor: "local_runner",
    });
  });

  it("posts the cycle and module picks as bridge writes, not create fields", async () => {
    const user = userEvent.setup();
    const h = setup({
      projects: {
        [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas", { cycle_view: true, module_view: true }),
        [PROJECT_BEACON]: projectDetail(PROJECT_BEACON, "Beacon"),
      },
    });
    await waitFor(() => expect(screen.getByRole("button", { name: "Cycle" })).toBeInTheDocument());
    await user.type(titleField(), "Sprint and module");

    await user.click(screen.getByRole("button", { name: "Cycle" }));
    await user.click((await screen.findAllByRole("option", { name: "Sprint 4" }))[0]!);

    await user.click(screen.getByRole("button", { name: "Modules" }));
    await user.click((await screen.findAllByRole("option", { name: "Checkout" }))[0]!);

    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toMatchObject({ name: "Sprint and module" });
    // The create endpoint takes no cycle or module: both attach after
    // the row exists, through their bridge writes (ISS-117).
    expect(posts(h.sent)[0]).not.toHaveProperty("cycle_id");
    expect(posts(h.sent)[0]).not.toHaveProperty("module_ids");
    await waitFor(() =>
      expect(h.calls.some((call) => call.url.endsWith(`/cycles/${PARENT_ID}/cycle-issues/`))).toBe(true)
    );
    await waitFor(() => expect(h.calls.some((call) => call.url.endsWith(`/issues/${CREATED_ID}/modules/`))).toBe(true));
    const cycleCall = h.calls.find((call) => call.url.endsWith(`/cycles/${PARENT_ID}/cycle-issues/`));
    expect(cycleCall?.body).toEqual({ issues: [CREATED_ID] });
    const moduleCall = h.calls.find((call) => call.url.endsWith(`/issues/${CREATED_ID}/modules/`));
    expect(moduleCall?.body).toEqual({ modules: [PARENT_ID] });
  });

  it("keeps the created row and says so when the cycle attach fails", async () => {
    const user = userEvent.setup();
    const h = setup({
      membershipStatus: 500,
      projects: {
        [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas", { cycle_view: true }),
        [PROJECT_BEACON]: projectDetail(PROJECT_BEACON, "Beacon"),
      },
    });
    await waitFor(() => expect(screen.getByRole("button", { name: "Cycle" })).toBeInTheDocument());
    await user.type(titleField(), "Placed later");
    await user.click(screen.getByRole("button", { name: "Cycle" }));
    await user.click((await screen.findAllByRole("option", { name: "Sprint 4" }))[0]!);
    save();
    await waitFor(() =>
      expect(notifyError).toHaveBeenCalledWith("Work item created, but not placed", expect.any(String))
    );
    expect(posts(h.sent)).toHaveLength(1);
    expect(h.onCreated).toHaveBeenCalledWith(CREATED_ID);
  });
});

describe("WorkItemCreateDialog writing help (AGT-063)", () => {
  it("offers the description helper only when the instance holds an LLM key", async () => {
    setup({ instanceLlm: true });
    expect(await screen.findByRole("button", { name: AI_BUTTON_LABEL })).toBeInTheDocument();
  });

  it("hides the helper on a keyless instance even with a member provider key", async () => {
    setup({ assistant: { model_name: "pilot", has_api_key: true } });
    await waitFor(() => expect(screen.getByRole("heading", { name: CREATE_DIALOG_TITLE })).toBeInTheDocument());
    await waitFor(() => expect(screen.queryByRole("button", { name: AI_BUTTON_LABEL })).not.toBeInTheDocument());
  });

  it("hides the helper while the instance stays unprovisioned", async () => {
    setup({ instanceUnprovisioned: true });
    await waitFor(() => expect(screen.getByRole("heading", { name: CREATE_DIALOG_TITLE })).toBeInTheDocument());
    await waitFor(() => expect(screen.queryByRole("button", { name: AI_BUTTON_LABEL })).not.toBeInTheDocument());
  });
});

describe("WorkItemCreateDialog assistant titles (ISS-118)", () => {
  it("generates the title from the description before posting", async () => {
    vi.mocked(generateAssistantTitle).mockResolvedValue({ title: "  Named by the assistant  " });
    const user = userEvent.setup();
    const h = setup({
      assistant: { model_name: "pilot", has_api_key: true },
      generate: { status: 200, body: { title: "  Named by the assistant  " } },
    });
    await waitFor(() => expect(h.calls.some((call) => call.url.includes("ai-assistant/config"))).toBe(true));
    await typeDescription(user, "Words about the work");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toEqual({
      name: "Named by the assistant",
      description_html: "<p>Words about the work</p>",
      ...DEFAULT_TARGET,
    });
  });

  it("refuses to generate without description text", async () => {
    const h = setup({ assistant: { model_name: "pilot", has_api_key: true } });
    // The config query lands a beat after its request; until then the
    // form cannot know an assistant is configured. Re-submitting is
    // harmless because nothing posts without a title.
    await waitFor(() => {
      save();
      expect(
        screen.getByText("Add a description first so the assistant has something to name it from.")
      ).toBeInTheDocument();
    });
    expect(h.sent).toHaveLength(0);
  });

  it("reports an empty assistant answer and keeps the form open", async () => {
    vi.mocked(generateAssistantTitle).mockResolvedValue({ title: "   " });
    const user = userEvent.setup();
    const h = setup({
      assistant: { model_name: "pilot", has_api_key: true },
      generate: { status: 200, body: { title: "   " } },
    });
    await waitFor(() => expect(h.calls.some((call) => call.url.includes("ai-assistant/config"))).toBe(true));
    await typeDescription(user, "Words");
    save();
    await waitFor(() =>
      expect(notifyError).toHaveBeenCalledWith("Couldn't generate a title", expect.stringContaining("no title"))
    );
    expect(h.sent).toHaveLength(0);
  });

  it("reports a failed generation and keeps the form open", async () => {
    vi.mocked(generateAssistantTitle).mockRejectedValue(new Error("offline"));
    const user = userEvent.setup();
    const h = setup({
      assistant: { model_name: "pilot", has_api_key: true },
      generate: { status: 500, body: {} },
    });
    await waitFor(() => expect(h.calls.some((call) => call.url.includes("ai-assistant/config"))).toBe(true));
    await typeDescription(user, "Words");
    save();
    await waitFor(() => expect(notifyError).toHaveBeenCalledWith("Couldn't generate a title", expect.any(String)));
    expect(h.sent).toHaveLength(0);
  });
});

describe("WorkItemCreateDialog Create more (ISS-119)", () => {
  it("names the switch once for assistive tech", async () => {
    setup();
    expect(screen.getAllByRole("switch", { name: "Create more" })).toHaveLength(1);
    expect(screen.getByText("Create more")).toHaveAttribute("aria-hidden", "true");
  });

  it("keeps the dialog open, clears the form, keeps the project and refocuses", async () => {
    const user = userEvent.setup();
    const h = setup({}, { initialProjectId: PROJECT_BEACON });
    await user.click(screen.getByRole("switch", { name: "Create more" }));
    await user.type(titleField(), "First item");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    await waitFor(() => expect(titleField()).toHaveValue(""));
    expect(h.onOpenChange).not.toHaveBeenCalled();
    expect(screen.getByText("Beacon")).toBeInTheDocument();
    await waitFor(() => expect(titleField()).toHaveFocus());
    await user.type(titleField(), "Second item");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(2));
    expect(posts(h.sent)[1]).toEqual({ name: "Second item", ...DEFAULT_TARGET });
  });

  it("does not fire onCreated while Create more is on (parents unmount on it)", async () => {
    const user = userEvent.setup();
    const h = setup();
    await user.click(screen.getByRole("switch", { name: "Create more" }));
    await user.type(titleField(), "First item");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    await waitFor(() => expect(titleField()).toHaveValue(""));
    expect(h.onCreated).not.toHaveBeenCalled();
    expect(h.onOpenChange).not.toHaveBeenCalled();
  });

  it("clears the description editor between items", async () => {
    const user = userEvent.setup();
    const h = setup();
    await user.click(screen.getByRole("switch", { name: "Create more" }));
    await user.type(titleField(), "First item");
    await typeDescription(user, "Words for the first");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    const description = await screen.findByRole("textbox", { name: "Description" });
    await waitFor(() => expect(description).toHaveValue(""));
    await user.type(titleField(), "Second item");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(2));
    expect(posts(h.sent)[1]).toEqual({ name: "Second item", ...DEFAULT_TARGET });
  });
});

function podRow(id: string, name: string, isDefault: boolean): Record<string, unknown> {
  return {
    id,
    name,
    description: "",
    is_default: isDefault,
    workspace: WORKSPACE_ID,
    project: PROJECT_ATLAS,
    project_identifier: "ATL",
    created_by: null,
    runner_count: 1,
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:00Z",
  };
}

describe("WorkItemCreateDialog default pod (NEWPIDASH-23)", () => {
  it("preselects the project's default pod and sends it with a title-only create", async () => {
    const h = setup({ pods: [podRow(TYPE_ONE, "Spare pod", false), podRow(PARENT_ID, "Local pod", true)] });
    expect(await screen.findByRole("button", { name: "Runs on: Local pod" })).toBeInTheDocument();
    fireEvent.change(titleField(), { target: { value: "Only a title" } });
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toEqual({
      name: "Only a title",
      assigned_pod_id: PARENT_ID,
      assigned_runner_id: null,
      agent_executor: "local_runner",
    });
  });

  it("falls back to the first pod when none is marked default", async () => {
    const h = setup({ pods: [podRow(TYPE_ONE, "First pod", false), podRow(TYPE_TWO, "Second pod", false)] });
    expect(await screen.findByRole("button", { name: "Runs on: First pod" })).toBeInTheDocument();
    fireEvent.change(titleField(), { target: { value: "No default" } });
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toMatchObject({ assigned_pod_id: TYPE_ONE, agent_executor: "local_runner" });
  });

  it("leaves the target empty for a project without pods", async () => {
    const h = setup({ pods: [] });
    await waitFor(() => expect(h.calls.some((call) => call.url.includes("/runners/pods/"))).toBe(true));
    fireEvent.change(titleField(), { target: { value: "No pods" } });
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toEqual({ name: "No pods" });
    expect(screen.getByRole("button", { name: "Runs on" })).toBeInTheDocument();
  });

  it("keeps a different pick instead of the default", async () => {
    const user = userEvent.setup();
    const h = setup({ pods: [podRow(PARENT_ID, "Local pod", true), podRow(TYPE_ONE, "Spare pod", false)] });
    await user.click(await screen.findByRole("button", { name: "Runs on: Local pod" }));
    await user.click(await screen.findByRole("option", { name: /Spare pod/ }));
    fireEvent.change(titleField(), { target: { value: "Picked" } });
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toMatchObject({ assigned_pod_id: TYPE_ONE });
  });

  it("re-applies the default after a Create more reset", async () => {
    const user = userEvent.setup();
    const h = setup({ pods: [podRow(PARENT_ID, "Local pod", true), podRow(TYPE_ONE, "Spare pod", false)] });
    await user.click(screen.getByRole("switch", { name: "Create more" }));
    await user.click(await screen.findByRole("button", { name: "Runs on: Local pod" }));
    await user.click(await screen.findByRole("option", { name: /Spare pod/ }));
    fireEvent.change(titleField(), { target: { value: "First item" } });
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    await waitFor(() => expect(titleField()).toHaveValue(""));
    expect(await screen.findByRole("button", { name: "Runs on: Local pod" })).toBeInTheDocument();
    fireEvent.change(titleField(), { target: { value: "Second item" } });
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(2));
    expect(posts(h.sent)[1]).toMatchObject({ name: "Second item", assigned_pod_id: PARENT_ID });
  });

  it("re-defaults to the new project's pod after a project switch", async () => {
    const user = userEvent.setup();
    const h = setup({
      podsByProject: {
        [PROJECT_ATLAS]: [podRow(PARENT_ID, "Atlas pod", true)],
        [PROJECT_BEACON]: [podRow(TYPE_TWO, "Beacon pod", true)],
      },
    });
    expect(await screen.findByRole("button", { name: "Runs on: Atlas pod" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Atlas" }));
    await user.click(await screen.findByRole("option", { name: "Beacon" }));
    expect(await screen.findByRole("button", { name: "Runs on: Beacon pod" })).toBeInTheDocument();
    fireEvent.change(titleField(), { target: { value: "Moved" } });
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toMatchObject({ assigned_pod_id: TYPE_TWO });
  });

  it("offers no agent row and defaults to the pod even when the project's legacy default is an agent", async () => {
    const user = userEvent.setup();
    const h = setup({
      projects: {
        [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas", {
          default_agent_executor: "cloud_agent",
          agent_executor_options: [{ kind: "cloud_agent", available: true, reason_code: "", deprecated: true }],
        }),
        [PROJECT_BEACON]: projectDetail(PROJECT_BEACON, "Beacon"),
      },
    });
    await user.click(await screen.findByRole("button", { name: "Runs on: Local pod" }));
    expect(screen.queryByRole("option", { name: /Open Dash Cloud Agent/ })).not.toBeInTheDocument();
    await user.keyboard("{Escape}");
    fireEvent.change(titleField(), { target: { value: "Runner project" } });
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toMatchObject({ assigned_pod_id: PARENT_ID, agent_executor: "local_runner" });
  });

  it("does not count the preselected pod as work for the discard guard", async () => {
    const h = setup();
    expect(await screen.findByRole("button", { name: "Runs on: Local pod" })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    expect(h.onOpenChange).toHaveBeenCalledWith(false);
    expect(screen.queryByText("Save this draft?")).not.toBeInTheDocument();
  });
});

describe("WorkItemCreateDialog discard guard (ISS-120)", () => {
  it("closes silently when the form holds nothing", async () => {
    const h = setup();
    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    expect(h.onOpenChange).toHaveBeenCalledWith(false);
    expect(screen.queryByText("Save this draft?")).not.toBeInTheDocument();
  });

  it("closes silently when an untouched listing prefill is discarded (NEWPIDASH-143)", async () => {
    const h = setup(
      {},
      {
        initialValues: {
          stateId: STATE_ID,
          priority: "high",
          assigneeIds: ["member-1"],
          labelIds: ["label-1"],
          targetDate: "2026-12-01",
        },
      }
    );
    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    expect(h.onOpenChange).toHaveBeenCalledWith(false);
    expect(screen.queryByText("Save this draft?")).not.toBeInTheDocument();
  });

  it("closes silently on Escape for an untouched listing prefill (NEWPIDASH-143)", async () => {
    const h = setup({}, { initialValues: { stateId: STATE_ID } });
    fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    expect(screen.queryByText("Save this draft?")).not.toBeInTheDocument();
  });

  it("asks before discarding a dirty form and saves the sanitized draft", async () => {
    const user = userEvent.setup();
    const h = setup();
    await user.type(titleField(), "Draft me");
    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    expect(await screen.findByText("Save this draft?")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Save to Drafts" }));
    await waitFor(() =>
      expect(posts(h.sent)[0]).toEqual({ name: "Draft me", project_id: PROJECT_ATLAS, description_html: "" })
    );
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
  });

  it("discards without saving from the prompt", async () => {
    const user = userEvent.setup();
    const h = setup();
    await user.type(titleField(), "Throw me away");
    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    await screen.findByText("Save this draft?");
    const prompt = screen.getByRole("dialog", { name: "Save this draft?" });
    await user.click(within(prompt).getByRole("button", { name: "Discard" }));
    expect(h.onOpenChange).toHaveBeenCalledWith(false);
    expect(h.sent).toHaveLength(0);
  });

  it("forgets the kept title when the prompt discards", async () => {
    const user = userEvent.setup();
    const h = setup();
    await user.type(titleField(), "Gone for good");
    expect(loadWorkItemDraft(SLUG)?.title).toBe("Gone for good");
    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    const prompt = await screen.findByRole("dialog", { name: "Save this draft?" });
    await user.click(within(prompt).getByRole("button", { name: "Discard" }));
    // Discard means discard: the next open must start blank rather than
    // restore the title the user just threw away (ISS-120).
    expect(loadWorkItemDraft(SLUG)).toBeNull();
    expect(h.onOpenChange).toHaveBeenCalledWith(false);
  });

  it("also forgets the kept title when Escape is confirmed as discard", async () => {
    const user = userEvent.setup();
    setup();
    await user.type(titleField(), "Escape me");
    fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
    const prompt = await screen.findByRole("dialog", { name: "Save this draft?" });
    await user.click(within(prompt).getByRole("button", { name: "Discard" }));
    expect(loadWorkItemDraft(SLUG)).toBeNull();
  });

  it("refuses to close while a description upload is still running", async () => {
    const user = userEvent.setup();
    const h = setup({ uploadDelayMs: 300 });
    await user.type(titleField(), "Busy body");
    fireEvent.change(screen.getByLabelText("Attach an image to the description"), {
      target: { files: [new File(["b"], "shot.png", { type: "image/png" })] },
    });
    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    // The panel's own upload sits outside the dialog's write state; the
    // close is refused and nothing is dropped (ISS-125).
    expect(notifyError).toHaveBeenCalledWith("Couldn't close the form", expect.stringMatching(/still processing/));
    expect(h.onOpenChange).not.toHaveBeenCalled();
    expect(screen.queryByText("Save this draft?")).not.toBeInTheDocument();
    // Once the upload settles the same click closes as usual.
    await waitFor(() => expect(screen.getByLabelText("Attach an image to the description")).not.toBeDisabled(), {
      timeout: 3000,
    });
    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    expect(await screen.findByText("Save this draft?")).toBeInTheDocument();
  });

  it("refuses Escape too while a description upload is still running", async () => {
    const user = userEvent.setup();
    const h = setup({ uploadDelayMs: 300 });
    await user.type(titleField(), "Busy escape");
    fireEvent.change(screen.getByLabelText("Attach an image to the description"), {
      target: { files: [new File(["b"], "shot.png", { type: "image/png" })] },
    });
    fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
    expect(notifyError).toHaveBeenCalledWith("Couldn't close the form", expect.any(String));
    expect(h.onOpenChange).not.toHaveBeenCalled();
    expect(screen.queryByText("Save this draft?")).not.toBeInTheDocument();
    expect(await screen.findByRole("textbox", { name: "Description" })).toBeInTheDocument();
  });

  it("returns to the form on Cancel and keeps the values", async () => {
    const user = userEvent.setup();
    const h = setup();
    await user.type(titleField(), "Keep me");
    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    const prompt = await screen.findByRole("dialog", { name: "Save this draft?" });
    await user.click(within(prompt).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByText("Save this draft?")).not.toBeInTheDocument());
    expect(h.onOpenChange).not.toHaveBeenCalled();
    expect(titleField()).toHaveValue("Keep me");
  });

  it("keeps the prompt open and explains a failed draft write", async () => {
    const user = userEvent.setup();
    setup({ draftStatus: 500 });
    await user.type(titleField(), "Draft me");
    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    await user.click(await screen.findByRole("button", { name: "Save to Drafts" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(/didn't save/);
    expect(screen.getByText("Save this draft?")).toBeInTheDocument();
  });

  it("links a state-bound draft to the project so it can be promoted", async () => {
    // The server validates the state and parent against the project in
    // the request body and stores it on the draft; without it a draft
    // holding a state fails to save (ISS-120, ISS-138/ISS-139).
    const user = userEvent.setup();
    const h = setup({}, { initialProjectId: PROJECT_BEACON });
    await user.type(titleField(), "State draft");
    await user.click(await screen.findByRole("button", { name: "State: Todo" }));
    await user.click(await screen.findByRole("option", { name: "Todo" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "State: Todo" })).toBeInTheDocument());
    await user.click(screen.getByRole("button", { name: "Save to Drafts" }));
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toEqual({
      name: "State draft",
      project_id: PROJECT_BEACON,
      description_html: "",
      state_id: STATE_ID,
    });
  });

  it("saves a draft inline from the footer", async () => {
    const user = userEvent.setup();
    const h = setup();
    await user.type(titleField(), "Draft inline");
    await user.click(screen.getByRole("button", { name: "Save to Drafts" }));
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    expect(posts(h.sent)[0]).toEqual({ name: "Draft inline", project_id: PROJECT_ATLAS, description_html: "" });
  });

  it("toasts when the inline draft fails and keeps the form", async () => {
    const user = userEvent.setup();
    const h = setup({ draftStatus: 500 });
    await user.type(titleField(), "Draft inline");
    await user.click(screen.getByRole("button", { name: "Save to Drafts" }));
    await waitFor(() => expect(notifyError).toHaveBeenCalledWith("Couldn't save the draft", expect.any(String)));
    expect(h.onOpenChange).not.toHaveBeenCalled();
  });

  it("asks on Escape and on the close control too", async () => {
    const user = userEvent.setup();
    setup();
    await user.type(titleField(), "Dirty");
    fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
    expect(await screen.findByText("Save this draft?")).toBeInTheDocument();
  });

  it("closes from the close control on a clean form", async () => {
    const h = setup();
    fireEvent.click(screen.getByRole("button", { name: "Close dialog" }));
    expect(h.onOpenChange).toHaveBeenCalledWith(false);
  });
});

describe("WorkItemCreateDialog keep-as-draft confirmation (DRAFT-005/006)", () => {
  it("confirms a kept draft, refreshes the drafts list and resets the kept title", async () => {
    const user = userEvent.setup();
    const h = setup();
    const invalidate = vi.spyOn(h.queryClient, "invalidateQueries");
    await user.type(titleField(), "Kept draft");
    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    await screen.findByText("Save this draft?");
    await user.click(screen.getByRole("button", { name: "Save to Drafts" }));
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    expect(notifySuccess).toHaveBeenCalledWith("Draft saved", expect.stringMatching(/drafts/));
    expect(invalidate).toHaveBeenCalledWith({ queryKey: draftKeys.all(SLUG) });
    expect(loadWorkItemDraft(SLUG)).toBeNull();
  });

  it("stores a whitespace title as Untitled when the guard keeps the draft", async () => {
    const user = userEvent.setup();
    const h = setup();
    fireEvent.change(titleField(), { target: { value: "   " } });
    await typeDescription(user, "Body without a name");
    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    await screen.findByText("Save this draft?");
    await user.click(screen.getByRole("button", { name: "Save to Drafts" }));
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toMatchObject({ name: "Untitled" });
    expect(h.onOpenChange).toHaveBeenCalledWith(false);
  });
});

describe("WorkItemCreateDialog description content (ISS-127)", () => {
  it("posts an image-only description uploaded into an empty body", async () => {
    const user = userEvent.setup();
    const upload = vi.spyOn(globalThis, "fetch").mockResolvedValue({ ok: true, status: 200 } as Response);
    const h = setup();
    await user.type(titleField(), "Shot");
    fireEvent.change(screen.getByLabelText("Attach an image to the description"), {
      target: { files: [new File(["b"], "shot.png", { type: "image/png" })] },
    });
    await waitFor(() => expect(screen.getByLabelText("Attach an image to the description")).not.toBeDisabled());
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toMatchObject({
      name: "Shot",
      description_html: expect.stringContaining("<img"),
    });
    upload.mockRestore();
  });
});

describe("WorkItemCreateDialog duplicate seam (ISS-121)", () => {
  it("shows no duplicate surface in this build", async () => {
    const user = userEvent.setup();
    const h = setup();
    await user.type(titleField(), "Seeded duplicate title");
    await new Promise((resolve) => globalThis.setTimeout(resolve, 50));
    expect(screen.queryByText(/possible duplicate/i)).not.toBeInTheDocument();
    expect(screen.queryByRole("complementary", { name: "Possible duplicates" })).not.toBeInTheDocument();
    expect(h.calls.some((call) => call.url.includes("duplicate"))).toBe(false);
  });

  it("finds the near-duplicate title the cloud leg seeds", async () => {
    edition.flags[ISSUE_DEDUPE_FLAG] = true;
    const user = userEvent.setup();
    setup();
    // The transport seeds "Parent work"; the typed word is a rephrasing of
    // it, which is what §23 expects the cloud leg to surface (ISS-121).
    await user.type(titleField(), "parent");
    expect(await screen.findByRole("button", { name: "1 possible duplicate" }, { timeout: 4000 })).toBeInTheDocument();
    delete edition.flags[ISSUE_DEDUPE_FLAG];
  });

  it("surfaces the panel when the edition flag turns the seam on", async () => {
    edition.flags[ISSUE_DEDUPE_FLAG] = true;
    const user = userEvent.setup();
    const h = setup();
    await user.type(titleField(), "Parent work");
    const count = await screen.findByRole("button", { name: "1 possible duplicate" }, { timeout: 4000 });
    await user.click(count);
    expect(screen.getByRole("complementary", { name: "Possible duplicates" })).toBeInTheDocument();
    expect(h.calls.some((call) => call.url.includes("/search-issues/"))).toBe(true);
    delete edition.flags[ISSUE_DEDUPE_FLAG];
  });
});

const DONE_STATE = "923e4567-e89b-12d3-a456-426614174009";

const TWO_STATES = [
  {
    id: STATE_ID,
    project_id: PROJECT_ATLAS,
    workspace_id: WORKSPACE_ID,
    name: "Todo",
    color: "#5e6ad2",
    group: "unstarted",
    default: true,
    description: "",
    sequence: 1,
  },
  {
    id: DONE_STATE,
    project_id: PROJECT_ATLAS,
    workspace_id: WORKSPACE_ID,
    name: "Done",
    color: "#2f9e5b",
    group: "completed",
    default: false,
    description: "",
    sequence: 2,
  },
];

describe("WorkItemCreateDialog workflow gate (ISS-233)", () => {
  function registerClosedDone(): void {
    registerEditionIssuesProviders({
      workflowRules: {
        refusal: ({ toStateId }) => (toStateId === DONE_STATE ? { reason: "Finish the review first" } : null),
      },
    });
  }

  it("keeps every create state open in the community build", async () => {
    const user = userEvent.setup();
    const h = setup({ states: TWO_STATES }, { initialValues: { stateId: DONE_STATE } });
    registerClosedDone();
    await user.type(titleField(), "Started elsewhere");
    await user.click(await screen.findByRole("button", { name: "State: Done" }));
    const done = await screen.findByRole("option", { name: /Done/ });
    expect(done).toBeEnabled();
    await user.keyboard("{Escape}");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toMatchObject({ name: "Started elsewhere", state_id: DONE_STATE });
  });

  it("greys a create state the rules refuse, on the same rules a picker uses", async () => {
    edition.flags[WORKFLOW_FLAG] = true;
    registerClosedDone();
    const user = userEvent.setup();
    setup({ states: TWO_STATES });
    await user.type(titleField(), "New work");
    await user.click(await screen.findByRole("button", { name: "State: Todo" }));
    const done = await screen.findByRole("option", { name: /Done/ });
    expect(done).toBeDisabled();
    expect(done).toHaveTextContent("Finish the review first");
    expect(screen.getByRole("option", { name: /Todo/ })).toBeEnabled();
  });

  it("refuses to post a create whose chosen state the rules deny", async () => {
    edition.flags[WORKFLOW_FLAG] = true;
    registerClosedDone();
    const user = userEvent.setup();
    // A prefill can hand the form a state the picker never let through.
    const h = setup({ states: TWO_STATES }, { initialValues: { stateId: DONE_STATE } });
    await user.type(titleField(), "Seeded into a closed state");
    save();
    expect(await screen.findByRole("alert")).toHaveTextContent("Finish the review first");
    expect(h.calls.some((call) => call.method === "POST")).toBe(false);
    expect(h.onOpenChange).not.toHaveBeenCalledWith(false);
  });

  it("clears the refusal once a different state is picked", async () => {
    edition.flags[WORKFLOW_FLAG] = true;
    registerClosedDone();
    const user = userEvent.setup();
    const h = setup({ states: TWO_STATES }, { initialValues: { stateId: DONE_STATE } });
    await user.type(titleField(), "Moved to an open state");
    save();
    expect(await screen.findByRole("alert")).toBeInTheDocument();
    await user.click(await screen.findByRole("button", { name: "State: Done" }));
    await user.click(await screen.findByRole("option", { name: /Todo/ }));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toMatchObject({ state_id: STATE_ID });
  });
});

describe("WorkItemCreateDialog parent picker (ISS-122)", () => {
  it("searches after the debounce, links results and sets the parent id", async () => {
    const user = userEvent.setup();
    const h = setup();
    await user.click(screen.getByRole("button", { name: "Add parent" }));
    const search = await screen.findByRole("searchbox", { name: "Search work items" });
    await user.type(search, "par");
    await waitFor(() => expect(h.calls.some((call) => call.url.includes("search=par"))).toBe(true), { timeout: 3000 });
    await waitFor(() => expect(screen.getByText("Parent work")).toBeInTheDocument(), { timeout: 3000 });
    const link = screen.getByRole("link", { name: "Open ATL-12 in a new tab" });
    expect(link).toHaveAttribute("href", `/${SLUG}/browse/ATL-12`);
    expect(link).toHaveAttribute("target", "_blank");
    await user.click(screen.getByRole("button", { name: /ATL-12/ }));
    const tag = await screen.findByTestId("parent-tag");
    expect(tag).toHaveTextContent("ATL-12");
    expect(tag).toHaveTextContent("Parent work");
    await user.type(titleField(), "Child item");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toMatchObject({ name: "Child item", parent_id: PARENT_ID });
    const requests = h.calls.filter((call) => call.url.includes("/search-issues/"));
    expect(requests[0]?.url).toContain("parent=true");
    expect(requests.at(-1)?.url).toContain("search=par");
  });

  it("removes a chosen parent", async () => {
    const user = userEvent.setup();
    const h = setup();
    await user.click(screen.getByRole("button", { name: "Add parent" }));
    await user.click(await screen.findByRole("button", { name: /ATL-12/ }));
    await user.click(await screen.findByRole("button", { name: "Remove parent ATL-12" }));
    expect(screen.queryByTestId("parent-tag")).not.toBeInTheDocument();
    await user.type(titleField(), "No parent");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toEqual({ name: "No parent", ...DEFAULT_TARGET });
  });
});

describe("WorkItemCreateDialog project selector (ISS-123)", () => {
  it("applies the listing prefill, including the section's cycle membership", async () => {
    const user = userEvent.setup();
    const h = setup(
      {
        projects: {
          [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas", { cycle_view: true }),
        },
      },
      { initialValues: { priority: "high", cycleId: PARENT_ID } }
    );
    await waitFor(() => expect(screen.getByRole("heading", { name: CREATE_DIALOG_TITLE })).toBeInTheDocument());
    await user.type(titleField(), "From the section");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toMatchObject({ name: "From the section", priority: "high" });
    await waitFor(() =>
      expect(h.calls.some((call) => call.url.endsWith(`/cycles/${PARENT_ID}/cycle-issues/`))).toBe(true)
    );
  });

  it("applies a due-date section prefill to the form and the create payload", async () => {
    const user = userEvent.setup();
    const h = setup({}, { initialValues: { stateId: STATE_ID, targetDate: "2026-12-01" } });
    await waitFor(() => expect(screen.getByRole("heading", { name: CREATE_DIALOG_TITLE })).toBeInTheDocument());
    expect(screen.getByRole("button", { name: "Due date: Dec 1, 2026" })).toHaveTextContent("Dec 1, 2026");
    await user.type(titleField(), "Dated from the section");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toMatchObject({
      name: "Dated from the section",
      state_id: STATE_ID,
      target_date: "2026-12-01",
    });
  });

  it("lists cycles, modules and estimate only when the project enables them", async () => {
    const setupWith = (overrides: Record<string, unknown>) =>
      setup({
        estimateSystem: true,
        projects: {
          [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas", overrides),
          [PROJECT_BEACON]: projectDetail(PROJECT_BEACON, "Beacon", overrides),
        },
      });
    setupWith({ cycle_view: true, module_view: true, estimate: STATE_ID });
    await waitFor(() => expect(screen.getByRole("button", { name: "Cycle" })).toBeInTheDocument());
    expect(screen.getByRole("button", { name: "Modules" })).toBeInTheDocument();
    expect(screen.getByText("Estimate")).toBeInTheDocument();
  });

  it("sends a dead session in the project picker to sign-in wording, not a load failure", async () => {
    // NEWFRONT-1039: on a killed session the picker said "Couldn't load
    // projects.", which reads as a broken feature; the popup must name the
    // session instead, and the expiry layer still moves the store.
    const user = userEvent.setup();
    useSessionStore.setState({ status: "authenticated", returnUrl: null });
    setup({ projectsStatus: 401 }, {}, { seedPicker: false });
    fireEvent.click(screen.getByRole("button", { name: "Atlas" }));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Your session has ended. Sign in again to load projects.");
    expect(alert).not.toHaveTextContent("Couldn't load projects.");
    expect(useSessionStore.getState().status).toBe("expired");
    void user;
  });

  it("names the picked project before the picker's own read resolves", async () => {
    // A cold visit never seeds the picker cache; the dialog already
    // knows the create-permission rows, so the trigger must read the
    // project name rather than "Select project" (ISS-117/ISS-123).
    const h = setup({}, { initialProjectId: PROJECT_BEACON }, { seedPicker: false });
    expect(screen.getByRole("button", { name: "Beacon" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Select project" })).not.toBeInTheDocument();
    expect(h.calls.some((call) => call.url.endsWith("/projects/"))).toBe(false);
  });

  it("hides them for a project without the features", async () => {
    setup();
    await waitFor(() => expect(screen.getByText("Atlas")).toBeInTheDocument());
    expect(screen.queryByText("Cycle")).not.toBeInTheDocument();
    expect(screen.queryByText("Modules")).not.toBeInTheDocument();
    expect(screen.queryByText("Estimate")).not.toBeInTheDocument();
  });

  it("hides the estimate field without a project link, even when systems exist", async () => {
    // EST-018: gating reads the project link, not the systems list.
    setup({ estimateSystem: true });
    await waitFor(() => expect(screen.getByText("Atlas")).toBeInTheDocument());
    expect(screen.queryByText("Estimate")).not.toBeInTheDocument();
  });

  it("names the stored estimate in an edit before the popup opens", async () => {
    // EST-017: the dialog preloads the active system when the row already
    // holds a point, so the closed trigger names it (never "None") without
    // opening the picker.
    const { props } = editProps({ estimate_point: PARENT_ID });
    setup(
      {
        estimateSystem: true,
        projects: {
          [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas", { estimate: STATE_ID }),
        },
        issueDetail: detailRow("<p>stored words</p>", { estimate_point: PARENT_ID }),
      },
      props
    );
    await waitFor(() => expect(screen.getByRole("button", { name: "Estimate: 3" })).toBeInTheDocument());
  });

  it("keeps the Atlas target when the picker cannot offer a guest row", async () => {
    const user = userEvent.setup();
    const h = setup();
    await user.type(titleField(), "Stays in Atlas");
    fireEvent.click(screen.getByRole("button", { name: "Atlas" }));
    const list = await screen.findByRole("listbox", { name: "Projects" });
    // The dialog's change handler is the last gate: a guest row can
    // neither be picked nor become the submit target (ISS-123).
    expect(within(list).queryByRole("option", { name: /Guestland/ })).not.toBeInTheDocument();
    await user.keyboard("{Escape}");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(h.calls.some((call) => call.url.endsWith(`/projects/${PROJECT_GUEST}/issues/`))).toBe(false);
  });

  it("hides guest and archived projects from the selector", async () => {
    const user = userEvent.setup();
    setup();
    await user.click(screen.getByRole("button", { name: "Atlas" }));
    const list = await screen.findByRole("listbox", { name: "Projects" });
    expect(within(list).getByRole("option", { name: /Beacon/ })).toBeInTheDocument();
    expect(within(list).queryByRole("option", { name: /Guestland/ })).not.toBeInTheDocument();
    expect(within(list).queryByRole("option", { name: /Archive/ })).not.toBeInTheDocument();
  });

  it("resets dependent fields and keeps the title when the project changes", async () => {
    const user = userEvent.setup();
    const h = setup();
    await user.type(titleField(), "Stays");
    await typeDescription(user, "Old project words");
    await user.click(await screen.findByRole("button", { name: "State: Todo" }));
    await user.click(await screen.findByRole("option", { name: "Todo" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "State: Todo" })).toBeInTheDocument());
    await user.click(screen.getByRole("button", { name: "Atlas" }));
    // Picking the project that is already selected keeps the form as it is.
    await user.click(await screen.findByRole("option", { name: "Atlas" }));
    await waitFor(() => expect(screen.queryByRole("listbox")).not.toBeInTheDocument());
    await user.click(screen.getByRole("button", { name: "Atlas" }));
    await user.click(await screen.findByRole("option", { name: "Beacon" }));
    await waitFor(() => expect(screen.getByText("Beacon")).toBeInTheDocument());
    expect(titleField()).toHaveValue("Stays");
    // The editor reads its content once at mount, so the reset must give
    // it a fresh surface (ISS-123).
    const description = await screen.findByRole("textbox", { name: "Description" });
    await waitFor(() => expect(description).toHaveValue(""));
    expect(await screen.findByRole("button", { name: "State: Todo" })).toBeInTheDocument();
    expect(loadWorkItemDraft(SLUG)?.projectId).toBe(PROJECT_BEACON);
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toEqual({ name: "Stays", ...DEFAULT_TARGET });
    expect(h.calls.some((call) => call.url.endsWith(`/projects/${PROJECT_BEACON}/issues/`))).toBe(true);
  });
});

describe("WorkItemCreateDialog timeouts", () => {
  it("times out through the shared helper", async () => {
    vi.mocked(generateAssistantTitle).mockImplementation(() =>
      withTimeout(new Promise<{ title: string }>(() => undefined), 10)
    );
    const user = userEvent.setup();
    const h = setup({ assistant: { model_name: "pilot", has_api_key: true } });
    await waitFor(() => expect(h.calls.some((call) => call.url.includes("ai-assistant/config"))).toBe(true));
    await typeDescription(user, "Words");
    save();
    await waitFor(
      () =>
        expect(notifyError).toHaveBeenCalledWith("Couldn't generate a title", expect.stringContaining("took too long")),
      { timeout: 5000 }
    );
    expect(h.sent.filter((entry) => (entry as { name?: string }).name !== undefined)).toHaveLength(0);
  });
});

describe("WorkItemCreateDialog preset parent (ISS-175)", () => {
  const preset = { id: PARENT_ID, name: "Parent work", identifier: "ATL", sequenceId: 12 };

  it("seeds the parent and keeps it after Create more", async () => {
    const user = userEvent.setup();
    const h = setup({}, { initialProjectId: PROJECT_ATLAS, initialParent: preset });
    const tag = await screen.findByTestId("parent-tag");
    expect(tag).toHaveTextContent("ATL-12");
    await user.click(screen.getByRole("switch", { name: "Create more" }));
    await user.type(titleField(), "First child");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toMatchObject({ name: "First child", parent_id: PARENT_ID });
    await waitFor(() => expect(titleField()).toHaveValue(""));
    expect(screen.getByTestId("parent-tag")).toHaveTextContent("ATL-12");
    await user.type(titleField(), "Second child");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(2));
    expect(posts(h.sent)[1]).toMatchObject({ name: "Second child", parent_id: PARENT_ID });
  });

  it("locks the project and the parent when asked", async () => {
    setup(
      {},
      { initialProjectId: PROJECT_ATLAS, initialParent: preset, lockedProjectId: PROJECT_ATLAS, lockedParent: true }
    );
    expect(screen.getByRole("button", { name: "Atlas" })).toBeDisabled();
    expect(await screen.findByRole("button", { name: "Remove parent ATL-12" })).toBeDisabled();
  });

  it("offers only the locked project", async () => {
    setup({}, { initialProjectId: PROJECT_ATLAS, lockedProjectId: PROJECT_ATLAS });
    expect(screen.getByRole("button", { name: "Atlas" })).toBeDisabled();
    expect(screen.queryByRole("button", { name: "Beacon" })).not.toBeInTheDocument();
  });

  it("clears the form back to no parent on Create more without a preset", async () => {
    const user = userEvent.setup();
    const h = setup({}, { initialProjectId: PROJECT_ATLAS });
    await user.click(screen.getByRole("button", { name: "Add parent" }));
    await user.click(await screen.findByRole("button", { name: /ATL-12/ }));
    expect(screen.getByTestId("parent-tag")).toBeInTheDocument();
    await user.click(screen.getByRole("switch", { name: "Create more" }));
    await user.type(titleField(), "One");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    await waitFor(() => expect(titleField()).toHaveValue(""));
    expect(screen.queryByTestId("parent-tag")).not.toBeInTheDocument();
    await user.type(titleField(), "Two");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(2));
    expect(posts(h.sent)[1]).toEqual({ name: "Two", ...DEFAULT_TARGET });
  });
});

const EDIT_ID = "a23e4567-e89b-12d3-a456-42661417400a";
const DIALOG_RUNNER_ID = "b23e4567-e89b-12d3-a456-42661417400b";

const DIALOG_RUNNER = {
  id: DIALOG_RUNNER_ID,
  name: "gpu-box",
  status: "online",
  host_label: "pilot-desktop",
  provisioning: "manual",
  os: "linux",
  arch: "x86_64",
  runner_version: "1.2.3",
  dev_metadata: {},
  protocol_version: 4,
  capabilities: [],
  last_heartbeat_at: "2026-01-01T00:00:00Z",
  owner: WORKSPACE_ID,
  dev_machine: null,
  dev_machine_detail: null,
  visibility: 0,
  pod: PARENT_ID,
  pod_detail: {
    id: PARENT_ID,
    name: "Local pod",
    is_default: true,
    project: PROJECT_ATLAS,
    project_identifier: "ATL",
  },
  live_state: null,
  enrolled_at: "2026-01-01T00:00:00Z",
  revoked_at: null,
  revoked_reason: "",
  created_at: "2026-01-01T00:00:00Z",
  updated_at: "2026-01-01T00:00:00Z",
  assignable: true,
  not_assignable_code: "",
  is_busy: false,
  queue_depth: 0,
};
const CYCLE_ID = "b23e4567-e89b-12d3-a456-42661417400b";
const MODULE_ID = "c23e4567-e89b-12d3-a456-42661417400c";

/** A stored row the modal may open for editing. */
function editRow(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    id: EDIT_ID,
    name: "Existing work",
    description_html: "<p>stored words</p>",
    state_id: STATE_ID,
    priority: "medium",
    assignee_ids: [],
    label_ids: [],
    start_date: null,
    target_date: null,
    cycle_id: PARENT_ID,
    module_ids: [PARENT_ID],
    estimate_point: null,
    parent_id: null,
    ...overrides,
  };
}

function editProps(overrides: Record<string, unknown> = {}) {
  const onChanged = vi.fn();
  return {
    onChanged,
    props: {
      edit: {
        kind: "issue" as const,
        id: EDIT_ID,
        projectId: PROJECT_ATLAS,
        snapshot: editRow(overrides),
        onChanged,
      },
    },
  };
}

/** The detail endpoint's full row for an edit (ISS-126). */
function detailRow(descriptionHtml: string, overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    ...editRow({ description_html: descriptionHtml }),
    sort_order: 1,
    completed_at: null,
    sequence_id: 9,
    project_id: PROJECT_ATLAS,
    sub_issues_count: null,
    attachment_count: null,
    link_count: null,
    created_at: "2024-01-02T03:04:05Z",
    updated_at: "2024-02-03T04:05:06Z",
    created_by: null,
    updated_by: null,
    is_draft: false,
    archived_at: null,
    complexity_score: 0,
    agent_executor: null,
    is_synced: false,
    is_subscribed: false,
    agent_ticker: null,
    agent_status: null,
    relations_summary: { blocked_by: [], blocking: [] },
    has_open_blockers: false,
    ...overrides,
  };
}

/** The PATCH bodies this run sent, in order. */
function patches(calls: Array<{ url: string; method: string; body: unknown }>): unknown[] {
  return calls.filter((call) => call.method === "PATCH").map((call) => call.body);
}

describe("WorkItemCreateDialog edit-mode workflow gate (ISS-233)", () => {
  it("gates an edited row's states from the state it opened with", async () => {
    edition.flags[WORKFLOW_FLAG] = true;
    registerEditionIssuesProviders({
      workflowRules: { refusal: ({ fromStateId }) => (fromStateId === STATE_ID ? { reason: "Locked here" } : null) },
    });
    const user = userEvent.setup();
    const h = setup(
      { states: TWO_STATES },
      {
        edit: {
          kind: "issue",
          id: "623e4567-e89b-12d3-a456-426614174099",
          projectId: PROJECT_ATLAS,
          snapshot: {
            id: "623e4567-e89b-12d3-a456-426614174099",
            name: "Existing work",
            state_id: STATE_ID,
            priority: "none",
            assignee_ids: [],
            label_ids: [],
            parent_id: null,
          },
        },
      }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Existing work"));
    await user.click(await screen.findByRole("button", { name: "State: Todo" }));
    const done = await screen.findByRole("option", { name: /Done/ });
    expect(done).toBeDisabled();
    expect(done).toHaveTextContent("Locked here");
    expect(h.calls.some((call) => call.method === "PATCH")).toBe(false);
  });
});

describe("WorkItemCreateDialog edit mode (ISS-126)", () => {
  it("opens the stored row with a fixed project and the update heading", async () => {
    const { props } = editProps({ description_html: "" });
    setup(
      {
        issueDetail: detailRow("<p>stored words</p>"),
      },
      props
    );
    expect(screen.getByRole("dialog", { name: "Update work item" })).toBeInTheDocument();
    await waitFor(() => expect(titleField()).toHaveValue("Existing work"));
    // The list snapshot carries no body; the editor shows the detail read,
    // which a title-only save must treat as unchanged (ISS-126).
    await waitFor(() => expect(screen.getByRole("textbox", { name: "Description" })).toHaveValue("stored words"));
    expect(screen.getByRole("button", { name: "Atlas" })).toBeDisabled();
    expect(screen.queryByRole("button", { name: "Save to Drafts" })).not.toBeInTheDocument();
    expect(screen.queryByRole("group", { name: "Create more" })).not.toBeInTheDocument();
  });

  it("sends only the fields that changed", async () => {
    const user = userEvent.setup();
    const { onChanged, props } = editProps({ description_html: "" });
    const h = setup({ issueDetail: detailRow("<p>stored words</p>") }, props);
    await waitFor(() => expect(titleField()).toHaveValue("Existing work"));
    await waitFor(() => expect(screen.getByRole("textbox", { name: "Description" })).toHaveValue("stored words"));
    await user.clear(titleField());
    await user.type(titleField(), "Renamed work");
    save();
    await waitFor(() => expect(patches(h.calls)).toHaveLength(1));
    // The fetched body is not an edit: only the title travels.
    expect(patches(h.calls)[0]).toEqual({ name: "Renamed work" });
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    expect(onChanged).toHaveBeenCalled();
    expect(notifySuccess).toHaveBeenCalledWith("Work item updated successfully");
  });

  it("sends nothing for an untouched form but still closes", async () => {
    const { props } = editProps();
    const h = setup({}, props);
    await waitFor(() => expect(titleField()).toHaveValue("Existing work"));
    save();
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    expect(patches(h.calls)).toEqual([]);
  });

  it("shows the stored branch and expands Advanced without sending a change (ISS-128)", async () => {
    const { props } = editProps();
    const h = setup({ issueDetail: detailRow("<p>stored words</p>", { git_work_branch: "team/stored" }) }, props);
    await waitFor(() => expect(titleField()).toHaveValue("Existing work"));
    await waitFor(() => expect(screen.getByLabelText("Work branch")).toHaveValue("team/stored"));
    save();
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    expect(patches(h.calls)).toEqual([]);
  });

  it("sends a changed stored branch (ISS-128)", async () => {
    const { props } = editProps();
    const h = setup({ issueDetail: detailRow("<p>stored words</p>", { git_work_branch: "team/stored" }) }, props);
    await waitFor(() => expect(screen.getByLabelText("Work branch")).toHaveValue("team/stored"));
    fireEvent.change(screen.getByLabelText("Work branch"), { target: { value: "team/next" } });
    save();
    await waitFor(() => expect(patches(h.calls)).toHaveLength(1));
    expect(patches(h.calls)[0]).toEqual({ git_work_branch: "team/next" });
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
  });

  it("clears a stored branch when the field is emptied (ISS-128)", async () => {
    const user = userEvent.setup();
    const { props } = editProps();
    const h = setup({ issueDetail: detailRow("<p>stored words</p>", { git_work_branch: "team/stored" }) }, props);
    await waitFor(() => expect(screen.getByLabelText("Work branch")).toHaveValue("team/stored"));
    await user.clear(screen.getByLabelText("Work branch"));
    save();
    await waitFor(() => expect(patches(h.calls)).toHaveLength(1));
    expect(patches(h.calls)[0]).toEqual({ git_work_branch: "" });
  });

  it("keeps branch text typed before the detail read lands (ISS-128)", async () => {
    let release = (): void => {};
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    const { props } = editProps();
    const h = setup(
      { issueDetailGate: gate, issueDetail: detailRow("<p>stored words</p>", { git_work_branch: "team/stored" }) },
      props
    );
    await waitFor(() => expect(titleField()).toHaveValue("Existing work"));
    expect(screen.queryByLabelText("Work branch")).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Advanced — git" }));
    const field = screen.getByLabelText("Work branch");
    fireEvent.change(field, { target: { value: "mine/typed" } });
    expect(field).toHaveValue("mine/typed");
    release();
    await waitFor(() => expect(screen.getByRole("textbox", { name: "Description" })).toHaveValue("stored words"));
    // The late read must not overwrite what the user already typed...
    expect(screen.getByLabelText("Work branch")).toHaveValue("mine/typed");
    save();
    await waitFor(() => expect(patches(h.calls)).toHaveLength(1));
    // ...but it is still the baseline, so the edit travels as a change.
    expect(patches(h.calls)[0]).toEqual({ git_work_branch: "mine/typed" });
  });

  it("sends an image uploaded into an empty description", async () => {
    const upload = vi.spyOn(globalThis, "fetch").mockResolvedValue({ ok: true, status: 200 } as Response);
    const { props } = editProps({ description_html: "" });
    const h = setup({ issueDetail: detailRow("") }, props);
    await waitFor(() => expect(titleField()).toHaveValue("Existing work"));
    await waitFor(() => expect(screen.getByRole("textbox", { name: "Description" })).toHaveValue(""));
    fireEvent.change(screen.getByLabelText("Attach an image to the description"), {
      target: { files: [new File(["b"], "shot.png", { type: "image/png" })] },
    });
    await waitFor(() => expect(screen.getByLabelText("Attach an image to the description")).not.toBeDisabled());
    save();
    // The upload's completion PATCH carries no body; wait for the issue PATCH.
    const issuePatch = () => h.calls.find((call) => call.method === "PATCH" && /\/issues\/[^/]+\/$/.test(call.url));
    await waitFor(() => expect(issuePatch()).toBeDefined());
    // A picture-only body is a real description; it must not be dropped
    // before the PATCH (ISS-127).
    expect(issuePatch()?.body).toEqual({ description_html: expect.stringContaining("<img") });
    upload.mockRestore();
  });

  it("reconciles a swapped cycle and added module after the write", async () => {
    const user = userEvent.setup();
    const { props } = editProps({ cycle_id: null, module_ids: [] });
    const h = setup(
      { projects: { [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas", { cycle_view: true, module_view: true }) } },
      props
    );
    await waitFor(() => expect(screen.getByRole("button", { name: "Cycle" })).toBeInTheDocument());
    await user.click(screen.getByRole("button", { name: "Cycle" }));
    await user.click((await screen.findAllByRole("option", { name: "Sprint 4" }))[0]!);
    await user.click(screen.getByRole("button", { name: "Modules" }));
    await user.click((await screen.findAllByRole("option", { name: "Checkout" }))[0]!);
    await user.clear(titleField());
    await user.type(titleField(), "Moved bridges");
    save();
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    expect(patches(h.calls)).toEqual([{ name: "Moved bridges" }]);
    expect(h.calls.some((call) => call.method === "POST" && call.url.includes("/cycle-issues/"))).toBe(true);
    const modules = h.calls.find((call) => call.method === "POST" && call.url.includes(`/issues/${EDIT_ID}/modules/`));
    expect((modules?.body as { modules?: string[] } | undefined)?.modules).toHaveLength(1);
  });

  it("detaches the old cycle and module when they are cleared", async () => {
    const user = userEvent.setup();
    const { props } = editProps();
    const h = setup(
      { projects: { [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas", { cycle_view: true, module_view: true }) } },
      props
    );
    // The pickers name the stored rows from their cached lists.
    await waitFor(() => expect(screen.getByRole("button", { name: "Cycle: Sprint 4" })).toBeInTheDocument());
    await user.click(screen.getByRole("button", { name: "Cycle: Sprint 4" }));
    await user.click(await screen.findByRole("option", { name: "No cycle" }));
    await user.click(screen.getByRole("button", { name: "Modules: Checkout" }));
    await user.click((await screen.findAllByRole("option", { name: "Checkout" }))[0]!);
    save();
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    expect(h.calls.some((call) => call.method === "DELETE" && call.url.includes("/cycle-issues/"))).toBe(true);
    // The module clear travels through the same one-call diff: an empty
    // attach list plus the stored id to detach (ISS-124).
    const modules = h.calls.find((call) => call.method === "POST" && call.url.includes(`/issues/${EDIT_ID}/modules/`));
    expect(modules?.body).toEqual({ modules: [], removed_modules: [PARENT_ID] });
  });

  it("closes an edit without the discard prompt", async () => {
    const user = userEvent.setup();
    const { props } = editProps();
    const h = setup({}, props);
    await waitFor(() => expect(titleField()).toHaveValue("Existing work"));
    await user.type(titleField(), " plus words");
    await user.click(screen.getByRole("button", { name: "Discard" }));
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    expect(screen.queryByText("Save this draft?")).not.toBeInTheDocument();
  });

  it("keeps the modal open and toasts when the update fails", async () => {
    const user = userEvent.setup();
    const { onChanged, props } = editProps();
    const h = setup({ editStatus: 500 }, props);
    await waitFor(() => expect(titleField()).toHaveValue("Existing work"));
    await user.type(titleField(), "!");
    save();
    await waitFor(() => expect(notifyError).toHaveBeenCalledWith("Couldn't update the work item", expect.any(String)));
    expect(h.onOpenChange).not.toHaveBeenCalled();
    expect(onChanged).not.toHaveBeenCalled();
  });

  it("shows an execution-target refusal in place on edit", async () => {
    const user = userEvent.setup();
    const { onChanged, props } = editProps();
    const h = setup(
      {
        editStatus: 400,
        editErrorBody: {
          assigned_runner_id: ["That runner belongs to another project."],
          code: "runner_wrong_project",
        },
        runners: [DIALOG_RUNNER],
      },
      props
    );
    await waitFor(() => expect(titleField()).toHaveValue("Existing work"));
    await user.click(screen.getByRole("button", { name: "Runs on" }));
    await user.click(await screen.findByRole("option", { name: /gpu-box/ }));
    save();
    await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("That runner belongs to another project."));
    expect(notifyError).not.toHaveBeenCalled();
    expect(h.onOpenChange).not.toHaveBeenCalled();
    expect(onChanged).not.toHaveBeenCalled();
  });

  it("opens a draft edit without a project and PATCHes the draft", async () => {
    const user = userEvent.setup();
    const onChanged = vi.fn();
    const h = setup(
      {},
      {
        edit: {
          kind: "draft",
          id: "draft-1",
          projectId: PROJECT_ATLAS,
          snapshot: editRow({ name: "Draft title", description_html: "" }),
          onChanged,
        },
      }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Draft title"));
    await user.clear(titleField());
    await user.type(titleField(), "Draft renamed");
    save();
    await waitFor(() => expect(patches(h.calls)).toHaveLength(1));
    expect(patches(h.calls)[0]).toEqual({ name: "Draft renamed" });
    expect(h.calls.some((call) => call.url.includes("/draft-issues/draft-1/"))).toBe(true);
    expect(h.calls.some((call) => call.url.includes("/cycle-issues/"))).toBe(false);
  });

  it("sends a draft's cycle and module changes on the draft itself (ISS-124/126)", async () => {
    const user = userEvent.setup();
    const h = setup(
      { projects: { [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas", { cycle_view: true, module_view: true }) } },
      {
        edit: {
          kind: "draft",
          id: "draft-1",
          projectId: PROJECT_ATLAS,
          snapshot: editRow({ name: "Draft title", cycle_id: PARENT_ID, module_ids: [] }),
          onChanged: vi.fn(),
        },
      }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Draft title"));
    await waitFor(() => expect(screen.getByRole("button", { name: "Cycle: Sprint 4" })).toBeInTheDocument());
    // Clear the cycle and add a module: the draft serializer replaces
    // both sets, so the PATCH carries the complete values.
    await user.click(screen.getByRole("button", { name: "Cycle: Sprint 4" }));
    await user.click(await screen.findByRole("option", { name: "No cycle" }));
    await user.click(screen.getByRole("button", { name: "Modules" }));
    await user.click((await screen.findAllByRole("option", { name: "Checkout" }))[0]!);
    save();
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    const draftPatch = h.calls.find((call) => call.method === "PATCH" && call.url.includes("/draft-issues/draft-1/"));
    expect(draftPatch?.body).toMatchObject({ cycle_id: null });
    expect((draftPatch?.body as { module_ids?: string[] } | undefined)?.module_ids).toHaveLength(1);
    // Drafts never touch bridge endpoints.
    expect(h.calls.some((call) => call.url.includes("/cycle-issues/"))).toBe(false);
    expect(h.calls.some((call) => call.url.includes(`/issues/${EDIT_ID}/modules/`))).toBe(false);
  });
});

describe("WorkItemCreateDialog edit gate (INT-020)", () => {
  it("runs the gate before the write and hands back the changed fields", async () => {
    const user = userEvent.setup();
    const { props } = editProps({ description_html: "" });
    const saved = vi.fn();
    const gate = vi.fn(async () => {});
    const h = setup(
      { issueDetail: detailRow("<p>stored words</p>") },
      {
        ...props,
        editTitle: "Add APO-7 to project work items",
        editSaveLabel: "Add to project",
        onBeforeEditSubmit: gate,
        onEditSaved: saved,
      }
    );
    let patchesAtGate = -1;
    gate.mockImplementation(async () => {
      patchesAtGate = patches(h.calls).length;
    });

    expect(screen.getByRole("dialog", { name: "Add APO-7 to project work items" })).toBeInTheDocument();
    await waitFor(() => expect(titleField()).toHaveValue("Existing work"));
    await waitFor(() => expect(screen.getByRole("textbox", { name: "Description" })).toHaveValue("stored words"));
    await user.clear(titleField());
    await user.type(titleField(), "Renamed work");
    fireEvent.click(screen.getByRole("button", { name: "Add to project" }));

    await waitFor(() => expect(patches(h.calls)).toHaveLength(1));
    expect(gate).toHaveBeenCalledTimes(1);
    // The gate ran ahead of the work-item write.
    expect(patchesAtGate).toBe(0);
    expect(patches(h.calls)[0]).toEqual({ name: "Renamed work" });
    expect(saved).toHaveBeenCalledTimes(1);
    expect(saved).toHaveBeenCalledWith(["name"]);
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
  });

  it("aborts the submit and stays open when the gate rejects, then resubmits", async () => {
    const user = userEvent.setup();
    const { onChanged, props } = editProps({ description_html: "" });
    const saved = vi.fn();
    const gate = vi.fn(async (): Promise<void> => {
      throw new Error("no default state");
    });
    const h = setup(
      { issueDetail: detailRow("<p>stored words</p>") },
      {
        ...props,
        onBeforeEditSubmit: gate,
        onEditSaved: saved,
      }
    );

    await waitFor(() => expect(titleField()).toHaveValue("Existing work"));
    await waitFor(() => expect(screen.getByRole("textbox", { name: "Description" })).toHaveValue("stored words"));
    await user.clear(titleField());
    await user.type(titleField(), "Renamed work");
    save();
    await waitFor(() => expect(gate).toHaveBeenCalledTimes(1));
    expect(patches(h.calls)).toEqual([]);
    expect(saved).not.toHaveBeenCalled();
    expect(h.onOpenChange).not.toHaveBeenCalled();
    expect(onChanged).not.toHaveBeenCalled();

    // The gate heals: the same form resubmits and the save lands.
    gate.mockImplementation(async () => {});
    save();
    await waitFor(() => expect(patches(h.calls)).toHaveLength(1));
    expect(saved).toHaveBeenCalledWith(["name"]);
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
  });

  it("never fires the hand-back on close", async () => {
    const user = userEvent.setup();
    const { props } = editProps();
    const saved = vi.fn();
    const h = setup({}, { ...props, onEditSaved: saved });

    await waitFor(() => expect(titleField()).toHaveValue("Existing work"));
    await user.click(screen.getByRole("button", { name: "Discard" }));
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    expect(saved).not.toHaveBeenCalled();
  });

  it("ignores a submit when the snapshot cannot seed a baseline", async () => {
    const user = userEvent.setup();
    const gate = vi.fn(async () => {});
    const saved = vi.fn();
    const h = setup(
      {},
      {
        edit: { kind: "issue", id: EDIT_ID, projectId: PROJECT_ATLAS, snapshot: null, onChanged: vi.fn() },
        onBeforeEditSubmit: gate,
        onEditSaved: saved,
      }
    );

    // A title so validation passes and the submit reaches the edit write.
    await waitFor(() => expect(titleField()).toBeInTheDocument());
    await user.type(titleField(), "A title");
    fireEvent.submit(document.getElementById("work-item-create-form") as HTMLFormElement);
    await waitFor(() => expect(titleField()).toHaveValue("A title"));
    expect(gate).not.toHaveBeenCalled();
    expect(saved).not.toHaveBeenCalled();
    expect(patches(h.calls)).toEqual([]);
    expect(h.onOpenChange).not.toHaveBeenCalled();
  });
});

describe("WorkItemCreateDialog context prefill (ISS-124)", () => {
  it("seeds the cycle from the route and links it after create", async () => {
    const user = userEvent.setup();
    const h = setup(
      { projects: { [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas", { cycle_view: true, module_view: true }) } },
      { context: { cycleId: CYCLE_ID } }
    );
    await user.type(titleField(), "From a cycle");
    // The context surface keeps the membership pickers out of the form.
    expect(screen.queryByText("Cycle")).not.toBeInTheDocument();
    expect(screen.queryByText("Modules")).not.toBeInTheDocument();
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toEqual({ name: "From a cycle", ...DEFAULT_TARGET });
    await waitFor(() =>
      expect(h.calls.some((call) => call.url.includes(`/cycles/${CYCLE_ID}/cycle-issues/`))).toBe(true)
    );
    expect(h.calls.some((call) => call.url.includes("/modules/"))).toBe(false);
  });

  it("seeds the module from the route and links it after create", async () => {
    const user = userEvent.setup();
    const h = setup(
      { projects: { [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas", { cycle_view: true, module_view: true }) } },
      { context: { moduleId: MODULE_ID } }
    );
    await user.type(titleField(), "From a module");
    save();
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    const modules = h.calls.find((call) => call.url.includes(`/issues/${CREATED_ID}/modules/`));
    expect(modules?.body).toEqual({ modules: [MODULE_ID] });
    expect(h.calls.some((call) => call.url.includes("/cycle-issues/"))).toBe(false);
  });

  it("lets the route context win over a section prefill of the same membership", async () => {
    // A grouping section pre-fills its own cycle; opening from a cycle
    // page must still land the item on the page's cycle (ISS-011 vs
    // ISS-124), so context overwrites the listing value.
    const user = userEvent.setup();
    const h = setup(
      { projects: { [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas", { cycle_view: true }) } },
      { context: { cycleId: CYCLE_ID }, initialValues: { priority: "high", cycleId: PARENT_ID } }
    );
    await user.type(titleField(), "Route wins");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toMatchObject({ name: "Route wins", priority: "high" });
    await waitFor(() =>
      expect(h.calls.some((call) => call.url.includes(`/cycles/${CYCLE_ID}/cycle-issues/`))).toBe(true)
    );
    expect(h.calls.some((call) => call.url.includes(`/cycles/${PARENT_ID}/cycle-issues/`))).toBe(false);
  });

  it("ignores a listing prefill when an existing row is edited", async () => {
    // The section prefill belongs to new items only: an edit visit starts
    // from the stored row, so Save must not carry the section's values.
    const { props } = editProps();
    const h = setup({}, { ...props, initialValues: { priority: "urgent", stateId: STATE_ID } });
    await waitFor(() => expect(titleField()).toHaveValue("Existing work"));
    save();
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    expect(patches(h.calls)).toEqual([]);
  });

  it("reopens the project form without context", async () => {
    setup({}, { context: {} });
    await waitFor(() => expect(screen.getByRole("textbox", { name: "Description" })).toBeInTheDocument());
    expect(screen.queryByText("Cycle")).not.toBeInTheDocument();
  });
});

describe("WorkItemCreateDialog copy prefill (ISS-060)", () => {
  it("opens on the source row's fields under the copy title and creates", async () => {
    const h = setup(
      { projects: { [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas") } },
      {
        initialProjectId: PROJECT_ATLAS,
        copySeed: {
          title: "Fix login (copy)",
          snapshot: {
            id: "123e4567-e89b-12d3-a456-42661417400a",
            name: "Fix login",
            priority: "high",
            assignee_ids: [],
            label_ids: [PARENT_ID],
            module_ids: [],
          },
        },
      }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Fix login (copy)"));
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toMatchObject({
      name: "Fix login (copy)",
      priority: "high",
      label_ids: [PARENT_ID],
    });
  });

  it("still opens under the copy title when the seed's snapshot has no row", async () => {
    setup(
      { projects: { [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas") } },
      {
        initialProjectId: PROJECT_ATLAS,
        copySeed: { title: "Bare (copy)", snapshot: null },
      }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Bare (copy)"));
    expect(screen.getByRole("textbox", { name: "Description" })).toBeInTheDocument();
  });

  it("opens a copy outside any project context", async () => {
    setup(
      { projects: { [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas") } },
      { copySeed: { title: "Bare (copy)", snapshot: null } }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Bare (copy)"));
    expect(screen.getByRole("textbox", { name: "Description" })).toBeInTheDocument();
  });
});

describe("WorkItemCreateDialog context close and Create more (ISS-124/125)", () => {
  it("closes an untouched cycle-context form without offering a draft", async () => {
    const h = setup(
      { projects: { [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas", { cycle_view: true, module_view: true }) } },
      { context: { cycleId: CYCLE_ID } }
    );
    await waitFor(() => expect(screen.getByRole("textbox", { name: "Description" })).toBeInTheDocument());
    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    // The cycle came from the route, not the user: nothing to keep.
    expect(h.onOpenChange).toHaveBeenCalledWith(false);
    expect(screen.queryByText("Save this draft?")).not.toBeInTheDocument();
  });

  it("closes an untouched module-context form without offering a draft", async () => {
    const h = setup(
      { projects: { [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas", { cycle_view: true, module_view: true }) } },
      { context: { moduleId: MODULE_ID } }
    );
    await waitFor(() => expect(screen.getByRole("textbox", { name: "Description" })).toBeInTheDocument());
    fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
    expect(h.onOpenChange).toHaveBeenCalledWith(false);
    expect(screen.queryByText("Save this draft?")).not.toBeInTheDocument();
  });

  it("still asks once the user types inside a cycle-context form", async () => {
    const user = userEvent.setup();
    setup(
      { projects: { [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas", { cycle_view: true, module_view: true }) } },
      { context: { cycleId: CYCLE_ID } }
    );
    await user.type(titleField(), "Keep me");
    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    expect(await screen.findByText("Save this draft?")).toBeInTheDocument();
  });

  it("asks before discarding a cycle the user picked on a project page", async () => {
    const user = userEvent.setup();
    setup(
      { projects: { [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas", { cycle_view: true, module_view: true }) } },
      { initialProjectId: PROJECT_ATLAS }
    );
    await waitFor(() => expect(screen.getByRole("button", { name: "Cycle" })).toBeInTheDocument());
    await user.click(screen.getByRole("button", { name: "Cycle" }));
    await user.click((await screen.findAllByRole("option", { name: "Sprint 4" }))[0]!);
    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    expect(await screen.findByText("Save this draft?")).toBeInTheDocument();
  });

  it("asks before discarding a module the user picked on a project page", async () => {
    const user = userEvent.setup();
    setup(
      { projects: { [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas", { cycle_view: true, module_view: true }) } },
      { initialProjectId: PROJECT_ATLAS }
    );
    await waitFor(() => expect(screen.getByRole("button", { name: "Modules" })).toBeInTheDocument());
    await user.click(screen.getByRole("button", { name: "Modules" }));
    await user.click((await screen.findAllByRole("option", { name: "Checkout" }))[0]!);
    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    expect(await screen.findByText("Save this draft?")).toBeInTheDocument();
  });

  it("keeps the route cycle for the second item under Create more", async () => {
    const user = userEvent.setup();
    const h = setup(
      { projects: { [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas", { cycle_view: true, module_view: true }) } },
      { context: { cycleId: CYCLE_ID } }
    );
    await user.click(screen.getByRole("switch", { name: "Create more" }));
    await user.type(titleField(), "First in cycle");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    await waitFor(() => expect(titleField()).toHaveValue(""));
    await user.type(titleField(), "Second in cycle");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(2));
    await waitFor(() =>
      expect(h.calls.filter((call) => call.url.includes(`/cycles/${CYCLE_ID}/cycle-issues/`))).toHaveLength(2)
    );
  });

  it("keeps the route module for the second item under Create more", async () => {
    const user = userEvent.setup();
    const h = setup(
      { projects: { [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas", { cycle_view: true, module_view: true }) } },
      { context: { moduleId: MODULE_ID } }
    );
    await user.click(screen.getByRole("switch", { name: "Create more" }));
    await user.type(titleField(), "First in module");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    await waitFor(() => expect(titleField()).toHaveValue(""));
    await user.type(titleField(), "Second in module");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(2));
    await waitFor(() =>
      expect(
        h.calls.filter(
          (call) =>
            call.url.includes(`/issues/${CREATED_ID}/modules/`) &&
            (call.body as { modules?: string[] }).modules?.[0] === MODULE_ID
        )
      ).toHaveLength(2)
    );
  });
});

describe("WorkItemCreateDialog advanced git branch (ISS-128)", () => {
  it("starts collapsed and opens on request", async () => {
    const user = userEvent.setup();
    setup();
    expect(screen.queryByLabelText("Work branch")).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Advanced — git" }));
    expect(screen.getByLabelText("Work branch")).toBeInTheDocument();
  });

  it("rejects an illegal branch and keeps the form open", async () => {
    const user = userEvent.setup();
    const h = setup();
    await user.type(titleField(), "Branch guard");
    await user.click(screen.getByRole("button", { name: "Advanced — git" }));
    fireEvent.change(screen.getByLabelText("Work branch"), { target: { value: "bad branch!" } });
    expect(screen.getByText(/Use only letters, numbers/)).toBeInTheDocument();
    save();
    expect(screen.getByText(/Use only letters, numbers/)).toBeInTheDocument();
    expect(h.onOpenChange).not.toHaveBeenCalled();
    expect(posts(h.sent)).toHaveLength(0);
  });

  it("rejects a branch longer than the cap", async () => {
    const user = userEvent.setup();
    const h = setup();
    await user.type(titleField(), "Too long");
    await user.click(screen.getByRole("button", { name: "Advanced — git" }));
    fireEvent.change(screen.getByLabelText("Work branch"), { target: { value: "b".repeat(129) } });
    expect(screen.getByText(/128 characters/)).toBeInTheDocument();
    save();
    expect(posts(h.sent)).toHaveLength(0);
    expect(h.onOpenChange).not.toHaveBeenCalled();
  });

  it("sends a valid branch with the create", async () => {
    const user = userEvent.setup();
    const h = setup();
    await user.type(titleField(), "Branch here");
    await user.click(screen.getByRole("button", { name: "Advanced — git" }));
    fireEvent.change(screen.getByLabelText("Work branch"), { target: { value: "  team/feature-1  " } });
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toEqual({ name: "Branch here", git_work_branch: "team/feature-1", ...DEFAULT_TARGET });
  });

  it("counts a branch as draft-worthy work", async () => {
    const user = userEvent.setup();
    setup();
    await user.click(screen.getByRole("button", { name: "Advanced — git" }));
    fireEvent.change(screen.getByLabelText("Work branch"), { target: { value: "team/x" } });
    await user.click(screen.getByRole("button", { name: "Discard" }));
    expect(await screen.findByText("Save this draft?")).toBeInTheDocument();
  });
});

describe("WorkItemCreateDialog type seam (ISS-129)", () => {
  afterEach(() => {
    resetIssueTypeExtension();
  });

  it("renders no type, template or extra-property slots in this build", () => {
    setup();
    expect(screen.queryByText("Issue type")).not.toBeInTheDocument();
    expect(screen.queryByText("Template")).not.toBeInTheDocument();
    expect(screen.queryByText("Additional properties")).not.toBeInTheDocument();
  });

  it("renders the registered slots and applies a template prefill", async () => {
    const user = userEvent.setup();
    registerIssueTypeExtension({
      typePicker: () => <span data-testid="cloud-type">Type picker</span>,
      templatePicker: () => <span data-testid="cloud-template">Template picker</span>,
      additionalProperties: () => <span>Additional properties</span>,
    });
    setup();
    expect(screen.getByTestId("cloud-type")).toBeInTheDocument();
    expect(screen.getByTestId("cloud-template")).toBeInTheDocument();
    expect(screen.getByText("Additional properties")).toBeInTheDocument();
    void user;
  });

  it("applies a template's prefill to the form and the editor", async () => {
    function TemplatePicker(props: IssueTypeExtensionProps) {
      return (
        <button
          type="button"
          onClick={() =>
            props.onTemplateApply({
              name: "From template",
              descriptionHtml: "<p>template body</p>",
              priority: "high",
            })
          }
        >
          Template
        </button>
      );
    }
    registerIssueTypeExtension({ templatePicker: TemplatePicker });
    const user = userEvent.setup();
    const h = setup();
    await user.click(screen.getByRole("button", { name: "Template" }));
    await waitFor(() => expect(titleField()).toHaveValue("From template"));
    expect(screen.getByRole("textbox", { name: "Description" })).toHaveValue("template body");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toMatchObject({ name: "From template", priority: "high" });
  });

  it("seeds an issue edit's picker from the stored type and persists a change", async () => {
    function TypePicker(props: IssueTypeExtensionProps) {
      return (
        <div>
          <span data-testid="stub-type-id">{props.typeId ?? "none"}</span>
          <button type="button" onClick={() => props.onTypeChange(TYPE_TWO)}>
            Pick two
          </button>
        </div>
      );
    }
    registerIssueTypeExtension({ typePicker: TypePicker });
    const user = userEvent.setup();
    const { props } = editProps();
    const h = setup({ issueDetail: detailRow("<p>stored words</p>", { type_id: TYPE_ONE }) }, props);
    await waitFor(() => expect(titleField()).toHaveValue("Existing work"));
    await waitFor(() => expect(screen.getByTestId("stub-type-id")).toHaveTextContent(TYPE_ONE));
    await user.click(screen.getByRole("button", { name: "Pick two" }));
    save();
    await waitFor(() => expect(patches(h.calls)).toHaveLength(1));
    expect(patches(h.calls)[0]).toMatchObject({ type: TYPE_TWO });
  });

  it("leaves type out of the patch when the pick never moved", async () => {
    registerIssueTypeExtension({ typePicker: () => <span data-testid="stub-type">Type picker</span> });
    const user = userEvent.setup();
    const { props } = editProps();
    const h = setup({ issueDetail: detailRow("<p>stored words</p>", { type_id: TYPE_ONE }) }, props);
    await waitFor(() => expect(titleField()).toHaveValue("Existing work"));
    await user.clear(titleField());
    await user.type(titleField(), "Renamed work");
    save();
    await waitFor(() => expect(patches(h.calls)).toHaveLength(1));
    expect(patches(h.calls)[0]).toMatchObject({ name: "Renamed work" });
    expect(patches(h.calls)[0]).not.toHaveProperty("type");
  });

  it("keeps a pick made before the detail read lands", async () => {
    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    function TypePicker(props: IssueTypeExtensionProps) {
      return (
        <div>
          <span data-testid="stub-type-id">{props.typeId ?? "none"}</span>
          <button type="button" onClick={() => props.onTypeChange(TYPE_NINE)}>
            Pick nine
          </button>
        </div>
      );
    }
    registerIssueTypeExtension({ typePicker: TypePicker });
    const user = userEvent.setup();
    const { props } = editProps();
    const h = setup(
      { issueDetail: detailRow("<p>detail body</p>", { type_id: TYPE_ONE }), issueDetailGate: gate },
      props
    );
    await waitFor(() => expect(titleField()).toHaveValue("Existing work"));
    expect(screen.getByTestId("stub-type-id")).toHaveTextContent("none");
    await user.click(screen.getByRole("button", { name: "Pick nine" }));
    release();
    // The detail body proves the read landed; the pick must survive it.
    await waitFor(() => expect(screen.getByRole("textbox", { name: "Description" })).toHaveValue("detail body"));
    expect(screen.getByTestId("stub-type-id")).toHaveTextContent(TYPE_NINE);
    save();
    await waitFor(() => expect(patches(h.calls)).toHaveLength(1));
    expect(patches(h.calls)[0]).toMatchObject({ type: TYPE_NINE });
  });

  it("hides the type slots when editing a draft", async () => {
    registerIssueTypeExtension({ typePicker: () => <span data-testid="stub-type">Type picker</span> });
    setup(
      {},
      {
        draftId: "draft-1",
        edit: { kind: "draft", id: "draft-1", projectId: PROJECT_ATLAS, snapshot: editRow({ name: "Draft edit" }) },
      }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Draft edit"));
    expect(screen.queryByTestId("stub-type")).not.toBeInTheDocument();
  });

  it("hides the type slots when filing a draft", () => {
    registerIssueTypeExtension({ typePicker: () => <span data-testid="stub-type">Type picker</span> });
    setup({}, { draftSeed: { title: "", input: { name: null } } });
    expect(screen.queryByTestId("stub-type")).not.toBeInTheDocument();
  });
});

describe("WorkItemCreateDialog modal refresh (NEWPIDASH-361)", () => {
  afterEach(() => {
    resetIssueTypeExtension();
  });

  function StubTypePicker(props: IssueTypeExtensionProps): React.ReactElement {
    return (
      <div>
        <span data-testid="stub-type-id">{props.typeId ?? "none"}</span>
        <button type="button" onClick={() => props.onTypeChange(TYPE_ONE)}>
          Pick one
        </button>
      </div>
    );
  }

  function setupWithTypes(): { sent: unknown[] } {
    registerEditionIssuesProviders({
      workItemTypes: async () => [
        { id: TYPE_ONE, name: "Bug" },
        { id: TYPE_TWO, name: "Task", isDefault: true },
      ],
    });
    registerIssueTypeExtension({ typePicker: StubTypePicker });
    return setup();
  }

  it("renders the modal twice as wide and half again as tall, capped at the viewport", () => {
    setup();
    const dialog = screen.getByRole("dialog", { name: "Create new work item" });
    expect(dialog).toHaveClass("max-w-[min(84rem,calc(100vw-2rem))]");
    expect(dialog).toHaveClass("min-h-[min(44rem,calc(100dvh-2rem))]");
    // The kit default must not compete: two max-widths resolve to the
    // default in the Tailwind cascade, which is what kept this modal narrow.
    expect(dialog).not.toHaveClass("max-w-md");
  });

  it("renders the issue type as the last property chip", () => {
    registerIssueTypeExtension({ typePicker: StubTypePicker });
    setup();
    const row = screen.getByTestId("property-chips");
    expect(row.lastElementChild).toHaveAttribute("aria-label", "Issue type");
    expect(screen.getByTestId("stub-type-id")).toBeInTheDocument();
  });

  it("preselects the project default type and carries it in the payload", async () => {
    const user = userEvent.setup();
    const h = setupWithTypes();
    await waitFor(() => expect(screen.getByTestId("stub-type-id")).toHaveTextContent(TYPE_TWO));
    await user.type(titleField(), "Default typed");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toMatchObject({ type: TYPE_TWO });
  });

  it("keeps a user pick instead of re-applying the project default", async () => {
    const user = userEvent.setup();
    setupWithTypes();
    await waitFor(() => expect(screen.getByTestId("stub-type-id")).toHaveTextContent(TYPE_TWO));
    await user.click(screen.getByRole("button", { name: "Pick one" }));
    await waitFor(() => expect(screen.getByTestId("stub-type-id")).toHaveTextContent(TYPE_ONE));
  });

  it("re-defaults the type after a project switch instead of keeping the stale pick", async () => {
    const user = userEvent.setup();
    const TYPE_BEACON = "b23e4567-e89b-12d3-a456-426614174010";
    registerEditionIssuesProviders({
      workItemTypes: async (input: { workspaceSlug: string; projectId: string }) =>
        input.projectId === PROJECT_BEACON
          ? [{ id: TYPE_BEACON, name: "Beacon type", isDefault: true }]
          : [
              { id: TYPE_ONE, name: "Bug" },
              { id: TYPE_TWO, name: "Task", isDefault: true },
            ],
    });
    registerIssueTypeExtension({ typePicker: StubTypePicker });
    const h = setup();
    await waitFor(() => expect(screen.getByTestId("stub-type-id")).toHaveTextContent(TYPE_TWO));
    await user.click(screen.getByRole("button", { name: "Pick one" }));
    await waitFor(() => expect(screen.getByTestId("stub-type-id")).toHaveTextContent(TYPE_ONE));
    await user.click(screen.getByRole("button", { name: "Atlas" }));
    await user.click(await screen.findByRole("option", { name: "Beacon" }));
    await waitFor(() => expect(screen.getByTestId("stub-type-id")).toHaveTextContent(TYPE_BEACON));
    await user.type(titleField(), "Moved");
    save();
    await waitFor(() => expect(posts(h.sent)).toHaveLength(1));
    expect(posts(h.sent)[0]).toMatchObject({ type: TYPE_BEACON });
  });

  it("shows Field: Value tooltips on the property buttons", async () => {
    setup();
    const chip = await screen.findByRole("button", { name: "State: Todo" });
    fireEvent.focus(chip);
    fireEvent.mouseEnter(chip);
    expect(await screen.findByRole("tooltip")).toHaveTextContent(
      "State: Todo — The workflow stage this work item is in."
    );
  });
});

describe("WorkItemCreateDialog publish (ISS-130)", () => {
  it("links images uploaded for a draft to the issue it becomes", async () => {
    const user = userEvent.setup();
    const upload = vi.spyOn(globalThis, "fetch").mockResolvedValue({ ok: true, status: 200 } as Response);
    const h = setup(
      {},
      {
        draftId: "draft-1",
        edit: { kind: "draft", id: "draft-1", projectId: PROJECT_ATLAS, snapshot: editRow({ name: "Picture draft" }) },
      }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Picture draft"));
    fireEvent.change(screen.getByLabelText("Attach an image to the description"), {
      target: { files: [new File(["b"], "shot.png", { type: "image/png" })] },
    });
    await waitFor(() => expect(screen.getByLabelText("Attach an image to the description")).not.toBeDisabled());
    await user.click(screen.getByRole("button", { name: "Publish issue" }));
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    // The upload parked an asset against the draft; publishing links it
    // to the promoted issue so the picture is not orphaned (ISS-127/130).
    const attach = h.calls.find((call) => call.method === "POST" && call.url.endsWith("/bulk/"));
    expect(attach?.url).toContain(CREATED_ID);
    expect(attach?.body).toEqual({ asset_ids: ["asset-1"] });
    upload.mockRestore();
  });

  it("publishes a stored draft into its project", async () => {
    const user = userEvent.setup();
    const h = setup(
      {},
      {
        draftId: "draft-1",
        edit: {
          kind: "draft",
          id: "draft-1",
          projectId: PROJECT_ATLAS,
          snapshot: editRow({ name: "Draft to publish" }),
        },
      }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Draft to publish"));
    await user.click(screen.getByRole("button", { name: "Publish issue" }));
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    expect(notifySuccess).toHaveBeenCalledWith("Draft published to project.", expect.any(String));
    const promote = h.calls.find((call) => call.url.includes("/draft-to-issue/draft-1/"));
    expect(promote?.body).toMatchObject({ name: "Draft to publish", project_id: PROJECT_ATLAS });
    // The draft's cycle and modules travel with the promote; the endpoint
    // files the new issue in them rather than dropping the placement
    // (ISS-130).
    expect(promote?.body).toMatchObject({ cycle_id: PARENT_ID, module_ids: [PARENT_ID] });
  });

  it("refuses to publish a draft with no project", async () => {
    const user = userEvent.setup();
    const onChanged = vi.fn();
    const h = setup(
      {},
      {
        draftId: "draft-1",
        edit: { kind: "draft", id: "draft-1", projectId: null, snapshot: editRow({ name: "Loose draft" }), onChanged },
      },
      { seedPicker: false }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Loose draft"));
    await user.click(screen.getByRole("button", { name: "Publish issue" }));
    await waitFor(() =>
      expect(notifyError).toHaveBeenCalledWith(
        "Couldn't publish the draft",
        "Select a project before publishing this draft."
      )
    );
    expect(h.calls.some((call) => call.url.includes("/draft-to-issue/"))).toBe(false);
    expect(h.onOpenChange).not.toHaveBeenCalled();
  });

  it("reports a failed promote and keeps the form", async () => {
    const user = userEvent.setup();
    const h = setup(
      { publishStatus: 400 },
      {
        draftId: "draft-1",
        edit: { kind: "draft", id: "draft-1", projectId: PROJECT_ATLAS, snapshot: editRow({ name: "Retry" }) },
      }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Retry"));
    await user.click(screen.getByRole("button", { name: "Publish issue" }));
    await waitFor(() =>
      expect(notifyError).toHaveBeenCalledWith(
        "Couldn't publish the draft",
        "Pick a project this draft can move into, then try again."
      )
    );
    expect(h.onOpenChange).not.toHaveBeenCalled();
  });

  it("lets a project-less draft pick a project before publishing", async () => {
    const user = userEvent.setup();
    const h = setup(
      {},
      {
        draftId: "draft-1",
        edit: { kind: "draft", id: "draft-1", projectId: null, snapshot: editRow({ name: "Needs project" }) },
      },
      { seedPicker: false }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Needs project"));
    await user.click(screen.getByRole("button", { name: "Select project" }));
    await new Promise((resolve) => globalThis.setTimeout(resolve, 200));
    await user.click(await screen.findByRole("option", { name: /Beacon/ }));
    await user.click(screen.getByRole("button", { name: "Publish issue" }));
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    // The promote endpoint files under the draft's stored project, so the
    // picked one must be written to the draft first (ISS-130).
    const stored = h.calls.find((call) => call.method === "PATCH" && call.url.includes("/draft-issues/draft-1/"));
    expect(stored?.body).toEqual({ project_id: PROJECT_BEACON });
    const storedIndex = h.calls.indexOf(stored!);
    const promote = h.calls.find((call) => call.url.includes("/draft-to-issue/draft-1/"));
    expect(promote?.body).toMatchObject({ name: "Needs project", project_id: PROJECT_BEACON });
    expect(h.calls.indexOf(promote!)).toBeGreaterThan(storedIndex);
    expect(notifySuccess).toHaveBeenCalledWith("Draft published to project.", expect.any(String));
  });

  it("keeps the form and explains when the draft's project cannot be stored", async () => {
    const user = userEvent.setup();
    const h = setup(
      { editStatus: 500 },
      {
        draftId: "draft-1",
        edit: { kind: "draft", id: "draft-1", projectId: null, snapshot: editRow({ name: "Needs project" }) },
      },
      { seedPicker: false }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Needs project"));
    await user.click(screen.getByRole("button", { name: "Select project" }));
    await user.click(await screen.findByRole("option", { name: /Beacon/ }));
    await user.click(screen.getByRole("button", { name: "Publish issue" }));
    await waitFor(() =>
      expect(notifyError).toHaveBeenCalledWith(
        "Couldn't publish the draft",
        "Pick a project this draft can move into, then try again."
      )
    );
    expect(h.calls.some((call) => call.url.includes("/draft-to-issue/"))).toBe(false);
    expect(h.onOpenChange).not.toHaveBeenCalled();
  });

  it("stores a picked project when a project-less draft is saved, not just published (ISS-126/130)", async () => {
    const user = userEvent.setup();
    const h = setup(
      {},
      {
        draftId: "draft-1",
        edit: { kind: "draft", id: "draft-1", projectId: null, snapshot: editRow({ name: "Needs project" }) },
      },
      { seedPicker: false }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Needs project"));
    await user.click(screen.getByRole("button", { name: "Select project" }));
    await new Promise((resolve) => globalThis.setTimeout(resolve, 200));
    await user.click(await screen.findByRole("option", { name: /Beacon/ }));
    save();
    await waitFor(() => expect(notifySuccess).toHaveBeenCalledWith("Work item updated successfully"));
    const stored = h.calls.find((call) => call.method === "PATCH" && call.url.includes("/draft-issues/draft-1/"));
    expect(stored?.body).toEqual({ project_id: PROJECT_BEACON });
    expect(h.onOpenChange).toHaveBeenCalledWith(false);
  });
});

describe("WorkItemCreateDialog tab order (ISS-125)", () => {
  /** The oracle's reading: every [tabindex] in the modal, in DOM order. */
  function modalTabOrder(): string[] {
    const scope = screen.getByRole("dialog", { name: /work item/ });
    return Array.from(scope.querySelectorAll("[tabindex]")).map((element) => {
      const labelled = element.getAttribute("placeholder") ?? element.getAttribute("id") ?? element.textContent ?? "";
      return `${element.tagName.toLowerCase()}#${element.getAttribute("tabindex")}:${labelled.replace(/\s+/g, " ").trim().slice(0, 40)}`;
    });
  }

  it("numbers the title, description, strip and footer in the old order", async () => {
    setup(
      {
        projects: {
          [PROJECT_ATLAS]: projectDetail(PROJECT_ATLAS, "Atlas", {
            cycle_view: true,
            module_view: true,
            estimate: STATE_ID,
          }),
        },
      },
      {}
    );
    for (const name of ["State: Todo", "Cycle", "Modules", "Estimate"]) {
      await waitFor(() => expect(screen.getByRole("button", { name })).toBeInTheDocument());
    }
    expect(screen.getByRole("textbox", { name: "Description" })).toHaveAttribute("tabindex", "2");
    const order = modalTabOrder();
    expect(order).toContain("input#1:Title");
    // The popover layer assigns the chip triggers generated ids, so the
    // oracle reading carries those instead of the chip text (as before);
    // only the id-bearing cycle/modules triggers read back by name.
    expect(order.some((entry) => entry.startsWith("button#4:"))).toBe(true);
    expect(order.some((entry) => entry.startsWith("button#5:"))).toBe(true);
    expect(order.some((entry) => entry.startsWith("button#6:"))).toBe(true);
    expect(order).toContain("div#7:Labels");
    expect(order).toContain("div#8:Start date");
    expect(order).toContain("div#9:Due date");
    expect(order).toContain("button#10:Cycle");
    expect(order).toContain("button#11:Modules");
    expect(order.some((entry) => entry.startsWith("button#12:"))).toBe(true);
    expect(order).toContain("div#13:Add parent");
    expect(order).toContain("div#15:Discard");
    expect(order).toContain("div#16:Save");
    // The chip stops keep ascending index order.
    const stops = order
      .filter((entry) => /^(button|div)#(4|5|6|7|8|9|10|11|12|13):/.test(entry))
      .map((entry) => entry.replace(/^(?:button|div)#(\d+):.*$/, "$1"));
    expect(stops).toEqual(["4", "5", "6", "7", "8", "9", "10", "11", "12", "13"]);
  });

  it("hides the cycle and module stops on a project without those views", async () => {
    setup();
    await waitFor(() => expect(screen.getByRole("button", { name: "State: Todo" })).toBeInTheDocument());
    const order = modalTabOrder();
    expect(order.some((entry) => entry.includes("#10:"))).toBe(false);
    expect(order.some((entry) => entry.includes("#11:"))).toBe(false);
  });
});

describe("WorkItemCreateDialog draft entry (ISS-139/141)", () => {
  it("heads a blank draft, hides Create more, and stores it without a title rule", async () => {
    const user = userEvent.setup();
    const h = setup({}, { onCopySaved: vi.fn(async () => ({ id: "draft-1", project_id: PROJECT_ATLAS })) });
    expect(screen.getByRole("heading", { level: 2 }).textContent).toContain("draft");
    expect(await screen.findByRole("button", { name: "Save to Drafts" })).toBeInTheDocument();
    expect(screen.queryByText("Create more")).not.toBeInTheDocument();
    await user.click(titleField());
    save();
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    expect(h.onOpenChange).toHaveBeenCalledTimes(1);
    expect(h.calls.some((call) => call.method === "POST" && call.url.endsWith("/draft-issues/"))).toBe(false);
  });

  it("passes an unnamed draft through the caller's write as Untitled", async () => {
    const saves: unknown[] = [];
    const onCopySaved = vi.fn(async (input: unknown) => {
      saves.push(input);
      return { id: "draft-1", project_id: PROJECT_ATLAS };
    });
    const h = setup({}, { onCopySaved });
    save();
    await waitFor(() => expect(onCopySaved).toHaveBeenCalledTimes(1));
    expect(saves[0]).toMatchObject({ name: "Untitled" });
    expect(h.onOpenChange).toHaveBeenCalledWith(false);
  });

  it("opens a copy on the duplicated payload", async () => {
    const h = setup(
      {},
      {
        draftSeed: {
          title: "Plan (copy)",
          input: { name: "Plan (copy)", project_id: PROJECT_ATLAS, priority: "high", label_ids: [PARENT_ID] },
        },
        onCopySaved: vi.fn(async () => ({ id: "draft-1", project_id: PROJECT_ATLAS })),
      }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Plan (copy)"));
    expect(h.sent).toBeDefined();
    // The duplicated priority and labels land on their chips.
    expect(screen.getByRole("button", { name: "Priority: High" })).toHaveTextContent("High");
    expect(screen.getByRole("button", { name: "Labels: 1 selected" })).toHaveTextContent("1 selected");
  });

  it("saves a copy through the caller's write with the typed name", async () => {
    const onCopySaved = vi.fn(async () => ({ id: "draft-1", project_id: PROJECT_ATLAS }));
    const h = setup(
      {},
      {
        draftSeed: { title: "Plan (copy)", input: { name: "Plan (copy)", project_id: PROJECT_ATLAS } },
        onCopySaved,
      }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Plan (copy)"));
    fireEvent.change(titleField(), { target: { value: "Plan (copy) v2" } });
    save();
    await waitFor(() => expect(onCopySaved).toHaveBeenCalledTimes(1));
    expect(onCopySaved).toHaveBeenCalledWith(expect.objectContaining({ name: "Plan (copy) v2" }));
    expect(h.onOpenChange).toHaveBeenCalledWith(false);
  });

  it("keeps the form open and explains a failed copy write", async () => {
    const h = setup(
      {},
      {
        draftSeed: { title: "Plan (copy)", input: { name: "Plan (copy)", project_id: PROJECT_ATLAS } },
        onCopySaved: vi.fn(async () => {
          throw new Error("nope");
        }),
      }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Plan (copy)"));
    save();
    await waitFor(() => expect(notifyError).toHaveBeenCalledWith("Couldn't save the draft", expect.any(String)));
    expect(h.onOpenChange).not.toHaveBeenCalled();
    // The retry opens again.
    save();
    await waitFor(() => expect(notifyError).toHaveBeenCalledTimes(2));
  });

  it("saves a standalone draft entry without a caller write", async () => {
    const h = setup({}, { draftSeed: { title: "", input: { name: null } } });
    await waitFor(() => expect(h).toBeDefined());
    save();
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    expect(h.calls.some((call) => call.method === "POST" && call.url.endsWith("/draft-issues/"))).toBe(true);
  });

  it("explains a failed standalone draft write", async () => {
    const h = setup({ draftStatus: 500 }, { draftSeed: { title: "", input: { name: null } } });
    save();
    await waitFor(() => expect(notifyError).toHaveBeenCalledWith("Couldn't save the draft", expect.any(String)));
    expect(h.onOpenChange).not.toHaveBeenCalled();
  });

  it("opens the move entry on the draft and promotes through the caller", async () => {
    const user = userEvent.setup();
    const onPublish = vi.fn(async () => undefined);
    const h = setup(
      {},
      {
        edit: { kind: "draft", id: "draft-1", projectId: PROJECT_ATLAS, snapshot: editRow({ name: "Mover" }) },
        moveToProject: true,
        onPublish,
      }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Mover"));
    expect(screen.getByRole("button", { name: "Add to project" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Publish issue" })).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Add to project" }));
    await waitFor(() => expect(onPublish).toHaveBeenCalledTimes(1));
    expect(onPublish).toHaveBeenCalledWith(expect.objectContaining({ name: "Mover", project_id: PROJECT_ATLAS }));
    expect(h.onOpenChange).toHaveBeenCalledWith(false);
  });

  it("locks the project chip in the move entry", async () => {
    setup(
      {},
      {
        edit: { kind: "draft", id: "draft-1", projectId: PROJECT_ATLAS, snapshot: editRow({ name: "Mover" }) },
        moveToProject: true,
        onPublish: vi.fn(async () => undefined),
      }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Mover"));
    // The promote endpoint files under the draft's stored project, so the
    // move form must not offer a different one (ISS-139).
    expect(screen.getByRole("button", { name: /Atlas/ })).toBeDisabled();
  });

  it("keeps the move form open and explains a failed promote", async () => {
    const h = setup(
      {},
      {
        edit: { kind: "draft", id: "draft-1", projectId: PROJECT_ATLAS, snapshot: editRow({ name: "Mover" }) },
        moveToProject: true,
        onPublish: vi.fn(async () => {
          throw new Error("nope");
        }),
      }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Mover"));
    fireEvent.click(screen.getByRole("button", { name: "Add to project" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "Add to project" })).not.toBeDisabled());
    // The drafts page owns the promote's failure notice so a 403 can read
    // as a permission refusal rather than a generic publish error.
    expect(notifyError).not.toHaveBeenCalled();
    expect(h.onOpenChange).not.toHaveBeenCalled();
  });

  it("hides every publish control when conversion is not permitted", async () => {
    const onPublish = vi.fn(async () => undefined);
    setup(
      {},
      {
        edit: { kind: "draft", id: "draft-1", projectId: PROJECT_ATLAS, snapshot: editRow({ name: "Guest own" }) },
        moveToProject: true,
        onPublish,
        canPublish: false,
      }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Guest own"));
    expect(screen.queryByRole("button", { name: "Add to project" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Publish issue" })).not.toBeInTheDocument();
    expect(onPublish).not.toHaveBeenCalled();
  });

  it("runs one copy write while the first is still in flight", async () => {
    let release: (ref: { id: string; project_id: string }) => void = () => undefined;
    const pending = new Promise<{ id: string; project_id: string }>((resolve) => {
      release = resolve;
    });
    const onCopySaved = vi.fn(async () => pending);
    setup(
      {},
      {
        draftSeed: { title: "Plan (copy)", input: { name: "Plan (copy)", project_id: PROJECT_ATLAS } },
        onCopySaved,
      }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Plan (copy)"));
    save();
    save();
    await waitFor(() => expect(onCopySaved).toHaveBeenCalledTimes(1));
    release({ id: "draft-1", project_id: PROJECT_ATLAS });
  });

  it("refuses to move a draft with no project", async () => {
    const onPublish = vi.fn(async () => undefined);
    setup(
      {},
      {
        edit: { kind: "draft", id: "draft-1", projectId: null, snapshot: editRow({ name: "Loose" }) },
        moveToProject: true,
        onPublish,
      },
      { seedPicker: false }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Loose"));
    fireEvent.click(screen.getByRole("button", { name: "Add to project" }));
    await waitFor(() =>
      expect(notifyError).toHaveBeenCalledWith(
        "Couldn't publish the draft",
        "Select a project before publishing this draft."
      )
    );
    expect(onPublish).not.toHaveBeenCalled();
  });
});

describe("WorkItemCreateDialog draft description assets (NEWFRONT-853)", () => {
  function uploadImage(): void {
    fireEvent.change(screen.getByLabelText("Attach an image to the description"), {
      target: { files: [new File(["b"], "shot.png", { type: "image/png" })] },
    });
  }

  async function settledUpload(): Promise<void> {
    await waitFor(() => expect(screen.getByLabelText("Attach an image to the description")).not.toBeDisabled());
  }

  function grantCall(calls: Array<{ url: string; method: string; body: unknown }>) {
    return calls.find(
      (call) => call.method === "POST" && call.url.includes("/api/assets/v2/") && !call.url.endsWith("/bulk/")
    );
  }

  function bulkCall(calls: Array<{ url: string; method: string; body: unknown }>) {
    return calls.find((call) => call.method === "POST" && call.url.endsWith("/bulk/"));
  }

  it("parks a new draft's image under the draft scope and links it on save", async () => {
    const upload = vi.spyOn(globalThis, "fetch").mockResolvedValue({ ok: true, status: 200 } as Response);
    const h = setup({}, { draftSeed: { title: "", input: { name: null, project_id: PROJECT_ATLAS } } });
    uploadImage();
    await settledUpload();
    // A new draft has no row id yet: the upload parks under the draft
    // scope with an empty identifier, and the save links it after.
    expect(grantCall(h.calls)?.body).toMatchObject({
      entity_type: "DRAFT_ISSUE_DESCRIPTION",
      entity_identifier: "",
    });
    save();
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    // The stub answers a project-less row, so the link falls back to the
    // project the visit filed (and parked the upload) under.
    await waitFor(() => expect(bulkCall(h.calls)).toBeDefined());
    expect(bulkCall(h.calls)?.url).toContain(`/projects/${PROJECT_ATLAS}/${CREATED_ID}/bulk/`);
    expect(bulkCall(h.calls)?.body).toEqual({ asset_ids: ["asset-1"] });
    upload.mockRestore();
  });

  it("links copy-flow uploads to the row the caller's write stored", async () => {
    const upload = vi.spyOn(globalThis, "fetch").mockResolvedValue({ ok: true, status: 200 } as Response);
    const onCopySaved = vi.fn(async () => ({ id: "draft-9", project_id: PROJECT_BEACON }));
    const h = setup(
      {},
      {
        draftSeed: { title: "Plan (copy)", input: { name: "Plan (copy)", project_id: PROJECT_ATLAS } },
        onCopySaved,
      }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Plan (copy)"));
    uploadImage();
    await settledUpload();
    save();
    await waitFor(() => expect(onCopySaved).toHaveBeenCalledTimes(1));
    // The stored row's project wins over the visit's filing project.
    await waitFor(() => expect(bulkCall(h.calls)).toBeDefined());
    expect(bulkCall(h.calls)?.url).toContain(`/projects/${PROJECT_BEACON}/draft-9/bulk/`);
    expect(bulkCall(h.calls)?.body).toEqual({ asset_ids: ["asset-1"] });
    upload.mockRestore();
  });

  it("links uploads kept through the inline Save to Drafts", async () => {
    const user = userEvent.setup();
    const upload = vi.spyOn(globalThis, "fetch").mockResolvedValue({ ok: true, status: 200 } as Response);
    const h = setup();
    await user.type(titleField(), "Draft inline");
    uploadImage();
    await settledUpload();
    // A live visit parks under the issue scope; the keep-as-draft save
    // still hands the parked ids to the stored draft.
    expect(grantCall(h.calls)?.body).toMatchObject({
      entity_type: "ISSUE_DESCRIPTION",
      entity_identifier: "",
    });
    await user.click(screen.getByRole("button", { name: "Save to Drafts" }));
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    await waitFor(() => expect(bulkCall(h.calls)).toBeDefined());
    expect(bulkCall(h.calls)?.url).toContain(`/projects/${PROJECT_ATLAS}/${CREATED_ID}/bulk/`);
    expect(bulkCall(h.calls)?.body).toEqual({ asset_ids: ["asset-1"] });
    upload.mockRestore();
  });

  it("links uploads kept through the discard guard", async () => {
    const user = userEvent.setup();
    const upload = vi.spyOn(globalThis, "fetch").mockResolvedValue({ ok: true, status: 200 } as Response);
    const h = setup();
    await user.type(titleField(), "Draft me");
    uploadImage();
    await settledUpload();
    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    expect(await screen.findByText("Save this draft?")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Save to Drafts" }));
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    await waitFor(() => expect(bulkCall(h.calls)).toBeDefined());
    expect(bulkCall(h.calls)?.url).toContain(`/projects/${PROJECT_ATLAS}/${CREATED_ID}/bulk/`);
    expect(bulkCall(h.calls)?.body).toEqual({ asset_ids: ["asset-1"] });
    upload.mockRestore();
  });

  it("uploads a stored draft's images against its id and links nothing on save", async () => {
    const upload = vi.spyOn(globalThis, "fetch").mockResolvedValue({ ok: true, status: 200 } as Response);
    const h = setup(
      {},
      {
        draftId: "draft-1",
        edit: {
          kind: "draft",
          id: "draft-1",
          projectId: PROJECT_ATLAS,
          snapshot: editRow({ name: "Picture draft" }),
        },
      }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Picture draft"));
    uploadImage();
    await settledUpload();
    // The stored row's id travels on the upload itself, so the asset is
    // already linked before the save runs.
    expect(grantCall(h.calls)?.body).toMatchObject({
      entity_type: "DRAFT_ISSUE_DESCRIPTION",
      entity_identifier: "draft-1",
    });
    fireEvent.change(titleField(), { target: { value: "Picture draft v2" } });
    save();
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    expect(h.calls.some((call) => call.method === "PATCH" && call.url.includes("/draft-issues/draft-1/"))).toBe(true);
    expect(bulkCall(h.calls)).toBeUndefined();
    upload.mockRestore();
  });

  it("sends no link call when a draft saves without uploads", async () => {
    const onCopySaved = vi.fn(async () => ({ id: "draft-1", project_id: PROJECT_ATLAS }));
    const h = setup(
      {},
      {
        draftSeed: { title: "Plan (copy)", input: { name: "Plan (copy)", project_id: PROJECT_ATLAS } },
        onCopySaved,
      }
    );
    await waitFor(() => expect(titleField()).toHaveValue("Plan (copy)"));
    save();
    await waitFor(() => expect(h.onOpenChange).toHaveBeenCalledWith(false));
    expect(bulkCall(h.calls)).toBeUndefined();
  });
});
