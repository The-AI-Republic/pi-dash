/**
 * Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
 * SPDX-License-Identifier: AGPL-3.0-only
 * See the LICENSE file for details.
 */
// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.

// pi dash imports
import type {
  IPromptCompiledResponse,
  IPromptPreviewPayload,
  IPromptPreviewResponse,
  IPromptSectionListResponse,
  IPromptSectionOverride,
  IPromptSectionUpsertPayload,
  TPromptKind,
  TPromptScope,
  TWorkTypeKey,
} from "@pi-dash/types";
import { PromptSectionService } from "@pi-dash/services";
// store
import type { CoreRootStore } from "./root.store";

export interface IPromptSectionStore {
  // actions
  fetchSections: (
    workspaceSlug: string,
    kind: TPromptKind,
    scope: TPromptScope,
    workType: TWorkTypeKey
  ) => Promise<IPromptSectionListResponse>;
  fetchCompiled: (
    workspaceSlug: string,
    kind: TPromptKind,
    scope: TPromptScope,
    workType: TWorkTypeKey
  ) => Promise<IPromptCompiledResponse>;
  upsertSection: (
    workspaceSlug: string,
    sectionKey: string,
    payload: IPromptSectionUpsertPayload
  ) => Promise<IPromptSectionOverride>;
  revertSection: (workspaceSlug: string, sectionKey: string, scope: TPromptScope) => Promise<void>;
  previewPrompt: (
    workspaceSlug: string,
    kind: TPromptKind,
    payload: IPromptPreviewPayload
  ) => Promise<IPromptPreviewResponse>;
}

/**
 * Thin store over the prompt-section REST surface. The page caches list /
 * compiled responses with SWR and drives its own loading state, so this store
 * holds no observable state; the mutating actions return the server row for
 * toast threading.
 */
export class PromptSectionStore implements IPromptSectionStore {
  rootStore: CoreRootStore;
  promptSectionService: PromptSectionService;

  constructor(_rootStore: CoreRootStore) {
    this.rootStore = _rootStore;
    this.promptSectionService = new PromptSectionService();
  }

  fetchSections = async (
    workspaceSlug: string,
    kind: TPromptKind,
    scope: TPromptScope,
    workType: TWorkTypeKey
  ): Promise<IPromptSectionListResponse> => this.promptSectionService.list(workspaceSlug, kind, scope, workType);

  fetchCompiled = async (
    workspaceSlug: string,
    kind: TPromptKind,
    scope: TPromptScope,
    workType: TWorkTypeKey
  ): Promise<IPromptCompiledResponse> => this.promptSectionService.compiled(workspaceSlug, kind, scope, workType);

  upsertSection = async (
    workspaceSlug: string,
    sectionKey: string,
    payload: IPromptSectionUpsertPayload
  ): Promise<IPromptSectionOverride> => this.promptSectionService.upsert(workspaceSlug, sectionKey, payload);

  revertSection = async (workspaceSlug: string, sectionKey: string, scope: TPromptScope): Promise<void> =>
    this.promptSectionService.revert(workspaceSlug, sectionKey, scope);

  previewPrompt = async (
    workspaceSlug: string,
    kind: TPromptKind,
    payload: IPromptPreviewPayload
  ): Promise<IPromptPreviewResponse> => this.promptSectionService.preview(workspaceSlug, kind, payload);
}
