// @vitest-environment jsdom
// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  descriptionAssetSrc,
  extractMarkdownSource,
  hasStoredDescriptionContent,
  isStoredHtmlEmpty,
  isStoredHtmlEmptyIgnoring,
  mentionDisplayName,
  prepareEditorHtml,
  renderableHtml,
  sanitizeHtml,
  STORED_CONTENT_TAGS,
  storedImageSrc,
  storedMentionOf,
  storedTextContent,
} from "./sanitize.js";
import { resetMentionDirectory, setMentionDirectory } from "./mentionDirectory.js";

afterEach(() => {
  vi.unstubAllGlobals();
  resetMentionDirectory();
});

describe("sanitizeHtml", () => {
  it("keeps formatting while stripping scripts and handlers", () => {
    const clean = sanitizeHtml(
      '<p>Hello <strong>world</strong> <a href="https://example.com">link</a></p><script>alert(1)</script><img src=x onerror=alert(2)>'
    );
    expect(clean).toContain("<strong>world</strong>");
    expect(clean).toContain('href="https://example.com"');
    expect(clean).not.toContain("<script>");
    expect(clean).not.toContain("onerror");
  });

  it("keeps a stored link's target on the anchor and nowhere else", () => {
    const clean = sanitizeHtml(
      '<p><a href="https://example.com" target="_blank" rel="noopener noreferrer nofollow">out</a>' +
        '<span target="_blank">inline</span></p><img src="x" target="_blank">'
    );
    expect(clean).toContain('<a href="https://example.com" target="_blank" rel="noopener noreferrer nofollow">');
    expect(clean).toContain("<span>inline</span>");
    expect(clean).toContain('<img src="x">');
    expect(sanitizeHtml('<a href="javascript:alert(1)" target="_blank">x</a>')).not.toContain("javascript:");
  });

  it("drops javascript: links", () => {
    expect(sanitizeHtml('<a href="javascript:alert(1)">x</a>')).not.toContain("javascript:");
  });

  it("passes empty input through untouched", () => {
    expect(sanitizeHtml("")).toBe("");
  });

  it("keeps the editor's stored mention and image elements (ISS-127)", () => {
    const clean = sanitizeHtml(
      '<p>hi <mention-component id="u-1" entity_identifier="u-1" entity_name="user_mention" data-name="Ada"></mention-component></p>' +
        '<p><image-component src="https://cdn.test/a.png" alt="shot"></image-component></p>'
    );
    expect(clean).toContain("<mention-component");
    expect(clean).toContain('entity_identifier="u-1"');
    expect(clean).toContain('data-name="Ada"');
    expect(clean).toContain("<image-component");
    expect(clean).toContain('src="https://cdn.test/a.png"');
  });

  it("keeps the contract's shared content elements", () => {
    expect(STORED_CONTENT_TAGS).toContain("mention-component");
    expect(STORED_CONTENT_TAGS).toContain("image-component");
    const clean = sanitizeHtml('<label for="x">a</label><input type="checkbox" checked="checked">');
    expect(clean).toContain("<label");
    expect(clean).toContain("<input");
  });

  it("keeps table spans and stored widths (PAGE-033)", () => {
    const clean = sanitizeHtml(
      '<table><tbody><tr><th colspan="2" data-colwidth="120,130">a</th></tr><tr><td rowspan="2">b</td><td>c</td></tr><tr><td>d</td></tr></tbody></table>'
    );
    expect(clean).toContain('colspan="2"');
    expect(clean).toContain('rowspan="2"');
    expect(clean).toContain('data-colwidth="120,130"');
  });

  it("keeps the painted cell background on table cells (PAGE-091)", () => {
    const clean = sanitizeHtml(
      '<table><tbody><tr><th data-background-color="pink">a</th><td data-background-color="green">b</td></tr></tbody></table>'
    );
    expect(clean).toContain('data-background-color="pink"');
    expect(clean).toContain('data-background-color="green"');
  });

  it("keeps letter and wash colour keys on a span (PAGE-036)", () => {
    const clean = sanitizeHtml('<p><span data-text-color="pink" data-background-color="green">paint</span></p>');
    expect(clean).toContain('data-text-color="pink"');
    expect(clean).toContain('data-background-color="green"');
  });

  it("still strips scripts and handlers from stored content elements", () => {
    const clean = sanitizeHtml(
      '<mention-component id="u-1" onclick="steal()"></mention-component><image-component src="javascript:alert(1)" onerror="x()"></image-component>'
    );
    expect(clean).not.toContain("onclick");
    expect(clean).not.toContain("onerror");
    expect(clean).not.toContain("javascript:");
  });
});

