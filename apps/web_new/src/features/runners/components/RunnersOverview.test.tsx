// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Overview table and row actions (NEWFRONT-540, RUN-002/RUN-010/RUN-011).
// Seven columns, dash fallbacks, revoke only where credentials exist, a
// Details route per row, and the two confirmations with their failure toast.
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import type { Runner } from "@open-dash/api-client";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import * as React from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";

const navigate = vi.fn(async () => undefined);
const notifyError = vi.fn();
const notifyInfo = vi.fn();

vi.mock("@tanstack/react-router", async (importOriginal) => {
  const original = await importOriginal<typeof import("@tanstack/react-router")>();
  return { ...original, useNavigate: () => navigate };
});
vi.mock("./CreatePodDialog.js", () => ({
  CreatePodDialog: (props: { open: boolean; onClose: () => void }) =>
    props.open ? (
      <button type="button" onClick={props.onClose}>
        stub-create-dialog
      </button>
    ) : null,
}));
vi.mock("./EditPodDialog.js", () => ({
  EditPodDialog: (props: { pod: unknown; onClose: () => void }) =>
    props.pod === null ? null : (
      <button type="button" onClick={props.onClose}>
        stub-edit-dialog
      </button>
    ),
}));
vi.mock("./DeletePodDialog.js", () => ({
  DeletePodDialog: (props: { pod: { id: string } | null; onCancel: () => void; onDeleted: (id: string) => void }) =>
    props.pod === null ? null : (
      <button type="button" onClick={() => props.onDeleted(props.pod!.id)}>
        stub-delete-dialog
      </button>
    ),
}));
vi.mock("../../../shared/shell/index.js", async (importOriginal) => {
  const original = await importOriginal<typeof import("../../../shared/shell/index.js")>();
  return {
    ...original,
    notifyError: (title: string, description?: string) => notifyError(title, description),
    notifyInfo: (title: string, description?: string) => notifyInfo(title, description),
  };
});

import type { PodFilterState } from "../podFilter.js";
import {
  canPauseRunner,
  canRevokeRunner,
  DELETE_RUNNER_FAILED,
  PAUSE_RUNNER_FAILED,
  RESUME_RUNNER_FAILED,
  RUNNER_PAUSED_TITLE,
  REVOKE_RUNNER_FAILED,
  RUNNERS_EMPTY_TEXT,
  RUNNER_ACTION_FAILED_TITLE,
  RunnersOverview,
  runnerHeartbeat,
  runnerPausedInFlightText,
  runnerPlatform,
  runnerRowActions,
  runnerVersion,
} from "./RunnersOverview.js";

const runner = (overrides: Partial<Runner> = {}): Runner =>
  ({
    id: "r-1",
    name: "alpha-runner",
    status: "online",
    os: "linux",
    arch: "arm64",
    runner_version: "0.1.0",
    last_heartbeat_at: "2024-01-02T03:04:05Z",
    pod: "p-1",
    pod_detail: { id: "p-1", name: "Alpha pod" },
    enrolled_at: "2024-01-01T00:00:00Z",
    ...overrides,
  }) as Runner;

function state(runners: Runner[]): PodFilterState {
  return { selectedPodId: null, selectedPod: null, runners, toggle: vi.fn(), clear: vi.fn() };
}

function renderTable(
  runners: Runner[],
  handlers: {
    onDelete?: (id: string, options?: { purgeLocal?: boolean }) => Promise<void>;
    onRevoke?: (id: string) => Promise<void>;
    onSetPaused?: (id: string, paused: boolean) => Promise<{ inFlight: number }>;
  } = {}
) {
  const onDelete = handlers.onDelete ?? vi.fn(async () => undefined);
  const onRevoke = handlers.onRevoke ?? vi.fn(async () => undefined);
  render(
    <QueryClientProvider client={new QueryClient()}>
      <RunnersOverview
        scope={{ workspaceSlug: "acme" }}
        filter={state(runners)}
        pods={[]}
        podsLoading={false}
        podsFailed={false}
        onDelete={onDelete}
        onRevoke={onRevoke}
        onSetPaused={handlers.onSetPaused}
      />
    </QueryClientProvider>
  );
  return { onDelete, onRevoke };
}

