// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// First-run setup checklist page (/god-mode/setup/). It shows the steps
// a fresh self-hosted instance needs before work can run: a workspace,
// a project in it, that project's default pod, and a sample run that
// proves a runner can take work. Progress lives on the
// server, not in the browser: on every load the page reads what exists
// and resumes at the first missing step, and its forms reuse anything a
// previous submit already made. setupChecklist.ts and
// setupChecklistApi.ts hold the rules; the sample step lives in
// SetupSampleStep.tsx.
import { Badge, Button, Input, Spinner } from "@open-dash/kit";
import { Check } from "lucide-react";
import * as React from "react";

import { useDocumentHead } from "../../../shared/shell/index.js";
import {
  deriveSetupProjectIdentifier,
  deriveSetupSteps,
  validateSetupProjectIdentifier,
  validateSetupProjectName,
  type SetupSnapshot,
  type SetupStepId,
  type SetupStepStatus,
  setupWorkspaceHref,
} from "../setupChecklist.js";
import {
  SETUP_APP_SIGN_IN_HREF,
  SetupAppSessionMissingError,
  useEnsureSetupProject,
  useEnsureSetupWorkspace,
  useSetupSnapshot,
} from "../setupChecklistApi.js";
import {
  deriveWorkspaceSlug,
  ORGANIZATION_SIZE_BANDS,
  validateWorkspaceCreateName,
  validateWorkspaceCreateSlug,
  WORKSPACE_CREATE_TAKEN_MESSAGE,
  WorkspaceSlugTakenError,
} from "../workspaceCreate.js";
import { SetupSampleStep } from "./SetupSampleStep.js";

export const SETUP_CHECKLIST_PAGE_TITLE = "Setup checklist - God Mode";

const STEP_TITLES: Record<SetupStepId, string> = {
  workspace: "Create a workspace",
  project: "Add a project",
  pod: "Confirm the default pod",
};

const STATUS_LABELS: Record<SetupStepStatus, string> = {
  done: "Done",
  current: "Next",
  pending: "Waiting",
};

export function AdminSetupChecklistPage(): React.ReactElement {
  useDocumentHead({ title: SETUP_CHECKLIST_PAGE_TITLE, robots: "noindex, nofollow" });
  const snapshot = useSetupSnapshot();

  let body: React.ReactNode;
  if (snapshot.isPending) {
    body = <Spinner label="Reading setup progress" />;
  } else if (snapshot.isError && snapshot.error instanceof SetupAppSessionMissingError) {
    body = (
      <div
        role="alert"
        data-testid="setup-app-sign-in"
        className="flex flex-col items-start gap-(--space-3) rounded-(--radius-card) border border-(--border) bg-(--surface) p-(--space-4)"
      >
        <h2 className="text-emphasis text-(--text)">Sign in to Open Dash first</h2>
        <p className="text-body text-(--text-muted)">
          You are signed in to God Mode, but workspaces and projects belong to your Open Dash account, which has its own
          sign-in. Sign in with the same email, and you will come straight back to this checklist.
        </p>
        <a href={SETUP_APP_SIGN_IN_HREF} className="text-body font-medium text-(--accent) hover:underline">
          Sign in to Open Dash
        </a>
      </div>
    );
  } else if (snapshot.isError) {
    body = (
      <div role="alert" className="flex flex-col items-start gap-(--space-3)">
        <p className="text-body text-(--text)">The checklist could not read this instance&apos;s current setup.</p>
        <Button type="button" variant="secondary" size="small" onClick={() => void snapshot.refetch()}>
          Try again
        </Button>
      </div>
    );
  } else {
    body = (
      <SetupSteps snapshot={snapshot.data} rechecking={snapshot.isFetching} onRecheck={() => void snapshot.refetch()} />
    );
  }

  return (
    <div
      data-testid="admin-setup-checklist"
      className="mx-auto flex w-full max-w-3xl flex-col gap-(--space-6) px-(--space-6) py-(--space-8)"
    >
      <div className="flex flex-col gap-(--space-2)">
        <h1 className="text-h2 text-(--text)">Setup checklist</h1>
        <p className="text-body text-(--text-muted)">
          Get this instance ready for its first piece of work. Each step looks at what already exists and uses it, so
          you can leave and come back, or submit again, without making duplicates.
        </p>
      </div>
      {body}
    </div>
  );
}

interface SetupStepsProps {
  snapshot: SetupSnapshot;
  rechecking: boolean;
  onRecheck: () => void;
}

const SAMPLE_STEP_TITLE = "Run the sample";

