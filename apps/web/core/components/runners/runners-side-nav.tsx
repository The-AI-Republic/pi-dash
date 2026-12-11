/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import { observer } from "mobx-react";
import { Bot, Circle, LayoutDashboard } from "lucide-react";
import { NavLink } from "react-router";
import useSWR from "swr";
import { useTranslation } from "@pi-dash/i18n";
import { RunnerService } from "@pi-dash/services";
import type { IRunner } from "@pi-dash/types";
import { useLocalChatContacts } from "@/components/runners/local-chat-contacts";
import { useThisComputer } from "@/components/runners/this-computer";

const service = new RunnerService();

function statusColor(status: IRunner["status"]) {
  if (status === "online") return "text-success-primary";
  if (status === "busy") return "text-info-primary";
  if (status === "revoked") return "text-warning-primary";
  return "text-tertiary";
}

type RunnersSideNavProps = {
  workspaceId?: string;
  workspaceSlug?: string;
  /**
   * When set, the panel is project-scoped: the contact list is filtered to
   * runners whose pod belongs to this project and links point at the
   * project-scoped route tree. Omit for the workspace-wide aggregate.
   */
  projectId?: string;
};

/**
 * Left rail for the AI Workers panel: an Overview link plus one chat contact
 * per runner. Shared verbatim between the workspace-wide aggregate
 * (``/<workspace>/runners``) and the project-scoped panel
 * (``/<workspace>/projects/<projectId>/runners``) — the only difference is the
 * ``projectId`` scope, which narrows the list and rewrites the link base.
 */
export const RunnersSideNav = observer(function RunnersSideNav(props: RunnersSideNavProps) {
  const { workspaceId, workspaceSlug, projectId } = props;
  const { t } = useTranslation();

  const base = projectId ? `/${workspaceSlug}/projects/${projectId}/runners` : `/${workspaceSlug}/runners`;

  const { data: runners } = useSWR<IRunner[]>(
    workspaceId ? ["runners-middle-panel", workspaceId, projectId ?? null] : null,
    () => service.list(workspaceId, projectId),
    { refreshInterval: 5_000 }
  );

  // Non-cloud contacts (the desktop build's "This computer" engine). Empty in
  // the shared cloud web app — see the seam module.
  const localContacts = useLocalChatContacts();
  // On the desktop, this computer's own engine runners are the local contact
  // above; listing them again under "Runners" would show the same engine
  // twice (design §12.1). Other computers' engines stay listed.
  const { localEngineRunnerIds } = useThisComputer();
  const runnerList = (runners ?? []).filter((runner) => !localEngineRunnerIds.has(runner.id));

  return (
    <aside className="w-[280px] shrink-0 border-r border-subtle bg-surface-1">
      <div className="flex h-12 items-center border-b border-subtle px-4 text-14 font-semibold text-primary">
        {t("AI Agents")}
      </div>
      <nav className="flex flex-col gap-1 p-2">
        <NavLink
          to={base}
          end
          className={({ isActive }) =>
            `flex h-9 items-center gap-2 rounded px-2 text-13 ${
              isActive ? "bg-layer-1 font-medium text-primary" : "text-secondary hover:bg-layer-1"
            }`
          }
        >
          <LayoutDashboard className="size-4" />
          <span>{t("Overview")}</span>
        </NavLink>
        {localContacts.length > 0 && (
          <>
            <div className="mt-2 px-2 text-11 font-medium text-tertiary uppercase">{t("Built-in")}</div>
            {localContacts.map((contact) =>
              contact.unavailableReason ? (
                // Not a link: a chat that cannot send looks like a hang, so the
                // server's reason is shown here instead.
                <div
                  key={contact.id}
                  title={contact.unavailableReason}
                  className="flex min-h-11 items-start gap-2 rounded px-2 py-2 text-13 text-tertiary"
                >
                  <Bot className="mt-0.5 size-4 shrink-0" />
                  <span className="min-w-0 flex-1">
                    <span className="block truncate">{contact.name}</span>
                    <span className="block text-11 text-tertiary">{contact.unavailableReason}</span>
                  </span>
                </div>
              ) : (
                <NavLink
                  key={contact.id}
                  to={`${base}/chat/${contact.id}`}
                  className={({ isActive }) =>
                    `flex min-h-11 items-center gap-2 rounded px-2 py-2 text-13 ${
                      isActive ? "bg-layer-1 font-medium text-primary" : "text-secondary hover:bg-layer-1"
                    }`
                  }
                >
                  <Bot className="size-4 shrink-0" />
                  <span className="min-w-0 flex-1 truncate">{contact.name}</span>
                  {contact.label && (
                    <span className="shrink-0 rounded bg-layer-1 px-1.5 py-0.5 text-10 text-tertiary uppercase">
                      {contact.label}
                    </span>
                  )}
                </NavLink>
              )
            )}
          </>
        )}
        <div className="mt-2 px-2 text-11 font-medium text-tertiary uppercase">{t("Runners")}</div>
        {runnerList.length === 0 ? (
          <div className="px-2 py-2 text-12 text-tertiary">
            {projectId ? t("No runners connected to this project yet.") : t("No runners connected yet.")}
          </div>
        ) : (
          runnerList.map((runner) => (
            <NavLink
              key={runner.id}
              to={`${base}/chat/${runner.id}`}
              className={({ isActive }) =>
                `flex min-h-11 items-center gap-2 rounded px-2 py-2 text-13 ${
                  isActive ? "bg-layer-1 font-medium text-primary" : "text-secondary hover:bg-layer-1"
                }`
              }
            >
              <Bot className="size-4 shrink-0" />
              <span className="min-w-0 flex-1 truncate">{runner.name}</span>
              <Circle className={`size-2 fill-current ${statusColor(runner.status)}`} />
            </NavLink>
          ))
        )}
      </nav>
    </aside>
  );
});