beforeEach(() => {
  navigate.mockClear();
  notifyError.mockClear();
  notifyInfo.mockClear();
});

describe("cell helpers", () => {
  it("formats the platform cell with a dash fallback", () => {
    expect(runnerPlatform({ os: "linux", arch: "arm64" })).toBe("linux / arm64");
    expect(runnerPlatform({ os: "", arch: "" })).toBe("—");
  });

  it("formats the version cell with a dash fallback", () => {
    expect(runnerVersion({ runner_version: "1.2.3" })).toBe("1.2.3");
    expect(runnerVersion({ runner_version: "" })).toBe("—");
  });

  it("localizes the heartbeat and dashes a never-seen runner", () => {
    expect(runnerHeartbeat({ last_heartbeat_at: "2024-01-02T03:04:05Z" }, () => "local")).toBe("local");
    expect(runnerHeartbeat({ last_heartbeat_at: null })).toBe("—");
  });

  it("offers revoke only while credentials exist", () => {
    expect(canRevokeRunner(runner())).toBe(true);
    expect(canRevokeRunner(runner({ enrolled_at: null }))).toBe(false);
    expect(canRevokeRunner(runner({ status: "revoked" }))).toBe(false);
  });
});

describe("RunnersOverview table", () => {
  it("renders seven columns and one row per runner", () => {
    renderTable([
      runner(),
      runner({ id: "r-2", name: "beta-runner", status: "busy", pod_detail: { id: "p-2", name: "Beta pod" } as never }),
    ]);
    expect(screen.getByRole("heading", { name: "AI Workers" })).toBeInTheDocument();
    expect(screen.getByRole("region", { name: "AI Workers" })).toBeInTheDocument();
    const table = screen.getByRole("table");
    expect(
      within(table)
        .getAllByRole("columnheader")
        .map((cell) => cell.textContent)
    ).toEqual(["Name", "Pod", "Status", "OS / Arch", "Version", "Last heartbeat", "Actions"]);
    const rows = within(table).getAllByRole("row").slice(1);
    expect(rows).toHaveLength(2);
    expect(
      within(rows[0]!)
        .getAllByRole("cell")
        .map((cell) => cell.textContent)
    ).toEqual([
      "alpha-runner",
      "Alpha pod",
      "online",
      "linux / arm64",
      "0.1.0",
      new Date("2024-01-02T03:04:05Z").toLocaleString(),
      "DetailsRevokeDelete",
    ]);
    expect(within(rows[1]!).getAllByRole("cell")[2]).toHaveTextContent("busy");
  });

  it("shows the empty message in a single full-width cell", () => {
    renderTable([]);
    const rows = within(screen.getByRole("table")).getAllByRole("row");
    expect(rows).toHaveLength(2);
    expect(rows[1]).toHaveTextContent(RUNNERS_EMPTY_TEXT);
    expect(within(rows[1]!).getAllByRole("cell")).toHaveLength(1);
  });

  it("hides revoke for pending-enrolment and revoked rows", () => {
    renderTable([
      runner({ id: "r-p", name: "pending-runner", enrolled_at: null }),
      runner({ id: "r-v", name: "revoked-runner", status: "revoked" }),
    ]);
    const rows = screen.getAllByRole("row").slice(1);
    for (const row of rows) {
      expect(within(row).queryByRole("button", { name: "Revoke" })).toBeNull();
      expect(within(row).getByRole("button", { name: "Delete" })).toBeInTheDocument();
    }
  });

  it("badges the server status with no enrolment gate (NEWFRONT-557)", () => {
    renderTable([runner({ enrolled_at: null, status: "online" })]);
    expect(screen.getAllByRole("row")[1]).toHaveTextContent("online");
  });

  it("navigates to the detail route from the row", async () => {
    renderTable([runner()]);
    await userEvent.click(screen.getByRole("button", { name: "Details" }));
    expect(navigate).toHaveBeenCalledWith({ to: "/acme/runners/detail/r-1" });
  });

  it("builds project detail links under the project base", async () => {
    render(
      <QueryClientProvider client={new QueryClient()}>
        <RunnersOverview
          scope={{ workspaceSlug: "acme", projectId: "p-9" }}
          filter={state([runner()])}
          pods={[]}
          podsLoading={false}
          podsFailed={false}
          onDelete={vi.fn(async () => undefined)}
          onRevoke={vi.fn(async () => undefined)}
        />
      </QueryClientProvider>
    );
    await userEvent.click(screen.getByRole("button", { name: "Details" }));
    expect(navigate).toHaveBeenCalledWith({ to: "/acme/projects/p-9/runners/detail/r-1" });
  });
});