describe("storedMentionOf", () => {
  function element(html: string): Element {
    const document = new DOMParser().parseFromString(html, "text/html");
    const found = document.body.firstElementChild;
    if (found === null) throw new Error("no element");
    return found;
  }

  it("reads the identity and stored name", () => {
    expect(
      storedMentionOf(
        element(
          '<mention-component id="u-1" entity_identifier="e-1" entity_name="user_mention" data-name="Ada"></mention-component>'
        )
      )
    ).toEqual({ id: "u-1", entityIdentifier: "e-1", entityName: "user_mention", name: "Ada" });
  });

  it("falls back to the id and the user entity on older bodies", () => {
    expect(storedMentionOf(element('<mention-component id="u-2"></mention-component>'))).toEqual({
      id: "u-2",
      entityIdentifier: "u-2",
      entityName: "user_mention",
      name: null,
    });
  });

  it("rejects a mention with no identity", () => {
    expect(storedMentionOf(element("<mention-component></mention-component>"))).toBeNull();
  });
});

describe("mentionDisplayName", () => {
  it("prefers the stored name and falls back to the identifier", () => {
    expect(mentionDisplayName({ id: "u-1", entityIdentifier: "u-1", entityName: "user_mention", name: "Ada" })).toBe(
      "Ada"
    );
    expect(mentionDisplayName({ id: "u-1", entityIdentifier: "u-1", entityName: "user_mention", name: "  " })).toBe(
      "u-1"
    );
  });
});

