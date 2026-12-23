// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// The merged Features tab body: every registry entry as its own row,
// each writing its flag independently through the same optimistic switch
// the single-switch pages used. Rows carry an anchor id so the retired
// per-feature addresses can land on the feature they named.

import * as React from "react";

import { PROJECT_FEATURE_LIST, projectFeatureAnchor } from "../lib/registry.js";
import { ProjectFeatureSettings } from "./ProjectFeatureSettings.js";

export function ProjectFeaturesSettingsList(): React.ReactElement {
  React.useEffect(() => {
    const hash = window.location.hash.replace(/^#/, "");
    if (hash === "") return;
    document.getElementById(hash)?.scrollIntoView({ block: "nearest" });
  }, []);

  return (
    <div data-testid="project-features-settings-list" className="flex flex-col gap-(--space-6)">
      {PROJECT_FEATURE_LIST.map((feature) => (
        <div key={feature.key} id={projectFeatureAnchor(feature.key)} className="scroll-mt-(--space-6)">
          <ProjectFeatureSettings feature={feature} />
        </div>
      ))}
    </div>
  );
}
