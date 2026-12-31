//! The CLI name and work-folder name agent prompts teach, chosen per
//! executing runner.
//!
//! Prompts render every command example from the `{{ cli }}` template
//! variable instead of a literal `pidash`, and every work-folder path from
//! `{{ work_dir }}` instead of a literal `.pidash`. Which names are safe
//! depends on the runner that executes the run, and that runner is usually
//! unknown when the prompt is composed: issue and scheduler runs are rendered
//! at creation and queued, and any idle runner in the pod may take them
//! later. So the composer renders three variants:
//!
//! * `agent_run.prompt` holds the `(pidash, .pidash)` render, the safe
//!   default every runner can execute and the text every non-runner reader
//!   sees;
//! * `run_config[`[`PROMPT_OPENDASH_KEY`]`]` holds the `(opendash, .pidash)`
//!   render plus the SHA-256 of the stored prompt it pairs with, for runners
//!   in `0.1.38..0.1.44` (and for older server pods during a rolling deploy);
//! * `run_config[`[`PROMPT_OPENDASH_WORK_DIR_KEY`]`]` holds the
//!   `(opendash, .opendash)` render plus the SHA-256 of the stored prompt it
//!   pairs with, for runners from [`OPENDASH_WORK_DIR_MIN_RUNNER_VERSION`].
//!
//! The assign frame picks the text when the runner is finally known
//! ([`prompt_for_runner`]):
//!
//! * `< 0.1.38`, empty, or unparsable versions get `(pidash, .pidash)`;
//! * `0.1.38 <= version < 0.1.44` get `(opendash, .pidash)`;
//! * `>= 0.1.44` get `(opendash, .opendash)` (falling back to
//!   `(opendash, .pidash)` if a queued run predates this deploy).
//!
//! A stale pairing (the prompt was rewritten without the variant) always
//! falls back to `agent_run.prompt`.

use serde_json::{Map, Value};

/// Template variable holding the CLI name (`{{ cli }}`).
pub const CLI_CONTEXT_KEY: &str = "cli";

/// Template variable holding the work-folder name (`{{ work_dir }}`).
pub const WORK_DIR_CONTEXT_KEY: &str = "work_dir";

/// The CLI name every runner version has; the default.
pub const LEGACY_CLI: &str = "pidash";

/// The Open Dash CLI name, on the agent's `PATH` from runner 0.1.38.
pub const OPENDASH_CLI: &str = "opendash";

/// The legacy work-folder name every runner before 0.1.44 uses; the default.
pub const LEGACY_WORK_DIR: &str = ".pidash";

/// The Open Dash work-folder name, supported from runner 0.1.44 (OPENDASH-518).
pub const OPENDASH_WORK_DIR: &str = ".opendash";

/// First runner release that guarantees `opendash` on the agent's `PATH`.
pub const OPENDASH_MIN_RUNNER_VERSION: (u64, u64, u64) = (0, 1, 38);

/// First runner release that uses `.opendash/` as the per-work-folder
/// directory (OPENDASH-518). Runners from 0.1.38 up to 0.1.43 know
/// `opendash` as the CLI command but still write `.pidash/`.
pub const OPENDASH_WORK_DIR_MIN_RUNNER_VERSION: (u64, u64, u64) = (0, 1, 44);

/// `run_config` key holding the `(opendash, .pidash)` render of the run's
/// prompt. Server-only: the assign frame copies named keys, never this one.
pub const PROMPT_OPENDASH_KEY: &str = "prompt_opendash";

/// `run_config` key holding the `(opendash, .opendash)` render of the run's
/// prompt. Server-only: the assign frame copies named keys, never this one.
pub const PROMPT_OPENDASH_WORK_DIR_KEY: &str = "prompt_opendash_work_dir";