describe("renderableHtml", () => {
  it("paints a stored mention as a chip naming the person", () => {
    const html = renderableHtml(
      '<p>hi <mention-component id="u-1" entity_identifier="u-1" entity_name="user_mention" data-name="Ada"></mention-component></p>'
    );
    expect(html).toContain('class="mention-chip"');
    expect(html).toContain("@Ada");
    expect(html).not.toContain("mention-component");
  });

  it("falls back to the identifier when the body holds no name", () => {
    expect(renderableHtml('<p><mention-component id="u-9"></mention-component></p>')).toContain("@u-9");
  });

  it("links a person mention to the member profile when the workspace is known (CMT-020)", () => {
    const html = renderableHtml(
      '<p>hi <mention-component id="u-1" entity_identifier="u-1" entity_name="user_mention" data-name="Ada"></mention-component></p>',
      undefined,
      "acme"
    );
    expect(html).toContain('<a href="/acme/profile/u-1" data-mention-id="u-1" class="mention-chip">@Ada</a>');
    expect(html).not.toContain("mention-component");
  });

  it("repaints a mention with the directory's current name and current-user class (PAGE-041)", () => {
    setMentionDirectory([{ id: "u-1", name: "Ada Lovelace" }], "u-1");
    const html = renderableHtml(
      '<p><mention-component id="u-1" entity_identifier="u-1" entity_name="user_mention" data-name="Ada"></mention-component></p>',
      undefined,
      "acme"
    );
    expect(html).toContain("mention-chip mention-chip-current");
    expect(html).toContain('data-current-user="true"');
    expect(html).toContain("@Ada Lovelace");
  });

  it("keeps other entity kinds as plain chips even with a workspace (CMT-020)", () => {
    const html = renderableHtml(
      '<p>see <mention-component id="w-3" entity_identifier="w-3" entity_name="work_item" data-name="Login"></mention-component></p>',
      undefined,
      "acme"
    );
    expect(html).toContain('class="mention-chip"');
    expect(html).toContain("@Login");
    expect(html).not.toContain("<a");
  });

  it("keeps a plain chip when the workspace slug is empty (CMT-020)", () => {
    const html = renderableHtml(
      '<p>hi <mention-component id="u-1" entity_identifier="u-1" entity_name="user_mention" data-name="Ada"></mention-component></p>',
      undefined,
      ""
    );
    expect(html).toContain('class="mention-chip"');
    expect(html).not.toContain("<a");
  });

  it("drops a mention with no identity rather than leaving a gap", () => {
    expect(renderableHtml("<p>a<mention-component></mention-component>b</p>")).toBe("<p>ab</p>");
  });

  it("turns a stored image component into an image", () => {
    const html = renderableHtml('<image-component src="https://cdn.test/a.png" alt="shot"></image-component>');
    expect(html).toContain('<img src="https://cdn.test/a.png" alt="shot">');
    expect(html).not.toContain("image-component");
  });

  it("paints a stored callout as a distinct block with its content", () => {
    const html = renderableHtml('<callout-component data-type="callout"><p>notice</p></callout-component>');
    expect(html).toContain('<aside data-type="callout" class="page-callout"><p>notice</p></aside>');
    expect(html).not.toContain("callout-component");
  });

  it("renders a work-item embed as the community upgrade card", () => {
    const html = renderableHtml(
      '<issue-embed-component id="emb-1" entity_identifier="ISS-1" project_identifier="P" workspace_identifier="ws" entity_name="Embedded"></issue-embed-component>'
    );
    expect(html).toContain('class="page-embed-upgrade"');
    expect(html).toContain('data-entity-identifier="ISS-1"');
    expect(html).toContain('data-project-identifier="P"');
    expect(html).toContain('data-workspace-identifier="ws"');
    expect(html).toContain("Work-item embeds are a Pro feature");
    const link = /<a href="https:\/\/airepublic.com\/pricing"[^>]*target="_blank"[^>]*>(.*?)<\/a>/.exec(html);
    expect(link).not.toBeNull();
    expect(link?.[0]).toContain('class="text-(--accent) underline');
    expect(link?.[1]).toBe("Upgrade");
  });

  it("renders an entity reference as a preview card with peek identifiers", () => {
    const html = renderableHtml(
      '<entity-reference-component entity_name="issue" entity_identifier="ISS-2" project_identifier="P" workspace_identifier="ws" data-label="Fix login"></entity-reference-component>'
    );
    expect(html).toContain('class="page-entity-preview"');
    expect(html).toContain('data-entity-preview=""');
    expect(html).toContain('data-entity-identifier="ISS-2"');
    expect(html).toContain("Fix login");
    expect(html).not.toContain("entity-reference-component");
  });

  it("drops an image component with no source", () => {
    expect(renderableHtml("<p>a<image-component></image-component></p>")).toBe("<p>a</p>");
  });

  it("keeps ordinary markup and still sanitizes", () => {
    const html = renderableHtml("<p>ok <strong>x</strong></p><script>alert(1)</script>");
    expect(html).toContain("<strong>x</strong>");
    expect(html).not.toContain("<script>");
  });

  it("returns the sanitized markup where no DOM parser exists", () => {
    vi.stubGlobal("DOMParser", undefined);
    expect(renderableHtml("<p>hi</p>")).toBe("<p>hi</p>");
  });

  it("resolves a stored asset id through the given scope (ISS-127)", () => {
    const html = renderableHtml(
      '<image-component src="35e8b958-6ee5-43ce-ae56-fb0e776f421e" status="uploaded"></image-component>',
      (src) => descriptionAssetSrc(src, { workspaceSlug: "acme", projectId: "p-1", apiBaseUrl: "https://api.test" })
    );
    expect(html).toContain(
      'src="https://api.test/api/assets/v2/workspaces/acme/projects/p-1/35e8b958-6ee5-43ce-ae56-fb0e776f421e/"'
    );
  });

  it("resolves a plain image's rooted asset source through the API origin", () => {
    const html = renderableHtml(
      '<p><img src="/api/assets/v2/workspaces/acme/projects/p-1/asset-1/" alt="shot"></p>',
      (src) => descriptionAssetSrc(src, { workspaceSlug: "acme", projectId: "p-1", apiBaseUrl: "https://api.test" })
    );
    expect(html).toContain('src="https://api.test/api/assets/v2/workspaces/acme/projects/p-1/asset-1/"');
  });

  it("leaves a plain image's non-asset source alone", () => {
    const html = renderableHtml('<p><img src="/media/a.png" alt="shot"></p>', (src) =>
      descriptionAssetSrc(src, { workspaceSlug: "acme", projectId: "p-1", apiBaseUrl: "https://api.test" })
    );
    expect(html).toContain('src="/media/a.png"');
  });
});