describe("RunnersOverview pod filter", () => {
  it("shows the active-pod bar and clears it through the affordance", async () => {
    const clear = vi.fn();
    render(
      <QueryClientProvider client={new QueryClient()}>
        <RunnersOverview
          scope={{ workspaceSlug: "acme" }}
          filter={{
            selectedPodId: "p-1",
            selectedPod: {
              id: "p-1",
              name: "Alpha pod",
              description: "",
              is_default: false,
              workspace: "ws-id",
              project: "p-1",
              project_identifier: "ALP",
              created_by: null,
              runner_count: 1,
              created_at: "2024-01-01T00:00:00Z",
              updated_at: "2024-01-01T00:00:00Z",
            },
            runners: [runner()],
            toggle: vi.fn(),
            clear,
          }}
          pods={[]}
          podsLoading={false}
          podsFailed={false}
          onDelete={vi.fn(async () => undefined)}
          onRevoke={vi.fn(async () => undefined)}
        />
      </QueryClientProvider>
    );
    expect(screen.getByText("Filtering runners by pod Alpha pod")).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Clear filter" }));
    expect(clear).toHaveBeenCalledTimes(1);
  });
});

describe("RunnersOverview row actions", () => {
  it("deletes through the confirmation and closes it on success", async () => {
    const { onDelete } = renderTable([runner()]);
    await userEvent.click(screen.getByRole("button", { name: "Delete" }));
    expect(screen.getByRole("dialog", { name: "Delete runner?" })).toBeInTheDocument();
    await userEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(onDelete).toHaveBeenCalledWith("r-1"));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(notifyError).not.toHaveBeenCalled();
  });

  it("offers an Open Dash Agent only Remove from project, then Delete once removed (design §11)", () => {
    const engine = { status: "online", enrolled_at: "2024-01-01T00:00:00Z", provisioning: "desktop_bundled" } as const;
    expect(runnerRowActions({ ...engine, revoked_at: null })).toEqual({ revoke: false, remove: true, delete: false });
    expect(runnerRowActions({ ...engine, revoked_at: "2024-02-01T00:00:00Z" })).toEqual({
      revoke: false,
      remove: false,
      delete: true,
    });
    expect(runnerRowActions({ ...engine, provisioning: "manual", revoked_at: null })).toEqual({
      revoke: true,
      remove: false,
      delete: true,
    });
  });

  it("removes an Open Dash Agent from the project by revoking it, never deleting its folder", async () => {
    const { onRevoke, onDelete } = renderTable([runner({ provisioning: "desktop_bundled", revoked_at: null })]);
    expect(screen.queryByRole("button", { name: "Delete" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Revoke" })).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: "Remove from project" }));
    const dialog = screen.getByRole("dialog", { name: "Remove from project?" });
    expect(dialog).toHaveTextContent("folder on the computer is kept");
    await userEvent.click(within(dialog).getByRole("button", { name: "Remove from project" }));
    await waitFor(() => expect(onRevoke).toHaveBeenCalledWith("r-1"));
    expect(onDelete).not.toHaveBeenCalled();
  });

  it("deletes a removed engine's row with the local purge off", async () => {
    const onDelete = vi.fn(async (_id: string, _options?: { purgeLocal?: boolean }) => undefined);
    renderTable([runner({ provisioning: "desktop_bundled", revoked_at: "2024-02-01T00:00:00Z", status: "revoked" })], {
      onDelete,
    });
    await userEvent.click(screen.getByRole("button", { name: "Delete" }));
    await userEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(onDelete).toHaveBeenCalledWith("r-1", { purgeLocal: false }));
  });

  it("revokes through the confirmation", async () => {
    const { onRevoke, onDelete } = renderTable([runner()]);
    await userEvent.click(screen.getByRole("button", { name: "Revoke" }));
    expect(screen.getByRole("dialog", { name: "Revoke runner?" })).toBeInTheDocument();
    await userEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Revoke" }));
    await waitFor(() => expect(onRevoke).toHaveBeenCalledWith("r-1"));
    expect(onDelete).not.toHaveBeenCalled();
  });

  it("toasts a failed delete and leaves the confirmation open", async () => {
    renderTable([runner()], {
      onDelete: vi.fn(async () => {
        throw new Error("boom");
      }),
    });
    await userEvent.click(screen.getByRole("button", { name: "Delete" }));
    await userEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(notifyError).toHaveBeenCalledWith(RUNNER_ACTION_FAILED_TITLE, DELETE_RUNNER_FAILED));
    expect(screen.getByRole("dialog", { name: "Delete runner?" })).toBeInTheDocument();
    // The action recovers: the confirm is usable for a retry.
    await waitFor(() =>
      expect(within(screen.getByRole("dialog")).getByRole("button", { name: "Delete" })).toBeEnabled()
    );
  });

  it("toasts a failed revoke", async () => {
    renderTable([runner()], {
      onRevoke: vi.fn(async () => {
        throw new Error("boom");
      }),
    });
    await userEvent.click(screen.getByRole("button", { name: "Revoke" }));
    await userEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Revoke" }));
    await waitFor(() => expect(notifyError).toHaveBeenCalledWith(RUNNER_ACTION_FAILED_TITLE, REVOKE_RUNNER_FAILED));
    expect(screen.getByRole("dialog", { name: "Revoke runner?" })).toBeInTheDocument();
  });

  it("locks the confirmation while the write is in flight", async () => {
    let release!: () => void;
    const onDelete = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          release = resolve;
        })
    );
    renderTable([runner()], { onDelete });
    await userEvent.click(screen.getByRole("button", { name: "Delete" }));
    await userEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Delete" }));
    await waitFor(() =>
      expect(within(screen.getByRole("dialog")).getByRole("button", { name: "Delete" })).toBeDisabled()
    );
    const cancel = within(screen.getByRole("dialog")).getByRole("button", { name: "Cancel" });
    expect(cancel).toHaveAttribute("aria-disabled", "true");
    await userEvent.click(cancel);
    expect(screen.getByRole("dialog", { name: "Delete runner?" })).toBeInTheDocument();
    await userEvent.keyboard("{Escape}");
    expect(screen.getByRole("dialog")).toBeInTheDocument();
    release();
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("cancels an idle confirmation without calling the writer", async () => {
    const { onDelete } = renderTable([runner()]);
    await userEvent.click(screen.getByRole("button", { name: "Delete" }));
    await userEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(onDelete).not.toHaveBeenCalled();
  });
});

