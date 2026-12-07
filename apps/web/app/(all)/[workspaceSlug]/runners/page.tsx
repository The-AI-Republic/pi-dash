/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import { useState } from "react";
import { observer } from "mobx-react";
import { HelpCircle, MoreHorizontal, Pencil, Plus, Trash2 } from "lucide-react";
import { useNavigate, useParams } from "react-router";
import useSWR from "swr";
import { useTranslation } from "@pi-dash/i18n";
import { IconButton } from "@pi-dash/propel/icon-button";
import { TOAST_TYPE, setToast } from "@pi-dash/propel/toast";
import { PodService, RunnerService } from "@pi-dash/services";
import type { IPod, IRunner } from "@pi-dash/types";
import { AlertModalCore, Badge, Button, CustomMenu, Tooltip } from "@pi-dash/ui";
import { PageHead } from "@/components/core/page-title";
import { AddRunnerModal } from "@/components/runners/add-runner-modal";
import { CreatePodModal } from "@/components/runners/create-pod-modal";
import { EditPodModal } from "@/components/runners/edit-pod-modal";
import { RUNNER_STATUS_I18N_LABELS, STATUS_BADGE_VARIANT } from "@/components/runners/runner-status";
import { RunnersTabs } from "@/components/runners/runners-tabs";
import { useSelectedPodFilter } from "@/hooks/use-selected-pod-filter";
import { useWorkspace } from "@/hooks/store/use-workspace";

const service = new RunnerService();
const podService = new PodService();

function isRevocable(r: IRunner): boolean {
  return r.status !== "revoked" && r.enrolled_at !== null;
}

/** Mirrors the backend's ``Runner.is_revoked``: either marker counts. */
function isRevoked(r: IRunner): boolean {
  return r.status === "revoked" || r.revoked_at !== null;
}

function isPausable(r: IRunner): boolean {
  return !isRevoked(r);
}

