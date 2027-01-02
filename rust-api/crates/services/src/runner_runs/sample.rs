#![forbid(unsafe_code)]

//! The first-run sample ticket (PDASHOSS01-395), port of
//! `apps/api/pi_dash/runner/services/sample.py`.
//!
//! Starting the sample gives a project one sample issue, pinned to the
//! runner the person just enrolled, and one run on it (the endpoint lives
//! in the api crate). The run's `assign` frame carries `sample =
//! {file_name, expected_content}`; a runner that knows the field launches
//! the agent under its sample policy and checks the output itself. Its
//! completion reports `done_payload.sample_result`.
//!
//! [`apply_sample_result`] is the terminal hook: once that result is
//! verified again here against the spec the server sent, the content is
//! posted on the issue and the issue moves to Done. Anything else leaves
//! the issue where it is, with a comment saying why.

use chrono::{DateTime, Utc};
use opendash_db::entity as orm;
use opendash_db::orm_tx::{into_sqlx, TxConn};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set,
};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::lifecycle::CommentPlan;
use crate::domain::comments as comment_domain;
use crate::domain::scope::{ScopeError, ScopedIssue};

/// `Issue.external_source` of the sample issue; `external_id` is the
/// project id, so the pair names the one sample issue of a project.
pub const SAMPLE_EXTERNAL_SOURCE: &str = "pidash_sample";

/// The sample launch policy version a runner must report
/// (`sample_policy` in its Hello, kept in `dev_metadata`). A runner
/// without it ignores the `sample` field and would run the prompt under
/// the operator's own agent config.
pub const SAMPLE_POLICY_VERSION: u64 = 1;

/// `runner_applies_sample_policy(runner)`: `dev_metadata.sample_policy`
/// is an int (not a bool or float) of at least [`SAMPLE_POLICY_VERSION`].
pub fn runner_applies_sample_policy(dev_metadata: &Value) -> bool {
    match dev_metadata.get("sample_policy") {
        Some(Value::Number(version)) => version
            .as_u64()
            .is_some_and(|version| version >= SAMPLE_POLICY_VERSION),
        _ => false,
    }
}

/// What the sample run must produce: one plain file name (the runner
/// rejects anything else) and one short line of text.
pub const SAMPLE_FILE_NAME: &str = "hello-pidash.txt";
pub const SAMPLE_EXPECTED_CONTENT: &str = "Hello from Open Dash!";

pub const SAMPLE_ISSUE_TITLE: &str = "Sample ticket: write hello-pidash.txt";

pub const SAMPLE_ISSUE_DESCRIPTION_HTML: &str = concat!(
    "<p>This is the Open Dash sample ticket. It checks that your runner can take",
    " work: the agent writes one file, <code>hello-pidash.txt</code>, into the",
    " runner's working directory, and the runner checks the file itself.</p>",
    "<p>The working directory is where the run happens. It is not a security",
    " boundary.</p>",
    "<p>When the check passes, the file's content is posted here and this",
    " ticket moves to Done.</p>",
);

/// Plain prompt: no Open Dash CLI and no git steps. The runner's sample
/// policy, not this text, is what limits the agent.
pub const SAMPLE_PROMPT: &str = concat!(
    "This is the Open Dash sample ticket.\n\n",
    "Create a file named hello-pidash.txt in the current working directory.",
    " It must contain exactly this one line:\n\n",
    "Hello from Open Dash!\n\n",
    "Do not create, change or delete any other file, do not run commands and",
    " do not use the network. When the file is written, you are done.",
);

/// The `sample` object sent on the `assign` frame (`sample_spec()`).
pub fn sample_spec() -> Value {
    let mut spec = Map::with_capacity(2);
    spec.insert(
        "file_name".to_owned(),
        Value::String(SAMPLE_FILE_NAME.to_owned()),
    );
    spec.insert(
        "expected_content".to_owned(),
        Value::String(SAMPLE_EXPECTED_CONTENT.to_owned()),
    );
    Value::Object(spec)
}

/// The sample run's stored `run_config`: `{"sample": sample_spec()}`.
pub fn sample_run_config() -> Value {
    let mut config = Map::with_capacity(1);
    config.insert("sample".to_owned(), sample_spec());
    Value::Object(config)
}

