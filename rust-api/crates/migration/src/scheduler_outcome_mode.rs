#![forbid(unsafe_code)]

//! Native `rust/0007_scheduler_outcome_mode` migration (PDASHOSS01-281):
//!
//! The per-binding `outcome_mode` setting is removed: a scheduler run's
//! task is the scheduler prompt plus the binding's `extra_context`, and
//! nothing is appended. Existing installs keep behaving the same by
//! folding the work-mode directive they used to receive into
//! `extra_context` before the column is dropped:
//!
//! - `apply_fix` / `fix_and_review`: always append their directive.
//! - `create_issue` (and any unknown value, which fell back to it): append
//!   the create-issue directive unless the scheduler prompt already
//!   names a concrete filing command (contains `issue create`,
//!   case-insensitive).
//!
//! It also refreshes the two old built-in scheduler prompts (`security-audit`,
//! `fable-security-audit`) already stored in workspaces: they named the CLI
//! `pi-dash` and their filing command carried no `--project`.
//!
//! Forward-only, like every native migration: the Rust migrator never
//! reverses applied migrations.

use sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement};
use std::collections::BTreeMap;

/// Frozen copy of the directives the dispatcher appended up to this
/// migration (the `context.rs` constants as they were on main before
/// PDASHOSS01-281). Every binding whose directive is folded receives this
/// exact text so its task body stays byte-identical.
pub const OUTCOME_CREATE_ISSUE_DIRECTIVE: &str = r#"## Work mode: create issues

For each distinct finding, file an Open Dash issue with the `pidash` CLI:
    pidash issue create --project <PROJ> --title "<short summary>" \
        --description "<file path, line range, evidence, severity, suggested fix>"
Before creating an issue, list existing open issues and skip any finding that already has a corresponding open issue (de-dupe by file + root cause, not by exact title). Do NOT modify code."#;

pub const OUTCOME_APPLY_FIX_DIRECTIVE: &str = r#"## Work mode: apply fix

For each finding you are confident about, implement the fix and open a pull request for human review — do NOT merge it. Keep one PR per logical fix where practical. If a fix is risky, ambiguous, or larger than a focused change, do NOT force it: create an Open Dash issue describing the finding instead (same form as create-issue mode)."#;

pub const OUTCOME_FIX_AND_REVIEW_DIRECTIVE: &str = r#"## Work mode: file issue and delegate fix

Do NOT modify code or open a pull request in this run — the fix is delegated to the issue agent. For each distinct finding, do ALL of the following:
1. File an Open Dash issue with the `pidash` CLI (de-dupe against existing open issues by file + root cause, as in create-issue mode), and note the issue identifier it returns. Write the description so an AI agent can implement the fix without re-investigating: file path(s) and line range, the evidence you observed, root cause, severity, a concrete suggested fix, and how to validate it:
    pidash issue create --project <PROJ> --title "<short summary>" \
        --description "<agent-ready technical details>"
2. Move the issue to In Progress — this automatically delegates it to the coding agent, which implements the fix and opens a pull request for human review:
    pidash issue patch <IDENT> --state "In Progress"
If a finding is risky, ambiguous, or larger than a focused change, still file the issue but leave it in its default state (do NOT move it to In Progress) and describe the open questions in the issue description instead."#;

pub const CLI_RENAMES: [(&str, &str); 3] = [
    ("`pi-dash` CLI", "`pidash` CLI"),
    ("    pi-dash issue create", "    pidash issue create"),
    (
        "    pidash issue create \\\n      --title",
        "    pidash issue create \\\n      --project <this project's identifier> \\\n      --title",
    ),
];

/// The directive for a stored `outcome_mode`; unknown values dispatched the
/// create-issue directive.
pub fn directive_for(mode: &str) -> &'static str {
    match mode {
        "apply_fix" => OUTCOME_APPLY_FIX_DIRECTIVE,
        "fix_and_review" => OUTCOME_FIX_AND_REVIEW_DIRECTIVE,
        _ => OUTCOME_CREATE_ISSUE_DIRECTIVE,
    }
}

/// Whether a scheduler prompt already tells the agent to file issues.
pub fn prompt_files_issues(prompt: &str) -> bool {
    prompt.to_lowercase().contains("issue create")
}

fn python_strip(value: &str) -> &str {
    value.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// `extra_context` that reproduces the pre-migration task body.
pub fn migrated_extra_context(mode: &str, prompt: &str, extra_context: &str) -> String {
    let directive = directive_for(mode);
    if directive == OUTCOME_CREATE_ISSUE_DIRECTIVE && prompt_files_issues(prompt) {
        return extra_context.to_owned();
    }
    [python_strip(extra_context), directive]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<&str>>()
        .join("\n\n")
}

/// A stored built-in prompt with the CLI name and `--project` fixed.
pub fn refreshed_builtin_prompt(prompt: &str) -> String {
    CLI_RENAMES
        .iter()
        .fold(prompt.to_owned(), |text, (old, new)| text.replace(old, new))
}

async fn column_exists(db: &impl ConnectionTrait) -> Result<bool, DbErr> {
    let row = db
        // raw-sql: to_regclass/information_schema catalog probe has no SeaORM entity form.
        .query_one(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT EXISTS (SELECT 1 FROM information_schema.columns \
             WHERE table_schema = 'public' AND table_name = 'scheduler_bindings' \
             AND column_name = 'outcome_mode') AS present",
            [],
        ))
        .await?
        .ok_or_else(|| DbErr::Custom("No catalog response".into()))?;
    let present: bool = row.try_get("", "present")?;
    Ok(present)
}

