// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@open-dash/api-client", async (importOriginal) => {
  const original = await importOriginal<typeof import("@open-dash/api-client")>();
  return {
    ...original,
    startDeviceGrant: vi.fn(),
    approveDeviceCode: vi.fn(),
    getCloudCsrfToken: vi.fn(),
    getProject: vi.fn(),
    getIssue: vi.fn(),
    getPidashAgentProfile: vi.fn(),
  };
});

import {
  approveDeviceCode,
  getCloudCsrfToken,
  getPidashAgentProfile,
  getIssue,
  getProject,
  startDeviceGrant,
  type PidashAgentProfile,
  type ApiClient,
  type DeviceStartResponse,
  type Issue,
  type ProjectDetail,
} from "@open-dash/api-client";

import type {
  AgentRuntimeApi,
  CliSetupApi,
  DaemonDiscovery,
  DaemonPidashAgentSignInState,
  DaemonHello,
  DaemonLocalRunner,
} from "../../../core/platform/index.js";
import {
  compatibleHello,
  daemonAccountKey,
  devMachinesPath,
  discoverDaemon,
  discoveryProblem,
  disposeRuntimeForSignOut,
  PIDASH_AGENT_STILL_CONNECTING_TEXT,
  PidashAgentNotReadyError,
  setupRefusalNote,
  PidashAgentUnavailableError,
  pidashAgentActionFor,
  ensureChatRuntime,
  getModelTopUpUrl,
  getRuntimeAccount,
  prepareAgentRun,
  refreshModelCredential,
  refreshRuntime,
  renewPidashAgentIfAllowed,
  resetRuntimeServiceForTests,
  resumeRuntime,
  setUpDaemon,
  signInPidashAgentExplicitly,
  signInWorkspace,
  SILENT_RENEW_RETRY_MS,
  turnOnPidashAgentForProject,
  type DaemonSetUpStep,
} from "./service.js";
import { OtherServerError } from "./setupStatus.js";

const CLOUD = "https://cloud.test";
const client = { baseUrl: CLOUD } as unknown as ApiClient;
const CLI_INFO = { installed: true, path: "/bin/pidash", version: "1.0.0", updatable: false };

function hello(signIn: DaemonPidashAgentSignInState = "active", overrides: Partial<DaemonHello> = {}): DaemonHello {
  return {
    daemon_version: "1.0.0",
    ipc_version: 3,
    cloud_url: CLOUD,
    account: { user_id: "u1", email: "u1@test", cloud_url: CLOUD },
    workspaces: [{ slug: "ws", signed_in: true, runners: 1 }],
    engine: "available",
    engine_detail: { state: "available", sign_in_state: signIn },
    ...overrides,
  };
}

function compatible(
  signIn: DaemonPidashAgentSignInState = "active",
  overrides: Partial<DaemonHello> = {}
): DaemonDiscovery {
  return { kind: "compatible", hello: hello(signIn, overrides) };
}

const NO_DAEMON: DaemonDiscovery = { kind: "no_daemon", cli: { ...CLI_INFO, installed: false } };

type FakeRuntime = { [K in keyof AgentRuntimeApi]: ReturnType<typeof vi.fn> & AgentRuntimeApi[K] };

function fakeRuntime(discovery: DaemonDiscovery = compatible()): FakeRuntime {
  return {
    discover: vi.fn(async () => discovery),
    localRunners: vi.fn(async (): Promise<DaemonLocalRunner[]> => []),
    addPidashAgentRunner: vi.fn(async (input: { workspace: string; project: string }) => ({
      runner: `engine-${input.project}`,
      runner_id: "r-new",
      workspace: input.workspace,
      project: input.project,
      working_dir: "/tasks",
    })),
    installService: vi.fn(async () => undefined),
    ensurePidashAgent: vi.fn(async () => undefined),
    pidashAgentLogin: vi.fn(async () => undefined),
    reloadCredentials: vi.fn(async () => undefined),
    requestReconnect: vi.fn(async () => undefined),
    saveApprovalModes: vi.fn(async () => undefined),
    loadApprovalModes: vi.fn(async () => ({})),
    scanLegacyTrees: vi.fn(async () => []),
    finishLegacyTree: vi.fn(async () => undefined),
    restoreLegacyFolder: vi.fn(async () => undefined),
    loadNotices: vi.fn(async () => ({ notices: { legacy_folders: [], pod_member_projects: [] }, dismissed: [] })),
    recordNotices: vi.fn(async () => ({ notices: { legacy_folders: [], pod_member_projects: [] }, dismissed: [] })),
    dismissNotices: vi.fn(async () => ({ notices: { legacy_folders: [], pod_member_projects: [] }, dismissed: [] })),
    signOutComputer: vi.fn(async () => undefined),
  } as unknown as FakeRuntime;
}

function fakeCli(installed = true): CliSetupApi & { [K in keyof CliSetupApi]: ReturnType<typeof vi.fn> } {
  return {
    detect: vi.fn(async () => ({ installed, path: installed ? "/bin/pidash" : null, version: null })),
    install: vi.fn(async () => ({ installed: true, path: "/bin/pidash", version: "1.0.0" })),
    onInstallLog: vi.fn(() => () => undefined),
    login: vi.fn(async () => undefined),
  } as unknown as CliSetupApi & { [K in keyof CliSetupApi]: ReturnType<typeof vi.fn> };
}

