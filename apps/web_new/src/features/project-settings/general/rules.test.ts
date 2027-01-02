// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// General-tab rules (parity/specs/project-settings-general.md §PSET-005–008):
// prefill, the short-code shaper, client validation, the write payload,
// conflict parsing, emblem values and the repository/bound states.

import { ApiError } from "@open-dash/api-client";
import { describe, expect, it } from "vitest";

import type { ProjectSettingsDetail } from "@open-dash/api-client";
import {
  BASE_BRANCH_CHARS_MESSAGE,
  buildGeneralPayload,
  canonicalRepositoryUrl,
  EMBLEM_MAX_BYTES,
  EMBLEM_SIZE_MESSAGE,
  EMBLEM_TYPE_MESSAGE,
  emblemFileError,
  generalConflictError,
  generalFormFrom,
  inferRepoProvider,
  reseatGeneralForm,
  IDENTIFIER_REQUIRED_MESSAGE,
  IDENTIFIER_TAKEN_CODE,
  IDENTIFIER_TAKEN_MESSAGE,
  IDENTIFIER_TOO_LONG_MESSAGE,
  IDENTIFIER_UNAVAILABLE_MESSAGE,
  identifierUnavailable,
  markEmblem,
  projectContextWasSet,
  unifiedEmoji,
  NAME_REQUIRED_MESSAGE,
  NAME_TAKEN_CODE,
  NAME_TAKEN_MESSAGE,
  NAME_TOO_LONG_MESSAGE,
  REPO_BRANCH_TOO_LONG_MESSAGE,
  REPO_DUPLICATE_MESSAGE,
  REPO_PROVIDER_LABELS,
  REPO_URL_INVALID_MESSAGE,
  REPO_URL_REQUIRED_MESSAGE,
  REPO_URL_TOO_LONG_MESSAGE,
  repositoryBoundState,
  reposRowsFrom,
  reposServerErrors,
  reposToPayload,
  repoIdentityKey,
  repoRowsValid,
  saveFailureMessage,
  shapeIdentifier,
  uploadedEmblem,
  validateGeneralFields,
  validateRepoRows,
  type GeneralFormValues,
  type RepoRow,
} from "./rules.js";

const STORED: ProjectSettingsDetail = {
  id: "223e4567-e89b-12d3-a456-426614174001",
  created_at: "2026-01-02T03:04:05Z",
  updated_at: "2026-02-03T04:05:06Z",
  created_by: null,
  updated_by: null,
  deleted_at: null,
  workspace: "123e4567-e89b-12d3-a456-426614174000",
  name: "Website relaunch",
  description: "Public site work",
  project_context: "Never push to main.",
  description_text: null,
  description_html: null,
  network: 2,
  identifier: "WEB",
  default_assignee: null,
  project_lead: null,
  emoji: null,
  icon_prop: null,
  module_view: true,
  cycle_view: false,
  issue_views_view: true,
  page_view: false,
  intake_view: true,
  inbox_view: false,
  is_time_tracking_enabled: false,
  is_issue_type_enabled: false,
  is_default: false,
  guest_view_all_features: false,
  members_can_edit_states: false,
  cover_image: null,
  cover_image_asset: null,
  cover_image_url: null,
  estimate: null,
  archive_in: 0,
  close_in: 0,
  logo_props: { in_use: "emoji", emoji: { value: "🌱" } },
  default_state: null,
  archived_at: null,
  timezone: "Europe/Lisbon",
  external_source: null,
  external_id: null,
  repo_url: "https://github.com/acme/site",
  base_branch: "develop",
  is_favorite: false,
  sort_order: null,
  member_role: null,
  anchor: null,
  members: [],
  next_work_item_sequence: 1,
  agent_executor_options: [{ kind: "local_runner", available: true, reason_code: "" }],
  default_agent_executor: "cloud_agent",
  agent_ticking_enabled: true,
  agent_default_max_ticks: 7,
  agent_default_interval_seconds: 21_600,
  agent_review_default_interval_seconds: 21_600,
  agent_test_default_interval_seconds: 21_600,
};

function values(overrides: Partial<GeneralFormValues> = {}): GeneralFormValues {
  return { ...generalFormFrom(STORED), ...overrides };
}

function row(overrides: Partial<RepoRow> = {}): RepoRow {
  return {
    id: "223e4567-e89b-12d3-a456-426614174010",
    url: "https://github.com/acme/site",
    provider: "github",
    baseBranch: "develop",
    ...overrides,
  };
}

