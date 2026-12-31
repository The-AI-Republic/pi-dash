// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Apps page view (written from parity/specs/cloud.md §5, CLOUD-022 and
// CLOUD-030, and §6, CLOUD-026). The shared status gate decides which
// state renders; a connected status mounts the catalog inside the Apps
// frame.
import * as React from "react";

import { AppsCatalog } from "./AppsCatalog.js";
import { AppsStatusGate } from "./AppsStatusGate.js";

export {
  APPS_DISCONNECTED_FALLBACK,
  APPS_STALE_BODY,
  APPS_STALE_HEADING,
  APPS_UNAVAILABLE_HEADING,
  CONNECTION_FAILED_MESSAGE,
  CONNECTION_FAILED_TITLE,
} from "./AppsStatusGate.js";

export function AppsView({ workspaceSlug }: { workspaceSlug: string }): React.ReactElement {
  return (
    <AppsStatusGate workspaceSlug={workspaceSlug}>
      <AppsCatalog workspaceSlug={workspaceSlug} />
    </AppsStatusGate>
  );
}