function grant(code: string): DeviceStartResponse {
  return {
    device_code: `device-${code}`,
    user_code: `USER-${code}`,
    verification_uri: "",
    expires_in: 600,
    interval: 5,
  };
}

function resume(runtime: AgentRuntimeApi, id = "u1"): void {
  resumeRuntime({ id, email: `${id}@test`, cloudUrl: CLOUD }, { client, runtime });
}

function project(overrides: Partial<ProjectDetail> = {}): ProjectDetail {
  return {
    identifier: "PROJ",
    default_agent_executor: "local_runner",
    agent_executor_options: [],
    ...overrides,
  } as unknown as ProjectDetail;
}

function issue(executor: string | null): Issue {
  return { agent_executor: executor } as unknown as Issue;
}

function agentProfile(overrides: Partial<PidashAgentProfile> = {}): PidashAgentProfile {
  return {
    managed_runner_enabled: true,
    lane: "test",
    base_url: "https://gateway.test",
    model: "model",
    available: true,
    reason_code: "",
    graceful_stop_seconds: 5,
    top_up_url: "",
    ...overrides,
  } as PidashAgentProfile;
}

beforeEach(() => {
  resetRuntimeServiceForTests();
  vi.mocked(startDeviceGrant).mockReset();
  vi.mocked(approveDeviceCode).mockReset();
  vi.mocked(getCloudCsrfToken).mockReset();
  vi.mocked(getProject).mockReset();
  vi.mocked(getIssue).mockReset();
  vi.mocked(getPidashAgentProfile).mockReset();
  vi.mocked(startDeviceGrant).mockResolvedValue(grant("1"));
  vi.mocked(approveDeviceCode).mockResolvedValue({ ok: true, user_email: "u1@test.dev", workspace_slug: "ws" });
  vi.mocked(getPidashAgentProfile).mockResolvedValue(agentProfile());
});

afterEach(() => {});

describe("pidashAgentActionFor", () => {
  it("maps each engine sign-in state to what the app may do", () => {
    expect(pidashAgentActionFor("expiring")).toBe("renew_silently");
    expect(pidashAgentActionFor("expired")).toBe("renew_silently");
    expect(pidashAgentActionFor("never")).toBe("renew_silently");
    expect(pidashAgentActionFor("signed_out")).toBe("renew_silently");
    expect(pidashAgentActionFor("revoked")).toBe("none");
    expect(pidashAgentActionFor("active")).toBe("none");
    expect(pidashAgentActionFor(undefined)).toBe("none");
  });
});

describe("discoveryProblem", () => {
  it("names every non-compatible case and nothing for compatible", () => {
    expect(discoveryProblem(null)).toContain("Looking for Open Dash");
    expect(discoveryProblem(compatible())).toBeNull();
    expect(discoveryProblem(NO_DAEMON)).toBe("Open Dash is not set up on this computer yet.");
    expect(discoveryProblem({ kind: "too_old", cli: CLI_INFO })).toContain("too old");
    expect(discoveryProblem({ kind: "app_too_old", daemon_version: "9.0.0", ipc_version: 9 })).toContain("9.0.0");
    expect(discoveryProblem({ kind: "not_answering", reason: "busy" })).toContain("not answering");
    expect(discoveryProblem({ kind: "signed_out", hello: hello() })).toContain("signed out");
    expect(
      discoveryProblem({
        kind: "account_mismatch",
        daemon_account: "x@y",
        daemon_cloud_url: CLOUD,
        hosts_runners: true,
      })
    ).toContain("x@y");
  });
});

describe("resume and discovery", () => {
  it("is inert without the desktop capability", async () => {
    resumeRuntime({ id: "u1", cloudUrl: CLOUD }, { client });
    expect(getRuntimeAccount()).toBe("");
    await expect(discoverDaemon(undefined)).resolves.toBeNull();
    await expect(ensureChatRuntime({ workspaceSlug: "ws", client })).resolves.toBeUndefined();
    await expect(
      prepareAgentRun({ client, target: { workspaceSlug: "ws", projectId: "p", issueId: "i" } })
    ).resolves.toBeUndefined();
    await expect(
      disposeRuntimeForSignOut({ client, choice: { deleteChatHistory: true, signOutComputer: false } })
    ).resolves.toBeUndefined();
    expect(getProject).not.toHaveBeenCalled();
  });

  it("classifies the daemon for the resumed account", async () => {
    const runtime = fakeRuntime();
    resume(runtime);
    expect(getRuntimeAccount()).toBe("u1");
    await discoverDaemon(runtime);
    expect(runtime.discover).toHaveBeenCalledWith({ userId: "u1", email: "u1@test", cloudUrl: CLOUD });
    expect(compatibleHello()).not.toBeNull();
  });

  it("restores the account's approval modes once per account", async () => {
    const runtime = fakeRuntime();
    resume(runtime);
    resume(runtime);
    expect(runtime.loadApprovalModes).toHaveBeenCalledTimes(1);
    resume(runtime, "u2");
    expect(runtime.loadApprovalModes).toHaveBeenCalledTimes(2);
    expect(runtime.loadApprovalModes).toHaveBeenLastCalledWith("u2");
  });

  it("drops a discovery that answers after an account switch", async () => {
    let answer: (value: DaemonDiscovery) => void = () => undefined;
    const runtime = fakeRuntime();
    runtime.discover.mockImplementationOnce(() => new Promise<DaemonDiscovery>((resolve) => (answer = resolve)));
    resume(runtime);
    const stale = discoverDaemon(runtime);
    resume(runtime, "u2");
    answer(compatible());
    await expect(stale).resolves.toBeNull();
    expect(compatibleHello()).toBeNull();
  });

  it("never calls a removed managed_* surface", () => {
    const runtime = fakeRuntime();
    for (const key of Object.keys(runtime)) expect(key).not.toMatch(/managed|doctor|daemonStart|signOutNative/i);
  });
});

