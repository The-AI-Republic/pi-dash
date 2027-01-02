// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Project read contracts (GET /api/workspaces/<slug>/projects/ and the
// user-property and role reads the shell and gates need), plus the one
// lifecycle write the shell calls eagerly. The remaining lifecycle
// writes, identifier checks, invitations, favorites and preference
// writes live in project-management.ts, out of the initial bundle
// (NEWFRONT-523, size gate).
import * as z from "zod/mini";
import { ApiClient } from "../client.js";
import { isApiError } from "../errors.js";
import { dateTime, nullableDateTime, nullableUuid, uuid } from "./fields.js";

/**
 * Project list row. The endpoint answers a fixed `.values()` projection —
 * not the full serializer — with the caller's membership role, the pending
 * intake count and the view flags annotated. Anything else the server adds
 * passes through untouched.
 */
export const Project = z.object({
  id: uuid(),
  name: z.string(),
  identifier: z.string(),
  sort_order: z.nullable(z.number()),
  logo_props: z.record(z.string(), z.unknown()),
  member_role: z.nullable(z.number()),
  intake_count: z.number(),
  archived_at: nullableDateTime(),
  workspace: uuid(),
  cycle_view: z.boolean(),
  issue_views_view: z.boolean(),
  module_view: z.boolean(),
  // The serializer is fields="__all__"; older list fixtures predate it.
  estimate: z.optional(nullableUuid()),
  page_view: z.boolean(),
  inbox_view: z.boolean(),
  is_default: z.boolean(),
  guest_view_all_features: z.boolean(),
  /** Whether project members may edit workflow states (PSET-034). */
  members_can_edit_states: z.optional(z.boolean()),
  project_lead: nullableUuid(),
  network: z.number(),
  created_at: dateTime(),
  updated_at: dateTime(),
  created_by: nullableUuid(),
  updated_by: nullableUuid(),
});
export type Project = z.infer<typeof Project>;

export const ProjectList = z.array(Project);
export type ProjectList = z.infer<typeof ProjectList>;

/** Who may move an issue's state or run it (NEWPIDASH-261). */
export const ISSUE_RUN_POLICY_CREATOR_AND_ASSIGNEES = "creator_and_assignees";
export const ISSUE_RUN_POLICY_PROJECT_MEMBERS = "project_members";
export const IssueRunPolicy = z.enum([ISSUE_RUN_POLICY_CREATOR_AND_ASSIGNEES, ISSUE_RUN_POLICY_PROJECT_MEMBERS]);
export type IssueRunPolicy = z.infer<typeof IssueRunPolicy>;

/**
 * The `issue_run_policy` a stored bag behaves by. Anything but the
 * known `project_members` value reads as the default
 * `creator_and_assignees`, so older rows and unknown values never
 * strand readers.
 */
export function issueRunPolicyOrDefault(value: string | undefined): IssueRunPolicy {
  return value === ISSUE_RUN_POLICY_PROJECT_MEMBERS
    ? ISSUE_RUN_POLICY_PROJECT_MEMBERS
    : ISSUE_RUN_POLICY_CREATOR_AND_ASSIGNEES;
}

/**
 * The typed per-project settings bag (`projects.settings`, NEWPIDASH-278):
 * a nested JSON object the server validates against the registered keys
 * and renders with defaults filled in. Optional on the row schemas so
 * backends that predate the column still parse; absent reads as `{}`.
 * Unknown keys pass through (`looseObject`) so future keys survive a
 * read from this build, as the server preserves them.
 */
/**
 * Which optional agent stages run in a project (lean agent workflow).
 * `auto` lets the agent pick the path per work item; `custom` reads the
 * `review` / `test` toggles. In Progress always runs. A missing key reads
 * as auto with both stages on.
 */
export const AGENT_STAGES_MODE_AUTO = "auto";
export const AGENT_STAGES_MODE_CUSTOM = "custom";
export const AgentStagesMode = z.enum([AGENT_STAGES_MODE_AUTO, AGENT_STAGES_MODE_CUSTOM]);
export type AgentStagesMode = z.infer<typeof AgentStagesMode>;
export const AgentStages = z.object({
  mode: AgentStagesMode,
  review: z.optional(z.boolean()),
  test: z.optional(z.boolean()),
});
export type AgentStages = z.infer<typeof AgentStages>;

