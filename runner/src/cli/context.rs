// Copyright (c) 2023-present AI Republic, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

//! `opendash context …` subcommands and the two-tier `context.md` files.
//!
//! There are two context files, written at different scopes:
//!
//! - **Machine-level** `~/.opendash/context.md` (see [`Paths::machine_context_path`]):
//!   every project in every workspace this dev machine is bound to, keyed by
//!   workspace slug. Written on `auth login`, `runner add`, daemon workspace
//!   resolution, and `opendash context refresh`. This is the lookup table for
//!   "what else exists in this workspace".
//! - **Per-working-dir** `<working_dir>/.opendash/context.md`: the single
//!   project this working dir belongs to. This is authoritative for "which
//!   project am I working in".
//!
//! When only the legacy `.pidash/` folder exists, the shared work-folder helper
//! copies it to `.opendash/` first and leaves `.pidash/` untouched.
//!
//! Both carry a `scope`, a `generated_at` RFC 3339 UTC stamp, and each project
//! carries a `repo_url`. The front-matter is parsed by one hand-rolled,
//! indentation-aware line scanner ([`scan_front_matter`]) shared by both
//! documents; adding a field is one line in the struct and one arm in
//! [`apply_project_field`]. The scanner tolerates missing keys so files already
//! on disk (no `scope` / `generated_at` / `repo_url`) keep parsing.
//!
//! [`Paths::machine_context_path`]: crate::util::paths::Paths::machine_context_path

use std::fs;
use std::path::{Path, PathBuf};

use chrono::{SecondsFormat, Utc};
use clap::{Args, Subcommand};
use serde::Serialize;

use crate::api_client::{ApiClient, CliEnv, CliError, EXIT_INVALID, EXIT_UNKNOWN, report_error};
use crate::util::work_folder;

use super::project::{ProjectRow, get_project, list_projects, resolve_project};

#[derive(Debug, Args)]
pub struct ContextArgs {
    #[command(subcommand)]
    pub command: ContextCommand,
}

#[derive(Debug, Subcommand)]
pub enum ContextCommand {
    /// Write the per-working-dir .opendash/context.md for a project.
    Init(InitArgs),
    /// Rewrite the machine-level ~/.opendash/context.md for the bound workspace.
    Refresh,
}

#[derive(Debug, Args)]
pub struct InitArgs {
    /// Project identifier (slug like `ENG`) or project UUID.
    #[arg(long)]
    pub project: String,

    /// Local workspace directory. Defaults to the current directory.
    #[arg(long)]
    pub workspace: Option<PathBuf>,
}

/// One repository of a project's merged list, as recorded in the
/// context files (NEWPIDASH-414). Old files with only `repo_url` parse
/// with an empty list.
#[derive(Debug, Clone, Default, Serialize)]
struct ContextRepo {
    url: String,
    provider: String,
    base_branch: String,
}

#[derive(Debug, Clone, Default, Serialize)]
struct ContextProject {
    id: String,
    identifier: String,
    name: String,
    description: String,
    repo_url: String,
    repos: Vec<ContextRepo>,
    is_default: bool,
}

/// A working-dir `context.md`: the one project this directory belongs to.
#[derive(Debug, Clone, Default)]
struct ProjectDoc {
    workspace_slug: String,
    default_project_id: String,
    generated_at: String,
    projects: Vec<ContextProject>,
}

/// One workspace entry inside the machine-level document.
#[derive(Debug, Clone, Default)]
struct MachineWorkspace {
    slug: String,
    default_project_id: String,
    projects: Vec<ContextProject>,
}

/// The machine-level `context.md`: every workspace this machine is bound to.
#[derive(Debug, Clone, Default)]
struct MachineDoc {
    generated_at: String,
    workspaces: Vec<MachineWorkspace>,
}

pub async fn run(args: ContextArgs, paths: &crate::util::paths::Paths) -> i32 {
    let env = match CliEnv::resolve(paths) {
        Ok(e) => e,
        Err(e) => return report_error(&e),
    };
    let client = match ApiClient::new(env) {
        Ok(c) => c,
        Err(e) => return report_error(&CliError::new(EXIT_UNKNOWN, format!("{e}"))),
    };

    let result = match args.command {
        ContextCommand::Init(a) => cmd_init(&client, a).await,
        ContextCommand::Refresh => cmd_refresh(paths, &client).await,
    };
    match result {
        Ok(()) => 0,
        Err(e) => report_error(&e),
    }
}

/// Resolve a project for `context.md`: the detail endpoint carries the
/// project's `project_context` (PDASHOSS01-294), which the list projection
/// omits; an older server or a miss falls back to the list resolver.
async fn resolve_project_for_context(
    client: &ApiClient,
    project_ref: &str,
) -> Result<ProjectRow, CliError> {
    match get_project(client, project_ref).await {
        Ok(project) => Ok(project),
        Err(_) => resolve_project(client, project_ref).await,
    }
}

/// Write `<workspace_dir>/.opendash/context.md` scoped to a single project, and
/// best-effort exclude `.opendash/` and `.pidash/` from git before creating or
/// copying `.opendash/`. Callers: `runner add` and the daemon after it resolves
/// a workspace. Also best-effort rewrites the machine-level
/// `~/.opendash/context.md` for the bound workspace, so both triggers keep it
/// fresh; a failure there never fails the working-dir write.
pub async fn write_context_for_project(
    paths: &crate::util::paths::Paths,
    workspace_dir: &Path,
    project_ref: &str,
) -> Result<PathBuf, CliError> {
    let env = CliEnv::resolve(paths)?;
    let client = ApiClient::new(env).map_err(|e| CliError::new(EXIT_UNKNOWN, format!("{e}")))?;
    let project = resolve_project_for_context(&client, project_ref).await?;
    let path = write_project_context_file(workspace_dir, &client.env.workspace_slug, &project)?;
    if let Err(err) = write_machine_context(paths, &client).await {
        tracing::debug!(error = %err, "could not refresh machine-level context.md");
    }
    Ok(path)
}

