// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Address policy shared by every external-open path (DESK-015): the shell
// may only hand hosted web addresses to the operating system, plus the
// contact schemes below, which the OS routes to the mail/phone handler
// instead of a browser. Anything else (javascript:, file:, data:, custom
// schemes) is refused.

/** True only for absolute http(s) addresses. */
export function isWebAddress(value: string): boolean {
  try {
    const parsed = new URL(value);
    return parsed.protocol === "http:" || parsed.protocol === "https:";
  } catch {
    return false;
  }
}

/** True only for the contact schemes the OS handler opens (mailto:, tel:). */
export function isSystemHandlerAddress(value: string): boolean {
  try {
    const parsed = new URL(value);
    return parsed.protocol === "mailto:" || parsed.protocol === "tel:";
  } catch {
    return false;
  }
}