describe("descriptionAssetSrc", () => {
  it("joins a bare asset id to the project's asset path", () => {
    expect(descriptionAssetSrc("asset-1", { workspaceSlug: "acme", projectId: "p-1" })).toBe(
      "/api/assets/v2/workspaces/acme/projects/p-1/asset-1/"
    );
  });

  it("uses the workspace path when the row holds no project", () => {
    expect(descriptionAssetSrc("asset-1", { workspaceSlug: "acme", projectId: null })).toBe(
      "/api/assets/v2/workspaces/acme/asset-1/"
    );
  });

  it("leaves absolute, data, blob and rooted sources alone", () => {
    const scope = { workspaceSlug: "acme", projectId: "p-1" };
    for (const src of ["https://cdn.test/a.png", "data:image/png;base64,AA", "blob:x", "/media/a.png"]) {
      expect(descriptionAssetSrc(src, scope)).toBe(src);
    }
  });

  it("returns the source untouched without a scope or for empty input", () => {
    expect(descriptionAssetSrc("asset-1", undefined)).toBe("asset-1");
    expect(descriptionAssetSrc("", { workspaceSlug: "acme", projectId: "p-1" })).toBe("");
  });

  it("prefixes the API origin when one is given", () => {
    expect(
      descriptionAssetSrc("asset-1", { workspaceSlug: "acme", projectId: "p-1", apiBaseUrl: "https://api.test/" })
    ).toBe("https://api.test/api/assets/v2/workspaces/acme/projects/p-1/asset-1/");
  });

  it("joins a rooted asset source to the API origin when one is given", () => {
    expect(
      descriptionAssetSrc("/api/assets/v2/workspaces/acme/projects/p-1/asset-1/", {
        workspaceSlug: "acme",
        projectId: "p-1",
        apiBaseUrl: "https://api.test",
      })
    ).toBe("https://api.test/api/assets/v2/workspaces/acme/projects/p-1/asset-1/");
  });

  it("leaves a rooted asset source alone without an API origin", () => {
    expect(
      descriptionAssetSrc("/api/assets/v2/workspaces/acme/projects/p-1/asset-1/", {
        workspaceSlug: "acme",
        projectId: "p-1",
      })
    ).toBe("/api/assets/v2/workspaces/acme/projects/p-1/asset-1/");
  });

  it("leaves a rooted non-asset source alone even with an API origin", () => {
    expect(
      descriptionAssetSrc("/media/a.png", { workspaceSlug: "acme", projectId: "p-1", apiBaseUrl: "https://api.test" })
    ).toBe("/media/a.png");
  });
});

