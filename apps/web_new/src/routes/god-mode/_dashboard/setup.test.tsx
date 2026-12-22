// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// The route owns only the mount; the dashboard layout above it owns the
// admin guard and the shell.
import { render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

vi.mock("../../../features/admin/components/AdminSetupChecklistPage.js", () => ({
  AdminSetupChecklistPage: () => <div data-testid="admin-setup-checklist-page" />,
}));

import { Route } from "./setup.js";

describe("setup checklist route", () => {
  it("mounts the setup checklist page", () => {
    const Component = Route.options.component;
    if (!Component) throw new Error("setup checklist route has no component");
    render(<Component />);
    expect(screen.getByTestId("admin-setup-checklist-page")).toBeInTheDocument();
  });
});
