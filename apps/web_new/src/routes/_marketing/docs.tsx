// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Marketing docs route (CLOUD-004 frame; the page body is the docs
// guide, NEWFRONT-648 CLOUD-006). Mounted only when the edition declares
// /docs; the lazy surface renders the body for this address. The route
// contributes only its declaration to the router and nothing to the
// initial bundle.
import { createFileRoute } from "@tanstack/react-router";

export const Route = createFileRoute("/_marketing/docs")({});
