// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { IssueComment, TransportInit } from "@open-dash/api-client";
import * as React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("../../../shared/shell/index.js", () => ({
  notifyError: vi.fn(),
  notifyInfo: vi.fn(),
  notifySuccess: vi.fn(),
}));

vi.mock("../../../shared/editor/RichTextEditor.js", async (importOriginal) => {
  const original = await importOriginal<typeof import("../../../shared/editor/RichTextEditor.js")>();
  // The composer has its own suite; here a plain textarea keeps the
  // thread tests off the lazy Tiptap chunk.
  function FakeEditor({
    initialHtml,
    onChange,
    label,
  }: {
    initialHtml: string;
    onChange: (html: string) => void;
    label: string;
  }) {
    return (
      <textarea
        aria-label={label}
        defaultValue={initialHtml.replace(/<[^>]*>/g, "").trim()}
        onChange={(event) => onChange(`<p>${event.target.value}</p>`)}
      />
    );
  }
  return { ...original, RichTextEditor: FakeEditor, CommentRichTextEditor: FakeEditor };
});

const session = vi.hoisted(() => ({
  viewer: { data: { id: "523e4567-e89b-12d3-a456-426614174004" } } as { data?: { id: string } | undefined },
}));

vi.mock("../../../core/session/index.js", async (importOriginal) => {
  const original = await importOriginal<typeof import("../../../core/session/index.js")>();
  return { ...original, useMe: () => session.viewer };
});

import { createAppClient, resetAppClient } from "../../../core/api/client.js";
import { edition } from "../../../core/edition/index.js";
import { platform } from "../../../core/platform/index.js";
import { RUN_QUEUED_TITLE } from "../../runners/index.js";
import { notifyError, notifyInfo, notifySuccess } from "../../../shared/shell/index.js";
import { WORKLOG_FLAG } from "../detail/widgets/worklog/worklog.js";
import { COMMENT_LINK_COPIED_TITLE, COMMENT_LINK_COPY_FAILED_TITLE, COMMENT_REMOVED_TITLE } from "./api.js";
import { CommentThread, commentIdFromHash, commentLinkFor } from "./CommentThread.js";

const ISSUE = "223e4567-e89b-12d3-a456-426614174001";
const PROJECT = "323e4567-e89b-12d3-a456-426614174002";
const ADA = "523e4567-e89b-12d3-a456-426614174004";
const COMMENT = "823e4567-e89b-12d3-a456-426614174008";

function comment(overrides: Partial<IssueComment> = {}): IssueComment {
  return {
    id: COMMENT,
    issue: ISSUE,
    project: PROJECT,
    workspace: "423e4567-e89b-12d3-a456-426614174003",
    actor: ADA,
    actor_detail: {
      id: ADA,
      first_name: "Ada",
      last_name: "L",
      avatar: "",
      avatar_url: null,
      display_name: "Ada L",
      is_bot: false,
    },
    comment_html: "<p>Thread words</p>",
    comment_stripped: "Thread words",
    comment_json: {},
    attachments: [],
    labels: [],
    access: "INTERNAL",
    edited_at: null,
    comment_reactions: [],
    speaker_type: "human",
    speaker_label: "",
    speaker_agent_run_id: null,
    parent: null,
    external_source: null,
    external_id: null,
    is_synced: false,
    description: null,
    created_at: "2026-10-16T22:00:00Z",
    updated_at: "2026-10-16T22:00:00Z",
    created_by: ADA,
    updated_by: null,
    deleted_at: null,
    ...overrides,
  };
}

interface Recorded {
  method: string;
  url: string;
  body: string;
}

function stubTransport(handler: (call: Recorded) => { status: number; body: unknown }) {
  const calls: Recorded[] = [];
  createAppClient("https://api.test", async (url: string, init: TransportInit) => {
    const call = { method: init.method, url, body: init.body ?? "" };
    calls.push(call);
    if (url.endsWith("/auth/get-csrf-token/")) {
      return { status: 200, url, headers: { get: () => null }, text: async () => JSON.stringify({ csrf_token: "x" }) };
    }
    // The thread now shares its endpoint family with the activity feed
    // and the reaction clusters; those reads answer empty unless a test
    // cares about them.
    const answer =
      url.includes("activity_type=issue-property") || url.includes("/reactions/")
        ? { status: 200, body: [] }
        : handler(call);
    return {
      status: answer.status,
      url,
      headers: { get: () => null },
      text: async () => (answer.body === "" ? "" : JSON.stringify(answer.body)),
    };
  });
  return calls;
}

