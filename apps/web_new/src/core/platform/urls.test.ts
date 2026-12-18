// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { describe, expect, it } from "vitest";

import { isSystemHandlerAddress, isWebAddress } from "./urls.js";

describe("isWebAddress", () => {
  it("accepts absolute http and https addresses", () => {
    expect(isWebAddress("https://app.example.test/path?q=1")).toBe(true);
    expect(isWebAddress("http://localhost:8000/")).toBe(true);
  });

  it("refuses every other scheme", () => {
    for (const value of [
      "javascript:alert(1)",
      "file:///etc/passwd",
      "mailto:ada@example.test",
      "pidash://auth/callback",
    ]) {
      expect(isWebAddress(value)).toBe(false);
    }
  });

  it("refuses relative and malformed values", () => {
    expect(isWebAddress("/acme")).toBe(false);
    expect(isWebAddress("not a url")).toBe(false);
    expect(isWebAddress("")).toBe(false);
  });
});

describe("isSystemHandlerAddress", () => {
  it("accepts the contact schemes the OS handler opens", () => {
    expect(isSystemHandlerAddress("mailto:ada@example.test")).toBe(true);
    expect(isSystemHandlerAddress("mailto:support@airepublic.com")).toBe(true);
    expect(isSystemHandlerAddress("tel:+15551234567")).toBe(true);
  });

  it("refuses web addresses and every other scheme", () => {
    for (const value of [
      "https://app.example.test/path?q=1",
      "http://localhost:8000/",
      "javascript:alert(1)",
      "file:///etc/passwd",
      "data:text/plain,hi",
      "pidash://auth/callback",
    ]) {
      expect(isSystemHandlerAddress(value)).toBe(false);
    }
  });

  it("refuses relative and malformed values", () => {
    expect(isSystemHandlerAddress("/acme")).toBe(false);
    expect(isSystemHandlerAddress("not a url")).toBe(false);
    expect(isSystemHandlerAddress("")).toBe(false);
  });
});
