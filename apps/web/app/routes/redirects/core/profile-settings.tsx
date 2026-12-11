/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import { redirect } from "react-router";
import type { Route } from "./+types/profile-settings";

export const clientLoader = ({ params, request }: Route.ClientLoaderArgs) => {
  const searchParams = new URL(request.url).searchParams;
  const splat = params["*"] || "";
  throw redirect(`/settings/profile/${splat || "general"}?${searchParams.toString()}`);
};

export default function ProfileSettings() {
  return null;
}