const RunnersListPage = observer(function RunnersListPage() {
  const { currentWorkspace } = useWorkspace();
  const { t } = useTranslation();
  const navigate = useNavigate();
  // ``projectId`` is present only on the project-scoped route
  // (/<workspace>/projects/<projectId>/runners); the workspace aggregate route
  // leaves it undefined so this same page keeps today's behaviour.
  const { projectId } = useParams<{ projectId?: string }>();
  const workspaceId = currentWorkspace?.id;
  const workspaceSlug = currentWorkspace?.slug;
  // Link base for row actions — project-scoped when a projectId is in the route.
  const base = projectId ? `/${workspaceSlug}/projects/${projectId}/runners` : `/${workspaceSlug}/runners`;
  const pageTitle = currentWorkspace?.name
    ? t("{workspace} - AI Agents", { workspace: currentWorkspace.name })
    : t("AI Agents");

  const { data: runners, mutate: mutateRunners } = useSWR<IRunner[]>(
    workspaceId ? ["runners", workspaceId, projectId ?? null] : null,
    () => service.list(workspaceId, projectId),
    { refreshInterval: 5_000 }
  );

  const {
    data: pods,
    error: podsError,
    mutate: mutatePods,
  } = useSWR<IPod[]>(
    workspaceId ? ["pods", workspaceId, projectId ?? null] : null,
    () => podService.list(workspaceId!, projectId),
    {
      refreshInterval: 30_000,
    }
  );

  const [addOpen, setAddOpen] = useState(false);
  const [createPodOpen, setCreatePodOpen] = useState(false);
  const [editPod, setEditPod] = useState<IPod | null>(null);
  const [deletePod, setDeletePod] = useState<IPod | null>(null);
  const [deletingPod, setDeletingPod] = useState(false);
  const { selectedPodId, setSelectedPodId, filteredRunners, selectedPod } = useSelectedPodFilter(runners, pods);
  const [deleteRunner, setDeleteRunner] = useState<IRunner | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [revokeRunner, setRevokeRunner] = useState<IRunner | null>(null);
  const [revoking, setRevoking] = useState(false);
  // Runner id whose pause/resume request is in flight; disables its button.
  const [togglingPauseId, setTogglingPauseId] = useState<string | null>(null);

  async function confirmDeletePod() {
    if (!deletePod) return;
    setDeletingPod(true);
    try {
      await podService.remove(deletePod.id);
      // Clearing the filter avoids stranding the list on a pod that no
      // longer exists.
      if (selectedPodId === deletePod.id) setSelectedPodId(null);
      setDeletePod(null);
      mutatePods();
    } catch (e: unknown) {
      const err = e as { error?: string; code?: string } | null;
      // Surface the server's §7.2 delete guards in plain language; fall back
      // to the raw message for anything unrecognized.
      const byCode: Record<string, string> = {
        pod_has_runners: t("Move or revoke this pod's runners before deleting it."),
        pod_has_active_runs: t("This pod has active runs. Cancel them or wait before deleting it."),
        default_pod_undeletable: t("You can't delete the project's default pod. Promote another pod first."),
      };
      setToast({
        type: TOAST_TYPE.ERROR,
        title: t("Error!"),
        message: (err?.code && byCode[err.code]) || err?.error || t("Failed to delete pod"),
      });
    } finally {
      setDeletingPod(false);
    }
  }

  async function confirmDeleteRunner() {
    if (!deleteRunner) return;
    setDeleting(true);
    try {
      await service.deleteRunner(deleteRunner.id);
      setDeleteRunner(null);
      mutateRunners();
    } catch (e: unknown) {
      const err = e as { error?: string } | null;
      setToast({
        type: TOAST_TYPE.ERROR,
        title: t("Error!"),
        message: err?.error ?? t("Failed to delete runner"),
      });
    } finally {
      setDeleting(false);
    }
  }

  async function confirmRevokeRunner() {
    if (!revokeRunner) return;
    setRevoking(true);
    try {
      await service.revokeRunner(revokeRunner.id);
      setRevokeRunner(null);
      mutateRunners();
    } catch (e: unknown) {
      const err = e as { error?: string } | null;
      setToast({
        type: TOAST_TYPE.ERROR,
        title: t("Error!"),
        message: err?.error ?? t("Failed to revoke runner"),
      });
    } finally {
      setRevoking(false);
    }
  }

  async function togglePause(r: IRunner) {
    setTogglingPauseId(r.id);
    try {
      if (r.paused_at) {
        await service.resumeRunner(r.id);
      } else {
        const paused = await service.pauseRunner(r.id);
        // Pausing never interrupts work the runner already holds — including
        // an assigned run it has not started yet — so say so.
        const inFlight = paused.in_flight_runs?.length ?? 0;
        if (inFlight > 0) {
          setToast({
            type: TOAST_TYPE.WARNING,
            title: t("Runner paused"),
            message: t("{count} run(s) already on this runner will still finish.", { count: inFlight }),
          });
        }
      }
      mutateRunners();
    } catch (e: unknown) {
      const err = e as { error?: string } | null;
      setToast({
        type: TOAST_TYPE.ERROR,
        title: t("Error!"),
        message: err?.error ?? (r.paused_at ? t("Failed to resume runner") : t("Failed to pause runner")),
      });
    } finally {
      setTogglingPauseId(null);
    }
  }

  return (
    <div className="flex flex-col gap-6 p-6">
      <PageHead title={pageTitle} />

      <RunnersTabs />

      {/* Header — primary "Add runner" CTA + how-it-works tooltip */}
      <section className="rounded-md border border-subtle p-4">
        <div className="flex items-start justify-between gap-3">
          <div>
            <div className="flex items-center gap-1.5">
              <div className="text-13 font-medium text-primary">{t("Add runner")}</div>
              <Tooltip
                position="bottom"
                tooltipContent={
                  <div className="flex max-w-xs flex-col gap-1 p-1 text-12 whitespace-normal">
                    <div className="font-medium">{t("How to add a runner")}</div>
                    <div className="whitespace-pre-line text-secondary">
                      {t(
                        'A runner is an AI agent instance working on a given project.\n\n1. Click "Add runner", pick a project + pod and generate the CLI command.\n2. On the machine that will host the runner, run the displayed `pidash runner add` command. If the host is not logged in yet, the CLI starts `pidash auth login` first.\n3. The daemon registers the runner and it shows online here.\n\nPrerequisite: the agent CLI (codex / claude) must already be installed on the host.'
                      )}
                    </div>
                  </div>
                }
              >
                <button
                  type="button"
                  aria-label={t("How to add a runner")}
                  className="text-tertiary hover:text-primary"
                >
                  <HelpCircle className="size-4" />
                </button>
              </Tooltip>
            </div>
            <div className="text-13 text-secondary">
              {t(
                "`pidash runner add` starts `pidash auth login` first when the host is not logged in yet. Run it again for each project or pod this machine should serve."
              )}
            </div>
          </div>
          <Button onClick={() => setAddOpen(true)} disabled={!workspaceId}>
            {t("Add runner")}
          </Button>
        </div>
      </section>

      {/* Pods (read-only summary) */}
      <section>
        <div className="mb-2 text-13 font-medium text-primary">{t("Pods")}</div>
        <div className="mb-2 text-12 text-secondary">
          {t(
            "Pods group your runners. Issues delegate to a pod, and any free runner inside picks up the work. Click a tile to filter runners."
          )}
        </div>
        {podsError ? (
          <div className="text-12 text-danger-primary">{t("Failed to load pods")}</div>
        ) : (
          <div className="flex flex-wrap gap-2">
            {(pods ?? []).map((p) => {
              const isSelected = p.id === selectedPodId;
              return (
                <div
                  key={p.id}
                  className={`relative rounded-md border text-12 transition-colors ${
                    isSelected
                      ? "border-accent-strong bg-accent-primary/10 ring-1 ring-accent-strong"
                      : "border-subtle bg-layer-1 hover:border-strong"
                  }`}
                >
                  <button
                    type="button"
                    aria-pressed={isSelected}
                    aria-label={t("Filter runners by pod {name}", { name: p.name })}
                    onClick={() => setSelectedPodId(isSelected ? null : p.id)}
                    className="w-full rounded-md px-3 py-2 pr-9 text-left"
                  >
                    <div className="flex items-center gap-2">
                      <span className="font-medium text-primary">{p.name}</span>
                      {p.is_default && (
                        <Badge variant="accent-neutral" size="sm">
                          {t("default")}
                        </Badge>
                      )}
                    </div>
                    <div className="text-secondary">{t("{count} runner(s)", { count: p.runner_count })}</div>
                  </button>
                  <div className="absolute top-1 right-1">
                    <CustomMenu
                      customButton={
                        <IconButton
                          icon={MoreHorizontal}
                          variant="ghost"
                          size="sm"
                          aria-label={t("Pod actions for {name}", { name: p.name })}
                        />
                      }
                      placement="bottom-end"
                      closeOnSelect
                    >
                      <CustomMenu.MenuItem key="edit" onClick={() => setEditPod(p)} className="flex items-center gap-2">
                        <Pencil className="size-3 shrink-0" />
                        {t("Edit")}
                      </CustomMenu.MenuItem>
                      <CustomMenu.MenuItem
                        key="delete"
                        onClick={() => setDeletePod(p)}
                        className="flex items-center gap-2 text-danger-primary"
                      >
                        <Trash2 className="size-3 shrink-0" />
                        {t("Delete")}
                      </CustomMenu.MenuItem>
                    </CustomMenu>
                  </div>
                </div>
              );
            })}
            <button
              type="button"
              onClick={() => setCreatePodOpen(true)}
              disabled={!workspaceSlug}
              className="flex items-center gap-1.5 rounded-md border border-dashed border-subtle bg-transparent px-3 py-2 text-12 text-secondary hover:border-strong hover:text-primary disabled:cursor-not-allowed disabled:opacity-50"
            >
              <Plus className="size-3.5" />
              <span className="font-medium">{t("Create new pod")}</span>
            </button>
          </div>
        )}
      </section>

      {/* Runners list — pending rows show as offline until the daemon enrolls */}
      <section>
        <div className="mb-2 flex items-center gap-3">
          <div className="text-13 font-medium text-primary">{t("Runners")}</div>
          {selectedPod && (
            <div className="flex items-center gap-2 text-12 text-secondary">
              <span>{t("Filtering runners by pod {name}", { name: selectedPod.name })}</span>
              <button
                type="button"
                onClick={() => setSelectedPodId(null)}
                className="text-accent-primary underline-offset-2 hover:underline"
              >
                {t("Clear filter")}
              </button>
            </div>
          )}
        </div>
        <div className="overflow-x-auto rounded-md border border-subtle">
          <table className="w-full text-13">
            <thead className="bg-layer-1 text-left text-secondary">
              <tr>
                <th className="px-3 py-2">{t("Name")}</th>
                <th className="px-3 py-2">{t("Pod")}</th>
                <th className="px-3 py-2">{t("Status")}</th>
                <th className="px-3 py-2">{t("OS / Arch")}</th>
                <th className="px-3 py-2">{t("Version")}</th>
                <th className="px-3 py-2">{t("Last heartbeat")}</th>
                <th className="px-3 py-2"></th>
              </tr>
            </thead>
            <tbody>
              {(filteredRunners ?? []).map((r) => (
                <tr key={r.id} className="border-t border-subtle">
                  <td className="font-mono px-3 py-2 text-11">{r.name}</td>
                  <td className="px-3 py-2">{r.pod_detail ? r.pod_detail.name : "—"}</td>
                  <td className="px-3 py-2">
                    <div className="flex items-center gap-1.5">
                      {r.paused_at && (
                        <Tooltip
                          tooltipContent={t(
                            "Paused: this runner stays connected but takes no new work. Any in-flight run finishes."
                          )}
                        >
                          <span>
                            <Badge variant="outline-warning" size="sm">
                              {t("Paused")}
                            </Badge>
                          </span>
                        </Tooltip>
                      )}
                      <Badge variant={STATUS_BADGE_VARIANT[r.status]} size="sm">
                        {t(RUNNER_STATUS_I18N_LABELS[r.status])}
                      </Badge>
                    </div>
                  </td>
                  <td className="px-3 py-2">{r.os ? `${r.os} / ${r.arch}` : "—"}</td>
                  <td className="px-3 py-2">{r.runner_version || "—"}</td>
                  <td className="px-3 py-2">
                    {r.last_heartbeat_at ? new Date(r.last_heartbeat_at).toLocaleString() : "—"}
                  </td>
                  <td className="px-3 py-2 text-right">
                    <div className="flex justify-end gap-2">
                      {workspaceSlug && (
                        <Button variant="neutral-primary" size="sm" onClick={() => navigate(`${base}/detail/${r.id}`)}>
                          {t("Details")}
                        </Button>
                      )}
                      {isPausable(r) && (
                        <Button
                          variant="neutral-primary"
                          size="sm"
                          onClick={() => togglePause(r)}
                          disabled={togglingPauseId === r.id}
                        >
                          {r.paused_at ? t("Resume") : t("Pause")}
                        </Button>
                      )}
                      {isRevocable(r) && (
                        <Button variant="outline-danger" size="sm" onClick={() => setRevokeRunner(r)}>
                          {t("Revoke")}
                        </Button>
                      )}
                      <Button variant="tertiary-danger" size="sm" onClick={() => setDeleteRunner(r)}>
                        {t("Delete")}
                      </Button>
                    </div>
                  </td>
                </tr>
              ))}
              {(filteredRunners ?? []).length === 0 && (
                <tr>
                  <td colSpan={7} className="px-3 py-8 text-center text-secondary">
                    {t('No runners yet. Click "Add runner" to generate your first runner command.')}
                  </td>
                </tr>
              )}
            </tbody>
          </table>
        </div>
      </section>

      {workspaceId && workspaceSlug && (
        <AddRunnerModal
          isOpen={addOpen}
          onClose={() => setAddOpen(false)}
          workspaceId={workspaceId}
          workspaceSlug={workspaceSlug}
          projectId={projectId}
        />
      )}
      {workspaceSlug && (
        <CreatePodModal
          isOpen={createPodOpen}
          onClose={() => setCreatePodOpen(false)}
          workspaceSlug={workspaceSlug}
          onCreated={() => mutatePods()}
        />
      )}
      <EditPodModal isOpen={!!editPod} pod={editPod} onClose={() => setEditPod(null)} onUpdated={() => mutatePods()} />
      <AlertModalCore
        isOpen={!!deletePod}
        handleClose={() => (deletingPod ? null : setDeletePod(null))}
        handleSubmit={confirmDeletePod}
        isSubmitting={deletingPod}
        title={t("Delete pod?")}
        content={t(
          "The pod is removed and any issues assigned to it are unassigned. Runners and past runs are preserved. A pod with active runners or runs, or a project's default pod, can't be deleted."
        )}
        primaryButtonText={{ default: t("Delete"), loading: t("Delete") }}
      />
      <AlertModalCore
        isOpen={!!deleteRunner}
        handleClose={() => (deleting ? null : setDeleteRunner(null))}
        handleSubmit={confirmDeleteRunner}
        isSubmitting={deleting}
        title={t("Delete runner?")}
        content={`${t(
          "The runner row is removed and the daemon is forced offline. Historic runs are preserved with a null runner reference."
        )} ${t("Deleting a runner does not uninstall the AI agent (such as Codex or Claude) on your dev machine.")}`}
        primaryButtonText={{ default: t("Delete"), loading: t("Delete") }}
      />
      <AlertModalCore
        isOpen={!!revokeRunner}
        handleClose={() => (revoking ? null : setRevokeRunner(null))}
        handleSubmit={confirmRevokeRunner}
        isSubmitting={revoking}
        title={t("Revoke runner?")}
        content={t(
          "The runner's credentials are invalidated and any in-flight runs are cancelled, but the row stays in the list. To attach it again, delete it and add a new runner from the target machine."
        )}
        primaryButtonText={{ default: t("Revoke"), loading: t("Revoke") }}
      />
    </div>
  );
});

export default RunnersListPage;
