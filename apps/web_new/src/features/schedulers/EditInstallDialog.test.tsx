// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Edit-install dialog (parity/specs/agents.md §3, AGT-010): every stored
// field pre-fills, the start converts from UTC to local, the recurrence
// builder reconstructs from the stored rule (raw when it cannot), save
// sends one PATCH and refreshes the caller, and a refusal keeps the dialog
// open with the typed values intact.
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { ApiError, type Scheduler, type SchedulerBinding } from "@open-dash/api-client";
import * as React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { createAppClient, resetAppClient } from "../../core/api/client.js";
import { ROLE_ADMIN, ROLE_MEMBER, sessionKeys } from "../../core/session/index.js";

const { contracts, notify } = vi.hoisted(() => ({
  contracts: {
    getScheduler: vi.fn(),
    listSchedulerBindings: vi.fn(),
    listPods: vi.fn(),
    updateScheduler: vi.fn(),
    updateSchedulerBinding: vi.fn(),
  },
  notify: { error: vi.fn(), success: vi.fn() },
}));

vi.mock("@open-dash/api-client", async (importOriginal) => {
  const original = await importOriginal<typeof import("@open-dash/api-client")>();
  return { ...original, ...contracts };
});
vi.mock("../../shared/shell/index.js", () => ({ notifyError: notify.error, notifySuccess: notify.success }));

import { schedulerKeys } from "./api.js";
import {
  EditInstallDialog,
  installDraftFromBinding,
  installUpdatePayload,
  templateUpdatePayload,
  templateValueFromScheduler,
} from "./EditInstallDialog.js";
import { bindingKeys, invalidateInstalls } from "./installData.js";
import { occurrenceKeys } from "./occurrences.js";
import { DEFAULT_TZID, isoToLocalStart } from "./schedule.js";

// Pin the zone so the repeated-hour case below runs the same wherever the
// suite runs. The other cases convert symmetrically and hold in any zone.
process.env.TZ = "America/Los_Angeles";

const SLUG = "acme";
const PROJECT = "p1";

function binding(overrides: Partial<SchedulerBinding> = {}): SchedulerBinding {
  return {
    id: "b1",
    scheduler: "s1",
    scheduler_slug: "weekly-review",
    scheduler_name: "Weekly review",
    scheduler_color: "#22c55e",
    project: PROJECT,
    workspace: "w1",
    dtstart: "2026-10-21T07:30:00Z",
    tzid: "Europe/Berlin",
    rrule: "FREQ=WEEKLY;BYDAY=MO,WE",
    rdates: [],
    exdates: [],
    extra_context: "Frame the week.",
    enabled: true,
    outcome_mode: "create_issue",
    pod: null,
    pod_name: null,
    next_run_at: null,
    last_run: null,
    last_run_status: null,
    last_run_ended_at: null,
    last_error: "",
    actor: null,
    created_at: "2026-10-01T00:00:00Z",
    updated_at: "2026-10-02T12:30:00Z",
    ...overrides,
  };
}

function scheduler(overrides: Partial<Scheduler> = {}): Scheduler {
  return {
    id: "s1",
    workspace: "w1",
    slug: "weekly-review",
    name: "Weekly review",
    description: "Look at the week.",
    prompt: "Review the week",
    color: "#22c55e",
    source: "builtin",
    is_builtin: false,
    is_enabled: true,
    active_binding_count: 2,
    created_at: "2026-10-01T00:00:00Z",
    updated_at: "2026-10-01T00:00:00Z",
    ...overrides,
  };
}

