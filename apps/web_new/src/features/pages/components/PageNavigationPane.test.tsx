// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Navigation pane shell (parity/specs/pages.md §6.5, §6.9, PAGE-045/080):
// the always-mounted animated aside, its ordered tabs and the tab bodies,
// the close control, the version timeline, and the edition replacement.

import { fireEvent, render, screen } from "@testing-library/react";
import type { PageVersion } from "@open-dash/api-client";
import * as React from "react";
import { describe, expect, it, vi } from "vitest";

vi.mock("@tanstack/react-router", () => ({
  Link: ({ to, children, ...rest }: { to: string; children: React.ReactNode }) => (
    <a href={to} {...rest}>
      {children}
    </a>
  ),
}));

const edition = vi.hoisted(() => ({ slots: {} as Record<string, unknown> }));
vi.mock("@open-dash/edition", () => ({ edition }));

import {
  PAGE_CURRENT_VERSION_LABEL,
  PageNavigationPane,
  PAGE_NAVIGATION_LABEL,
  PAGE_PANE_CLOSE,
} from "./PageNavigationPane.js";
import { PAGE_PANE_WIDTH_PX, type PageActorMember, type PageActorRow, type PageDocument } from "../lib/pagePane.js";

const VERSIONS: PageVersion[] = [
  {
    id: "11111111-1111-4111-8111-111111111111",
    workspace: "22222222-2222-4222-8222-222222222222",
    page: "33333333-3333-4333-8333-333333333333",
    last_saved_at: "2026-10-20T12:00:00Z",
    owned_by: "44444444-4444-4444-8444-444444444444",
    created_at: "2026-10-20T12:00:00Z",
    updated_at: "2026-10-20T12:00:00Z",
    created_by: null,
    updated_by: null,
  },
];

const DOCUMENT: PageDocument = {
  headings: [
    { level: 1, text: "Top", levelIndex: 1 },
    { level: 2, text: "Middle", levelIndex: 1 },
  ],
  stats: { words: 4, characters: 20, paragraphs: 1 },
  assets: [
    {
      source: "https://cdn.test/sun.png",
      name: "sun.png",
      kind: "image",
      viewHref: "https://cdn.test/sun.png",
      downloadHref: "https://cdn.test/sun.png",
      thumbnailHref: "https://cdn.test/sun.png",
    },
  ],
};

const MEMBERS: PageActorMember[] = [{ id: "44444444-4444-4444-8444-444444444444", name: "Ada Byron", avatarUrl: null }];

const ACTORS: PageActorRow[] = [
  {
    role: "edited",
    userId: "u-ada",
    name: "Ada Byron",
    deactivated: false,
    avatarUrl: null,
    timeText: "3h ago",
    href: "/acme/profile/u-ada/",
  },
  {
    role: "created",
    userId: "u-ada",
    name: "Ada Byron",
    deactivated: false,
    avatarUrl: null,
    timeText: "Sep 1, 2026",
    href: "/acme/profile/u-ada/",
  },
];

type Props = React.ComponentProps<typeof PageNavigationPane>;

function renderPane(
  overrides: Partial<Props> = {},
  versions: readonly PageVersion[] | null = VERSIONS
): {
  onSelectTab: ReturnType<typeof vi.fn>;
  onClose: ReturnType<typeof vi.fn>;
  onSelectVersion: ReturnType<typeof vi.fn>;
  onSelectCurrentVersion: ReturnType<typeof vi.fn>;
  onSelectHeading: ReturnType<typeof vi.fn>;
} {
  const onSelectTab = vi.fn();
  const onClose = vi.fn();
  const onSelectVersion = vi.fn();
  const onSelectCurrentVersion = vi.fn();
  const onSelectHeading = vi.fn();
  render(
    <PageNavigationPane
      workspaceSlug="acme"
      projectId="project-1"
      pageId="page-1"
      search={{ paneTab: "outline" }}
      document={DOCUMENT}
      actors={ACTORS}
      versions={versions === null ? undefined : versions}
      versionMembers={MEMBERS}
      onSelectTab={onSelectTab}
      onClose={onClose}
      onSelectVersion={onSelectVersion}
      onSelectCurrentVersion={onSelectCurrentVersion}
      onSelectHeading={onSelectHeading}
      {...overrides}
    />
  );
  return { onSelectTab, onClose, onSelectVersion, onSelectCurrentVersion, onSelectHeading };
}