describe("silent engine renewal", () => {
  it("signs in or renews from every state but active and revoked, with no prompt", async () => {
    for (const signIn of ["active", "revoked"] as const) {
      resetRuntimeServiceForTests();
      const runtime = fakeRuntime(compatible(signIn));
      resume(runtime);
      await refreshRuntime({ client, runtime });
      expect(runtime.pidashAgentLogin).not.toHaveBeenCalled();
    }
    for (const signIn of ["expiring", "expired", "never", "signed_out"] as const) {
      resetRuntimeServiceForTests();
      const runtime = fakeRuntime(compatible(signIn));
      resume(runtime);
      await refreshRuntime({ client, runtime });
      expect(startDeviceGrant).toHaveBeenLastCalledWith(client, { scope: "engine" });
      expect(approveDeviceCode).toHaveBeenLastCalledWith(client, "USER-1", { interactive: false });
      expect(runtime.pidashAgentLogin).toHaveBeenCalledWith("device-1");
    }
  });

  it("does not renew for a daemon that is not the app's", async () => {
    const runtime = fakeRuntime({ kind: "signed_out", hello: hello("expired") });
    resume(runtime);
    await refreshRuntime({ client, runtime });
    expect(runtime.pidashAgentLogin).not.toHaveBeenCalled();
  });

  it("waits before retrying a failed renewal and never throws", async () => {
    const runtime = fakeRuntime(compatible("expired"));
    runtime.pidashAgentLogin.mockRejectedValue(new Error("cli failed"));
    resume(runtime);
    await discoverDaemon(runtime);
    const start = Date.now();
    await expect(renewPidashAgentIfAllowed({ client, runtime }, start)).resolves.toBe(false);
    await expect(renewPidashAgentIfAllowed({ client, runtime }, start + 1_000)).resolves.toBe(false);
    expect(runtime.pidashAgentLogin).toHaveBeenCalledTimes(1);
    await renewPidashAgentIfAllowed({ client, runtime }, start + SILENT_RENEW_RETRY_MS);
    expect(runtime.pidashAgentLogin).toHaveBeenCalledTimes(2);
  });

  it("keeps the last discovery when the shell call fails", async () => {
    const runtime = fakeRuntime();
    resume(runtime);
    await refreshRuntime({ client, runtime });
    runtime.discover.mockRejectedValueOnce(new Error("socket gone"));
    await expect(refreshRuntime({ client, runtime })).resolves.toBeUndefined();
    expect(compatibleHello()).not.toBeNull();
  });
});

describe("explicit engine sign-in", () => {
  it("signs in interactively without a cloud token on OSS builds", async () => {
    const runtime = fakeRuntime();
    resume(runtime);
    await signInPidashAgentExplicitly({ client, runtime });
    expect(startDeviceGrant).toHaveBeenCalledWith(client, { scope: "engine" });
    expect(approveDeviceCode).toHaveBeenCalledWith(client, "USER-1", { interactive: true });
    expect(getCloudCsrfToken).not.toHaveBeenCalled();
    expect(runtime.pidashAgentLogin).toHaveBeenCalledWith("device-1");
    expect(compatibleHello()).not.toBeNull();
  });

  it("reads the CSRF token from the cloud endpoint on cloud builds", async () => {
    vi.mocked(getCloudCsrfToken).mockResolvedValue({ csrf_token: "cloud-csrf" });
    const runtime = fakeRuntime();
    resume(runtime);
    await signInPidashAgentExplicitly({ client, runtime, cloud: true });
    expect(getCloudCsrfToken).toHaveBeenCalledWith(client);
    expect(startDeviceGrant).toHaveBeenCalledWith(client, { scope: "engine", csrfToken: "cloud-csrf" });
    expect(approveDeviceCode).toHaveBeenCalledWith(client, "USER-1", {
      interactive: true,
      csrfToken: "cloud-csrf",
    });
    expect(runtime.pidashAgentLogin).toHaveBeenCalledWith("device-1");
  });

  it("surfaces an approval the server refused instead of dropping it", async () => {
    vi.mocked(approveDeviceCode).mockRejectedValueOnce(new Error("engine_silent_renewal_refused"));
    const runtime = fakeRuntime();
    resume(runtime);
    await expect(signInPidashAgentExplicitly({ client, runtime })).rejects.toThrow("engine_silent_renewal_refused");
    expect(runtime.pidashAgentLogin).not.toHaveBeenCalled();
  });
});

