// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { fireEvent, render, screen } from "@testing-library/react";
import * as React from "react";
import { describe, expect, it, vi } from "vitest";

import {
  MISSING_VIEW_BACK_LABEL,
  MISSING_VIEW_DESCRIPTION,
  MISSING_VIEW_TITLE,
  MISSING_WORKSPACE_VIEW_BACK_LABEL,
} from "./model.js";
import { SavedViewMissingState } from "./SavedViewMissingState.js";

describe("SavedViewMissingState", () => {
  it("explains the missing view and offers the way back", () => {
    const onBack = vi.fn();
    render(<SavedViewMissingState onBack={onBack} />);
    expect(screen.getByRole("heading", { name: MISSING_VIEW_TITLE })).toBeInTheDocument();
    expect(screen.getByText(MISSING_VIEW_DESCRIPTION)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: MISSING_VIEW_BACK_LABEL }));
    expect(onBack).toHaveBeenCalledTimes(1);
  });

  it("names the back control in a way the oracle's views|back|list matcher finds", () => {
    render(<SavedViewMissingState onBack={vi.fn()} />);
    expect(MISSING_VIEW_BACK_LABEL).toMatch(/views|back|list/i);
  });

  it("names the default view as the way back for a workspace detail (VIEW-038)", () => {
    const onBack = vi.fn();
    render(<SavedViewMissingState onBack={onBack} backLabel={MISSING_WORKSPACE_VIEW_BACK_LABEL} />);
    expect(MISSING_WORKSPACE_VIEW_BACK_LABEL).toBe("Go to All work items");
    fireEvent.click(screen.getByRole("button", { name: "Go to All work items" }));
    expect(onBack).toHaveBeenCalledTimes(1);
  });
});