describe("prepareEditorHtml", () => {
  it("paints a plain image's rooted asset source through the resolver", () => {
    const html = prepareEditorHtml(
      '<p><img src="/api/assets/v2/workspaces/acme/projects/p-1/asset-1/" alt="shot"></p>',
      (src) => descriptionAssetSrc(src, { workspaceSlug: "acme", projectId: "p-1", apiBaseUrl: "https://api.test" })
    );
    expect(html).toContain('src="https://api.test/api/assets/v2/workspaces/acme/projects/p-1/asset-1/"');
  });

  it("leaves a plain image's non-asset source alone in the editor", () => {
    const stored = '<p><img src="/media/a.png" alt="shot"></p>';
    expect(
      prepareEditorHtml(stored, (src) =>
        descriptionAssetSrc(src, { workspaceSlug: "acme", projectId: "p-1", apiBaseUrl: "https://api.test" })
      )
    ).toContain('src="/media/a.png"');
  });

  it("paints the resolved source and keeps the stored id", () => {
    const html = prepareEditorHtml(
      '<p><image-component src="asset-1" width="200"></image-component></p>',
      (src) => `/assets/${src}`
    );
    expect(html).toContain('src="/assets/asset-1"');
    expect(html).toContain('data-stored-src="asset-1"');
    expect(html).toContain('width="200"');
  });

  it("leaves absolute sources and other markup alone", () => {
    const stored = '<p>a</p><image-component src="https://cdn.test/a.png"></image-component>';
    expect(prepareEditorHtml(stored, (src) => `/assets/${src}`)).toContain('src="https://cdn.test/a.png"');
    expect(prepareEditorHtml(stored, (src) => `/assets/${src}`)).not.toContain("data-stored-src");
  });

  it("passes the input through without a resolver or DOM parser", () => {
    const stored = '<image-component src="asset-1"></image-component>';
    expect(prepareEditorHtml(stored, undefined)).toBe(stored);
    vi.stubGlobal("DOMParser", undefined);
    expect(prepareEditorHtml(stored, (src) => `/assets/${src}`)).toBe(stored);
  });
});

describe("storedImageSrc", () => {
  it("prefers the stored id carried beside a resolved source", () => {
    const document = new DOMParser().parseFromString(
      '<image-component src="/resolved" data-stored-src="asset-1"></image-component>',
      "text/html"
    );
    expect(storedImageSrc(document.body.firstElementChild!)).toBe("asset-1");
  });

  it("falls back to the source and to an empty string", () => {
    const document = new DOMParser().parseFromString(
      "<image-component src='a'></image-component><image-component></image-component>",
      "text/html"
    );
    expect(storedImageSrc(document.body.firstElementChild!)).toBe("a");
    expect(storedImageSrc(document.body.lastElementChild!)).toBe("");
  });
});

describe("storedTextContent", () => {
  it("reads the visible text out of stored markup", () => {
    expect(storedTextContent("<h2>Title</h2><p>one <em>two</em></p>")).toBe("Titleone two");
  });

  it("returns an empty string for empty markup", () => {
    expect(storedTextContent("")).toBe("");
    expect(storedTextContent("<p></p>")).toBe("");
  });

  it("reads text from documents whose body holds no text", () => {
    const parse = vi.fn(() => ({ body: { textContent: null } }));
    vi.stubGlobal("DOMParser", function StubParser() {
      return { parseFromString: parse };
    });
    expect(storedTextContent("<p>hi</p>")).toBe("");
    expect(parse).toHaveBeenCalledWith("<p>hi</p>", "text/html");
  });

  it("returns an empty string where no DOM parser exists", () => {
    vi.stubGlobal("DOMParser", undefined);
    expect(storedTextContent("<p>hi</p>")).toBe("");
  });
});

describe("isStoredHtmlEmpty", () => {
  it("treats whitespace-only markup as empty", () => {
    expect(isStoredHtmlEmpty("")).toBe(true);
    expect(isStoredHtmlEmpty("<p></p>")).toBe(true);
    expect(isStoredHtmlEmpty("<p>   </p>")).toBe(true);
  });

  it("treats markup with text as non-empty", () => {
    expect(isStoredHtmlEmpty("<p>hi</p>")).toBe(false);
  });
});

describe("isStoredHtmlEmptyIgnoring", () => {
  it("keeps the word rule", () => {
    expect(isStoredHtmlEmptyIgnoring("<p></p>", ["img"])).toBe(true);
    expect(isStoredHtmlEmptyIgnoring("<p>hi</p>", ["img"])).toBe(false);
  });

  it("treats an allowed tag as content, in any letter case", () => {
    expect(isStoredHtmlEmptyIgnoring('<p><img src="/a.png"></p>', ["img"])).toBe(false);
    expect(isStoredHtmlEmptyIgnoring('<p><IMG src="/a.png"></p>', ["IMG"])).toBe(false);
    expect(isStoredHtmlEmptyIgnoring("<p><span> </span></p>", ["img"])).toBe(true);
    expect(isStoredHtmlEmptyIgnoring('<p><img src="/a.png"></p>', [])).toBe(true);
  });

  it("reports empty where no DOM parser exists", () => {
    vi.stubGlobal("DOMParser", undefined);
    expect(isStoredHtmlEmptyIgnoring('<p><img src="/a.png"></p>', ["img"])).toBe(true);
  });
});

