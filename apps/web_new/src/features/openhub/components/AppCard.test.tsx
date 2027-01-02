// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { OpenhubApp } from "@open-dash/api-client";
import * as React from "react";
import { afterEach, beforeEach, describe, expect, it, type Mock, vi } from "vitest";

import { createAppClient, resetAppClient } from "../../../core/api/client.js";
import { APP_INSTALLED_BADGE, APP_NEEDS_CONNECTION_BADGE, AppCard } from "./AppCard.js";

const TINY_SVG = '<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><rect width="32" height="32"/></svg>';

function card(overrides: Partial<OpenhubApp> = {}): OpenhubApp {
  return { appId: "app-fresh", slug: "fresh", name: "Fresh App", ...overrides };
}

function handlers(): {
  onInstall: Mock<(app: OpenhubApp) => Promise<void>>;
  onConnect: Mock<(app: OpenhubApp) => Promise<void>>;
  onUninstall: Mock<(app: OpenhubApp) => Promise<void>>;
} {
  return { onInstall: vi.fn(async () => {}), onConnect: vi.fn(async () => {}), onUninstall: vi.fn(async () => {}) };
}

function renderCard(app: OpenhubApp, mocked = handlers()) {
  return {
    ...render(
      <ul>
        <AppCard
          workspaceSlug="acme"
          app={app}
          onInstall={mocked.onInstall}
          onConnect={mocked.onConnect}
          onUninstall={mocked.onUninstall}
        />
      </ul>
    ),
    mocked,
  };
}

beforeEach(() => {
  createAppClient("https://api.test", () => new Promise<never>(() => {}));
});

afterEach(() => {
  resetAppClient();
});