function renderThread(props: Partial<React.ComponentProps<typeof CommentThread>> = {}) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  render(
    <QueryClientProvider client={queryClient}>
      <CommentThread
        workspaceSlug="acme"
        projectId={PROJECT}
        issueId={ISSUE}
        archived={false}
        published={false}
        {...props}
      />
    </QueryClientProvider>
  );
}

function stubClipboard(write: () => Promise<void>) {
  const writeText = vi.fn(write);
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  return writeText;
}

beforeEach(() => {
  vi.mocked(notifyError).mockClear();
  vi.mocked(notifySuccess).mockClear();
  window.history.replaceState({}, "", "/acme/projects/p/issues/i");
  Element.prototype.scrollIntoView = vi.fn();
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  delete (Element.prototype as { scrollIntoView?: unknown }).scrollIntoView;
  resetAppClient();
  delete (navigator as { clipboard?: unknown }).clipboard;
});

describe("comment deep links", () => {
  it("pulls a comment id out of a hash and ignores other hashes", () => {
    expect(commentIdFromHash("#comment-abc")).toBe("abc");
    expect(commentIdFromHash("#comment-  abc  ")).toBe("abc");
    expect(commentIdFromHash("#comment-")).toBeNull();
    expect(commentIdFromHash("#issue-comment-1")).toBeNull();
    expect(commentIdFromHash("")).toBeNull();
  });

  it("builds a relative link from the page address without its current hash", () => {
    // The old app copies a relative link with a slash before the hash
    // (parity/specs/comments.md §5.2, CMT-007); the helper stays relative
    // and the copy handler resolves it through the shared seam, so the
    // clipboard carries the absolute address (PIDESKAPP-235).
    expect(
      commentLinkFor(
        { href: "https://p.test/acme/issues/i#comment-old", hash: "#comment-old", pathname: "/acme/issues/i" },
        "new"
      )
    ).toBe("/acme/issues/i/#comment-new");
    expect(commentLinkFor({ href: "https://p.test/a", hash: "", pathname: "/a" }, "x")).toBe("/a/#comment-x");
    expect(commentLinkFor({ href: "https://p.test/a/", hash: "", pathname: "/a/" }, "x")).toBe("/a/#comment-x");
  });
});