/// `major.minor.patch` plus whether a pre-release suffix follows, from a
/// runner-reported version (`0.1.38`, `v0.1.38`, `0.1.39-rc.1`,
/// `0.1.38+build`). `None` when the string is not of that shape.
fn parse_version(version: &str) -> Option<((u64, u64, u64), bool)> {
    let trimmed = version.trim();
    let trimmed = trimmed.strip_prefix('v').unwrap_or(trimmed);
    // Build metadata never orders (semver §10).
    let core_and_pre = trimmed.split('+').next().unwrap_or_default();
    let (core, pre) = match core_and_pre.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (core_and_pre, None),
    };
    let mut parts = core.split('.');
    let mut number = || -> Option<u64> {
        let part = parts.next()?;
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        part.parse().ok()
    };
    let triple = (number()?, number()?, number()?);
    if parts.next().is_some() {
        return None;
    }
    if matches!(pre, Some("")) {
        return None;
    }
    Some((triple, pre.is_some()))
}

/// True when `version` parses and orders at or above `min` under semver.
/// A pre-release of `min` itself (e.g. `0.1.44-rc.1`) orders before `min`
/// and returns `false`; a pre-release of any later version returns `true`.
fn version_at_least(version: &str, min: (u64, u64, u64)) -> bool {
    match parse_version(version) {
        Some((triple, prerelease)) => triple > min || (triple == min && !prerelease),
        None => false,
    }
}

/// The CLI name to teach an agent on a runner reporting `version`.
///
/// `opendash` from [`OPENDASH_MIN_RUNNER_VERSION`] on; `pidash` for older,
/// empty (never said hello) or unparsable versions.
pub fn cli_for_runner_version(version: &str) -> &'static str {
    if version_at_least(version, OPENDASH_MIN_RUNNER_VERSION) {
        OPENDASH_CLI
    } else {
        LEGACY_CLI
    }
}

/// The work-folder name to teach an agent on a runner reporting `version`.
///
/// `.opendash` from [`OPENDASH_WORK_DIR_MIN_RUNNER_VERSION`] on; `.pidash`
/// for older, empty or unparsable versions.
pub fn work_dir_for_runner_version(version: &str) -> &'static str {
    if version_at_least(version, OPENDASH_WORK_DIR_MIN_RUNNER_VERSION) {
        OPENDASH_WORK_DIR
    } else {
        LEGACY_WORK_DIR
    }
}

/// `context` with `cli` set to `name`. A non-object context passes through
/// unchanged (the renderer reports its own error for it).
pub fn with_cli(context: &Value, name: &str) -> Value {
    let mut out = context.clone();
    if let Value::Object(map) = &mut out {
        map.insert(CLI_CONTEXT_KEY.to_owned(), Value::String(name.to_owned()));
    }
    out
}

/// `context` with `work_dir` set to `dir`. A non-object context passes
/// through unchanged.
pub fn with_work_dir(context: &Value, dir: &str) -> Value {
    let mut out = context.clone();
    if let Value::Object(map) = &mut out {
        map.insert(
            WORK_DIR_CONTEXT_KEY.to_owned(),
            Value::String(dir.to_owned()),
        );
    }
    out
}

/// `context` with both `cli` and `work_dir` set.
pub fn with_runner_vars(context: &Value, cli_name: &str, work_dir: &str) -> Value {
    let mut out = context.clone();
    if let Value::Object(map) = &mut out {
        map.insert(
            CLI_CONTEXT_KEY.to_owned(),
            Value::String(cli_name.to_owned()),
        );
        map.insert(
            WORK_DIR_CONTEXT_KEY.to_owned(),
            Value::String(work_dir.to_owned()),
        );
    }
    out
}

fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn stamp_variant(map: &mut Map<String, Value>, key: &str, prompt: &str, variant: Option<&str>) {
    match variant {
        Some(text) if text != prompt => {
            map.insert(
                key.to_owned(),
                serde_json::json!({
                    "prompt_sha256": sha256_hex(prompt),
                    "text": text,
                }),
            );
        }
        _ => {
            map.remove(key);
        }
    }
}

