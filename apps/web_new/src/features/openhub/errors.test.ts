// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { ApiError } from "@open-dash/api-client";
import { describe, expect, it } from "vitest";

import {
  CATALOG_NOT_LOADED_MESSAGE,
  CATALOG_UNEXPECTED_FORMAT_MESSAGE,
  CATALOG_UNREACHABLE_MESSAGE,
  catalogFailureMessage,
  writeFailureMessage,
} from "./lib/errors.js";

describe("catalog failure message", () => {
  it("repeats the server detail when it sent one (CLOUD-030)", () => {
    const error = new ApiError({ status: 500, code: "http", message: "Status check blew up." });
    expect(catalogFailureMessage(error)).toBe("Status check blew up.");
  });

  it("names the unreachable service when nothing answered (CLOUD-030)", () => {
    const network = new ApiError({ status: 0, code: "network", message: "Failed to fetch" });
    expect(catalogFailureMessage(network)).toBe(CATALOG_UNREACHABLE_MESSAGE);
    const timeout = new ApiError({ status: 0, code: "timeout", message: "Request timed out" });
    expect(catalogFailureMessage(timeout)).toBe(CATALOG_UNREACHABLE_MESSAGE);
  });

  it("reports a contract failure as an unexpected format, not a connection problem (PDASHOSS01-505)", () => {
    const error = new ApiError({
      status: 0,
      code: "contract",
      message: "GET /api/openhub/apps/marketplace/ did not match its contract",
    });
    expect(catalogFailureMessage(error)).toBe(CATALOG_UNEXPECTED_FORMAT_MESSAGE);
    expect(catalogFailureMessage(error)).not.toContain("could not be reached");
  });

  it("does not blame the connection for other client-side failures", () => {
    const error = new ApiError({ status: 0, code: "aborted", message: "Request was aborted" });
    expect(catalogFailureMessage(error)).toBe(CATALOG_NOT_LOADED_MESSAGE);
  });

  it("falls back generically off-protocol", () => {
    expect(catalogFailureMessage(new Error("boom"))).toContain("did not load");
    expect(catalogFailureMessage("boom")).toContain("did not load");
  });
});

describe("write failure message", () => {
  it("repeats the server detail for refused writes (CLOUD-024/027)", () => {
    const error = new ApiError({ status: 502, code: "http", message: "Hub refused the install." });
    expect(writeFailureMessage(error)).toBe("Hub refused the install.");
  });

  it("falls back generically off-protocol", () => {
    expect(writeFailureMessage(new Error("boom"))).toContain("went wrong");
    expect(writeFailureMessage("boom")).toContain("went wrong");
  });
});