/**
 * One entry of a project's repository list (NEWPIDASH-409). `id` is
 * the stable entry id used to edit and remove it; `provider` is
 * inferred from the URL host when the caller leaves it out
 * (`github` | `gitlab` | `other`); `base_branch` null (or absent)
 * means the repo's own default branch.
 */
export const ProjectRepo = z.object({
  id: uuid(),
  url: z.string(),
  provider: z.optional(z.string()),
  base_branch: z.optional(z.nullable(z.string())),
});
export type ProjectRepo = z.infer<typeof ProjectRepo>;

/**
 * The `repos` list a project response carries; absent reads as `[]`
 * (servers that predate the list, and the compact list projection,
 * carry no `repos` key).
 */
export function projectReposOrDefault(value: unknown): ProjectRepo[] {
  const parsed = z.array(ProjectRepo).safeParse(value);
  return parsed.success ? parsed.data : [];
}

export const ProjectSettings = z.looseObject({
  issue_run_policy: z.optional(IssueRunPolicy),
  agent_stages: z.optional(AgentStages),
  repos: z.optional(z.array(ProjectRepo)),
  project_context: z.optional(z.string()),
});
export type ProjectSettings = z.infer<typeof ProjectSettings>;

export async function listProjects(client: ApiClient, slug: string): Promise<ProjectList> {
  const body = await client.getJson<unknown>(`/api/workspaces/${slug}/projects/`);
  return client.parse(ProjectList, body, `GET /api/workspaces/${slug}/projects/`);
}

/**
 * One execution target the project offers, with live availability for the
 * viewer. `kind` is a server executor kind (local_runner, cloud_agent,
 * managed_runner); `reason_code` is empty exactly when `available` is
 * true. Both stay open strings: readers compare one kind for equality and
 * surface unknown codes as-is.
 */
export const AgentExecutorOption = z.object({
  kind: z.string(),
  available: z.boolean(),
  reason_code: z.string(),
  /**
   * True for entries kept only for older clients (built-in engine design
   * §6): Runner is the only executor, so new clients hide these.
   * Absent on servers that predate the flag.
   */
  deprecated: z.optional(z.boolean()),
});
export type AgentExecutorOption = z.infer<typeof AgentExecutorOption>;

const { intake_count: _listOnly, ...projectDetailShape } = Project.shape;

/**
 * One project row answered by GET .../projects/<id>/ (the retrieve view
 * serializes the project row, not the list `.values()` projection, so the
 * list-only pending-intake count is absent). Extra serializer fields pass
 * through untouched. The denial screens read this for their fetch status:
 * unknown projects 404, private projects 403 for non-members, other
 * non-member projects 409. The agent readiness gate reads the executor
 * options and the default executor off this same row (DESK-002).
 */
/**
 * What a project does with a dedicated issue when its runner is
 * revoked or deleted (hybrid assignment, design §6.6): fail the queued
 * run and move the issue to Backlog, or fall back to the pod. Stays an
 * open string like the executor kinds; readers compare the two known
 * values and treat anything else as the default.
 */
export const DEDICATED_RUNNER_LOST_FAIL_TO_BACKLOG = "fail_to_backlog";
export const DEDICATED_RUNNER_LOST_FALL_BACK = "fall_back";

export const ProjectDetail = z.object({
  ...projectDetailShape,
  /**
   * Public-board anchor on a published project. The list projection omits
   * it, so the full retrieve row is the only project read that carries
   * the publication state surfaces use for access affordances.
   */
  anchor: z.optional(z.nullable(z.string())),
  /**
   * Project timezone (the retrieve serializer answers every model field).
   * The cycles rows render their date spans in this zone (CYC-002); the
   * server defaults it to UTC. Optional so older fixtures still parse.
   */
  timezone: z.optional(z.string()),
  agent_executor_options: z.array(AgentExecutorOption),
  default_agent_executor: z.string(),
  /**
   * Lost-runner rule (design §6.6). Optional so backends that predate
   * the setting still parse; absent reads as the default.
   */
  dedicated_runner_lost_action: z.optional(z.string()),
  /** Typed settings bag (NEWPIDASH-278); absent reads as `{}`. */
  settings: z.optional(ProjectSettings),
  /** Agent-facing instructions (PDASHOSS01-294); optional on older servers. */
  project_context: z.optional(z.string()),
});
export type ProjectDetail = z.infer<typeof ProjectDetail>;

/**
 * GET /api/workspaces/<slug>/projects/<projectId>/ — one project row.
 * The retrieve view hides archived projects (404) while the rich list
 * still carries them, so a 404 falls back to the list row and only
 * unknown ids stay not-found (PSET-010: archived settings stay
 * reachable, matching the old list-backed store).
 */