describe("AppCard", () => {
  it("renders the app identity (CLOUD-022)", () => {
    renderCard(card());
    const node = screen.getByTestId("app-card");
    expect(node).toHaveAttribute("data-app-id", "app-fresh");
    expect(screen.getByTestId("app-card-name")).toHaveTextContent("Fresh App");
  });

  it("links the row identity to the app detail page", () => {
    renderCard(card({ appId: "com.linear/linear", name: "Linear" }));
    const link = screen.getByTestId("app-card-link");
    expect(link).toHaveAttribute("href", `/acme/apps/${encodeURIComponent("com.linear/linear")}`);
    expect(link).toHaveTextContent("Linear");
    expect(link.contains(screen.getByTestId("app-card-name"))).toBe(true);
  });

  it("keeps action buttons outside the link so they act without navigating", async () => {
    const pending = card({ appId: "app-pending", isInstalled: true, suggestedAction: "connect_auth" });
    const { mocked } = renderCard(pending);
    const link = screen.getByTestId("app-card-link");
    const connect = screen.getByRole("button", { name: "Connect" });
    const uninstall = screen.getByRole("button", { name: "Uninstall" });
    expect(link.contains(connect)).toBe(false);
    expect(link.contains(uninstall)).toBe(false);

    fireEvent.click(connect);
    await waitFor(() => expect(mocked.onConnect).toHaveBeenCalledWith(pending));
  });

  it("shows the description when the row carries one", () => {
    renderCard(card({ description: "Fresh App description" }));
    expect(screen.getByText("Fresh App description")).toBeInTheDocument();
  });

  it("skips the description when the row carries none", () => {
    renderCard(card({ description: undefined }));
    expect(screen.queryByText("Fresh App description")).not.toBeInTheDocument();
    const { unmount } = render(
      <ul>
        <AppCard
          workspaceSlug="acme"
          app={card({ description: "" })}
          onInstall={async () => {}}
          onConnect={async () => {}}
          onUninstall={async () => {}}
        />
      </ul>
    );
    expect(screen.getAllByTestId("app-card")).toHaveLength(2);
    unmount();
  });

  it("marks installed and unfinished cards, and leaves fresh ones bare (CLOUD-028)", () => {
    const { rerender } = render(
      <ul>
        <AppCard
          workspaceSlug="acme"
          app={card()}
          onInstall={async () => {}}
          onConnect={async () => {}}
          onUninstall={async () => {}}
        />
      </ul>
    );
    expect(screen.queryByText(APP_INSTALLED_BADGE)).not.toBeInTheDocument();
    expect(screen.queryByText(APP_NEEDS_CONNECTION_BADGE)).not.toBeInTheDocument();

    rerender(
      <ul>
        <AppCard
          workspaceSlug="acme"
          app={card({ isInstalled: true, suggestedAction: "none" })}
          onInstall={async () => {}}
          onConnect={async () => {}}
          onUninstall={async () => {}}
        />
      </ul>
    );
    expect(screen.getByText(APP_INSTALLED_BADGE)).toBeInTheDocument();

    rerender(
      <ul>
        <AppCard
          workspaceSlug="acme"
          app={card({ isInstalled: true, suggestedAction: "connect_auth" })}
          onInstall={async () => {}}
          onConnect={async () => {}}
          onUninstall={async () => {}}
        />
      </ul>
    );
    expect(screen.getByText(APP_NEEDS_CONNECTION_BADGE)).toBeInTheDocument();
    expect(screen.queryByText(APP_INSTALLED_BADGE)).not.toBeInTheDocument();
  });

  it("offers Install, Connect+Uninstall, or Uninstall by state (CLOUD-028)", () => {
    const { rerender, mocked } = renderCard(card());
    expect(screen.getByRole("button", { name: "Install" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Connect" })).not.toBeInTheDocument();

    rerender(
      <ul>
        <AppCard
          workspaceSlug="acme"
          app={card({ isInstalled: true, suggestedAction: "connect_auth" })}
          onInstall={mocked.onInstall}
          onConnect={mocked.onConnect}
          onUninstall={mocked.onUninstall}
        />
      </ul>
    );
    expect(screen.getByRole("button", { name: "Connect" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Uninstall" })).toBeInTheDocument();

    rerender(
      <ul>
        <AppCard
          workspaceSlug="acme"
          app={card({ isInstalled: true, suggestedAction: "none" })}
          onInstall={mocked.onInstall}
          onConnect={mocked.onConnect}
          onUninstall={mocked.onUninstall}
        />
      </ul>
    );
    expect(screen.queryByRole("button", { name: "Install" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Connect" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Uninstall" })).toBeInTheDocument();
  });

  it("routes each action to its handler with the card's app (CLOUD-024/028)", async () => {
    const pending = card({ appId: "app-pending", isInstalled: true, suggestedAction: "connect_auth" });
    const { mocked } = renderCard(pending);

    fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    await waitFor(() => expect(mocked.onConnect).toHaveBeenCalledWith(pending));
    await waitFor(() => expect(screen.getByRole("button", { name: "Uninstall" })).not.toBeDisabled());
    fireEvent.click(screen.getByRole("button", { name: "Uninstall" }));
    await waitFor(() => expect(mocked.onUninstall).toHaveBeenCalledWith(pending));

    const { unmount } = render(
      <ul>
        <AppCard
          workspaceSlug="acme"
          app={card()}
          onInstall={mocked.onInstall}
          onConnect={mocked.onConnect}
          onUninstall={mocked.onUninstall}
        />
      </ul>
    );
    fireEvent.click(screen.getAllByRole("button", { name: "Install" })[0] as HTMLElement);
    await waitFor(() => expect(mocked.onInstall).toHaveBeenCalled());
    unmount();
  });

  it("guards double clicks with a per-card busy state (CLOUD-024/028)", async () => {
    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    const onInstall = vi.fn(() => gate);
    render(
      <ul>
        <AppCard
          workspaceSlug="acme"
          app={card()}
          onInstall={onInstall}
          onConnect={async () => {}}
          onUninstall={async () => {}}
        />
      </ul>
    );

    const button = screen.getByRole("button", { name: "Install" });
    fireEvent.click(button);
    await waitFor(() => expect(button).toBeDisabled());
    fireEvent.click(button);
    expect(onInstall).toHaveBeenCalledTimes(1);

    release();
    await waitFor(() => expect(button).not.toBeDisabled());
  });

  it("keeps the neighbor live while one card works (CLOUD-028)", async () => {
    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    render(
      <ul>
        <AppCard
          workspaceSlug="acme"
          app={card({ appId: "app-slow", name: "Slow App" })}
          onInstall={() => gate}
          onConnect={async () => {}}
          onUninstall={async () => {}}
        />
        <AppCard
          workspaceSlug="acme"
          app={card({ appId: "app-other", name: "Other App" })}
          onInstall={async () => {}}
          onConnect={async () => {}}
          onUninstall={async () => {}}
        />
      </ul>
    );

    const [slow, other] = screen.getAllByRole("button", { name: "Install" });
    fireEvent.click(slow as HTMLElement);
    await waitFor(() => expect(slow).toBeDisabled());
    expect(other).not.toBeDisabled();

    release();
    await waitFor(() => expect(slow).not.toBeDisabled());
  });

  it("prefers the self-hosted graphic, then the proxy, then the tile (CLOUD-028)", () => {
    const { rerender } = render(
      <ul>
        <AppCard
          workspaceSlug="acme"
          app={card({ iconSvgFallback: TINY_SVG, iconUrl: "https://cdn.example.com/ignored.png" })}
          onInstall={async () => {}}
          onConnect={async () => {}}
          onUninstall={async () => {}}
        />
      </ul>
    );
    const graphic = screen.getByTestId("app-card-icon");
    expect(graphic.getAttribute("src")?.startsWith("data:image/svg+xml,")).toBe(true);
    expect(screen.queryByTestId("app-card-tile")).not.toBeInTheDocument();

    rerender(
      <ul>
        <AppCard
          workspaceSlug="acme"
          app={card({ appId: "app-proxied", iconUrl: "https://cdn.example.com/icon.png" })}
          onInstall={async () => {}}
          onConnect={async () => {}}
          onUninstall={async () => {}}
        />
      </ul>
    );
    expect(screen.getByTestId("app-card-icon")).toHaveAttribute(
      "src",
      "https://api.test/api/openhub/apps/icon/?url=https%3A%2F%2Fcdn.example.com%2Ficon.png"
    );

    rerender(
      <ul>
        <AppCard
          workspaceSlug="acme"
          app={card({ appId: "app-tile" })}
          onInstall={async () => {}}
          onConnect={async () => {}}
          onUninstall={async () => {}}
        />
      </ul>
    );
    expect(screen.getByTestId("app-card-tile")).toHaveTextContent("F");
    expect(screen.queryByTestId("app-card-icon")).not.toBeInTheDocument();
  });

  it("steps down the icon chain on load failures (CLOUD-028)", () => {
    render(
      <ul>
        <AppCard
          workspaceSlug="acme"
          app={card({ iconSvgFallback: TINY_SVG, iconUrl: "https://cdn.example.com/icon.png" })}
          onInstall={async () => {}}
          onConnect={async () => {}}
          onUninstall={async () => {}}
        />
      </ul>
    );
    fireEvent.error(screen.getByTestId("app-card-icon"));
    expect(screen.getByTestId("app-card-icon")).toHaveAttribute(
      "src",
      "https://api.test/api/openhub/apps/icon/?url=https%3A%2F%2Fcdn.example.com%2Ficon.png"
    );
    fireEvent.error(screen.getByTestId("app-card-icon"));
    expect(screen.getByTestId("app-card-tile")).toHaveTextContent("F");
  });

  it("restarts the icon chain when the slot renders a new row", () => {
    const { rerender } = render(
      <ul>
        <AppCard
          workspaceSlug="acme"
          app={card({ appId: "app-broken", iconUrl: "https://cdn.example.com/missing.png" })}
          onInstall={async () => {}}
          onConnect={async () => {}}
          onUninstall={async () => {}}
        />
      </ul>
    );
    fireEvent.error(screen.getByTestId("app-card-icon"));
    expect(screen.getByTestId("app-card-tile")).toBeInTheDocument();

    rerender(
      <ul>
        <AppCard
          workspaceSlug="acme"
          app={card({ appId: "app-inline", iconSvgFallback: TINY_SVG })}
          onInstall={async () => {}}
          onConnect={async () => {}}
          onUninstall={async () => {}}
        />
      </ul>
    );
    expect(screen.getByTestId("app-card-icon").getAttribute("src")?.startsWith("data:image/svg+xml,")).toBe(true);
  });

  it("renders a null-icon row from the Hub without a broken image (PDASHOSS01-505)", () => {
    renderCard(card({ appId: "app-notion", name: "Notion", iconUrl: null, iconSvgFallback: TINY_SVG }));
    expect(screen.getByTestId("app-card-icon").getAttribute("src")?.startsWith("data:image/svg+xml,")).toBe(true);
    // The failed graphic has no external address to fall to: the tile, not a broken <img>.
    fireEvent.error(screen.getByTestId("app-card-icon"));
    expect(screen.queryByTestId("app-card-icon")).not.toBeInTheDocument();
    expect(screen.getByTestId("app-card-tile")).toHaveTextContent("N");
  });

  it("falls to the proxied address when the graphic is null", () => {
    renderCard(card({ iconSvgFallback: null, iconUrl: "https://cdn.example.com/icon.png" }));
    expect(screen.getByTestId("app-card-icon")).toHaveAttribute(
      "src",
      "https://api.test/api/openhub/apps/icon/?url=https%3A%2F%2Fcdn.example.com%2Ficon.png"
    );
  });

  it("renders no image when both icon fields are null", () => {
    renderCard(card({ name: "Beeminder", iconSvgFallback: null, iconUrl: null, description: null }));
    expect(screen.queryByTestId("app-card-icon")).not.toBeInTheDocument();
    expect(screen.getByTestId("app-card-tile")).toHaveTextContent("B");
    expect(screen.getByTestId("app-card").querySelector("p")).toBeNull();
  });

  describe("dark-icon plate", () => {
    const BLACK = [0, 0, 0, 255];
    const withPixels = (pixel: number[]) =>
      vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({
        drawImage: () => {},
        getImageData: () => ({ data: Array.from({ length: 24 * 24 }, () => pixel).flat() }),
      } as unknown as CanvasRenderingContext2D);
    const graphic = () => card({ iconSvgFallback: "<svg xmlns='http://www.w3.org/2000/svg'/>" });

    afterEach(() => {
      document.documentElement.removeAttribute("data-theme");
      vi.restoreAllMocks();
    });

    it("plates a dark icon on a dark theme", () => {
      document.documentElement.setAttribute("data-theme", "dark");
      withPixels(BLACK);
      renderCard(graphic());
      fireEvent.load(screen.getByTestId("app-card-icon"));
      expect(screen.getByTestId("app-card-icon")).toHaveAttribute("data-plated", "true");
    });

    it("leaves a dark icon alone on a light theme", () => {
      withPixels(BLACK);
      renderCard(graphic());
      fireEvent.load(screen.getByTestId("app-card-icon"));
      expect(screen.getByTestId("app-card-icon")).not.toHaveAttribute("data-plated");
    });

    it("leaves a light icon alone on a dark theme", () => {
      document.documentElement.setAttribute("data-theme", "dark");
      withPixels([250, 250, 250, 255]);
      renderCard(graphic());
      fireEvent.load(screen.getByTestId("app-card-icon"));
      expect(screen.getByTestId("app-card-icon")).not.toHaveAttribute("data-plated");
    });
  });
});
