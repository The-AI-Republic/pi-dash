/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import { EModalPosition, EModalWidth, ModalCore } from "@pi-dash/ui";
import { getAssetIdFromUrl, checkURLValidity } from "@pi-dash/utils";
// pi dash ui
// helpers
// hooks
import useKeypress from "@/hooks/use-keypress";
// pi dash web components
import { CreateProjectForm } from "@/pi-dash-web/components/projects/create/root";
// pi dash web types
import type { TProject } from "@/pi-dash-web/types/projects";
// services
import { FileService } from "@/services/file.service";
const fileService = new FileService();

type Props = {
  isOpen: boolean;
  onClose: () => void;
  setToFavorite?: boolean;
  workspaceSlug: string;
  data?: Partial<TProject>;
  templateId?: string;
};

export function CreateProjectModal(props: Props) {
  const { isOpen, onClose, setToFavorite = false, workspaceSlug, data, templateId } = props;

  const handleCoverImageStatusUpdate = async (projectId: string, coverImage: string) => {
    if (!checkURLValidity(coverImage)) {
      await fileService.updateBulkProjectAssetsUploadStatus(workspaceSlug, projectId, projectId, {
        asset_ids: [getAssetIdFromUrl(coverImage)],
      });
    }
  };

  useKeypress("Escape", () => {
    if (isOpen) onClose();
  });

  return (
    <ModalCore isOpen={isOpen} position={EModalPosition.TOP} width={EModalWidth.XXXXL}>
      <CreateProjectForm
        setToFavorite={setToFavorite}
        workspaceSlug={workspaceSlug}
        onClose={onClose}
        updateCoverImageStatus={handleCoverImageStatusUpdate}
        handleNextStep={() => onClose()}
        data={data}
        templateId={templateId}
      />
    </ModalCore>
  );
}
