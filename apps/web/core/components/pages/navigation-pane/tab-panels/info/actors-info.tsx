/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import { observer } from "mobx-react";
import Link from "next/link";
import { useParams } from "next/navigation";
// pi dash imports
import { useTranslation } from "@pi-dash/i18n";
import { Avatar } from "@pi-dash/ui";
import { calculateTimeAgoShort, getFileURL, renderFormattedDate } from "@pi-dash/utils";
// hooks
import { useMember } from "@/hooks/store/use-member";
// store
import type { TPageInstance } from "@/store/pages/base-page";

type Props = {
  page: TPageInstance;
};

export const PageNavigationPaneInfoTabActorsInfo = observer(function PageNavigationPaneInfoTabActorsInfo(props: Props) {
  const { page } = props;
  // navigation
  const { workspaceSlug } = useParams();
  // store hooks
  const { getUserDetails } = useMember();
  // derived values
  const { owned_by, updated_by } = page;
  const editorInformation = updated_by ? getUserDetails(updated_by) : undefined;
  const creatorInformation = owned_by ? getUserDetails(owned_by) : undefined;
  // translation
  const { t } = useTranslation();

  return (
    <div className="mt-4 space-y-3">
      <div>
        <p className="text-11 font-medium text-tertiary">{t("Edited by")}</p>
        <div className="mt-2 flex items-center justify-between gap-2 text-13 font-medium">
          <Link href={`/${workspaceSlug?.toString()}/profile/${page.updated_by}`} className="flex items-center gap-1">
            <Avatar
              src={getFileURL(editorInformation?.avatar_url ?? "")}
              name={editorInformation?.display_name}
              className="flex-shrink-0"
              size="sm"
            />
            <span>{editorInformation?.display_name ?? t("Deactivated user")}</span>
          </Link>
          <span className="flex-shrink-0 text-tertiary">{calculateTimeAgoShort(page.updated_at ?? "")} ago</span>
        </div>
      </div>
      <div>
        <p className="text-11 font-medium text-tertiary">
          {t("Created by")}
        </p>
        <div className="mt-2 flex items-center justify-between gap-2 text-13 font-medium">
          <Link href={`/${workspaceSlug?.toString()}/profile/${page.created_by}`} className="flex items-center gap-1">
            <Avatar
              src={getFileURL(creatorInformation?.avatar_url ?? "")}
              name={creatorInformation?.display_name}
              className="flex-shrink-0"
              size="sm"
            />
            <span>{creatorInformation?.display_name ?? t("Deactivated user")}</span>
          </Link>
          <span className="flex-shrink-0 text-tertiary">{renderFormattedDate(page.created_at)}</span>
        </div>
      </div>
    </div>
  );
});
