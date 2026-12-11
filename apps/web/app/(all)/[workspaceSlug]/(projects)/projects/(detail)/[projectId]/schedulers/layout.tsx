/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import { Link, Outlet, useLocation, useParams } from "react-router";
import { CalendarClock, List as ListIcon } from "lucide-react";
import { useTranslation } from "@pi-dash/i18n";
import { cn } from "@pi-dash/utils";
import { AppHeader } from "@/components/core/app-header";
import { ContentWrapper } from "@/components/core/content-wrapper";
import { NewSchedulerButton } from "@/components/project/scheduler-bindings/new-scheduler-button";
import { ProjectSchedulersHeader } from "./header";

export default function ProjectSchedulersLayout() {
  const { workspaceSlug, projectId } = useParams<{ workspaceSlug: string; projectId: string }>();
  const { pathname } = useLocation();
  const { t } = useTranslation();

  const basePath = `/${workspaceSlug}/projects/${projectId}/schedulers`;
  // /schedulers is a redirect to /schedulers/calendar; /list and /calendar
  // are explicit tabs. Highlight Calendar on the bare /schedulers route
  // (redirect in flight). Any other trailing segment is a binding detail
  // page (/schedulers/<bindingId>) — keep the tabs visible for navigation
  // but highlight neither.
  const isListActive = pathname.endsWith("/list");
  const isCalendarActive = pathname.endsWith("/calendar") || pathname.endsWith("/schedulers");

  return (
    <>
      <AppHeader header={<ProjectSchedulersHeader />} />
      <ContentWrapper>
        <div className="flex h-full w-full flex-col">
          {/* Tab bar: List | Calendar, plus the admin-only "New Scheduler"
              control right-aligned so it shows on every tab. */}
          <div className="flex items-center gap-1 border-b border-subtle px-4 pt-3">
            <SchedulerTabLink to={`${basePath}/list`} active={isListActive} icon={<ListIcon className="size-4" />}>
              {t("List")}
            </SchedulerTabLink>
            <SchedulerTabLink
              to={`${basePath}/calendar`}
              active={isCalendarActive}
              icon={<CalendarClock className="size-4" />}
            >
              {t("Calendar")}
            </SchedulerTabLink>
            <div className="ml-auto pb-2">
              {workspaceSlug && projectId && <NewSchedulerButton workspaceSlug={workspaceSlug} projectId={projectId} />}
            </div>
          </div>
          <div className="flex-1 overflow-auto">
            <Outlet />
          </div>
        </div>
      </ContentWrapper>
    </>
  );
}

type SchedulerTabLinkProps = {
  to: string;
  active: boolean;
  icon: React.ReactNode;
  children: React.ReactNode;
};

function SchedulerTabLink({ to, active, icon, children }: SchedulerTabLinkProps) {
  return (
    <Link
      to={to}
      className={cn(
        "inline-flex items-center gap-1.5 border-b-2 px-3 py-2 text-13 font-medium transition-colors",
        active
          ? "border-accent-strong text-primary"
          : "border-transparent text-secondary hover:border-subtle hover:text-primary"
      )}
    >
      {icon}
      {children}
    </Link>
  );
}
