//! The CLI name and env-variable prefix agent prompts teach, chosen per
//! executing runner.
//!
//! Prompts render every command example from the `{{ cli }}` template
//! variable instead of a literal `pidash`, and every runner environment
//! variable prefix from `{{ env_prefix }}` instead of a literal `PIDASH_`.
//! Which names are safe depends on the runner that executes the run, and
//! that runner is usually unknown when the prompt is composed: issue and
//! scheduler runs are rendered at creation and queued, and any idle runner
//! in the pod may take them later. So the composer renders the prompt for
//! each runner tier:
//!
//! * `agent_run.prompt` holds the legacy render (`pidash` + `PIDASH_`), the
//!   safe default every runner can execute and the text every non-runner
//!   reader sees;
//! * `run_config[`[`PROMPT_OPENDASH_KEY`]`]` holds the SHA-256 of the
//!   legacy render paired with:
//!   - `"text"`: the `opendash` + `PIDASH_` render, for runners from
//!     [`OPENDASH_MIN_RUNNER_VERSION`] (`0.1.38`) up to `0.1.39` (which put
//!     `opendash` on `PATH` but only export `PIDASH_*`);
//!   - `"text_opendash_env"`: the `opendash` + `OPENDASH_` render, for
//!     runners from [`OPENDASH_ENV_MIN_RUNNER_VERSION`] (`0.1.40`) on
//!     (the first release that exports `OPENDASH_*` for agents, PR #3730).
//!
//! The assign frame picks the text when the runner is finally known
//! ([`prompt_for_runner`]). A stale pairing (the prompt was rewritten
//! without the variants) falls back to `prompt`.

use serde_json::{Map, Value};

/// Template variable holding the CLI name (`{{ cli }}`).
pub const CLI_CONTEXT_KEY: &str = "cli";

/// The CLI name every runner version has; the default.
pub const LEGACY_CLI: &str = "pidash";

/// The Open Dash CLI name, on the agent's `PATH` from runner 0.1.38.
pub const OPENDASH_CLI: &str = "opendash";

/// First runner release that guarantees `opendash` on the agent's `PATH`.
pub const OPENDASH_MIN_RUNNER_VERSION: (u64, u64, u64) = (0, 1, 38);

/// Template variable holding the runner environment variable prefix
/// (`{{ env_prefix }}`).
pub const ENV_PREFIX_CONTEXT_KEY: &str = "env_prefix";

/// The environment variable prefix older runners (< 0.1.40) export.
pub const LEGACY_ENV_PREFIX: &str = "PIDASH_";

/// The Open Dash environment variable prefix, exported for agents from
/// runner 0.1.40 (PR #3730, `runner/src/util/env_names.rs`).
pub const OPENDASH_ENV_PREFIX: &str = "OPENDASH_";

/// First runner release that exports `OPENDASH_*` environment variables for
/// agents. `0.1.38`–`0.1.39` put `opendash` on `PATH` but only set
/// `PIDASH_*`, so this threshold is distinct from
/// [`OPENDASH_MIN_RUNNER_VERSION`].
pub const OPENDASH_ENV_MIN_RUNNER_VERSION: (u64, u64, u64) = (0, 1, 40);

/// `run_config` key holding the `opendash` renders of the run's prompt.
/// Server-only: the assign frame copies named keys, never this one.
pub const PROMPT_OPENDASH_KEY: &str = "prompt_opendash";

/// Field inside [`PROMPT_OPENDASH_KEY`] holding the render for runners from
/// [`OPENDASH_ENV_MIN_RUNNER_VERSION`] on (`opendash` + `OPENDASH_*`).
pub const PROMPT_OPENDASH_ENV_TEXT_FIELD: &str = "text_opendash_env";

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

/// True when `version` parses as semver and is at least `min`. A
/// pre-release of `min` itself (`0.1.40-rc.1`) orders before `min` and
/// returns `false`; a pre-release of any later version returns `true`.
fn version_at_least(version: &str, min: (u64, u64, u64)) -> bool {
    match parse_version(version) {
        Some((triple, prerelease)) => triple > min || (triple == min && !prerelease),
        None => false,
    }
}

