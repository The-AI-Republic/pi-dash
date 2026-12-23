// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Create-dialog form rules (parity/specs/issues.md §11, ISS-117–123).
// Pure state shaping only: the dialog component owns focus, the network
// calls stay in api/, and these helpers decide what a create submits,
// which projects may receive it, when a title is acceptable, what the
// discard guard still counts as work, and how the form looks after a
// create-with-more reset.

import type { DraftIssueCreateInput, IssueCreateInput, Pod } from "@open-dash/api-client";

import { hasStoredDescriptionContent, storedTextContent } from "../../../shared/editor/index.js";
import { executionSelectionId, executionTargetPatch, type ExecutionSelection } from "../../../shared/pickers/index.js";
import { TITLE_MAX_LENGTH, type CreateProjectOption } from "./createProjects.js";

export { TITLE_MAX_LENGTH } from "./createProjects.js";
export type { CreateProjectLike, CreateProjectOption } from "./createProjects.js";
export { selectCreatableProjects, selectCreatableWorkItemProjects, toCreateProjectOption } from "./createProjects.js";

/** How long the assistant title helper may run before the dialog gives up. */
export const TITLE_GENERATION_TIMEOUT_MS = 30_000;
/** Draft title when the guard saves a form that never got one. */
export const UNTITLED_DRAFT_NAME = "Untitled";

/** Everything the create dialog holds while it is open. */
export interface CreateFormState {
  projectId: string | null;
  name: string;
  descriptionHtml: string;
  stateId: string | null;
  priority: string;
  assigneeIds: string[];
  labelIds: string[];
  startDate: string | null;
  targetDate: string | null;
  cycleId: string | null;
  moduleIds: string[];
  estimatePoint: string | null;
  execution: ExecutionSelection | null;
  parentId: string | null;
  /** Optional remote branch the item pins to (ISS-128). */
  gitWorkBranch: string;
}

/** A blank form. `descriptionHtml` seeds the editor's default content. */
export function emptyCreateForm(projectId: string | null, descriptionHtml = ""): CreateFormState {
  return {
    projectId,
    name: "",
    descriptionHtml,
    stateId: null,
    priority: "none",
    assigneeIds: [],
    labelIds: [],
    startDate: null,
    targetDate: null,
    cycleId: null,
    moduleIds: [],
    estimatePoint: null,
    execution: null,
    parentId: null,
    gitWorkBranch: "",
  };
}

/**
 * The target a new item starts on: the project's default pod, else its
 * first pod, else nothing. A pod pick also pins the local executor, so
 * the create stores the same execution target the old form wrote and the
 * "Runs on" field names it before the first run. Runner is the only
 * executor (Pi Dash Agent design §6), so a project's legacy default
 * executor never changes the pick.
 */
export function defaultExecutionSelection(
  pods: ReadonlyArray<Pick<Pod, "id" | "is_default">>
): ExecutionSelection | null {
  const pod = pods.find((row) => row.is_default) ?? pods[0];
  return pod === undefined ? null : { type: "pod", podId: pod.id };
}

/**
 * Fill an empty target with the default. Any pick already made (another
 * pod, a runner) stays; only a blank form, a project switch or
 * a Create more reset leaves the target empty.
 */
export function withDefaultExecution(form: CreateFormState, fallback: ExecutionSelection | null): CreateFormState {
  if (form.execution !== null || fallback === null) return form;
  return { ...form, execution: fallback };
}

/**
 * The fields a listing surface can pre-set when it opens the create modal
 * (ISS-011/ISS-012): the section's grouping value plus the project's
 * default state. Cycle and module memberships ride the post-create
 * bridge, so they are not part of this payload.
 */
export interface CreateFormInitialValues {
  stateId?: string | null | undefined;
  priority?: string | undefined;
  assigneeIds?: string[] | undefined;
  labelIds?: string[] | undefined;
  cycleId?: string | null | undefined;
  moduleIds?: string[] | undefined;
  targetDate?: string | null | undefined;
}