export async function getProject(client: ApiClient, slug: string, projectId: string): Promise<ProjectDetail> {
  const path = `/api/workspaces/${slug}/projects/${projectId}/`;
  try {
    const body = await client.getJson<unknown>(path);
    return client.parse(ProjectDetail, body, `GET ${path}`);
  } catch (error) {
    if (!isApiError(error) || error.status !== 404) throw error;
    const match = await findProjectDetailsRow(client, slug, projectId);
    if (match === undefined) throw error;
    return client.parse(ProjectDetail, match, `GET ${path} (archived fallback)`);
  }
}

/**
 * Full project row answered by GET .../projects/details/ and by POST
 * .../projects/ on create: every Project model field plus the membership
 * annotations (favorite flag, sort order, role, deploy-board anchor, member
 * ids) the list serializer adds. The executor options and default travel
 * here too, for the agent readiness gate (DESK-002).
 */
export const ProjectDetails = z.object({
  id: uuid(),
  created_at: dateTime(),
  updated_at: dateTime(),
  created_by: nullableUuid(),
  updated_by: nullableUuid(),
  deleted_at: nullableDateTime(),
  workspace: uuid(),
  name: z.string(),
  description: z.string(),
  /** Agent-facing instructions (PDASHOSS01-294); absent on older servers. */
  project_context: z.optional(z.string()),
  description_text: z.nullable(z.record(z.string(), z.unknown())),
  description_html: z.nullable(z.record(z.string(), z.unknown())),
  network: z.number(),
  identifier: z.string(),
  default_assignee: nullableUuid(),
  project_lead: nullableUuid(),
  emoji: z.nullable(z.string()),
  icon_prop: z.nullable(z.record(z.string(), z.unknown())),
  module_view: z.boolean(),
  cycle_view: z.boolean(),
  issue_views_view: z.boolean(),
  page_view: z.boolean(),
  intake_view: z.boolean(),
  inbox_view: z.boolean(),
  is_time_tracking_enabled: z.boolean(),
  is_issue_type_enabled: z.boolean(),
  is_default: z.boolean(),
  guest_view_all_features: z.boolean(),
  members_can_edit_states: z.boolean(),
  cover_image: z.nullable(z.string()),
  cover_image_asset: nullableUuid(),
  cover_image_url: z.nullable(z.string()),
  estimate: nullableUuid(),
  archive_in: z.number(),
  close_in: z.number(),
  logo_props: z.record(z.string(), z.unknown()),
  default_state: nullableUuid(),
  archived_at: nullableDateTime(),
  timezone: z.string(),
  external_source: z.nullable(z.string()),
  external_id: z.nullable(z.string()),
  repo_url: z.string(),
  base_branch: z.string(),
  /**
   * Merged repository list (NEWPIDASH-409): `settings.repos` merged
   * with the legacy columns, providers filled in. Optional so
   * responses from servers that predate the list still parse; absent
   * reads as `[]`.
   */
  repos: z.optional(z.array(ProjectRepo)),
  is_favorite: z.boolean(),
  sort_order: z.nullable(z.number()),
  member_role: z.nullable(z.number()),
  anchor: z.nullable(z.string()),
  members: z.array(uuid()),
  next_work_item_sequence: z.number(),
  agent_executor_options: z.array(AgentExecutorOption),
  default_agent_executor: z.string(),
  dedicated_runner_lost_action: z.optional(z.string()),
  /** Typed settings bag (NEWPIDASH-278); absent reads as `{}`. */
  settings: z.optional(ProjectSettings),
});
export type ProjectDetails = z.infer<typeof ProjectDetails>;

export const ProjectDetailsList = z.array(ProjectDetails);
export type ProjectDetailsList = z.infer<typeof ProjectDetailsList>;

/** GET /api/workspaces/<slug>/projects/details/ — the rich project rows. */
export async function listProjectDetails(client: ApiClient, slug: string): Promise<ProjectDetailsList> {
  const path = `/api/workspaces/${slug}/projects/details/`;
  const body = await client.getJson<unknown>(path);
  return client.parse(ProjectDetailsList, body, `GET ${path}`);
}

/**
 * Raw details-list row by id, for the archived fallbacks. Reads the raw
 * payload (array or `{results}` envelope) instead of the parsed list so
 * columns outside ProjectDetails survive for richer detail schemas.
 */