/// The CLI name to teach an agent on a runner reporting `version`.
///
/// `opendash` from [`OPENDASH_MIN_RUNNER_VERSION`] on; `pidash` for older,
/// empty (never said hello) or unparsable versions. A pre-release of the
/// threshold itself (`0.1.38-rc.1`) orders before it (semver) and keeps
/// `pidash`; a pre-release of any later version gets `opendash`.
pub fn cli_for_runner_version(version: &str) -> &'static str {
    if version_at_least(version, OPENDASH_MIN_RUNNER_VERSION) {
        OPENDASH_CLI
    } else {
        LEGACY_CLI
    }
}

/// The environment variable prefix to teach an agent on a runner reporting
/// `version`.
///
/// `OPENDASH_` from [`OPENDASH_ENV_MIN_RUNNER_VERSION`] (`0.1.40`) on;
/// `PIDASH_` for older (`0.1.38`–`0.1.39` included), empty or unparsable
/// versions. A pre-release of `0.1.40` (`0.1.40-rc.1`) keeps `PIDASH_`; a
/// pre-release of any later version gets `OPENDASH_`.
pub fn env_prefix_for_runner_version(version: &str) -> &'static str {
    if version_at_least(version, OPENDASH_ENV_MIN_RUNNER_VERSION) {
        OPENDASH_ENV_PREFIX
    } else {
        LEGACY_ENV_PREFIX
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

/// `context` with both `cli` and `env_prefix` set. A non-object context
/// passes through unchanged (the renderer reports its own error for it).
pub fn with_runner_naming(context: &Value, cli_name: &str, env_prefix: &str) -> Value {
    let mut out = context.clone();
    if let Value::Object(map) = &mut out {
        map.insert(
            CLI_CONTEXT_KEY.to_owned(),
            Value::String(cli_name.to_owned()),
        );
        map.insert(
            ENV_PREFIX_CONTEXT_KEY.to_owned(),
            Value::String(env_prefix.to_owned()),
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

/// `run_config` with the [`PROMPT_OPENDASH_KEY`] pairing for `prompt` (the
/// legacy `pidash` + `PIDASH_` render) set to `opendash` (`opendash` +
/// `PIDASH_`, for `0.1.38`–`0.1.39`) and `opendash_env` (`opendash` +
/// `OPENDASH_`, for `>= 0.1.40`), or removed when neither differs from
/// `prompt`. A non-object `run_config` becomes an object.
pub fn stamp_opendash_prompts(
    run_config: &Value,
    prompt: &str,
    opendash: Option<&str>,
    opendash_env: Option<&str>,
) -> Value {
    let mut map = run_config.as_object().cloned().unwrap_or_default();
    let cli_text = opendash.filter(|text| *text != prompt);
    let env_text = opendash_env.filter(|text| *text != prompt);
    if cli_text.is_none() && env_text.is_none() {
        map.remove(PROMPT_OPENDASH_KEY);
        return Value::Object(map);
    }
    let mut entry = Map::new();
    entry.insert("prompt_sha256".to_owned(), Value::String(sha256_hex(prompt)));
    if let Some(text) = cli_text {
        entry.insert("text".to_owned(), Value::String(text.to_owned()));
    }
    if let Some(text) = env_text {
        entry.insert(
            PROMPT_OPENDASH_ENV_TEXT_FIELD.to_owned(),
            Value::String(text.to_owned()),
        );
    }
    map.insert(PROMPT_OPENDASH_KEY.to_owned(), Value::Object(entry));
    Value::Object(map)
}

/// Convenience wrapper over [`stamp_opendash_prompts`] when only the CLI
/// variant is provided.
pub fn stamp_opendash_prompt(run_config: &Value, prompt: &str, opendash: Option<&str>) -> Value {
    stamp_opendash_prompts(run_config, prompt, opendash, None)
}

/// The prompt text to send a runner reporting `runner_version`:
///
/// * `>= 0.1.40`: `text_opendash_env` (`opendash` + `OPENDASH_*`) when
///   present and paired, falling back to `text` (for runs queued before
///   `text_opendash_env` existed), else `prompt`;
/// * `0.1.38`–`0.1.39`: `text` (`opendash` + `PIDASH_*`) when present and
///   paired, else `prompt`;
/// * `< 0.1.38` or unknown: `prompt` itself (`pidash` + `PIDASH_*`).
pub fn prompt_for_runner<'a>(
    prompt: &'a str,
    run_config: &'a Map<String, Value>,
    runner_version: &str,
) -> &'a str {
    let wants_opendash_env =
        env_prefix_for_runner_version(runner_version) == OPENDASH_ENV_PREFIX;
    let wants_opendash_cli = cli_for_runner_version(runner_version) == OPENDASH_CLI;
    if !wants_opendash_cli && !wants_opendash_env {
        return prompt;
    }
    let Some(entry) = run_config.get(PROMPT_OPENDASH_KEY) else {
        return prompt;
    };
    let paired = entry
        .get("prompt_sha256")
        .and_then(Value::as_str)
        .is_some_and(|sha| sha == sha256_hex(prompt));
    if !paired {
        return prompt;
    }
    if wants_opendash_env {
        if let Some(text) = entry
            .get(PROMPT_OPENDASH_ENV_TEXT_FIELD)
            .and_then(Value::as_str)
        {
            return text;
        }
    }
    entry
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or(prompt)
}

/// Test helper: assert `run_config` pairs the `opendash` renders with
/// `prompt` (the legacy render) and answer the config without the pairing
/// (what the run's goldens predate).
#[cfg(test)]
pub(crate) fn strip_paired_opendash(run_config: &Value, prompt: &str) -> Value {
    let map = run_config.as_object().expect("run_config object");
    assert_eq!(prompt_for_runner(prompt, map, "0.1.37"), prompt);
    let opendash_38 = prompt_for_runner(prompt, map, "0.1.38");
    assert_ne!(
        opendash_38, prompt,
        "an opendash render pairs with the prompt"
    );
    assert_eq!(opendash_38.replace(OPENDASH_CLI, LEGACY_CLI), prompt);
    assert_eq!(prompt_for_runner(prompt, map, "0.1.39"), opendash_38);
    let opendash_40 = prompt_for_runner(prompt, map, "0.1.40");
    assert_ne!(
        opendash_40, opendash_38,
        "an opendash env render pairs with the prompt"
    );
    assert_eq!(
        opendash_40
            .replace(OPENDASH_ENV_PREFIX, LEGACY_ENV_PREFIX)
            .replace(OPENDASH_CLI, LEGACY_CLI),
        prompt
    );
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
    fn version_threshold_picks_the_env_prefix() {
        for (version, want) in [
            ("0.1.40", OPENDASH_ENV_PREFIX),
            ("v0.1.40", OPENDASH_ENV_PREFIX),
            ("0.1.40+abc123", OPENDASH_ENV_PREFIX),
            ("0.1.41", OPENDASH_ENV_PREFIX),
            ("0.1.41-rc.1", OPENDASH_ENV_PREFIX),
            ("0.1.44", OPENDASH_ENV_PREFIX),
            ("0.2.0", OPENDASH_ENV_PREFIX),
            ("1.0.0", OPENDASH_ENV_PREFIX),
            ("0.1.39", LEGACY_ENV_PREFIX),
            ("0.1.38", LEGACY_ENV_PREFIX),
            ("0.1.40-rc.1", LEGACY_ENV_PREFIX),
            ("0.1.40-", LEGACY_ENV_PREFIX),
            ("0.1.37", LEGACY_ENV_PREFIX),
            ("", LEGACY_ENV_PREFIX),
            ("0.1", LEGACY_ENV_PREFIX),
            ("dev", LEGACY_ENV_PREFIX),
        ] {
            assert_eq!(env_prefix_for_runner_version(version), want, "{version:?}");
        }
    }

    #[test]
    fn prompt_for_runner_uses_the_paired_render() {
        let config = stamp_opendash_prompts(
            &json!({"model": "m"}),
            "pidash a PIDASH_RUN_ID",
            Some("opendash a PIDASH_RUN_ID"),
            Some("opendash a OPENDASH_RUN_ID"),
        );
        let map = config.as_object().unwrap();
        assert_eq!(map["model"], "m");
        assert_eq!(
            prompt_for_runner("pidash a PIDASH_RUN_ID", map, "0.1.40"),
            "opendash a OPENDASH_RUN_ID"
        );
        assert_eq!(
            prompt_for_runner("pidash a PIDASH_RUN_ID", map, "0.1.39"),
            "opendash a PIDASH_RUN_ID"
        );
        assert_eq!(
            prompt_for_runner("pidash a PIDASH_RUN_ID", map, "0.1.38"),
            "opendash a PIDASH_RUN_ID"
        );
        assert_eq!(
            prompt_for_runner("pidash a PIDASH_RUN_ID", map, "0.1.40-rc.1"),
            "opendash a PIDASH_RUN_ID"
        );
        assert_eq!(
            prompt_for_runner("pidash a PIDASH_RUN_ID", map, "0.1.37"),
            "pidash a PIDASH_RUN_ID"
        );
        assert_eq!(
            prompt_for_runner("pidash a PIDASH_RUN_ID", map, ""),
            "pidash a PIDASH_RUN_ID"
        );
        // A prompt rewritten without its variants never gets a stale one.
        assert_eq!(
            prompt_for_runner("pidash b", map, "0.1.40"),
            "pidash b"
        );
        // A run stored before `text_opendash_env` existed falls back to `text`
        // for >= 0.1.40 rather than reverting to `pidash`.
        let legacy_stamped =
            stamp_opendash_prompt(&json!({}), "pidash a", Some("opendash a"));
        let legacy_map = legacy_stamped.as_object().unwrap();
        assert_eq!(
            prompt_for_runner("pidash a", legacy_map, "0.1.40"),
            "opendash a"
        );
        // No variant stored: the prompt as is.
        assert_eq!(prompt_for_runner("x", &Map::new(), "0.1.40"), "x");
    }

    #[test]
    fn stamp_drops_equal_or_missing_variants() {
        let stamped = stamp_opendash_prompts(&json!({}), "p", Some("o"), Some("e"));
        assert!(stamped.get(PROMPT_OPENDASH_KEY).is_some());
        assert!(stamp_opendash_prompts(&stamped, "p", Some("p"), Some("p"))
            .get(PROMPT_OPENDASH_KEY)
            .is_none());
        assert!(stamp_opendash_prompts(&stamped, "p", None, None)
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
        // The turn builder sets `cli` and `env_prefix` itself; drop the sample's defaults.
        let mut ctx = ctx;
        let obj = ctx.as_object_mut().expect("object");
        obj.remove(CLI_CONTEXT_KEY);
        obj.remove(ENV_PREFIX_CONTEXT_KEY);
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
            let opendash_env = turn
                .opendash_env_text
                .as_deref()
                .unwrap_or_else(|| panic!("{label}: an opendash env render exists"));
            assert!(command_mentions(&turn.text, LEGACY_CLI) > 0, "{label}");
            assert_eq!(command_mentions(&turn.text, OPENDASH_CLI), 0, "{label}");
            assert!(turn.text.contains(LEGACY_ENV_PREFIX), "{label}");
            assert!(!turn.text.contains(OPENDASH_ENV_PREFIX), "{label}");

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
            assert!(opendash.contains(LEGACY_ENV_PREFIX), "{label}");
            assert!(!opendash.contains(OPENDASH_ENV_PREFIX), "{label}");
            assert_eq!(
                opendash.replace(OPENDASH_CLI, LEGACY_CLI),
                turn.text,
                "{label}"
            );

            assert_eq!(
                command_mentions(opendash_env, LEGACY_CLI),
                0,
                "{label}: {opendash_env}"
            );
            assert_eq!(
                command_mentions(opendash_env, OPENDASH_CLI),
                command_mentions(&turn.text, LEGACY_CLI),
                "{label}"
            );
            assert!(opendash_env.contains(OPENDASH_ENV_PREFIX), "{label}");
            assert!(!opendash_env.contains(LEGACY_ENV_PREFIX), "{label}");
            assert_eq!(
                opendash_env
                    .replace(OPENDASH_ENV_PREFIX, LEGACY_ENV_PREFIX)
                    .replace(OPENDASH_CLI, LEGACY_CLI),
                turn.text,
                "{label}"
            );

            let config = stamp_opendash_prompts(
                &json!({}),
                &turn.text,
                Some(opendash),
                Some(opendash_env),
            );
            let config = config.as_object().expect("object");
            for (version, want_cli, want_env) in [
                ("0.1.37", LEGACY_CLI, LEGACY_ENV_PREFIX),
                ("0.1.38-rc.1", LEGACY_CLI, LEGACY_ENV_PREFIX),
                ("0.1.38", OPENDASH_CLI, LEGACY_ENV_PREFIX),
                ("0.1.39", OPENDASH_CLI, LEGACY_ENV_PREFIX),
                ("0.1.40-rc.1", OPENDASH_CLI, LEGACY_ENV_PREFIX),
                ("0.1.40", OPENDASH_CLI, OPENDASH_ENV_PREFIX),
                ("0.1.44", OPENDASH_CLI, OPENDASH_ENV_PREFIX),
                ("not-a-version", LEGACY_CLI, LEGACY_ENV_PREFIX),
                ("", LEGACY_CLI, LEGACY_ENV_PREFIX),
            ] {
                let sent = prompt_for_runner(&turn.text, config, version);
                let other_cli = if want_cli == OPENDASH_CLI {
                    LEGACY_CLI
                } else {
                    OPENDASH_CLI
                };
                let other_env = if want_env == OPENDASH_ENV_PREFIX {
                    LEGACY_ENV_PREFIX
                } else {
                    OPENDASH_ENV_PREFIX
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
                assert!(sent.contains(want_env), "{label} @ {version:?}");
                assert!(!sent.contains(other_env), "{label} @ {version:?}");
            }
        }
    }

    /// Workspace overrides are user text: a literal `pidash` or `PIDASH_*`
    /// stays as written in every render, while `{{ cli }}` and
    /// `{{ env_prefix }}` follow the runner.
    #[test]
    fn overrides_keep_their_text_and_may_use_the_variable() {
        let rows = [composer::OverrideRow {
            workspace_id: "ws".to_owned(),
            section_key: "implementation".to_owned(),
            body: "Literal: `pidash workpad update` (`PIDASH_RUN_ID`). Variable: `{{ cli }} run finish` (`{{ env_prefix }}RUN_ID`).\n"
                .to_owned(),
            version: 1,
            is_active: true,
            user_id: None,
        }];
        let index = composer::build_override_index(Some("ws"), None, &rows);
        let turn = first_turn(recipes::KIND_CODING_TASK, "software", &index);
        let opendash = turn.opendash_text.expect("opendash render");
        let opendash_env = turn.opendash_env_text.expect("opendash env render");
        assert!(turn.text.contains(
            "Literal: `pidash workpad update` (`PIDASH_RUN_ID`). Variable: `pidash run finish` (`PIDASH_RUN_ID`)."
        ));
        assert!(opendash.contains(
            "Literal: `pidash workpad update` (`PIDASH_RUN_ID`). Variable: `opendash run finish` (`PIDASH_RUN_ID`)."
        ));
        assert!(opendash_env.contains(
            "Literal: `pidash workpad update` (`PIDASH_RUN_ID`). Variable: `opendash run finish` (`OPENDASH_RUN_ID`)."
        ));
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
