// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Link and command checks for the self-host and contributor docs.
//
// A reader copies these commands and follows these links on a fresh
// checkout, so every one of them has to resolve against the files in this
// repository:
//   - relative links and image paths point at files that exist, and their
//     #anchors match a heading of the target (GitHub's heading ids);
//   - `pnpm <script>` names a script of the root (or --filter'd) package;
//   - `./setup.sh <mode> [--flag]` names a mode and flags the script takes;
//   - repository paths in commands exist (relative to any `cd` before them);
//   - `docker compose` service names exist in the compose file in use (code
//     blocks only: inline code has no compose file to check against);
//   - `cargo ... -p <crate>` names a crate of the workspace it runs in.
// External URLs are not fetched; this runs offline.
//
// Run: node --test docs/checks/*.test.mjs
import { strict as assert } from "node:assert";
import { spawnSync } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, posix, resolve } from "node:path";
import { describe, it } from "node:test";
import { fileURLToPath } from "node:url";

const root = resolve(join(dirname(fileURLToPath(import.meta.url)), "..", ".."));

/** Docs a self-hoster or contributor follows; every link and command is checked. */
export const DOCS = [
  "README.md",
  "CONTRIBUTING.md",
  "SECURITY.md",
  "deployments/aio/community/README.md",
  "deployments/aio/community/MIGRATING.md",
];

const read = (rel) => readFileSync(join(root, rel), "utf8");

// ---------------------------------------------------------------- markdown

/** Lines outside fenced code blocks, and the fenced blocks themselves. */
export function splitMarkdown(text) {
  const prose = [];
  const blocks = [];
  let fence = null;
  text.split("\n").forEach((line, index) => {
    const open = /^\s*(`{3,}|~{3,})\s*([\w+-]*)/.exec(line);
    if (fence === null && open !== null) {
      fence = {
        marker: open[1],
        lang: open[2].toLowerCase(),
        start: index + 1,
        lines: [],
      };
    } else if (
      fence !== null &&
      line.trim().startsWith(fence.marker[0].repeat(fence.marker.length))
    ) {
      blocks.push(fence);
      fence = null;
    } else if (fence !== null) {
      fence.lines.push(line);
    } else {
      prose.push({ line: index + 1, text: line });
    }
  });
  return { prose, blocks };
}

/** GitHub's heading id: lower case, punctuation and emoji dropped, spaces to '-'. */
export function slug(heading) {
  // Strip tags until none are left: one pass leaves "<<b>i>" as "<i>".
  let text = heading;
  for (let prev = null; prev !== text;) {
    prev = text;
    text = text.replace(/<[^<>]*>/g, "");
  }
  return text
    .replace(/!?\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/[`*_]{1,3}([^`*_]+)[`*_]{1,3}/g, "$1")
    .trim()
    .toLowerCase()
    .replace(/[^\p{L}\p{N}\s_-]/gu, "")
    .replace(/\s/g, "-");
}

/** Every anchor a markdown file defines: heading ids (deduplicated like GitHub) and explicit ids. */
export function anchorsOf(text) {
  const anchors = new Set();
  const seen = new Map();
  for (const { text: line } of splitMarkdown(text).prose) {
    const heading = /^#{1,6}\s+(.*?)\s*#*\s*$/.exec(line);
    if (heading !== null) {
      const base = slug(heading[1]);
      const count = seen.get(base) ?? 0;
      anchors.add(count === 0 ? base : `${base}-${count}`);
      seen.set(base, count + 1);
    }
    for (const match of line.matchAll(/<a\s+(?:name|id)="([^"]+)"/g))
      anchors.add(match[1]);
  }
  return anchors;
}

/** Relative link targets in prose: markdown links, images, href= and src=/srcset=. */
export function linksOf(text) {
  const links = [];
  for (const { line, text: content } of splitMarkdown(text).prose) {
    const stripped = content.replace(/`[^`]*`/g, "");
    for (const match of stripped.matchAll(
      /!?\[[^\]]*\]\(\s*<?([^)\s>]+)>?(?:\s+"[^"]*")?\s*\)/g,
    )) {
      links.push({ line, target: match[1] });
    }
    for (const match of stripped.matchAll(/\b(?:href|src|srcset)="([^"]+)"/g)) {
      links.push({ line, target: match[1] });
    }
  }
  return links.filter(({ target }) => !/^[a-z][a-z0-9+.-]*:/i.test(target));
}

/** Problems with the relative links of one doc. */
export function checkLinks(docRel, text = read(docRel)) {
  const problems = [];
  const docDir = posix.dirname(docRel);
  for (const { line, target } of linksOf(text)) {
    const [pathPart, anchor] = target.split("#", 2);
    let decoded;
    try {
      decoded = decodeURI(pathPart);
    } catch {
      problems.push(
        `${docRel}:${line}: link target ${target} has a malformed %-escape`,
      );
      continue;
    }
    // GitHub resolves /x from the repository root, other targets from the doc's directory.
    const targetRel =
      pathPart === ""
        ? docRel
        : decoded.startsWith("/")
          ? posix.normalize(decoded.slice(1))
          : posix.normalize(posix.join(docDir, decoded));
    const abs = join(root, targetRel);
    if (targetRel.startsWith("..") || !existsSync(abs)) {
      problems.push(`${docRel}:${line}: link target ${target} does not exist`);
      continue;
    }
    if (anchor !== undefined && anchor !== "") {
      if (!targetRel.endsWith(".md") || statSync(abs).isDirectory()) {
        problems.push(
          `${docRel}:${line}: anchor #${anchor} on a file that is not markdown (${target})`,
        );
      } else if (!anchorsOf(read(targetRel)).has(anchor)) {
        problems.push(
          `${docRel}:${line}: ${targetRel} has no heading for #${anchor}`,
        );
      }
    }
  }
  return problems;
}