function setup(props: { binding: SchedulerBinding | null; onSaved?: () => void; workspaceRole?: number }) {
  const onClose = vi.fn();
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  queryClient.setQueryData(sessionKeys.workspaces, [
    {
      id: "w1",
      name: "Acme",
      slug: SLUG,
      logo_url: null,
      total_members: 2,
      role: props.workspaceRole ?? ROLE_ADMIN,
    },
  ]);
  queryClient.setQueryData(bindingKeys.list(SLUG, PROJECT), [props.binding ?? binding()]);
  const invalidate = vi.spyOn(queryClient, "invalidateQueries");
  const view = render(
    <QueryClientProvider client={queryClient}>
      <EditInstallDialog
        workspaceSlug={SLUG}
        projectId={PROJECT}
        binding={props.binding}
        onClose={onClose}
        onSaved={props.onSaved}
      />
    </QueryClientProvider>
  );
  return { onClose, queryClient, invalidate, view };
}

beforeEach(() => {
  vi.clearAllMocks();
  createAppClient("https://api.test", () => new Promise<never>(() => {}));
  contracts.listPods.mockResolvedValue([]);
  contracts.getScheduler.mockResolvedValue(scheduler());
  contracts.updateScheduler.mockImplementation(
    async (_client: unknown, _slug: string, _id: string, input: Record<string, unknown>) => ({
      ...scheduler(),
      ...input,
    })
  );
  contracts.updateSchedulerBinding.mockResolvedValue({ ...binding(), tzid: "Asia/Tokyo" });
});
afterEach(() => {
  resetAppClient();
});

describe("installDraftFromBinding", () => {
  it("converts the stored instant to local wall time and passes the rule through", () => {
    const draft = installDraftFromBinding(binding());
    expect(draft.schedule.startsAt).toBe(isoToLocalStart("2026-10-21T07:30:00Z"));
    expect(draft.schedule.timeZone).toBe("Europe/Berlin");
    expect(draft.schedule.rrule).toBe("FREQ=WEEKLY;BYDAY=MO,WE");
    expect(draft.schedule.projectContext).toBe("Frame the week.");
    expect(draft.schedule.enabled).toBe(true);
    expect(draft.outcomeMode).toBe("create_issue");
    expect(draft.pod).toBeNull();
  });

  it("pre-fills the default zone for a blank stored one", () => {
    expect(installDraftFromBinding(binding({ tzid: "" })).schedule.timeZone).toBe(DEFAULT_TZID);
  });

  it("never sends a blank zone to the server", () => {
    const draft = installDraftFromBinding(binding({ tzid: "" }));
    draft.schedule.timeZone = "";
    expect(installUpdatePayload(draft).tzid).toBe(DEFAULT_TZID);
  });

  it("keeps a rule it cannot read exactly as stored", () => {
    const draft = installDraftFromBinding(binding({ rrule: "FREQ=HOURLY;BYHOUR=9" }));
    expect(draft.schedule.rrule).toBe("FREQ=HOURLY;BYHOUR=9");
  });
});

describe("installUpdatePayload", () => {
  it("writes every binding field and sends an empty pod as null", () => {
    const draft = installDraftFromBinding(binding({ pod: "pod1", outcome_mode: "apply_fix", enabled: false }));
    expect(installUpdatePayload(draft)).toEqual({
      dtstart: "2026-10-21T07:30:00.000Z",
      tzid: "Europe/Berlin",
      rrule: "FREQ=WEEKLY;BYDAY=MO,WE",
      extra_context: "Frame the week.",
      enabled: false,
      outcome_mode: "apply_fix",
      pod: "pod1",
    });
  });

  it("trims the context but hands the rule over untouched", () => {
    const draft = installDraftFromBinding(binding({ extra_context: "  padded  ", rrule: " FREQ=DAILY " }));
    expect(installUpdatePayload(draft)).toMatchObject({ extra_context: "padded", rrule: " FREQ=DAILY " });
  });

  it("keeps the stored start when the wall time is untouched in a repeated hour", () => {
    // 2026-11-01T09:15:00Z is the second (standard-time) 01:15 in
    // America/Los_Angeles; the edit form passes the binding's dtstart as
    // the original so saving without touching Starts at keeps the instant.
    const draft = installDraftFromBinding(binding({ dtstart: "2026-11-01T09:15:00Z" }));
    expect(draft.schedule.startsAt).toBe("2026-11-01T01:15");
    expect(installUpdatePayload(draft, "2026-11-01T09:15:00Z").dtstart).toBe("2026-11-01T09:15:00.000Z");
  });
});