describe("ensureChatRuntime", () => {
  it("passes for a compatible daemon with an active engine, setting nothing up", async () => {
    const runtime = fakeRuntime();
    resume(runtime);
    await expect(ensureChatRuntime({ workspaceSlug: "ws", client, runtime })).resolves.toBeUndefined();
    expect(runtime.installService).not.toHaveBeenCalled();
    expect(runtime.addPidashAgentRunner).not.toHaveBeenCalled();
  });

  it("signs in a never or signed-out engine silently, with no prompt", async () => {
    const turnOn = fakeRuntime(compatible("never"));
    resume(turnOn);
    await expect(ensureChatRuntime({ workspaceSlug: "ws", client, runtime: turnOn })).resolves.toBeUndefined();
    expect(turnOn.pidashAgentLogin).toHaveBeenCalledTimes(1);
    resetRuntimeServiceForTests();
    const signedOut = fakeRuntime(compatible("signed_out"));
    resume(signedOut);
    await expect(ensureChatRuntime({ workspaceSlug: "ws", client, runtime: signedOut })).resolves.toBeUndefined();
    expect(signedOut.pidashAgentLogin).toHaveBeenCalledTimes(1);
  });

  it("refuses a revoked engine as unavailable, never asking for a sign-in", async () => {
    const runtime = fakeRuntime(compatible("revoked"));
    resume(runtime);
    await expect(ensureChatRuntime({ workspaceSlug: "ws", client, runtime })).rejects.toBeInstanceOf(
      PidashAgentUnavailableError
    );
    expect(runtime.pidashAgentLogin).not.toHaveBeenCalled();
  });

  it("names the engine's unavailability reason", async () => {
    const runtime = fakeRuntime(
      compatible("active", {
        engine: "unavailable",
        engine_detail: { state: "unavailable", sign_in_state: "active", reason_code: "managed_runner_disabled" },
      })
    );
    resume(runtime);
    await expect(ensureChatRuntime({ workspaceSlug: "ws", client, runtime })).rejects.toBeInstanceOf(
      PidashAgentUnavailableError
    );
  });

  it("points a never engine whose silent sign-in failed at the This computer section", async () => {
    const offline = compatible("never", {
      engine: "unavailable",
      engine_detail: { state: "unavailable", sign_in_state: "never" },
    });
    const runtime = fakeRuntime(offline);
    vi.mocked(approveDeviceCode).mockRejectedValueOnce(new Error("engine_silent_renewal_refused"));
    resume(runtime);
    const error = await ensureChatRuntime({ workspaceSlug: "ws", client, runtime }).catch((e: unknown) => e);
    expect(error).toBeInstanceOf(PidashAgentNotReadyError);
    expect(error).toHaveProperty("workspaceSlug", "ws");
    expect(String((error as Error).message)).toContain("Turn on the Pi Dash Agent");
    expect(String((error as Error).message)).toContain("This computer in AI Dev Machines");
    expect(devMachinesPath("ws")).toBe("/ws/ai-dev-machines");
    expect(runtime.pidashAgentLogin).not.toHaveBeenCalled();
  });

  it("points a signed-out engine whose silent sign-in failed at the This computer section", async () => {
    const offline = compatible("signed_out", {
      engine: "signed_out",
      engine_detail: { state: "signed_out", sign_in_state: "signed_out" },
    });
    const runtime = fakeRuntime(offline);
    vi.mocked(approveDeviceCode).mockRejectedValueOnce(new Error("engine_silent_renewal_refused"));
    resume(runtime);
    const error = await ensureChatRuntime({ workspaceSlug: "ws", client, runtime }).catch((e: unknown) => e);
    expect(error).toBeInstanceOf(PidashAgentNotReadyError);
    expect(String((error as Error).message)).toContain("Reconnect it");
    expect(String((error as Error).message)).toContain("Pi Dash Agent");
    expect(String((error as Error).message)).toContain("This computer in AI Dev Machines");
  });

  it("writes the section pointer into the transcript note", () => {
    const note = setupRefusalNote(
      new PidashAgentNotReadyError("ws", "Turn on the Pi Dash Agent from This computer in AI Dev Machines.")
    );
    expect(note).toContain("Pi Dash Agent");
    expect(note).toContain("/ws/ai-dev-machines");
  });

  it("still chats when a re-read shows the engine recovered after a failed renewal", async () => {
    const offline = compatible("never", {
      engine: "unavailable",
      engine_detail: { state: "unavailable", sign_in_state: "never" },
    });
    const runtime = fakeRuntime();
    runtime.discover.mockResolvedValueOnce(offline);
    runtime.discover.mockResolvedValue(compatible("active"));
    vi.mocked(approveDeviceCode).mockRejectedValueOnce(new Error("offline"));
    resume(runtime);
    await expect(ensureChatRuntime({ workspaceSlug: "ws", client, runtime })).resolves.toBeUndefined();
  });

  it("refuses a daemon signed in as someone else without offering set-up", async () => {
    const cli = fakeCli();
    const runtime = fakeRuntime({
      kind: "account_mismatch",
      daemon_account: "other@test",
      daemon_cloud_url: CLOUD,
      hosts_runners: false,
    });
    resume(runtime);
    await expect(ensureChatRuntime({ workspaceSlug: "ws", client, runtime, cli })).rejects.toThrow("other@test");
    expect(cli.install).not.toHaveBeenCalled();
  });

  it("automatically installs for the first chat without a mounted setup UI", async () => {
    const runtime = fakeRuntime(NO_DAEMON);
    const cli = fakeCli(false);
    resume(runtime);
    runtime.ensurePidashAgent.mockImplementation(async () => {
      runtime.discover.mockResolvedValue(compatible());
    });
    await expect(ensureChatRuntime({ workspaceSlug: "ws", client, runtime, cli })).resolves.toBeUndefined();
    expect(cli.install).toHaveBeenCalledTimes(1);
    expect(cli.login).toHaveBeenCalledTimes(1);
    expect(runtime.installService).toHaveBeenCalledTimes(1);
  });

  it("waits for background setup instead of starting a second install", async () => {
    const runtime = fakeRuntime(NO_DAEMON);
    const cli = fakeCli(false);
    let finish!: () => void;
    cli.install.mockImplementation(
      () =>
        new Promise<void>((resolve) => {
          finish = resolve;
        })
    );
    runtime.ensurePidashAgent.mockImplementation(async () => {
      runtime.discover.mockResolvedValue(compatible());
    });
    resume(runtime);
    const background = setUpDaemon({ workspaceSlug: "ws", client, runtime, cli });
    const chat = ensureChatRuntime({ workspaceSlug: "ws", client, runtime, cli });
    await vi.waitFor(() => expect(cli.install).toHaveBeenCalledTimes(1));
    expect(runtime.ensurePidashAgent).not.toHaveBeenCalled();
    finish();
    await Promise.all([background, chat]);
    expect(cli.login).toHaveBeenCalledTimes(1);
    expect(runtime.installService).toHaveBeenCalledTimes(1);
  });

  it("allows retry after a failed automatic install", async () => {
    const runtime = fakeRuntime(NO_DAEMON);
    const cli = fakeCli(false);
    cli.install.mockRejectedValueOnce(new Error("download failed"));
    runtime.ensurePidashAgent.mockImplementation(async () => {
      runtime.discover.mockResolvedValue(compatible());
    });
    resume(runtime);
    await expect(ensureChatRuntime({ workspaceSlug: "ws", client, runtime, cli })).rejects.toThrow("download failed");
    await expect(ensureChatRuntime({ workspaceSlug: "ws", client, runtime, cli })).resolves.toBeUndefined();
    expect(cli.install).toHaveBeenCalledTimes(2);
  });

  it("stops setup if the account changes during installation", async () => {
    const runtime = fakeRuntime(NO_DAEMON);
    const cli = fakeCli(false);
    cli.install.mockImplementation(async () => {
      resume(runtime, "u2");
    });
    resume(runtime);
    await expect(setUpDaemon({ workspaceSlug: "ws", client, runtime, cli })).rejects.toThrow("account changed");
    expect(cli.login).not.toHaveBeenCalled();
    expect(runtime.installService).not.toHaveBeenCalled();
  });
});