describe("PageNavigationPane", () => {
  it("stays mounted, slides by its width, and is open at margin zero", () => {
    renderPane({ search: { paneTab: "outline" } });
    const aside = screen.getByRole("complementary", { name: PAGE_NAVIGATION_LABEL });
    expect(aside).toHaveAttribute("data-open", "true");
    expect(aside.style.width).toBe(`${PAGE_PANE_WIDTH_PX}px`);
    expect(aside.style.marginRight).toBe("0px");
    expect(aside.className).toContain("transition-[margin]");
  });

  it("slides shut by the pane's own width and hides the tabs and bodies", () => {
    renderPane({ search: {} });
    const aside = screen.getByRole("complementary", { name: PAGE_NAVIGATION_LABEL });
    expect(aside).toHaveAttribute("data-open", "false");
    expect(aside.style.marginRight).toBe(`-${PAGE_PANE_WIDTH_PX}px`);
    expect(screen.queryAllByRole("tab")).toEqual([]);
    expect(screen.queryByTestId("page-outline")).not.toBeInTheDocument();
    // The close control stays mounted so the pane can be named when shut.
    expect(screen.getByRole("button", { name: PAGE_PANE_CLOSE })).toBeInTheDocument();
  });

  it("orders the tabs Outline, Info, Assets and reports picks", () => {
    const { onSelectTab } = renderPane({ search: { paneTab: "assets" } });
    const tabs = screen.getAllByRole("tab");
    expect(tabs.map((tab) => tab.textContent)).toEqual(["Outline", "Info", "Assets"]);
    expect(screen.getByRole("tab", { name: "Assets" })).toHaveAttribute("aria-selected", "true");
    expect(screen.getByRole("tab", { name: "Info" })).toHaveAttribute("aria-selected", "false");
    fireEvent.click(screen.getByRole("tab", { name: "Outline" }));
    expect(onSelectTab).toHaveBeenCalledWith("outline");
  });

  it("closes from its own control", () => {
    const { onClose } = renderPane();
    fireEvent.click(screen.getByRole("button", { name: PAGE_PANE_CLOSE }));
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("shows the outline, and picks a heading", () => {
    const { onSelectHeading } = renderPane();
    expect(screen.getByTestId("page-outline")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Middle" }));
    expect(onSelectHeading).toHaveBeenCalledWith(DOCUMENT.headings[1]);
  });

  it("shows the statistics and attribution on the info tab with the timeline", () => {
    renderPane({ search: { paneTab: "info" } });
    expect(screen.getByTestId("page-document-stats")).toBeInTheDocument();
    expect(screen.getByText("Read time")).toBeInTheDocument();
    expect(screen.getByTestId("page-actors")).toBeInTheDocument();
    expect(screen.getByText(PAGE_CURRENT_VERSION_LABEL)).toBeInTheDocument();
  });

  it("shows the asset rows on the assets tab", () => {
    renderPane({ search: { paneTab: "assets" } });
    expect(screen.getByTestId("page-assets")).toBeInTheDocument();
    expect(screen.getByText("sun.png")).toBeInTheDocument();
  });

  it("shows only the name of a kind beyond pictures in the built-in body", () => {
    renderPane({
      search: { paneTab: "assets" },
      document: {
        ...DOCUMENT,
        assets: [{ ...DOCUMENT.assets[0]!, kind: "attachment", thumbnailHref: null }],
      },
    });
    expect(screen.getByText("sun.png")).toBeInTheDocument();
    expect(screen.queryByTestId("page-asset-row")).not.toBeInTheDocument();
  });

  it("lets an edition replace the tab body while keeping the shell", () => {
    edition.slots = {
      pageNavigationPane: ({ tab }: { tab: string }) => <p>edition body {tab}</p>,
    };
    try {
      renderPane({ search: { paneTab: "info" } });
      expect(screen.getByText("edition body info")).toBeInTheDocument();
      expect(screen.queryByTestId("page-document-stats")).not.toBeInTheDocument();
      expect(screen.getAllByRole("tab").map((tab) => tab.textContent)).toEqual(["Outline", "Info", "Assets"]);
      expect(screen.getByRole("button", { name: PAGE_PANE_CLOSE })).toBeInTheDocument();
    } finally {
      edition.slots = {};
    }
  });

  it("renders the timeline rows with version hrefs and picks one", () => {
    const { onSelectVersion } = renderPane({ search: { paneTab: "info" } });
    const link = screen.getByRole("link", { name: /Oct 20, 2026/ });
    expect(link.getAttribute("href")).toContain(`version=${VERSIONS[0]?.id ?? ""}`);
    fireEvent.click(link);
    expect(onSelectVersion).toHaveBeenCalledWith(VERSIONS[0]?.id);
  });

  it("shares the skeleton while the history read is in flight", () => {
    renderPane({ search: { paneTab: "info" } }, null);
    expect(screen.getAllByRole("status", { name: "Loading versions" }).length).toBe(3);
    expect(document.querySelector("[data-version-id]")).toBeNull();
  });

  it("keeps the live row and names the failure when the history read fails", () => {
    const onRetryVersions = vi.fn();
    renderPane({ search: { paneTab: "info" }, versionsFailed: true, onRetryVersions }, null);
    expect(screen.getByText(PAGE_CURRENT_VERSION_LABEL)).toBeInTheDocument();
    expect(screen.queryByRole("status", { name: "Loading versions" })).not.toBeInTheDocument();
    expect(document.querySelector("[data-version-id]")).toBeNull();
    expect(screen.getByTestId("page-versions-error")).toHaveTextContent("Version history could not be loaded.");
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(onRetryVersions).toHaveBeenCalledTimes(1);
  });

  it("names the failure without a retry when none is offered", () => {
    renderPane({ search: { paneTab: "info" }, versionsFailed: true }, null);
    expect(screen.getByTestId("page-versions-error")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Try again" })).not.toBeInTheDocument();
    expect(screen.getByText(PAGE_CURRENT_VERSION_LABEL)).toBeInTheDocument();
  });

  it("shows no timeline outside the info tab", () => {
    renderPane({ search: { paneTab: "outline" } });
    expect(screen.queryByText(PAGE_CURRENT_VERSION_LABEL)).not.toBeInTheDocument();
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
  });

  it("keeps an unreadable timestamp verbatim", () => {
    renderPane({ search: { paneTab: "info" } }, [{ ...(VERSIONS[0] as PageVersion), last_saved_at: "not a date" }]);
    expect(screen.getByText("not a date")).toBeInTheDocument();
  });

  it("marks the open snapshot as current", () => {
    renderPane({ search: { paneTab: "info", version: VERSIONS[0]?.id } });
    expect(screen.getByRole("link", { name: /Oct 20, 2026/ })).toHaveAttribute("aria-current", "true");
  });

  it("points the current row at the live document, never at the open snapshot", () => {
    const versionId = VERSIONS[0]?.id ?? "";
    const { onSelectCurrentVersion } = renderPane({ search: { paneTab: "info", version: versionId } });
    const current = screen.getByRole("link", { name: PAGE_CURRENT_VERSION_LABEL });
    expect(current.getAttribute("href")).toBe(`/acme/projects/project-1/pages/page-1?paneTab=info`);
    fireEvent.click(current);
    expect(onSelectCurrentVersion).toHaveBeenCalledTimes(1);
  });

  it("keeps the live row current while no snapshot is open", () => {
    renderPane({ search: { paneTab: "info" } });
    const current = screen.getByRole("link", { name: PAGE_CURRENT_VERSION_LABEL });
    expect(current).toHaveAttribute("aria-current", "true");
    expect(current.getAttribute("data-version-id")).toBeNull();
    expect(screen.getByRole("link", { name: /Oct 20, 2026/ })).not.toHaveAttribute("aria-current");
  });

  it("selects the live row to leave the snapshot", () => {
    const { onSelectCurrentVersion, onSelectVersion } = renderPane({
      search: { paneTab: "info", version: VERSIONS[0]?.id },
    });
    fireEvent.click(screen.getByRole("link", { name: PAGE_CURRENT_VERSION_LABEL }));
    expect(onSelectCurrentVersion).toHaveBeenCalledTimes(1);
    expect(onSelectVersion).not.toHaveBeenCalled();
  });

  it("names the snapshot's author from the directory", () => {
    renderPane({ search: { paneTab: "info" } });
    const link = screen.getByRole("link", { name: /Oct 20, 2026/ });
    expect(link).toHaveTextContent("Ada Byron");
  });

  it("adds no author text while the directory has not answered", () => {
    renderPane({ search: { paneTab: "info" }, versionMembers: undefined });
    const link = screen.getByRole("link", { name: /Oct 20, 2026/ });
    expect(link).toHaveTextContent(/^Oct 20, 2026/);
  });
});

describe("PageNavigationPane extra tabs (PAGE-078)", () => {
  const SENTIMENT = {
    value: "sentiment",
    label: "Sentiment",
    Body: () => <p>edition sentiment panel</p>,
  };

  it("offers exactly the community tabs when the slot is absent", () => {
    renderPane({ search: { paneTab: "outline" } });
    expect(screen.getAllByRole("tab").map((tab) => tab.textContent)).toEqual(["Outline", "Info", "Assets"]);
  });

  it("lists extra tabs after the community tabs and shows their body on pick", () => {
    edition.slots = { "page.extraPaneTabs": { tabs: [SENTIMENT] } };
    try {
      const { onSelectTab } = renderPane({ search: { paneTab: "outline" } });
      expect(screen.getAllByRole("tab").map((tab) => tab.textContent)).toEqual([
        "Outline",
        "Info",
        "Assets",
        "Sentiment",
      ]);
      expect(screen.getByTestId("page-outline")).toBeInTheDocument();
      fireEvent.click(screen.getByRole("tab", { name: "Sentiment" }));
      expect(screen.getByText("edition sentiment panel")).toBeInTheDocument();
      expect(screen.queryByTestId("page-outline")).not.toBeInTheDocument();
      expect(screen.getByRole("tab", { name: "Sentiment" })).toHaveAttribute("aria-selected", "true");
      expect(screen.getByRole("tab", { name: "Outline" })).toHaveAttribute("aria-selected", "false");
      // The extra pick never touches the address.
      expect(onSelectTab).not.toHaveBeenCalled();
    } finally {
      edition.slots = {};
    }
  });

  it("returns to the community body when a community tab is picked", () => {
    edition.slots = { "page.extraPaneTabs": { tabs: [SENTIMENT] } };
    try {
      const { onSelectTab } = renderPane({ search: { paneTab: "outline" } });
      fireEvent.click(screen.getByRole("tab", { name: "Sentiment" }));
      expect(screen.getByText("edition sentiment panel")).toBeInTheDocument();
      fireEvent.click(screen.getByRole("tab", { name: "Info" }));
      expect(onSelectTab).toHaveBeenCalledWith("info");
      expect(screen.queryByText("edition sentiment panel")).not.toBeInTheDocument();
      expect(screen.getByTestId("page-outline")).toBeInTheDocument();
      expect(screen.getByRole("tab", { name: "Outline" })).toHaveAttribute("aria-selected", "true");
    } finally {
      edition.slots = {};
    }
  });

  it("hides the version timeline while an extra tab shows on the info address", () => {
    edition.slots = { "page.extraPaneTabs": { tabs: [SENTIMENT] } };
    try {
      renderPane({ search: { paneTab: "info" } });
      expect(screen.getByText(PAGE_CURRENT_VERSION_LABEL)).toBeInTheDocument();
      fireEvent.click(screen.getByRole("tab", { name: "Sentiment" }));
      expect(screen.queryByText(PAGE_CURRENT_VERSION_LABEL)).not.toBeInTheDocument();
    } finally {
      edition.slots = {};
    }
  });
});
