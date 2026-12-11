/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

import path from "path";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

export default defineConfig({
  plugins: [react()],
  test: {
    environment: "happy-dom",
    globals: true,
    setupFiles: ["./tests/setup.ts"],
    include: ["tests/**/*.test.ts", "tests/**/*.test.tsx"],
    css: false,
  },
  resolve: {
    // First match wins and "@" also matches "@/<anything>", so the specific
    // prefixes must come before it (same mapping as tsconfig.json paths).
    alias: {
      // Next.js compatibility shims (mirrors vite.config.ts) so components that
      // import from next/* resolve under the test runner too.
      "next/link": path.resolve(__dirname, "./app/compat/next/link.tsx"),
      "next/navigation": path.resolve(__dirname, "./app/compat/next/navigation.ts"),
      "next/script": path.resolve(__dirname, "./app/compat/next/script.tsx"),
      "@/app": path.resolve(__dirname, "./app"),
      "@/helpers": path.resolve(__dirname, "./helpers"),
      "@/styles": path.resolve(__dirname, "./styles"),
      "@/pi-dash-web": path.resolve(__dirname, "./ce"),
      "@": path.resolve(__dirname, "./core"),
    },
  },
});