/// `(run.run_config or {}).get("sample")` is truthy.
pub fn is_sample_run(run_config: &Value) -> bool {
    match run_config.get("sample") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0),
    }
}

/// A runner-reported result that matches the spec the server sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedSample {
    pub file_name: String,
    pub content: String,
    pub sha256: String,
}

pub const WHY_NO_RESULT: &str = concat!(
    "The runner did not report a checked result. Update the Open Dash CLI on",
    " the runner's machine and run the sample again."
);
pub const WHY_NOT_CONFIRMED: &str = "The runner did not confirm the output file.";
pub const WHY_OTHER_FILE: &str = "The runner reported a different file than the sample asked for.";
pub const WHY_OTHER_CONTENT: &str =
    "The reported file content is not the text the sample asked for.";
pub const WHY_BAD_CHECKSUM: &str = "The reported checksum does not match the reported content.";

/// Trailing line endings are not significant (the runner's rule too):
/// Python `text.rstrip("\r\n")`.
fn normalize(text: &str) -> &str {
    text.trim_end_matches(['\r', '\n'])
}

/// `dict.get(key)` with JSON `null` reading as Python `None`, like a
/// missing key.
fn get_non_null<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    map.get(key).filter(|value| !value.is_null())
}

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `verified_result(run)`: the result when the run's reported sample
/// result matches the spec this server sent, else why not.
pub fn verified_result(
    run_config: &Value,
    done_payload: Option<&Value>,
) -> Result<VerifiedSample, &'static str> {
    let empty = Map::new();
    let spec = run_config
        .get("sample")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let payload = done_payload.and_then(Value::as_object).unwrap_or(&empty);
    let Some(result) = payload.get("sample_result").and_then(Value::as_object) else {
        return Err(WHY_NO_RESULT);
    };
    let content = match (result.get("verified"), result.get("content")) {
        (Some(Value::Bool(true)), Some(Value::String(content))) => content,
        _ => return Err(WHY_NOT_CONFIRMED),
    };
    if get_non_null(result, "file_name") != get_non_null(spec, "file_name") {
        return Err(WHY_OTHER_FILE);
    }
    let expected = spec
        .get("expected_content")
        .and_then(Value::as_str)
        .unwrap_or("");
    if normalize(content) != normalize(expected) {
        return Err(WHY_OTHER_CONTENT);
    }
    let digest = sha256_hex(content);
    if result.get("sha256").and_then(Value::as_str) != Some(digest.as_str()) {
        return Err(WHY_BAD_CHECKSUM);
    }
    let file_name = result
        .get("file_name")
        .and_then(Value::as_str)
        .ok_or(WHY_OTHER_FILE)?;
    Ok(VerifiedSample {
        file_name: file_name.to_owned(),
        content: content.clone(),
        sha256: digest,
    })
}

/// Django's `conditional_escape` on a plain string (`&`, `<`, `>`, `"`,
/// `'`), as `format_html` applies it to each argument.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            c => out.push(c),
        }
    }
    out
}

/// The comment posted when the sample passed.
pub fn passed_comment_html(result: &VerifiedSample) -> String {
    format!(
        "<p>The sample passed. The runner checked <code>{}</code> in its working \
         directory and found:</p><pre><code>{}</code></pre><p>sha256: <code>{}</code></p>",
        escape(&result.file_name),
        escape(&result.content),
        escape(&result.sha256),
    )
}

/// The comment posted when a completed sample run's result could not be
/// confirmed.
pub fn unconfirmed_comment_html(why: &str) -> String {
    format!(
        "<p>The sample run finished, but its result could not be confirmed. {}</p>",
        escape(why)
    )
}

/// The statuses that end a sample run with no result and no other
/// comment (`FAILED` already gets the generic failure comment).
const ENDED_WITHOUT_RESULT: [&str; 3] = ["blocked", "cancelled", "refused"];

/// The comment for a sample run that ended blocked, cancelled or refused.
pub fn ended_comment_html(status: &str) -> String {
    format!(
        "<p>The sample run ended without a result ({}). Run the sample again to retry.</p>",
        escape(status)
    )
}

/// Who writes the hook's rows: the agent system user is the comment and
/// activity actor; `created_by` is the ambient request user (the runner
/// owner on daemon endpoints, `None` on worker paths).
#[derive(Debug, Clone, Copy)]
pub struct SampleActors {
    pub agent_user_id: Uuid,
    pub created_by: Option<Uuid>,
}