function SetupSteps({ snapshot, rechecking, onRecheck }: SetupStepsProps): React.ReactElement {
  const steps = deriveSetupSteps(snapshot);
  const setupDone = steps.every((step) => step.status === "done");
  // The sample's verdict is not part of the snapshot: the server keeps it
  // on the sample issue, and a repeated start hands back a run that
  // already passed, so after a reload one click shows it again.
  const [sampleVerified, setSampleVerified] = React.useState(false);
  const markSampleVerified = React.useCallback(() => setSampleVerified(true), []);
  const sampleStatus: SetupStepStatus = !setupDone ? "pending" : sampleVerified ? "done" : "current";
  const complete = setupDone && sampleVerified;
  return (
    <div className="flex flex-col gap-(--space-4)">
      <ol className="flex flex-col gap-(--space-3)">
        {steps.map((step, index) => (
          <li
            key={step.id}
            data-setup-step={step.id}
            data-status={step.status}
            aria-current={step.status === "current" ? "step" : undefined}
            className="flex flex-col gap-(--space-3) rounded-(--radius-card) border border-(--border) bg-(--surface) p-(--space-4)"
          >
            <div className="flex items-center justify-between gap-(--space-3)">
              <h2 className="text-emphasis text-(--text)">
                {index + 1}. {STEP_TITLES[step.id]}
              </h2>
              <Badge tone={step.status === "done" ? "success" : step.status === "current" ? "accent" : "neutral"}>
                {step.status === "done" ? <Check size={12} aria-hidden="true" /> : null}
                {STATUS_LABELS[step.status]}
              </Badge>
            </div>
            <StepBody
              id={step.id}
              status={step.status}
              snapshot={snapshot}
              rechecking={rechecking}
              onRecheck={onRecheck}
            />
          </li>
        ))}
        <li
          data-setup-step="sample"
          data-status={sampleStatus}
          aria-current={sampleStatus === "current" ? "step" : undefined}
          className="flex flex-col gap-(--space-3) rounded-(--radius-card) border border-(--border) bg-(--surface) p-(--space-4)"
        >
          <div className="flex items-center justify-between gap-(--space-3)">
            <h2 className="text-emphasis text-(--text)">
              {steps.length + 1}. {SAMPLE_STEP_TITLE}
            </h2>
            <Badge tone={sampleStatus === "done" ? "success" : sampleStatus === "current" ? "accent" : "neutral"}>
              {sampleStatus === "done" ? <Check size={12} aria-hidden="true" /> : null}
              {STATUS_LABELS[sampleStatus]}
            </Badge>
          </div>
          {setupDone && snapshot.workspace !== null && snapshot.project !== null ? (
            <SetupSampleStep
              scope={{
                workspaceId: snapshot.workspace.id,
                workspaceSlug: snapshot.workspace.slug,
                projectId: snapshot.project.id,
              }}
              projectIdentifier={snapshot.project.identifier}
              onVerified={markSampleVerified}
            />
          ) : (
            <p className="text-body text-(--text-muted)">Comes after the default pod.</p>
          )}
        </li>
      </ol>
      {complete && snapshot.workspace !== null ? (
        <div role="status" className="flex flex-col items-start gap-(--space-2)">
          <p className="text-body text-(--text)">The setup checklist is complete.</p>
          <a
            href={setupWorkspaceHref(snapshot.workspace.slug)}
            className="text-body font-medium text-(--accent) hover:underline"
          >
            Open {snapshot.workspace.name}
          </a>
        </div>
      ) : null}
    </div>
  );
}

interface StepBodyProps {
  id: SetupStepId;
  status: SetupStepStatus;
  snapshot: SetupSnapshot;
  rechecking: boolean;
  onRecheck: () => void;
}

function StepBody({ id, status, snapshot, rechecking, onRecheck }: StepBodyProps): React.ReactElement | null {
  const muted = "text-body text-(--text-muted)";
  if (id === "workspace") {
    if (snapshot.workspace !== null) {
      return (
        <p className={muted}>
          Using {snapshot.workspace.name} at /{snapshot.workspace.slug}.
        </p>
      );
    }
    return status === "current" ? <SetupWorkspaceForm /> : null;
  }
  if (id === "project") {
    if (snapshot.project !== null) {
      return (
        <p className={muted}>
          Using {snapshot.project.name} ({snapshot.project.identifier}).
        </p>
      );
    }
    if (status === "current" && snapshot.workspace !== null) {
      return <SetupProjectForm workspaceSlug={snapshot.workspace.slug} />;
    }
    return <p className={muted}>Comes after the workspace.</p>;
  }
  if (snapshot.pod !== null) {
    return <p className={muted}>Runs for this project go to {snapshot.pod.name}, its default pod.</p>;
  }
  if (status === "current" && snapshot.project !== null) {
    return (
      <div className="flex flex-col items-start gap-(--space-3)">
        <p className={muted}>
          The default pod for {snapshot.project.name} has not appeared yet. The server adds it when the project is
          created; check again in a moment.
        </p>
        <Button type="button" variant="secondary" size="small" loading={rechecking} onClick={onRecheck}>
          Check again
        </Button>
      </div>
    );
  }
  return <p className={muted}>The server adds a default pod to every new project.</p>;
}

