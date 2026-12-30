// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Public API of the project-features feature. Other features and routes
// import only from here.

export {
  FEATURE_UPDATE_FAILED_MESSAGE,
  FEATURE_UPDATE_FAILED_TITLE,
  FEATURE_UPDATE_PENDING_MESSAGE,
  FEATURE_UPDATE_PENDING_TITLE,
  FEATURE_UPDATE_SUCCESS_MESSAGE,
  FEATURE_UPDATE_SUCCESS_TITLE,
  useUpdateProjectFeature,
} from "./api/featureQueries.js";
export type { FeaturePatch, UpdateFeatureInput } from "./api/featureQueries.js";
export {
  isFeatureEnabled,
  nextFeatureValue,
  projectFeatureAnchor,
  PROJECT_FEATURES,
  PROJECT_FEATURE_KEYS,
  PROJECT_FEATURE_LIST,
} from "./lib/registry.js";
export type { ProjectFeatureDef, ProjectFeatureFlag, ProjectFeatureKey } from "./lib/registry.js";
export { ProjectFeatureSettings } from "./components/ProjectFeatureSettings.js";
export type { ProjectFeatureSettingsProps } from "./components/ProjectFeatureSettings.js";
export { ProjectFeaturesSettingsList } from "./components/ProjectFeaturesSettingsList.js";