/// Rewrite `~/.opendash/context.md` for the currently-bound workspace, listing
/// all of its projects. Upserts this workspace into the file by slug, leaving
/// other workspaces intact. Resolves its own API client from `paths`; used by
/// `auth login` (best-effort) where no client is threaded in.
pub async fn write_machine_context_for_paths(
    paths: &crate::util::paths::Paths,
) -> Result<PathBuf, CliError> {
    let env = CliEnv::resolve(paths)?;
    let client = ApiClient::new(env).map_err(|e| CliError::new(EXIT_UNKNOWN, format!("{e}")))?;
    write_machine_context(paths, &client).await
}

async fn cmd_init(client: &ApiClient, args: InitArgs) -> Result<(), CliError> {
    if args.project.trim().is_empty() {
        return Err(CliError::new(EXIT_INVALID, "--project must not be empty"));
    }
    let workspace = match args.workspace {
        Some(p) => p,
        None => std::env::current_dir().map_err(|e| {
            CliError::new(EXIT_UNKNOWN, format!("resolving current directory: {e}"))
        })?,
    };
    let project = resolve_project_for_context(client, &args.project).await?;
    let path = write_project_context_file(&workspace, &client.env.workspace_slug, &project)?;
    println!("{}", serde_json::json!({"path": path, "project": project}));
    Ok(())
}

async fn cmd_refresh(
    paths: &crate::util::paths::Paths,
    client: &ApiClient,
) -> Result<(), CliError> {
    let path = write_machine_context(paths, client).await?;
    println!(
        "{}",
        serde_json::json!({"path": path, "workspace": client.env.workspace_slug})
    );
    Ok(())
}

/// Write the working-dir document. This **replaces** the file wholesale: a
/// working dir belongs to exactly one project, so there is nothing to preserve
/// and nothing accumulates.
fn write_project_context_file(
    workspace_dir: &Path,
    workspace_slug: &str,
    project: &ProjectRow,
) -> Result<PathBuf, CliError> {
    // Best-effort: exclude both `.opendash/` and `.pidash/` from git BEFORE
    // creating or copying `.opendash/` so agents can't commit the new folder by
    // accident, without touching the tracked `.gitignore`.
    if let Err(err) = exclude_pidash_from_git(workspace_dir) {
        tracing::debug!(error = %err, "could not add .opendash/ and .pidash/ to git exclude");
    }
    let work_dir = work_folder::ensure_work_folder(workspace_dir).map_err(|e| {
        CliError::new(
            EXIT_UNKNOWN,
            format!(
                "creating {:?}: {e}",
                work_folder::work_folder(workspace_dir)
            ),
        )
    })?;
    let path = work_dir.join("context.md");
    let doc = ProjectDoc {
        workspace_slug: workspace_slug.to_string(),
        default_project_id: project.id.clone(),
        generated_at: now_stamp(),
        projects: vec![ContextProject::from(project)],
    };
    fs::write(&path, render_project_context(&doc))
        .map_err(|e| CliError::new(EXIT_UNKNOWN, format!("writing {:?}: {e}", path)))?;
    Ok(path)
}

async fn write_machine_context(
    paths: &crate::util::paths::Paths,
    client: &ApiClient,
) -> Result<PathBuf, CliError> {
    let mut projects = list_projects(client).await?;
    // PDASHOSS01-294: the list projection omits `project_context`; read each
    // project's detail so the machine-level context carries it like the
    // working-dir file. A detail miss keeps the list row's fallback.
    for project in &mut projects {
        if let Ok(detail) = get_project(client, &project.id).await {
            project.project_context = detail.project_context;
            project.settings = detail.settings;
        }
    }
    let default_project_id = projects
        .iter()
        .find(|p| p.is_default)
        .map(|p| p.id.clone())
        .unwrap_or_default();
    let workspace = MachineWorkspace {
        slug: client.env.workspace_slug.clone(),
        default_project_id,
        projects: projects.iter().map(ContextProject::from).collect(),
    };
    write_machine_context_workspace(paths, workspace)
}

fn write_machine_context_workspace(
    paths: &crate::util::paths::Paths,
    workspace: MachineWorkspace,
) -> Result<PathBuf, CliError> {
    let dir = paths.ensure_machine_context_dir().map_err(|e| {
        CliError::new(
            EXIT_UNKNOWN,
            format!("creating {:?}: {e}", paths.machine_context_dir),
        )
    })?;
    let path = dir.join("context.md");
    let mut doc = fs::read_to_string(&path)
        .ok()
        .map(|body| parse_machine_context(&body))
        .unwrap_or_default();
    upsert_workspace(&mut doc.workspaces, workspace);
    doc.generated_at = now_stamp();
    write_replacing(&path, &render_machine_context(&doc))
        .map_err(|e| CliError::new(EXIT_UNKNOWN, format!("writing {:?}: {e}", path)))?;
    Ok(path)
}