async function expandTemplate(user: ReturnType<typeof userEvent.setup>): Promise<HTMLElement> {
  await user.click(screen.getByRole("button", { name: "Edit scheduler template" }));
  return screen.findByLabelText("Description (optional)");
}

describe("templateUpdatePayload", () => {
  it("returns only changed fields and never the handle", () => {
    const baseline = templateValueFromScheduler(scheduler());
    expect(templateUpdatePayload(baseline, baseline)).toBeNull();
    expect(
      templateUpdatePayload(baseline, {
        ...baseline,
        slug: "changed-handle",
        name: "  Weekly review  ",
        prompt: "Audit nightly",
      })
    ).toEqual({ prompt: "Audit nightly" });
    expect(
      templateUpdatePayload(baseline, {
        ...baseline,
        name: "  Renamed  ",
        description: "",
        color: "#ef4444",
      })
    ).toEqual({ name: "Renamed", description: "", color: "#ef4444" });
  });
});

describe("EditInstallDialog", () => {
  it("renders nothing but a closed dialog without a binding", () => {
    setup({ binding: null });
    expect(screen.queryByText("Edit scheduler install")).not.toBeInTheDocument();
  });

  it("pre-fills every field from the stored install", () => {
    setup({ binding: binding() });
    expect(screen.getByText("Edit scheduler install")).toBeInTheDocument();
    expect(screen.getByLabelText("Starts at")).toHaveValue(isoToLocalStart("2026-10-21T07:30:00Z"));
    expect(screen.getByLabelText("Time zone")).toHaveValue("Europe/Berlin");
    expect(screen.getByLabelText("Repeat interval")).toHaveValue(1);
    expect(screen.getByLabelText("Repeat unit")).toHaveValue("week");
    expect(screen.getByRole("button", { name: "Monday" })).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByRole("button", { name: "Wednesday" })).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByLabelText("Project context (optional)")).toHaveValue("Frame the week.");
    expect(screen.getByRole("switch")).toHaveAttribute("aria-checked", "true");
    expect(screen.getByRole("radio", { name: "Create issues" })).toBeChecked();
    expect(screen.getByLabelText("Pod")).toHaveValue("");
  });

  it("opens an inexpressible stored rule raw and submits it byte-identical", async () => {
    const user = userEvent.setup();
    const onSaved = vi.fn();
    setup({ binding: binding({ rrule: "FREQ=HOURLY;BYHOUR=9" }), onSaved });
    const raw = screen.getByLabelText("Recurrence (RRULE)");
    expect(raw).toBeVisible();
    expect(raw).toHaveValue("FREQ=HOURLY;BYHOUR=9");
    expect(screen.queryByRole("button", { name: "Advanced: rule text" })).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    await waitFor(() => expect(contracts.updateSchedulerBinding).toHaveBeenCalled());
    expect(contracts.updateSchedulerBinding).toHaveBeenCalledWith(
      expect.anything(),
      SLUG,
      PROJECT,
      "b1",
      expect.objectContaining({ rrule: "FREQ=HOURLY;BYHOUR=9" })
    );
  });

  it("keeps a stored rule byte-identical, padding included, when only other fields change", async () => {
    const user = userEvent.setup();
    setup({ binding: binding({ rrule: "FREQ=HOURLY;BYHOUR=9 " }) });
    expect(screen.getByLabelText("Recurrence (RRULE)")).toHaveValue("FREQ=HOURLY;BYHOUR=9 ");
    await user.click(screen.getByRole("radio", { name: "Apply fix" }));
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    await waitFor(() => expect(contracts.updateSchedulerBinding).toHaveBeenCalled());
    expect(contracts.updateSchedulerBinding.mock.calls[0]?.[4]).toMatchObject({ rrule: "FREQ=HOURLY;BYHOUR=9 " });
  });

  it("saves an untouched repeated-hour start back unchanged when only other fields change", async () => {
    // 2026-11-01T09:15:00Z is the second (standard-time) 01:15 in
    // America/Los_Angeles; the dialog must hand the stored instant to the
    // payload so the save does not move it to the first occurrence.
    const user = userEvent.setup();
    setup({ binding: binding({ dtstart: "2026-11-01T09:15:00Z" }) });
    expect(screen.getByLabelText("Starts at")).toHaveValue("2026-11-01T01:15");
    await user.click(screen.getByRole("radio", { name: "Apply fix" }));
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    await waitFor(() => expect(contracts.updateSchedulerBinding).toHaveBeenCalled());
    expect(contracts.updateSchedulerBinding.mock.calls[0]?.[4]).toMatchObject({ dtstart: "2026-11-01T09:15:00.000Z" });
  });

  it("opens a stored hourly rule in the builder with Hour selected", () => {
    setup({ binding: binding({ rrule: "FREQ=HOURLY;INTERVAL=2" }) });
    expect(screen.getByLabelText("Repeat unit")).toHaveValue("hour");
    expect(screen.getByLabelText("Repeat interval")).toHaveValue(2);
    expect(screen.getByText("Runs every 2 hours from the start time")).toBeInTheDocument();
    expect(screen.getByLabelText("Recurrence (RRULE)")).not.toBeVisible();
  });

  it("saves the full field set and settles the caller", async () => {
    const user = userEvent.setup();
    const onSaved = vi.fn();
    const { onClose, invalidate } = setup({ binding: binding(), onSaved });
    await user.selectOptions(screen.getByLabelText("Time zone"), "Asia/Tokyo");
    await user.type(screen.getByLabelText("Project context (optional)"), " Again");
    await user.click(screen.getByRole("radio", { name: "Apply fix" }));
    await user.click(screen.getByRole("switch"));
    await user.selectOptions(screen.getByLabelText("Repeat unit"), "month");
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    await waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(contracts.updateSchedulerBinding).toHaveBeenCalledWith(expect.anything(), SLUG, PROJECT, "b1", {
      dtstart: "2026-10-21T07:30:00.000Z",
      tzid: "Asia/Tokyo",
      rrule: "FREQ=MONTHLY;BYMONTHDAY=21",
      extra_context: "Frame the week. Again",
      enabled: false,
      outcome_mode: "apply_fix",
      pod: null,
    });
    expect(onSaved).toHaveBeenCalledTimes(1);
    expect(notify.success).toHaveBeenCalledWith("Install updated", "Subsequent runs use the new settings.");
    expect(invalidate).toHaveBeenCalledWith({ queryKey: bindingKeys.list(SLUG, PROJECT) });
  });

  it("sends the picked pod and the default when it is cleared", async () => {
    const user = userEvent.setup();
    contracts.listPods.mockResolvedValue([
      {
        id: "pod1",
        name: "RKT pool",
        description: "",
        is_default: true,
        workspace: "w1",
        project: PROJECT,
        project_identifier: "RKT",
        created_by: null,
        runner_count: 0,
        created_at: "2026-10-01T00:00:00Z",
        updated_at: "2026-10-01T00:00:00Z",
      },
    ]);
    setup({ binding: binding({ pod: "pod1" }) });
    await screen.findByRole("option", { name: "RKT pool (default)" });
    expect(screen.getByLabelText("Pod")).toHaveValue("pod1");
    await user.selectOptions(screen.getByLabelText("Pod"), "");
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    await waitFor(() => expect(contracts.updateSchedulerBinding).toHaveBeenCalled());
    expect(contracts.updateSchedulerBinding.mock.calls[0]?.[4]).toMatchObject({ pod: null });
  });

  it("submits null for a saved pod the project no longer has", async () => {
    const user = userEvent.setup();
    contracts.listPods.mockResolvedValue([
      {
        id: "pod2",
        name: "Replacement pool",
        description: "",
        is_default: true,
        workspace: "w1",
        project: PROJECT,
        project_identifier: "RKT",
        created_by: null,
        runner_count: 0,
        created_at: "2026-10-01T00:00:00Z",
        updated_at: "2026-10-01T00:00:00Z",
      },
    ]);
    setup({ binding: binding({ pod: "gone" }) });
    await screen.findByRole("option", { name: "Replacement pool (default)" });
    expect(screen.getByLabelText("Pod")).toHaveValue("");
    await user.click(screen.getByRole("radio", { name: "Apply fix" }));
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    await waitFor(() => expect(contracts.updateSchedulerBinding).toHaveBeenCalled());
    expect(contracts.updateSchedulerBinding.mock.calls[0]?.[4]).toMatchObject({ pod: null });
  });

  it("falls back to the default zone when the stored one is blank", async () => {
    const user = userEvent.setup();
    setup({ binding: binding({ tzid: "" }) });
    expect(screen.getByLabelText("Time zone")).toHaveValue(DEFAULT_TZID);
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    await waitFor(() => expect(contracts.updateSchedulerBinding).toHaveBeenCalled());
    expect(contracts.updateSchedulerBinding.mock.calls[0]?.[4]).toMatchObject({ tzid: DEFAULT_TZID });
  });

  it("refuses an empty start locally and sends nothing", async () => {
    const user = userEvent.setup();
    setup({ binding: binding() });
    await user.clear(screen.getByLabelText("Starts at"));
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    expect(await screen.findByText("Start time is required.")).toBeInTheDocument();
    expect(contracts.updateSchedulerBinding).not.toHaveBeenCalled();
  });

  it("keeps the dialog open with the typed rule when the server refuses, and re-raises a fixable rule", async () => {
    const user = userEvent.setup();
    contracts.updateSchedulerBinding.mockRejectedValue(
      new ApiError({ status: 400, code: "invalid", message: "Bad Request", fields: { rrule: ["Unknown FREQ value."] } })
    );
    const onSaved = vi.fn();
    const { onClose } = setup({ binding: binding(), onSaved });
    await user.click(screen.getByRole("button", { name: "Advanced: rule text" }));
    await user.clear(screen.getByLabelText("Recurrence (RRULE)"));
    await user.type(screen.getByLabelText("Recurrence (RRULE)"), "FREQ=NOPE");
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    await waitFor(() => expect(notify.error).toHaveBeenCalledWith("Something went wrong", "Unknown FREQ value."));
    expect(onClose).not.toHaveBeenCalled();
    expect(onSaved).not.toHaveBeenCalled();
    expect(screen.getByLabelText("Recurrence (RRULE)")).toHaveValue("FREQ=NOPE");
    expect(contracts.updateSchedulerBinding.mock.calls[0]?.[4]).toMatchObject({ rrule: "FREQ=NOPE" });
  });

  it("blocks a second submit while the first is in flight", async () => {
    const user = userEvent.setup();
    let resolve: (value: SchedulerBinding) => void = () => undefined;
    contracts.updateSchedulerBinding.mockReturnValue(
      new Promise<SchedulerBinding>((settle) => {
        resolve = settle;
      })
    );
    setup({ binding: binding() });
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    const saving = await screen.findByRole("button", { name: "Saving…" });
    expect(saving).toBeDisabled();
    await user.click(saving);
    expect(contracts.updateSchedulerBinding).toHaveBeenCalledTimes(1);
    resolve(binding());
    await waitFor(() => expect(notify.success).toHaveBeenCalled());
  });

  it("refuses an implicit submit while a save is already in flight", async () => {
    const user = userEvent.setup();
    let resolve: (value: SchedulerBinding) => void = () => undefined;
    contracts.updateSchedulerBinding.mockReturnValue(
      new Promise<SchedulerBinding>((settle) => {
        resolve = settle;
      })
    );
    setup({ binding: binding() });
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    await screen.findByRole("button", { name: "Saving…" });
    const form = screen.getByRole("button", { name: "Saving…" }).closest("form");
    if (form === null) throw new Error("edit dialog form missing");
    form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    expect(contracts.updateSchedulerBinding).toHaveBeenCalledTimes(1);
    resolve(binding());
    await waitFor(() => expect(notify.success).toHaveBeenCalled());
  });

  it("asks the caller to close when Escape or the close control dismisses it", async () => {
    const user = userEvent.setup();
    const { onClose } = setup({ binding: binding() });
    await user.keyboard("{Escape}");
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));
    await user.click(screen.getByRole("button", { name: "Close dialog" }));
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(2));
  });

  it("closes from the cancel control", async () => {
    const user = userEvent.setup();
    const { onClose } = setup({ binding: binding() });
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    expect(onClose).toHaveBeenCalled();
    expect(contracts.updateSchedulerBinding).not.toHaveBeenCalled();
  });

  it("shows Edit scheduler template only to workspace admins and still saves the install for others", async () => {
    const user = userEvent.setup();
    setup({ binding: binding(), workspaceRole: ROLE_MEMBER });
    expect(screen.queryByRole("button", { name: "Edit scheduler template" })).not.toBeInTheDocument();
    await user.selectOptions(screen.getByLabelText("Repeat unit"), "month");
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    await waitFor(() => expect(contracts.updateSchedulerBinding).toHaveBeenCalledTimes(1));
    expect(contracts.getScheduler).not.toHaveBeenCalled();
    expect(contracts.updateScheduler).not.toHaveBeenCalled();
  });

  it("expands the template fields with the current values and the install count", async () => {
    const user = userEvent.setup();
    setup({ binding: binding() });
    const toggle = screen.getByRole("button", { name: "Edit scheduler template" });
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    await expandTemplate(user);
    expect(contracts.getScheduler).toHaveBeenCalledWith(expect.anything(), SLUG, "s1");
    expect(screen.getByLabelText("Name")).toHaveValue("Weekly review");
    expect(screen.getByLabelText("Slug")).toHaveValue("weekly-review");
    expect(screen.getByLabelText("Slug")).toBeDisabled();
    expect(screen.getByLabelText("Description (optional)")).toHaveValue("Look at the week.");
    expect(screen.getByLabelText("Prompt")).toHaveValue("Review the week");
    expect(screen.getByLabelText("Custom color")).toHaveValue("#22c55e");
    expect(screen.getByText(/2 active installs/)).toBeInTheDocument();
    expect(toggle).toHaveAttribute("aria-expanded", "true");
  });

  it("uses the singular install count in the shared-template notice", async () => {
    const user = userEvent.setup();
    contracts.getScheduler.mockResolvedValue(scheduler({ active_binding_count: 1 }));
    setup({ binding: binding() });
    await expandTemplate(user);
    expect(screen.getByText(/1 active install\)/)).toBeInTheDocument();
  });

  it("keeps a built-in definition editable like the workspace form, with the handle locked", async () => {
    const user = userEvent.setup();
    contracts.getScheduler.mockResolvedValue(scheduler({ is_builtin: true }));
    setup({ binding: binding() });
    await expandTemplate(user);
    expect(screen.getByLabelText("Slug")).toBeDisabled();
    expect(screen.getByLabelText("Name")).toBeEnabled();
    expect(screen.getByLabelText("Prompt")).toBeEnabled();
    expect(screen.getByLabelText("Description (optional)")).toBeEnabled();
  });

  it("asks before discarding template edits when collapsing", async () => {
    const user = userEvent.setup();
    setup({ binding: binding() });
    await expandTemplate(user);
    const name = screen.getByLabelText("Name");
    await user.clear(name);
    await user.type(name, "Renamed");
    await user.click(screen.getByRole("button", { name: "Edit scheduler template" }));
    expect(screen.getByText("Discard your unsaved scheduler template changes?")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Keep editing" }));
    expect(screen.queryByText("Discard your unsaved scheduler template changes?")).not.toBeInTheDocument();
    expect(screen.getByLabelText("Name")).toHaveValue("Renamed");
    await user.click(screen.getByRole("button", { name: "Edit scheduler template" }));
    await user.click(screen.getByRole("button", { name: "Discard changes" }));
    expect(screen.queryByLabelText("Name")).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Edit scheduler template" }));
    expect(await screen.findByLabelText("Name")).toHaveValue("Weekly review");
  });

  it("collapses without asking when the template is unchanged", async () => {
    const user = userEvent.setup();
    setup({ binding: binding() });
    await expandTemplate(user);
    await user.click(screen.getByRole("button", { name: "Edit scheduler template" }));
    expect(screen.queryByText("Discard your unsaved scheduler template changes?")).not.toBeInTheDocument();
    expect(screen.queryByLabelText("Name")).not.toBeInTheDocument();
  });

  it("saves changed template fields and the install in one save, refreshing every view", async () => {
    const user = userEvent.setup();
    const onSaved = vi.fn();
    const { onClose, invalidate } = setup({ binding: binding(), onSaved });
    await expandTemplate(user);
    const prompt = screen.getByLabelText("Prompt");
    await user.clear(prompt);
    await user.type(prompt, "Audit nightly");
    await user.selectOptions(screen.getByLabelText("Repeat unit"), "month");
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    await waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(contracts.updateScheduler).toHaveBeenCalledWith(expect.anything(), SLUG, "s1", { prompt: "Audit nightly" });
    expect(contracts.updateSchedulerBinding).toHaveBeenCalledWith(
      expect.anything(),
      SLUG,
      PROJECT,
      "b1",
      expect.objectContaining({ rrule: "FREQ=MONTHLY;BYMONTHDAY=21" })
    );
    expect(notify.success).toHaveBeenCalledWith(
      "Install and scheduler template updated",
      "Subsequent runs use the new settings."
    );
    expect(onSaved).toHaveBeenCalledTimes(1);
    expect(invalidate).toHaveBeenCalledWith({ queryKey: schedulerKeys.detail(SLUG, "s1") });
    expect(invalidate).toHaveBeenCalledWith({ queryKey: bindingKeys.list(SLUG, PROJECT) });
    expect(invalidate).toHaveBeenCalledWith({ queryKey: bindingKeys.detail(SLUG, PROJECT, "b1") });
    expect(invalidate).toHaveBeenCalledWith({ queryKey: occurrenceKeys.all(SLUG, PROJECT) });
  });

  it("sends no template update when the section is closed", async () => {
    const user = userEvent.setup();
    setup({ binding: binding() });
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    await waitFor(() => expect(contracts.updateSchedulerBinding).toHaveBeenCalledTimes(1));
    expect(contracts.updateScheduler).not.toHaveBeenCalled();
  });

  it("sends no template update when the section is open but unchanged", async () => {
    const user = userEvent.setup();
    setup({ binding: binding() });
    await expandTemplate(user);
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    await waitFor(() => expect(contracts.updateSchedulerBinding).toHaveBeenCalledTimes(1));
    expect(contracts.updateScheduler).not.toHaveBeenCalled();
    expect(notify.success).toHaveBeenCalledWith("Install updated", "Subsequent runs use the new settings.");
  });

  it("names the saved part and keeps template field errors when the template save fails", async () => {
    const user = userEvent.setup();
    contracts.updateScheduler.mockRejectedValue(
      new ApiError({
        status: 400,
        code: "invalid",
        message: "Bad Request",
        fields: { name: ["Use a shorter name."] },
      })
    );
    const onSaved = vi.fn();
    const { onClose } = setup({ binding: binding(), onSaved });
    await expandTemplate(user);
    const name = screen.getByLabelText("Name");
    await user.clear(name);
    await user.type(name, "A very long name");
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    await waitFor(() =>
      expect(notify.error).toHaveBeenCalledWith(
        "Scheduler template not saved",
        "The install settings were saved. The scheduler template was not saved: Use a shorter name."
      )
    );
    expect(contracts.updateSchedulerBinding).toHaveBeenCalledTimes(1);
    expect(onClose).not.toHaveBeenCalled();
    expect(onSaved).not.toHaveBeenCalled();
    expect(await screen.findByText("Use a shorter name.")).toBeInTheDocument();
    expect(screen.getByLabelText("Name")).toHaveValue("A very long name");
    expect(screen.getByLabelText("Name")).toBeEnabled();
    expect(screen.getByRole("button", { name: "Save changes" })).toBeEnabled();
  });

  it("names the saved part and keeps install field errors when the install save fails", async () => {
    const user = userEvent.setup();
    contracts.updateSchedulerBinding.mockRejectedValue(
      new ApiError({
        status: 400,
        code: "invalid",
        message: "Bad Request",
        fields: { rrule: ["Unknown FREQ value."] },
      })
    );
    const onSaved = vi.fn();
    const { onClose } = setup({ binding: binding(), onSaved });
    await expandTemplate(user);
    const prompt = screen.getByLabelText("Prompt");
    await user.clear(prompt);
    await user.type(prompt, "Audit nightly");
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    await waitFor(() =>
      expect(notify.error).toHaveBeenCalledWith(
        "Install settings not saved",
        "The scheduler template was saved. The install settings were not saved: Unknown FREQ value."
      )
    );
    expect(onClose).not.toHaveBeenCalled();
    expect(onSaved).not.toHaveBeenCalled();
    expect(await screen.findByText("Unknown FREQ value.")).toBeInTheDocument();
    expect(screen.getByLabelText("Prompt")).toHaveValue("Audit nightly");
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    await waitFor(() => expect(contracts.updateSchedulerBinding).toHaveBeenCalledTimes(2));
    expect(contracts.updateScheduler).toHaveBeenCalledTimes(1);
  });

  it("shows a duplicate-handle error under the Slug field on a refused template save", async () => {
    const user = userEvent.setup();
    contracts.updateScheduler.mockRejectedValue(
      new ApiError({
        status: 400,
        code: "invalid",
        message: "Bad Request",
        fields: { slug: ["This slug is already in use in this workspace."] },
      })
    );
    setup({ binding: binding() });
    await expandTemplate(user);
    const prompt = screen.getByLabelText("Prompt");
    await user.clear(prompt);
    await user.type(prompt, "Audit nightly");
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    expect(await screen.findByText("This slug is already in use in this workspace.")).toBeInTheDocument();
    expect(notify.error).toHaveBeenCalledWith(
      "Scheduler template not saved",
      "The install settings were saved. The scheduler template was not saved: This slug is already in use in this workspace."
    );
    expect(contracts.updateSchedulerBinding).toHaveBeenCalledTimes(1);
  });

  it("blocks both writes when a changed template field fails validation", async () => {
    const user = userEvent.setup();
    setup({ binding: binding() });
    await expandTemplate(user);
    await user.clear(screen.getByLabelText("Name"));
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    expect(await screen.findByText("Enter a scheduler name.")).toBeInTheDocument();
    expect(contracts.updateScheduler).not.toHaveBeenCalled();
    expect(contracts.updateSchedulerBinding).not.toHaveBeenCalled();
  });

  it("labels Description as optional in the expanded template section", async () => {
    const user = userEvent.setup();
    setup({ binding: binding() });
    await expandTemplate(user);
    expect(screen.getByLabelText("Description (optional)")).toHaveValue("Look at the week.");
  });
});

describe("invalidate helpers", () => {
  it("refreshes installs and the catalog together", async () => {
    const queryClient = new QueryClient();
    const invalidate = vi.spyOn(queryClient, "invalidateQueries").mockResolvedValue();
    await invalidateInstalls(queryClient, SLUG, PROJECT);
    expect(invalidate).toHaveBeenCalledTimes(2);
  });
});