// The lazy Tiptap chunk loads once per worker; under the full suite
// that import can outlast the default per-test timeout.
describe("CommentThread", () => {
  it("shows the composer, heading and cards once the history arrives", async () => {
    stubTransport(() => ({ status: 200, body: [comment()] }));
    renderThread();
    expect(screen.getByRole("heading", { name: "Activity" })).toBeInTheDocument();
    expect(await screen.findByText("Thread words", undefined, { timeout: 5000 })).toBeInTheDocument();
    expect(screen.getByRole("group", { name: "Add comment" })).toBeInTheDocument();
    expect(screen.queryByRole("radiogroup", { name: "Comment visibility" })).not.toBeInTheDocument();
  }, 20000);

  it("shows skeleton rows while the history is loading", async () => {
    let answer: ((value: { status: number; body: unknown }) => void) | undefined;
    createAppClient("https://api.test", async (url: string) => {
      if (url.endsWith("/auth/get-csrf-token/")) {
        return {
          status: 200,
          url,
          headers: { get: () => null },
          text: async () => JSON.stringify({ csrf_token: "x" }),
        };
      }
      // Only the comment history is held open; the feed's other reads
      // answer at once so the skeleton belongs to one source.
      if (!url.includes("activity_type=issue-comment")) {
        return { status: 200, url, headers: { get: () => null }, text: async () => "[]" };
      }
      const result = await new Promise<{ status: number; body: unknown }>((resolve) => {
        answer = resolve;
      });
      return {
        status: result.status,
        url,
        headers: { get: () => null },
        text: async () => JSON.stringify(result.body),
      };
    });
    renderThread();
    expect(document.querySelector('[aria-busy="true"]')).not.toBeNull();
    (answer as ((value: { status: number; body: unknown }) => void) | undefined)?.({ status: 200, body: [] });
    await waitFor(() => expect(document.querySelector('[aria-busy="true"]')).toBeNull());
  });

  it("shows the read failure copy when the history is refused", async () => {
    stubTransport(() => ({ status: 500, body: { error: "boom" } }));
    renderThread();
    expect(await screen.findByText("Couldn't load the activity.")).toBeInTheDocument();
  });

  it("keeps cards but drops the composer and menus on an archived issue", async () => {
    stubTransport(() => ({ status: 200, body: [comment()] }));
    renderThread({ archived: true });
    expect(await screen.findByText("Thread words", undefined, { timeout: 5000 })).toBeInTheDocument();
    expect(screen.queryByRole("group", { name: "Add comment" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Comment actions" })).not.toBeInTheDocument();
  });

  it("shows the access switch and marks on a published project", async () => {
    stubTransport(() => ({ status: 200, body: [comment()] }));
    renderThread({ published: true });
    expect(screen.getByRole("radiogroup", { name: "Comment visibility" })).toBeInTheDocument();
    expect(await screen.findByLabelText("Private comment", undefined, { timeout: 5000 })).toBeInTheDocument();
  });

  it("falls back to the signed-in viewer when no override is passed", async () => {
    stubTransport(() => ({ status: 200, body: [comment()] }));
    renderThread();
    await screen.findByText("Thread words", undefined, { timeout: 5000 });
    expect(await screen.findByRole("button", { name: "Comment actions" }, { timeout: 5000 })).toBeInTheDocument();
  }, 20000);

  it("falls back to a guest when the session has no user yet", async () => {
    session.viewer = { data: undefined };
    try {
      stubTransport(() => ({ status: 200, body: [comment()] }));
      renderThread();
      await screen.findByText("Thread words", undefined, { timeout: 5000 });
      fireEvent.click(await screen.findByRole("button", { name: "Comment actions" }, { timeout: 5000 }));
      const menu = await screen.findByRole("menu", undefined, { timeout: 5000 });
      expect(within(menu).queryByRole("menuitem", { name: "Edit" })).not.toBeInTheDocument();
      expect(within(menu).queryByRole("menuitem", { name: "Delete" })).not.toBeInTheDocument();
    } finally {
      session.viewer = { data: { id: "523e4567-e89b-12d3-a456-426614174004" } };
    }
  }, 20000);

  it("copies the absolute shareable address for a comment", async () => {
    // Through the shared seam (DESK-019, PIDESKAPP-235): the handler hands
    // the seam the relative deep link and the clipboard carries the
    // platform's absolute address, never the relative string.
    const writeText = stubClipboard(async () => undefined);
    const shareableUrl = vi.spyOn(platform, "shareableUrl");
    try {
      stubTransport(() => ({ status: 200, body: [comment()] }));
      renderThread();
      await screen.findByText("Thread words", undefined, { timeout: 5000 });
      await screen.findByRole("button", { name: "Comment actions" }, { timeout: 5000 });
      fireEvent.click(screen.getByRole("button", { name: "Comment actions" }));
      const menu = await screen.findByRole("menu", undefined, { timeout: 5000 });
      await act(async () => {
        fireEvent.click(within(menu).getByRole("menuitem", { name: "Copy link" }));
      });
      await waitFor(() => expect(writeText).toHaveBeenCalledTimes(1));
      const relative = `/acme/projects/p/issues/i/#comment-${COMMENT}`;
      expect(shareableUrl).toHaveBeenCalledWith(relative);
      expect(writeText).toHaveBeenCalledWith(new URL(relative, window.location.origin).toString());
      expect(notifySuccess).toHaveBeenCalledWith(COMMENT_LINK_COPIED_TITLE);
    } finally {
      shareableUrl.mockRestore();
    }
  }, 20000);

  it("copies the hosted absolute URL when the platform resolves one", async () => {
    // Desktop parity (PIDESKAPP-235): whatever the seam resolves — the
    // hosted app origin, never tauri:// — is exactly what gets written.
    const hosted = `https://hosted.test/acme/browse/WEB-1/#comment-${COMMENT}`;
    const writeText = stubClipboard(async () => undefined);
    const shareableUrl = vi.spyOn(platform, "shareableUrl").mockReturnValue(hosted);
    try {
      stubTransport(() => ({ status: 200, body: [comment()] }));
      renderThread();
      await screen.findByText("Thread words", undefined, { timeout: 5000 });
      await screen.findByRole("button", { name: "Comment actions" }, { timeout: 5000 });
      fireEvent.click(screen.getByRole("button", { name: "Comment actions" }));
      const menu = await screen.findByRole("menu", undefined, { timeout: 5000 });
      await act(async () => {
        fireEvent.click(within(menu).getByRole("menuitem", { name: "Copy link" }));
      });
      await waitFor(() => expect(writeText).toHaveBeenCalledTimes(1));
      // Exact match: an absolute hosted address with no bundle origin.
      expect(writeText).toHaveBeenCalledWith(hosted);
      expect(notifySuccess).toHaveBeenCalledWith(COMMENT_LINK_COPIED_TITLE);
    } finally {
      shareableUrl.mockRestore();
    }
  }, 20000);

  it("reports a missing hosted origin instead of copying", async () => {
    // Desktop without a hosted origin configured (DESK-019): the refusal
    // surfaces as the failure toast and nothing reaches the clipboard.
    const writeText = stubClipboard(async () => undefined);
    const shareableUrl = vi.spyOn(platform, "shareableUrl").mockImplementation(() => {
      throw new Error("A hosted web origin is required to create a shareable link.");
    });
    try {
      stubTransport(() => ({ status: 200, body: [comment()] }));
      renderThread();
      await screen.findByText("Thread words", undefined, { timeout: 5000 });
      await screen.findByRole("button", { name: "Comment actions" }, { timeout: 5000 });
      fireEvent.click(screen.getByRole("button", { name: "Comment actions" }));
      const menu = await screen.findByRole("menu", undefined, { timeout: 5000 });
      await act(async () => {
        fireEvent.click(within(menu).getByRole("menuitem", { name: "Copy link" }));
      });
      await waitFor(() =>
        expect(notifyError).toHaveBeenCalledWith(
          COMMENT_LINK_COPY_FAILED_TITLE,
          "A hosted web origin is required to create a shareable link."
        )
      );
      expect(writeText).not.toHaveBeenCalled();
    } finally {
      shareableUrl.mockRestore();
    }
  }, 20000);

  it("notices a clipboard refusal", async () => {
    stubClipboard(async () => Promise.reject(new Error("Denied")));
    stubTransport(() => ({ status: 200, body: [comment()] }));
    renderThread();
    await screen.findByText("Thread words", undefined, { timeout: 5000 });
    await screen.findByRole("button", { name: "Comment actions" }, { timeout: 5000 });
    fireEvent.click(screen.getByRole("button", { name: "Comment actions" }));
    const menu = await screen.findByRole("menu", undefined, { timeout: 5000 });
    await act(async () => {
      fireEvent.click(within(menu).getByRole("menuitem", { name: "Copy link" }));
    });
    await waitFor(() => expect(notifyError).toHaveBeenCalledWith(COMMENT_LINK_COPY_FAILED_TITLE, "Denied"));
  }, 20000);

  it("omits the link entry for intake items", async () => {
    stubTransport(() => ({ status: 200, body: [comment()] }));
    renderThread({ isIntake: true });
    await screen.findByText("Thread words", undefined, { timeout: 5000 });
    await screen.findByRole("button", { name: "Comment actions" }, { timeout: 5000 });
    fireEvent.click(screen.getByRole("button", { name: "Comment actions" }));
    const menu = await screen.findByRole("menu", undefined, { timeout: 5000 });
    expect(
      within(menu)
        .getAllByRole("menuitem")
        .map((item) => item.textContent)
    ).not.toContain("Copy link");
  }, 20000);

  it("scrolls to a comment named in the address and clears the highlight", async () => {
    window.history.replaceState({}, "", `/acme/projects/p/issues/i#comment-${COMMENT}`);
    stubTransport(() => ({ status: 200, body: [comment()] }));
    renderThread();
    const card = await screen.findByText("Thread words", undefined, { timeout: 5000 });
    // The article sits in the rail row's content cell, so the highlight
    // frame is three levels above it.
    const frame = card.closest("article")?.parentElement?.parentElement?.parentElement as HTMLElement;
    await waitFor(() => expect(frame.className).toContain("ring-1"));
    expect(Element.prototype.scrollIntoView).toHaveBeenCalled();
    await new Promise((resolve) => setTimeout(resolve, 8100));
    await waitFor(() => expect(frame.className).not.toContain("ring-1"));
  }, 15000);

  it("follows a hash change to another comment", async () => {
    const second = comment({ id: "923e4567-e89b-12d3-a456-426614174009", comment_html: "<p>Second words</p>" });
    stubTransport(() => ({ status: 200, body: [comment(), second] }));
    renderThread();
    await screen.findByText("Second words", undefined, { timeout: 5000 });
    act(() => {
      window.history.replaceState({}, "", `/acme/projects/p/issues/i#comment-${second.id}`);
      window.dispatchEvent(new HashChangeEvent("hashchange"));
    });
    const frame = screen.getByText("Second words").closest("article")?.parentElement?.parentElement
      ?.parentElement as HTMLElement;
    await waitFor(() => expect(frame.className).toContain("ring-1"));
  });

  it("deletes from the card menu without asking", async () => {
    const calls = stubTransport((call) =>
      call.method === "DELETE" ? { status: 204, body: "" } : { status: 200, body: [comment()] }
    );
    renderThread();
    await screen.findByText("Thread words", undefined, { timeout: 5000 });
    await screen.findByRole("button", { name: "Comment actions" }, { timeout: 5000 });
    fireEvent.click(screen.getByRole("button", { name: "Comment actions" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Delete" }, { timeout: 5000 }));
    await waitFor(() => expect(calls.some((call) => call.method === "DELETE")).toBe(true));
    await waitFor(() => expect(notifySuccess).toHaveBeenCalledWith(COMMENT_REMOVED_TITLE));
  });

  it("saves an edited body through the comment endpoint", async () => {
    let revised = false;
    const calls = stubTransport((call) => {
      if (call.method === "PATCH") {
        revised = true;
        return { status: 200, body: comment({ comment_html: "<p>Revised</p>", edited_at: "2026-10-18T10:00:00Z" }) };
      }
      return {
        status: 200,
        body: [revised ? comment({ comment_html: "<p>Revised</p>", edited_at: "2026-10-18T10:00:00Z" }) : comment()],
      };
    });
    const user = userEvent.setup();
    renderThread();
    await screen.findByText("Thread words", undefined, { timeout: 5000 });
    await screen.findByRole("button", { name: "Comment actions" }, { timeout: 5000 });
    fireEvent.click(screen.getByRole("button", { name: "Comment actions" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Edit" }, { timeout: 5000 }));
    const editable = (await screen.findByLabelText("Edit comment", undefined, {
      timeout: 5000,
    })) as HTMLTextAreaElement;
    editable.focus();
    editable.setSelectionRange(editable.value.length, editable.value.length);
    await user.keyboard(" more");
    await waitFor(() => expect(editable.value).toMatch(/more/), { timeout: 5000 });
    await user.click(screen.getByRole("button", { name: "Save comment" }));
    await waitFor(() => expect(calls.some((call) => call.method === "PATCH")).toBe(true));
    const patch = calls.find((call) => call.method === "PATCH");
    expect(patch?.url).toContain(`/comments/${COMMENT}/`);
    expect(JSON.parse(patch?.body ?? "{}").comment_html).toContain("more");
    expect(await screen.findByText("Revised", undefined, { timeout: 5000 })).toBeInTheDocument();
  });

  it("sends the second draft after edit, cancel, edit and shows no marker until it lands (ISS-198)", async () => {
    let release: ((value: { status: number; body: unknown }) => void) | undefined;
    let revised = false;
    const calls: Recorded[] = [];
    createAppClient("https://api.test", async (url: string, init: TransportInit) => {
      const call = { method: init.method, url, body: init.body ?? "" };
      calls.push(call);
      if (url.endsWith("/auth/get-csrf-token/")) {
        return {
          status: 200,
          url,
          headers: { get: () => null },
          text: async () => JSON.stringify({ csrf_token: "x" }),
        };
      }
      if (init.method === "PATCH") {
        // Hold the write open so the test can read the card while it is out.
        const answer = await new Promise<{ status: number; body: unknown }>((resolve) => {
          release = resolve;
        });
        return {
          status: answer.status,
          url,
          headers: { get: () => null },
          text: async () => JSON.stringify(answer.body),
        };
      }
      if (url.includes("activity_type=issue-property") || url.includes("/reactions/")) {
        return { status: 200, url, headers: { get: () => null }, text: async () => "[]" };
      }
      const rows = revised
        ? [comment({ comment_html: "<p>Second draft</p>", edited_at: "2026-10-18T10:00:00Z" })]
        : [comment()];
      return { status: 200, url, headers: { get: () => null }, text: async () => JSON.stringify(rows) };
    });

    const user = userEvent.setup();
    renderThread();
    await screen.findByText("Thread words", undefined, { timeout: 5000 });

    // First edit, discarded: no write at all.
    fireEvent.click(screen.getByRole("button", { name: "Comment actions" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Edit" }, { timeout: 5000 }));
    await screen.findByLabelText("Edit comment", undefined, { timeout: 5000 });
    fireEvent.click(screen.getByRole("button", { name: "Cancel editing" }));
    expect(calls.some((call) => call.method === "PATCH")).toBe(false);

    // Second edit, saved: only that draft is written.
    fireEvent.click(screen.getByRole("button", { name: "Comment actions" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Edit" }, { timeout: 5000 }));
    const editable = (await screen.findByLabelText("Edit comment", undefined, {
      timeout: 5000,
    })) as HTMLTextAreaElement;
    editable.focus();
    editable.setSelectionRange(0, editable.value.length);
    await user.keyboard("Second draft");
    await waitFor(() => expect(editable.value).toBe("Second draft"), { timeout: 5000 });
    await user.click(screen.getByRole("button", { name: "Save comment" }));

    await waitFor(() => expect(calls.some((call) => call.method === "PATCH")).toBe(true));
    const patches = calls.filter((call) => call.method === "PATCH");
    expect(patches).toHaveLength(1);
    expect(patches[0]?.url).toContain(`/comments/${COMMENT}/`);
    expect(JSON.parse(patches[0]?.body ?? "{}")).toEqual({ comment_html: "<p>Second draft</p>" });

    // While the write is out, the card still shows the stored body and no
    // edited marker, so it never claims a save the server has not stored.
    expect(screen.queryByText(/Second draft/)).toBeNull();
    expect(screen.queryByText(/\(edited\)/)).toBeNull();

    revised = true;
    (release as ((value: { status: number; body: unknown }) => void) | undefined)?.({
      status: 200,
      body: comment({ comment_html: "<p>Second draft</p>", edited_at: "2026-10-18T10:00:00Z" }),
    });
    expect(await screen.findByText("Second draft", undefined, { timeout: 5000 })).toBeInTheDocument();
    expect(await screen.findByText(/edited/, undefined, { timeout: 5000 })).toBeInTheDocument();
  });

  it("flips the access specifier from the menu", async () => {
    const calls = stubTransport((call) =>
      call.method === "PATCH"
        ? { status: 200, body: comment({ access: "EXTERNAL" }) }
        : { status: 200, body: [comment()] }
    );
    renderThread({ published: true });
    await screen.findByText("Thread words", undefined, { timeout: 5000 });
    await screen.findByRole("button", { name: "Comment actions" }, { timeout: 5000 });
    fireEvent.click(screen.getByRole("button", { name: "Comment actions" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Switch to public comment" }, { timeout: 5000 }));
    await waitFor(() => expect(calls.some((call) => call.method === "PATCH")).toBe(true));
    expect(JSON.parse(calls.find((call) => call.method === "PATCH")?.body ?? "{}")).toEqual({ access: "EXTERNAL" });
  });

  it("folds a comment through its labels", async () => {
    const calls = stubTransport((call) =>
      call.method === "PATCH"
        ? { status: 200, body: comment({ labels: ["fold"] }) }
        : { status: 200, body: [comment()] }
    );
    renderThread();
    await screen.findByText("Thread words", undefined, { timeout: 5000 });
    await screen.findByRole("button", { name: "Comment actions" }, { timeout: 5000 });
    fireEvent.click(screen.getByRole("button", { name: "Comment actions" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Fold comment" }, { timeout: 5000 }));
    await waitFor(() => expect(calls.some((call) => call.method === "PATCH")).toBe(true));
    expect(JSON.parse(calls.find((call) => call.method === "PATCH")?.body ?? "{}")).toEqual({ labels: ["fold"] });
  });

  it("falls back to its own copy when the clipboard gives no reason", async () => {
    stubTransport(() => ({ status: 200, body: [comment()] }));
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText: vi.fn(async () => Promise.reject(new Error(""))) },
    });
    renderThread();
    await screen.findByText("Thread words", undefined, { timeout: 5000 });
    fireEvent.click(await screen.findByRole("button", { name: "Comment actions" }, { timeout: 5000 }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Copy link" }, { timeout: 5000 }));
    await waitFor(() =>
      expect(notifyError).toHaveBeenCalledWith(
        COMMENT_LINK_COPY_FAILED_TITLE,
        "The browser refused the clipboard write."
      )
    );
  });

  it("posts a new comment from the thread composer", async () => {
    const calls = stubTransport((call) =>
      call.method === "POST" ? { status: 201, body: comment() } : { status: 200, body: [comment()] }
    );
    renderThread();
    await screen.findByText("Thread words", undefined, { timeout: 5000 });
    const box = within(screen.getByRole("group", { name: "Add comment" })).getByLabelText("Add comment");
    fireEvent.input(box, { target: { value: "Fresh words" } });
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() => expect(calls.some((call) => call.method === "POST")).toBe(true));
    expect(JSON.parse(calls.find((call) => call.method === "POST")?.body ?? "{}")).toEqual({
      comment_html: "<p>Fresh words</p>",
      access: "INTERNAL",
    });
  });

  it("offers no author entries while the profile is still loading", async () => {
    stubTransport(() => ({ status: 200, body: [comment()] }));
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
    render(
      <QueryClientProvider client={queryClient}>
        <CommentThread
          workspaceSlug="acme"
          projectId={PROJECT}
          issueId={ISSUE}
          archived={false}
          published
          viewerId={null}
        />
      </QueryClientProvider>
    );
    await screen.findByText("Thread words", undefined, { timeout: 5000 });
    fireEvent.click(await screen.findByRole("button", { name: "Comment actions" }, { timeout: 5000 }));
    const entries = await screen.findAllByRole("menuitem", undefined, { timeout: 5000 });
    expect(entries.map((entry) => entry.textContent)).toEqual([
      "Copy link",
      "Switch to public comment",
      "Fold comment",
    ]);
  });

  it("saves an edited body from the thread's card", async () => {
    const calls = stubTransport((call) =>
      call.method === "PATCH"
        ? { status: 200, body: comment({ comment_html: "<p>Edited words</p>" }) }
        : { status: 200, body: [comment()] }
    );
    renderThread();
    await screen.findByText("Thread words", undefined, { timeout: 5000 });
    fireEvent.click(await screen.findByRole("button", { name: "Comment actions" }, { timeout: 5000 }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Edit" }, { timeout: 5000 }));
    const box = await screen.findByLabelText("Edit comment", undefined, { timeout: 5000 });
    fireEvent.input(box, { target: { value: "Edited words" } });
    fireEvent.click(screen.getByRole("button", { name: "Save comment" }));
    await waitFor(() => expect(calls.some((call) => call.method === "PATCH")).toBe(true));
    expect(JSON.parse(calls.find((call) => call.method === "PATCH")?.body ?? "{}")).toEqual({
      comment_html: "<p>Edited words</p>",
    });
  });

  it("mounts the log-time control for an eligible viewer in cloud", async () => {
    edition.flags[WORKLOG_FLAG] = true;
    try {
      stubTransport(() => ({ status: 200, body: [comment()] }));
      renderThread({ assigneeIds: [ADA], memberRole: 15 });
      await screen.findByText("Thread words", undefined, { timeout: 5000 });
      expect(screen.getByRole("button", { name: "Log time" })).toBeInTheDocument();
    } finally {
      delete edition.flags[WORKLOG_FLAG];
    }
  });

  it("mounts no log-time control for a guest in cloud", async () => {
    edition.flags[WORKLOG_FLAG] = true;
    try {
      stubTransport(() => ({ status: 200, body: [comment()] }));
      renderThread({ assigneeIds: [ADA], memberRole: 5 });
      await screen.findByText("Thread words", undefined, { timeout: 5000 });
      expect(screen.queryByRole("button", { name: "Log time" })).not.toBeInTheDocument();
    } finally {
      delete edition.flags[WORKLOG_FLAG];
    }
  });

  it("mounts no log-time control in OSS even for an eligible viewer", async () => {
    stubTransport(() => ({ status: 200, body: [comment()] }));
    renderThread({ assigneeIds: [ADA], memberRole: 15 });
    await screen.findByText("Thread words", undefined, { timeout: 5000 });
    expect(screen.queryByRole("button", { name: "Log time" })).not.toBeInTheDocument();
  });
}, 20_000);

describe("CommentThread comment and run (ISS-193)", () => {
  const WORKSPACE = "123e4567-e89b-12d3-a456-426614174000";

  function runTransport(failComment = false) {
    return stubTransport((call) => {
      if (call.url.endsWith("/api/runners/runs/") && call.method === "POST") {
        return { status: 202, body: { queued: true, reason: "active", detail: "one already runs" } };
      }
      if (call.method === "POST") {
        if (failComment) return { status: 400, body: { detail: "no" } };
        return { status: 201, body: comment() };
      }
      return { status: 200, body: [comment()] };
    });
  }

  beforeEach(() => {
    vi.mocked(notifyInfo).mockClear();
  });

  it("hides the run option without the run wiring or a workspace id", async () => {
    stubTransport(() => ({ status: 200, body: [comment()] }));
    renderThread();
    await screen.findByText("Thread words", undefined, { timeout: 5000 });
    expect(screen.getByRole("button", { name: "Comment" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Comment options" })).not.toBeInTheDocument();
  });

  it("hides the run option while the workspace read is landing", async () => {
    stubTransport(() => ({ status: 200, body: [comment()] }));
    renderThread({ commentAndRun: { workspaceId: null, disabled: false } });
    await screen.findByText("Thread words", undefined, { timeout: 5000 });
    expect(screen.getByRole("group", { name: "Add comment" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Comment" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Comment options" })).not.toBeInTheDocument();
  });

  it("disables the primary Comment on an empty draft", async () => {
    stubTransport(() => ({ status: 200, body: [comment()] }));
    renderThread({ commentAndRun: { workspaceId: WORKSPACE, disabled: false } });
    await screen.findByText("Thread words", undefined, { timeout: 5000 });
    expect(screen.getByRole("button", { name: "Comment" })).toBeDisabled();
  });

  it("falls back to comment-only where runs are off, with the run option disabled", async () => {
    const user = userEvent.setup();
    stubTransport(() => ({ status: 200, body: [comment()] }));
    renderThread({ commentAndRun: { workspaceId: WORKSPACE, disabled: true } });
    await screen.findByText("Thread words", undefined, { timeout: 5000 });
    const box = within(screen.getByRole("group", { name: "Add comment" })).getByLabelText("Add comment");
    fireEvent.input(box, { target: { value: "run prompt" } });
    await waitFor(() => expect(screen.getByRole("button", { name: "Comment" })).toBeEnabled());
    await user.click(screen.getByRole("button", { name: "Comment options" }));
    const menu = await screen.findByRole("menu");
    expect(within(menu).getByText("Comment").closest("[role='menuitem']")).toHaveAttribute("aria-disabled", "true");
    expect(within(menu).getByText("Comment only")).toBeInTheDocument();
  });

  it("posts the typed comment first, then dispatches the run", async () => {
    const calls = runTransport();
    renderThread({ commentAndRun: { workspaceId: WORKSPACE, disabled: false } });
    await screen.findByText("Thread words", undefined, { timeout: 5000 });
    const box = within(screen.getByRole("group", { name: "Add comment" })).getByLabelText("Add comment");
    fireEvent.input(box, { target: { value: "run prompt" } });
    const action = await waitFor(() => {
      const button = screen.getByRole("button", { name: "Comment" });
      expect(button).toBeEnabled();
      return button;
    });
    fireEvent.click(action);
    await waitFor(() => expect(calls.some((call) => call.url.endsWith("/api/runners/runs/"))).toBe(true));
    const posts = calls.filter((call) => call.method === "POST" && !call.url.endsWith("/auth/get-csrf-token/"));
    expect(posts).toHaveLength(2);
    expect(posts[0]?.url).toContain("/comments/");
    expect(JSON.parse(posts[0]?.body ?? "{}")).toEqual({ comment_html: "<p>run prompt</p>", access: "INTERNAL" });
    expect(posts[1]?.url.endsWith("/api/runners/runs/")).toBe(true);
    expect(JSON.parse(posts[1]?.body ?? "{}")).toEqual({
      workspace: WORKSPACE,
      work_item: ISSUE,
      triggered_by: "comment_and_run",
    });
    expect(vi.mocked(notifyInfo)).toHaveBeenCalledWith(RUN_QUEUED_TITLE, expect.any(String));
  });

  it("dispatches nothing when the post is refused", async () => {
    const calls = runTransport(true);
    renderThread({ commentAndRun: { workspaceId: WORKSPACE, disabled: false } });
    await screen.findByText("Thread words", undefined, { timeout: 5000 });
    const box = within(screen.getByRole("group", { name: "Add comment" })).getByLabelText("Add comment");
    fireEvent.input(box, { target: { value: "run prompt" } });
    const action = await waitFor(() => {
      const button = screen.getByRole("button", { name: "Comment" });
      expect(button).toBeEnabled();
      return button;
    });
    fireEvent.click(action);
    await waitFor(() => expect(vi.mocked(notifyError)).toHaveBeenCalled());
    expect(calls.some((call) => call.url.endsWith("/api/runners/runs/"))).toBe(false);
  });
});