describe("RunnersOverview pods wiring", () => {
  it("renders the pods section above the table", () => {
    renderTable([runner()]);
    expect(screen.getByRole("heading", { name: "Pods" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Create new pod" })).toBeInTheDocument();
  });

  it("opens each pod dialog from the section", async () => {
    renderTable([runner()]);
    await userEvent.click(screen.getByRole("button", { name: "Create new pod" }));
    expect(screen.getByRole("button", { name: "stub-create-dialog" })).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "stub-create-dialog" }));
    expect(screen.queryByRole("button", { name: "stub-create-dialog" })).toBeNull();
  });

  it("clears a filter on the the deleted pod and keeps any other", async () => {
    const clear = vi.fn();
    const selected = {
      id: "p-1",
      name: "Alpha pod",
      description: "",
      is_default: false,
      workspace: "ws-id",
      project: "p-1",
      project_identifier: "ALP",
      created_by: null,
      runner_count: 1,
      created_at: "2024-01-01T00:00:00Z",
      updated_at: "2024-01-01T00:00:00Z",
    };
    const filter: PodFilterState = {
      selectedPodId: "p-1",
      selectedPod: selected,
      runners: [runner()],
      toggle: vi.fn(),
      clear,
    };
    render(
      <QueryClientProvider client={new QueryClient()}>
        <RunnersOverview
          scope={{ workspaceSlug: "acme" }}
          filter={filter}
          pods={[selected]}
          podsLoading={false}
          podsFailed={false}
          onDelete={vi.fn(async () => undefined)}
          onRevoke={vi.fn(async () => undefined)}
        />
      </QueryClientProvider>
    );
    await userEvent.click(screen.getByRole("button", { name: "Pod actions for Alpha pod" }));
    await userEvent.click(await screen.findByRole("menuitem", { name: "Delete" }));
    await userEvent.click(screen.getByRole("button", { name: "stub-delete-dialog" }));
    expect(clear).toHaveBeenCalledTimes(1);
  });

  it("leaves an unrelated filter alone", async () => {
    const clear = vi.fn();
    const other = {
      id: "p-2",
      name: "Beta pod",
      description: "",
      is_default: false,
      workspace: "ws-id",
      project: "p-2",
      project_identifier: "BET",
      created_by: null,
      runner_count: 0,
      created_at: "2024-01-01T00:00:00Z",
      updated_at: "2024-01-01T00:00:00Z",
    };
    render(
      <QueryClientProvider client={new QueryClient()}>
        <RunnersOverview
          scope={{ workspaceSlug: "acme" }}
          filter={{ selectedPodId: "p-1", selectedPod: null, runners: [runner()], toggle: vi.fn(), clear }}
          pods={[other]}
          podsLoading={false}
          podsFailed={false}
          onDelete={vi.fn(async () => undefined)}
          onRevoke={vi.fn(async () => undefined)}
        />
      </QueryClientProvider>
    );
    await userEvent.click(screen.getByRole("button", { name: "Pod actions for Beta pod" }));
    await userEvent.click(await screen.findByRole("menuitem", { name: "Edit" }));
    expect(screen.getByRole("button", { name: "stub-edit-dialog" })).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Pod actions for Beta pod" }));
    await userEvent.click(await screen.findByRole("menuitem", { name: "Delete" }));
    await userEvent.click(screen.getByRole("button", { name: "stub-delete-dialog" }));
    expect(clear).not.toHaveBeenCalled();
  });

  it("shows the pod read failure inside the section", () => {
    render(
      <QueryClientProvider client={new QueryClient()}>
        <RunnersOverview
          scope={{ workspaceSlug: "acme" }}
          filter={state([runner()])}
          pods={undefined}
          podsLoading={false}
          podsFailed
          onDelete={vi.fn(async () => undefined)}
          onRevoke={vi.fn(async () => undefined)}
        />
      </QueryClientProvider>
    );
    expect(screen.getByText("Failed to load pods")).toBeInTheDocument();
    expect(screen.getByRole("table")).toBeInTheDocument();
  });
});