// ---------------------------------------------------------------- commands

const SHELL_LANGS = new Set(["bash", "sh", "shell", "console", "zsh"]);
// Inline code in prose is checked when it starts like one of these commands.
const INLINE_COMMAND =
  /^(pnpm|\.\/setup\.sh|docker compose|cargo|node|python3?|bash)\s/;

/** Shell commands of a doc: one entry per simple command, with the `cd` in effect. */
export function commandsOf(text) {
  const { prose, blocks } = splitMarkdown(text);
  const commands = [];
  for (const block of blocks) {
    if (!SHELL_LANGS.has(block.lang)) continue;
    let cwd = ".";
    let cloneDir = null;
    const joined = [];
    block.lines.forEach((raw, offset) => {
      const line = raw.replace(/^\s*\$\s+/, "");
      if (joined.length > 0 && joined[joined.length - 1].text.endsWith("\\")) {
        const last = joined[joined.length - 1];
        last.text = `${last.text.slice(0, -1)} ${line.trim()}`;
      } else {
        joined.push({ line: block.start + 1 + offset, text: line.trim() });
      }
    });
    for (const { line, text: command } of joined) {
      for (const part of splitCommand(command)) {
        const words = tokenize(part);
        if (words.length === 0) continue;
        // `git clone <url> [dir]` then `cd <dir>` lands in a checkout: the repository root.
        if (words[0] === "git" && words[1] === "clone") {
          const positional = words
            .slice(2)
            .filter((word) => !word.startsWith("-"));
          cloneDir =
            positional[1] ??
            posix.basename(positional[0] ?? "").replace(/\.git$/, "");
          continue;
        }
        if (words[0] === "cd" && words.length === 2) {
          if (words[1] === cloneDir) cwd = ".";
          else
            cwd =
              isLiteral(words[1]) && cwd !== null
                ? posix.normalize(posix.join(cwd, words[1]))
                : null;
          continue;
        }
        commands.push({ line, words, cwd });
      }
    }
  }
  for (const { line, text: content } of prose) {
    for (const match of content.matchAll(/`([^`]+)`/g)) {
      if (INLINE_COMMAND.test(match[1])) {
        for (const part of splitCommand(match[1])) {
          const words = tokenize(part);
          if (words.length > 0)
            commands.push({ line, words, cwd: ".", inline: true });
        }
      }
    }
  }
  return commands;
}

/** Split on ;, &&, || and | outside quotes; drop a trailing # comment. */
function splitCommand(command) {
  const parts = [];
  let current = "";
  let quote = null;
  for (let i = 0; i < command.length; i++) {
    const ch = command[i];
    if (quote !== null) {
      if (ch === quote) quote = null;
      current += ch;
    } else if (ch === "'" || ch === '"') {
      quote = ch;
      current += ch;
    } else if (ch === "#" && (i === 0 || /\s/.test(command[i - 1]))) {
      break;
    } else if (
      ch === ";" ||
      ch === "|" ||
      (ch === "&" && command[i + 1] === "&")
    ) {
      parts.push(current);
      current = "";
      if (command[i + 1] === ch) i++;
    } else {
      current += ch;
    }
  }
  parts.push(current);
  return parts.map((part) => part.trim()).filter((part) => part !== "");
}

/** Words of a simple command, quotes removed; leading VAR=value assignments skipped. */
function tokenize(command) {
  const words = [];
  for (const match of command.matchAll(/"([^"]*)"|'([^']*)'|(\S+)/g)) {
    words.push(match[1] ?? match[2] ?? match[3]);
  }
  while (words.length > 0 && /^[A-Za-z_][A-Za-z0-9_]*=/.test(words[0]))
    words.shift();
  return words;
}

/** A word with no placeholder or expansion, so it can be checked as written. */
const isLiteral = (word) => !/[<>$`{}*[\]]/.test(word) && word !== "...";

// Directories at the repository root a command path can start with.
const REPO_DIRS = new Set(
  readdirSync(root, { withFileTypes: true })
    .filter(
      (entry) =>
        entry.isDirectory() &&
        !entry.name.startsWith(".") &&
        entry.name !== "node_modules",
    )
    .map((entry) => entry.name),
);

/**
 * The checkable part of a word that names a repository path, or null: the word
 * itself, or for a glob the directories before its first wildcard. A path
 * names the repository when it starts with ./ or ../, in a top-level
 * directory, or in a directory of the current `cd`.
 */
function repoPathOf(word, cwd) {
  if (
    word.includes("=") ||
    word.startsWith("-") ||
    word.startsWith("/") ||
    /^[a-z]+:\/\//.test(word)
  )
    return null;
  let path = word;
  if (/[*?[]/.test(word)) {
    const parts = word.split("/");
    path = parts
      .slice(
        0,
        parts.findIndex((part) => /[*?[]/.test(part)),
      )
      .join("/");
    if (path === "") return null;
  }
  if (!isLiteral(path)) return null;
  if (path.startsWith("./") || path.startsWith("../")) return path;
  if (!word.includes("/")) return null;
  const first = path.split("/")[0];
  if (REPO_DIRS.has(first)) return path;
  if (
    cwd !== "." &&
    existsSync(join(root, cwd, first)) &&
    statSync(join(root, cwd, first)).isDirectory()
  )
    return path;
  return null;
}

function packageJsonByName() {
  const byName = new Map([["", JSON.parse(read("package.json"))]]);
  for (const group of ["apps", "packages"]) {
    for (const entry of readdirSync(join(root, group), {
      withFileTypes: true,
    })) {
      const file = join(root, group, entry.name, "package.json");
      if (entry.isDirectory() && existsSync(file)) {
        const pkg = JSON.parse(readFileSync(file, "utf8"));
        byName.set(pkg.name, pkg);
        byName.set(entry.name, pkg);
      }
    }
  }
  return byName;
}

const PNPM_BUILTINS = new Set([
  "install",
  "i",
  "add",
  "remove",
  "update",
  "exec",
  "dlx",
  "why",
  "list",
  "ls",
  "outdated",
  "store",
  "audit",
  "rebuild",
  "prune",
  "dedupe",
  "env",
  "init",
  "link",
  "unlink",
  "publish",
  "pack",
  "patch",
  "patch-commit",
]);
const PNPM_VALUE_FLAGS = new Set(["--filter", "-F", "-C", "--dir"]);

function checkPnpm(words, packages, turboTasks) {
  let filter = "";
  let rest = [];
  for (let i = 1; i < words.length; i++) {
    const word = words[i];
    if (PNPM_VALUE_FLAGS.has(word)) {
      if (word === "--filter" || word === "-F") filter = words[i + 1];
      i++;
    } else if (word.startsWith("--filter=")) {
      filter = word.slice("--filter=".length);
    } else if (word.startsWith("-") && rest.length === 0) {
      continue;
    } else {
      rest = words.slice(i);
      break;
    }
  }
  if (rest.length === 0) return null;
  let script = rest[0];
  if (PNPM_BUILTINS.has(script)) return null;
  if (script === "run") script = rest[1];
  if (script === undefined || !isLiteral(script)) return null;
  if (!isLiteral(filter)) return null;
  const pkg = packages.get(filter);
  if (pkg === undefined)
    return `pnpm --filter ${filter}: no workspace package by that name`;
  if (script === "turbo") {
    const runIndex = rest.indexOf("run");
    const task = runIndex === -1 ? undefined : rest[runIndex + 1];
    if (task !== undefined && isLiteral(task) && !turboTasks.has(task))
      return `turbo.json has no task "${task}"`;
    return null;
  }
  if (!(script in (pkg.scripts ?? {}))) {
    return `pnpm ${filter === "" ? "" : `--filter ${filter} `}${script}: ${filter === "" ? "root package.json" : filter} has no "${script}" script`;
  }
  return null;
}

/** Modes ./setup.sh takes (besides none), and the flags each one's script accepts. */
function setupModes() {
  const setup = read("setup.sh");
  const modes = new Map();
  for (const match of setup.matchAll(/"\$\{1:-\}"\s*=\s*"([\w-]+)"/g))
    modes.set(match[1], new Set());
  const quickstart = "deployments/quickstart/quickstart.sh";
  if (modes.has("quickstart") && existsSync(join(root, quickstart))) {
    // One flag, then "|flag" repeats: each split of the text matches one way only.
    for (const match of read(quickstart).matchAll(
      /^\s*(-[\w-]+(?:\|-[\w-]+)*)\)/gm,
    )) {
      for (const flag of match[1].split("|")) modes.get("quickstart").add(flag);
    }
  }
  return modes;
}

function checkSetup(words, modes) {
  const mode = words[1];
  if (mode === undefined || mode.startsWith("-")) return null;
  if (!isLiteral(mode)) return null;
  if (!modes.has(mode)) return `./setup.sh has no "${mode}" mode`;
  for (const word of words.slice(2)) {
    const flag = word.split("=")[0];
    if (flag.startsWith("-") && !modes.get(mode).has(flag))
      return `./setup.sh ${mode} does not accept ${flag}`;
  }
  return null;
}

/** Top-level service names of a compose file. */
export function composeServices(text) {
  const services = new Set();
  let inServices = false;
  for (const line of text.split("\n")) {
    if (/^\S/.test(line)) inServices = /^services:\s*$/.test(line);
    else if (inServices) {
      const match = /^ {2}([\w.-]+):\s*(#.*)?$/.exec(line);
      if (match !== null) services.add(match[1]);
    }
  }
  return services;
}

const COMPOSE_VALUE_FLAGS = new Set([
  "-f",
  "--file",
  "-p",
  "--project-name",
  "--env-file",
  "--profile",
]);
const SERVICE_VALUE_FLAGS = new Set([
  "-e",
  "--env",
  "-u",
  "--user",
  "-w",
  "--workdir",
  "--entrypoint",
  "-v",
  "--volume",
  "--index",
  "--tail",
  "-t",
  "--timeout",
]);
const ONE_SERVICE = new Set(["exec", "run", "cp"]);
const MANY_SERVICES = new Set([
  "up",
  "stop",
  "start",
  "restart",
  "logs",
  "pull",
  "rm",
  "kill",
  "create",
  "ps",
]);

function checkCompose(words, cwd) {
  let file = null;
  let i = 2;
  for (; i < words.length; i++) {
    if (words[i] === "-f" || words[i] === "--file") file = words[i + 1];
    if (COMPOSE_VALUE_FLAGS.has(words[i])) i++;
    else if (!words[i].startsWith("-")) break;
  }
  const sub = words[i];
  if (sub === undefined || (!ONE_SERVICE.has(sub) && !MANY_SERVICES.has(sub)))
    return null;
  if (cwd === null) return null;
  const fileRel =
    file === null
      ? posix.join(cwd, "docker-compose.yml")
      : posix.join(cwd, file);
  if (!isLiteral(fileRel) || !existsSync(join(root, fileRel))) return null; // the path check reports a missing -f file
  const services = composeServices(read(fileRel));
  const named = [];
  for (let j = i + 1; j < words.length; j++) {
    const word = words[j];
    if (SERVICE_VALUE_FLAGS.has(word)) j++;
    else if (word.startsWith("-")) continue;
    else {
      named.push(sub === "cp" ? word.split(":")[0] : word);
      if (ONE_SERVICE.has(sub)) break;
    }
  }
  if (sub === "cp")
    named.splice(
      0,
      named.length,
      ...words
        .slice(i + 1)
        .filter((w) => w.includes(":"))
        .map((w) => w.split(":")[0]),
    );
  const missing = named.filter(
    (name) => isLiteral(name) && !services.has(name),
  );
  return missing.length === 0
    ? null
    : `${fileRel} has no service ${missing.join(", ")}`;
}

/** Package names of the cargo workspace (or crate) rooted at dirRel. */
function cargoPackages(dirRel) {
  const names = new Set();
  const visit = (dir, depth) => {
    const manifest = join(dir, "Cargo.toml");
    if (existsSync(manifest)) {
      const match = /\[package\][^[]*?\bname\s*=\s*"([^"]+)"/s.exec(
        readFileSync(manifest, "utf8"),
      );
      if (match !== null) names.add(match[1]);
    }
    if (depth === 0) return;
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      if (
        entry.isDirectory() &&
        !["target", "node_modules", ".git"].includes(entry.name)
      )
        visit(join(dir, entry.name), depth - 1);
    }
  };
  visit(join(root, dirRel), 3);
  return names;
}