/** A blank form with the caller's listing prefill applied. */
export function initialCreateForm(
  projectId: string | null,
  initial: CreateFormInitialValues = {},
  descriptionHtml = "",
  name = ""
): CreateFormState {
  const form = emptyCreateForm(projectId, descriptionHtml);
  form.name = name;
  if (initial.stateId !== undefined && initial.stateId !== null) form.stateId = initial.stateId;
  if (initial.priority !== undefined && initial.priority !== "none") form.priority = initial.priority;
  if (initial.assigneeIds !== undefined) form.assigneeIds = [...initial.assigneeIds];
  if (initial.labelIds !== undefined) form.labelIds = [...initial.labelIds];
  if (initial.cycleId !== undefined) form.cycleId = initial.cycleId;
  if (initial.moduleIds !== undefined) form.moduleIds = [...initial.moduleIds];
  if (initial.targetDate !== undefined && initial.targetDate !== null) form.targetDate = initial.targetDate;
  return form;
}

/**
 * The form after a successful create while Create more is on (ISS-119).
 * The project and the opener's seed stay, so the next item lands where
 * the modal opened and in the same section the first one did; name and
 * description are a new item. `opener` is the listing prefill the dialog
 * opened with (ISS-011/ISS-012), already merged with the route
 * cycle/module context the dialog received. The old modal spreads its
 * route data into the same reset.
 */
export function resetForCreateMore(
  form: CreateFormState,
  descriptionDefault = "",
  opener: CreateFormInitialValues = {}
): CreateFormState {
  const state = initialCreateForm(form.projectId, opener, descriptionDefault);
  // When the opener named no membership, keep the membership the just-
  // filed item carried (the route context contextForm seeded). This
  // preserves the header-open and cycle/module-page behaviour.
  if (opener.cycleId === undefined) state.cycleId = form.cycleId;
  if (opener.moduleIds === undefined) state.moduleIds = [...form.moduleIds];
  return state;
}

/** Whether the dialog may file under a project id (ISS-123). */
export function isCreatableProjectId(projectId: string, available: readonly CreateProjectOption[]): boolean {
  return available.some((project) => project.id === projectId);
}

/** Keep a preferred project when it is still offered, else the first one. */
export function resolveProjectId(projects: readonly CreateProjectOption[], preferred: string | null): string | null {
  if (preferred !== null && projects.some((project) => project.id === preferred)) return preferred;
  return projects[0]?.id ?? null;
}

/**
 * The project the form files under. The dialog only renders the form
 * once at least one creatable project exists, so the first offered row
 * backs up a null form value; an empty string keeps the pickers typed
 * for a caller that ignores that gate.
 */
export function targetProjectId(projectId: string | null, available: readonly CreateProjectOption[]): string {
  return projectId ?? available[0]?.id ?? "";
}

/** Longest git branch name the API accepts (ISS-128). */
export const GIT_BRANCH_MAX_LENGTH = 128;
/** Characters a branch name may carry; empty means "create a new branch". */
const GIT_BRANCH_PATTERN = /^[A-Za-z0-9._/-]*$/;

/**
 * Inline message for the advanced branch field, or null when it may be
 * sent (ISS-128). Empty is valid: the run creates a branch of its own.
 */
export function gitBranchError(branch: string): string | null {
  if (branch.length > GIT_BRANCH_MAX_LENGTH)
    return `Keep the branch name to ${GIT_BRANCH_MAX_LENGTH} characters or fewer.`;
  if (!GIT_BRANCH_PATTERN.test(branch)) return "Use only letters, numbers, '.', '_', '/' and '-'.";
  return null;
}

/** Trimmed title, or empty when the field holds only whitespace. */
export function normalizeTitle(name: string): string {
  return name.trim();
}

/** True when the title may be submitted as typed (ISS-118). */
export function isTitleAcceptable(name: string): boolean {
  const trimmed = normalizeTitle(name);
  return trimmed.length > 0 && trimmed.length <= TITLE_MAX_LENGTH;
}

/** Inline title message, or null when the field is fine. */
export function titleError(name: string): string | null {
  if (normalizeTitle(name) === "") return "Give the work item a title.";
  if (name.length > TITLE_MAX_LENGTH) return `Keep the title to ${TITLE_MAX_LENGTH} characters or fewer.`;
  return null;
}

/** Plain text of the description without surrounding whitespace. */
export function descriptionText(descriptionHtml: string): string {
  return storedTextContent(descriptionHtml).trim();
}

/**
 * The stored description, or an empty string when it holds no content.
 * Text, images and mentions all count (the shared rule, ISS-127). The
 * editor emits an empty paragraph on mount, which is not something the
 * user typed and must not count as work or travel in the create payload.
 */
