// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import * as React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { createAppClient, resetAppClient } from "../../../core/api/client.js";
import { edition } from "../../../core/edition/index.js";
import { EPICS_FLAG } from "../edition/flags.js";
import { resetEditionIssuesProviders } from "../edition/providers.js";
import { issueKeys } from "../api/keys.js";
import { FULL_SCREEN_PORTAL_ID } from "../../../shared/shell/document.js";
import { RelationsWidget } from "./RelationsWidget.js";
import { EpicCreateButton, RelationActionMenu, WidgetActionsProvider } from "./widgetActions.js";
import {
  ISSUE,
  PEER,
  PROJECT,
  WS,
  emptyRelations,
  newQueryClient,
  relatedRow,
  stubTransport,
} from "./widgetTestUtils.js";

vi.mock("../../../shared/shell/index.js", async (importOriginal) => {
  const original = await importOriginal<typeof import("../../../shared/shell/index.js")>();
  return { ...original, notifyError: vi.fn(), notifySuccess: vi.fn() };
});

const navigate = vi.fn();
vi.mock("@tanstack/react-router", () => ({
  useNavigate: () => navigate,
  Link: ({
    children,
    to,
    params,
    onClick,
  }: {
    children: React.ReactNode;
    to: string;
    params: { ws: string; issueKey: string };
    onClick?: () => void;
  }) => (
    <a
      href={to.replace("$ws", params.ws).replace("$issueKey", params.issueKey)}
      onClick={(event) => {
        event.preventDefault();
        onClick?.();
      }}
    >
      {children}
    </a>
  ),
}));

import { notifyError, notifySuccess } from "../../../shared/shell/index.js";

afterEach(() => {
  resetEditionIssuesProviders();
  delete edition.flags[EPICS_FLAG];
});

function renderWidget(options: Parameters<typeof stubTransport>[0] = {}, canEdit = true) {
  const { calls, transport } = stubTransport(options);
  createAppClient("https://api.test", transport as never);
  const queryClient = newQueryClient();
  const view = render(
    <QueryClientProvider client={queryClient}>
      <WidgetActionsProvider>
        <RelationActionMenu canEdit={canEdit} />
        <EpicCreateButton canEdit={canEdit} />
        <RelationsWidget
          workspaceSlug={WS}
          projectId={PROJECT}
          issueId={ISSUE}
          projectIdentifier="WEB"
          canEdit={canEdit}
        />
      </WidgetActionsProvider>
    </QueryClientProvider>
  );
  return { calls, view, queryClient };
}

beforeEach(() => {
  vi.clearAllMocks();
  vi.spyOn(window, "open").mockImplementation(() => null);
  if (document.getElementById(FULL_SCREEN_PORTAL_ID) === null) {
    const portal = document.createElement("div");
    portal.id = FULL_SCREEN_PORTAL_ID;
    document.body.appendChild(portal);
  }
});
afterEach(() => {
  resetAppClient();
  window.localStorage.clear();
  document.getElementById(FULL_SCREEN_PORTAL_ID)?.remove();
  vi.restoreAllMocks();
});

