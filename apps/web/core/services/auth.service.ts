/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

// types
import { API_BASE_URL } from "@pi-dash/constants";
import type { ICsrfTokenData, IEmailCheckData, IEmailCheckResponse } from "@pi-dash/types";
// helpers
// services
import { APIService } from "@/services/api.service";
import { performSignOut } from "@/services/auth-signout";
import type { SignOutChoice } from "@/services/agent-runtime";
import { disposeAgentRuntime } from "@/services/agent-runtime";

export class AuthService extends APIService {
  constructor() {
    super(API_BASE_URL);
  }

  async requestCSRFToken(): Promise<ICsrfTokenData> {
    return this.get("/auth/get-csrf-token/")
      .then((response) => response.data)
      .catch((error) => {
        throw error;
      });
  }

  emailCheck = async (data: IEmailCheckData): Promise<IEmailCheckResponse> =>
    this.post("/auth/email-check/", data, { headers: {} })
      .then((response) => response?.data)
      .catch((error) => {
        throw error?.response?.data;
      });

  async sendResetPasswordLink(data: { email: string }): Promise<any> {
    return this.post(`/auth/forgot-password/`, data)
      .then((response) => response?.data)
      .catch((error) => {
        throw error?.response;
      });
  }

  async setPassword(token: string, data: { password: string }): Promise<any> {
    return this.post(`/auth/set-password/`, data, {
      headers: {
        "X-CSRFTOKEN": token,
      },
    })
      .then((response) => response?.data)
      .catch((error) => {
        throw error?.response?.data;
      });
  }

  async generateUniqueCode(data: { email: string }): Promise<any> {
    return this.post("/auth/magic-generate/", data, { headers: {} })
      .then((response) => response?.data)
      .catch((error) => {
        throw error?.response?.data;
      });
  }

  // Sign-out is delegated to an overridable seam (``./auth-signout``) so hosted
  // editions can swap the strategy — e.g. an OIDC edition whose logout is a
  // JSON request — without forking this whole service. See auth-signout.ts.
  async signOut(baseUrl: string, choice?: SignOutChoice): Promise<void> {
    await disposeAgentRuntime(choice);
    await performSignOut(this, baseUrl);
  }
}