export function visibleDescriptionHtml(descriptionHtml: string): string {
  return hasStoredDescriptionContent(descriptionHtml) ? descriptionHtml : "";
}

/** Whether the assistant may name this work item from its description (ISS-118). */
export function canGenerateTitle(input: {
  name: string;
  descriptionHtml: string;
  assistantConfigured: boolean;
}): boolean {
  return (
    input.assistantConfigured && normalizeTitle(input.name) === "" && descriptionText(input.descriptionHtml) !== ""
  );
}

/** The create payload: always the title, plus every field the user set (ISS-117). */
export function buildCreatePayload(form: CreateFormState, typeId: string | null = null): IssueCreateInput {
  const payload: IssueCreateInput = { name: normalizeTitle(form.name) };
  // The modal type picker lives outside the form state (ISS-129): a pick
  // rides the payload, the default sends nothing.
  if (typeId !== null) payload.type = typeId;
  const description = visibleDescriptionHtml(form.descriptionHtml);
  if (description !== "") payload.description_html = description;
  if (form.stateId !== null) payload.state_id = form.stateId;
  if (form.priority !== "none") payload.priority = form.priority as NonNullable<IssueCreateInput["priority"]>;
  if (form.assigneeIds.length > 0) payload.assignee_ids = [...form.assigneeIds];
  if (form.labelIds.length > 0) payload.label_ids = [...form.labelIds];
  if (form.startDate !== null) payload.start_date = form.startDate;
  if (form.targetDate !== null) payload.target_date = form.targetDate;
  if (form.estimatePoint !== null) payload.estimate_point = form.estimatePoint;
  if (form.parentId !== null) payload.parent_id = form.parentId;
  if (form.execution !== null) {
    const target = executionTargetPatch(form.execution);
    payload.assigned_pod_id = target.assigned_pod_id;
    payload.assigned_runner_id = target.assigned_runner_id;
    payload.agent_executor = target.agent_executor;
  }
  const branch = form.gitWorkBranch.trim();
  if (branch !== "") payload.git_work_branch = branch;
  return payload;
}

/**
 * Membership the item needs after it exists (ISS-117). The create
 * endpoint does not take a cycle or module, so the submit attaches them
 * through the bridge writes once the server answers with the row id.
 */
export interface CreateMembership {
  cycleId: string | null;
  moduleIds: string[];
}

export function membershipForForm(form: CreateFormState): CreateMembership {
  return { cycleId: form.cycleId, moduleIds: [...form.moduleIds] };
}

export function hasMembership(membership: CreateMembership): boolean {
  return membership.cycleId !== null || membership.moduleIds.length > 0;
}

/** Draft input for the guard's Save-to-drafts action (ISS-120). */
export function buildDraftInput(form: CreateFormState): DraftIssueCreateInput {
  const trimmed = normalizeTitle(form.name);
  const draft: DraftIssueCreateInput = {
    name: trimmed === "" ? UNTITLED_DRAFT_NAME : trimmed,
    description_html: visibleDescriptionHtml(form.descriptionHtml),
  };
  // The draft belongs to the project the form was filing under; the
  // server links it from the request body and validates the other
  // fields against it (ISS-120, ISS-138/ISS-139).
  if (form.projectId !== null) draft.project_id = form.projectId;
  if (form.stateId !== null) draft.state_id = form.stateId;
  if (form.priority !== "none") draft.priority = form.priority as NonNullable<DraftIssueCreateInput["priority"]>;
  if (form.assigneeIds.length > 0) draft.assignee_ids = [...form.assigneeIds];
  if (form.labelIds.length > 0) draft.label_ids = [...form.labelIds];
  if (form.startDate !== null) draft.start_date = form.startDate;
  if (form.targetDate !== null) draft.target_date = form.targetDate;
  if (form.parentId !== null) draft.parent_id = form.parentId;
  // The draft contract stores cycle, modules and estimate on the row
  // itself (create and update serializers), and a copy must keep them:
  // the old duplicate payload carries the whole row (ISS-139).
  if (form.cycleId !== null) draft.cycle_id = form.cycleId;
  if (form.moduleIds.length > 0) draft.module_ids = [...form.moduleIds];
  if (form.estimatePoint !== null) draft.estimate_point = form.estimatePoint;
  return draft;
}