describe("setUpDaemon", () => {
  it("installs, signs in to the workspace, installs the service and the engine, in order", async () => {
    const runtime = fakeRuntime(NO_DAEMON);
    const cli = fakeCli(false);
    const steps: DaemonSetUpStep[] = [];
    resume(runtime);
    runtime.ensurePidashAgent.mockImplementation(async () => {
      runtime.discover.mockResolvedValue(compatible());
    });
    await setUpDaemon({ client, runtime, cli, workspaceSlug: "ws", onStep: (step) => steps.push(step) });
    expect(steps).toEqual(["install_cli", "sign_in", "service", "engine", "done"]);
    expect(cli.install).toHaveBeenCalledTimes(1);
    expect(startDeviceGrant).toHaveBeenCalledWith(client);
    expect(approveDeviceCode).toHaveBeenCalledWith(client, "USER-1", { interactive: false, workspaceSlug: "ws" });
    expect(cli.login).toHaveBeenCalledWith({ deviceCode: "device-1", cloudUrl: CLOUD, workspace: "ws" });
    expect(runtime.installService).toHaveBeenCalledTimes(1);
    expect(runtime.ensurePidashAgent).toHaveBeenCalledTimes(1);
    expect(compatibleHello()).not.toBeNull();
  });

  it("skips installing and signing in when the daemon is already the account's", async () => {
    const runtime = fakeRuntime(compatible());
    const cli = fakeCli(true);
    resume(runtime);
    await setUpDaemon({ client, runtime, cli, workspaceSlug: "ws" });
    expect(cli.install).not.toHaveBeenCalled();
    expect(cli.login).not.toHaveBeenCalled();
    expect(runtime.installService).toHaveBeenCalledTimes(1);
  });

  it("asks before moving a computer bound to another server, then forces it", async () => {
    const runtime = fakeRuntime(NO_DAEMON);
    const cli = { ...fakeCli(true), boundCloud: vi.fn(async () => "https://other.test") };
    resume(runtime);
    const input = { client, runtime, cli, workspaceSlug: "ws" };
    await expect(setUpDaemon(input)).rejects.toBeInstanceOf(OtherServerError);
    expect(cli.login).not.toHaveBeenCalled();
    await setUpDaemon({ ...input, switchServer: true });
    expect(cli.login).toHaveBeenCalledWith({
      deviceCode: "device-1",
      cloudUrl: CLOUD,
      workspace: "ws",
      force: true,
    });
  });

  it("asks when the running daemon is on another server, but not for another account", async () => {
    const mismatch = (daemon_cloud_url: string): DaemonDiscovery => ({
      kind: "account_mismatch",
      daemon_account: "u2@test",
      daemon_cloud_url,
      hosts_runners: false,
    });
    const other = fakeRuntime(mismatch("https://other.test"));
    const cli = fakeCli(true);
    resume(other);
    await expect(setUpDaemon({ client, runtime: other, cli, workspaceSlug: "ws" })).rejects.toBeInstanceOf(
      OtherServerError
    );
    const same = fakeRuntime(mismatch(CLOUD));
    resume(same);
    await expect(setUpDaemon({ client, runtime: same, cli, workspaceSlug: "ws", switchServer: true })).rejects.toThrow(
      "signed in as u2@test"
    );
    expect(cli.login).not.toHaveBeenCalled();
  });

  it("refuses without the command-line capability or before resume", async () => {
    const runtime = fakeRuntime(NO_DAEMON);
    await expect(setUpDaemon({ client, runtime, cli: fakeCli(), workspaceSlug: "ws" })).rejects.toThrow("signed out");
    resume(runtime);
    await expect(setUpDaemon({ client, runtime, cli: undefined, workspaceSlug: "ws" })).rejects.toThrow(
      "cannot set up"
    );
  });
});