describe("generalFormFrom", () => {
  it("prefills every editable field from the stored row", () => {
    const form = generalFormFrom(STORED);
    expect(form).toMatchObject({
      name: "Website relaunch",
      identifier: "WEB",
      description: "Public site work",
      projectContext: "Never push to main.",
      network: 2,
      timezone: "Europe/Lisbon",
      repoUrl: "https://github.com/acme/site",
    });
    // Servers that predate the list answer no repos key: the stored
    // legacy URL still renders as the one row.
    expect(form.repos).toHaveLength(1);
    expect(form.repos[0]).toMatchObject({
      url: "https://github.com/acme/site",
      provider: "github",
      baseBranch: "develop",
    });
    expect(typeof form.repos[0]?.id).toBe("string");
    expect(form.logoProps).toEqual(STORED.logo_props);
  });

  it("normalizes visibility", () => {
    const form = generalFormFrom({ ...STORED, network: 5, default_agent_executor: "" });
    expect(form.network).toBe(0);
  });
});

describe("reseatGeneralForm", () => {
  it("re-reads the saved row", () => {
    expect(reseatGeneralForm({ ...STORED, name: "Renamed" })).toMatchObject({ name: "Renamed" });
  });
});

describe("shapeIdentifier", () => {
  it("drops separators and uppercases without truncating", () => {
    expect(shapeIdentifier("ab-12_cd")).toBe("AB12CD");
    // Over-long input stays intact so validation can flag it (PSET-006).
    expect(shapeIdentifier("abcdefghijkl")).toBe("ABCDEFGHIJKL");
  });

  it("keeps non-Latin letters and digits", () => {
    expect(shapeIdentifier("проект-1")).toBe("ПРОЕКТ1");
  });
});

describe("validateGeneralFields", () => {
  it("accepts the prefilled form", () => {
    expect(validateGeneralFields(values())).toEqual({});
  });

  it("requires a name and an identifier", () => {
    expect(validateGeneralFields(values({ name: "   ", identifier: " " }))).toEqual({
      name: NAME_REQUIRED_MESSAGE,
      identifier: IDENTIFIER_REQUIRED_MESSAGE,
    });
  });

  it("caps the name and the short code", () => {
    expect(validateGeneralFields(values({ name: "n".repeat(256) }))).toEqual({ name: NAME_TOO_LONG_MESSAGE });
    expect(validateGeneralFields(values({ identifier: "ABCDEFGHIJK" }))).toEqual({
      identifier: IDENTIFIER_TOO_LONG_MESSAGE,
    });
  });
});

describe("buildGeneralPayload", () => {
  it("carries the editable fields but never the repository URL, branch or run settings", () => {
    const payload = buildGeneralPayload({ values: values({ name: "New name" }) });
    expect(payload).toEqual({
      name: "New name",
      identifier: "WEB",
      description: "Public site work",
      project_context: "Never push to main.",
      network: 2,
      timezone: "Europe/Lisbon",
      logo_props: STORED.logo_props,
    });
    expect("repo_url" in payload).toBe(false);
    // Branches ride the repos list now; the general save carries none.
    expect("base_branch" in payload).toBe(false);
    // Runner is the only executor: the tab never writes one.
    expect("default_agent_executor" in payload).toBe(false);
    // Run settings ride the Issue Execution save instead.
    expect("agent_ticking_enabled" in payload).toBe(false);
    expect("agent_default_max_ticks" in payload).toBe(false);
    expect("agent_default_interval_seconds" in payload).toBe(false);
    expect("agent_review_default_interval_seconds" in payload).toBe(false);
    expect("agent_test_default_interval_seconds" in payload).toBe(false);
    expect("settings" in payload).toBe(false);
  });

  it("omits an unset empty context and keeps a deliberate clear", () => {
    // Unset project, field left empty: omit so the description fallback stays.
    const unset = buildGeneralPayload({ values: values({ projectContext: "" }), projectContextSet: false });
    expect("project_context" in unset).toBe(false);
    // Explicitly set (even to empty): the empty value is written.
    const cleared = buildGeneralPayload({ values: values({ projectContext: "" }), projectContextSet: true });
    expect(cleared.project_context).toBe("");
    // Typed value on an unset project is always sent.
    const filled = buildGeneralPayload({ values: values({ projectContext: "Run tests." }), projectContextSet: false });
    expect(filled.project_context).toBe("Run tests.");
  });
});

