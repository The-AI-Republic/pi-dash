/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import { observer } from "mobx-react";
import { useTranslation } from "@pi-dash/i18n";
import { PageHead } from "@/components/core/page-title";
import { SchedulerBindingsPanel } from "@/components/project/scheduler-bindings/bindings-panel";
import { useProject } from "@/hooks/store/use-project";
import type { Route } from "./+types/page";

function ProjectSchedulersListPage({ params }: Route.ComponentProps) {
  const { workspaceSlug, projectId } = params;
  const { t } = useTranslation();
  const { getProjectById } = useProject();
  const project = getProjectById(projectId);
  const pageTitle = project?.name ? `${project.name} - ${t("Schedulers")}` : t("Schedulers");

  return (
    <>
      <PageHead title={pageTitle} />
      <SchedulerBindingsPanel workspaceSlug={workspaceSlug} projectId={projectId} showNewSchedulerButton={false} />
    </>
  );
}

export default observer(ProjectSchedulersListPage);
