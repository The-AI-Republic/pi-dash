// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Title bar area (Architecture > shared/shell). Brand and workspace crumb
// on the left, the palette search box in the middle, the signed-in user on
// the right. On desktop the shell keeps a standard native title bar (which
// provides dragging and the macOS traffic lights), and the header mirrors
// the location in the native window title. The web build renders plain
// chrome with no title sync.

import { Avatar } from "@open-dash/kit";
import * as React from "react";

import { platform } from "../../core/platform/index.js";
import type { PaletteSearchScope, SearchResultHit } from "../commands/index.js";
import { RepoStar } from "./RepoStar.js";
import { TopBarSearch } from "./TopBarSearch.js";
import { useWindowTitle } from "./windowTitle.js";

export interface TitleBarProps {
  workspaceName: string;
  section: string;
  userLabel: string;
  /** Where the search box searches; null renders it commands-only. */
  searchScope: PaletteSearchScope | null;
  /** Runs when a server hit activates (route-owned navigation). */
  onSelectSearchResult: (hit: SearchResultHit) => void;
}

export function TitleBar({
  workspaceName,
  section,
  userLabel,
  searchScope,
  onSelectSearchResult,
}: TitleBarProps): React.ReactElement {
  const desktop = platform.window;
  const title = section ? `${section} — Open Dash` : "Open Dash";

  useWindowTitle(title);

  return (
    <header
      className={`flex h-12 shrink-0 items-center gap-(--space-4) border-b border-(--border) bg-(--bg) px-(--space-4)${
        desktop?.trafficLightInset ? " pl-20" : ""
      }`}
    >
      <div className="flex min-w-0 items-center gap-(--space-2)" aria-label="Location">
        <span className="text-emphasis text-(--text)">Open Dash</span>
        <span aria-hidden="true" className="text-(--text-muted)">
          /
        </span>
        <span className="text-body truncate text-(--text-muted)">{workspaceName}</span>
        {section ? (
          <>
            <span aria-hidden="true" className="text-(--text-muted)">
              /
            </span>
            <span className="text-body truncate text-(--text)">{section}</span>
          </>
        ) : null}
      </div>
      <div className="flex flex-1 justify-center">
        <TopBarSearch scope={searchScope} onSelectSearchResult={onSelectSearchResult} />
      </div>
      <div className="flex items-center gap-(--space-3)">
        <RepoStar />
        <Avatar name={userLabel} size="small" />
        <span className="text-body hidden max-w-40 truncate text-(--text-muted) sm:inline">{userLabel}</span>
      </div>
    </header>
  );
}