/// The issue facts the hook needs.
struct IssueFacts {
    id: Uuid,
    project_id: Uuid,
    workspace_id: Uuid,
    state_id: Option<Uuid>,
}

/// `apply_sample_result(run)`: the terminal hook for a sample run, run
/// once per run inside the terminal-effects transaction (the caller wraps
/// it in a savepoint and logs a failure). Failures already get the
/// generic failure comment; this handles `COMPLETED` only.
pub async fn apply_sample_result(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    run_id: Uuid,
    actors: SampleActors,
) -> Result<Option<SampleStateMove>, sqlx::Error> {
    let run = orm::agent_run::Entity::find_by_id(run_id)
        .select_only()
        .columns([
            orm::agent_run::Column::Status,
            orm::agent_run::Column::RunConfig,
            orm::agent_run::Column::DonePayload,
            orm::agent_run::Column::WorkItemId,
        ])
        .into_tuple::<(String, Value, Option<Value>, Option<Uuid>)>()
        .one(&TxConn::new(tx))
        .await
        .map_err(into_sqlx)?;
    let Some((status, run_config, done_payload, Some(work_item_id))) = run else {
        return Ok(None);
    };
    let ended_without_result = ENDED_WITHOUT_RESULT.contains(&status.as_str());
    if !is_sample_run(&run_config) || (status != "completed" && !ended_without_result) {
        return Ok(None);
    }
    let issue = orm::issues::Entity::find_by_id(work_item_id)
        .select_only()
        .columns([
            orm::issues::Column::Id,
            orm::issues::Column::ProjectId,
            orm::issues::Column::WorkspaceId,
            orm::issues::Column::StateId,
        ])
        .into_tuple::<(Uuid, Uuid, Uuid, Option<Uuid>)>()
        .one(&TxConn::new(tx))
        .await
        .map_err(into_sqlx)?;
    let Some((id, project_id, workspace_id, state_id)) = issue else {
        return Ok(None);
    };
    let issue = IssueFacts {
        id,
        project_id,
        workspace_id,
        state_id,
    };
    if ended_without_result {
        post_comment(tx, &issue, actors, ended_comment_html(&status)).await?;
        return Ok(None);
    }
    match verified_result(&run_config, done_payload.as_ref()) {
        Err(why) => {
            post_comment(tx, &issue, actors, unconfirmed_comment_html(why)).await?;
            Ok(None)
        }
        Ok(result) => {
            post_comment(tx, &issue, actors, passed_comment_html(&result)).await?;
            move_to_done(tx, &issue, actors).await
        }
    }
}

/// `IssueComment.objects.create(..., speaker_type=SYSTEM)` by the agent
/// system user: speaker label and run stay at their defaults.
async fn post_comment(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    issue: &IssueFacts,
    actors: SampleActors,
    html: String,
) -> Result<(), sqlx::Error> {
    let plan = CommentPlan::system(html);
    let empty_json = Value::Object(Map::new());
    let empty_list: Vec<String> = Vec::new();
    let now = Utc::now();
    let scope = ScopedIssue::resolve(&TxConn::new(tx), issue.id, issue.project_id)
        .await
        .map_err(|error| match error {
            ScopeError::NotFound => sqlx::Error::RowNotFound,
            ScopeError::Db(error) => into_sqlx(error),
        })?;
    let rows = comment_domain::CommentRows {
        id: Uuid::new_v4(),
        description_id: Uuid::new_v4(),
        created_at: now,
        updated_at: now,
        desc_created_at: now,
        desc_updated_at: now,
        issue: scope,
        actor_id: Some(actors.agent_user_id),
        created_by: actors.created_by,
        updated_by: None,
        deleted_at: None,
        html: &plan.comment_html,
        json: &empty_json,
        stripped: &plan.comment_stripped,
        desc_stripped: Some(&plan.description_stripped),
        access: "INTERNAL",
        speaker_type: plan.speaker.value(),
        speaker_label: &plan.speaker_label,
        speaker_agent_run_id: plan.speaker_agent_run_id,
        external_id: None,
        external_source: None,
        parent_id: None,
        attachments: &empty_list,
        labels: &empty_list,
        edited_at: None,
    };
    comment_domain::insert_comment_row(&TxConn::new(tx), &rows).await?;
    comment_domain::insert_description_row(&TxConn::new(tx), &rows).await?;
    comment_domain::link_comment_description(&TxConn::new(tx), rows.id, rows.description_id)
        .await?;
    Ok(())
}

