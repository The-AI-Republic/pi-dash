// Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

//! `pidash member …` subcommands, and the user resolver behind
//! `pidash issue create|patch --assignee`.
//!
//! `member list` wraps the v1 project members endpoint
//! (`GET /workspaces/<slug>/projects/<project>/members/`), which returns a
//! plain JSON array of users (`id`, `display_name`, `first_name`,
//! `last_name`, `email`, …). The output is that array verbatim, so a caller
//! can turn a person's name into the UUID other tools want.
//!
//! `--assignee` accepts a UUID, a display name (the user's handle), an
//! email, or a full name (`first last`), all case-insensitive, and every
//! value — UUIDs included — is checked against that member list. The server
//! silently drops an assignee who is not a member of the project, so
//! checking here is what turns a typo into a clear error instead of a
//! write that quietly assigns nobody.

use clap::{Args, Subcommand};
use serde_json::Value;

use crate::api_client::{
    ApiClient, CliEnv, CliError, EXIT_INVALID, EXIT_NOT_FOUND, EXIT_SERVER, EXIT_UNKNOWN,
    report_error,
};

use super::issue::resolve_project_ref;

#[derive(Debug, Args)]
pub struct MemberArgs {
    #[command(subcommand)]
    pub command: MemberCommand,
}

#[derive(Debug, Subcommand)]
pub enum MemberCommand {
    /// List a project's members. Prints the server's JSON array of users
    /// (`id`, `display_name`, `first_name`, `last_name`, `email`, …). Use it
    /// to turn a person's name into the UUID `--assignee` also accepts.
    List(ListArgs),
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Project identifier (slug like `ENG`) or project UUID. Defaults to the
    /// current run's project.
    #[arg(long)]
    pub project: Option<String>,
}

pub async fn run(args: MemberArgs, paths: &crate::util::paths::Paths) -> i32 {
    let env = match CliEnv::resolve(paths) {
        Ok(e) => e,
        Err(e) => return report_error(&e),
    };
    let client = match ApiClient::new(env) {
        Ok(c) => c,
        Err(e) => return report_error(&CliError::new(EXIT_UNKNOWN, format!("{e}"))),
    };
    let result = match args.command {
        MemberCommand::List(a) => {
            match resolve_project_ref(&client, paths, a.project.as_deref()).await {
                Ok(project) => cmd_list(&client, &project).await,
                Err(e) => Err(e),
            }
        }
    };
    match result {
        Ok(()) => 0,
        Err(e) => report_error(&e),
    }
}

/// `opendash member list`: print the project's members verbatim.
pub async fn cmd_list(client: &ApiClient, project: &str) -> Result<(), CliError> {
    let resp = client.get(&members_path(client, project)).await?;
    println!(
        "{}",
        serde_json::to_string(&resp).expect("serialize JSON value")
    );
    Ok(())
}

fn members_path(client: &ApiClient, project: &str) -> String {
    format!(
        "workspaces/{}/projects/{}/members/",
        client.env.workspace_slug, project
    )
}

/// One project member, the fields the resolver matches on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectMember {
    pub id: String,
    pub display_name: String,
    pub email: String,
    pub full_name: String,
}

/// Fetch a project's members. The endpoint returns a bare array; a
/// paginated `{results: [...]}` envelope is accepted too, so a server that
/// starts paginating does not break assignment.
pub async fn fetch_project_members(
    client: &ApiClient,
    project: &str,
) -> Result<Vec<ProjectMember>, CliError> {
    let resp = client.get(&members_path(client, project)).await?;
    parse_members(&resp)
}