describe("projectContextWasSet", () => {
  it("reads the settings bag and falls back to the top-level value", () => {
    // The API reports "" at the top level for an unset key too.
    expect(projectContextWasSet({ ...STORED, project_context: "" })).toBe(false);
    // A set-but-empty settings key is distinguishable from unset.
    expect(projectContextWasSet({ ...STORED, project_context: "", settings: { project_context: "" } })).toBe(true);
    expect(projectContextWasSet({ ...STORED, project_context: "", settings: { project_context: "Never push." } })).toBe(
      true
    );
    // A non-empty top-level value with no settings bag still counts as set.
    expect(projectContextWasSet({ ...STORED })).toBe(true);
  });
});

describe("identifierUnavailable", () => {
  it("turns a hit into the field error and a free name into none", () => {
    expect(identifierUnavailable({ exists: 2 })).toBe(IDENTIFIER_UNAVAILABLE_MESSAGE);
    expect(identifierUnavailable({ exists: 0 })).toBeNull();
  });
});

describe("saveFailureMessage", () => {
  it("reads an Error's message and stringifies anything else", () => {
    expect(saveFailureMessage(new Error("Request failed"))).toBe("Request failed");
    expect(saveFailureMessage("offline")).toBe("offline");
    expect(saveFailureMessage(undefined)).toBe("undefined");
  });
});

describe("generalConflictError", () => {
  function conflict(fields: Record<string, string[]>): ApiError {
    return new ApiError({ status: 400, code: "validation", message: "invalid", fields });
  }

  it("maps each distinct taken code onto its own field", () => {
    expect(generalConflictError(conflict({ name: [NAME_TAKEN_CODE] }))).toEqual({
      field: "name",
      message: NAME_TAKEN_MESSAGE,
    });
    expect(generalConflictError(conflict({ identifier: [IDENTIFIER_TAKEN_CODE] }))).toEqual({
      field: "identifier",
      message: IDENTIFIER_TAKEN_MESSAGE,
    });
  });

  it("ignores other codes, foreign fields and non-API errors", () => {
    expect(generalConflictError(conflict({ name: ["REQUIRED"] }))).toBeNull();
    expect(generalConflictError(conflict({ identifier: ["REQUIRED"] }))).toBeNull();
    expect(generalConflictError(conflict({}))).toBeNull();
    expect(generalConflictError(new Error("boom"))).toBeNull();
    expect(generalConflictError(undefined)).toBeNull();
  });
});

describe("repositoryBoundState", () => {
  it("reads bound only on a bound status with an exact trimmed match", () => {
    const status = {
      bound: true as const,
      repo_url: "https://github.com/acme/site",
    };
    expect(repositoryBoundState({ ...status, bound: false }, status.repo_url)).toBe("bind");
    expect(repositoryBoundState(status as never, `  ${status.repo_url} `)).toBe("bound");
    expect(repositoryBoundState(status as never, "https://github.com/acme/other")).toBe("bind");
    expect(repositoryBoundState(status as never, "  ")).toBe("bind");
    expect(repositoryBoundState(status as never, "")).toBe("bind");
    expect(repositoryBoundState(undefined, status.repo_url)).toBe("bind");
    expect(repositoryBoundState({ bound: true } as never, "")).toBe("bind");
    expect(repositoryBoundState({ bound: true } as never, "https://github.com/acme/site")).toBe("bind");
    expect(repositoryBoundState({ bound: true, repo_url: "" } as never, "https://github.com/acme/site")).toBe("bind");
  });

  it("compares a status row against the stored clone URL, not the web URL", () => {
    // The real status GET carries no top-level repo_url; the project stores
    // the canonical clone URL, which keeps the `.git` suffix the web URL drops.
    const status = {
      bound: true as const,
      repository: {
        web_url: "https://github.com/acme/site",
        clone_url_http: "https://github.com/acme/site.git",
      },
    };
    expect(canonicalRepositoryUrl(status)).toBe("https://github.com/acme/site.git");
    expect(repositoryBoundState(status, "https://github.com/acme/site.git")).toBe("bound");
    expect(repositoryBoundState(status, " https://github.com/acme/site.git ")).toBe("bound");
    expect(repositoryBoundState(status, "https://github.com/acme/site")).toBe("bind");
    expect(repositoryBoundState(status, "https://github.com/acme/other")).toBe("bind");
    expect(canonicalRepositoryUrl(undefined)).toBeUndefined();
    expect(canonicalRepositoryUrl({ repository: {} })).toBeUndefined();
  });

  it("falls back to the web URL only when neither canonical shape is present", () => {
    expect(canonicalRepositoryUrl({ repository: { web_url: "https://github.com/acme/site" } })).toBe(
      "https://github.com/acme/site"
    );
    expect(
      canonicalRepositoryUrl({ repo_url: "  ", repository: { clone_url_http: "https://git.test/acme/site.git" } })
    ).toBe("https://git.test/acme/site.git");
    expect(
      canonicalRepositoryUrl({
        repo_url: "https://github.com/acme/site.git",
        repository: { clone_url_http: "https://git.test/acme/site.git" },
      })
    ).toBe("https://github.com/acme/site.git");
  });
});