function checkCargo(words, cwd) {
  if (cwd === null) return null;
  for (let i = 1; i < words.length; i++) {
    if (
      (words[i] === "-p" || words[i] === "--package") &&
      isLiteral(words[i + 1] ?? "")
    ) {
      const crate = words[i + 1];
      if (!cargoPackages(cwd).has(crate))
        return `no crate "${crate}" under ${cwd === "." ? "the repository root" : cwd}`;
    }
  }
  return null;
}

/** Problems with the shell commands of one doc. */
export function checkCommands(docRel, text = read(docRel)) {
  const problems = [];
  const packages = packageJsonByName();
  const turboTasks = new Set(
    Object.keys(JSON.parse(read("turbo.json")).tasks ?? {}),
  );
  const modes = setupModes();
  for (const { line, words, cwd, inline } of commandsOf(text)) {
    const where = `${docRel}:${line}`;
    let problem = null;
    if (words[0] === "pnpm") problem = checkPnpm(words, packages, turboTasks);
    else if (words[0] === "./setup.sh" || words[0] === "setup.sh")
      problem = checkSetup(words, modes);
    // Inline code has no compose file or cwd to check service names against.
    else if (words[0] === "docker" && words[1] === "compose" && !inline)
      problem = checkCompose(words, cwd);
    else if (words[0] === "cargo") problem = checkCargo(words, cwd);
    if (problem !== null) problems.push(`${where}: ${problem}`);
    if (cwd === null) continue;
    if (cwd !== "." && !existsSync(join(root, cwd))) {
      problems.push(`${where}: cd target ${cwd} does not exist`);
      continue;
    }
    // Paths a command reads. Output paths (after > or -o) and URLs are skipped.
    words.forEach((word, index) => {
      const previous = words[index - 1];
      if (
        index > 0 &&
        (previous === ">" || previous === "-o" || previous === "--output")
      )
        return;
      if (word === "." || word === "..") return;
      const path = repoPathOf(word, cwd);
      if (path === null) return;
      const rel = posix.normalize(posix.join(cwd, path));
      if (rel.startsWith("..") || !existsSync(join(root, rel))) {
        problems.push(
          `${where}: ${path} does not exist${cwd === "." ? "" : ` (from ${cwd})`}`,
        );
      }
    });
  }
  return problems;
}

