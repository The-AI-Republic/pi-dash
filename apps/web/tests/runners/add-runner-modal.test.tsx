/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

// These cases exercise the web picker. Desktop's native computer hook is
// covered separately and must not pull native services into this fixture.
vi.mock("@/components/runners/this-computer", () => ({
  useThisComputer: () => ({ localEngineRunnerIds: new Set<string>() }),
}));

const {
  apiBaseUrl,
  listPods,
  listProjects,
  setToast,
  listDevMachines,
  createRunnerOnMachine,
  getCreateRunnerOnMachineStatus,
} = vi.hoisted(() => ({
  apiBaseUrl: { value: "http://localhost:8000" },
  listPods: vi.fn(),
  listProjects: vi.fn(),
  setToast: vi.fn(),
  listDevMachines: vi.fn(),
  createRunnerOnMachine: vi.fn(),
  getCreateRunnerOnMachineStatus: vi.fn(),
}));

vi.mock("@pi-dash/constants", () => ({
  get API_BASE_URL() {
    return apiBaseUrl.value;
  },
}));

vi.mock("@pi-dash/services", () => ({
  PodService: class {
    list = listPods;
  },
  RunnerService: class {
    listDevMachines = listDevMachines;
    createRunnerOnMachine = createRunnerOnMachine;
    getCreateRunnerOnMachineStatus = getCreateRunnerOnMachineStatus;
  },
}));

vi.mock("@/services/project", () => ({
  ProjectService: class {
    getProjectsLite = listProjects;
  },
}));

vi.mock("@pi-dash/i18n", () => ({
  useTranslation: () => ({
    t: (key: string, vars?: Record<string, unknown>) => (vars ? `${key}:${JSON.stringify(vars)}` : key),
  }),
}));

vi.mock("@pi-dash/propel/toast", () => ({
  TOAST_TYPE: { ERROR: "ERROR", SUCCESS: "SUCCESS" },
  setToast,
}));

vi.mock("@pi-dash/propel/button", () => ({
  Button: ({
    children,
    loading: _loading,
    variant: _variant,
    size: _size,
    ...props
  }: {
    children: React.ReactNode;
    loading?: boolean;
    variant?: string;
    size?: string;
  } & React.ButtonHTMLAttributes<HTMLButtonElement>) => <button {...props}>{children}</button>,
}));

vi.mock("@pi-dash/ui", async () => {
  const { forwardRef: fwd } = await import("react");
  type SelectProps = {
    value: string;
    onChange: (v: string) => void;
    children: React.ReactNode;
    disabled?: boolean;
  };
  // eslint-disable-next-line unicorn/consistent-function-scoping -- inside vi.mock factory; cannot hoist out
  const Sel = ({ value, onChange, children, disabled }: SelectProps) => (
    <select data-testid="select" value={value} disabled={disabled} onChange={(e) => onChange(e.target.value)}>
      <option value="" disabled>
        placeholder
      </option>
      {children}
    </select>
  );
  Sel.Option = ({ value, children }: { value: string; children: React.ReactNode }) => (
    <option value={value}>{children}</option>
  );
  return {
    ModalCore: ({ isOpen, children }: { isOpen: boolean; children: React.ReactNode }) =>
      isOpen ? <div role="dialog">{children}</div> : null,
    EModalPosition: { CENTER: "CENTER" },
    EModalWidth: { XXL: "XXL" },
    Input: fwd<HTMLInputElement, React.InputHTMLAttributes<HTMLInputElement>>(function Input(props, ref) {
      return <input ref={ref} {...props} />;
    }),
    CustomSelect: Sel,
  };
});

import { AddRunnerModal } from "@/components/runners/add-runner-modal";

const PROJECTS = [{ id: "project-1", identifier: "BROWSERX", name: "BrowserX" }];
const RUNNER_NAME_ERROR =
  "Runner name cannot contain spaces. It must start with a letter, digit, or underscore and contain only letters, digits, underscore, dot, or dash.";

const PODS = [
  {
    id: "pod-1",
    name: "pod-a",
    description: "",
    is_default: false,
    workspace: "workspace-1",
    project: "project-1",
    project_identifier: "BROWSERX",
    created_by: null,
    runner_count: 0,
    created_at: "2026-05-23T00:00:00Z",
    updated_at: "2026-05-23T00:00:00Z",
  },
];

const CONNECTED_MACHINE = {
  id: "machine-1",
  host_label: "work-pc",
  label: "Work PC",
  visibility: 0,
  runner_count: 1,
  online_runner_count: 0,
  control_online: true,
  last_seen_at: "2026-07-14T00:00:00Z",
  last_heartbeat_at: null,
  revoked_at: null,
  created_at: "2026-05-23T00:00:00Z",
  updated_at: "2026-07-14T00:00:00Z",
};