describe("emblem values", () => {
  it("writes an emoji mark as the stored value record of decimal code points", () => {
    expect(markEmblem("emoji", "🌊")).toEqual({ in_use: "emoji", emoji: { value: "127754" } });
    expect(markEmblem("emoji", "🚀")).toEqual({ in_use: "emoji", emoji: { value: "128640" } });
    expect(markEmblem("emoji", "🛰️")).toEqual({ in_use: "emoji", emoji: { value: "128752-65039" } });
  });

  it("shapes an icon mark", () => {
    expect(markEmblem("icon", { name: "star", color: "#fff" })).toEqual({
      in_use: "icon",
      icon: { name: "star", color: "#fff" },
    });
  });

  it("joins a multi-codepoint emoji, and leaves a non-string value as given", () => {
    expect(unifiedEmoji("👩‍🚀")).toBe("128105-8205-128640");
    expect(markEmblem("emoji", 7)).toEqual({ in_use: "emoji", emoji: { value: 7 } });
  });

  it("stores an uploaded emblem as an upload record with its URL", () => {
    expect(uploadedEmblem("/api/assets/emblem.png")).toEqual({
      in_use: "upload",
      url: "/api/assets/emblem.png",
    });
  });

  it("accepts the four image types up to five megabytes", () => {
    for (const type of ["image/png", "image/jpeg", "image/webp", "image/gif"]) {
      expect(emblemFileError({ type, size: EMBLEM_MAX_BYTES })).toBeNull();
    }
  });

  it("refuses another type or an oversized image", () => {
    expect(emblemFileError({ type: "image/svg+xml", size: 10 })).toBe(EMBLEM_TYPE_MESSAGE);
    expect(emblemFileError({ type: "image/png", size: EMBLEM_MAX_BYTES + 1 })).toBe(EMBLEM_SIZE_MESSAGE);
  });
});

describe("reposRowsFrom", () => {
  it("reads the merged list as rows, filling providers and blank branches", () => {
    const rows = reposRowsFrom({
      ...STORED,
      repos: [
        {
          id: "223e4567-e89b-12d3-a456-426614174011",
          url: "https://github.com/acme/site",
          provider: "github",
          base_branch: "develop",
        },
        { id: "223e4567-e89b-12d3-a456-426614174012", url: "git@git.test:acme/other.git", base_branch: null },
      ],
    });
    expect(rows).toEqual([
      {
        id: "223e4567-e89b-12d3-a456-426614174011",
        url: "https://github.com/acme/site",
        provider: "github",
        baseBranch: "develop",
      },
      {
        id: "223e4567-e89b-12d3-a456-426614174012",
        url: "git@git.test:acme/other.git",
        provider: "other",
        baseBranch: "",
      },
    ]);
  });

  it("renders an empty list as empty, and a legacy-only URL as one fallback row", () => {
    expect(reposRowsFrom({ ...STORED, repos: [], repo_url: "https://github.com/acme/site" })).toEqual([]);
    const fallback = reposRowsFrom({ ...STORED, repo_url: "https://github.com/acme/site", base_branch: "" });
    expect(fallback).toHaveLength(1);
    expect(fallback[0]).toMatchObject({ url: "https://github.com/acme/site", provider: "github", baseBranch: "" });
    expect(reposRowsFrom({ ...STORED, repo_url: "  " })).toEqual([]);
  });
});

describe("inferRepoProvider", () => {
  it("reads the host, defaulting to other", () => {
    expect(inferRepoProvider("https://github.com/acme/site")).toBe("github");
    expect(inferRepoProvider("git@github.com:acme/site.git")).toBe("github");
    expect(inferRepoProvider("https://gitlab.com/acme/site")).toBe("gitlab");
    expect(inferRepoProvider("ssh://git@git.test/acme/site.git")).toBe("other");
    expect(inferRepoProvider("not a repo")).toBe("other");
    expect(REPO_PROVIDER_LABELS).toEqual({ github: "GitHub", gitlab: "GitLab", other: "Other" });
  });
});