/// `_done_state(project)`: the completed state named "Done", else the
/// first completed state (`State.objects`: not deleted, not the triage
/// group, not hidden; `Meta.ordering` is `sequence`).
async fn done_state(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    project_id: Uuid,
) -> Result<Option<(Uuid, String)>, sqlx::Error> {
    use orm::states::{Column, Entity};
    let base = || {
        Entity::find()
            .select_only()
            .columns([Column::Id, Column::Name])
            .filter(Column::ProjectId.eq(project_id))
            .filter(Column::Group.eq("completed"))
            .filter(Column::IsHidden.eq(false))
            .filter(Column::DeletedAt.is_null())
            .order_by_asc(Column::Sequence)
    };
    let named = base()
        .filter(Column::Name.eq("Done"))
        .into_tuple::<(Uuid, String)>()
        .one(&TxConn::new(tx))
        .await
        .map_err(into_sqlx)?;
    if named.is_some() {
        return Ok(named);
    }
    base()
        .into_tuple::<(Uuid, String)>()
        .one(&TxConn::new(tx))
        .await
        .map_err(into_sqlx)
}

/// `_move_to_done(issue)`: `issue.save(update_fields=["state",
/// "completed_at", "updated_at"])` (completed group stamps
/// `completed_at`) plus the state `IssueActivity` by the agent user.
/// The post-save signals that save fires (completion comment and the
/// orchestration transition, which disarms a ticker left armed by a
/// ticking state) are the returned [`SampleStateMove`], fired by the
/// caller once the transaction commits.
async fn move_to_done(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    issue: &IssueFacts,
    actors: SampleActors,
) -> Result<Option<SampleStateMove>, sqlx::Error> {
    let Some((done_id, done_name)) = done_state(tx, issue.project_id).await? else {
        return Ok(None);
    };
    set_state(tx, issue, (done_id, done_name, true), actors).await
}

/// The sample issue a restart puts back in its start state
/// ([`reset_issue_state`]).
#[derive(Debug, Clone, Copy)]
pub struct SampleIssue {
    pub id: Uuid,
    pub project_id: Uuid,
    pub workspace_id: Uuid,
    pub state_id: Option<Uuid>,
}

/// `_set_state(issue, start_state)` on a restart (`start_sample`): the
/// state change and its `IssueActivity`, a no-op when the issue is
/// already there. `start` is `(id, name)` of a non-completed state, so
/// `completed_at` is cleared. The returned move is the save's post-save
/// signals, for the caller to fire after commit ([`fire_state_move`]).
pub async fn reset_issue_state(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    issue: SampleIssue,
    start: (Uuid, String),
    actors: SampleActors,
) -> Result<Option<SampleStateMove>, sqlx::Error> {
    let facts = IssueFacts {
        id: issue.id,
        project_id: issue.project_id,
        workspace_id: issue.workspace_id,
        state_id: issue.state_id,
    };
    set_state(tx, &facts, (start.0, start.1, false), actors).await
}

