// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Catalog failure lines (written from parity/specs/cloud.md §5,
// CLOUD-030, and §6, CLOUD-024/027). A failed read names its failure:
// the server's own detail when it sent one, a reachability note only
// when nothing answered at all (network or timeout), and a format note
// when an answer came back but didn't match its contract. A refused
// write reports the server detail the same way.
import { isApiError } from "@open-dash/api-client";

export const CATALOG_UNREACHABLE_MESSAGE =
  "The apps service could not be reached. Check your connection and try again.";
export const CATALOG_UNEXPECTED_FORMAT_MESSAGE = "The apps catalog came back in an unexpected format. Try again later.";
export const CATALOG_NOT_LOADED_MESSAGE = "The apps catalog did not load. Try again.";

/** One human line for a failed status or catalog read. */
export function catalogFailureMessage(error: unknown): string {
  if (isApiError(error)) {
    if (error.code === "network" || error.code === "timeout") return CATALOG_UNREACHABLE_MESSAGE;
    if (error.code === "contract") return CATALOG_UNEXPECTED_FORMAT_MESSAGE;
    // Any other client-side failure (an aborted request, say) has no
    // server detail to repeat and no reason to blame the connection.
    if (error.status === 0) return CATALOG_NOT_LOADED_MESSAGE;
    return error.message;
  }
  return CATALOG_NOT_LOADED_MESSAGE;
}

/** One human line for a refused install, removal, or connect write. */
export function writeFailureMessage(error: unknown): string {
  if (isApiError(error)) return error.message;
  return "Something went wrong. Try again.";
}
