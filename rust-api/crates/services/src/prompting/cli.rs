//! The CLI name agent prompts teach, chosen per executing runner.
//!
//! Prompts render every command example from the `{{ cli }}` template
//! variable instead of a literal `pidash`. Which name is safe depends on the
//! runner that executes the run, and that runner is usually unknown when the
//! prompt is composed: issue and scheduler runs are rendered at creation and
//! queued, and any idle runner in the pod may take them later. So the
//! composer renders the prompt twice:
//!
//! * `agent_run.prompt` holds the `pidash` render, the safe default every
//!   runner can execute and the text every non-runner reader sees;
//! * `run_config[`[`PROMPT_OPENDASH_KEY`]`]` holds the `opendash` render plus
//!   the SHA-256 of the `pidash` render it pairs with (absent when both
//!   renders are equal, e.g. a fully overridden prompt that never names the
//!   CLI).
//!
//! The assign frame picks the text when the runner is finally known
//! ([`prompt_for_runner`]): runners from [`OPENDASH_MIN_RUNNER_VERSION`]
//! always put `opendash` on the agent's `PATH`
//! (`runner/src/util/shell.rs` `ensure_daemon_pidash_link`), older or
//! unknown ones may not, so they keep `pidash`. A stale pairing (the prompt
//! was rewritten without the variant) also falls back to `pidash`.

use serde_json::{Map, Value};

/// Template variable holding the CLI name (`{{ cli }}`).
pub const CLI_CONTEXT_KEY: &str = "cli";

/// The CLI name every runner version has; the default.
pub const LEGACY_CLI: &str = "pidash";

/// The Open Dash CLI name, on the agent's `PATH` from runner 0.1.38.
pub const OPENDASH_CLI: &str = "opendash";

/// First runner release that guarantees `opendash` on the agent's `PATH`.
pub const OPENDASH_MIN_RUNNER_VERSION: (u64, u64, u64) = (0, 1, 38);

/// `run_config` key holding the `opendash` render of the run's prompt.
/// Server-only: the assign frame copies named keys, never this one.
pub const PROMPT_OPENDASH_KEY: &str = "prompt_opendash";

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

/// The CLI name to teach an agent on a runner reporting `version`.
///
/// `opendash` from [`OPENDASH_MIN_RUNNER_VERSION`] on; `pidash` for older,
/// empty (never said hello) or unparsable versions. A pre-release of the
/// threshold itself (`0.1.38-rc.1`) orders before it (semver) and keeps
/// `pidash`; a pre-release of any later version gets `opendash`.
pub fn cli_for_runner_version(version: &str) -> &'static str {
    match parse_version(version) {
        Some((triple, prerelease)) => {
            if triple > OPENDASH_MIN_RUNNER_VERSION
                || (triple == OPENDASH_MIN_RUNNER_VERSION && !prerelease)
            {
                OPENDASH_CLI
            } else {
                LEGACY_CLI
            }
        }
        None => LEGACY_CLI,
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

fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `run_config` with the [`PROMPT_OPENDASH_KEY`] pairing for `prompt` (the
/// `pidash` render) set to `opendash`, or removed when there is no distinct
/// `opendash` render. A non-object `run_config` becomes an object.
pub fn stamp_opendash_prompt(run_config: &Value, prompt: &str, opendash: Option<&str>) -> Value {
    let mut map = run_config.as_object().cloned().unwrap_or_default();
    match opendash {
        Some(text) if text != prompt => {
            map.insert(
                PROMPT_OPENDASH_KEY.to_owned(),
                serde_json::json!({
                    "prompt_sha256": sha256_hex(prompt),
                    "text": text,
                }),
            );
        }
        _ => {
            map.remove(PROMPT_OPENDASH_KEY);
        }
    }
    Value::Object(map)
}

/// The prompt text to send a runner reporting `runner_version`: the stored
/// `opendash` render when the runner has `opendash` and the render pairs
/// with `prompt`, else `prompt` itself (the `pidash` render).
pub fn prompt_for_runner<'a>(
    prompt: &'a str,
    run_config: &'a Map<String, Value>,
    runner_version: &str,
) -> &'a str {
    if cli_for_runner_version(runner_version) != OPENDASH_CLI {
        return prompt;
    }
    let Some(entry) = run_config.get(PROMPT_OPENDASH_KEY) else {
        return prompt;
    };
    let paired = entry
        .get("prompt_sha256")
        .and_then(Value::as_str)
        .is_some_and(|sha| sha == sha256_hex(prompt));
    match entry.get("text").and_then(Value::as_str) {
        Some(text) if paired => text,
        _ => prompt,
    }
}