describe("AddRunnerModal", () => {
  beforeEach(() => {
    apiBaseUrl.value = "http://localhost:8000";
    listPods.mockReset().mockResolvedValue(PODS);
    listProjects.mockReset().mockResolvedValue(PROJECTS);
    listDevMachines.mockReset().mockResolvedValue([]);
    createRunnerOnMachine.mockReset();
    getCreateRunnerOnMachineStatus.mockReset();
    setToast.mockReset();
  });

  afterEach(() => {
    vi.clearAllMocks();
  });

  // SWR caches by key across tests in this file; pass a unique
  // workspaceId when a test needs fresh dev-machine data.
  function renderModal(workspaceId = "workspace-1", projectId?: string) {
    const onClose = vi.fn();
    const utils = render(
      <AddRunnerModal isOpen onClose={onClose} workspaceId={workspaceId} workspaceSlug="acme" projectId={projectId} />
    );
    return { ...utils, onClose };
  }

  it("generates the runner-add command for the selected project", async () => {
    const user = userEvent.setup();
    const workingDir = "/home/rich/dev/airepublic/open_source/s6/browserx";
    const runnerName = "browserx-local";
    renderModal();

    await screen.findByRole("option", { name: "BrowserX" });

    // selects: [0]=dev machine, [1]=project, [2]=pod, [3]=agent, [4]=model
    const selects = screen.getAllByTestId("select");
    await user.selectOptions(selects[1], "BROWSERX");
    await user.selectOptions(selects[2], "pod-a");
    await user.type(screen.getByPlaceholderText("my-laptop-runner"), runnerName);
    await user.type(screen.getByPlaceholderText("local dev machine project working dir"), workingDir);
    await user.selectOptions(selects[3], "codex");
    await user.click(screen.getByRole("button", { name: "Generate Runner" }));

    const command = await screen.findByText(
      (_content: string, node: Element | null) => node?.tagName.toLowerCase() === "pre"
    );
    expect(command.textContent).not.toContain("pidash auth login");
    expect(command.textContent).toContain("pidash runner add");
    expect(command.textContent).toContain("--url http://localhost:8000");
    expect(command.textContent).toContain("--workspace acme");
    expect(command.textContent).toContain("--project BROWSERX");
    expect(command.textContent).toContain("--pod pod-a");
    expect(command.textContent).toContain(`--name ${runnerName}`);
    expect(command.textContent).toContain(`--working-dir ${workingDir}`);
    expect(command.textContent).toContain("--agent codex");
    expect(command.textContent).not.toContain("pidash connect");
    expect(command.textContent).not.toContain("--token");
  });

  it("prefills and locks the project when opened from a project-scoped page", async () => {
    const user = userEvent.setup();
    // ``project-1`` is the route UUID; the modal resolves it to the BROWSERX
    // identifier from the projects-lite list.
    renderModal("workspace-scoped", "project-1");

    await screen.findByRole("option", { name: "BrowserX" });
    const projectSelect = screen.getAllByTestId("select")[1];
    await waitFor(() => expect(projectSelect).toHaveValue("BROWSERX"));
    // Field is locked — creating a runner for another project from inside a
    // project page is intentionally disallowed here.
    expect(projectSelect).toBeDisabled();

    // No user action on the Project field needed; the generated command
    // carries the prefilled identifier.
    await user.click(screen.getByRole("button", { name: "Generate Runner" }));
    const command = await screen.findByText(
      (_content: string, node: Element | null) => node?.tagName.toLowerCase() === "pre"
    );
    expect(command.textContent).toContain("--project BROWSERX");
  });

  it("leaves the project empty and editable when no projectId is supplied", async () => {
    renderModal("workspace-unscoped");

    await screen.findByRole("option", { name: "BrowserX" });
    const projectSelect = screen.getAllByTestId("select")[1];
    expect(projectSelect).toHaveValue("");
    expect(projectSelect).not.toBeDisabled();
  });

  it("lets the user go back and edit the form after generating a command", async () => {
    const user = userEvent.setup();
    const runnerName = "browserx-local";
    renderModal();

    await screen.findByRole("option", { name: "BrowserX" });

    await user.selectOptions(screen.getAllByTestId("select")[1], "BROWSERX");
    await user.type(screen.getByPlaceholderText("my-laptop-runner"), runnerName);
    await user.click(screen.getByRole("button", { name: "Generate Runner" }));

    await screen.findByText((_content: string, node: Element | null) => node?.tagName.toLowerCase() === "pre");
    await user.click(screen.getByRole("button", { name: "Back" }));

    expect(screen.getByPlaceholderText("my-laptop-runner")).toHaveValue(runnerName);
  });

  it("blocks invalid runner names before generating a command", async () => {
    const user = userEvent.setup();
    renderModal();

    await screen.findByRole("option", { name: "BrowserX" });

    await user.selectOptions(screen.getAllByTestId("select")[1], "BROWSERX");
    await user.type(screen.getByPlaceholderText("my-laptop-runner"), "test runner");
    await user.click(screen.getByRole("button", { name: "Generate Runner" }));

    const error = await screen.findByText(RUNNER_NAME_ERROR);
    expect(error).toBeInTheDocument();
    expect(error).toHaveClass("text-danger-primary");
    expect(
      screen.queryByText((_content: string, node: Element | null) => node?.tagName.toLowerCase() === "pre")
    ).not.toBeInTheDocument();
  });

  it("renders PowerShell-safe quoting for Windows users", async () => {
    const user = userEvent.setup();
    renderModal();

    await screen.findByRole("option", { name: "BrowserX" });

    const selects = screen.getAllByTestId("select");
    await user.selectOptions(selects[1], "BROWSERX");
    await user.type(screen.getByPlaceholderText("my-laptop-runner"), "rich.runner");
    await user.type(
      screen.getByPlaceholderText("local dev machine project working dir"),
      String.raw`C:\\Users\\rich\\My Project`
    );
    await user.click(screen.getByRole("button", { name: "Generate Runner" }));
    await user.click(screen.getByRole("button", { name: "PowerShell" }));

    const command = await screen.findByText(
      (_content: string, node: Element | null) => node?.tagName.toLowerCase() === "pre"
    );
    expect(command.textContent).toContain("--name rich.runner");
    expect(command.textContent).toContain(String.raw`--working-dir 'C:\\Users\\rich\\My Project'`);
    expect(command.textContent).not.toContain("'\\''");
  });

  it("warns when the command URL falls back to the browser origin", async () => {
    apiBaseUrl.value = "";
    const user = userEvent.setup();
    renderModal();

    await screen.findByRole("option", { name: "BrowserX" });
    await user.selectOptions(screen.getAllByTestId("select")[1], "BROWSERX");
    await user.click(screen.getByRole("button", { name: "Generate Runner" }));

    const command = await screen.findByText(
      (_content: string, node: Element | null) => node?.tagName.toLowerCase() === "pre"
    );
    expect(command.textContent).toContain(`--url ${window.location.origin}`);
    expect(
      screen.getByText("Using the current browser origin as the cloud URL because VITE_API_BASE_URL is not configured.")
    ).toBeInTheDocument();
  });

  it("creates the runner remotely on a connected dev machine", async () => {
    listDevMachines.mockResolvedValue([CONNECTED_MACHINE]);
    createRunnerOnMachine.mockResolvedValue({ request_id: "req-1" });
    getCreateRunnerOnMachineStatus.mockResolvedValue({
      request_id: "req-1",
      status: "ok",
      runner_id: "runner-uuid-1",
      runner_name: "runner_001",
    });
    const user = userEvent.setup();
    renderModal("workspace-remote-ok");

    await screen.findByRole("option", { name: "BrowserX" });
    // The connected machine is auto-selected; pick a project and submit.
    await screen.findByRole("option", { name: "Work PC" });
    await user.selectOptions(screen.getAllByTestId("select")[1], "BROWSERX");
    await user.click(screen.getByRole("button", { name: "Generate Runner" }));

    expect(await screen.findByText("Runner created", undefined, { timeout: 8000 })).toBeInTheDocument();
    expect(screen.getByText("runner_001")).toBeInTheDocument();
    expect(createRunnerOnMachine).toHaveBeenCalledWith(
      "machine-1",
      "workspace-remote-ok",
      expect.objectContaining({ project: "BROWSERX", agent: "claude-code" })
    );
    // No command panel in the remote flow.
    expect(
      screen.queryByText((_content: string, node: Element | null) => node?.tagName.toLowerCase() === "pre")
    ).not.toBeInTheDocument();
  }, 15_000);

  it("surfaces failure and offers the manual command when the machine is offline", async () => {
    listDevMachines.mockResolvedValue([CONNECTED_MACHINE]);
    createRunnerOnMachine.mockRejectedValue({ error: "machine_offline" });
    const user = userEvent.setup();
    renderModal("workspace-remote-offline");

    await screen.findByRole("option", { name: "BrowserX" });
    await screen.findByRole("option", { name: "Work PC" });
    await user.selectOptions(screen.getAllByTestId("select")[1], "BROWSERX");
    await user.click(screen.getByRole("button", { name: "Generate Runner" }));

    await screen.findByText(/Runner creation failed/);
    await user.click(screen.getByRole("button", { name: "Show manual command" }));

    const command = await screen.findByText(
      (_content: string, node: Element | null) => node?.tagName.toLowerCase() === "pre"
    );
    expect(command.textContent).toContain("pidash runner add");
    expect(command.textContent).toContain("--project BROWSERX");
  });
});