/**
 * Whether the discard guard has anything worth keeping (ISS-120). The
 * project is context, not content, and so is everything the opener
 * seeded: the route cycle/module (ISS-124/ISS-125), a listing prefill
 * (state, priority, assignees, labels, target date) and a copy/draft
 * row's fields are context, an untouched form differs from its seed in
 * nothing (NEWPIDASH-143), and neither does the default pod the form
 * preselected. Empty values and a description without content do not
 * count either. A field counts only when the form holds a value and it
 * differs from the seed: clearing a prefilled value leaves nothing to
 * save, like the old sanitized empty change. Cycle and module keep the
 * pure difference, so removing a seeded membership still counts.
 */
/** Whether two id lists match element for element, in order. */
function sameIds(left: readonly string[], right: readonly string[]): boolean {
  return left.length === right.length && left.every((id, index) => id === right[index]);
}

/**
 * What the opener handed the form at open (NEWPIDASH-143). Fields the
 * opener left blank are absent and compare against the empty form.
 */
export interface CreateSeed {
  name?: string | undefined;
  descriptionHtml?: string | undefined;
  stateId?: string | null | undefined;
  priority?: string | undefined;
  assigneeIds?: string[] | undefined;
  labelIds?: string[] | undefined;
  startDate?: string | null | undefined;
  targetDate?: string | null | undefined;
  cycleId?: string | null | undefined;
  moduleIds?: string[] | undefined;
  estimatePoint?: string | null | undefined;
  parentId?: string | null | undefined;
  gitWorkBranch?: string | undefined;
}

/** The opener seed a visit starts from. */
export function seedForForm(form: CreateFormState): CreateSeed {
  return {
    name: form.name,
    descriptionHtml: form.descriptionHtml,
    stateId: form.stateId,
    priority: form.priority,
    assigneeIds: [...form.assigneeIds],
    labelIds: [...form.labelIds],
    startDate: form.startDate,
    targetDate: form.targetDate,
    cycleId: form.cycleId,
    moduleIds: [...form.moduleIds],
    estimatePoint: form.estimatePoint,
    parentId: form.parentId,
    gitWorkBranch: form.gitWorkBranch,
  };
}

/** Nothing seeded from the opener: a caller with no context. */
const NO_SEED: CreateSeed = { cycleId: null, moduleIds: [] };

export function hasDraftWorthKeeping(
  form: CreateFormState,
  seed: CreateSeed = NO_SEED,
  seededExecution: ExecutionSelection | null = null
): boolean {
  const seedTitle = normalizeTitle(seed.name ?? "");
  const title = normalizeTitle(form.name);
  if (title !== "" && title !== seedTitle) return true;
  const hasDescription = hasStoredDescriptionContent(form.descriptionHtml);
  if (hasDescription) {
    const seedDescription = seed.descriptionHtml ?? "";
    if (!hasStoredDescriptionContent(seedDescription)) return true;
    if (form.descriptionHtml !== seedDescription) return true;
  }
  if (form.stateId !== null && form.stateId !== (seed.stateId ?? null)) return true;
  if (form.priority !== "none" && form.priority !== (seed.priority ?? "none")) return true;
  if (form.assigneeIds.length > 0 && !sameIds(form.assigneeIds, seed.assigneeIds ?? [])) return true;
  if (form.labelIds.length > 0 && !sameIds(form.labelIds, seed.labelIds ?? [])) return true;
  if (form.startDate !== null && form.startDate !== (seed.startDate ?? null)) return true;
  if (form.targetDate !== null && form.targetDate !== (seed.targetDate ?? null)) return true;
  if (form.cycleId !== (seed.cycleId ?? null)) return true;
  if (!sameIds(form.moduleIds, seed.moduleIds ?? [])) return true;
  if (form.estimatePoint !== null && form.estimatePoint !== (seed.estimatePoint ?? null)) return true;
  // The preselected default pod is context too: the user did not pick it.
  if (executionSelectionId(form.execution) !== executionSelectionId(seededExecution)) return true;
  if (form.parentId !== null && form.parentId !== (seed.parentId ?? null)) return true;
  const branch = form.gitWorkBranch.trim();
  if (branch !== "" && branch !== (seed.gitWorkBranch ?? "").trim()) return true;
  return false;
}