describe("engine runners in the table", () => {
  it("names engines by machine with an Open Dash Agent badge, and shows each own-agent runner's machine", () => {
    const machine = { id: "m-1", label: "Work laptop", host_label: "rich-mbp" };
    renderTable([
      runner({ id: "r-engine", name: "builtin-x", provisioning: "desktop_bundled", dev_machine_detail: machine }),
      runner({ id: "r-own", name: "codex-1", provisioning: "manual", dev_machine_detail: machine }),
    ]);
    expect(screen.getByText("Open Dash Agent · Work laptop")).toBeInTheDocument();
    expect(screen.getAllByTestId("runner-built-in-badge")).toHaveLength(1);
    expect(screen.getByText("codex-1")).toBeInTheDocument();
    expect(screen.getByTestId("runner-machine")).toHaveTextContent("Work laptop");
  });
});

describe("pod members panel", () => {
  const pod = {
    id: "p-1",
    name: "Alpha pod",
    description: "",
    is_default: true,
    project: "prj",
    project_identifier: "WEB",
    runner_count: 2,
  } as never;

  it("lists the selected pod's runners with their membership and owner actions", async () => {
    const onUpdateRunner = vi.fn(async () => undefined);
    const podDetail = { id: "p-1", name: "Alpha pod", project: "prj" } as never;
    const engine = runner({
      id: "r-engine",
      name: "builtin-x",
      provisioning: "desktop_bundled",
      pod_dispatch: "pinned_only",
      owner: "me",
      revoked_at: null,
      pod_detail: podDetail,
      dev_machine_detail: { id: "m-1", label: "Work laptop", host_label: "rich-mbp" },
    });
    const theirs = runner({
      id: "r-theirs",
      name: "their-runner",
      owner: "you",
      revoked_at: null,
      pod_detail: podDetail,
    });
    render(
      <QueryClientProvider client={new QueryClient()}>
        <RunnersOverview
          scope={{ workspaceSlug: "acme" }}
          filter={{ ...state([engine, theirs]), selectedPodId: "p-1", selectedPod: pod }}
          pods={[pod]}
          podsLoading={false}
          podsFailed={false}
          onDelete={vi.fn(async () => undefined)}
          onRevoke={vi.fn(async () => undefined)}
          userId="me"
          onUpdateRunner={onUpdateRunner}
        />
      </QueryClientProvider>
    );
    const panel = screen.getByTestId("pod-members");
    expect(panel).toHaveTextContent("Pod work: off");
    expect(panel).toHaveTextContent("Takes pod work");
    // Only the viewer's own runner carries an action.
    const addButtons = screen.getAllByRole("button", { name: "Add to pod" });
    expect(addButtons).toHaveLength(1);
    expect(screen.queryByRole("button", { name: "Remove from pod" })).toBeNull();
    await userEvent.click(addButtons[0]!);
    expect(onUpdateRunner).toHaveBeenCalledWith("r-engine", { pod_dispatch: "pod_member" });
  });

  it("toasts the reason when the server refuses", async () => {
    const onUpdateRunner = vi.fn(async () => {
      throw new Error("offline");
    });
    const own = runner({ id: "r-own", owner: "me", revoked_at: null, pod_dispatch: "pod_member" });
    render(
      <QueryClientProvider client={new QueryClient()}>
        <RunnersOverview
          scope={{ workspaceSlug: "acme" }}
          filter={{ ...state([own]), selectedPodId: "p-1", selectedPod: pod }}
          pods={[pod]}
          podsLoading={false}
          podsFailed={false}
          onDelete={vi.fn(async () => undefined)}
          onRevoke={vi.fn(async () => undefined)}
          userId="me"
          onUpdateRunner={onUpdateRunner}
        />
      </QueryClientProvider>
    );
    await userEvent.click(screen.getByRole("button", { name: "Remove from pod" }));
    expect(onUpdateRunner).toHaveBeenCalledWith("r-own", { pod_dispatch: "pinned_only" });
    await waitFor(() =>
      expect(notifyError).toHaveBeenCalledWith(
        "Couldn't change the runner's pod",
        "The runner is unchanged. Try again."
      )
    );
  });
});

