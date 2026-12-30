// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Page extension set (parity/specs/pages.md §10.1, PAGE-028–036): the
// description core plus underline, paragraph/heading alignment,
// checkable lists, the table nodes, the letter/wash colour mark and the
// body picture node. Stored page markup must survive parse and serialize,
// because saving and reloading is how a formatting choice persists.

import type { AnyExtension } from "@tiptap/core";
import { describe, expect, it } from "vitest";

import { loadDescriptionExtensions } from "./extensions.js";
import { loadPageExtensions } from "./pageExtensions.js";

interface Fixture {
  name: string;
  html: string;
  text: string;
  keeps: string[];
}

const FIXTURES: Fixture[] = [
  { name: "plain text", html: "<p>Plain.</p>", text: "Plain.", keeps: ["<p>"] },
  {
    name: "heading levels",
    html: "<h1>One</h1><h2>Two</h2><h6>Six</h6>",
    text: "OneTwoSix",
    keeps: ["<h1>", "<h2>", "<h6>"],
  },
  {
    name: "text marks",
    html: "<p><strong>bold</strong> <em>italic</em> <u>underline</u> <s>strike</s> <code>code</code></p>",
    text: "bold italic underline strike code",
    keeps: ["<strong>", "<em>", "<u>", "<s>", "<code>"],
  },
  {
    name: "alignment",
    html: '<p style="text-align: center">middle</p><h2 style="text-align: right">right</h2>',
    text: "middleright",
    keeps: ["text-align: center", "text-align: right"],
  },
  { name: "ordered list", html: "<ol><li>one</li></ol>", text: "one", keeps: ["<ol>"] },
  { name: "bullet list", html: "<ul><li>one</li></ul>", text: "one", keeps: ["<ul>"] },
  {
    name: "checkable list",
    html: '<ul data-type="taskList"><li data-type="taskItem" data-checked="true"><label><input type="checkbox" checked="checked"><span></span></label><div><p>done</p></div></li></ul>',
    text: "done",
    keeps: ['data-type="taskList"', 'data-type="taskItem"', 'data-checked="true"', 'type="checkbox"'],
  },
  { name: "quote", html: "<blockquote><p>quoted</p></blockquote>", text: "quoted", keeps: ["<blockquote>"] },
  {
    name: "table",
    html: '<table><tbody><tr><td data-colwidth="150"><p>a</p></td><td><p>b</p></td></tr></tbody></table>',
    text: "ab",
    keeps: ["<table>", "<tr>", "<td", 'data-colwidth="150"'],
  },
  {
    name: "letter and wash colour",
    html: '<p><span data-text-color="pink" data-background-color="green">colored</span></p>',
    text: "colored",
    keeps: ['data-text-color="pink"', 'data-background-color="green"'],
  },
  {
    name: "stored picture",
    html: '<image-component src="asset-1" status="uploaded" data-stored-src="asset-1"></image-component>',
    text: "",
    keeps: ["<image-component", 'status="uploaded"', 'src="asset-1"'],
  },
  {
    name: "legacy bare picture",
    html: '<p>before</p><img src="asset-2" alt="image-asset-2">',
    text: "before",
    keeps: ["<image-component", 'alt="image-asset-2"', 'src="asset-2"'],
  },
];

function textOf(html: string): string {
  return new DOMParser().parseFromString(html, "text/html").body.textContent ?? "";
}

describe("page extension set", () => {
  it("adds underline, alignment, checkable lists, tables, colour and images to the description core", async () => {
    const base = (await loadDescriptionExtensions()) as unknown as AnyExtension[];
    const page = await loadPageExtensions();
    // Underline, alignment, two task nodes, four table nodes, one colour
    // mark, one mention and the six page block nodes (callout, divider,
    // emoji, embed, entity reference, body picture).
    expect(page).toHaveLength(base.length + 16);
    const names = page.map((extension) => extension.name);
    expect(names).toContain("underline");
    expect(names).toContain("textAlign");
    expect(names).toContain("taskList");
    expect(names).toContain("taskItem");
    expect(names).toContain("table");
    expect(names).toContain("tableRow");
    expect(names).toContain("tableCell");
    expect(names).toContain("tableHeader");
    expect(names).toContain("customColor");
    expect(names).toContain("imageComponent");
    // The body picture replaces the description's plain image node: the
    // shared document schema knows only the component, and a plain node is
    // dropped when the body is saved.
    expect(names).not.toContain("image");
    expect(names).toContain("mention");
    expect(names).toContain("calloutComponent");
    expect(names).toContain("emoji");
    expect(names).toContain("issue-embed-component");
    expect(names).toContain("entity-reference-component");
    expect(names).toContain("starterKit");
  });

  it("keeps the undo history by default and drops it for collaborative editing", async () => {
    const findStarterKit = (extensions: Array<{ name: string; options?: unknown }>) =>
      extensions.find((extension) => extension.name === "starterKit");
    const standalone = await loadPageExtensions();
    expect((findStarterKit(standalone)?.options as { history?: unknown } | undefined)?.history).not.toBe(false);
    const collaborative = await loadPageExtensions("", { history: false });
    expect((findStarterKit(collaborative)?.options as { history?: unknown } | undefined)?.history).toBe(false);
  });

  it.each(FIXTURES.map((fixture) => [fixture.name, fixture] as const))(
    "%s survives parse and serialize",
    async (_name, fixture) => {
      const { Editor } = await import("@tiptap/core");
      const editor = new Editor({ extensions: await loadPageExtensions(), content: fixture.html });
      try {
        const serialized = editor.getHTML();
        expect(textOf(serialized)).toBe(fixture.text);
        for (const tag of fixture.keeps) expect(serialized).toContain(tag);
      } finally {
        editor.destroy();
      }
    }
  );

  it("only offers left, centre and right alignment", async () => {
    const { Editor } = await import("@tiptap/core");
    const editor = new Editor({
      extensions: await loadPageExtensions(),
      content: '<p style="text-align: justify">justified</p>',
    });
    try {
      // Plain text is left-aligned; an unsupported alignment is not kept.
      expect(editor.getHTML()).not.toContain("justify");
    } finally {
      editor.destroy();
    }
  });

  it("restyles a paragraph as a heading and back", async () => {
    const { Editor } = await import("@tiptap/core");
    const editor = new Editor({ extensions: await loadPageExtensions(), content: "<p>words</p>" });
    try {
      editor.commands.setTextSelection(1);
      editor.commands.toggleHeading({ level: 2 });
      expect(editor.getHTML()).toContain("<h2");
      editor.commands.setParagraph();
      expect(editor.getHTML()).toContain("<p>words</p>");
    } finally {
      editor.destroy();
    }
  });
});