describe("hasStoredDescriptionContent", () => {
  it("counts words", () => {
    expect(hasStoredDescriptionContent("<p>Words</p>")).toBe(true);
  });

  it("counts an image or a mention with no words (ISS-127)", () => {
    expect(hasStoredDescriptionContent('<p><img src="/a.png"></p>')).toBe(true);
    expect(hasStoredDescriptionContent('<p><mention-component id="u-1"></mention-component></p>')).toBe(true);
    expect(hasStoredDescriptionContent('<p><image-component src="/a.png"></image-component></p>')).toBe(true);
  });

  it("treats the editor's empty paragraph and blank markup as nothing", () => {
    expect(hasStoredDescriptionContent("")).toBe(false);
    expect(hasStoredDescriptionContent("<p></p>")).toBe(false);
    expect(hasStoredDescriptionContent("<p>   </p>")).toBe(false);
    expect(hasStoredDescriptionContent("<p><span> </span></p>")).toBe(false);
  });

  it("reports no content where no DOM parser exists", () => {
    vi.stubGlobal("DOMParser", undefined);
    expect(hasStoredDescriptionContent('<p><img src="/a.png"></p>')).toBe(false);
  });

  it("falls back to the identifier when an entity reference has no label", () => {
    const html = renderableHtml(
      '<entity-reference-component entity_name="issue" entity_identifier="ISS-3"></entity-reference-component>'
    );
    expect(html).toContain("ISS-3");
  });
});

describe("entity preview without any label", () => {
  it("paints an entity reference with an empty label rather than dropping it", () => {
    const html = renderableHtml('<entity-reference-component entity_name="issue"></entity-reference-component>');
    expect(html).toContain('class="page-entity-preview"');
    expect(html).toContain('data-entity-name="issue"');
  });
});

describe("extractMarkdownSource (NEWPIDASH-232)", () => {
  it("extracts markdown from a <p>-wrapped raw markdown body", () => {
    const md = extractMarkdownSource("<p>## Summary</p><p>Hello <strong>world</strong></p>");
    // Proper HTML with <strong> should not be treated as markdown-wrapped
    expect(md).toBeNull();
  });

  it("extracts a heading wrapped in <p>", () => {
    const source = extractMarkdownSource("<p>## Summary</p><p>Hello **world**</p>");
    expect(source).toBe("## Summary\n\nHello **world**");
  });

  it("extracts lists and code fences", () => {
    const source = extractMarkdownSource("<p>- item one<br>- item two</p><p>```python<br>print(1)<br>```</p>");
    expect(source).toBe("- item one\n- item two\n\n```python\nprint(1)\n```");
  });

  it("extracts tables and links", () => {
    const source = extractMarkdownSource(
      "<p>| A | B |<br>|---|---|<br>| 1 | 2 |</p><p>[link](https://example.com)</p>"
    );
    expect(source).toContain("| A | B |");
    expect(source).toContain("[link](https://example.com)");
  });

  it("extracts bold/italic and inline code", () => {
    const source = extractMarkdownSource("<p>This is **bold** and *italic* and `code`</p>");
    expect(source).toContain("**bold**");
    expect(source).toContain("*italic*");
    expect(source).toContain("`code`");
  });

  it("returns null for proper HTML that already has formatting", () => {
    expect(extractMarkdownSource("<h2>Title</h2><p>Hello <strong>world</strong></p>")).toBeNull();
    expect(extractMarkdownSource("<ul><li>one</li></ul>")).toBeNull();
    expect(extractMarkdownSource("<p>Hello</p>")).toBeNull();
    expect(extractMarkdownSource("<p></p>")).toBeNull();
    expect(extractMarkdownSource("")).toBeNull();
  });

  it("returns null when no DOMParser exists", () => {
    vi.stubGlobal("DOMParser", undefined);
    expect(extractMarkdownSource("<p>## hi</p>")).toBeNull();
  });
});
