// Copyright (c) Pi Dash contributors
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
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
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
      fence = { marker: open[1], lang: open[2].toLowerCase(), start: index + 1, lines: [] };
    } else if (fence !== null && line.trim().startsWith(fence.marker[0].repeat(fence.marker.length))) {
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
  return heading
    .replace(/<[^>]+>/g, "")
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
    for (const match of line.matchAll(/<a\s+(?:name|id)="([^"]+)"/g)) anchors.add(match[1]);
  }
  return anchors;
}

/** Relative link targets in prose: markdown links, images, href= and src=/srcset=. */
export function linksOf(text) {
  const links = [];
  for (const { line, text: content } of splitMarkdown(text).prose) {
    const stripped = content.replace(/`[^`]*`/g, "");
    for (const match of stripped.matchAll(/!?\[[^\]]*\]\(\s*<?([^)\s>]+)>?(?:\s+"[^"]*")?\s*\)/g)) {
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
    const targetRel = pathPart === "" ? docRel : posix.normalize(posix.join(docDir, decodeURI(pathPart)));
    const abs = join(root, targetRel);
    if (targetRel.startsWith("..") || !existsSync(abs)) {
      problems.push(`${docRel}:${line}: link target ${target} does not exist`);
      continue;
    }
    if (anchor !== undefined && anchor !== "") {
      if (!targetRel.endsWith(".md") || statSync(abs).isDirectory()) {
        problems.push(`${docRel}:${line}: anchor #${anchor} on a file that is not markdown (${target})`);
      } else if (!anchorsOf(read(targetRel)).has(anchor)) {
        problems.push(`${docRel}:${line}: ${targetRel} has no heading for #${anchor}`);
      }
    }
  }
  return problems;
}

// ---------------------------------------------------------------- commands

const SHELL_LANGS = new Set(["bash", "sh", "shell", "console", "zsh"]);
// Inline code in prose is checked when it starts like one of these commands.
const INLINE_COMMAND = /^(pnpm|\.\/setup\.sh|docker compose|cargo|node|python3?|bash)\s/;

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
          const positional = words.slice(2).filter((word) => !word.startsWith("-"));
          cloneDir = positional[1] ?? posix.basename(positional[0] ?? "").replace(/\.git$/, "");
          continue;
        }
        if (words[0] === "cd" && words.length === 2) {
          if (words[1] === cloneDir) cwd = ".";
          else cwd = isLiteral(words[1]) && cwd !== null ? posix.normalize(posix.join(cwd, words[1])) : null;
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
          if (words.length > 0) commands.push({ line, words, cwd: ".", inline: true });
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
    } else if (ch === ";" || ch === "|" || (ch === "&" && command[i + 1] === "&")) {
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
  while (words.length > 0 && /^[A-Za-z_][A-Za-z0-9_]*=/.test(words[0])) words.shift();
  return words;
}