/// Write `body` to a sibling temp file and rename it over `path`. The machine
/// file is shared by every runner on the machine and rewritten on each
/// workspace resolution, so a plain truncate-then-write could let an agent (or
/// a concurrent writer's read-modify-write) see a half-written document.
fn write_replacing(path: &Path, body: &str) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let tmp = path.with_extension(format!(
        "md.{}.{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(&tmp, body)?;
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

impl From<&ProjectRow> for ContextProject {
    fn from(project: &ProjectRow) -> Self {
        Self {
            id: project.id.clone(),
            identifier: project.identifier.clone(),
            name: project.name.clone(),
            // PDASHOSS01-294: the agent-facing context replaces the
            // description in context.md, falling back while unset.
            description: project.agent_context(),
            repo_url: project.repo_url.clone(),
            repos: project
                .repos
                .iter()
                .map(|repo| ContextRepo {
                    url: repo.url.clone(),
                    provider: repo.provider.clone(),
                    base_branch: repo.base_branch.clone().unwrap_or_default(),
                })
                .collect(),
            is_default: project.is_default,
        }
    }
}

fn upsert_workspace(workspaces: &mut Vec<MachineWorkspace>, workspace: MachineWorkspace) {
    if let Some(existing) = workspaces.iter_mut().find(|w| w.slug == workspace.slug) {
        *existing = workspace;
    } else {
        workspaces.push(workspace);
    }
}

fn now_stamp() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

fn render_project_context(doc: &ProjectDoc) -> String {
    let mut out = format!(
        "---\nscope: \"project\"\nworkspace_slug: {}\ndefault_project_id: {}\ngenerated_at: {}\nprojects:\n",
        yaml_string(&doc.workspace_slug),
        yaml_string(&doc.default_project_id),
        yaml_string(&doc.generated_at),
    );
    for project in &doc.projects {
        render_project_block(&mut out, project, "  ");
    }
    out.push_str(
        "---\n\n# Open Dash Workspace Context\n\n\
         This working directory is linked to the Open Dash project above. For the \
         full list of projects in this and other workspaces on this machine, see \
         the machine-level `~/.opendash/context.md`.\n",
    );
    out
}

fn render_machine_context(doc: &MachineDoc) -> String {
    let mut out = format!(
        "---\nscope: \"machine\"\ngenerated_at: {}\nworkspaces:\n",
        yaml_string(&doc.generated_at),
    );
    for workspace in &doc.workspaces {
        out.push_str(&format!(
            "  - slug: {}\n    default_project_id: {}\n    projects:\n",
            yaml_string(&workspace.slug),
            yaml_string(&workspace.default_project_id),
        ));
        for project in &workspace.projects {
            render_project_block(&mut out, project, "      ");
        }
    }
    out.push_str(
        "---\n\n# Open Dash Machine Context\n\n\
         Every Open Dash project in each workspace this machine is bound to. Use it \
         to look up projects other than the one in the current working directory's \
         `.opendash/context.md`.\n",
    );
    out
}

/// Render one project as a YAML list item. `item_indent` is the indentation of
/// the opening `- id:` line; fields are indented two spaces further.
fn render_project_block(out: &mut String, project: &ContextProject, item_indent: &str) {
    let field_indent = format!("{item_indent}  ");
    out.push_str(&format!(
        "{item_indent}- id: {}\n",
        yaml_string(&project.id)
    ));
    out.push_str(&format!(
        "{field_indent}identifier: {}\n",
        yaml_string(&project.identifier)
    ));
    out.push_str(&format!(
        "{field_indent}name: {}\n",
        yaml_string(&project.name)
    ));
    out.push_str(&format!(
        "{field_indent}description: {}\n",
        yaml_string(&project.description)
    ));
    out.push_str(&format!(
        "{field_indent}repo_url: {}\n",
        yaml_string(&project.repo_url)
    ));
    if !project.repos.is_empty() {
        out.push_str(&format!("{field_indent}repos:\n"));
        for repo in &project.repos {
            out.push_str(&format!(
                "{field_indent}  - url: {}\n",
                yaml_string(&repo.url)
            ));
            out.push_str(&format!(
                "{field_indent}    provider: {}\n",
                yaml_string(&repo.provider)
            ));
            out.push_str(&format!(
                "{field_indent}    base_branch: {}\n",
                yaml_string(&repo.base_branch)
            ));
        }
    }
    out.push_str(&format!(
        "{field_indent}is_default: {}\n",
        project.is_default
    ));
}

// ---------------------------------------------------------------------------
// Parsing — one shared, indentation-aware line scanner (D4)
// ---------------------------------------------------------------------------

/// One meaningful line of the YAML front-matter, decomposed. Nesting is
/// unambiguous from `is_list_item` + `key`: `- slug:` opens a workspace,
/// `- id:` opens a project.
struct ScanLine {
    is_list_item: bool,
    key: String,
    value: String,
}

/// Scan the `---`-fenced front matter into `(is_list_item, key, value)` tuples.
/// Returns `None` when the body does not open with a `---` fence.
fn scan_front_matter(body: &str) -> Option<Vec<ScanLine>> {
    let mut lines = body.lines();
    if lines.next()? != "---" {
        return None;
    }
    let mut out = Vec::new();
    for line in lines {
        if line == "---" {
            break;
        }
        let trimmed = line.trim_start();
        if trimmed.is_empty() {
            continue;
        }
        let (rest, is_list_item) = match trimmed.strip_prefix("- ") {
            Some(after) => (after, true),
            None => (trimmed, false),
        };
        // Split on the first colon only: a value like a repo URL contains
        // colons, but the key/value boundary is always the first one and the
        // value is rendered quoted.
        let (key, value) = match rest.split_once(':') {
            Some((k, v)) => (k.trim().to_string(), parse_scalar(v)),
            None => (rest.trim().to_string(), String::new()),
        };
        out.push(ScanLine {
            is_list_item,
            key,
            value,
        });
    }
    Some(out)
}

/// Symmetric reader for the working-dir document. The working-dir write
/// replaces the file wholesale (D3), so nothing in the runner reads it back
/// today; this parser exists to round-trip the format in tests and for any
/// future reader. Kept single-sourced with the machine parser via
/// [`scan_front_matter`] / [`apply_project_field`] (D4).
#[cfg(test)]
fn parse_project_context(body: &str) -> ProjectDoc {
    let Some(lines) = scan_front_matter(body) else {
        return ProjectDoc::default();
    };
    let mut doc = ProjectDoc::default();
    let mut current: Option<ContextProject> = None;
    let mut repos_track = ReposBlock::default();

    for line in lines {
        // A `repos:` block swallows its own lines; anything else falls
        // through to the normal arms below.
        if current.is_some() && repos_track.feed(&line) {
            continue;
        }
        if line.is_list_item && line.key == "id" {
            if let Some(mut project) = current.take() {
                project.repos.extend(repos_track.take());
                doc.projects.push(project);
            }
            current = Some(ContextProject {
                id: line.value,
                ..Default::default()
            });
        } else if let Some(project) = current.as_mut() {
            project.repos.extend(repos_track.take());
            apply_project_field(project, &line.key, &line.value);
        } else {
            match line.key.as_str() {
                "workspace_slug" => doc.workspace_slug = line.value,
                "default_project_id" => doc.default_project_id = line.value,
                "generated_at" => doc.generated_at = line.value,
                _ => {}
            }
        }
    }
    if let Some(mut project) = current {
        project.repos.extend(repos_track.take());
        doc.projects.push(project);
    }
    doc
}

fn parse_machine_context(body: &str) -> MachineDoc {
    let Some(lines) = scan_front_matter(body) else {
        return MachineDoc::default();
    };
    let mut doc = MachineDoc::default();
    let mut workspace: Option<MachineWorkspace> = None;
    let mut project: Option<ContextProject> = None;
    let mut repos_track = ReposBlock::default();

    // Close the open project (if any) into the open workspace, carrying
    // its parsed `repos:` entries.
    fn flush_project(
        workspace: &mut Option<MachineWorkspace>,
        project: &mut Option<ContextProject>,
        repos: Vec<ContextRepo>,
    ) {
        if let Some(p) = project.take() {
            let mut p = p;
            p.repos.extend(repos);
            if let Some(w) = workspace.as_mut() {
                w.projects.push(p);
            }
        }
    }

    for line in lines {
        // A `repos:` block swallows its own lines; anything else falls
        // through to the normal arms below. Only inside a project —
        // nowhere else may a `repos:` block appear.
        if project.is_some() && repos_track.feed(&line) {
            continue;
        }
        if line.is_list_item && line.key == "slug" {
            flush_project(&mut workspace, &mut project, repos_track.take());
            if let Some(w) = workspace.take() {
                doc.workspaces.push(w);
            }
            workspace = Some(MachineWorkspace {
                slug: line.value,
                ..Default::default()
            });
        } else if line.is_list_item && line.key == "id" {
            flush_project(&mut workspace, &mut project, repos_track.take());
            project = Some(ContextProject {
                id: line.value,
                ..Default::default()
            });
        } else if let Some(p) = project.as_mut() {
            p.repos.extend(repos_track.take());
            apply_project_field(p, &line.key, &line.value);
        } else if let Some(w) = workspace.as_mut() {
            if line.key == "default_project_id" {
                w.default_project_id = line.value;
            }
        } else if line.key == "generated_at" {
            doc.generated_at = line.value;
        }
    }
    flush_project(&mut workspace, &mut project, repos_track.take());
    if let Some(w) = workspace {
        doc.workspaces.push(w);
    }
    doc
}

/// Apply one scalar field to a project. The single place a new project field is
/// wired into parsing.
fn apply_project_field(project: &mut ContextProject, key: &str, value: &str) {
    match key {
        "identifier" => project.identifier = value.to_string(),
        "name" => project.name = value.to_string(),
        "description" => project.description = value.to_string(),
        "repo_url" => project.repo_url = value.to_string(),
        "is_default" => project.is_default = value.eq_ignore_ascii_case("true"),
        _ => {}
    }
}

/// The multi-line `repos:` block inside one project. The scanner is flat
/// (indentation is ignored), so the block is tracked as state: a `repos:`
/// line opens it, each `- url:` line starts an entry, `provider:` /
/// `base_branch:` lines fill the open entry, and any other line closes
/// it. Files written before the list existed never open the block and
/// keep parsing with an empty list.
#[derive(Debug, Default)]
struct ReposBlock {
    in_block: bool,
    pending: Option<ContextRepo>,
    entries: Vec<ContextRepo>,
}

impl ReposBlock {
    /// Fold one scanned line into the block. Returns `true` when the
    /// line belonged to the block and needs no further handling.
    fn feed(&mut self, line: &ScanLine) -> bool {
        if !self.in_block {
            if !line.is_list_item && line.key == "repos" {
                self.in_block = true;
                return true;
            }
            return false;
        }
        if line.is_list_item && line.key == "url" {
            self.push_pending();
            self.pending = Some(ContextRepo {
                url: line.value.clone(),
                ..Default::default()
            });
            return true;
        }
        if !line.is_list_item && (line.key == "provider" || line.key == "base_branch") {
            if let Some(entry) = self.pending.as_mut() {
                if line.key == "provider" {
                    entry.provider = line.value.clone();
                } else {
                    entry.base_branch = line.value.clone();
                }
                return true;
            }
            self.in_block = false;
            return false;
        }
        self.push_pending();
        self.in_block = false;
        false
    }

    fn push_pending(&mut self) {
        if let Some(entry) = self.pending.take() {
            self.entries.push(entry);
        }
    }

    /// The completed entries, including any open one.
    fn take(&mut self) -> Vec<ContextRepo> {
        self.push_pending();
        std::mem::take(&mut self.entries)
    }
}

fn parse_scalar(value: &str) -> String {
    let value = value.trim();
    if !(value.starts_with('"') && value.ends_with('"') && value.len() >= 2) {
        return value.to_string();
    }
    serde_json::from_str::<String>(value).unwrap_or_else(|_| value[1..value.len() - 1].to_string())
}

fn yaml_string(value: &str) -> String {
    serde_json::to_string(value).expect("serializing YAML scalar")
}

// ---------------------------------------------------------------------------
// Git exclude (D5)
// ---------------------------------------------------------------------------

/// Append `.opendash/` and `.pidash/` to `$GIT_DIR/info/exclude` when
/// `workspace_dir` is a git repo, so neither work folder ever shows up in the
/// repo's diff. Deliberately avoids `.gitignore` — that is a tracked file in
/// someone else's repo. A no-op when the directory is not a git repo or both
/// lines are already present.
///
/// Reused by the daemon's run setup (NEWPIDASH-320 §6.1, OPENDASH-518): called
/// before `.opendash/` is created or copied so every run's scratch dir stays
/// uncommitted.
pub(crate) fn exclude_pidash_from_git(workspace_dir: &Path) -> std::io::Result<()> {
    let Some(git_dir) = resolve_git_dir(workspace_dir) else {
        return Ok(());
    };
    let info_dir = git_dir.join("info");
    fs::create_dir_all(&info_dir)?;
    let exclude_path = info_dir.join("exclude");
    let existing = fs::read_to_string(&exclude_path).unwrap_or_default();
    let entries = [
        format!("{}/", work_folder::WORK_FOLDER_NAME),
        format!("{}/", work_folder::LEGACY_WORK_FOLDER_NAME),
    ];
    let missing: Vec<&str> = entries
        .iter()
        .map(String::as_str)
        .filter(|entry| !existing.lines().any(|l| l.trim() == *entry))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let mut body = existing;
    if !body.is_empty() && !body.ends_with('\n') {
        body.push('\n');
    }
    for entry in missing {
        body.push_str(entry);
        body.push('\n');
    }
    fs::write(&exclude_path, body)
}

/// Resolve the git directory that owns `info/exclude` for `workspace_dir`,
/// handling a normal `.git` directory, a submodule `.git` file, and a linked
/// `git worktree` (whose `.git` file points at `<common>/worktrees/<name>`,
/// where `commondir` points back to `<common>` because git reads
/// `info/exclude` from `$GIT_COMMON_DIR/info/exclude`).
fn resolve_git_dir(workspace_dir: &Path) -> Option<PathBuf> {
    let dot_git = workspace_dir.join(".git");
    let meta = fs::metadata(&dot_git).ok()?;
    if meta.is_dir() {
        return Some(dot_git);
    }
    if meta.is_file() {
        // A `.git` file points at the real gitdir: `gitdir: <path>`.
        let contents = fs::read_to_string(&dot_git).ok()?;
        let target = contents.lines().find_map(|l| l.strip_prefix("gitdir:"))?;
        let target = PathBuf::from(target.trim());
        let resolved = if target.is_absolute() {
            target
        } else {
            workspace_dir.join(target)
        };
        if let Ok(common) = fs::read_to_string(resolved.join("commondir")) {
            let common = common.trim();
            if !common.is_empty() {
                let common_path = PathBuf::from(common);
                return Some(if common_path.is_absolute() {
                    common_path
                } else {
                    resolved.join(common_path)
                });
            }
        }
        return Some(resolved);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(id: &str, identifier: &str, name: &str) -> ContextProject {
        ContextProject {
            id: id.to_string(),
            identifier: identifier.to_string(),
            name: name.to_string(),
            description: String::new(),
            repo_url: format!("https://github.com/acme/{identifier}"),
            repos: vec![],
            is_default: false,
        }
    }

    #[test]
    fn project_doc_round_trips() {
        let doc = ProjectDoc {
            workspace_slug: "acme".to_string(),
            default_project_id: "p1".to_string(),
            generated_at: "2026-09-12T20:38:38Z".to_string(),
            projects: vec![project("p1", "WEB", "Website")],
        };

        let parsed = parse_project_context(&render_project_context(&doc));

        assert_eq!(parsed.workspace_slug, "acme");
        assert_eq!(parsed.default_project_id, "p1");
        assert_eq!(parsed.generated_at, "2026-09-12T20:38:38Z");
        assert_eq!(parsed.projects.len(), 1);
        assert_eq!(parsed.projects[0].identifier, "WEB");
        assert_eq!(parsed.projects[0].repo_url, "https://github.com/acme/WEB");
    }

    #[test]
    fn project_doc_round_trips_escaped_strings() {
        let mut p = project("p1", "WEB", "Website");
        p.description = "line 1\nline \"2\" \\ path: with colon".to_string();
        let doc = ProjectDoc {
            workspace_slug: "acme\nworkspace".to_string(),
            default_project_id: "p1".to_string(),
            generated_at: "2026-09-12T20:38:38Z".to_string(),
            projects: vec![p],
        };

        let parsed = parse_project_context(&render_project_context(&doc));

        assert_eq!(parsed.workspace_slug, "acme\nworkspace");
        assert_eq!(
            parsed.projects[0].description,
            "line 1\nline \"2\" \\ path: with colon"
        );
    }

    #[test]
    fn machine_doc_round_trips_multiple_workspaces() {
        let doc = MachineDoc {
            generated_at: "2026-09-12T20:38:38Z".to_string(),
            workspaces: vec![
                MachineWorkspace {
                    slug: "acme".to_string(),
                    default_project_id: "p2".to_string(),
                    projects: vec![project("p1", "WEB", "Website"), project("p2", "API", "API")],
                },
                MachineWorkspace {
                    slug: "other".to_string(),
                    default_project_id: "p3".to_string(),
                    projects: vec![project("p3", "OPS", "Ops")],
                },
            ],
        };

        let parsed = parse_machine_context(&render_machine_context(&doc));

        assert_eq!(parsed.generated_at, "2026-09-12T20:38:38Z");
        assert_eq!(parsed.workspaces.len(), 2);
        assert_eq!(parsed.workspaces[0].slug, "acme");
        assert_eq!(parsed.workspaces[0].default_project_id, "p2");
        assert_eq!(parsed.workspaces[0].projects.len(), 2);
        assert_eq!(parsed.workspaces[0].projects[1].identifier, "API");
        assert_eq!(parsed.workspaces[1].slug, "other");
        assert_eq!(parsed.workspaces[1].projects[0].identifier, "OPS");
    }

    #[test]
    fn parses_legacy_project_file_without_scope_generated_at_or_repo_url() {
        // The shape written before this change: no `scope`, no `generated_at`,
        // no `repo_url`, `projects` a list.
        let legacy = "---\nworkspace_slug: \"acme\"\ndefault_project_id: \"p1\"\nprojects:\n  - id: \"p1\"\n    identifier: \"WEB\"\n    name: \"Website\"\n    description: \"\"\n    is_default: true\n---\n\n# Pi Dash Workspace Context\n";

        let parsed = parse_project_context(legacy);

        assert_eq!(parsed.workspace_slug, "acme");
        assert_eq!(parsed.default_project_id, "p1");
        assert_eq!(parsed.generated_at, "");
        assert_eq!(parsed.projects.len(), 1);
        assert_eq!(parsed.projects[0].identifier, "WEB");
        assert_eq!(parsed.projects[0].repo_url, "");
        // A file written before the list carries no `repos:` block.
        assert!(parsed.projects[0].repos.is_empty());
        assert!(parsed.projects[0].is_default);
    }

    #[test]
    fn project_doc_round_trips_repos_list() {
        let mut p = project("p1", "WEB", "Website");
        p.repos = vec![
            ContextRepo {
                url: "https://github.com/acme/web".to_string(),
                provider: "github".to_string(),
                base_branch: "main".to_string(),
            },
            ContextRepo {
                url: "https://gitlab.com/acme/api".to_string(),
                provider: "gitlab".to_string(),
                base_branch: String::new(),
            },
        ];
        let doc = ProjectDoc {
            workspace_slug: "acme".to_string(),
            default_project_id: "p1".to_string(),
            generated_at: "2026-09-12T20:38:38Z".to_string(),
            projects: vec![p],
        };

        let parsed = parse_project_context(&render_project_context(&doc));

        assert_eq!(parsed.projects.len(), 1);
        assert_eq!(parsed.projects[0].repos.len(), 2);
        assert_eq!(
            parsed.projects[0].repos[0].url,
            "https://github.com/acme/web"
        );
        assert_eq!(parsed.projects[0].repos[0].provider, "github");
        assert_eq!(parsed.projects[0].repos[0].base_branch, "main");
        assert_eq!(
            parsed.projects[0].repos[1].url,
            "https://gitlab.com/acme/api"
        );
        assert_eq!(parsed.projects[0].repos[1].base_branch, "");
        assert_eq!(parsed.projects[0].repo_url, "https://github.com/acme/WEB");
    }

    #[test]
    fn machine_doc_round_trips_repos_list() {
        let mut p = project("p1", "WEB", "Website");
        p.repos = vec![ContextRepo {
            url: "https://github.com/acme/web".to_string(),
            provider: "github".to_string(),
            base_branch: "main".to_string(),
        }];
        let doc = MachineDoc {
            generated_at: "2026-09-12T20:38:38Z".to_string(),
            workspaces: vec![MachineWorkspace {
                slug: "acme".to_string(),
                default_project_id: "p1".to_string(),
                projects: vec![p],
            }],
        };

        let parsed = parse_machine_context(&render_machine_context(&doc));

        assert_eq!(parsed.workspaces.len(), 1);
        assert_eq!(parsed.workspaces[0].projects.len(), 1);
        assert_eq!(parsed.workspaces[0].projects[0].repos.len(), 1);
        assert_eq!(
            parsed.workspaces[0].projects[0].repos[0].url,
            "https://github.com/acme/web"
        );
    }

    #[test]
    fn upsert_workspace_replaces_by_slug_without_dropping_others() {
        let mut workspaces = vec![
            MachineWorkspace {
                slug: "acme".to_string(),
                default_project_id: "p1".to_string(),
                projects: vec![project("p1", "WEB", "Website")],
            },
            MachineWorkspace {
                slug: "other".to_string(),
                default_project_id: "p3".to_string(),
                projects: vec![project("p3", "OPS", "Ops")],
            },
        ];

        upsert_workspace(
            &mut workspaces,
            MachineWorkspace {
                slug: "acme".to_string(),
                default_project_id: "p2".to_string(),
                projects: vec![project("p2", "API", "API")],
            },
        );

        assert_eq!(workspaces.len(), 2);
        assert_eq!(workspaces[0].slug, "acme");
        assert_eq!(workspaces[0].default_project_id, "p2");
        assert_eq!(workspaces[0].projects.len(), 1);
        assert_eq!(workspaces[0].projects[0].identifier, "API");
        assert_eq!(workspaces[1].slug, "other");
    }

    #[test]
    fn project_context_replaces_description_and_falls_back_when_unset() {
        let row = ProjectRow {
            id: "p1".to_string(),
            identifier: "WEB".to_string(),
            name: "Website".to_string(),
            description: "Human summary".to_string(),
            project_context: Some("Never push to main.".to_string()),
            settings: Some(serde_json::json!({"project_context": "Never push to main."})),
            repo_url: String::new(),
            repos: vec![],
            is_default: true,
        };
        assert_eq!(
            ContextProject::from(&row).description,
            "Never push to main."
        );

        // Unset key in the settings bag falls back to the description.
        let mut unset = row.clone();
        unset.project_context = Some(String::new());
        unset.settings = Some(serde_json::json!({}));
        assert_eq!(ContextProject::from(&unset).description, "Human summary");

        // Explicitly empty context suppresses the description fallback.
        let mut cleared = row;
        cleared.settings = Some(serde_json::json!({"project_context": ""}));
        assert_eq!(ContextProject::from(&cleared).description, "");

        let tmp = tempfile::tempdir().unwrap();
        let written = ProjectRow {
            id: "p1".to_string(),
            identifier: "WEB".to_string(),
            name: "Website".to_string(),
            description: "Human summary".to_string(),
            project_context: Some("Agent instructions".to_string()),
            settings: Some(serde_json::json!({"project_context": "Agent instructions"})),
            repo_url: String::new(),
            repos: vec![],
            is_default: true,
        };
        let path = write_project_context_file(tmp.path(), "acme", &written).unwrap();
        let body = fs::read_to_string(path).unwrap();
        assert!(body.contains("Agent instructions"), "{body}");
        assert!(!body.contains("Human summary"), "{body}");
    }

    #[test]
    fn write_project_context_replaces_previous_project() {
        let tmp = tempfile::tempdir().unwrap();
        let row_a = ProjectRow {
            id: "p1".to_string(),
            identifier: "WEB".to_string(),
            name: "Website".to_string(),
            description: String::new(),
            project_context: None,
            settings: None,
            repo_url: "https://github.com/acme/web".to_string(),
            repos: vec![],
            is_default: true,
        };
        let row_b = ProjectRow {
            id: "p2".to_string(),
            identifier: "API".to_string(),
            name: "API".to_string(),
            description: String::new(),
            project_context: None,
            settings: None,
            repo_url: "https://github.com/acme/api".to_string(),
            repos: vec![],
            is_default: false,
        };

        write_project_context_file(tmp.path(), "acme", &row_a).unwrap();
        write_project_context_file(tmp.path(), "acme", &row_b).unwrap();

        let body = fs::read_to_string(tmp.path().join(".opendash/context.md")).unwrap();
        let parsed = parse_project_context(&body);
        // The second write replaced the first — the working dir belongs to one
        // project, so nothing accumulates.
        assert_eq!(parsed.projects.len(), 1);
        assert_eq!(parsed.projects[0].identifier, "API");
        assert_eq!(parsed.default_project_id, "p2");
        assert!(!tmp.path().join(".pidash").exists());
    }

    #[test]
    fn write_project_context_copies_legacy_folder_and_leaves_legacy_unchanged() {
        let tmp = tempfile::tempdir().unwrap();
        let legacy = tmp.path().join(".pidash");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join("notes.txt"), "keep-me").unwrap();
        fs::write(legacy.join("context.md"), "old-context").unwrap();

        let row = ProjectRow {
            id: "p1".to_string(),
            identifier: "WEB".to_string(),
            name: "Website".to_string(),
            description: String::new(),
            project_context: None,
            settings: None,
            repo_url: "https://github.com/acme/web".to_string(),
            repos: vec![],
            is_default: true,
        };
        let path = write_project_context_file(tmp.path(), "acme", &row).unwrap();

        assert_eq!(path, tmp.path().join(".opendash/context.md"));
        assert_eq!(
            fs::read_to_string(tmp.path().join(".opendash/notes.txt")).unwrap(),
            "keep-me"
        );
        let parsed = parse_project_context(&fs::read_to_string(&path).unwrap());
        assert_eq!(parsed.projects[0].identifier, "WEB");
        // Legacy `.pidash/` is unchanged.
        assert_eq!(
            fs::read_to_string(legacy.join("context.md")).unwrap(),
            "old-context"
        );
        assert_eq!(
            fs::read_to_string(legacy.join("notes.txt")).unwrap(),
            "keep-me"
        );
    }

    #[test]
    fn machine_context_home_folder_follows_copy_on_first_use_rule() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let legacy = home.join(".pidash");
        fs::create_dir_all(&legacy).unwrap();
        let existing_doc = MachineDoc {
            generated_at: "2026-09-12T20:38:38Z".to_string(),
            workspaces: vec![MachineWorkspace {
                slug: "other".to_string(),
                default_project_id: "p3".to_string(),
                projects: vec![project("p3", "OPS", "Ops")],
            }],
        };
        let legacy_body = render_machine_context(&existing_doc);
        fs::write(legacy.join("context.md"), &legacy_body).unwrap();
        fs::write(legacy.join("extra.txt"), "home-note").unwrap();

        let paths = crate::util::paths::Paths {
            config_dir: tmp.path().join("xdg-config"),
            data_dir: tmp.path().join("xdg-data"),
            runtime_dir: tmp.path().join("xdg-runtime"),
            machine_context_dir: home.join(".opendash"),
        };
        let ws = MachineWorkspace {
            slug: "acme".to_string(),
            default_project_id: "p1".to_string(),
            projects: vec![project("p1", "WEB", "Website")],
        };

        let written = write_machine_context_workspace(&paths, ws).unwrap();
        assert_eq!(written, home.join(".opendash/context.md"));
        // Other workspace from `~/.pidash/context.md` survived the copy and
        // upsert, and extra files in `~/.pidash/` were copied too.
        let parsed = parse_machine_context(&fs::read_to_string(&written).unwrap());
        assert_eq!(parsed.workspaces.len(), 2);
        assert_eq!(parsed.workspaces[0].slug, "other");
        assert_eq!(parsed.workspaces[1].slug, "acme");
        assert_eq!(
            fs::read_to_string(home.join(".opendash/extra.txt")).unwrap(),
            "home-note"
        );
        // `~/.pidash/` is unchanged.
        assert_eq!(
            fs::read_to_string(legacy.join("context.md")).unwrap(),
            legacy_body
        );
    }

    #[test]
    fn machine_context_both_exist_does_not_overwrite_from_legacy() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        fs::create_dir_all(home.join(".pidash")).unwrap();
        fs::create_dir_all(home.join(".opendash")).unwrap();
        fs::write(home.join(".pidash/only-legacy.txt"), "old").unwrap();
        fs::write(home.join(".opendash/existing.txt"), "new").unwrap();

        let paths = crate::util::paths::Paths {
            config_dir: tmp.path().join("xdg-config"),
            data_dir: tmp.path().join("xdg-data"),
            runtime_dir: tmp.path().join("xdg-runtime"),
            machine_context_dir: home.join(".opendash"),
        };
        let ws = MachineWorkspace {
            slug: "acme".to_string(),
            default_project_id: "p1".to_string(),
            projects: vec![project("p1", "WEB", "Website")],
        };
        write_machine_context_workspace(&paths, ws).unwrap();

        assert!(!home.join(".opendash/only-legacy.txt").exists());
        assert_eq!(
            fs::read_to_string(home.join(".opendash/existing.txt")).unwrap(),
            "new"
        );
    }

    #[test]
    fn machine_context_config_override_stays_unchanged() {
        let tmp = tempfile::tempdir().unwrap();
        let override_dir = tmp.path().join("custom-config");
        let paths = crate::util::paths::Paths::resolve(Some(override_dir.clone()), None).unwrap();
        let ws = MachineWorkspace {
            slug: "acme".to_string(),
            default_project_id: "p1".to_string(),
            projects: vec![project("p1", "WEB", "Website")],
        };
        let written = write_machine_context_workspace(&paths, ws).unwrap();
        assert_eq!(written, override_dir.join("context.md"));
        assert!(!override_dir.join(".opendash").exists());
    }

    #[test]
    fn exclude_added_to_git_dir_info_exclude_once() {
        let tmp = tempfile::tempdir().unwrap();
        // Simulate a `.git` directory that already has `.pidash/`.
        fs::create_dir_all(tmp.path().join(".git/info")).unwrap();
        fs::write(tmp.path().join(".git/info/exclude"), ".pidash/\n").unwrap();

        exclude_pidash_from_git(tmp.path()).unwrap();
        exclude_pidash_from_git(tmp.path()).unwrap();

        let exclude = fs::read_to_string(tmp.path().join(".git/info/exclude")).unwrap();
        assert_eq!(
            exclude.matches(".opendash/").count(),
            1,
            "added exactly once"
        );
        assert_eq!(exclude.matches(".pidash/").count(), 1, "kept exactly once");
    }

    #[test]
    fn neither_folder_shows_up_in_git_status() {
        let tmp = tempfile::tempdir().unwrap();
        let init = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(tmp.path())
            .status()
            .expect("run git init");
        assert!(init.success(), "git init failed");

        exclude_pidash_from_git(tmp.path()).unwrap();
        fs::create_dir_all(tmp.path().join(".opendash")).unwrap();
        fs::create_dir_all(tmp.path().join(".pidash")).unwrap();
        fs::write(tmp.path().join(".opendash/workpad.md"), "new").unwrap();
        fs::write(tmp.path().join(".pidash/workpad.md"), "old").unwrap();

        let out = std::process::Command::new("git")
            .args(["status", "--porcelain"])
            .current_dir(tmp.path())
            .output()
            .expect("run git status");
        assert!(out.status.success());
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "",
            "neither .opendash/ nor .pidash/ may show up in git status"
        );
    }

    #[test]
    fn write_replacing_overwrites_and_leaves_no_temp_files() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("context.md");
        write_replacing(&path, "first").unwrap();
        write_replacing(&path, "second").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "second");
        let entries: Vec<_> = fs::read_dir(tmp.path()).unwrap().collect();
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn exclude_handles_dot_git_file_worktree_pointer() {
        let tmp = tempfile::tempdir().unwrap();
        let real_git = tmp.path().join("real-gitdir");
        fs::create_dir_all(&real_git).unwrap();
        fs::write(
            tmp.path().join(".git"),
            format!("gitdir: {}\n", real_git.display()),
        )
        .unwrap();

        exclude_pidash_from_git(tmp.path()).unwrap();

        let exclude = fs::read_to_string(real_git.join("info/exclude")).unwrap();
        assert!(exclude.contains(".opendash/"));
        assert!(exclude.contains(".pidash/"));
    }

    #[test]
    fn neither_folder_shows_up_in_git_worktree_status() {
        let tmp = tempfile::tempdir().unwrap();
        let main_repo = tmp.path().join("main");
        fs::create_dir_all(&main_repo).unwrap();
        let run_git = |dir: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .expect("run git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).into_owned()
        };

        run_git(&main_repo, &["init", "-q"]);
        run_git(&main_repo, &["config", "user.email", "test@example.com"]);
        run_git(&main_repo, &["config", "user.name", "Test"]);
        fs::write(main_repo.join("README.md"), "hi\n").unwrap();
        run_git(&main_repo, &["add", "README.md"]);
        run_git(&main_repo, &["commit", "-q", "-m", "init"]);

        let wt = tmp.path().join("wt");
        run_git(
            &main_repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "wt-branch",
                wt.to_str().unwrap(),
            ],
        );

        exclude_pidash_from_git(&wt).unwrap();
        fs::create_dir_all(wt.join(".opendash")).unwrap();
        fs::create_dir_all(wt.join(".pidash")).unwrap();
        fs::write(wt.join(".opendash/workpad.md"), "new").unwrap();
        fs::write(wt.join(".pidash/workpad.md"), "old").unwrap();

        let status = run_git(&wt, &["status", "--porcelain"]);
        assert_eq!(
            status.trim(),
            "",
            "neither .opendash/ nor .pidash/ may show up in git status inside a linked worktree"
        );
    }

    #[test]
    fn exclude_is_noop_when_not_a_git_repo() {
        let tmp = tempfile::tempdir().unwrap();
        // No `.git` at all — must not error and must not create anything.
        exclude_pidash_from_git(tmp.path()).unwrap();
        assert!(!tmp.path().join(".git").exists());
    }
}
