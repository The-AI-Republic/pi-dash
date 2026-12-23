// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// First-run setup checklist route (/god-mode/setup/): mounts in the
// dashboard layout and inherits its admin guard and shell.
import { createFileRoute } from "@tanstack/react-router";
import * as React from "react";

import { AdminSetupChecklistPage } from "../../../features/admin/components/AdminSetupChecklistPage.js";

export const Route = createFileRoute("/god-mode/_dashboard/setup")({
  component: SetupChecklistRoute,
});

function SetupChecklistRoute(): React.ReactElement {
  return <AdminSetupChecklistPage />;
}