/** A word with no placeholder or expansion, so it can be checked as written. */
const isLiteral = (word) => !/[<>$`{}*[\]]/.test(word) && word !== "...";

// Directories at the repository root a command path can start with.
const REPO_DIRS = new Set(
  readdirSync(root, { withFileTypes: true })
    .filter((entry) => entry.isDirectory() && !entry.name.startsWith(".") && entry.name !== "node_modules")
    .map((entry) => entry.name)
);

/** A word that names a repository path: starts in a top-level directory, or is ./x / x.sh-like. */
function looksLikeRepoPath(word) {
  if (!isLiteral(word) || word.includes("=") || word.startsWith("-") || /^[a-z]+:\/\//.test(word)) return false;
  if (word.startsWith("./") || word.startsWith("../")) return true;
  const first = word.split("/")[0];
  return word.includes("/") && REPO_DIRS.has(first);
}

function packageJsonByName() {
  const byName = new Map([["", JSON.parse(read("package.json"))]]);
  for (const group of ["apps", "packages"]) {
    for (const entry of readdirSync(join(root, group), { withFileTypes: true })) {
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
  if (pkg === undefined) return `pnpm --filter ${filter}: no workspace package by that name`;
  if (script === "turbo") {
    const runIndex = rest.indexOf("run");
    const task = runIndex === -1 ? undefined : rest[runIndex + 1];
    if (task !== undefined && isLiteral(task) && !turboTasks.has(task)) return `turbo.json has no task "${task}"`;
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
  for (const match of setup.matchAll(/"\$\{1:-\}"\s*=\s*"([\w-]+)"/g)) modes.set(match[1], new Set());
  const quickstart = "deployments/quickstart/quickstart.sh";
  if (modes.has("quickstart") && existsSync(join(root, quickstart))) {
    for (const match of read(quickstart).matchAll(/^\s*((?:-[\w-]+\|?)+)\)/gm)) {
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
    if (flag.startsWith("-") && !modes.get(mode).has(flag)) return `./setup.sh ${mode} does not accept ${flag}`;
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

const COMPOSE_VALUE_FLAGS = new Set(["-f", "--file", "-p", "--project-name", "--env-file", "--profile"]);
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
const MANY_SERVICES = new Set(["up", "stop", "start", "restart", "logs", "pull", "rm", "kill", "create", "ps"]);

function checkCompose(words, cwd) {
  let file = null;
  let i = 2;
  for (; i < words.length; i++) {
    if (words[i] === "-f" || words[i] === "--file") file = words[i + 1];
    if (COMPOSE_VALUE_FLAGS.has(words[i])) i++;
    else if (!words[i].startsWith("-")) break;
  }
  const sub = words[i];
  if (sub === undefined || (!ONE_SERVICE.has(sub) && !MANY_SERVICES.has(sub))) return null;
  if (cwd === null) return null;
  const fileRel = file === null ? posix.join(cwd, "docker-compose.yml") : posix.join(cwd, file);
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
        .map((w) => w.split(":")[0])
    );
  const missing = named.filter((name) => isLiteral(name) && !services.has(name));
  return missing.length === 0 ? null : `${fileRel} has no service ${missing.join(", ")}`;
}

/** Package names of the cargo workspace (or crate) rooted at dirRel. */
function cargoPackages(dirRel) {
  const names = new Set();
  const visit = (dir, depth) => {
    const manifest = join(dir, "Cargo.toml");
    if (existsSync(manifest)) {
      const match = /\[package\][^[]*?\bname\s*=\s*"([^"]+)"/s.exec(readFileSync(manifest, "utf8"));
      if (match !== null) names.add(match[1]);
    }
    if (depth === 0) return;
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      if (entry.isDirectory() && !["target", "node_modules", ".git"].includes(entry.name))
        visit(join(dir, entry.name), depth - 1);
    }
  };
  visit(join(root, dirRel), 3);
  return names;
}

function checkCargo(words, cwd) {
  if (cwd === null) return null;
  for (let i = 1; i < words.length; i++) {
    if ((words[i] === "-p" || words[i] === "--package") && isLiteral(words[i + 1] ?? "")) {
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
  const turboTasks = new Set(Object.keys(JSON.parse(read("turbo.json")).tasks ?? {}));
  const modes = setupModes();
  for (const { line, words, cwd, inline } of commandsOf(text)) {
    const where = `${docRel}:${line}`;
    let problem = null;
    if (words[0] === "pnpm") problem = checkPnpm(words, packages, turboTasks);
    else if (words[0] === "./setup.sh" || words[0] === "setup.sh") problem = checkSetup(words, modes);
    // Inline code has no compose file or cwd to check service names against.
    else if (words[0] === "docker" && words[1] === "compose" && !inline) problem = checkCompose(words, cwd);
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
      if (index > 0 && (previous === ">" || previous === "-o" || previous === "--output")) return;
      if (word === "." || word === "..") return;
      if (!looksLikeRepoPath(word)) return;
      const rel = posix.normalize(posix.join(cwd, word));
      if (rel.startsWith("..") || !existsSync(join(root, rel))) {
        problems.push(`${where}: ${word} does not exist${cwd === "." ? "" : ` (from ${cwd})`}`);
      }
    });
  }
  return problems;
}

// ---------------------------------------------------------------- content

/** Text of a level-2 section (heading line excluded), or null. */
export function section(text, headingPattern) {
  const lines = text.split("\n");
  const start = lines.findIndex((line) => /^##\s/.test(line) && headingPattern.test(line));
  if (start === -1) return null;
  const end = lines.findIndex((line, index) => index > start && /^##\s/.test(line));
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
      `the Installation section never runs ./setup.sh quickstart (commands: ${commands.join("; ")})`
    );
    const firstSetup = commands.findIndex((command) => command.startsWith("./setup.sh"));
    assert.equal(commands[firstSetup], "./setup.sh quickstart", "the first setup.sh call is not the quickstart");
    assert.ok(
      !/docker compose -f docker-compose-local\.yml/.test(install),
      "contributor setup belongs in CONTRIBUTING.md"
    );
  });

  it("README links the AIO data migration guide", () => {
    assert.ok(
      linksOf(read("README.md")).some(({ target }) => target.includes("deployments/aio/community/MIGRATING.md")),
      "README does not link deployments/aio/community/MIGRATING.md"
    );
  });

  it("CONTRIBUTING: development setup, checks and tests for each part of the repo", () => {
    const text = read("CONTRIBUTING.md");
    const commands = commandsOf(text).map(({ words }) => words.join(" "));
    for (const expected of ["./setup.sh", "pnpm dev", "pnpm check", "pnpm fix", "cargo fmt --all --check"]) {
      assert.ok(
        commands.some((command) => command.startsWith(expected)),
        `CONTRIBUTING.md never runs ${expected}`
      );
    }
  });

  it("SECURITY: says which versions get security fixes", () => {
    const supported = section(read("SECURITY.md"), /Supported versions/i);
    assert.notEqual(supported, null, "SECURITY.md has no Supported versions section");
    assert.match(supported, /^\|.*\|\s*$/m, "the Supported versions section has no table");
    for (const component of [/pidash-v/, /platform-v/]) assert.match(supported, component);
  });

  it("AIO migration guide: covers the database, the uploads and the secret key", () => {
    const text = read("deployments/aio/community/MIGRATING.md");
    for (const topic of [/pg_dump/, /pg_restore|psql/, /mc mirror/, /SECRET_KEY/]) assert.match(text, topic);
  });
});

// ---------------------------------------------------------------- self-tests

describe("checker", () => {
  it("computes GitHub heading ids", () => {
    assert.equal(slug("🚀 Installation"), "-installation");
    assert.equal(
      slug("Installing a specific version (pinning / prereleases)"),
      "installing-a-specific-version-pinning--prereleases"
    );
    assert.equal(slug("Use `pnpm check`"), "use-pnpm-check");
    assert.deepEqual([...anchorsOf("# A\n## A\n```\n# not a heading\n```\n")], ["a", "a-1"]);
  });

  it("reports a missing file, a missing anchor and ignores external links", () => {
    const problems = checkLinks(
      "README.md",
      "[x](./no-such-file.md) [y](./SECURITY.md#no-such-heading) [z](https://example.com/a)\n"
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
      "docker compose exec -T pi-dash-db true",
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
        `not reported: ${needle}\n${problems.join("\n")}`
      );
    assert.equal(problems.length, expected.length, problems.join("\n"));
  });

  it("leaves placeholders and output paths alone", () => {
    const doc =
      '```bash\npnpm --filter <pkg> typecheck\ncat x > deployments/out.txt\ndocker compose -f "$FILE" up\n```\n';
    assert.deepEqual(checkCommands("TEST.md", doc), []);
  });
});