describe("relations widget", () => {
  it("renders only present groups and their rows with the summed count", async () => {
    renderWidget({
      relations: {
        ...emptyRelations(),
        blocked_by: [relatedRow()],
        relates_to: [relatedRow({ id: "823e4567-e89b-12d3-a456-426614174007", name: "Related item" })],
        start_after: [relatedRow({ id: "923e4567-e89b-12d3-a456-426614174008" })],
      },
    });
    expect(await screen.findByText("Peer work item")).toBeInTheDocument();
    expect(screen.getByText("Related item")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Relations/ })).toHaveTextContent("2");
    expect(screen.queryByTestId("relation-group-duplicate")).not.toBeInTheDocument();
    expect(screen.queryByTestId("relation-group-blocking")).not.toBeInTheDocument();
    expect(screen.getAllByText("WEB-42")).toHaveLength(2);
    expect(screen.getByTestId("relation-group-blocked_by")).toBeInTheDocument();
    expect(screen.getByTestId("relation-group-relates_to")).toBeInTheDocument();
  });

  it("opens the type menu with the four kinds and loads candidates into the dialog", async () => {
    const user = userEvent.setup();
    const { calls } = renderWidget({
      relations: { ...emptyRelations(), blocked_by: [relatedRow()] },
      candidates: [
        {
          id: "a23e4567-e89b-12d3-a456-426614174009",
          name: "Candidate one",
          sequence_id: 9,
          project__name: "Web",
          project__identifier: "WEB",
          project_id: PROJECT,
          workspace__slug: WS,
          state__name: "Todo",
          state__group: "unstarted",
          state__color: "#000",
          start_date: null,
        },
      ],
    });
    await user.click(await screen.findByRole("button", { name: "Add relation" }));
    for (const label of ["Relates to", "Duplicate of", "Blocked by", "Blocking"]) {
      expect(await screen.findByRole("menuitem", { name: label })).toBeInTheDocument();
    }
    await user.click(screen.getByRole("menuitem", { name: "Blocking" }));
    expect(await screen.findByRole("dialog", { name: /Add blocking/i })).toBeInTheDocument();
    expect(await screen.findByRole("option", { name: /Candidate one/ })).toBeInTheDocument();
    expect(calls.some((call) => call.url.includes("search-issues") && call.url.includes("issue_relation=true"))).toBe(
      true
    );
  });

  it("refuses an empty selection with an error notice", async () => {
    const user = userEvent.setup();
    renderWidget({ relations: { ...emptyRelations(), blocked_by: [relatedRow()] }, candidates: [] });
    await user.click(await screen.findByRole("button", { name: "Add relation" }));
    await user.click(await screen.findByRole("menuitem", { name: "Blocked by" }));
    await user.click(await screen.findByRole("button", { name: "Add selected work items" }));
    expect(notifyError).toHaveBeenCalledWith("No work items selected", "Pick at least one work item to relate.");
  });

  it("posts the picked candidates under the chosen kind", async () => {
    const user = userEvent.setup();
    const candidate = {
      id: "a23e4567-e89b-12d3-a456-426614174009",
      name: "Candidate one",
      sequence_id: 9,
      project__name: "Web",
      project__identifier: "WEB",
      project_id: PROJECT,
      workspace__slug: WS,
      state__name: "Todo",
      state__group: "unstarted",
      state__color: "#000",
      start_date: null,
    };
    const { calls } = renderWidget({
      relations: { ...emptyRelations(), blocked_by: [relatedRow()] },
      candidates: [candidate],
    });
    await user.click(await screen.findByRole("button", { name: "Add relation" }));
    await user.click(await screen.findByRole("menuitem", { name: "Relates to" }));
    await user.click(await screen.findByRole("option", { name: /Candidate one/ }));
    await user.click(screen.getByRole("button", { name: "Add selected work items" }));
    await waitFor(() => expect(notifySuccess).toHaveBeenCalledWith("Relations added"));
    const post = calls.find((call) => call.method === "POST" && call.url.includes("/issue-relation/"));
    expect(post?.body).toContain('"relation_type":"relates_to"');
    expect(post?.body).toContain(candidate.id);
  });

  it("removes a relation through the row menu", async () => {
    const user = userEvent.setup();
    const { calls } = renderWidget({ relations: { ...emptyRelations(), blocked_by: [relatedRow()] } });
    await user.click(await screen.findByRole("button", { name: "Actions for Peer work item" }));
    await user.click(await screen.findByRole("menuitem", { name: "Remove relation" }));
    await waitFor(() => expect(notifySuccess).toHaveBeenCalledWith("Relation removed"));
    const post = calls.find((call) => call.method === "POST" && call.url.includes("/remove-relation/"));
    expect(post?.body).toContain('"relation_type":"blocked_by"');
    expect(post?.body).toContain(PEER);
  });

  it("paints the removal before the write settles and restores the row on failure", async () => {
    const user = userEvent.setup();
    const options = { relations: { ...emptyRelations(), blocked_by: [relatedRow()] }, writeStatus: 500 };
    const { calls } = renderWidget(options);
    await user.click(await screen.findByRole("button", { name: "Actions for Peer work item" }));
    await user.click(await screen.findByRole("menuitem", { name: "Remove relation" }));
    await waitFor(() => expect(notifyError).toHaveBeenCalledWith("Couldn't remove the relation", expect.anything()));
    expect(await screen.findByText("Peer work item")).toBeInTheDocument();
    expect(calls.filter((call) => call.url.includes("/remove-relation/"))).toHaveLength(1);
  });

  it("offers edit, copy, remove and delete with a confirm dialog for editors", async () => {
    const user = userEvent.setup();
    renderWidget({ relations: { ...emptyRelations(), blocked_by: [relatedRow()] } });
    await user.click(await screen.findByRole("button", { name: "Actions for Peer work item" }));
    expect(await screen.findByRole("menuitem", { name: "Copy link" })).toBeInTheDocument();
    expect(screen.getByRole("menuitem", { name: "Edit" })).toBeInTheDocument();
    expect(screen.getByRole("menuitem", { name: "Remove relation" })).toBeInTheDocument();
    expect(screen.getByRole("menuitem", { name: "Delete" })).toBeInTheDocument();
    await user.click(screen.getByRole("menuitem", { name: "Delete" }));
    const dialog = await screen.findByRole("dialog", { name: /Delete work item/i });
    expect(within(dialog).getByText(/Peer work item/)).toBeInTheDocument();
  });

  it("prefills the row property pickers from the related issue", async () => {
    renderWidget({ relations: { ...emptyRelations(), blocked_by: [relatedRow()] } });
    expect(await screen.findByRole("button", { name: "High" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Assignees/ })).toBeInTheDocument();
  });

  it("patches a row property through the inline picker", async () => {
    const user = userEvent.setup();
    const { calls } = renderWidget({ relations: { ...emptyRelations(), blocked_by: [relatedRow()] } });
    await user.click(await screen.findByRole("button", { name: "High" }));
    await user.click(await screen.findByRole("option", { name: "Urgent" }));
    await waitFor(() =>
      expect(calls.some((call) => call.method === "PATCH" && call.body.includes('"priority":"urgent"'))).toBe(true)
    );
  });

  it("opens the peek panel for a row and links to the full item", async () => {
    const user = userEvent.setup();
    renderWidget({ relations: { ...emptyRelations(), blocked_by: [relatedRow()] } });
    await user.click(await screen.findByText("Peer work item"));
    const panel = await screen.findByTestId("issue-preview");
    expect(within(panel).getByText("WEB-42")).toBeInTheDocument();
    const full = await within(panel).findByText("Open the full work item");
    expect(full).toHaveAttribute("href", `/${WS}/browse/WEB-42`);
  });

  it("opens epics in a new tab instead of the peek panel", async () => {
    const user = userEvent.setup();
    renderWidget({ relations: { ...emptyRelations(), blocked_by: [relatedRow()] }, peerIsEpic: true });
    await user.click(await screen.findByText("Peer work item"));
    await waitFor(() =>
      expect(window.open).toHaveBeenCalledWith(`/${WS}/browse/WEB-42`, "_blank", "noopener,noreferrer")
    );
    expect(screen.queryByTestId("issue-preview")).not.toBeInTheDocument();
  });

  it("shows a load failure inside the peek panel", async () => {
    const user = userEvent.setup();
    renderWidget({ relations: { ...emptyRelations(), blocked_by: [relatedRow()] }, peerStatus: 500 });
    await user.click(await screen.findByText("Peer work item"));
    const panel = await screen.findByTestId("issue-preview");
    expect(await within(panel).findByRole("alert")).toHaveTextContent("Couldn't load this work item.");
  });

  it("badges a cross-project row with its own project identifier", async () => {
    const otherProject = "323e4567-e89b-12d3-a456-4266141740aa";
    renderWidget({
      relations: { ...emptyRelations(), blocked_by: [relatedRow({ project_id: otherProject })] },
      extraProjects: [{ id: otherProject, identifier: "OTHER" }],
    });
    expect(await screen.findByText("OTHER-42")).toBeInTheDocument();
    expect(screen.queryByText("WEB-42")).not.toBeInTheDocument();
  });

  it("confirms a delete, then destroys the related work item", async () => {
    const user = userEvent.setup();
    const { calls } = renderWidget({ relations: { ...emptyRelations(), blocked_by: [relatedRow()] } });
    await user.click(await screen.findByRole("button", { name: "Actions for Peer work item" }));
    await user.click(await screen.findByRole("menuitem", { name: "Delete" }));
    const dialog = await screen.findByRole("dialog", { name: /Delete work item/i });
    await user.click(within(dialog).getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(notifySuccess).toHaveBeenCalledWith("Work item deleted"));
    expect(calls.some((call) => call.method === "DELETE" && call.url.includes(PEER))).toBe(true);
  });

  it("reports a failed destroy and closes the confirmation", async () => {
    const user = userEvent.setup();
    renderWidget({ relations: { ...emptyRelations(), blocked_by: [relatedRow()] }, writeStatus: 500 });
    await user.click(await screen.findByRole("button", { name: "Actions for Peer work item" }));
    await user.click(await screen.findByRole("menuitem", { name: "Delete" }));
    const dialog = await screen.findByRole("dialog", { name: /Delete work item/i });
    await user.click(within(dialog).getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(notifyError).toHaveBeenCalledWith("Couldn't delete the work item", expect.anything()));
    expect(screen.queryByRole("dialog", { name: /Delete work item/i })).not.toBeInTheDocument();
  });

  it("badges a row whose project is not in the project list with the parent identifier", async () => {
    const unknownProject = "323e4567-e89b-12d3-a456-4266141740bb";
    renderWidget({ relations: { ...emptyRelations(), blocked_by: [relatedRow({ project_id: unknownProject })] } });
    expect(await screen.findByText("WEB-42")).toBeInTheDocument();
  });

  it("ignores a second delete confirmation after the first resolved", async () => {
    const user = userEvent.setup();
    const { calls } = renderWidget({ relations: { ...emptyRelations(), blocked_by: [relatedRow()] } });
    await user.click(await screen.findByRole("button", { name: "Actions for Peer work item" }));
    await user.click(await screen.findByRole("menuitem", { name: "Delete" }));
    const dialog = await screen.findByRole("dialog", { name: /Delete work item/i });
    await user.click(within(dialog).getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(notifySuccess).toHaveBeenCalledWith("Work item deleted"));
    const deletes = () => calls.filter((call) => call.method === "DELETE").length;
    expect(deletes()).toBe(1);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(deletes()).toBe(1);
  });

  it("seeds the row editor from the parent identifier when the project is missing", async () => {
    const user = userEvent.setup();
    const unknownProject = "323e4567-e89b-12d3-a456-4266141740cc";
    renderWidget({ relations: { ...emptyRelations(), blocked_by: [relatedRow({ project_id: unknownProject })] } });
    await user.click(await screen.findByRole("button", { name: "Actions for Peer work item" }));
    await user.click(await screen.findByRole("menuitem", { name: "Edit" }));
    expect(await screen.findByRole("dialog", { name: /Update work item/i }, { timeout: 10_000 })).toBeInTheDocument();
  });

  it("renders no section for an editor with no relations", async () => {
    const { view } = renderWidget({ relations: emptyRelations() });
    expect(await screen.findByRole("button", { name: "Add relation" })).toBeInTheDocument();
    expect(screen.queryByRole("region", { name: "Relations" })).not.toBeInTheDocument();
    expect(screen.queryByText("No relations yet.")).not.toBeInTheDocument();
    expect(view.container.querySelector("[data-testid='relation-group-blocked_by']")).toBeNull();
  });

  it("adds the first relation from the action row while the section is empty", async () => {
    const user = userEvent.setup();
    const candidate = {
      id: "a23e4567-e89b-12d3-a456-426614174009",
      name: "Candidate one",
      sequence_id: 9,
      project__name: "Web",
      project__identifier: "WEB",
      project_id: PROJECT,
      workspace__slug: WS,
      state__name: "Todo",
      state__group: "unstarted",
      state__color: "#000",
      start_date: null,
    };
    const { calls } = renderWidget({ relations: emptyRelations(), candidates: [candidate] });
    expect(screen.queryByRole("region", { name: "Relations" })).not.toBeInTheDocument();
    await user.click(await screen.findByRole("button", { name: "Add relation" }));
    await user.click(await screen.findByRole("menuitem", { name: "Blocked by" }));
    await user.click(await screen.findByRole("option", { name: /Candidate one/ }));
    await user.click(screen.getByRole("button", { name: "Add selected work items" }));
    await waitFor(() => expect(notifySuccess).toHaveBeenCalledWith("Relations added"));
    expect(calls.find((call) => call.method === "POST" && call.url.includes("/issue-relation/"))?.body).toContain(
      '"relation_type":"blocked_by"'
    );
  });

  it("opens the shared work-item form from a row's Edit entry", async () => {
    const user = userEvent.setup();
    renderWidget({ relations: { ...emptyRelations(), blocked_by: [relatedRow()] } });
    await user.click(await screen.findByRole("button", { name: "Actions for Peer work item" }));
    await user.click(await screen.findByRole("menuitem", { name: "Edit" }));
    const dialog = await screen.findByRole("dialog", { name: /Update work item/i }, { timeout: 10_000 });
    expect(within(dialog).getByDisplayValue("Peer work item")).toBeInTheDocument();
  });

  it("edits an epic through the edition's own dialog, not the work-item form (ISS-232)", async () => {
    edition.flags[EPICS_FLAG] = true;
    const user = userEvent.setup();
    renderWidget({ relations: { ...emptyRelations(), blocked_by: [relatedRow()] }, peerIsEpic: true });
    await user.click(await screen.findByRole("button", { name: "Actions for Peer work item" }));
    await user.click(await screen.findByRole("menuitem", { name: "Edit" }));
    const dialog = await screen.findByRole("dialog", { name: "Edit epic" }, { timeout: 10_000 });
    expect(within(dialog).getByLabelText("Epic name")).toHaveValue("Peer work item");
    expect(screen.queryByRole("dialog", { name: /Update work item/i })).not.toBeInTheDocument();
  });

  it("closes the epic dialog from its own dismissals", async () => {
    edition.flags[EPICS_FLAG] = true;
    const user = userEvent.setup();
    renderWidget({ relations: { ...emptyRelations(), blocked_by: [relatedRow()] }, peerIsEpic: true });
    await user.click(await screen.findByRole("button", { name: "Actions for Peer work item" }));
    await user.click(await screen.findByRole("menuitem", { name: "Edit" }));
    const dialog = await screen.findByRole("dialog", { name: "Edit epic" }, { timeout: 10_000 });
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Edit epic" })).not.toBeInTheDocument());
  });

  it("creates an epic from the action row and posts it to the epics collection (ISS-232)", async () => {
    edition.flags[EPICS_FLAG] = true;
    const user = userEvent.setup();
    const { calls } = renderWidget({ relations: emptyRelations() });
    expect(screen.queryByRole("button", { name: "Create epic" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Create epic" }));
    const dialog = await screen.findByRole("dialog", { name: "Create epic" }, { timeout: 10_000 });
    await user.type(within(dialog).getByLabelText("Epic name"), "Big rock");
    await user.click(within(dialog).getByRole("button", { name: "Create epic" }));
    await waitFor(() =>
      expect(calls.some((call) => call.method === "POST" && call.url.includes(`/projects/${PROJECT}/epics/`))).toBe(
        true
      )
    );
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Create epic" })).not.toBeInTheDocument());
    // The relations read refreshes so the new epic can be related at once.
    await waitFor(() =>
      expect(calls.filter((call) => call.method === "GET" && call.url.includes("/issue-relation/")).length).toBe(2)
    );
  });

  it("refuses a blank epic name without writing, and closes on cancel", async () => {
    edition.flags[EPICS_FLAG] = true;
    const user = userEvent.setup();
    const { calls } = renderWidget({ relations: emptyRelations() });
    await user.click(screen.getByRole("button", { name: "Create epic" }));
    const dialog = await screen.findByRole("dialog", { name: "Create epic" }, { timeout: 10_000 });
    await user.click(within(dialog).getByRole("button", { name: "Create epic" }));
    expect(await within(dialog).findByText("Give the epic a name.")).toBeInTheDocument();
    expect(calls.filter((call) => call.method !== "GET")).toEqual([]);
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Create epic" })).not.toBeInTheDocument());
    expect(calls.filter((call) => call.method !== "GET")).toEqual([]);
  });

  it("falls back to the work-item form for an epic in the community build", async () => {
    const user = userEvent.setup();
    renderWidget({ relations: { ...emptyRelations(), blocked_by: [relatedRow()] }, peerIsEpic: true });
    await user.click(await screen.findByRole("button", { name: "Actions for Peer work item" }));
    await user.click(await screen.findByRole("menuitem", { name: "Edit" }));
    const dialog = await screen.findByRole("dialog", { name: /Update work item/i }, { timeout: 10_000 });
    expect(within(dialog).getByDisplayValue("Peer work item")).toBeInTheDocument();
  });

  it("destroys an epic through the epic collection", async () => {
    const user = userEvent.setup();
    const { calls } = renderWidget({
      relations: { ...emptyRelations(), blocked_by: [relatedRow()] },
      peerIsEpic: true,
    });
    await user.click(await screen.findByRole("button", { name: "Actions for Peer work item" }));
    await user.click(await screen.findByRole("menuitem", { name: "Delete" }));
    const dialog = await screen.findByRole("dialog", { name: /Delete work item/i });
    await user.click(within(dialog).getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(notifySuccess).toHaveBeenCalledWith("Work item deleted"));
    const unrelate = calls.find((call) => call.url.includes("/remove-relation/"));
    expect(unrelate?.body).toContain('"related_issue":"' + PEER + '"');
    expect(unrelate?.body).toContain('"relation_type":"blocked_by"');
    const destroy = calls.find((call) => call.method === "DELETE");
    expect(destroy?.url).toContain(`/epics/${PEER}/`);
    expect(destroy?.url).not.toContain(`/issues/${PEER}/`);
    expect(calls.indexOf(unrelate!)).toBeLessThan(calls.indexOf(destroy!));
  });

  it("keeps the relation when the detach before a delete fails", async () => {
    const user = userEvent.setup();
    const { calls } = renderWidget({
      relations: { ...emptyRelations(), relates_to: [relatedRow()] },
      writeStatus: 500,
    });
    await user.click(await screen.findByRole("button", { name: "Actions for Peer work item" }));
    await user.click(await screen.findByRole("menuitem", { name: "Delete" }));
    const dialog = await screen.findByRole("dialog", { name: /Delete work item/i });
    await user.click(within(dialog).getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(notifyError).toHaveBeenCalledWith("Couldn't delete the work item", expect.anything()));
    expect(calls.some((call) => call.method === "DELETE")).toBe(false);
    expect(calls.some((call) => call.url.includes("/remove-relation/"))).toBe(true);
  });

  it("reports a failed add and keeps the dialog open", async () => {
    const user = userEvent.setup();
    renderWidget({
      relations: emptyRelations(),
      candidates: [
        {
          id: "a23e4567-e89b-12d3-a456-426614174009",
          name: "Candidate one",
          sequence_id: 9,
          project__name: "Web",
          project__identifier: "WEB",
          project_id: PROJECT,
          workspace__slug: WS,
          state__name: "Todo",
          state__group: "unstarted",
          state__color: "#000",
          start_date: null,
        },
      ],
      writeStatus: 500,
    });
    await user.click(await screen.findByRole("button", { name: "Add relation" }));
    await user.click(await screen.findByRole("menuitem", { name: "Relates to" }));
    await user.click(await screen.findByRole("option", { name: /Candidate one/ }));
    await user.click(screen.getByRole("button", { name: "Add selected work items" }));
    await waitFor(() => expect(notifyError).toHaveBeenCalledWith("Couldn't add the relations", expect.anything()));
    expect(screen.getByRole("dialog", { name: /Add relates to/i })).toBeInTheDocument();
  });

  it("closes the add-relation dialog from the action row's entry and forgets the kind", async () => {
    const user = userEvent.setup();
    renderWidget({ relations: emptyRelations(), candidates: [] });
    await user.click(await screen.findByRole("button", { name: "Add relation" }));
    await user.click(await screen.findByRole("menuitem", { name: "Duplicate of" }));
    expect(await screen.findByRole("dialog", { name: /Add duplicate of/i })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog", { name: /Add duplicate of/i })).not.toBeInTheDocument());
    await user.click(screen.getByRole("button", { name: "Add relation" }));
    expect(await screen.findByRole("menuitem", { name: "Relates to" })).toBeInTheDocument();
  });

  it("cancels the delete confirmation without touching the related item", async () => {
    const user = userEvent.setup();
    const { calls } = renderWidget({ relations: { ...emptyRelations(), blocked_by: [relatedRow()] } });
    await user.click(await screen.findByRole("button", { name: "Actions for Peer work item" }));
    await user.click(await screen.findByRole("menuitem", { name: "Delete" }));
    const dialog = await screen.findByRole("dialog", { name: /Delete work item/i });
    await user.click(within(dialog).getByRole("button", { name: "Close dialog" }));
    await waitFor(() => expect(screen.queryByRole("dialog", { name: /Delete work item/i })).not.toBeInTheDocument());
    expect(calls.some((call) => call.method === "DELETE")).toBe(false);
    expect(calls.some((call) => call.url.includes("/remove-relation/"))).toBe(false);
    expect(screen.getByText("Peer work item")).toBeInTheDocument();
  });

  it("closes the peek panel from its close control and its full-item link", async () => {
    const user = userEvent.setup();
    renderWidget({ relations: { ...emptyRelations(), blocked_by: [relatedRow()] } });
    await user.click(await screen.findByText("Peer work item"));
    let panel = await screen.findByTestId("issue-preview");
    await user.click(within(panel).getByRole("button", { name: "Close preview" }));
    await waitFor(() => expect(screen.queryByTestId("issue-preview")).not.toBeInTheDocument());

    await user.click(screen.getByText("Peer work item"));
    panel = await screen.findByTestId("issue-preview");
    await user.click(await within(panel).findByText("Open the full work item"));
    await waitFor(() => expect(screen.queryByTestId("issue-preview")).not.toBeInTheDocument());
  });

  it("closes the row editor when the update modal reports it closed", async () => {
    const user = userEvent.setup();
    renderWidget({ relations: { ...emptyRelations(), blocked_by: [relatedRow()] } });
    await user.click(await screen.findByRole("button", { name: "Actions for Peer work item" }));
    await user.click(await screen.findByRole("menuitem", { name: "Edit" }));
    const dialog = await screen.findByRole("dialog", { name: /Update work item/i }, { timeout: 10_000 });
    await user.click(within(dialog).getByRole("button", { name: "Close dialog" }));
    await waitFor(() => expect(screen.queryByRole("dialog", { name: /Update work item/i })).not.toBeInTheDocument(), {
      timeout: 10_000,
    });
  });

  it("refreshes the activity feed after removing a relation", async () => {
    const user = userEvent.setup();
    const { calls, queryClient } = renderWidget({ relations: { ...emptyRelations(), blocked_by: [relatedRow()] } });
    const activityKey = issueKeys.activity(WS, PROJECT, ISSUE);
    await queryClient.setQueryData(activityKey, [{ id: "seed" }]);
    const stale = queryClient.getQueryState(activityKey);
    await user.click(await screen.findByRole("button", { name: "Actions for Peer work item" }));
    await user.click(await screen.findByRole("menuitem", { name: "Remove relation" }));
    await waitFor(() => expect(queryClient.getQueryState(activityKey)).not.toBe(stale));
    expect(calls.some((call) => call.url.includes("/remove-relation/"))).toBe(true);
  });

  it("keeps only the copy entry in a guest's row menu", async () => {
    const user = userEvent.setup();
    renderWidget({ relations: { ...emptyRelations(), blocked_by: [relatedRow()] } }, false);
    expect(await screen.findByText("Peer work item")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Add relation" })).toBeDisabled();
    await user.click(screen.getByRole("button", { name: "Actions for Peer work item" }));
    expect(await screen.findByRole("menuitem", { name: "Copy link" })).toBeInTheDocument();
    expect(screen.queryByRole("menuitem", { name: "Remove relation" })).not.toBeInTheDocument();
    expect(screen.queryByRole("menuitem", { name: "Delete" })).not.toBeInTheDocument();
  });

  it("renders no section for a guest with no relations", async () => {
    renderWidget({}, false);
    expect(await screen.findByRole("button", { name: "Add relation" })).toBeDisabled();
    expect(screen.queryByRole("region", { name: "Relations" })).not.toBeInTheDocument();
  });

  it("hides the group's rows when the inner header is collapsed", async () => {
    const user = userEvent.setup();
    renderWidget({ relations: { ...emptyRelations(), blocked_by: [relatedRow()] } });
    expect(await screen.findByText("Peer work item")).toBeInTheDocument();
    const header = screen.getByRole("button", { name: /Blocked by/ });
    expect(header).toHaveAttribute("aria-expanded", "true");
    await user.click(header);
    expect(header).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByText("Peer work item")).not.toBeInTheDocument();
    await user.click(header);
    expect(await screen.findByText("Peer work item")).toBeInTheDocument();
  });

  it("toggles the section disclosure and remembers it", async () => {
    const user = userEvent.setup();
    const { view } = renderWidget({
      relations: {
        ...emptyRelations(),
        blocked_by: [relatedRow()],
        blocking: [relatedRow({ id: "b23e4567-e89b-12d3-a456-42661417400a", name: "Blocking item" })],
      },
    });
    expect(await screen.findByText("Peer work item")).toBeInTheDocument();
    expect(screen.getByText("Blocking item")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /Relations/ }));
    expect(screen.queryByText("Peer work item")).not.toBeInTheDocument();
    expect(window.localStorage.getItem("opendash:issue-widget-open:Relations")).toBe("false");
    view.unmount();
  });
});