/// `run_config` with the [`PROMPT_OPENDASH_KEY`] pairing for `prompt` (the
/// `pidash` render) set to `opendash`, or removed when there is no distinct
/// `opendash` render. A non-object `run_config` becomes an object.
pub fn stamp_opendash_prompt(run_config: &Value, prompt: &str, opendash: Option<&str>) -> Value {
    let mut map = run_config.as_object().cloned().unwrap_or_default();
    stamp_variant(&mut map, PROMPT_OPENDASH_KEY, prompt, opendash);
    Value::Object(map)
}

/// `run_config` with both [`PROMPT_OPENDASH_KEY`] (`opendash` + `.pidash`)
/// and [`PROMPT_OPENDASH_WORK_DIR_KEY`] (`opendash` + `.opendash`) paired
/// with `prompt` (`pidash` + `.pidash`), removing either key when absent or
/// identical to `prompt`.
pub fn stamp_runner_prompts(
    run_config: &Value,
    prompt: &str,
    opendash: Option<&str>,
    opendash_work_dir: Option<&str>,
) -> Value {
    let mut map = run_config.as_object().cloned().unwrap_or_default();
    stamp_variant(&mut map, PROMPT_OPENDASH_KEY, prompt, opendash);
    stamp_variant(
        &mut map,
        PROMPT_OPENDASH_WORK_DIR_KEY,
        prompt,
        opendash_work_dir,
    );
    Value::Object(map)
}

fn paired_variant<'a>(
    run_config: &'a Map<String, Value>,
    key: &str,
    prompt_sha: &str,
) -> Option<&'a str> {
    let entry = run_config.get(key)?;
    let paired = entry
        .get("prompt_sha256")
        .and_then(Value::as_str)
        .is_some_and(|sha| sha == prompt_sha);
    if !paired {
        return None;
    }
    entry.get("text").and_then(Value::as_str)
}

/// The prompt text to send a runner reporting `runner_version`:
///
/// * `>= 0.1.44`: the stored `(opendash, .opendash)` render when paired with
///   `prompt`, falling back to `(opendash, .pidash)` if the run was queued
///   before this server deploy, else `prompt`;
/// * `0.1.38..0.1.44`: the stored `(opendash, .pidash)` render when paired
///   with `prompt`, else `prompt`;
/// * `< 0.1.38` or unknown: `prompt` itself (`(pidash, .pidash)`).
pub fn prompt_for_runner<'a>(
    prompt: &'a str,
    run_config: &'a Map<String, Value>,
    runner_version: &str,
) -> &'a str {
    if cli_for_runner_version(runner_version) != OPENDASH_CLI {
        return prompt;
    }
    let prompt_sha = sha256_hex(prompt);
    if work_dir_for_runner_version(runner_version) == OPENDASH_WORK_DIR {
        if let Some(text) = paired_variant(run_config, PROMPT_OPENDASH_WORK_DIR_KEY, &prompt_sha) {
            return text;
        }
    }
    paired_variant(run_config, PROMPT_OPENDASH_KEY, &prompt_sha).unwrap_or(prompt)
}