describe("RunnersOverview per-runner pause", () => {
  it("offers pause on any live runner of a server that reports paused_at", () => {
    expect(canPauseRunner(runner({ paused_at: null, revoked_at: null }))).toBe(true);
    expect(canPauseRunner(runner({ paused_at: "2026-11-18T00:00:00Z", revoked_at: null }))).toBe(true);
    expect(canPauseRunner(runner({ revoked_at: null }))).toBe(false);
    expect(canPauseRunner(runner({ paused_at: null, revoked_at: "2026-11-18T00:00:00Z" }))).toBe(false);
    expect(canPauseRunner(runner({ paused_at: null, revoked_at: null, status: "revoked" }))).toBe(false);
  });

  it("words the in-flight notice and skips it when nothing is held", () => {
    expect(runnerPausedInFlightText(0)).toBeNull();
    expect(runnerPausedInFlightText(1)).toBe("1 run already assigned to this runner will still run.");
    expect(runnerPausedInFlightText(3)).toBe("3 runs already assigned to this runner will still run.");
  });

  it("hides the toggle without a writer", () => {
    renderTable([runner({ paused_at: null, revoked_at: null })]);
    expect(screen.queryByRole("button", { name: "Pause" })).toBeNull();
  });

  it("pauses a runner and tells the user what it still holds", async () => {
    const onSetPaused = vi.fn(async () => ({ inFlight: 2 }));
    renderTable([runner({ paused_at: null, revoked_at: null })], { onSetPaused });
    expect(screen.queryByTestId("runner-paused-badge")).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: "Pause" }));
    await waitFor(() => expect(onSetPaused).toHaveBeenCalledWith("r-1", true));
    await waitFor(() =>
      expect(notifyInfo).toHaveBeenCalledWith(
        RUNNER_PAUSED_TITLE,
        "2 runs already assigned to this runner will still run."
      )
    );
  });

  it("pauses quietly when the runner holds nothing", async () => {
    const onSetPaused = vi.fn(async () => ({ inFlight: 0 }));
    renderTable([runner({ paused_at: null, revoked_at: null })], { onSetPaused });
    await userEvent.click(screen.getByRole("button", { name: "Pause" }));
    await waitFor(() => expect(onSetPaused).toHaveBeenCalled());
    expect(notifyInfo).not.toHaveBeenCalled();
  });

  it("badges a paused runner and resumes it", async () => {
    const onSetPaused = vi.fn(async () => ({ inFlight: 0 }));
    renderTable([runner({ paused_at: "2026-11-18T00:00:00Z", revoked_at: null })], { onSetPaused });
    expect(screen.getByTestId("runner-paused-badge")).toHaveTextContent("Paused");
    await userEvent.click(screen.getByRole("button", { name: "Resume" }));
    await waitFor(() => expect(onSetPaused).toHaveBeenCalledWith("r-1", false));
  });

  it("toasts a failed pause and a failed resume", async () => {
    const failing = vi.fn(async () => {
      throw new Error("nope");
    });
    renderTable(
      [
        runner({ id: "r-1", name: "a", paused_at: null, revoked_at: null }),
        runner({ id: "r-2", name: "b", paused_at: "2026-11-18T00:00:00Z", revoked_at: null }),
      ],
      { onSetPaused: failing }
    );
    await userEvent.click(screen.getByRole("button", { name: "Pause" }));
    await waitFor(() => expect(notifyError).toHaveBeenCalledWith(RUNNER_ACTION_FAILED_TITLE, PAUSE_RUNNER_FAILED));
    await userEvent.click(screen.getByRole("button", { name: "Resume" }));
    await waitFor(() => expect(notifyError).toHaveBeenCalledWith(RUNNER_ACTION_FAILED_TITLE, RESUME_RUNNER_FAILED));
  });

  it("offers pause on an Open Dash Agent too", () => {
    renderTable([runner({ provisioning: "desktop_bundled", paused_at: null, revoked_at: null })], {
      onSetPaused: vi.fn(async () => ({ inFlight: 0 })),
    });
    expect(screen.getByRole("button", { name: "Pause" })).toBeInTheDocument();
  });
});