// ---------------------------------------------------------------- content

/** Text of a level-2 section (heading line excluded), or null. */
export function section(text, headingPattern) {
  const lines = text.split("\n");
  const start = lines.findIndex(
    (line) => /^##\s/.test(line) && headingPattern.test(line),
  );
  if (start === -1) return null;
  const end = lines.findIndex(
    (line, index) => index > start && /^##\s/.test(line),
  );
  return lines.slice(start + 1, end === -1 ? undefined : end).join("\n");
}

// ---------------------------------------------------------------- tests

describe("docs links", () => {
  for (const doc of DOCS) {
    it(`${doc}: exists and every relative link resolves`, () => {
      assert.ok(existsSync(join(root, doc)), `${doc} is missing`);
      assert.deepEqual(checkLinks(doc), []);
    });
  }
});

describe("docs commands", () => {
  for (const doc of DOCS) {
    it(`${doc}: every command names real scripts, modes, flags, paths, services and crates`, () => {
      assert.ok(existsSync(join(root, doc)), `${doc} is missing`);
      assert.deepEqual(checkCommands(doc), []);
    });
  }
});

describe("docs content", () => {
  it("README: self-hosting comes first, and its first command is the quickstart", () => {
    const install = section(read("README.md"), /Installation|Self-host/i);
    assert.notEqual(install, null, "README has no Installation section");
    const first = commandsOf(install)[0];
    assert.ok(first !== undefined, "the Installation section has no command");
    const commands = commandsOf(install).map(({ words }) => words.join(" "));
    assert.ok(
      commands.some((command) => command === "./setup.sh quickstart"),
      `the Installation section never runs ./setup.sh quickstart (commands: ${commands.join("; ")})`,
    );
    const firstSetup = commands.findIndex((command) =>
      command.startsWith("./setup.sh"),
    );
    assert.equal(
      commands[firstSetup],
      "./setup.sh quickstart",
      "the first setup.sh call is not the quickstart",
    );
    assert.ok(
      !/docker compose -f docker-compose-local\.yml/.test(install),
      "contributor setup belongs in CONTRIBUTING.md",
    );
  });

  it("README links the AIO data migration guide", () => {
    assert.ok(
      linksOf(read("README.md")).some(({ target }) =>
        target.includes("deployments/aio/community/MIGRATING.md"),
      ),
      "README does not link deployments/aio/community/MIGRATING.md",
    );
  });

  it("CONTRIBUTING: development setup, checks and tests for each part of the repo", () => {
    const text = read("CONTRIBUTING.md");
    const commands = commandsOf(text).map(({ words }) => words.join(" "));
    for (const expected of [
      "./setup.sh",
      "docker compose -f docker-compose-local.yml up",
      "docker compose -f docker-compose-local.yml exec api pidash-api ops instance rotate-setup-proof",
      "pnpm check",
      "pnpm fix",
      "cargo fmt --all --check",
    ]) {
      assert.ok(
        commands.some((command) => command.startsWith(expected)),
        `CONTRIBUTING.md never runs ${expected}`,
      );
    }
  });

  it("CONTRIBUTING: describes the old system the way AGENTS.md does", () => {
    const agents = read("AGENTS.md");
    const structure =
      section(read("CONTRIBUTING.md"), /Local development/i) ?? "";
    const projectStructure = structure
      .split(/^### Project structure\s*$/m)[1]
      ?.split(/^### /m)[0];
    assert.ok(
      projectStructure !== undefined,
      "CONTRIBUTING.md has no Project structure section",
    );
    if (/Frozen fallback/i.test(agents)) {
      assert.match(
        projectStructure,
        /frozen/i,
        "AGENTS.md marks the old system frozen; CONTRIBUTING does not say so",
      );
      assert.doesNotMatch(
        projectStructure,
        /two pull requests/i,
        "CONTRIBUTING requires a change in both systems, which AGENTS.md does not state",
      );
    }
  });

  it("SECURITY: says which versions get security fixes", () => {
    const supported = section(read("SECURITY.md"), /Supported versions/i);
    assert.notEqual(
      supported,
      null,
      "SECURITY.md has no Supported versions section",
    );
    const rows = supported
      .split("\n")
      .filter((line) => /^\|.*\|\s*$/.test(line));
    assert.ok(
      rows.length >= 4,
      "the Supported versions section has no table with rows",
    );
    // Runner releases are published as opendash-v (and the legacy pidash-v).
    for (const tag of ["platform-v", "opendash-v"]) {
      const row = rows.find((line) => line.includes(tag));
      assert.ok(row !== undefined, `no table row names the ${tag} releases`);
      assert.match(
        row,
        /latest/i,
        `the ${tag} row does not say which release is supported`,
      );
    }
    assert.ok(
      rows.some((line) => /older|earlier/i.test(line)),
      "the table does not say what happens to older releases",
    );
  });

  it("SECURITY: the policy does not depend on today's release history", () => {
    const supported = section(read("SECURITY.md"), /Supported versions/i);
    assert.doesNotMatch(
      supported,
      /\b(yet|today|currently)\b/i,
      "the Supported versions section makes a point-in-time claim that goes stale on the next release",
    );
  });

  it("README: says the quickstart serves Open Dash on 127.0.0.1 only", () => {
    const install = section(read("README.md"), /Installation|Self-host/i);
    const quickstart = install
      .split(/^#### Quickstart\s*$/m)[1]
      ?.split(/^#{2,4} /m)[0];
    assert.ok(quickstart !== undefined, "README has no Quickstart subsection");
    assert.match(
      quickstart,
      /127\.0\.0\.1/,
      "the Quickstart subsection does not say where the quickstart listens",
    );
  });

  it("AIO migration guide: steps in order, with the warnings that keep data usable", () => {
    const text = read("deployments/aio/community/MIGRATING.md");
    const order = [
      /^## 1\. Stop/m,
      /pg_dump/,
      /^## 3\./m,
      /pg_restore/,
      /mc mirror/,
      /^## 7\. Start/m,
    ];
    let from = 0;
    for (const step of order) {
      const at = text.slice(from).search(step);
      assert.ok(at !== -1, `step ${step} is missing or out of order`);
      from += at;
    }
    assert.match(
      text,
      /\*\*Keep the old `SECRET_KEY` and `ASSISTANT_ENCRYPTION_KEY`\.\*\*/,
      "the SECRET_KEY / ASSISTANT_ENCRYPTION_KEY warning is missing",
    );
    assert.match(
      text,
      /FILE_SIZE_LIMIT=/,
      "the guide does not carry FILE_SIZE_LIMIT over",
    );
    assert.match(
      text,
      /--rm/,
      "the guide does not warn that a --rm container is deleted on stop",
    );
  });

  it("AIO migration guide: the old SECRET_KEY reaches the bundle unchanged, and is checked", () => {
    const text = read("deployments/aio/community/MIGRATING.md");
    const step3 = section(text, /^## 3\./);
    const block = splitMarkdown(step3).blocks.find((b) =>
      b.lines.some((l) => l.includes("> .env")),
    );
    assert.ok(block !== undefined, "step 3 has no block that writes .env");
    // A Django-generated key: $, #, &, parentheses and = all appear in real keys.
    const key = "ab$cd #ef&(gh)=ij%kl*mn!op@qr^st_uv-wx+yz";
    const dir = mkdtempSync(join(tmpdir(), "pidash-migrate-"));
    try {
      mkdirSync(join(dir, "deployments/aio/community"), { recursive: true });
      // The user edits the export lines; the test supplies those values itself.
      const inputs = [
        "APP_RELEASE",
        "OLD_BUCKET",
        "OLD_SECRET_KEY",
        "OLD_ASSISTANT_KEY",
      ];
      const script = block.lines
        .map((line) =>
          inputs.some((name) => line.startsWith(`export ${name}=`)) ? "" : line,
        )
        .join("\n");
      const envFile = join(dir, "deployments/aio/community/.env");
      // A Fernet key: urlsafe base64, so `-`, `_` and a trailing `=`.
      const fernet = "q-wErTy_uIoP1234567890aSdFgHjKlZxCvBnM-_qwe=";
      const good = {
        APP_RELEASE: "platform-v1.2.3",
        OLD_BUCKET: "old-bucket",
        OLD_SECRET_KEY: key,
        OLD_ASSISTANT_KEY: fernet,
      };
      const runStep = (values) =>
        spawnSync("bash", ["-euc", script], {
          cwd: dir,
          env: { ...process.env, ...values },
          encoding: "utf8",
        });
      // Values left as the guide's placeholders are refused, and nothing is written.
      for (const name of ["APP_RELEASE", "OLD_BUCKET"]) {
        const placeholder = runStep({ ...good, [name]: "<placeholder>" });
        assert.notEqual(
          placeholder.status,
          0,
          `step 3 wrote .env with a placeholder ${name}`,
        );
        assert.equal(
          existsSync(envFile),
          false,
          `step 3 wrote .env with a placeholder ${name}`,
        );
      }
      // The key left as the guide's own placeholder would pass the in-container check too, so it is refused.
      const keyLine = block.lines.find((l) =>
        l.startsWith("export OLD_SECRET_KEY="),
      );
      const keyPlaceholder = keyLine
        .slice("export OLD_SECRET_KEY=".length)
        .replace(/^'|'$/g, "");
      const unedited = runStep({ ...good, OLD_SECRET_KEY: keyPlaceholder });
      assert.notEqual(
        unedited.status,
        0,
        "step 3 wrote .env with the placeholder SECRET_KEY",
      );
      assert.equal(
        existsSync(envFile),
        false,
        "step 3 wrote .env with the placeholder SECRET_KEY",
      );
      const assistantLine = block.lines.find((l) =>
        l.startsWith("export OLD_ASSISTANT_KEY="),
      );
      assert.ok(
        assistantLine !== undefined,
        "step 3 does not take the old ASSISTANT_ENCRYPTION_KEY",
      );
      const assistantPlaceholder = assistantLine
        .slice("export OLD_ASSISTANT_KEY=".length)
        .replace(/^'|'$/g, "");
      const uneditedAssistant = runStep({
        ...good,
        OLD_ASSISTANT_KEY: assistantPlaceholder,
      });
      assert.notEqual(
        uneditedAssistant.status,
        0,
        "step 3 wrote .env with the placeholder ASSISTANT_ENCRYPTION_KEY",
      );
      assert.equal(
        existsSync(envFile),
        false,
        "step 3 wrote .env with the placeholder ASSISTANT_ENCRYPTION_KEY",
      );
      const run = runStep(good);
      assert.equal(run.status, 0, run.stderr);
      const env = readFileSync(envFile, "utf8");
      const line = env.split("\n").find((l) => l.startsWith("SECRET_KEY="));
      assert.equal(
        composeDotenvValue(line),
        key,
        `Compose would read a different SECRET_KEY from: ${line}`,
      );
      const assistant = env
        .split("\n")
        .find((l) => l.startsWith("ASSISTANT_ENCRYPTION_KEY="));
      assert.ok(
        assistant !== undefined,
        "step 3 does not write ASSISTANT_ENCRYPTION_KEY",
      );
      assert.equal(
        composeDotenvValue(assistant),
        fernet,
        `Compose would read a different ASSISTANT_ENCRYPTION_KEY from: ${assistant}`,
      );
      assert.ok(
        !/^RABBITMQ_/m.test(env),
        "step 3 writes RabbitMQ settings the bundle no longer has",
      );
      assert.ok(
        env.split("\n").includes("APP_RELEASE=platform-v1.2.3"),
        "APP_RELEASE is not the value given",
      );
      assert.ok(
        env.split("\n").includes("AWS_S3_BUCKET_NAME=old-bucket"),
        "the bucket is not the old one",
      );
      // An existing .env (a bundle already started) is never overwritten.
      const again = runStep({ ...good, OLD_SECRET_KEY: "other" });
      assert.notEqual(again.status, 0, "step 3 overwrote an existing .env");
      assert.equal(
        readFileSync(envFile, "utf8"),
        env,
        "step 3 changed an existing .env",
      );
      rmSync(envFile);
      // A key Compose cannot hold literally is refused, not written.
      const bad = runStep({ ...good, OLD_SECRET_KEY: "ab'cd" });
      assert.notEqual(
        bad.status,
        0,
        "a key with a single quote was written to .env",
      );
      assert.equal(
        existsSync(envFile),
        false,
        "a key with a single quote was written to .env",
      );
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
    // Before Open Dash starts, the guide compares the key the aio container sees with the old one.
    const beforeStart = text.slice(0, text.search(/^## 7\./m));
    const checks = splitMarkdown(beforeStart).blocks.filter((b) =>
      b.lines
        .join("\n")
        .match(
          /docker compose run[^\n]*\baio\b[\s\S]*SECRET_KEY[\s\S]*OLD_SECRET_KEY/,
        ),
    );
    assert.ok(
      checks.length > 0,
      "no step before step 7 checks the SECRET_KEY the aio container sees",
    );
    assert.ok(
      checks.some((b) =>
        /ASSISTANT_ENCRYPTION_KEY[\s\S]*OLD_ASSISTANT_KEY/.test(
          b.lines.join("\n"),
        ),
      ),
      "no step before step 7 checks the ASSISTANT_ENCRYPTION_KEY the aio container sees",
    );
  });
});

/**
 * The value Docker Compose reads from a .env line: single quotes are literal;
 * unquoted and double-quoted values expand $VAR, and unquoted ones end at " #".
 */
export function composeDotenvValue(line) {
  const raw = line.slice(line.indexOf("=") + 1);
  const single = /^'([^']*)'\s*$/.exec(raw);
  if (single !== null) return single[1];
  const double = /^"((?:[^"\\]|\\.)*)"\s*$/.exec(raw);
  const body = double !== null ? double[1] : raw.replace(/\s+#.*$/, "");
  return body.replace(/\$\{[^}]*\}|\$[A-Za-z_][A-Za-z0-9_]*/g, "");
}

// ---------------------------------------------------------------- self-tests

describe("checker", () => {
  it("computes GitHub heading ids", () => {
    assert.equal(slug("🚀 Installation"), "-installation");
    assert.equal(
      slug("Installing a specific version (pinning / prereleases)"),
      "installing-a-specific-version-pinning--prereleases",
    );
    assert.equal(slug("Use `pnpm check`"), "use-pnpm-check");
    assert.deepEqual(
      [...anchorsOf("# A\n## A\n```\n# not a heading\n```\n")],
      ["a", "a-1"],
    );
  });

  it("reports a missing file, a missing anchor and ignores external links", () => {
    const problems = checkLinks(
      "README.md",
      "[x](./no-such-file.md) [y](./SECURITY.md#no-such-heading) [z](https://example.com/a)\n",
    );
    assert.equal(problems.length, 2, problems.join("\n"));
  });

  it("reports unknown pnpm scripts, setup modes and flags, paths, services and crates", () => {
    const doc = [
      "```bash",
      "pnpm no-such-script",
      "pnpm dev",
      "./setup.sh quickstart --no-such-flag",
      "./setup.sh quickstart --port 9000",
      "./setup.sh nonsense",
      "bash deployments/no-such.sh",
      "cd deployments/aio/community",
      "docker compose exec -T no-such-service true",
      "docker compose exec -T open-dash-db true",
      "```",
      "```bash",
      "git clone https://github.com/The-AI-Republic/pi-dash.git my-checkout",
      "cd my-checkout",
      "bash deployments/quickstart/quickstart.sh",
      "cd rust-api && cargo test -p no-such-crate",
      "```",
      "Run `pnpm no-such-inline`.",
    ].join("\n");
    const problems = checkCommands("TEST.md", doc);
    const expected = [
      "no-such-script",
      "--no-such-flag",
      '"nonsense"',
      "deployments/no-such.sh",
      "no-such-service",
      "no-such-crate",
      "no-such-inline",
    ];
    for (const needle of expected)
      assert.ok(
        problems.some((p) => p.includes(needle)),
        `not reported: ${needle}\n${problems.join("\n")}`,
      );
    assert.equal(problems.length, expected.length, problems.join("\n"));
  });

  it("reports a missing root-relative link and a malformed %-escape instead of throwing", () => {
    assert.deepEqual(
      checkLinks("deployments/aio/community/README.md", "[x](/SECURITY.md)\n"),
      [],
    );
    const problems = checkLinks(
      "README.md",
      "[x](/no-such-file.md) [y](./bad%zz.md)\n",
    );
    assert.equal(problems.length, 2, problems.join("\n"));
  });

  it("reports globs in missing directories and paths relative to a cd", () => {
    const doc = [
      "```bash",
      "node --test deployments/no-such-dir/*.test.mjs",
      "node --test deployments/checks/*.test.mjs",
      "cd apps/api",
      "python -m pytest pi_dash/no-such-tests",
      "python -m pytest pi_dash",
      "```",
    ].join("\n");
    const problems = checkCommands("TEST.md", doc);
    for (const needle of ["deployments/no-such-dir", "pi_dash/no-such-tests"])
      assert.ok(
        problems.some((p) => p.includes(needle)),
        `not reported: ${needle}\n${problems.join("\n")}`,
      );
    assert.equal(problems.length, 2, problems.join("\n"));
  });

  it("leaves placeholders and output paths alone", () => {
    const doc =
      '```bash\npnpm --filter <pkg> typecheck\ncat x > deployments/out.txt\ndocker compose -f "$FILE" up\n```\n';
    assert.deepEqual(checkCommands("TEST.md", doc), []);
  });
});