/// Test helper: assert `run_config` pairs both `opendash` renders with
/// `prompt` (the `pidash` + `.pidash` render) and answer the config without
/// the pairings (what the run's goldens predate).
#[cfg(test)]
pub(crate) fn strip_paired_opendash(run_config: &Value, prompt: &str) -> Value {
    let map = run_config.as_object().expect("run_config object");
    let opendash = prompt_for_runner(prompt, map, "0.1.38");
    assert_ne!(opendash, prompt, "an opendash render pairs with the prompt");
    assert_eq!(opendash.replace(OPENDASH_CLI, LEGACY_CLI), prompt);
    assert_eq!(prompt_for_runner(prompt, map, "0.1.43"), opendash);
    let opendash_wd = prompt_for_runner(prompt, map, "0.1.44");
    assert_ne!(
        opendash_wd, opendash,
        "an opendash work_dir render pairs with the prompt"
    );
    assert_eq!(
        opendash_wd.replace(OPENDASH_WORK_DIR, LEGACY_WORK_DIR),
        opendash
    );
    assert_eq!(prompt_for_runner(prompt, map, "0.1.37"), prompt);
    assert_eq!(prompt_for_runner(prompt, map, ""), prompt);
    let mut map = map.clone();
    map.remove(PROMPT_OPENDASH_KEY);
    map.remove(PROMPT_OPENDASH_WORK_DIR_KEY);
    Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn version_threshold_picks_the_cli() {
        for (version, want) in [
            ("0.1.38", OPENDASH_CLI),
            ("v0.1.38", OPENDASH_CLI),
            ("0.1.38+abc123", OPENDASH_CLI),
            ("0.1.39", OPENDASH_CLI),
            ("0.1.39-rc.1", OPENDASH_CLI),
            ("0.2.0", OPENDASH_CLI),
            ("1.0.0", OPENDASH_CLI),
            ("0.1.37", LEGACY_CLI),
            ("0.1.38-rc.1", LEGACY_CLI),
            ("0.1.38-", LEGACY_CLI),
            ("0.0.99", LEGACY_CLI),
            ("", LEGACY_CLI),
            ("1", LEGACY_CLI),
            ("0.1", LEGACY_CLI),
            ("0.1.38.1", LEGACY_CLI),
            ("dev", LEGACY_CLI),
            ("0.1.x", LEGACY_CLI),
        ] {
            assert_eq!(cli_for_runner_version(version), want, "{version:?}");
        }
    }

    #[test]
    fn version_threshold_picks_the_work_dir() {
        for (version, want) in [
            ("0.1.44", OPENDASH_WORK_DIR),
            ("v0.1.44", OPENDASH_WORK_DIR),
            ("0.1.44+abc123", OPENDASH_WORK_DIR),
            ("0.1.45", OPENDASH_WORK_DIR),
            ("0.1.45-rc.1", OPENDASH_WORK_DIR),
            ("0.2.0", OPENDASH_WORK_DIR),
            ("1.0.0", OPENDASH_WORK_DIR),
            // Runners 0.1.38..0.1.43 know `opendash` CLI but still need `.pidash`.
            ("0.1.38", LEGACY_WORK_DIR),
            ("0.1.43", LEGACY_WORK_DIR),
            ("0.1.44-rc.1", LEGACY_WORK_DIR),
            ("0.1.44-", LEGACY_WORK_DIR),
            ("0.1.37", LEGACY_WORK_DIR),
            ("", LEGACY_WORK_DIR),
            ("dev", LEGACY_WORK_DIR),
            ("0.1", LEGACY_WORK_DIR),
        ] {
            assert_eq!(work_dir_for_runner_version(version), want, "{version:?}");
        }
    }

    #[test]
    fn prompt_for_runner_uses_the_paired_render() {
        let config = stamp_runner_prompts(
            &json!({"model": "m"}),
            "pidash .pidash/a",
            Some("opendash .pidash/a"),
            Some("opendash .opendash/a"),
        );
        let map = config.as_object().unwrap();
        assert_eq!(map["model"], "m");
        assert_eq!(
            prompt_for_runner("pidash .pidash/a", map, "0.1.44"),
            "opendash .opendash/a"
        );
        assert_eq!(
            prompt_for_runner("pidash .pidash/a", map, "0.2.0"),
            "opendash .opendash/a"
        );
        assert_eq!(
            prompt_for_runner("pidash .pidash/a", map, "0.1.44-rc.1"),
            "opendash .pidash/a"
        );
        assert_eq!(
            prompt_for_runner("pidash .pidash/a", map, "0.1.43"),
            "opendash .pidash/a"
        );
        assert_eq!(
            prompt_for_runner("pidash .pidash/a", map, "0.1.38"),
            "opendash .pidash/a"
        );
        assert_eq!(
            prompt_for_runner("pidash .pidash/a", map, "0.1.37"),
            "pidash .pidash/a"
        );
        assert_eq!(
            prompt_for_runner("pidash .pidash/a", map, ""),
            "pidash .pidash/a"
        );
        // A prompt rewritten without its variants never gets a stale one.
        assert_eq!(
            prompt_for_runner("pidash .pidash/b", map, "0.1.44"),
            "pidash .pidash/b"
        );
        assert_eq!(
            prompt_for_runner("pidash .pidash/b", map, "0.1.38"),
            "pidash .pidash/b"
        );
        // Queued run from an older server (only `prompt_opendash` stored):
        // a 0.1.44 runner falls back to `prompt_opendash` cleanly.
        let legacy_stamped =
            stamp_opendash_prompt(&json!({}), "pidash .pidash/a", Some("opendash .pidash/a"));
        assert_eq!(
            prompt_for_runner(
                "pidash .pidash/a",
                legacy_stamped.as_object().unwrap(),
                "0.1.44"
            ),
            "opendash .pidash/a"
        );
        // No variant stored: the prompt as is.
        assert_eq!(prompt_for_runner("x", &Map::new(), "0.1.44"), "x");
    }

    #[test]
    fn stamp_drops_equal_or_missing_variants() {
        let stamped = stamp_runner_prompts(&json!({}), "p", Some("o"), Some("ow"));
        assert!(stamped.get(PROMPT_OPENDASH_KEY).is_some());
        assert!(stamped.get(PROMPT_OPENDASH_WORK_DIR_KEY).is_some());
        let cleared = stamp_runner_prompts(&stamped, "p", Some("p"), Some("p"));
        assert!(cleared.get(PROMPT_OPENDASH_KEY).is_none());
        assert!(cleared.get(PROMPT_OPENDASH_WORK_DIR_KEY).is_none());
        let dropped = stamp_runner_prompts(&stamped, "p", None, None);
        assert!(dropped.get(PROMPT_OPENDASH_KEY).is_none());
        assert!(dropped.get(PROMPT_OPENDASH_WORK_DIR_KEY).is_none());
    }

    use crate::prompting::{composer, context, recipes, validation, work_types};

    /// `pidash …` / `opendash …` command spans a rendered prompt teaches:
    /// backticked spans and indented or fenced lines starting with `name `.
    fn command_mentions(text: &str, name: &str) -> usize {
        let prefix = format!("{name} ");
        let spans = text
            .lines()
            .flat_map(|line| line.split('`').skip(1).step_by(2))
            .filter(|span| span.starts_with(&prefix))
            .count();
        let lines = text
            .lines()
            .filter(|line| line.trim_start().starts_with(&prefix))
            .count();
        spans + lines
    }

    fn work_dir_mentions(text: &str, dir: &str) -> usize {
        text.matches(&format!("{dir}/")).count()
    }

    fn first_turn(
        kind: &str,
        work_type: &str,
        index: &composer::OverrideIndex,
    ) -> context::TurnOutput {
        let ctx = validation::sample_contexts(kind)
            .into_iter()
            .next()
            .expect("sample");
        // The turn builder sets `cli` and `work_dir` itself; drop sample defaults.
        let mut ctx = ctx;
        ctx.as_object_mut().expect("object").remove(CLI_CONTEXT_KEY);
        ctx.as_object_mut()
            .expect("object")
            .remove(WORK_DIR_CONTEXT_KEY);
        context::build_first_turn(
            kind,
            &ctx,
            index,
            Some("ws"),
            None,
            Some("local_runner"),
            1,
            Some(work_type),
        )
        .expect("composes")
    }

    /// The prompt a runner of each version receives for a composed run:
    /// - before 0.1.38 (`0.1.37`, `0.1.38-rc.1`) and unknown (`""`, `"not-a-version"`): `pidash` + `.pidash/`
    /// - between 0.1.38 and 0.1.44 (`0.1.38`, `0.1.43`, `0.1.44-rc.1`): `opendash` + `.pidash/`
    /// - 0.1.44 and later (`0.1.44`, `0.2.0`): `opendash` + `.opendash/`
    #[test]
    fn composed_prompt_names_the_cli_and_work_dir_by_runner_version() {
        let mut cases: Vec<(String, context::TurnOutput)> = Vec::new();
        for kind in [
            recipes::KIND_CODING_TASK,
            recipes::KIND_REVIEW,
            recipes::KIND_TEST,
        ] {
            for work_type in work_types::keys() {
                cases.push((
                    format!("{kind}/{work_type}"),
                    first_turn(kind, work_type, &composer::OverrideIndex::new()),
                ));
            }
        }
        for (sample, label) in validation::sample_contexts(recipes::KIND_SCHEDULER)
            .into_iter()
            .zip(["scheduler-populated", "scheduler-minimal"])
        {
            let mut sample = sample;
            sample["scheduler_task_body"] = Value::String(format!(
                "Audit the TODOs.\n\n{}",
                context::OUTCOME_FIX_AND_REVIEW_DIRECTIVE
            ));
            let turn = context::build_scheduler_turn(
                &sample,
                &composer::OverrideIndex::new(),
                Some("ws"),
                Some("local_runner"),
                1,
            )
            .expect("scheduler composes");
            cases.push((label.to_owned(), turn));
        }
        for (label, turn) in cases {
            let opendash = turn
                .opendash_text
                .as_deref()
                .unwrap_or_else(|| panic!("{label}: an opendash render exists"));
            let opendash_wd = turn
                .opendash_work_dir_text
                .as_deref()
                .unwrap_or_else(|| panic!("{label}: an opendash work_dir render exists"));

            assert!(command_mentions(&turn.text, LEGACY_CLI) > 0, "{label}");
            assert_eq!(command_mentions(&turn.text, OPENDASH_CLI), 0, "{label}");
            assert!(
                work_dir_mentions(&turn.text, LEGACY_WORK_DIR) > 0,
                "{label}"
            );
            assert_eq!(
                work_dir_mentions(&turn.text, OPENDASH_WORK_DIR),
                0,
                "{label}"
            );

            assert_eq!(command_mentions(opendash, LEGACY_CLI), 0, "{label}");
            assert_eq!(
                command_mentions(opendash, OPENDASH_CLI),
                command_mentions(&turn.text, LEGACY_CLI),
                "{label}"
            );
            assert_eq!(
                work_dir_mentions(opendash, LEGACY_WORK_DIR),
                work_dir_mentions(&turn.text, LEGACY_WORK_DIR),
                "{label}"
            );
            assert_eq!(work_dir_mentions(opendash, OPENDASH_WORK_DIR), 0, "{label}");
            assert_eq!(
                opendash.replace(OPENDASH_CLI, LEGACY_CLI),
                turn.text,
                "{label}"
            );

            assert_eq!(command_mentions(opendash_wd, LEGACY_CLI), 0, "{label}");
            assert_eq!(
                command_mentions(opendash_wd, OPENDASH_CLI),
                command_mentions(&turn.text, LEGACY_CLI),
                "{label}"
            );
            assert_eq!(
                work_dir_mentions(opendash_wd, LEGACY_WORK_DIR),
                0,
                "{label}"
            );
            assert_eq!(
                work_dir_mentions(opendash_wd, OPENDASH_WORK_DIR),
                work_dir_mentions(&turn.text, LEGACY_WORK_DIR),
                "{label}"
            );
            assert_eq!(
                opendash_wd.replace(OPENDASH_WORK_DIR, LEGACY_WORK_DIR),
                opendash,
                "{label}"
            );

            let config =
                stamp_runner_prompts(&json!({}), &turn.text, Some(opendash), Some(opendash_wd));
            let config = config.as_object().expect("object");
            for (version, want_cli, want_dir) in [
                ("0.1.37", LEGACY_CLI, LEGACY_WORK_DIR),
                ("0.1.38-rc.1", LEGACY_CLI, LEGACY_WORK_DIR),
                ("not-a-version", LEGACY_CLI, LEGACY_WORK_DIR),
                ("", LEGACY_CLI, LEGACY_WORK_DIR),
                ("0.1.38", OPENDASH_CLI, LEGACY_WORK_DIR),
                ("0.1.43", OPENDASH_CLI, LEGACY_WORK_DIR),
                ("0.1.44-rc.1", OPENDASH_CLI, LEGACY_WORK_DIR),
                ("0.1.44", OPENDASH_CLI, OPENDASH_WORK_DIR),
                ("0.2.0", OPENDASH_CLI, OPENDASH_WORK_DIR),
            ] {
                let sent = prompt_for_runner(&turn.text, config, version);
                let other_cli = if want_cli == OPENDASH_CLI {
                    LEGACY_CLI
                } else {
                    OPENDASH_CLI
                };
                let other_dir = if want_dir == OPENDASH_WORK_DIR {
                    LEGACY_WORK_DIR
                } else {
                    OPENDASH_WORK_DIR
                };
                assert!(
                    command_mentions(sent, want_cli) > 0,
                    "{label} @ {version:?}"
                );
                assert_eq!(
                    command_mentions(sent, other_cli),
                    0,
                    "{label} @ {version:?}"
                );
                assert!(
                    work_dir_mentions(sent, want_dir) > 0,
                    "{label} @ {version:?}"
                );
                assert_eq!(
                    work_dir_mentions(sent, other_dir),
                    0,
                    "{label} @ {version:?}"
                );
            }
        }
    }

    /// Workspace overrides are user text: a literal `pidash` / `.pidash` stays
    /// as written in all renders, while `{{ cli }}` and `{{ work_dir }}` follow
    /// the runner.
    #[test]
    fn overrides_keep_their_text_and_may_use_the_variables() {
        let rows = [composer::OverrideRow {
            workspace_id: "ws".to_owned(),
            section_key: "implementation".to_owned(),
            body: "Literal: `pidash workpad update` in `.pidash/note.md`. Variables: `{{ cli }} run finish --comment-file {{ work_dir }}/comment.md`.\n"
                .to_owned(),
            version: 1,
            is_active: true,
            user_id: None,
        }];
        let index = composer::build_override_index(Some("ws"), None, &rows);
        let turn = first_turn(recipes::KIND_CODING_TASK, "software", &index);
        let opendash = turn.opendash_text.expect("opendash render");
        let opendash_wd = turn
            .opendash_work_dir_text
            .expect("opendash work_dir render");
        assert!(turn.text.contains(
            "Literal: `pidash workpad update` in `.pidash/note.md`. Variables: `pidash run finish --comment-file .pidash/comment.md`."
        ));
        assert!(opendash.contains(
            "Literal: `pidash workpad update` in `.pidash/note.md`. Variables: `opendash run finish --comment-file .pidash/comment.md`."
        ));
        assert!(opendash_wd.contains(
            "Literal: `pidash workpad update` in `.pidash/note.md`. Variables: `opendash run finish --comment-file .opendash/comment.md`."
        ));
    }

    #[test]
    fn with_cli_and_work_dir_set_the_variables() {
        assert_eq!(
            with_cli(&json!({"a": 1}), "opendash"),
            json!({"a": 1, "cli": "opendash"})
        );
        assert_eq!(
            with_work_dir(&json!({"a": 1}), ".opendash"),
            json!({"a": 1, "work_dir": ".opendash"})
        );
        assert_eq!(
            with_runner_vars(&json!({"a": 1}), "opendash", ".opendash"),
            json!({"a": 1, "cli": "opendash", "work_dir": ".opendash"})
        );
        assert_eq!(with_cli(&json!(null), "pidash"), json!(null));
        assert_eq!(with_work_dir(&json!(null), ".pidash"), json!(null));
    }
}
