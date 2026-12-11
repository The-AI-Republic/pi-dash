/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import { observer } from "mobx-react";
import type { LucideIcon } from "lucide-react";
// pi dash imports
import { useTranslation } from "@pi-dash/i18n";
import { cn } from "@pi-dash/utils";
// components
import { ButtonAvatars } from "@/components/dropdowns/member/avatar";
// hooks
import { useMember } from "@/hooks/store/use-member";

export type TReadonlyMemberProps = {
  className?: string;
  icon?: LucideIcon;
  hideIcon?: boolean;
  value: string | string[];
  placeholder?: string;
  multiple?: boolean;
  projectId?: string;
};

export const ReadonlyMember = observer(function ReadonlyMember(props: TReadonlyMemberProps) {
  const { className, icon: Icon, hideIcon = false, value, placeholder, multiple = false } = props;

  const { t } = useTranslation();
  const { getUserDetails } = useMember();
  const memberIds = Array.isArray(value) ? value : value ? [value] : [];
  const members = memberIds.map((id) => getUserDetails(id)).filter(Boolean);

  if (members.length === 0) {
    return (
      <div className={cn("flex items-center gap-1 text-body-xs-regular", className)}>
        {<ButtonAvatars showTooltip={false} userIds={value} icon={Icon} />}
        <span className="flex-grow truncate">{placeholder ?? t("None")}</span>
      </div>
    );
  }

  if (multiple) {
    return (
      <div className={cn("flex items-center gap-1 text-body-xs-regular", className)}>
        {!hideIcon && Icon && <Icon className="h-3 w-3 flex-shrink-0" />}
        <ButtonAvatars showTooltip={false} userIds={memberIds} />
      </div>
    );
  }

  const member = members[0];

  return (
    <div className={cn("flex items-center gap-1 text-body-xs-regular", className)}>
      {!hideIcon && Icon && <Icon className="size-4 flex-shrink-0" />}
      <div className="flex items-center gap-2">
        <div className="flex size-4 items-center justify-center rounded-full bg-layer-1">
          <span className="text-13 font-medium">
            {member?.display_name?.charAt(0) ?? member?.email?.charAt(0) ?? "?"}
          </span>
        </div>
        <span className="flex-grow truncate">{member?.display_name ?? member?.email}</span>
      </div>
    </div>
  );
});