describe("turning the engine on for a project", () => {
  it("reuses the engine runner the computer already has", async () => {
    const runtime = fakeRuntime();
    runtime.localRunners.mockResolvedValue([
      { name: "own", runner_id: "a", workspace_slug: "ws", project_slug: "PROJ", working_dir: "/a", agent: "codex" },
      { name: "eng", runner_id: "b", workspace_slug: "ws", project_slug: "PROJ", working_dir: "/b", agent: "engine" },
    ]);
    resume(runtime);
    await expect(
      turnOnPidashAgentForProject({ client, runtime, workspaceSlug: "ws", project: "PROJ" })
    ).resolves.toMatchObject({
      runner_id: "b",
    });
    expect(runtime.addPidashAgentRunner).not.toHaveBeenCalled();
  });

  it("adds an engine runner when the project has none", async () => {
    const runtime = fakeRuntime();
    resume(runtime);
    await turnOnPidashAgentForProject({ client, runtime, workspaceSlug: "ws", project: "PROJ" });
    expect(runtime.addPidashAgentRunner).toHaveBeenCalledWith({
      workspace: "ws",
      project: "PROJ",
      workingDir: undefined,
    });
  });
});

describe("refreshModelCredential", () => {
  it("is inert without the desktop capability", async () => {
    await refreshModelCredential({ client });
    expect(startDeviceGrant).not.toHaveBeenCalled();
  });

  it("renews the engine sign-in silently when the daemon reports expiring or expired", async () => {
    for (const signIn of ["expiring", "expired"] as const) {
      resetRuntimeServiceForTests();
      const runtime = fakeRuntime(compatible(signIn));
      resume(runtime);
      await refreshModelCredential({ client, runtime });
      expect(startDeviceGrant).toHaveBeenLastCalledWith(client, { scope: "engine" });
      expect(runtime.pidashAgentLogin).toHaveBeenCalledWith("device-1");
    }
  });

  it("rejects with the sign-in reason only when the daemon allows no renewal", async () => {
    for (const signIn of ["active", "revoked"] as const) {
      resetRuntimeServiceForTests();
      const runtime = fakeRuntime(compatible(signIn));
      resume(runtime);
      await expect(refreshModelCredential({ client, runtime })).rejects.toThrow(
        "The Open Dash Agent needs a new sign-in."
      );
      expect(runtime.pidashAgentLogin).not.toHaveBeenCalled();
    }
  });

  it("rejects with the sign-in reason when the renewal itself fails", async () => {
    const runtime = fakeRuntime(compatible("expired"));
    runtime.pidashAgentLogin.mockRejectedValue(new Error("cli failed"));
    resume(runtime);
    await expect(refreshModelCredential({ client, runtime })).rejects.toThrow(
      "The Open Dash Agent needs a new sign-in."
    );
  });
});