export async function findProjectDetailsRow(
  client: ApiClient,
  slug: string,
  projectId: string
): Promise<Record<string, unknown> | undefined> {
  const body = await client.getJson<unknown>(`/api/workspaces/${slug}/projects/details/`).then(
    (payload) => payload,
    () => undefined
  );
  const rows = Array.isArray(body) ? body : ((body as { results?: unknown[] } | undefined)?.results ?? []);
  return rows.find(
    (row): row is Record<string, unknown> =>
      typeof row === "object" && row !== null && (row as { id?: unknown }).id === projectId
  );
}

/**
 * Workspace-level display properties for the caller (filters, layout,
 * navigation prefs). GET and PATCH
 * /api/workspaces/<slug>/user-properties/; PATCH merges the given keys.
 */
export const WorkspaceUserProperties = z.object({
  id: uuid(),
  workspace: uuid(),
  user: uuid(),
  filters: z.record(z.string(), z.unknown()),
  display_filters: z.record(z.string(), z.unknown()),
  display_properties: z.record(z.string(), z.unknown()),
  rich_filters: z.record(z.string(), z.unknown()),
  navigation_project_limit: z.number(),
  navigation_control_preference: z.string(),
  created_by: nullableUuid(),
  updated_by: nullableUuid(),
  created_at: dateTime(),
  updated_at: dateTime(),
});
export type WorkspaceUserProperties = z.infer<typeof WorkspaceUserProperties>;

export async function getWorkspaceUserProperties(client: ApiClient, slug: string): Promise<WorkspaceUserProperties> {
  const path = `/api/workspaces/${slug}/user-properties/`;
  const body = await client.getJson<unknown>(path);
  return client.parse(WorkspaceUserProperties, body, `GET ${path}`);
}

/**
 * Project-level display properties for the caller (issue filters, layout,
 * navigation preferences, sort order). GET and PATCH
 * /api/workspaces/<slug>/projects/<id>/user-properties/. PATCH merges the
 * given keys; preference writes carry the full preferences object so
 * sibling branches survive.
 */
export const ProjectUserProperties = z.object({
  id: uuid(),
  workspace: uuid(),
  project: uuid(),
  user: uuid(),
  filters: z.record(z.string(), z.unknown()),
  display_filters: z.record(z.string(), z.unknown()),
  display_properties: z.record(z.string(), z.unknown()),
  rich_filters: z.record(z.string(), z.unknown()),
  preferences: z.record(z.string(), z.unknown()),
  sort_order: z.number(),
  created_by: nullableUuid(),
  updated_by: nullableUuid(),
  created_at: dateTime(),
  updated_at: dateTime(),
});
export type ProjectUserProperties = z.infer<typeof ProjectUserProperties>;

export async function getProjectUserProperties(
  client: ApiClient,
  slug: string,
  projectId: string
): Promise<ProjectUserProperties> {
  const path = `/api/workspaces/${slug}/projects/${projectId}/user-properties/`;
  const body = await client.getJson<unknown>(path);
  return client.parse(ProjectUserProperties, body, `GET ${path}`);
}

/**
 * The caller's role in each project they belong to, keyed by project id.
 * The denial screens read this to decide join versus no-access.
 */
export const ProjectRoleMap = z.record(z.string(), z.number());
export type ProjectRoleMap = z.infer<typeof ProjectRoleMap>;

/** GET /api/users/me/workspaces/<slug>/project-roles/ — my project roles. */
export async function getMyProjectRoles(client: ApiClient, slug: string): Promise<ProjectRoleMap> {
  const path = `/api/users/me/workspaces/${slug}/project-roles/`;
  const body = await client.getJson<unknown>(path);
  return client.parse(ProjectRoleMap, body, `GET ${path}`);
}

/**
 * The one lifecycle write that lives with the reads: the shell tab order
 * and project order call it eagerly, which would otherwise pin the whole
 * project-management writes module into the initial bundle (NEWFRONT-518,
 * size gate).
 */
export async function updateProjectUserProperties(
  client: ApiClient,
  slug: string,
  projectId: string,
  patch: Partial<Pick<ProjectUserProperties, "sort_order" | "preferences">>
): Promise<ProjectUserProperties> {
  const path = `/api/workspaces/${slug}/projects/${projectId}/user-properties/`;
  const envelope = await client.sendJson<unknown>("PATCH", path, { json: patch });
  return client.parse(ProjectUserProperties, envelope.data, `PATCH ${path}`);
}
