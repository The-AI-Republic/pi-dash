// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Modal work-item type picker (NEWFRONT-984, ISS-129 type half). The
// create dialog renders this when the cloud bootstrap registers the
// type extension; the template and extra-property slots are out of
// parity scope (owner decision 2026-10-30, NEWFRONT-1038) and stay
// absent in every edition. Options come from the project type list, so
// a project without types offers "No type" only.
import { Combobox, type ComboboxOption } from "@open-dash/kit";
import { Tags } from "lucide-react";
import { useQuery } from "@tanstack/react-query";
import * as React from "react";

import type { IssueTypeExtensionProps } from "../create/issueTypeSeam.js";
import { describeChip, PropertyChip } from "../../../shared/pickers/PropertyChip.js";
import { editionOptionsKey } from "./EditionFilterSections.js";
import { getEditionIssuesProviders } from "./providers.js";

const NO_TYPE_ID = "";
const NO_TYPE_LABEL = "No type";

/** Project types for pickers outside the filter builder (registration-gated). */
export function useProjectWorkItemTypes(workspaceSlug: string, projectId: string, enabled = true) {
  const provider = getEditionIssuesProviders().workItemTypes;
  return useQuery({
    queryKey: editionOptionsKey(workspaceSlug, projectId, "types"),
    queryFn: () => provider!({ workspaceSlug, projectId }),
    enabled: provider !== undefined && enabled,
  });
}

function toComboboxOption(id: string, label: string): ComboboxOption {
  return { id, label, searchText: label };
}

export function IssueTypePicker({
  workspaceSlug,
  projectId,
  disabled,
  typeId,
  onTypeChange,
}: IssueTypeExtensionProps): React.ReactElement {
  const types = useProjectWorkItemTypes(workspaceSlug, projectId);
  const options = React.useMemo(
    () => [
      toComboboxOption(NO_TYPE_ID, NO_TYPE_LABEL),
      ...(types.data ?? []).map((option) => toComboboxOption(option.id, option.name)),
    ],
    [types.data]
  );
  const current = options.find((option) => option.id === (typeId ?? NO_TYPE_ID)) ?? options[0]!;
  const picked = typeId !== null;
  return (
    <Combobox
      trigger={
        <PropertyChip
          label={picked ? `Issue type: ${current.label}` : "Issue type"}
          icon={<Tags size={16} strokeWidth={1.5} className="text-(--text-muted)" aria-hidden="true" />}
          text={current.label}
          placeholder={!picked}
          tooltip={describeChip("Issue type", current.label, "The kind of work this item represents.")}
          disabled={disabled}
        />
      }
      options={options}
      value={typeId ?? NO_TYPE_ID}
      onSelect={(id) => onTypeChange(id === NO_TYPE_ID ? null : id)}
      listLabel="Issue types"
      searchLabel="Search issue types"
      emptyText="No work-item types"
      loading={types.isPending}
      loadingText="Loading issue types…"
      errorText={types.isError ? "Issue types failed to load." : undefined}
      disabled={disabled}
    />
  );
}