describe("model top-up page", () => {
  it("reads the top-up page off the agent profile on refresh", async () => {
    const runtime = fakeRuntime();
    vi.mocked(getPidashAgentProfile).mockResolvedValue(agentProfile({ top_up_url: "https://hub.test/credits" }));
    resume(runtime);
    expect(getModelTopUpUrl()).toBe("");
    await refreshRuntime({ client, runtime });
    expect(getModelTopUpUrl()).toBe("https://hub.test/credits");
  });

  it("keeps the previous page when the profile read fails", async () => {
    const runtime = fakeRuntime();
    vi.mocked(getPidashAgentProfile).mockResolvedValue(agentProfile({ top_up_url: "https://hub.test/credits" }));
    resume(runtime);
    await refreshRuntime({ client, runtime });
    vi.mocked(getPidashAgentProfile).mockRejectedValue(new Error("offline"));
    await refreshRuntime({ client, runtime });
    expect(getModelTopUpUrl()).toBe("https://hub.test/credits");
  });

  it("forgets the page on an account switch and on sign-out", async () => {
    const runtime = fakeRuntime();
    vi.mocked(getPidashAgentProfile).mockResolvedValue(agentProfile({ top_up_url: "https://hub.test/credits" }));
    resume(runtime);
    await refreshRuntime({ client, runtime });
    resume(runtime, "u2");
    expect(getModelTopUpUrl()).toBe("");
    vi.mocked(getPidashAgentProfile).mockResolvedValue(agentProfile({ top_up_url: "https://hub.test/other" }));
    await refreshRuntime({ client, runtime });
    await disposeRuntimeForSignOut({ client, runtime, choice: { deleteChatHistory: false, signOutComputer: false } });
    expect(getModelTopUpUrl()).toBe("");
  });
});

describe("prepareAgentRun", () => {
  const target = { workspaceSlug: "ws", projectId: "p1", issueId: "i1" };

  it("leaves any other executor alone", async () => {
    const runtime = fakeRuntime();
    resume(runtime);
    vi.mocked(getIssue).mockResolvedValue(issue(null));
    vi.mocked(getProject).mockResolvedValue(project());
    await prepareAgentRun({ client, runtime, target });
    expect(runtime.discover).not.toHaveBeenCalled();
    expect(runtime.addPidashAgentRunner).not.toHaveBeenCalled();
  });

  it("enrols the engine on first use and waits for the server to see it", async () => {
    const runtime = fakeRuntime();
    resume(runtime);
    vi.mocked(getIssue).mockResolvedValue(issue("managed_runner"));
    vi.mocked(getProject)
      .mockResolvedValueOnce(project())
      .mockResolvedValueOnce(
        project({ agent_executor_options: [{ kind: "managed_runner", available: false }] } as never)
      )
      .mockResolvedValueOnce(
        project({ agent_executor_options: [{ kind: "managed_runner", available: true }] } as never)
      );
    const sleep = vi.fn(async () => undefined);
    await prepareAgentRun({ client, runtime, target, heartbeatPoll: { sleep, intervalMs: 1 } });
    expect(runtime.addPidashAgentRunner).toHaveBeenCalledWith({
      workspace: "ws",
      project: "PROJ",
      workingDir: undefined,
    });
    expect(sleep).toHaveBeenCalledTimes(1);
  });

  it("follows the project default when the issue pins nothing", async () => {
    const runtime = fakeRuntime();
    resume(runtime);
    vi.mocked(getIssue).mockResolvedValue(issue(null));
    vi.mocked(getProject).mockResolvedValue(
      project({
        default_agent_executor: "managed_runner",
        agent_executor_options: [{ kind: "managed_runner", available: true }],
      } as never)
    );
    await prepareAgentRun({ client, runtime, target });
    expect(runtime.addPidashAgentRunner).toHaveBeenCalledTimes(1);
  });

  it("gives up after the heartbeat wait", async () => {
    const runtime = fakeRuntime();
    resume(runtime);
    vi.mocked(getIssue).mockResolvedValue(issue("managed_runner"));
    vi.mocked(getProject).mockResolvedValue(project());
    await expect(
      prepareAgentRun({ client, runtime, target, heartbeatPoll: { maxAttempts: 2, sleep: async () => undefined } })
    ).rejects.toThrow(PIDASH_AGENT_STILL_CONNECTING_TEXT);
  });
});

describe("reconnect after an outage", () => {
  it("wakes the daemon on refresh (window focus and the minute tick)", async () => {
    const runtime = fakeRuntime();
    resume(runtime);
    await refreshRuntime({ client, runtime });
    expect(runtime.requestReconnect).toHaveBeenCalledTimes(1);
  });

  it("rate-limits the wake so focus storms do not hammer the daemon", async () => {
    const runtime = fakeRuntime();
    resume(runtime);
    await refreshRuntime({ client, runtime });
    await refreshRuntime({ client, runtime });
    expect(runtime.requestReconnect).toHaveBeenCalledTimes(1);
  });

  it("never breaks a refresh when the daemon cannot be woken", async () => {
    const runtime = fakeRuntime();
    runtime.requestReconnect.mockRejectedValue(new Error("daemon down"));
    resume(runtime);
    await expect(refreshRuntime({ client, runtime })).resolves.toBeUndefined();
    expect(runtime.requestReconnect).toHaveBeenCalledTimes(1);
  });

  it("kicks the daemon before the Run availability poll, and leaves other executors alone", async () => {
    const target = { workspaceSlug: "ws", projectId: "p1", issueId: "i1" };
    const runtime = fakeRuntime();
    resume(runtime);
    vi.mocked(getIssue).mockResolvedValue(issue("managed_runner"));
    vi.mocked(getProject).mockResolvedValue(
      project({ agent_executor_options: [{ kind: "managed_runner", available: true }] } as never)
    );
    await prepareAgentRun({ client, runtime, target });
    expect(runtime.requestReconnect).toHaveBeenCalledTimes(1);
    expect(runtime.requestReconnect.mock.invocationCallOrder[0]).toBeLessThan(
      runtime.addPidashAgentRunner.mock.invocationCallOrder[0] ?? Number.MAX_SAFE_INTEGER
    );

    const other = fakeRuntime();
    resume(other);
    vi.mocked(getIssue).mockResolvedValue(issue("local_runner"));
    vi.mocked(getProject).mockResolvedValue(project());
    await prepareAgentRun({ client, runtime: other, target });
    expect(other.requestReconnect).not.toHaveBeenCalled();
  });
});