/** The Input error prop, present only while there is a message to show. */
function fieldError(message: string | null): { error?: string } {
  return message === null ? {} : { error: message };
}

function SetupWorkspaceForm(): React.ReactElement {
  const ensure = useEnsureSetupWorkspace();
  const [name, setName] = React.useState("");
  const [slug, setSlug] = React.useState("");
  const [size, setSize] = React.useState(ORGANIZATION_SIZE_BANDS[0] ?? "");
  const [touched, setTouched] = React.useState(false);

  const nameError = validateWorkspaceCreateName(name);
  const slugError = validateWorkspaceCreateSlug(slug);
  const taken = ensure.error instanceof WorkspaceSlugTakenError;

  const submit = (event: React.FormEvent<HTMLFormElement>): void => {
    event.preventDefault();
    setTouched(true);
    if (nameError !== null || slugError !== null || ensure.isPending) return;
    ensure.mutate({ name: name.trim(), slug, organization_size: size });
  };

  return (
    <form noValidate onSubmit={submit} className="flex flex-col gap-(--space-3)">
      <Input
        label="Workspace name"
        value={name}
        maxLength={80}
        {...fieldError(touched ? nameError : null)}
        onChange={(event) => {
          setName(event.target.value);
          setSlug(deriveWorkspaceSlug(event.target.value));
          ensure.reset();
        }}
      />
      <Input
        label="Workspace address"
        hint="Letters, numbers, hyphens and underscores. It becomes part of every link."
        value={slug}
        maxLength={48}
        {...fieldError(taken ? WORKSPACE_CREATE_TAKEN_MESSAGE : touched ? slugError : null)}
        onChange={(event) => {
          setSlug(event.target.value.toLowerCase());
          ensure.reset();
        }}
      />
      <label className="text-body flex flex-col gap-(--space-1) text-(--text)">
        Team size
        <select
          value={size}
          onChange={(event) => setSize(event.target.value)}
          className="rounded-(--radius-control) border border-(--border) bg-(--surface) px-(--space-3) py-(--space-2)"
        >
          {ORGANIZATION_SIZE_BANDS.map((band) => (
            <option key={band} value={band}>
              {band}
            </option>
          ))}
        </select>
      </label>
      <Button type="submit" variant="primary" size="medium" loading={ensure.isPending} className="self-start">
        Create workspace
      </Button>
    </form>
  );
}

function SetupProjectForm({ workspaceSlug }: { workspaceSlug: string }): React.ReactElement {
  const ensure = useEnsureSetupProject();
  const [name, setName] = React.useState("");
  const [identifier, setIdentifier] = React.useState("");
  const [touched, setTouched] = React.useState(false);

  const nameError = validateSetupProjectName(name);
  const identifierError = validateSetupProjectIdentifier(identifier);

  const submit = (event: React.FormEvent<HTMLFormElement>): void => {
    event.preventDefault();
    setTouched(true);
    if (nameError !== null || identifierError !== null || ensure.isPending) return;
    ensure.mutate({ slug: workspaceSlug, input: { name: name.trim(), identifier } });
  };

  return (
    <form noValidate onSubmit={submit} className="flex flex-col gap-(--space-3)">
      <Input
        label="Project name"
        value={name}
        {...fieldError(touched ? nameError : null)}
        onChange={(event) => {
          setName(event.target.value);
          setIdentifier(deriveSetupProjectIdentifier(event.target.value));
        }}
      />
      <Input
        label="Project code"
        hint="Prefixes every work item, as in CODE-12."
        value={identifier}
        {...fieldError(touched ? identifierError : null)}
        onChange={(event) => setIdentifier(event.target.value.toUpperCase())}
      />
      <Button type="submit" variant="primary" size="medium" loading={ensure.isPending} className="self-start">
        Create project
      </Button>
    </form>
  );
}