/// Test helper: assert `run_config` pairs an `opendash` render with
/// `prompt` (the `pidash` render) that differs from it only in the CLI
/// name, and answer the config without the pairing (what the run's goldens
/// predate).
#[cfg(test)]
pub(crate) fn strip_paired_opendash(run_config: &Value, prompt: &str) -> Value {
    let map = run_config.as_object().expect("run_config object");
    assert_ne!(
        prompt_for_runner(prompt, map, "0.1.38"),
        prompt,
        "an opendash render pairs with the prompt"
    );
    let opendash = prompt_for_runner(prompt, map, "0.1.38");
    assert_eq!(opendash.replace(OPENDASH_CLI, LEGACY_CLI), prompt);
    assert_eq!(prompt_for_runner(prompt, map, "0.1.37"), prompt);
    let mut map = map.clone();
    map.remove(PROMPT_OPENDASH_KEY);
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
    fn prompt_for_runner_uses_the_paired_render() {
        let config = stamp_opendash_prompt(&json!({"model": "m"}), "pidash a", Some("opendash a"));
        let map = config.as_object().unwrap();
        assert_eq!(map["model"], "m");
        assert_eq!(prompt_for_runner("pidash a", map, "0.1.38"), "opendash a");
        assert_eq!(prompt_for_runner("pidash a", map, "0.1.37"), "pidash a");
        assert_eq!(prompt_for_runner("pidash a", map, ""), "pidash a");
        // A prompt rewritten without its variant never gets the stale one.
        assert_eq!(prompt_for_runner("pidash b", map, "0.1.38"), "pidash b");
        // No variant stored: the prompt as is.
        assert_eq!(prompt_for_runner("x", &Map::new(), "0.1.40"), "x");
    }

    #[test]
    fn stamp_drops_equal_or_missing_variants() {
        let stamped = stamp_opendash_prompt(&json!({}), "p", Some("o"));
        assert!(stamped.get(PROMPT_OPENDASH_KEY).is_some());
        assert!(stamp_opendash_prompt(&stamped, "p", Some("p"))
            .get(PROMPT_OPENDASH_KEY)
            .is_none());
        assert!(stamp_opendash_prompt(&stamped, "p", None)
            .get(PROMPT_OPENDASH_KEY)
            .is_none());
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

    fn first_turn(
        kind: &str,
        work_type: &str,
        index: &composer::OverrideIndex,
    ) -> context::TurnOutput {
        let ctx = validation::sample_contexts(kind)
            .into_iter()
            .next()
            .expect("sample");
        // The turn builder sets `cli` itself; drop the sample's default.
        let mut ctx = ctx;
        ctx.as_object_mut().expect("object").remove(CLI_CONTEXT_KEY);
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
    /// 0.1.38 and later get `opendash`, 0.1.37, its own pre-release, odd
    /// strings and no version at all get `pidash`. The `opendash` render
    /// differs from the stored prompt only in the CLI name, and teaches no
    /// `pidash` command.
    #[test]
    fn composed_prompt_names_the_cli_by_runner_version() {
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
            assert!(command_mentions(&turn.text, LEGACY_CLI) > 0, "{label}");
            assert_eq!(command_mentions(&turn.text, OPENDASH_CLI), 0, "{label}");
            assert_eq!(
                command_mentions(opendash, LEGACY_CLI),
                0,
                "{label}: {opendash}"
            );
            assert_eq!(
                command_mentions(opendash, OPENDASH_CLI),
                command_mentions(&turn.text, LEGACY_CLI),
                "{label}"
            );
            assert_eq!(
                opendash.replace(OPENDASH_CLI, LEGACY_CLI),
                turn.text,
                "{label}"
            );

            let config = stamp_opendash_prompt(&json!({}), &turn.text, Some(opendash));
            let config = config.as_object().expect("object");
            for (version, want) in [
                ("0.1.38", OPENDASH_CLI),
                ("0.1.40", OPENDASH_CLI),
                ("0.1.37", LEGACY_CLI),
                ("0.1.38-rc.1", LEGACY_CLI),
                ("not-a-version", LEGACY_CLI),
                ("", LEGACY_CLI),
            ] {
                let sent = prompt_for_runner(&turn.text, config, version);
                let other = if want == OPENDASH_CLI {
                    LEGACY_CLI
                } else {
                    OPENDASH_CLI
                };
                assert!(command_mentions(sent, want) > 0, "{label} @ {version:?}");
                assert_eq!(command_mentions(sent, other), 0, "{label} @ {version:?}");
            }
        }
    }

    /// Workspace overrides are user text: a literal `pidash` stays as
    /// written in both renders, while `{{ cli }}` follows the runner.
    #[test]
    fn overrides_keep_their_text_and_may_use_the_variable() {
        let rows = [composer::OverrideRow {
            workspace_id: "ws".to_owned(),
            section_key: "implementation".to_owned(),
            body: "Literal: `pidash workpad update`. Variable: `{{ cli }} run finish`.\n"
                .to_owned(),
            version: 1,
            is_active: true,
            user_id: None,
        }];
        let index = composer::build_override_index(Some("ws"), None, &rows);
        let turn = first_turn(recipes::KIND_CODING_TASK, "software", &index);
        let opendash = turn.opendash_text.expect("opendash render");
        assert!(turn
            .text
            .contains("Literal: `pidash workpad update`. Variable: `pidash run finish`."));
        assert!(
            opendash.contains("Literal: `pidash workpad update`. Variable: `opendash run finish`.")
        );
    }

    #[test]
    fn with_cli_sets_the_variable() {
        assert_eq!(
            with_cli(&json!({"a": 1}), "opendash"),
            json!({"a": 1, "cli": "opendash"})
        );
        assert_eq!(with_cli(&json!(null), "pidash"), json!(null));
    }
}