fn parse_members(resp: &Value) -> Result<Vec<ProjectMember>, CliError> {
    let rows = resp
        .as_array()
        .or_else(|| resp.get("results").and_then(Value::as_array))
        .ok_or_else(|| {
            CliError::new(
                EXIT_SERVER,
                "project members response is neither a list nor a paginated envelope",
            )
        })?;
    let text = |row: &Value, key: &str| {
        row.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    Ok(rows
        .iter()
        .filter_map(|row| {
            let id = text(row, "id");
            if id.is_empty() {
                return None;
            }
            let full_name = format!("{} {}", text(row, "first_name"), text(row, "last_name"))
                .trim()
                .to_string();
            Some(ProjectMember {
                id,
                display_name: text(row, "display_name"),
                email: text(row, "email"),
                full_name,
            })
        })
        .collect())
}

/// Resolve one `--assignee` value against the member list. Pure, so the
/// matching rules are unit-testable.
///
/// Order: UUID, then display name, then email, then full name — each exact
/// and case-insensitive. The first field with any match decides; more than
/// one member matching on that field is ambiguous and is an error naming
/// them, never a silent pick.
pub fn match_member(members: &[ProjectMember], needle: &str) -> Result<String, CliError> {
    let wanted = needle.trim();
    if wanted.is_empty() {
        return Err(CliError::new(EXIT_INVALID, "--assignee must not be empty"));
    }
    let wanted_lc = wanted.to_lowercase();
    let fields: [fn(&ProjectMember) -> &str; 4] = [
        |m| &m.id,
        |m| &m.display_name,
        |m| &m.email,
        |m| &m.full_name,
    ];
    for field in fields {
        let hits: Vec<&ProjectMember> = members
            .iter()
            .filter(|m| {
                let value = field(m);
                !value.is_empty() && value.to_lowercase() == wanted_lc
            })
            .collect();
        match hits.as_slice() {
            [] => continue,
            [one] => return Ok(one.id.clone()),
            many => {
                let list: Vec<String> = many
                    .iter()
                    .map(|m| format!("{} ({})", label(m), m.id))
                    .collect();
                return Err(CliError::new(
                    EXIT_INVALID,
                    format!("--assignee '{wanted}' matches more than one project member"),
                )
                .with_detail(format!(
                    "matches: {}; pass the UUID instead",
                    list.join(", ")
                )));
            }
        }
    }
    let available: Vec<String> = members
        .iter()
        .map(|m| format!("{} ({})", label(m), m.id))
        .collect();
    Err(CliError::new(
        EXIT_NOT_FOUND,
        format!("--assignee '{wanted}' is not a member of this project"),
    )
    .with_detail(if available.is_empty() {
        "the project has no members".to_string()
    } else {
        format!(
            "members: {}; see `opendash member list`",
            available.join(", ")
        )
    }))
}

fn label(m: &ProjectMember) -> &str {
    if !m.display_name.is_empty() {
        &m.display_name
    } else if !m.full_name.is_empty() {
        &m.full_name
    } else {
        &m.email
    }
}

/// Resolve every `--assignee` value to a member UUID with one member-list
/// fetch. Duplicates collapse, keeping first-seen order.
pub async fn resolve_assignees(
    client: &ApiClient,
    project: &str,
    refs: &[String],
) -> Result<Vec<String>, CliError> {
    let members = fetch_project_members(client, project).await?;
    resolve_assignees_in(&members, refs)
}

/// The pure half of [`resolve_assignees`].
pub fn resolve_assignees_in(
    members: &[ProjectMember],
    refs: &[String],
) -> Result<Vec<String>, CliError> {
    let mut out: Vec<String> = Vec::with_capacity(refs.len());
    for r in refs {
        let id = match_member(members, r)?;
        if !out.contains(&id) {
            out.push(id);
        }
    }
    Ok(out)
}

/// The requested assignees the server's response does not carry. The v1
/// serializer silently drops a user who is not an active, non-guest member,
/// so this is how the CLI notices an assignment that did not take. `None`
/// when the response has no `assignees` list to compare against.
pub fn assignees_not_applied(resp: &Value, requested: &[String]) -> Option<Vec<String>> {
    let applied: Vec<String> = resp
        .get("assignees")?
        .as_array()?
        .iter()
        .filter_map(|a| {
            a.as_str()
                .or_else(|| a.get("id").and_then(Value::as_str))
                .map(str::to_lowercase)
        })
        .collect();
    Some(
        requested
            .iter()
            .filter(|id| !applied.contains(&id.to_lowercase()))
            .cloned()
            .collect(),
    )
}

/// Add an advisory `assignees_not_applied` list to a create/patch response
/// when some requested assignees did not land. The write itself succeeded,
/// so this is not an error; the list tells the caller who to check.
pub fn annotate_assignees(mut resp: Value, requested: Option<&[String]>) -> Value {
    let Some(requested) = requested else {
        return resp;
    };
    if let Some(missing) = assignees_not_applied(&resp, requested)
        && !missing.is_empty()
    {
        eprintln!(
            "note: the server did not assign {}; they may be inactive or guests in the project",
            missing.join(", ")
        );
        if let Some(obj) = resp.as_object_mut() {
            obj.insert(
                "assignees_not_applied".into(),
                Value::Array(missing.into_iter().map(Value::String).collect()),
            );
        }
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const OWNER: &str = "00000000-0000-0000-0000-00000000a001";
    const DEV: &str = "00000000-0000-0000-0000-00000000a002";

    fn members() -> Vec<ProjectMember> {
        parse_members(&json!([
            {"id": OWNER, "display_name": "owner", "first_name": "Alex", "last_name": "Kim", "email": "owner@example.com"},
            {"id": DEV, "display_name": "dev2", "first_name": "Sam", "last_name": "Lee", "email": "sam@example.com"},
        ]))
        .unwrap()
    }

    #[test]
    fn matches_by_uuid_display_name_email_and_full_name() {
        let m = members();
        assert_eq!(match_member(&m, OWNER).unwrap(), OWNER);
        assert_eq!(match_member(&m, &OWNER.to_uppercase()).unwrap(), OWNER);
        assert_eq!(match_member(&m, "OWNER").unwrap(), OWNER);
        assert_eq!(match_member(&m, "sam@example.com").unwrap(), DEV);
        assert_eq!(match_member(&m, " sam lee ").unwrap(), DEV);
    }

    #[test]
    fn unknown_user_is_not_found_and_lists_members() {
        let err = match_member(&members(), "nobody").unwrap_err();
        assert_eq!(err.exit_code, EXIT_NOT_FOUND);
        assert_eq!(
            err.message,
            "--assignee 'nobody' is not a member of this project"
        );
        let detail = err.detail.unwrap();
        assert!(detail.contains("owner (") && detail.contains("opendash member list"));
    }

    #[test]
    fn a_uuid_outside_the_project_is_not_found() {
        let err = match_member(&members(), "00000000-0000-0000-0000-00000000ffff").unwrap_err();
        assert_eq!(err.exit_code, EXIT_NOT_FOUND);
    }

    #[test]
    fn ambiguous_full_name_is_an_error_naming_both() {
        let m = parse_members(&json!([
            {"id": OWNER, "display_name": "a", "first_name": "Sam", "last_name": "Lee"},
            {"id": DEV, "display_name": "b", "first_name": "Sam", "last_name": "Lee"},
        ]))
        .unwrap();
        let err = match_member(&m, "sam lee").unwrap_err();
        assert_eq!(err.exit_code, EXIT_INVALID);
        let detail = err.detail.unwrap();
        assert!(detail.contains(OWNER) && detail.contains(DEV));
    }

    #[test]
    fn resolve_collapses_duplicates_in_order() {
        let ids =
            resolve_assignees_in(&members(), &["dev2".into(), "owner".into(), DEV.into()]).unwrap();
        assert_eq!(ids, vec![DEV.to_string(), OWNER.to_string()]);
    }

    #[test]
    fn annotate_flags_dropped_assignees_only() {
        let resp = json!({"id": "i", "assignees": [OWNER]});
        let out = annotate_assignees(resp.clone(), Some(&[OWNER.to_string(), DEV.to_string()]));
        assert_eq!(out["assignees_not_applied"], json!([DEV]));
        let out = annotate_assignees(resp.clone(), Some(&[OWNER.to_string()]));
        assert!(out.get("assignees_not_applied").is_none());
        let out = annotate_assignees(resp, None);
        assert!(out.get("assignees_not_applied").is_none());
    }

    #[test]
    fn empty_value_is_invalid() {
        assert_eq!(
            match_member(&members(), "  ").unwrap_err().exit_code,
            EXIT_INVALID
        );
    }
}
