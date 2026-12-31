// Tests for the opendash skill package: the installer, and that the skill's
// documentation only names `pidash` commands the CLI source actually defines.
//
// Run with `npm test` from `skill/` (Node's built-in test runner, no deps).

import { test } from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const SKILL_PKG_DIR = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const SKILL_DIR = join(SKILL_PKG_DIR, "opendash");
const INSTALLER = join(SKILL_PKG_DIR, "install.mjs");
const CLI_SRC_DIR = resolve(SKILL_PKG_DIR, "..", "runner", "src", "cli");
const SKILL_DOCS = [join(SKILL_DIR, "SKILL.md")];

function runInstaller(args, homes) {
  return spawnSync(process.execPath, [INSTALLER, ...args], {
    encoding: "utf8",
    env: { ...process.env, CLAUDE_HOME: homes.claude, CODEX_HOME: homes.codex },
  });
}

function withTempHomes(fn) {
  const root = mkdtempSync(join(tmpdir(), "pidash-skill-test-"));
  try {
    return fn({ claude: join(root, "claude"), codex: join(root, "codex") });
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

test("--all installs the skill into both agents", () => {
  withTempHomes((homes) => {
    const result = runInstaller(["--all"], homes);

    assert.equal(result.status, 0, result.stderr);
    for (const home of [homes.claude, homes.codex]) {
      const installed = join(home, "skills", "opendash");
      assert.equal(
        readFileSync(join(installed, "SKILL.md"), "utf8"),
        readFileSync(join(SKILL_DIR, "SKILL.md"), "utf8")
      );
      // NEWPIDASH-320: the workflows reference is deleted; the thin skill
      // points at `pidash docs` instead. Stale copies must not survive.
      assert.ok(!existsSync(join(installed, "references")));
    }
  });
});

test("the installed skill is thin (SKILL.md <= 2 KB, no references)", () => {
  withTempHomes((homes) => {
    const result = runInstaller(["--all"], homes);
    assert.equal(result.status, 0, result.stderr);

    const installed = readFileSync(join(homes.claude, "skills", "opendash", "SKILL.md"), "utf8");
    assert.ok(
      Buffer.byteLength(installed, "utf8") <= 2048,
      `installed SKILL.md is ${Buffer.byteLength(installed, "utf8")} bytes; keep it <= 2 KB`
    );
    // First body line: inside an Open Dash agent run the prompt already has
    // the CLI instructions, so no further references should be loaded.
    const body = installed.split(/^---\r?\n[\s\S]*?\r?\n---\r?\n/)[1] ?? installed;
    const firstLine = body.trimStart().split("\n")[0];
    assert.match(firstLine, /If `OPENDASH_RUN_ID` is set you are inside an Open Dash agent run/);
    assert.match(installed, /pidash docs <topic>/);
  });
});

test("the Codex manifest is installed for Codex only", () => {
  withTempHomes((homes) => {
    runInstaller(["--all"], homes);

    assert.ok(existsSync(join(homes.codex, "skills", "opendash", "agents", "openai.yaml")));
    assert.ok(!existsSync(join(homes.claude, "skills", "opendash", "agents")));
  });
});

test("a single-target flag leaves the other agent untouched", () => {
  withTempHomes((homes) => {
    const result = runInstaller(["--claude-code"], homes);

    assert.equal(result.status, 0, result.stderr);
    assert.ok(existsSync(join(homes.claude, "skills", "opendash", "SKILL.md")));
    assert.ok(!existsSync(homes.codex));
  });
});

test("reinstalling replaces stale files and removes the legacy skill folders", () => {
  withTempHomes((homes) => {
    const skillsDir = join(homes.claude, "skills");
    const staleFile = join(skillsDir, "opendash", "stale.md");
    const staleRef = join(skillsDir, "opendash", "references", "pidash-workflows.md");
    const legacyDir = join(skillsDir, "pi-dash");
    // The name before the Open Dash rename: an install must not leave the
    // old skill beside the new one.
    const previousDir = join(skillsDir, "pidash");
    mkdirSync(previousDir, { recursive: true });
    writeFileSync(join(previousDir, "SKILL.md"), "---\nname: pidash\n---\n");
    mkdirSync(dirname(staleFile), { recursive: true });
    writeFileSync(staleFile, "left over from an older install");
    mkdirSync(dirname(staleRef), { recursive: true });
    writeFileSync(staleRef, "left over from the pre-thin skill");
    mkdirSync(legacyDir, { recursive: true });

    const result = runInstaller(["--claude-code"], homes);

    assert.equal(result.status, 0, result.stderr);
    assert.ok(!existsSync(staleFile));
    assert.ok(!existsSync(staleRef));
    assert.ok(!existsSync(join(skillsDir, "opendash", "references")));
    assert.ok(!existsSync(legacyDir));
    assert.ok(!existsSync(previousDir));
    assert.ok(existsSync(join(skillsDir, "opendash", "SKILL.md")));
  });
});

test("an unknown flag fails without installing anything", () => {
  withTempHomes((homes) => {
    const result = runInstaller(["--nope"], homes);

    assert.equal(result.status, 1);
    assert.match(result.stderr, /unknown flag/);
    assert.ok(!existsSync(homes.claude));
  });
});

test("no target flag on a non-interactive stdin fails with guidance", () => {
  withTempHomes((homes) => {
    const result = runInstaller([], homes);

    assert.equal(result.status, 1);
    assert.match(result.stderr, /--all, --claude-code, or --codex/);
  });
});

test("SKILL.md frontmatter names the skill and describes when to use it", () => {
  const text = readFileSync(join(SKILL_DIR, "SKILL.md"), "utf8");
  const frontmatter = text.match(/^---\r?\n([\s\S]*?)\r?\n---\r?\n/)?.[1] ?? "";

  assert.match(frontmatter, /^name: opendash$/m);
  const description = frontmatter.match(/^description: (.+)$/m)?.[1] ?? "";
  assert.ok(description.length > 0, "description is missing");
  assert.ok(description.length <= 1024, `description is ${description.length} chars; keep it <= 1024`);
});

test("the package ships the skill folder", () => {
  const pkg = JSON.parse(readFileSync(join(SKILL_PKG_DIR, "package.json"), "utf8"));

  assert.ok(pkg.files.includes("opendash"));
  assert.ok(pkg.files.includes("install.mjs"));
  assert.equal(pkg.dependencies, undefined, "the installer must stay dependency-free");
});

// --- Skill docs vs. the CLI source -----------------------------------------

// Top-level command -> the clap source file that defines its subcommands.
// `null` means the command takes no subcommand worth checking.
const COMMAND_SOURCES = {
  issue: "issue.rs",
  comment: "comment.rs",
  label: "label.rs",
  page: "page.rs",
  state: "state.rs",
  project: "project.rs",
  context: "context.rs",
  workpad: "workpad.rs",
  workspace: "workspace.rs",
  scheduler: "scheduler.rs",
  run: "run_cmd.rs",
  docs: "docs.rs",
  config: "config_cmd.rs",
  auth: "auth/mod.rs",
  ai: null,
  update: null,
  doctor: null,
  runner: null,
};

const toVariant = (kebab) =>
  kebab
    .split("-")
    .map((part) => part[0].toUpperCase() + part.slice(1))
    .join("");

function definesVariant(sourceFile, variant) {
  const source = readFileSync(join(CLI_SRC_DIR, sourceFile), "utf8");
  return new RegExp(`^\\s+${variant}\\s*[({,]`, "m").test(source);
}

// Every `pidash <command> [<subcommand>]` mention in the skill docs.
function mentionedCommands() {
  const mentions = new Set();
  for (const doc of SKILL_DOCS) {
    const text = readFileSync(doc, "utf8");
    for (const match of text.matchAll(/\bpidash ([a-z][a-z-]*)(?: ([a-z][a-z-]*))?/g)) {
      const [, command, maybeSub] = match;
      if (!(command in COMMAND_SOURCES)) {
        mentions.add(command);
        continue;
      }
      const hasSubcommands = COMMAND_SOURCES[command] !== null;
      mentions.add(hasSubcommands && maybeSub ? `${command} ${maybeSub}` : command);
    }
  }
  return [...mentions].toSorted();
}

test("every pidash command the skill mentions exists in the CLI source", () => {
  const unknown = [];

  for (const mention of mentionedCommands()) {
    const [command, sub] = mention.split(" ");
    if (!(command in COMMAND_SOURCES)) {
      unknown.push(`pidash ${mention} (unknown top-level command)`);
      continue;
    }
    const sourceFile = COMMAND_SOURCES[command];
    if (sourceFile === null || sub === undefined) continue;
    if (!definesVariant(sourceFile, toVariant(sub))) {
      unknown.push(`pidash ${mention} (no ${toVariant(sub)} in runner/src/cli/${sourceFile})`);
    }
  }

  assert.deepEqual(unknown, []);
});

test("the command check actually finds commands to check", () => {
  const mentions = mentionedCommands();

  assert.ok(mentions.includes("issue create"));
  assert.ok(mentions.includes("comment add"));
  assert.ok(mentions.includes("docs"));
  // Thin skill (NEWPIDASH-320): core commands plus the `pidash docs`
  // pointer — far fewer mentions than the old manual, but never zero.
  assert.ok(mentions.length > 10, `only found ${mentions.length} command mentions`);
});

// Every `--flag` the skill docs mention must be declared somewhere in the CLI
// source: either as an explicit `long = "flag"` or as a clap field named
// `flag` in snake_case. Coarser than per-command checking, but it catches a
// flag that was renamed or removed.
function declaredFlags() {
  const flags = new Set(["help", "version"]);
  for (const file of readdirSync(CLI_SRC_DIR, { recursive: true })) {
    if (!String(file).endsWith(".rs")) continue;
    const source = readFileSync(join(CLI_SRC_DIR, String(file)), "utf8");
    for (const match of source.matchAll(/long\s*=\s*"([a-z][a-z0-9-]*)"/g)) flags.add(match[1]);
    for (const match of source.matchAll(/^\s+(?:pub(?:\([a-z]+\))? )?([a-z][a-z0-9_]*):/gm)) {
      flags.add(match[1].replaceAll("_", "-"));
    }
  }
  return flags;
}

test("every flag the skill mentions is declared in the CLI source", () => {
  const declared = declaredFlags();
  const mentioned = new Set();
  for (const doc of SKILL_DOCS) {
    for (const match of readFileSync(doc, "utf8").matchAll(/(?<![\w-])--([a-z][a-z0-9-]*)/g)) {
      mentioned.add(match[1]);
    }
  }

  const undeclared = [...mentioned].filter((flag) => !declared.has(flag)).toSorted();

  // Thin skill (NEWPIDASH-320): fewer flags than the old manual, but the
  // core ones must still be mentioned and every mention must be real.
  assert.ok(mentioned.has("project"));
  assert.ok(mentioned.has("body-file"));
  assert.ok(mentioned.size > 5, `only found ${mentioned.size} flag mentions`);
  assert.deepEqual(undeclared, []);
});