/// `_set_state(issue, new)`: `issue.save(update_fields=["state",
/// "completed_at", "updated_at"])` (a completed group stamps
/// `completed_at`, any other clears it) plus the state `IssueActivity`
/// by the agent user. `new` is `(id, name, is_completed_group)`.
/// Returns the state move when the state changed (`None` when the issue
/// was already there, as the receivers return on equal states).
async fn set_state(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    issue: &IssueFacts,
    new: (Uuid, String, bool),
    actors: SampleActors,
) -> Result<Option<SampleStateMove>, sqlx::Error> {
    let (done_id, done_name, completed) = new;
    if issue.state_id == Some(done_id) {
        return Ok(None);
    }
    let old_name: Option<String> = match issue.state_id {
        Some(old_id) => orm::states::Entity::find_by_id(old_id)
            .select_only()
            .column(orm::states::Column::Name)
            .into_tuple::<String>()
            .one(&TxConn::new(tx))
            .await
            .map_err(into_sqlx)?,
        None => None,
    };
    let now: DateTime<Utc> = Utc::now();
    crate::domain::sample_issue::set_state(
        &TxConn::new(tx),
        issue.id,
        done_id,
        completed.then_some(now),
        now,
    )
    .await
    .map_err(into_sqlx)?;
    orm::issue_activities::ActiveModel {
        created_at: Set(now.fixed_offset()),
        updated_at: Set(now.fixed_offset()),
        id: Set(Uuid::new_v4()),
        verb: Set("updated".to_owned()),
        field: Set(Some("state".to_owned())),
        old_value: Set(old_name),
        new_value: Set(Some(done_name)),
        comment: Set("updated the state to".to_owned()),
        attachments: Set(Vec::new()),
        created_by_id: Set(actors.created_by),
        issue_id: Set(Some(issue.id)),
        issue_comment_id: Set(None),
        project_id: Set(issue.project_id),
        updated_by_id: Set(None),
        workspace_id: Set(issue.workspace_id),
        actor_id: Set(Some(actors.agent_user_id)),
        new_identifier: Set(Some(done_id)),
        old_identifier: Set(issue.state_id),
        epoch: Set(Some(1.0)),
        deleted_at: Set(None),
    }
    .insert(&TxConn::new(tx))
    .await
    .map_err(into_sqlx)?;
    Ok(Some(SampleStateMove {
        issue_id: issue.id,
        prev_state_id: issue.state_id,
        current_state_id: Some(done_id),
        created_by: actors.created_by,
        actor_id: actors.created_by.unwrap_or(actors.agent_user_id),
    }))
}

/// A sample issue state change whose post-save signals still have to
/// fire: Django's `issue.save()` runs `trigger_completion_comment` and
/// the orchestration `fire_state_transition` receiver
/// (`handle_issue_state_transition`, which disarms the ticker when the
/// issue leaves In Progress, In Review or In Test). Rust fires both
/// after the write commits, like every other issue save.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampleStateMove {
    pub issue_id: Uuid,
    pub prev_state_id: Option<Uuid>,
    pub current_state_id: Option<Uuid>,
    /// The ambient request user (`None` on worker paths).
    pub created_by: Option<Uuid>,
    /// Who the transition drains act for: the request user, else the
    /// agent system user.
    pub actor_id: Uuid,
}

impl SampleStateMove {
    /// The receiver's request: `actor=None`, `dispatch_immediate` and
    /// `moved_by_run` at their defaults (`True`, unset).
    pub fn fire_request(&self, now: DateTime<Utc>) -> crate::orchestration::entries::FireRequest {
        crate::orchestration::entries::FireRequest {
            issue_id: self.issue_id,
            prev_state_id: self.prev_state_id,
            current_state_id: self.current_state_id,
            dispatch_immediate: true,
            moved_by_run: None,
            now,
            jitter_secs: 0.0,
            created_by: self.created_by,
            pod_once: false,
        }
    }
}