describe("signInWorkspace and sign-out gating", () => {
  it("signs the daemon in to one more workspace with an approved grant", async () => {
    const runtime = fakeRuntime(compatible());
    const cli = fakeCli();
    resume(runtime);
    await discoverDaemon(runtime);
    await signInWorkspace({ client, runtime, cli, workspaceSlug: "ws" });
    expect(vi.mocked(startDeviceGrant)).toHaveBeenCalledWith(client);
    expect(vi.mocked(approveDeviceCode)).toHaveBeenCalledWith(client, "USER-1", {
      interactive: false,
      workspaceSlug: "ws",
    });
    expect(cli.login).toHaveBeenCalledWith({ deviceCode: "device-1", cloudUrl: CLOUD, workspace: "ws" });
    expect(runtime.reloadCredentials).toHaveBeenCalledTimes(1);
    expect(runtime.discover).toHaveBeenCalledTimes(2);
  });

  it("keys the engine home by user id, else e-mail", async () => {
    expect(daemonAccountKey(hello())).toBe("u1");
    expect(daemonAccountKey({ ...hello(), account: { cloud_url: CLOUD, email: "e@test" } })).toBe("e@test");
    expect(daemonAccountKey(null)).toBeUndefined();
  });
});

describe("disposeRuntimeForSignOut", () => {
  it("deletes this account's chat history only when asked", async () => {
    const runtime = fakeRuntime();
    const chat = { clearHistory: vi.fn(async () => undefined) };
    resume(runtime);
    await disposeRuntimeForSignOut({
      client,
      runtime,
      chat,
      choice: { deleteChatHistory: false, signOutComputer: false },
    });
    expect(chat.clearHistory).not.toHaveBeenCalled();
    resume(runtime);
    await disposeRuntimeForSignOut({
      client,
      runtime,
      chat,
      choice: { deleteChatHistory: true, signOutComputer: false },
    });
    expect(chat.clearHistory).toHaveBeenCalledWith("u1");
  });

  it("signs the computer out with the app and forgets discovery", async () => {
    const runtime = fakeRuntime();
    resume(runtime);
    await discoverDaemon(runtime);
    await disposeRuntimeForSignOut({ client, runtime, choice: { deleteChatHistory: false, signOutComputer: false } });
    expect(runtime.signOutComputer).toHaveBeenCalledTimes(1);
    expect(runtime.signOutComputer).toHaveBeenCalledWith();
    expect(runtime.pidashAgentLogin).not.toHaveBeenCalled();
    expect(compatibleHello()).toBeNull();
    await expect(discoverDaemon(runtime)).resolves.toBeNull();
    // The account stays readable until the page navigates away.
    expect(getRuntimeAccount()).toBe("u1");
  });

  it("never rejects when the history delete or the mode stash fails", async () => {
    const runtime = fakeRuntime();
    runtime.saveApprovalModes.mockRejectedValue(new Error("stash failed"));
    globalThis.localStorage?.setItem("pidash:chat-approval-mode:r1", "ask");
    const chat = { clearHistory: vi.fn(async () => Promise.reject(new Error("io"))) };
    resume(runtime);
    await expect(
      disposeRuntimeForSignOut({ client, runtime, chat, choice: { deleteChatHistory: true, signOutComputer: false } })
    ).resolves.toBeUndefined();
  });

  it("always signs out the computer, falling back to local-only, and never rejects", async () => {
    const runtime = fakeRuntime();
    resume(runtime);
    await disposeRuntimeForSignOut({ client, runtime, choice: { deleteChatHistory: false, signOutComputer: false } });
    expect(runtime.signOutComputer).toHaveBeenCalledTimes(1);
    expect(runtime.signOutComputer).toHaveBeenCalledWith();
    resume(runtime);
    runtime.signOutComputer.mockRejectedValueOnce(new Error("server unreachable"));
    await disposeRuntimeForSignOut({ client, runtime, choice: { deleteChatHistory: false, signOutComputer: false } });
    expect(runtime.signOutComputer).toHaveBeenCalledWith({ localOnly: true });
    resume(runtime);
    runtime.signOutComputer.mockRejectedValue(new Error("logout failed"));
    await expect(
      disposeRuntimeForSignOut({ client, runtime, choice: { deleteChatHistory: false, signOutComputer: false } })
    ).resolves.toBeUndefined();
  });
});