/// Apply the fold, refresh stored built-in prompts, drop the column. Reads
/// and writes run inside the caller's migration transaction.
pub async fn apply(db: &impl ConnectionTrait) -> Result<(), DbErr> {
    if !column_exists(db).await? {
        return Ok(());
    }

    // Refresh the stored built-in prompts first, so a binding on one of
    // them is judged by the prompt it will actually run with.
    let builtins = db
        // raw-sql: migration-only bulk select over dynamic scheduler rows; no entity covers the pre-change schema.
        .query_all(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT id, prompt FROM schedulers \
             WHERE source = 'builtin' AND slug IN ('security-audit', 'fable-security-audit')",
            [],
        ))
        .await?;
    let mut refreshed_prompts = 0i64;
    for row in builtins {
        let id: uuid::Uuid = row.try_get("", "id")?;
        let prompt: String = row.try_get("", "prompt")?;
        let refreshed = refreshed_builtin_prompt(&prompt);
        if refreshed != prompt {
            db.execute(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE schedulers SET prompt = $1 WHERE id = $2",
                [refreshed.into(), id.into()],
            ))
            .await?;
            refreshed_prompts += 1;
        }
    }

    let rows = db
        // raw-sql: migration-only read of the column being dropped, joined with its scheduler's prompt.
        .query_all(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT b.id, b.outcome_mode, b.extra_context, COALESCE(s.prompt, '') AS prompt \
             FROM scheduler_bindings b \
             LEFT JOIN schedulers s ON s.id = b.scheduler_id \
             WHERE b.deleted_at IS NULL",
            [],
        ))
        .await?;
    let mut counts: BTreeMap<String, i64> = BTreeMap::new();
    for row in rows {
        let id: uuid::Uuid = row.try_get("", "id")?;
        let mode: String = row.try_get("", "outcome_mode")?;
        let extra_context: String = row.try_get("", "extra_context")?;
        let prompt: String = row.try_get("", "prompt")?;
        let next = migrated_extra_context(&mode, &prompt, &extra_context);
        let changed = next != extra_context;
        let key = format!("{mode}:{}", if changed { "appended" } else { "unchanged" });
        *counts.entry(key).or_insert(0) += 1;
        if changed {
            db.execute(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE scheduler_bindings SET extra_context = $1 WHERE id = $2",
                [next.into(), id.into()],
            ))
            .await?;
        }
    }

    // raw-sql: dropping the retired column; native migration DDL has no SeaORM builder form.
    db.execute_unprepared("ALTER TABLE scheduler_bindings DROP COLUMN IF EXISTS outcome_mode")
        .await?;

    eprintln!(
        "scheduler outcome_mode fold: {counts:?}; builtin prompts refreshed: {refreshed_prompts}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_fix_and_fix_and_review_keep_the_same_task_body() {
        for (mode, directive) in [
            ("apply_fix", OUTCOME_APPLY_FIX_DIRECTIVE),
            ("fix_and_review", OUTCOME_FIX_AND_REVIEW_DIRECTIVE),
        ] {
            for (prompt, extra) in [
                ("Scan the repo.", ""),
                ("Scan the repo.", "Focus on auth."),
                ("Scan the repo.", "  Focus on auth.  "),
                ("prompt with issue create inside", "Existing context."),
            ] {
                // What the dispatcher appended before the migration.
                let before = [python_strip(prompt), python_strip(extra), directive]
                    .into_iter()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<&str>>()
                    .join("\n\n");
                let migrated = migrated_extra_context(mode, prompt, extra);
                let after = pidash_services::prompting::context::build_scheduler_task_body(
                    prompt, &migrated,
                );
                assert_eq!(before, after, "{mode} / {extra:?}");
            }
        }
    }

    #[test]
    fn create_issue_folds_unless_the_prompt_files_issues() {
        // A prompt that already files issues keeps its extra context as-is.
        assert_eq!(
            migrated_extra_context(
                "create_issue",
                "Run `pidash issue create` per finding.",
                "Focus."
            ),
            "Focus."
        );
        assert_eq!(
            migrated_extra_context("create_issue", "Run `PIDASH ISSUE CREATE` per finding.", ""),
            ""
        );
        // A prompt without a filing command gets the create-issue directive.
        assert_eq!(
            migrated_extra_context("create_issue", "Scan the repo.", "Focus."),
            format!("Focus.\n\n{OUTCOME_CREATE_ISSUE_DIRECTIVE}")
        );
        // An unknown value dispatched the create-issue directive.
        assert_eq!(
            migrated_extra_context("bogus", "Scan the repo.", ""),
            OUTCOME_CREATE_ISSUE_DIRECTIVE
        );
        assert_eq!(
            migrated_extra_context("bogus", "Run `pidash issue create`.", "Keep."),
            "Keep."
        );
    }

    #[test]
    fn builtin_prompt_refresh_renames_the_cli_and_adds_project() {
        let old = "For each finding, create an Open Dash issue using the `pi-dash` CLI:\n    pi-dash issue create \\\n      --title \"[security] <short summary>\"";
        let new =
            "For each finding, create an Open Dash issue using the `pidash` CLI:\n    pidash issue create \\\n      --project <this project's identifier> \\\n      --title \"[security] <short summary>\"";
        assert_eq!(refreshed_builtin_prompt(old), new);
        // Idempotent on an already-refreshed prompt.
        assert_eq!(refreshed_builtin_prompt(new), new);
    }
}
