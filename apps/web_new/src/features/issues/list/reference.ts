// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// List section names and strip values (parity/specs/issues.md §2,
// ISS-007/014). Group dimensions resolve ids to human names through the
// same reference reads the pickers use; the strip resolves a row's
// assignees, labels, modules and cycle without extra per-row fetches.

import type { CycleList, LabelList, ModuleList, ProjectList, State } from "@open-dash/api-client";
import * as React from "react";

import { useMe } from "../../../core/session/index.js";
import { useLabels } from "../labels/api.js";
import { stateWorkflowOrder } from "./grouping.js";
// Direct module imports keep the picker UI components out of the list's
// first-route chunk; only the reference reads and option shaping load here.
import { selectCycleOptions } from "../../../shared/pickers/cycles.js";
import { selectMemberOptions } from "../../../shared/pickers/members.js";
import {
  usePickerCycles,
  usePickerModules,
  usePickerProjectMembers,
  usePickerProjects,
  usePickerStates,
  usePickerWorkspaceMembers,
} from "../../../shared/pickers/reference.js";

/** Dimension → id-to-name map for section titles. */
export type GroupLabels = Partial<Record<string, ReadonlyMap<string, string>>>;

/** Dimension → section key order; dimensions without one keep the envelope's. */
export type GroupOrders = Partial<Record<string, readonly string[]>>;

export interface ListReferenceInput {
  workspaceSlug: string;
  projectId: string;
  /** Fetch grouping references; the strip reads states regardless. */
  dimension: string | null;
}

export interface ListReferences {
  labels: GroupLabels;
  /** Dimension → explicit section order (states: workflow order). */
  orders: GroupOrders;
  /** Workflow states in server order (the strip reads names and glyphs). */
  stateRows: State[];
  /** Name lookups the strip uses on each row. */
  stateNames: ReadonlyMap<string, string>;
  assigneeNames: ReadonlyMap<string, string>;
  labelNames: ReadonlyMap<string, string>;
  cycleNames: ReadonlyMap<string, string>;
  moduleNames: ReadonlyMap<string, string>;
  projectNames: ReadonlyMap<string, string>;
  /** Cycles still open; completed cycles render read-only. */
  openCycleIds: ReadonlySet<string>;
  projects: ProjectList;
  isLoading: boolean;
}

function nameMap(rows: ReadonlyArray<{ id: string; name: string }>): Map<string, string> {
  return new Map(rows.map((row) => [row.id, row.name]));
}

/**
 * Reference data for list sections and the inline strip. Grouping is the
 * only consumer of most dimensions, but the strip always needs states
 * (names plus the group behind the overdue flag) and projects (the
 * identifier prefix).
 */
export function useListReferences({ workspaceSlug, projectId, dimension }: ListReferenceInput): ListReferences {
  // Grouping decides section titles, but the row strip always reads the
  // same references: cycling/module membership gates the read-only state,
  // and labels, cycles and modules render as row values. Fetch them for
  // every grouping (including flat) so an ungrouped list never renders an
  // empty reference map or treats every cycle member as completed.
  const states = usePickerStates(workspaceSlug, projectId, true);
  const members = usePickerProjectMembers(workspaceSlug, projectId, true);
  const directory = usePickerWorkspaceMembers(workspaceSlug, true);
  const projects = usePickerProjects(workspaceSlug, true);
  const cycles = usePickerCycles(workspaceSlug, projectId, true);
  const modules = usePickerModules(workspaceSlug, projectId, true);
  const labels = useLabels(workspaceSlug, projectId, true);
  const me = useMe();

  const stateRows = states.data ?? [];
  const stateNames = React.useMemo(() => nameMap(stateRows), [stateRows]);
  const stateOrder = React.useMemo(() => stateWorkflowOrder(states.data ?? []), [states.data]);

  const memberRows = React.useMemo(() => {
    const options = selectMemberOptions({
      projectMembers: members.data,
      directory: directory.data ?? [],
      meId: me.data?.id ?? null,
      selectedIds: [],
    });
    return options.map((option) => ({ id: option.userId, name: option.searchText }));
  }, [members.data, directory.data, me.data?.id]);
  const assigneeNames = React.useMemo(() => nameMap(memberRows), [memberRows]);

  const labelRows: LabelList = labels.data ?? [];
  const labelNames = React.useMemo(() => nameMap(labelRows), [labelRows]);

  const cycleRows: CycleList = cycles.data ?? [];
  const cycleNames = React.useMemo(() => nameMap(cycleRows), [cycleRows]);
  const openCycleIds = React.useMemo(() => {
    const open = selectCycleOptions({ cycles: cycleRows, allowClear: false });
    return new Set(open.map((option) => option.id));
  }, [cycleRows]);

  const moduleRows: ModuleList = modules.data ?? [];
  const moduleNames = React.useMemo(() => nameMap(moduleRows), [moduleRows]);

  const projectRows: ProjectList = projects.data ?? [];
  const projectNames = React.useMemo(() => nameMap(projectRows), [projectRows]);

  const labelsByDimension: GroupLabels = {
    state: stateNames,
    labels: labelNames,
    assignees: assigneeNames,
    cycle: cycleNames,
    module: moduleNames,
    project: projectNames,
    team_project: projectNames,
  };
  if (dimension === "created_by") {
    const creators = new Map<string, string>();
    for (const option of selectMemberOptions({
      directory: directory.data ?? [],
      meId: me.data?.id ?? null,
      selectedIds: [],
    })) {
      creators.set(option.userId, option.searchText);
    }
    labelsByDimension.created_by = creators;
  }

  return {
    labels: labelsByDimension,
    orders: { state: stateOrder },
    stateRows,
    stateNames,
    assigneeNames,
    labelNames,
    cycleNames,
    moduleNames,
    projectNames,
    openCycleIds,
    projects: projectRows,
    isLoading:
      states.isPending ||
      projects.isPending ||
      labels.isPending ||
      members.isPending ||
      directory.isPending ||
      cycles.isPending ||
      modules.isPending,
  };
}