describe("repoIdentityKey", () => {
  it("maps every URL form of one repo to one key", () => {
    const key = repoIdentityKey("https://github.com/acme/web");
    expect(key).toBe("github.com/acme/web");
    for (const form of [
      "https://github.com/acme/web/",
      "https://github.com/acme/web.git",
      "https://GITHUB.COM/acme/web",
      "https://github.com/ACME/WEB",
      "git@github.com:acme/web.git",
      "git@github.com:acme/web",
      "ssh://git@github.com/acme/web.git",
      "http://github.com/acme/web",
    ]) {
      expect(repoIdentityKey(form)).toBe(key);
    }
  });

  it("keeps non-GitHub owner case and query strings out of the key", () => {
    expect(repoIdentityKey("https://git.test/Acme/Web")).toBe("git.test/Acme/Web");
    expect(repoIdentityKey("https://git.test/acme/web?x=1#frag")).toBe("git.test/acme/web");
    expect(repoIdentityKey("https://gitlab.com/group/sub/repo")).toBe("gitlab.com/group/sub/repo");
  });

  it("refuses anything unparseable", () => {
    for (const bad of ["", "   ", "not a repo", "ftp://git.test/acme/web", "https://", "github.com", "git@test:"]) {
      expect(repoIdentityKey(bad)).toBeNull();
    }
  });
});

describe("validateRepoRows", () => {
  it("accepts clean rows", () => {
    expect(
      validateRepoRows([row(), row({ id: "id-2", url: "https://github.com/acme/other", baseBranch: "" })])
    ).toEqual([{}, {}]);
    expect(repoRowsValid([row()])).toBe(true);
  });

  it("requires a shaped URL within its cap", () => {
    expect(validateRepoRows([row({ url: "   " })])[0]?.url).toBe(REPO_URL_REQUIRED_MESSAGE);
    expect(validateRepoRows([row({ url: `https://git.test/${"x".repeat(600)}` })])[0]?.url).toBe(
      REPO_URL_TOO_LONG_MESSAGE
    );
    expect(validateRepoRows([row({ url: "not a repo" })])[0]?.url).toBe(REPO_URL_INVALID_MESSAGE);
    expect(repoRowsValid([row({ url: "not a repo" })])).toBe(false);
  });

  it("caps the branch with the server's charset", () => {
    expect(validateRepoRows([row({ baseBranch: "a".repeat(129) })])[0]?.baseBranch).toBe(REPO_BRANCH_TOO_LONG_MESSAGE);
    expect(validateRepoRows([row({ baseBranch: "feature branch" })])[0]?.baseBranch).toBe(BASE_BRANCH_CHARS_MESSAGE);
    expect(validateRepoRows([row({ baseBranch: "release/2.0_hotfix-1" })])[0]).toEqual({});
  });

  it("rejects two rows for one repository in another URL form", () => {
    const errors = validateRepoRows([row(), row({ id: "id-2", url: "git@github.com:acme/site.git" })]);
    expect(errors[0]).toEqual({});
    expect(errors[1]?.url).toBe(REPO_DUPLICATE_MESSAGE);
    expect(repoRowsValid([row(), row({ id: "id-2", url: "git@github.com:acme/site.git" })])).toBe(false);
  });
});

describe("reposToPayload", () => {
  it("trims URLs and writes blank branches as null", () => {
    expect(reposToPayload([row({ url: "  https://github.com/acme/site  ", baseBranch: "" })])).toEqual([
      { id: row().id, url: "https://github.com/acme/site", provider: "github", base_branch: null },
    ]);
    expect(reposToPayload([row()])[0]?.base_branch).toBe("develop");
  });
});

describe("reposServerErrors", () => {
  function refused(fields: Record<string, string[]>): ApiError {
    return new ApiError({ status: 400, code: "validation", message: "invalid", fields });
  }

  it("maps each entry message onto its row", () => {
    const parsed = reposServerErrors(
      refused({ settings: ["invalid value for repos: entry 1 is a duplicate of another repository in the list"] })
    );
    expect(parsed.rows.get(1)).toBe("is a duplicate of another repository in the list");
    expect(parsed.general).toEqual([]);
  });

  it("surfaces unindexed messages under the section", () => {
    const parsed = reposServerErrors(refused({ settings: ["settings must be a JSON object"] }));
    expect(parsed.rows.size).toBe(0);
    expect(parsed.general).toEqual(["settings must be a JSON object"]);
  });

  it("ignores foreign fields and non-API errors", () => {
    expect(reposServerErrors(refused({ name: ["REQUIRED"] })).rows.size).toBe(0);
    expect(reposServerErrors(new Error("boom")).general).toEqual([]);
    expect(reposServerErrors(undefined).general).toEqual([]);
  });
});