/// Fire a committed [`SampleStateMove`]'s post-save signals through the
/// binary's [`IssueTransitionHook`], in `Issue.save()` order: the
/// completion comment, then the orchestration transition. Best-effort,
/// like the receivers: a failure is logged and the save stands.
///
/// [`IssueTransitionHook`]: crate::domain::transition::IssueTransitionHook
pub async fn fire_state_move(
    hook: &dyn crate::domain::transition::IssueTransitionHook,
    state_move: SampleStateMove,
) {
    use crate::orchestration::entries::FireOutcome;
    hook.enqueue_completion_comment(
        state_move.issue_id,
        state_move.prev_state_id,
        state_move.current_state_id,
    )
    .await;
    match hook
        .fire(state_move.actor_id, state_move.fire_request(Utc::now()))
        .await
    {
        Ok(FireOutcome::Failed { log_line, .. }) => tracing::error!("{log_line}"),
        Ok(_) => {}
        Err(()) => tracing::error!(
            issue_id = %state_move.issue_id,
            "sample: state transition fire failed"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn done(result: Value) -> Value {
        json!({"sample_result": result})
    }

    fn good() -> Value {
        json!({
            "file_name": SAMPLE_FILE_NAME,
            "content": "Hello from Open Dash!\n",
            "sha256": sha256_hex("Hello from Open Dash!\n"),
            "verified": true,
        })
    }

    #[test]
    fn sample_policy_gate_matches_django() {
        assert!(runner_applies_sample_policy(&json!({"sample_policy": 1})));
        assert!(runner_applies_sample_policy(
            &json!({"sample_policy": 2, "x": 1})
        ));
        for refused in [
            json!({}),
            json!({"sample_policy": 0}),
            json!({"sample_policy": "1"}),
            json!({"sample_policy": true}),
            json!({"sample_policy": 1.5}),
            json!({"sample_policy": -1}),
            json!([]),
            Value::Null,
        ] {
            assert!(!runner_applies_sample_policy(&refused), "{refused}");
        }
    }

    #[test]
    fn spec_and_run_config_match_django() {
        assert_eq!(
            serde_json::to_string(&sample_run_config()).expect("json"),
            r#"{"sample":{"file_name":"hello-pidash.txt","expected_content":"Hello from Open Dash!"}}"#
        );
        assert!(is_sample_run(&sample_run_config()));
        assert!(!is_sample_run(&json!({})));
        assert!(!is_sample_run(&json!({"sample": {}})));
        assert!(!is_sample_run(&json!({"sample": null})));
    }

    #[test]
    fn ended_comment_matches_django() {
        assert_eq!(
            ended_comment_html("cancelled"),
            "<p>The sample run ended without a result (cancelled). Run the sample again to retry.</p>"
        );
        assert_eq!(ENDED_WITHOUT_RESULT, ["blocked", "cancelled", "refused"]);
    }

    #[test]
    fn prompt_names_the_file_and_content() {
        assert!(SAMPLE_PROMPT.contains(&format!("Create a file named {SAMPLE_FILE_NAME} ")));
        assert!(SAMPLE_PROMPT.contains(&format!("\n\n{SAMPLE_EXPECTED_CONTENT}\n\n")));
    }

    #[test]
    fn a_matching_result_verifies() {
        let result = verified_result(&sample_run_config(), Some(&done(good()))).expect("ok");
        assert_eq!(result.file_name, SAMPLE_FILE_NAME);
        assert_eq!(result.content, "Hello from Open Dash!\n");
        assert_eq!(result.sha256, sha256_hex("Hello from Open Dash!\n"));
    }

    #[test]
    fn every_mismatch_names_its_reason() {
        let config = sample_run_config();
        assert_eq!(verified_result(&config, None), Err(WHY_NO_RESULT));
        assert_eq!(
            verified_result(&config, Some(&json!({"sample_result": "x"}))),
            Err(WHY_NO_RESULT)
        );
        let mut unverified = good();
        unverified["verified"] = json!(1);
        assert_eq!(
            verified_result(&config, Some(&done(unverified))),
            Err(WHY_NOT_CONFIRMED)
        );
        let mut no_content = good();
        no_content["content"] = json!(null);
        assert_eq!(
            verified_result(&config, Some(&done(no_content))),
            Err(WHY_NOT_CONFIRMED)
        );
        let mut other_file = good();
        other_file["file_name"] = json!("other.txt");
        assert_eq!(
            verified_result(&config, Some(&done(other_file))),
            Err(WHY_OTHER_FILE)
        );
        let mut other_content = good();
        other_content["content"] = json!("Hello?");
        other_content["sha256"] = json!(sha256_hex("Hello?"));
        assert_eq!(
            verified_result(&config, Some(&done(other_content))),
            Err(WHY_OTHER_CONTENT)
        );
        let mut bad_sum = good();
        bad_sum["sha256"] = json!(sha256_hex("something else"));
        assert_eq!(
            verified_result(&config, Some(&done(bad_sum))),
            Err(WHY_BAD_CHECKSUM)
        );
    }

    #[test]
    fn comments_escape_like_format_html() {
        let html = passed_comment_html(&VerifiedSample {
            file_name: "a<b>.txt".to_owned(),
            content: "x & 'y'".to_owned(),
            sha256: "abc".to_owned(),
        });
        assert_eq!(
            html,
            "<p>The sample passed. The runner checked <code>a&lt;b&gt;.txt</code> in its \
             working directory and found:</p><pre><code>x &amp; &#x27;y&#x27;</code></pre>\
             <p>sha256: <code>abc</code></p>"
        );
        assert_eq!(
            unconfirmed_comment_html(WHY_NO_RESULT),
            "<p>The sample run finished, but its result could not be confirmed. The runner \
             did not report a checked result. Update the Open Dash CLI on the runner&#x27;s \
             machine and run the sample again.</p>"
        );
    }
}
