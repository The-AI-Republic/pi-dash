//! Contract test for the `pidash` CRUD subcommands.
//!
//! Each test stands up a tiny HTTP fake on loopback, points an `ApiClient`
//! at it, and exercises the subcommand logic through the same functions the
//! CLI dispatches to. Goals:
//!
//! - verify the X-Api-Key header and URL shape the CLI produces
//! - verify the three-step identifier → UUID resolution in
//!   `cli::resolve::resolve_issue` + `resolve_state_name`
//! - verify HTTP status → CLI exit-code mapping (`api_client::EXIT_*`)

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pidash::api_client::{
    ApiClient, CliEnv, EXIT_AUTH, EXIT_COMMITTED_INCOMPLETE, EXIT_INVALID, EXIT_NOT_FOUND,
    EXIT_SERVER, EXIT_THROTTLED,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    path: String,
    api_key: Option<String>,
    run_id: Option<String>,
    legacy_run_id: Option<String>,
    body: String,
}

#[derive(Debug, Clone)]
struct CannedResponse {
    status: u16,
    status_text: &'static str,
    body: String,
}

impl CannedResponse {
    fn ok(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            status_text: "OK",
            body: body.into(),
        }
    }
}

type Handler = Box<dyn Fn(&RecordedRequest) -> CannedResponse + Send + Sync>;

struct Fake {
    addr: SocketAddr,
    _handle: tokio::task::JoinHandle<()>,
    recorded: Arc<Mutex<Vec<RecordedRequest>>>,
}

async fn start_fake(handler: Handler) -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let recorded: Arc<Mutex<Vec<RecordedRequest>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_srv = recorded.clone();
    let handler = Arc::new(handler);
    let _handle = tokio::spawn(async move {
        loop {
            let (socket, _) = match listener.accept().await {
                Ok(v) => v,
                Err(_) => return,
            };
            let recorded_c = recorded_srv.clone();
            let handler_c = handler.clone();
            tokio::spawn(async move {
                handle_conn(socket, recorded_c, handler_c).await;
            });
        }
    });
    Fake {
        addr,
        _handle,
        recorded,
    }
}

async fn handle_conn(
    mut socket: TcpStream,
    recorded: Arc<Mutex<Vec<RecordedRequest>>>,
    handler: Arc<Handler>,
) {
    // Read until we've seen the full request (headers + body by Content-Length).
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 2048];
    let mut headers_end = None;
    loop {
        let n = match socket.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => return,
        };
        buf.extend_from_slice(&chunk[..n]);
        if let Some(idx) = find_header_end(&buf) {
            headers_end = Some(idx);
            let content_length = content_length(&buf[..idx]).unwrap_or(0);
            let need = idx + 4 + content_length;
            if buf.len() >= need {
                break;
            }
        }
    }
    let Some(idx) = headers_end else { return };
    let head = String::from_utf8_lossy(&buf[..idx]).to_string();
    let body = String::from_utf8_lossy(&buf[idx + 4..]).to_string();

    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or("").to_string();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();

    let mut api_key = None;
    let mut run_id = None;
    let mut legacy_run_id = None;
    for line in lines {
        if let Some(rest) = line.strip_prefix("X-Api-Key: ") {
            api_key = Some(rest.to_string());
        } else if let Some(rest) = line.strip_prefix("x-api-key: ") {
            api_key = Some(rest.to_string());
        } else if let Some(rest) = line.strip_prefix("X-Open-Dash-Run-Id: ") {
            run_id = Some(rest.to_string());
        } else if let Some(rest) = line.strip_prefix("x-open-dash-run-id: ") {
            run_id = Some(rest.to_string());
        } else if let Some(rest) = line
            .strip_prefix("X-Pi-Dash-Run-Id: ")
            .or_else(|| line.strip_prefix("x-pi-dash-run-id: "))
        {
            legacy_run_id = Some(rest.to_string());
        }
    }

    let req = RecordedRequest {
        method,
        path,
        api_key,
        run_id,
        legacy_run_id,
        body,
    };
    recorded.lock().unwrap().push(req.clone());

    let resp = handler(&req);
    let payload = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        resp.status,
        resp.status_text,
        resp.body.len(),
        resp.body
    );
    let _ = socket.write_all(payload.as_bytes()).await;
    let _ = socket.shutdown().await;
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    for i in 0..buf.len().saturating_sub(3) {
        if &buf[i..i + 4] == b"\r\n\r\n" {
            return Some(i);
        }
    }
    None
}

fn content_length(head: &[u8]) -> Option<usize> {
    let head = std::str::from_utf8(head).ok()?;
    for line in head.lines() {
        if let Some(rest) = line
            .strip_prefix("Content-Length: ")
            .or_else(|| line.strip_prefix("content-length: "))
        {
            return rest.trim().parse().ok();
        }
    }
    None
}

fn client(fake: &Fake) -> ApiClient {
    let env = CliEnv {
        api_url: format!("http://{}", fake.addr),
        workspace_slug: "acme".into(),
        token: "test-token".into(),
        run_id: None,
    };
    ApiClient::new(env).unwrap()
}

fn client_for_run(fake: &Fake, run_id: &str) -> ApiClient {
    let env = CliEnv {
        api_url: format!("http://{}", fake.addr),
        workspace_slug: "acme".into(),
        token: "test-token".into(),
        run_id: Some(run_id.to_string()),
    };
    ApiClient::new(env).unwrap()
}

#[tokio::test]
async fn workspace_me_hits_users_me_with_api_key() {
    let fake = start_fake(Box::new(|_req| {
        CannedResponse::ok(r#"{"id":"u1","email":"bot@example.com"}"#)
    }))
    .await;

    let client = client(&fake);
    let resp = tokio::time::timeout(Duration::from_secs(5), client.get("users/me/"))
        .await
        .unwrap()
        .expect("expected success");
    assert_eq!(resp["email"], "bot@example.com");

    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].method, "GET");
    assert_eq!(recorded[0].path, "/api/v1/users/me/");
    assert_eq!(recorded[0].api_key.as_deref(), Some("test-token"));
}

#[tokio::test]
async fn resolve_issue_extracts_id_and_project() {
    let fake = start_fake(Box::new(|req| {
        assert_eq!(req.path, "/api/v1/workspaces/acme/work-items/ENG-1/");
        CannedResponse::ok(
            r#"{"id":"00000000-0000-0000-0000-000000000001","project":"00000000-0000-0000-0000-0000000000aa","name":"demo"}"#,
        )
    }))
    .await;
    let client = client(&fake);
    let issue = pidash::cli::resolve::resolve_issue(&client, "ENG-1")
        .await
        .expect("resolve_issue");
    assert_eq!(issue.id, "00000000-0000-0000-0000-000000000001");
    assert_eq!(issue.project_id, "00000000-0000-0000-0000-0000000000aa");
}

#[tokio::test]
async fn issue_get_carries_the_blocker_summary() {
    // `pidash issue get` prints the server's blocker block verbatim, so the
    // agent sees the same `relations_summary` / `has_open_blockers` the API
    // and the run prompt carry (PDASHOSS01-197).
    let fake = start_fake(Box::new(|req| {
        assert_eq!(req.method, "GET");
        assert_eq!(req.path, "/api/v1/workspaces/acme/work-items/ENG-7/");
        CannedResponse::ok(
            r#"{"id":"00000000-0000-0000-0000-000000000007","project":"00000000-0000-0000-0000-0000000000aa","name":"handler",
               "relations_summary":{
                 "blocked_by":[{"identifier":"ENG-3","state":"In Review","state_group":"review"},
                               {"identifier":"ENG-2","state":"Done","state_group":"completed"}],
                 "blocking":[{"identifier":"ENG-9","state":"Todo","state_group":"unstarted"}]},
               "has_open_blockers":true}"#,
        )
    }))
    .await;
    let client = client(&fake);
    let out = pidash::cli::issue::get_issue(&client, "ENG-7")
        .await
        .expect("issue get");
    assert_eq!(out["has_open_blockers"], serde_json::json!(true));
    assert_eq!(
        out["relations_summary"],
        serde_json::json!({
            "blocked_by": [
                {"identifier": "ENG-3", "state": "In Review", "state_group": "review"},
                {"identifier": "ENG-2", "state": "Done", "state_group": "completed"},
            ],
            "blocking": [
                {"identifier": "ENG-9", "state": "Todo", "state_group": "unstarted"},
            ],
        })
    );
    assert_eq!(fake.recorded.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn issue_get_does_not_invent_a_blocker_summary() {
    // An older server without the block: the CLI passes the payload through
    // rather than fabricating an empty (and misleading "unblocked") summary.
    let fake = start_fake(Box::new(|_req| {
        CannedResponse::ok(
            r#"{"id":"00000000-0000-0000-0000-000000000007","project":"00000000-0000-0000-0000-0000000000aa","name":"handler"}"#,
        )
    }))
    .await;
    let client = client(&fake);
    let out = pidash::cli::issue::get_issue(&client, "ENG-7")
        .await
        .expect("issue get");
    assert_eq!(out["name"], "handler");
    assert!(out.get("relations_summary").is_none());
    assert!(out.get("has_open_blockers").is_none());
}

const ENG_7: &str = r#"{"id":"00000000-0000-0000-0000-000000000007","project":"00000000-0000-0000-0000-0000000000aa","name":"handler"}"#;
const ENG_7_BASE: &str = "/api/v1/workspaces/acme/projects/00000000-0000-0000-0000-0000000000aa/work-items/00000000-0000-0000-0000-000000000007/relations";

#[tokio::test]
async fn issue_relate_posts_the_relation_and_passes_the_result_through() {
    // `pidash issue relate ENG-7 --blocked-by ENG-3,ENG-4`: resolve the source,
    // then one POST carrying the targets as given (the server resolves them in
    // the caller's scope). The response — including idempotent `unchanged`
    // entries and the grouped `relations` — is printed verbatim.
    let fake = start_fake(Box::new(|req| {
        if req.method == "GET" {
            assert_eq!(req.path, "/api/v1/workspaces/acme/work-items/ENG-7/");
            return CannedResponse::ok(ENG_7);
        }
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, format!("{ENG_7_BASE}/relate/"));
        let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({"relation_type": "blocked_by", "issues": ["ENG-3", "ENG-4"]})
        );
        CannedResponse::ok(
            r#"{"issue":"ENG-7","relation_type":"blocked_by","created":["ENG-4"],"unchanged":["ENG-3"],"conflicts":[],
               "relations":{"blocked_by":[
                 {"id":"3","identifier":"ENG-3","name":"model","state":"Done","state_group":"completed"},
                 {"id":"4","identifier":"ENG-4","name":"query","state":"Todo","state_group":"unstarted"}]}}"#,
        )
    }))
    .await;
    let client = client(&fake);
    let out = pidash::cli::issue::relate_issue(
        &client,
        "ENG-7",
        "blocked_by",
        &["ENG-3".to_string(), "ENG-4".to_string()],
        pidash::cli::issue::RelationOp::Relate,
    )
    .await
    .expect("relate");
    assert_eq!(out["created"], serde_json::json!(["ENG-4"]));
    assert_eq!(out["unchanged"], serde_json::json!(["ENG-3"]));
    assert_eq!(out["relations"]["blocked_by"][1]["state"], "Todo");
    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(recorded.len(), 2);
    assert!(
        recorded
            .iter()
            .all(|r| r.api_key.as_deref() == Some("test-token"))
    );
}

#[tokio::test]
async fn issue_unrelate_posts_to_the_unrelate_route() {
    let fake = start_fake(Box::new(|req| {
        if req.method == "GET" {
            return CannedResponse::ok(ENG_7);
        }
        assert_eq!(req.path, format!("{ENG_7_BASE}/unrelate/"));
        let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(body["relation_type"], "blocked_by");
        assert_eq!(body["issues"], serde_json::json!(["ENG-3"]));
        CannedResponse::ok(
            r#"{"issue":"ENG-7","relation_type":"blocked_by","removed":[],"not_related":["ENG-3"],"relations":{"blocked_by":[]}}"#,
        )
    }))
    .await;
    let client = client(&fake);
    let out = pidash::cli::issue::relate_issue(
        &client,
        "ENG-7",
        "blocked_by",
        &["ENG-3".to_string()],
        pidash::cli::issue::RelationOp::Unrelate,
    )
    .await
    .expect("unrelate of an absent edge is not an error");
    assert_eq!(out["not_related"], serde_json::json!(["ENG-3"]));
}

#[tokio::test]
async fn issue_relate_surfaces_unresolved_targets_as_not_found() {
    // One inaccessible target makes the server refuse the whole request; the
    // CLI exits non-zero with the server's detail (which lists `unresolved`).
    let fake = start_fake(Box::new(|req| {
        if req.method == "GET" {
            return CannedResponse::ok(ENG_7);
        }
        CannedResponse {
            status: 404,
            status_text: "Not Found",
            body: r#"{"error":"work items not found or not accessible: SEC-1","unresolved":["SEC-1"]}"#.into(),
        }
    }))
    .await;
    let client = client(&fake);
    let err = pidash::cli::issue::relate_issue(
        &client,
        "ENG-7",
        "blocked_by",
        &["SEC-1".to_string()],
        pidash::cli::issue::RelationOp::Relate,
    )
    .await
    .expect_err("404 must surface");
    assert_eq!(err.exit_code, EXIT_NOT_FOUND);
    assert!(err.detail.as_deref().unwrap_or("").contains("SEC-1"));
}

#[tokio::test]
async fn issue_relations_reads_the_grouped_route() {
    let fake = start_fake(Box::new(|req| {
        if req.path.ends_with("/work-items/ENG-7/") {
            return CannedResponse::ok(ENG_7);
        }
        assert_eq!(req.method, "GET");
        assert_eq!(req.path, format!("{ENG_7_BASE}/grouped/"));
        CannedResponse::ok(
            r#"{"issue":"ENG-7","relations":{"blocked_by":[],"blocking":[{"id":"9","identifier":"ENG-9","name":"api","state":"Todo","state_group":"unstarted"}]}}"#,
        )
    }))
    .await;
    let client = client(&fake);
    let out = pidash::cli::issue::issue_relations(&client, "ENG-7")
        .await
        .expect("relations");
    assert_eq!(out["relations"]["blocking"][0]["identifier"], "ENG-9");
}

const ENG_7_TREE: &str = r#"{"issue":{"id":"00000000-0000-0000-0000-000000000007","identifier":"ENG-7","name":"epic","state":"In Progress","state_group":"started","priority":"none"},"recursive":false,"rollup":{"total":3,"done":2,"open":1,"by_state_group":{"backlog":0,"unstarted":0,"started":1,"review":0,"test":0,"completed":1,"cancelled":1}},"children":[{"id":"8","identifier":"ENG-8","name":"done","state":"Done","state_group":"completed","priority":"none","parent":"ENG-7","depth":1,"assignees":[],"active_run":null},{"id":"9","identifier":"ENG-9","name":"wip","state":"In Progress","state_group":"started","priority":"high","parent":"ENG-7","depth":1,"assignees":[{"id":"u1","display_name":"ada"}],"active_run":{"id":"r1","status":"running"}},{"id":"10","identifier":"ENG-10","name":"dropped","state":"Cancelled","state_group":"cancelled","priority":"none","parent":"ENG-7","depth":1,"assignees":[],"active_run":null}],"truncated":false}"#;

#[tokio::test]
async fn issue_tree_reads_the_tree_route_and_passes_the_rollup_through() {
    let fake = start_fake(Box::new(|req| {
        if req.path.ends_with("/work-items/ENG-7/") {
            return CannedResponse::ok(ENG_7);
        }
        assert_eq!(req.method, "GET");
        assert_eq!(
            req.path,
            "/api/v1/workspaces/acme/projects/00000000-0000-0000-0000-0000000000aa/work-items/00000000-0000-0000-0000-000000000007/tree/"
        );
        CannedResponse::ok(ENG_7_TREE)
    }))
    .await;
    let client = client(&fake);
    let out = pidash::cli::issue::issue_tree(&client, "ENG-7", false, false)
        .await
        .expect("tree");
    let expected: serde_json::Value = serde_json::from_str(ENG_7_TREE).unwrap();
    assert_eq!(out, expected);
    assert_eq!(out["rollup"]["done"], 2);
    assert_eq!(out["children"][1]["active_run"]["status"], "running");
}

#[tokio::test]
async fn issue_tree_recursive_open_queries_recursive_and_keeps_open_children() {
    let fake = start_fake(Box::new(|req| {
        if req.path.ends_with("/work-items/ENG-7/") {
            return CannedResponse::ok(ENG_7);
        }
        assert!(
            req.path
                .ends_with("/work-items/00000000-0000-0000-0000-000000000007/tree/?recursive=true"),
            "unexpected path {}",
            req.path
        );
        CannedResponse::ok(ENG_7_TREE)
    }))
    .await;
    let client = client(&fake);
    let out = pidash::cli::issue::issue_tree(&client, "ENG-7", true, true)
        .await
        .expect("tree");
    let idents: Vec<&str> = out["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["identifier"].as_str().unwrap())
        .collect();
    assert_eq!(idents, ["ENG-9"]);
    assert_eq!(out["rollup"]["total"], 3);
}

#[tokio::test]
async fn resolve_state_name_is_case_insensitive() {
    let fake = start_fake(Box::new(|req| {
        assert!(req.path.ends_with("/states/"));
        CannedResponse::ok(
            r#"[
                {"id":"00000000-0000-0000-0000-0000000000b1","name":"Todo","group":"unstarted"},
                {"id":"00000000-0000-0000-0000-0000000000b2","name":"In Progress","group":"started"},
                {"id":"00000000-0000-0000-0000-0000000000b3","name":"Done","group":"completed"}
            ]"#,
        )
    }))
    .await;
    let client = client(&fake);
    let uuid = pidash::cli::resolve::resolve_state_name(
        &client,
        "00000000-0000-0000-0000-0000000000aa",
        "in progress",
    )
    .await
    .expect("state name resolved");
    assert_eq!(uuid, "00000000-0000-0000-0000-0000000000b2");
}

#[tokio::test]
async fn resolve_state_name_accepts_paginated_envelope() {
    let fake = start_fake(Box::new(|req| {
        assert!(req.path.ends_with("/states/"));
        CannedResponse::ok(
            r#"{"grouped_by":null,"sub_grouped_by":null,"total_count":3,"next_cursor":"1000:1:0","prev_cursor":"1000:-1:1","next_page_results":false,"prev_page_results":false,"count":3,"total_pages":1,"total_results":3,"extra_stats":null,"results":[
                {"id":"00000000-0000-0000-0000-0000000000b1","name":"Todo","group":"unstarted"},
                {"id":"00000000-0000-0000-0000-0000000000b2","name":"In Progress","group":"started"},
                {"id":"00000000-0000-0000-0000-0000000000b3","name":"Done","group":"completed"}
            ]}"#,
        )
    }))
    .await;
    let client = client(&fake);
    let uuid = pidash::cli::resolve::resolve_state_name(
        &client,
        "00000000-0000-0000-0000-0000000000aa",
        "In Progress",
    )
    .await
    .expect("state name resolved from envelope");
    assert_eq!(uuid, "00000000-0000-0000-0000-0000000000b2");
}

#[tokio::test]
async fn resolve_state_name_lists_available_from_envelope_when_missing() {
    let fake = start_fake(Box::new(|_req| {
        CannedResponse::ok(
            r#"{"count":1,"results":[{"id":"00000000-0000-0000-0000-0000000000b1","name":"Todo","group":"unstarted"}]}"#,
        )
    }))
    .await;
    let client = client(&fake);
    let err = pidash::cli::resolve::resolve_state_name(
        &client,
        "00000000-0000-0000-0000-0000000000aa",
        "Blocked",
    )
    .await
    .expect_err("should 404");
    assert_eq!(err.exit_code, EXIT_NOT_FOUND);
    assert_eq!(err.detail.as_deref(), Some("available: Todo"));
}

#[tokio::test]
async fn resolve_state_name_rejects_object_without_results() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(r#"{"count":0}"#))).await;
    let client = client(&fake);
    let err = pidash::cli::resolve::resolve_state_name(
        &client,
        "00000000-0000-0000-0000-0000000000aa",
        "Todo",
    )
    .await
    .expect_err("malformed body");
    assert_eq!(err.exit_code, EXIT_SERVER);
}

#[tokio::test]
async fn resolve_state_name_errors_when_missing() {
    let fake = start_fake(Box::new(|_req| {
        CannedResponse::ok(
            r#"[{"id":"00000000-0000-0000-0000-0000000000b1","name":"Todo","group":"unstarted"}]"#,
        )
    }))
    .await;
    let client = client(&fake);
    let err = pidash::cli::resolve::resolve_state_name(
        &client,
        "00000000-0000-0000-0000-0000000000aa",
        "Blocked",
    )
    .await
    .expect_err("should 404");
    assert_eq!(err.exit_code, EXIT_NOT_FOUND);
}

#[tokio::test]
async fn http_404_maps_to_exit_not_found() {
    let fake = start_fake(Box::new(|_req| CannedResponse {
        status: 404,
        status_text: "Not Found",
        body: r#"{"error":"nope"}"#.into(),
    }))
    .await;
    let client = client(&fake);
    let err = client
        .get("workspaces/acme/work-items/ZZZ-99/")
        .await
        .expect_err("404");
    assert_eq!(err.exit_code, EXIT_NOT_FOUND);
}

#[tokio::test]
async fn http_401_maps_to_exit_auth() {
    let fake = start_fake(Box::new(|_req| CannedResponse {
        status: 401,
        status_text: "Unauthorized",
        body: r#"{"error":"bad token"}"#.into(),
    }))
    .await;
    let client = client(&fake);
    let err = client.get("users/me/").await.expect_err("401");
    assert_eq!(err.exit_code, EXIT_AUTH);
    // 401 must read as an authentication failure — not be collapsed into the
    // 403 wording — and must carry the server's reason.
    assert_eq!(
        err.message,
        "HTTP 401 Unauthorized: authentication failed: bad token"
    );
}

#[tokio::test]
async fn http_403_maps_to_exit_auth() {
    let fake = start_fake(Box::new(|_req| CannedResponse {
        status: 403,
        status_text: "Forbidden",
        body: r#"{"error":"forbidden"}"#.into(),
    }))
    .await;
    let client = client(&fake);
    let err = client.get("users/me/").await.expect_err("403");
    assert_eq!(err.exit_code, EXIT_AUTH);
    assert_eq!(
        err.message,
        "HTTP 403 Forbidden: permission denied: forbidden"
    );
}

#[tokio::test]
async fn http_403_surfaces_drf_detail_in_message() {
    // DRF permission classes (e.g. ProjectEntityPermission's project-role
    // check) answer with {"detail": "..."} — that text must reach the
    // operator-facing message, not just the stderr detail blob.
    let fake = start_fake(Box::new(|_req| CannedResponse {
        status: 403,
        status_text: "Forbidden",
        body: r#"{"detail":"You do not have permission to perform this action."}"#.into(),
    }))
    .await;
    let client = client(&fake);
    let err = client.get("users/me/").await.expect_err("403");
    assert_eq!(err.exit_code, EXIT_AUTH);
    assert_eq!(
        err.message,
        "HTTP 403 Forbidden: permission denied: You do not have permission to perform this action."
    );
}

#[tokio::test]
async fn http_403_surfaces_handrolled_error_in_message() {
    // The issue views hand-roll their 403s as {"error": "..."} with an
    // endpoint-specific explanation.
    let fake = start_fake(Box::new(|_req| CannedResponse {
        status: 403,
        status_text: "Forbidden",
        body: r#"{"error":"an agent run cannot re-tick its own issue"}"#.into(),
    }))
    .await;
    let client = client(&fake);
    let err = client.get("users/me/").await.expect_err("403");
    assert_eq!(err.exit_code, EXIT_AUTH);
    assert_eq!(
        err.message,
        "HTTP 403 Forbidden: permission denied: an agent run cannot re-tick its own issue"
    );
}

#[tokio::test]
async fn http_401_with_unrecognized_body_keeps_generic_message() {
    // A proxy or gateway may answer with non-JSON; the message falls back to
    // the generic label and the raw body still rides along as detail.
    let fake = start_fake(Box::new(|_req| CannedResponse {
        status: 401,
        status_text: "Unauthorized",
        body: "<html>gateway says no</html>".into(),
    }))
    .await;
    let client = client(&fake);
    let err = client.get("users/me/").await.expect_err("401");
    assert_eq!(err.exit_code, EXIT_AUTH);
    assert_eq!(err.message, "HTTP 401 Unauthorized: authentication failed");
    assert_eq!(err.detail.as_deref(), Some("<html>gateway says no</html>"));
}

#[tokio::test]
async fn http_400_maps_to_exit_invalid() {
    let fake = start_fake(Box::new(|_req| CannedResponse {
        status: 400,
        status_text: "Bad Request",
        body: r#"{"error":"nope"}"#.into(),
    }))
    .await;
    let client = client(&fake);
    let err = client.get("users/me/").await.expect_err("400");
    assert_eq!(err.exit_code, EXIT_INVALID);
}

#[tokio::test]
async fn http_409_maps_to_exit_invalid() {
    let fake = start_fake(Box::new(|_req| CannedResponse {
        status: 409,
        status_text: "Conflict",
        body: r#"{"error":"conflict"}"#.into(),
    }))
    .await;
    let client = client(&fake);
    let err = client.get("users/me/").await.expect_err("409");
    assert_eq!(err.exit_code, EXIT_INVALID);
}

#[tokio::test]
async fn http_422_maps_to_exit_invalid() {
    let fake = start_fake(Box::new(|_req| CannedResponse {
        status: 422,
        status_text: "Unprocessable Entity",
        body: r#"{"error":"bad body"}"#.into(),
    }))
    .await;
    let client = client(&fake);
    let err = client.get("users/me/").await.expect_err("422");
    assert_eq!(err.exit_code, EXIT_INVALID);
}

// ---------------------------------------------------------------------------
// `pidash project …` — active-only list by default, `--all` adds archived,
// `get` for one project, `status` on every printed row (NEWPIDASH-238).
// The list endpoint has no archive filter, so the CLI filters on
// `archived_at` from the row; `get` passes the ref through and the server
// resolves UUID or identifier.
// ---------------------------------------------------------------------------

const PROJECT_LIST_ENVELOPE: &str = r#"{"count":2,"total_count":2,"next_cursor":"1000:1:0","prev_cursor":"1000:-1:1","next_page_results":false,"results":[
{"id":"11111111-1111-1111-1111-111111111111","identifier":"ENG","name":"Engineering","description":"","repo_url":"","is_default":true,"archived_at":null},
{"id":"22222222-2222-2222-2222-222222222222","identifier":"OLD","name":"Old Project","description":"","repo_url":"","is_default":false,"archived_at":"2026-11-13T18:57:37Z"}
]}"#;

const PROJECT_DETAIL_ACTIVE: &str = r#"{"id":"11111111-1111-1111-1111-111111111111","identifier":"ENG","name":"Engineering","description":"","repo_url":"","is_default":true,"archived_at":null}"#;

const PROJECT_DETAIL_ARCHIVED: &str = r#"{"id":"22222222-2222-2222-2222-222222222222","identifier":"OLD","name":"Old Project","description":"","repo_url":"","is_default":false,"archived_at":"2026-11-13T18:57:37Z"}"#;

const PROJECT_ARCHIVED_BODY: &str = r#"{"error":"Project OLD is archived (since 2026-11-13T18:57:37Z). Unarchive it to read or change its work items.","code":"project_archived","project":"OLD","project_identifier":"OLD","archived_at":"2026-11-13T18:57:37Z"}"#;

#[tokio::test]
async fn project_list_defaults_to_active_only() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(PROJECT_LIST_ENVELOPE))).await;

    let out = run_pidash(&fake, &["project", "list"], "").await;

    assert_eq!(out.code, Some(0), "stderr: {}", out.stderr);
    let printed: serde_json::Value = serde_json::from_str(out.stdout.trim()).unwrap();
    let rows = printed.as_array().unwrap();
    assert_eq!(rows.len(), 1, "archived rows are left out entirely");
    assert_eq!(rows[0]["identifier"], "ENG");
    assert_eq!(rows[0]["status"], "active");
    assert_eq!(rows[0]["archived_at"], serde_json::Value::Null);
}

#[tokio::test]
async fn project_list_all_includes_archived_with_status() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(PROJECT_LIST_ENVELOPE))).await;

    let out = run_pidash(&fake, &["project", "list", "--all"], "").await;

    assert_eq!(out.code, Some(0), "stderr: {}", out.stderr);
    let printed: serde_json::Value = serde_json::from_str(out.stdout.trim()).unwrap();
    let rows = printed.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["identifier"], "ENG");
    assert_eq!(rows[0]["status"], "active");
    assert_eq!(rows[0]["archived_at"], serde_json::Value::Null);
    assert_eq!(rows[1]["identifier"], "OLD");
    assert_eq!(rows[1]["status"], "archived");
    assert_eq!(rows[1]["archived_at"], "2026-11-13T18:57:37Z");
}

#[tokio::test]
async fn project_get_prints_active_and_archived() {
    let fake = start_fake(Box::new(|req| {
        if req.path.ends_with("/OLD/") {
            CannedResponse::ok(PROJECT_DETAIL_ARCHIVED)
        } else {
            CannedResponse::ok(PROJECT_DETAIL_ACTIVE)
        }
    }))
    .await;

    let active = run_pidash(&fake, &["project", "get", "ENG"], "").await;
    assert_eq!(active.code, Some(0), "stderr: {}", active.stderr);
    let printed: serde_json::Value = serde_json::from_str(active.stdout.trim()).unwrap();
    assert_eq!(printed["identifier"], "ENG");
    assert_eq!(printed["status"], "active");
    assert_eq!(printed["archived_at"], serde_json::Value::Null);

    let archived = run_pidash(&fake, &["project", "get", "OLD"], "").await;
    assert_eq!(archived.code, Some(0), "stderr: {}", archived.stderr);
    let printed: serde_json::Value = serde_json::from_str(archived.stdout.trim()).unwrap();
    assert_eq!(printed["identifier"], "OLD");
    assert_eq!(printed["status"], "archived");
    assert_eq!(printed["archived_at"], "2026-11-13T18:57:37Z");

    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(recorded[0].path, "/api/v1/workspaces/acme/projects/ENG/");
    assert_eq!(recorded[1].path, "/api/v1/workspaces/acme/projects/OLD/");
}

#[tokio::test]
async fn project_get_missing_project_exits_nonzero_with_a_clear_message() {
    let fake = start_fake(Box::new(|_req| CannedResponse {
        status: 404,
        status_text: "Not Found",
        body: r#"{"detail":"Project not found"}"#.into(),
    }))
    .await;

    let out = run_pidash(&fake, &["project", "get", "NOPE"], "").await;

    assert_eq!(out.code, Some(EXIT_NOT_FOUND));
    assert_eq!(out.stdout, "");
    assert!(
        out.stderr.contains("Project not found"),
        "stderr: {}",
        out.stderr
    );
}

#[tokio::test]
async fn issue_list_on_an_archived_project_reaches_the_api() {
    // An explicit `--project OLD` passes straight through to the work-items
    // route, so the API's `project_archived` error — not an empty list —
    // is what the operator sees.
    let fake = start_fake(Box::new(|req| {
        if req.path.contains("/projects/OLD/work-items/") {
            CannedResponse {
                status: 409,
                status_text: "Conflict",
                body: PROJECT_ARCHIVED_BODY.into(),
            }
        } else {
            CannedResponse::ok(PROJECT_LIST_ENVELOPE)
        }
    }))
    .await;

    let out = run_pidash(&fake, &["issue", "list", "--project", "OLD"], "").await;

    assert_eq!(out.code, Some(EXIT_INVALID), "stderr: {}", out.stderr);
    assert_eq!(out.stdout, "", "never an empty list on stdout");
    assert!(
        out.stderr.contains("project_archived"),
        "stderr: {}",
        out.stderr
    );
    assert!(
        out.stderr.contains("Project OLD is archived"),
        "stderr: {}",
        out.stderr
    );
    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(
        recorded.len(),
        1,
        "one request: straight to the archived project"
    );
    assert!(recorded[0].path.contains("/projects/OLD/work-items/"));
}

#[tokio::test]
async fn default_project_resolves_an_archived_default() {
    // The workspace default is archived: `default_project` still resolves it
    // (first `is_default` in the unfiltered list) and the command reaches the
    // API, which answers `project_archived`. `issue create` takes an optional
    // `--project`, so omitting it walks the resolve chain down to the default.
    const ENVELOPE_ARCHIVED_DEFAULT: &str = r#"{"count":1,"total_count":1,"next_cursor":"1000:1:0","prev_cursor":"1000:-1:1","next_page_results":false,"results":[
{"id":"22222222-2222-2222-2222-222222222222","identifier":"OLD","name":"Old Project","description":"","repo_url":"","is_default":true,"archived_at":"2026-11-13T18:57:37Z"}
]}"#;
    let fake = start_fake(Box::new(|req| {
        if req.path.contains("/work-items/") {
            CannedResponse {
                status: 409,
                status_text: "Conflict",
                body: PROJECT_ARCHIVED_BODY.into(),
            }
        } else {
            CannedResponse::ok(ENVELOPE_ARCHIVED_DEFAULT)
        }
    }))
    .await;

    let out = run_pidash(&fake, &["issue", "create", "--title", "New thing"], "").await;

    assert_eq!(out.code, Some(EXIT_INVALID), "stderr: {}", out.stderr);
    assert_eq!(out.stdout, "");
    assert!(
        out.stderr.contains("project_archived"),
        "stderr: {}",
        out.stderr
    );
    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(recorded.len(), 2, "project list, then the archived create");
    assert!(recorded[1].path.contains("/projects/OLD/work-items"));
}

#[tokio::test]
async fn issue_get_on_an_archived_project_prints_message_and_code() {
    let fake = start_fake(Box::new(|_req| CannedResponse {
        status: 409,
        status_text: "Conflict",
        body: PROJECT_ARCHIVED_BODY.into(),
    }))
    .await;

    let out = run_pidash(&fake, &["issue", "get", "OLD-1"], "").await;

    assert_eq!(out.code, Some(EXIT_INVALID), "stderr: {}", out.stderr);
    assert_eq!(out.stdout, "", "never an empty list on stdout");
    assert!(
        out.stderr.contains("project_archived"),
        "stderr: {}",
        out.stderr
    );
    assert!(
        out.stderr.contains("Project OLD is archived"),
        "stderr: {}",
        out.stderr
    );
    assert!(
        !out.stderr.contains("HTTP 404"),
        "never a bare 404, stderr: {}",
        out.stderr
    );
}

#[tokio::test]
async fn page_get_on_an_archived_project_prints_message_and_code() {
    let fake = start_fake(Box::new(|_req| CannedResponse {
        status: 409,
        status_text: "Conflict",
        body: PROJECT_ARCHIVED_BODY.into(),
    }))
    .await;

    let out = run_pidash(
        &fake,
        &[
            "page",
            "get",
            "00000000-0000-0000-0000-0000000000f1",
            "--project",
            "OLD",
        ],
        "",
    )
    .await;

    assert_eq!(out.code, Some(EXIT_INVALID), "stderr: {}", out.stderr);
    assert_eq!(out.stdout, "");
    assert!(
        out.stderr.contains("project_archived"),
        "stderr: {}",
        out.stderr
    );
    assert!(
        out.stderr.contains("Project OLD is archived"),
        "stderr: {}",
        out.stderr
    );
}

#[tokio::test]
async fn http_429_maps_to_exit_throttled() {
    let fake = start_fake(Box::new(|_req| CannedResponse {
        status: 429,
        status_text: "Too Many Requests",
        body: r#"{"error":"slow down"}"#.into(),
    }))
    .await;
    let client = client(&fake);
    let err = client.get("users/me/").await.expect_err("429");
    assert_eq!(err.exit_code, EXIT_THROTTLED);
}

#[tokio::test]
async fn http_500_maps_to_exit_server() {
    let fake = start_fake(Box::new(|_req| CannedResponse {
        status: 500,
        status_text: "Server Error",
        body: "boom".into(),
    }))
    .await;
    let client = client(&fake);
    let err = client.get("users/me/").await.expect_err("500");
    assert_eq!(err.exit_code, EXIT_SERVER);
}

// ---------------------------------------------------------------------------
// Run identity: every write from inside an agent run carries X-Open-Dash-Run-Id
// ---------------------------------------------------------------------------

#[tokio::test]
async fn writes_carry_the_run_id_header_reads_do_not() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok("{}"))).await;
    let run_id = "123e4567-e89b-12d3-a456-426614174000";
    let client = client_for_run(&fake, run_id);

    client.get("users/me/").await.expect("get");
    client
        .patch(
            "workspaces/acme/projects/p/work-items/i/",
            &serde_json::json!({"state": "s"}),
        )
        .await
        .expect("patch");
    client
        .post(
            "workspaces/acme/projects/p/work-items/i/comments/",
            &serde_json::json!({"comment_html": "x"}),
        )
        .await
        .expect("post");

    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[0].method, "GET");
    assert_eq!(recorded[0].run_id, None, "reads are attributed to nobody");
    assert_eq!(recorded[0].legacy_run_id, None);
    assert_eq!(recorded[1].method, "PATCH");
    assert_eq!(recorded[1].run_id.as_deref(), Some(run_id));
    assert_eq!(recorded[2].method, "POST");
    assert_eq!(recorded[2].run_id.as_deref(), Some(run_id));
    // Until every deployed server reads the new name (the Django fallback
    // does not), writes carry the legacy spelling too.
    assert_eq!(recorded[1].legacy_run_id.as_deref(), Some(run_id));
    assert_eq!(recorded[2].legacy_run_id.as_deref(), Some(run_id));
}

#[tokio::test]
async fn writes_without_a_run_id_send_no_header() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok("{}"))).await;
    let client = client(&fake);
    client
        .patch(
            "workspaces/acme/projects/p/work-items/i/",
            &serde_json::json!({"state": "s"}),
        )
        .await
        .expect("patch");
    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(
        recorded[0].run_id, None,
        "operator use must look like a human move"
    );
    assert_eq!(recorded[0].legacy_run_id, None);
}

#[tokio::test]
async fn run_yield_posts_outcome_to_the_run_yield_route() {
    let fake = start_fake(Box::new(|req| {
        assert_eq!(req.method, "POST");
        CannedResponse::ok(r#"{"ok":true,"outcome":"done"}"#)
    }))
    .await;
    let run_id = "123e4567-e89b-12d3-a456-426614174000";
    let client = client_for_run(&fake, run_id);
    pidash::cli::run_cmd::cmd_yield(
        &client,
        pidash::cli::run_cmd::YieldArgs {
            outcome: pidash::cli::run_cmd::Outcome::Done,
            note: Some("  approved  ".into()),
            run_id: None,
            stop_ticking: false,
        },
    )
    .await
    .expect("yield");

    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(
        recorded[0].path,
        format!("/api/v1/workspaces/acme/agent-runs/{run_id}/yield/")
    );
    assert_eq!(recorded[0].run_id.as_deref(), Some(run_id));
    let body: serde_json::Value = serde_json::from_str(&recorded[0].body).unwrap();
    assert_eq!(body["outcome"], "done");
    assert_eq!(body["note"], "approved");
    assert!(
        body.get("stop_ticking").is_none(),
        "without --stop-ticking no key may reach the server"
    );
}

#[tokio::test]
async fn run_yield_stop_ticking_puts_the_signal_in_the_body() {
    let fake = start_fake(Box::new(|req| {
        assert_eq!(req.method, "POST");
        CannedResponse::ok(r#"{"ok":true,"outcome":"done","stop_ticking":true}"#)
    }))
    .await;
    let run_id = "123e4567-e89b-12d3-a456-426614174000";
    let client = client_for_run(&fake, run_id);
    pidash::cli::run_cmd::cmd_yield(
        &client,
        pidash::cli::run_cmd::YieldArgs {
            outcome: pidash::cli::run_cmd::Outcome::Done,
            note: None,
            run_id: None,
            stop_ticking: true,
        },
    )
    .await
    .expect("yield");

    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    let body: serde_json::Value = serde_json::from_str(&recorded[0].body).unwrap();
    assert_eq!(body["outcome"], "done");
    assert_eq!(body["stop_ticking"], true);
}

#[tokio::test]
async fn run_yield_stop_ticking_succeeds_against_an_older_server_that_ignores_it() {
    // An older server does not know `stop_ticking`: it accepts the POST,
    // rejects nothing, and answers without echoing the unknown key.
    let fake = start_fake(Box::new(|req| {
        assert_eq!(req.method, "POST");
        CannedResponse::ok(r#"{"ok":true,"outcome":"progressed"}"#)
    }))
    .await;
    let run_id = "123e4567-e89b-12d3-a456-426614174000";
    let client = client_for_run(&fake, run_id);
    pidash::cli::run_cmd::cmd_yield(
        &client,
        pidash::cli::run_cmd::YieldArgs {
            outcome: pidash::cli::run_cmd::Outcome::Progressed,
            note: None,
            run_id: None,
            stop_ticking: true,
        },
    )
    .await
    .expect("yield must succeed against a server that ignores the key");

    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    let body: serde_json::Value = serde_json::from_str(&recorded[0].body).unwrap();
    assert_eq!(body["stop_ticking"], true);
}

#[tokio::test]
async fn run_yield_succeeds_for_a_scheduler_run() {
    // A scheduler run has no work item. The server records the outcome on
    // the run and answers 200 with `work_item_id: null` — the command must
    // exit 0 on that shape, with the scheduler run's id on the same route
    // an issue run uses.
    let fake = start_fake(Box::new(|req| {
        assert_eq!(req.method, "POST");
        CannedResponse::ok(
            r#"{"ok":true,"run_id":"471f1cf9-0000-4000-8000-000000000000","work_item_id":null,"outcome":"done","stop_ticking":false,"run_kind":"scheduler","scheduler_binding_id":"b1","detail":"outcome recorded; scheduled runs have no ticking clock, so stop_ticking was ignored"}"#,
        )
    }))
    .await;
    let run_id = "471f1cf9-0000-4000-8000-000000000000";
    let client = client_for_run(&fake, run_id);
    pidash::cli::run_cmd::cmd_yield(
        &client,
        pidash::cli::run_cmd::YieldArgs {
            outcome: pidash::cli::run_cmd::Outcome::Done,
            note: None,
            run_id: None,
            stop_ticking: true,
        },
    )
    .await
    .expect("a scheduler run's yield must succeed");

    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(
        recorded[0].path,
        format!("/api/v1/workspaces/acme/agent-runs/{run_id}/yield/")
    );
    assert_eq!(recorded[0].run_id.as_deref(), Some(run_id));
}

#[tokio::test]
async fn run_yield_without_a_run_id_fails_before_any_request() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok("{}"))).await;
    let client = client(&fake);
    let err = pidash::cli::run_cmd::cmd_yield(
        &client,
        pidash::cli::run_cmd::YieldArgs {
            outcome: pidash::cli::run_cmd::Outcome::Progressed,
            note: None,
            run_id: None,
            stop_ticking: false,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(err.exit_code, EXIT_INVALID);
    assert!(fake.recorded.lock().unwrap().is_empty());
}

const LIST_ENVELOPE: &str =
    r#"{"count":0,"next_cursor":"10:1:0","prev_cursor":"10:-1:1","results":[]}"#;

fn list_args(project: &str) -> pidash::cli::issue::ListArgs {
    pidash::cli::issue::ListArgs {
        project: project.to_string(),
        ..Default::default()
    }
}

/// Run `issue list` against a fake that answers every request with the list
/// envelope and return the recorded request paths.
async fn list_paths(args: pidash::cli::issue::ListArgs) -> Vec<String> {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(LIST_ENVELOPE))).await;
    let client = client(&fake);
    let resp = pidash::cli::issue::list_issues(&client, &args)
        .await
        .expect("list succeeds");
    assert_eq!(resp["next_cursor"], "10:1:0");
    let recorded = fake.recorded.lock().unwrap();
    assert!(recorded.iter().all(|r| r.method == "GET"));
    recorded.iter().map(|r| r.path.clone()).collect()
}

const LIST_PATH: &str = "/api/v1/workspaces/acme/projects/ENG/work-items/";

#[tokio::test]
async fn issue_list_without_filters_sends_no_query() {
    // No flags now defaults to open groups (PDASHOSS01-352).
    assert_eq!(
        list_paths(list_args("ENG")).await,
        vec![format!(
            "{LIST_PATH}?state_group=backlog%2Cunstarted%2Cstarted%2Creview%2Ctest"
        )]
    );
}

#[tokio::test]
async fn issue_list_state_flag_passes_names_through() {
    let mut args = list_args("ENG");
    args.state = Some("Backlog,In Review".into());
    assert_eq!(
        list_paths(args).await,
        vec![format!("{LIST_PATH}?state=Backlog%2CIn%20Review")]
    );
}

#[tokio::test]
async fn issue_list_state_group_flag() {
    let mut args = list_args("ENG");
    args.state_group = Some("backlog,started".into());
    assert_eq!(
        list_paths(args).await,
        vec![format!("{LIST_PATH}?state_group=backlog%2Cstarted")]
    );
}

#[tokio::test]
async fn issue_list_label_flag_maps_to_labels_param() {
    let mut args = list_args("ENG");
    args.label = Some("bug,frontend".into());
    // Label alone still gets the default open filter.
    assert_eq!(
        list_paths(args).await,
        vec![format!(
            "{LIST_PATH}?state_group=backlog%2Cunstarted%2Cstarted%2Creview%2Ctest&labels=bug%2Cfrontend"
        )]
    );
}

#[tokio::test]
async fn issue_list_priority_flag() {
    let mut args = list_args("ENG");
    args.priority = Some("urgent,high".into());
    assert_eq!(
        list_paths(args).await,
        vec![format!(
            "{LIST_PATH}?state_group=backlog%2Cunstarted%2Cstarted%2Creview%2Ctest&priority=urgent%2Chigh"
        )]
    );
}

#[tokio::test]
async fn issue_list_fields_flag() {
    let mut args = list_args("ENG");
    args.fields = Some("id,sequence_id,name,state,parent".into());
    assert_eq!(
        list_paths(args).await,
        vec![format!(
            "{LIST_PATH}?state_group=backlog%2Cunstarted%2Cstarted%2Creview%2Ctest&fields=id%2Csequence_id%2Cname%2Cstate%2Cparent"
        )]
    );
}

#[tokio::test]
async fn issue_list_fields_state_detail_passes_through_with_the_row_object() {
    // PDASHOSS01-404: `--fields state_detail` reaches the server verbatim and
    // the `{name, group}` object in each row comes back untouched.
    const BODY: &str = r#"{"results":[{"state_detail":{"name":"Done","group":"completed"}}],"next_cursor":"10:1:0","next_page_results":false}"#;
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(BODY))).await;
    let client = client(&fake);
    let mut args = list_args("ENG");
    args.fields = Some("state_detail".into());
    let resp = pidash::cli::issue::list_issues(&client, &args)
        .await
        .expect("list succeeds");
    assert_eq!(
        resp["results"][0],
        serde_json::json!({"state_detail": {"name": "Done", "group": "completed"}})
    );
    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(
        recorded.iter().map(|r| r.path.clone()).collect::<Vec<_>>(),
        vec![format!(
            "{LIST_PATH}?state_group=backlog%2Cunstarted%2Cstarted%2Creview%2Ctest&fields=state_detail"
        )]
    );
}

#[tokio::test]
async fn issue_list_parent_none_sends_null_without_lookup() {
    let mut args = list_args("ENG");
    args.parent = Some("none".into());
    assert_eq!(
        list_paths(args).await,
        vec![format!(
            "{LIST_PATH}?state_group=backlog%2Cunstarted%2Cstarted%2Creview%2Ctest&parent=null"
        )]
    );
}

#[tokio::test]
async fn issue_list_parent_uuid_is_passed_as_is() {
    let mut args = list_args("ENG");
    args.parent = Some("00000000-0000-0000-0000-000000000009".into());
    assert_eq!(
        list_paths(args).await,
        vec![format!(
            "{LIST_PATH}?state_group=backlog%2Cunstarted%2Cstarted%2Creview%2Ctest&parent=00000000-0000-0000-0000-000000000009"
        )]
    );
}

#[tokio::test]
async fn issue_list_state_group_open_expands() {
    let mut args = list_args("ENG");
    args.state_group = Some("open".into());
    assert_eq!(
        list_paths(args).await,
        vec![format!(
            "{LIST_PATH}?state_group=backlog%2Cunstarted%2Cstarted%2Creview%2Ctest"
        )]
    );
}

#[tokio::test]
async fn issue_list_state_group_closed_expands() {
    let mut args = list_args("ENG");
    args.state_group = Some("closed".into());
    assert_eq!(
        list_paths(args).await,
        vec![format!("{LIST_PATH}?state_group=completed%2Ccancelled")]
    );
}

#[tokio::test]
async fn issue_list_state_group_all_omits_filter() {
    let mut args = list_args("ENG");
    args.state_group = Some("all".into());
    assert_eq!(list_paths(args).await, vec![LIST_PATH.to_string()]);
}

#[tokio::test]
async fn issue_list_state_group_mixed_alias() {
    let mut args = list_args("ENG");
    args.state_group = Some("open,completed".into());
    assert_eq!(
        list_paths(args).await,
        vec![format!(
            "{LIST_PATH}?state_group=backlog%2Cunstarted%2Cstarted%2Creview%2Ctest%2Ccompleted"
        )]
    );
}

#[tokio::test]
async fn issue_list_response_carries_visible_state_group() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(LIST_ENVELOPE))).await;
    let client = client(&fake);
    let resp = pidash::cli::issue::list_issues(&client, &list_args("ENG"))
        .await
        .expect("list");
    assert_eq!(resp["state_group"], "open");
    assert_eq!(resp["count"], 0);
}

#[tokio::test]
async fn issue_list_explicit_state_disables_default_and_omits_state_group_key() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(LIST_ENVELOPE))).await;
    let client = client(&fake);
    let mut args = list_args("ENG");
    args.state = Some("Backlog".into());
    let resp = pidash::cli::issue::list_issues(&client, &args)
        .await
        .expect("list");
    // Explicit --state: no default, and no state_group key (or null).
    assert!(resp.get("state_group").is_none() || resp["state_group"].is_null());
}

#[tokio::test]
async fn issue_list_state_group_all_shows_all_in_output() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(LIST_ENVELOPE))).await;
    let client = client(&fake);
    let mut args = list_args("ENG");
    args.state_group = Some("all".into());
    let resp = pidash::cli::issue::list_issues(&client, &args)
        .await
        .expect("list");
    assert_eq!(resp["state_group"], "all");
}

#[tokio::test]
async fn issue_list_parent_identifier_is_resolved_to_uuid() {
    let fake = start_fake(Box::new(|req| {
        if req.path == "/api/v1/workspaces/acme/work-items/ENG-7/" {
            CannedResponse::ok(
                r#"{"id":"00000000-0000-0000-0000-000000000007","project":"00000000-0000-0000-0000-0000000000aa","name":"epic"}"#,
            )
        } else {
            CannedResponse::ok(LIST_ENVELOPE)
        }
    }))
    .await;
    let client = client(&fake);
    let mut args = list_args("ENG");
    args.parent = Some("ENG-7".into());
    args.state = Some("Backlog".into());
    args.per_page = Some(10);
    pidash::cli::issue::list_issues(&client, &args)
        .await
        .expect("list succeeds");

    let recorded = fake.recorded.lock().unwrap();
    let paths: Vec<&str> = recorded.iter().map(|r| r.path.as_str()).collect();
    assert_eq!(
        paths,
        vec![
            "/api/v1/workspaces/acme/work-items/ENG-7/",
            "/api/v1/workspaces/acme/projects/ENG/work-items/?per_page=10&state=Backlog&parent=00000000-0000-0000-0000-000000000007",
        ]
    );
}

#[tokio::test]
async fn issue_list_unknown_state_400_maps_to_exit_invalid() {
    let fake = start_fake(Box::new(|_req| CannedResponse {
        status: 400,
        status_text: "Bad Request",
        body: r#"{"error":"Unknown state name(s): Nope. Valid states: Backlog, Done."}"#.into(),
    }))
    .await;
    let client = client(&fake);
    let mut args = list_args("ENG");
    args.state = Some("Nope".into());
    let err = pidash::cli::issue::list_issues(&client, &args)
        .await
        .unwrap_err();
    assert_eq!(err.exit_code, EXIT_INVALID);
    assert!(err.detail.unwrap_or_default().contains("Valid states"));
}

// ---------------------------------------------------------------------------
// Truncation note (PDASHOSS01-216): the server's default page size equals its
// maximum (1000), so a >1000-item project is silently truncated unless the
// caller checks `next_page_results`. The CLI flags that case on stderr —
// stdout must stay the bare envelope and the exit code must stay 0.
// ---------------------------------------------------------------------------

const TRUNCATED_LIST_ENVELOPE: &str = r#"{"grouped_by":null,"sub_grouped_by":null,"total_count":4200,"next_cursor":"1000:1:0","prev_cursor":"1000:-1:1","next_page_results":true,"prev_page_results":false,"count":1000,"total_pages":5,"total_results":4200,"extra_stats":null,"results":[]}"#;

#[tokio::test]
async fn issue_list_truncation_notes_on_stderr_with_clean_stdout() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(TRUNCATED_LIST_ENVELOPE))).await;

    let out = run_pidash(&fake, &["issue", "list", "--project", "ENG"], "").await;

    assert_eq!(out.code, Some(0), "stderr: {}", out.stderr);
    assert_eq!(
        out.stderr.trim(),
        "note: 1000 of 4200 results; pass --cursor 1000:1:0 for more"
    );
    // stdout carries the envelope — the note must not leak into it. The only
    // addition is the applied `state_group` filter the CLI echoes (`open` by
    // default).
    let printed: serde_json::Value = serde_json::from_str(out.stdout.trim()).unwrap();
    let mut expected: serde_json::Value = serde_json::from_str(TRUNCATED_LIST_ENVELOPE).unwrap();
    expected["state_group"] = serde_json::json!("open");
    assert_eq!(printed, expected);
}

#[tokio::test]
async fn issue_list_final_page_prints_nothing_on_stderr() {
    let fake = start_fake(Box::new(|_req| {
        CannedResponse::ok(
            r#"{"total_count":3,"next_cursor":"1000:1:0","prev_cursor":"1000:-1:1","next_page_results":false,"count":3,"results":[]}"#,
        )
    }))
    .await;

    let out = run_pidash(&fake, &["issue", "list", "--project", "ENG"], "").await;

    assert_eq!(out.code, Some(0), "stderr: {}", out.stderr);
    assert_eq!(out.stderr, "");
}

#[tokio::test]
async fn issue_list_envelope_without_next_page_results_stays_silent() {
    // A server old enough to omit the field looks like a complete list;
    // the note must not fire on guesswork.
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(LIST_ENVELOPE))).await;

    let out = run_pidash(&fake, &["issue", "list", "--project", "ENG"], "").await;

    assert_eq!(out.code, Some(0), "stderr: {}", out.stderr);
    assert_eq!(out.stderr, "");
}

#[tokio::test]
async fn page_list_truncation_notes_on_stderr_too() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(TRUNCATED_LIST_ENVELOPE))).await;

    let out = run_pidash(&fake, &["page", "list", "--project", "ENG"], "").await;

    assert_eq!(out.code, Some(0), "stderr: {}", out.stderr);
    assert_eq!(
        out.stderr.trim(),
        "note: 1000 of 4200 results; pass --cursor 1000:1:0 for more"
    );
    let printed: serde_json::Value = serde_json::from_str(out.stdout.trim()).unwrap();
    let expected: serde_json::Value = serde_json::from_str(TRUNCATED_LIST_ENVELOPE).unwrap();
    assert_eq!(printed, expected);
}

// ---------------------------------------------------------------------------
// `pidash page …` — the read path into project pages (PDASHOSS01-185).
// ---------------------------------------------------------------------------

const PAGE_ENVELOPE: &str = r#"{"count":1,"next_cursor":"20:1:0","prev_cursor":"20:-1:1","results":[{"id":"00000000-0000-0000-0000-0000000000f1","name":"Conventions"}]}"#;

const PAGE_DETAIL: &str = r##"{"id":"00000000-0000-0000-0000-0000000000f1","name":"Conventions","description_html":"<h1>Rules</h1>","description_stripped":"Rules","description_markdown":"# Rules"}"##;

#[tokio::test]
async fn page_list_hits_the_project_pages_route() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(PAGE_ENVELOPE))).await;

    pidash::cli::page::cmd_list(
        &client(&fake),
        pidash::cli::page::ListArgs {
            project: "ENG".into(),
            cursor: None,
            per_page: None,
            include_archived: false,
        },
    )
    .await
    .expect("page list");

    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(recorded[0].method, "GET");
    assert_eq!(
        recorded[0].path,
        "/api/v1/workspaces/acme/projects/ENG/pages/"
    );
    assert_eq!(recorded[0].api_key.as_deref(), Some("test-token"));
}

#[tokio::test]
async fn page_list_forwards_pagination_and_include_archived() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(PAGE_ENVELOPE))).await;

    pidash::cli::page::cmd_list(
        &client(&fake),
        pidash::cli::page::ListArgs {
            project: "00000000-0000-0000-0000-0000000000aa".into(),
            cursor: Some("20:1:0".into()),
            per_page: Some(50),
            include_archived: true,
        },
    )
    .await
    .expect("page list");

    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(
        recorded[0].path,
        "/api/v1/workspaces/acme/projects/00000000-0000-0000-0000-0000000000aa/pages/\
         ?cursor=20%3A1%3A0&per_page=50&include_archived=true"
    );
}

#[tokio::test]
async fn page_list_maps_a_non_member_403_to_the_auth_exit_code() {
    let fake = start_fake(Box::new(|_req| CannedResponse {
        status: 403,
        status_text: "Forbidden",
        body: r#"{"error":"You don't have the required permissions."}"#.into(),
    }))
    .await;

    let err = pidash::cli::page::cmd_list(
        &client(&fake),
        pidash::cli::page::ListArgs {
            project: "ENG".into(),
            cursor: None,
            per_page: None,
            include_archived: false,
        },
    )
    .await
    .expect_err("403 must not be silently swallowed");

    assert_eq!(err.exit_code, EXIT_AUTH);
}

#[tokio::test]
async fn page_get_hits_the_page_detail_route() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(PAGE_DETAIL))).await;

    pidash::cli::page::cmd_get(
        &client(&fake),
        pidash::cli::page::GetArgs {
            page_id: "00000000-0000-0000-0000-0000000000f1".into(),
            project: "ENG".into(),
            body_only: false,
        },
    )
    .await
    .expect("page get");

    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(recorded[0].method, "GET");
    assert_eq!(
        recorded[0].path,
        "/api/v1/workspaces/acme/projects/ENG/pages/00000000-0000-0000-0000-0000000000f1/"
    );
}

#[tokio::test]
async fn page_get_body_only_uses_the_same_route_and_succeeds() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(PAGE_DETAIL))).await;

    pidash::cli::page::cmd_get(
        &client(&fake),
        pidash::cli::page::GetArgs {
            page_id: "00000000-0000-0000-0000-0000000000f1".into(),
            project: "ENG".into(),
            body_only: true,
        },
    )
    .await
    .expect("page get --body-only");

    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(
        recorded[0].path,
        "/api/v1/workspaces/acme/projects/ENG/pages/00000000-0000-0000-0000-0000000000f1/"
    );
}

#[tokio::test]
async fn page_get_body_only_errors_when_the_server_omits_markdown() {
    let fake = start_fake(Box::new(|_req| {
        CannedResponse::ok(
            r#"{"id":"00000000-0000-0000-0000-0000000000f1","description_html":"<p>x</p>"}"#,
        )
    }))
    .await;

    let err = pidash::cli::page::cmd_get(
        &client(&fake),
        pidash::cli::page::GetArgs {
            page_id: "00000000-0000-0000-0000-0000000000f1".into(),
            project: "ENG".into(),
            body_only: true,
        },
    )
    .await
    .expect_err("a server without page markdown must be reported");

    assert_eq!(err.exit_code, EXIT_SERVER);
}

#[tokio::test]
async fn page_get_rejects_a_non_uuid_page_id_before_any_request() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(PAGE_DETAIL))).await;

    let err = pidash::cli::page::cmd_get(
        &client(&fake),
        pidash::cli::page::GetArgs {
            page_id: "release-checklist".into(),
            project: "ENG".into(),
            body_only: false,
        },
    )
    .await
    .expect_err("a slug is not a page id");

    assert_eq!(err.exit_code, EXIT_INVALID);
    assert!(fake.recorded.lock().unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// `pidash page create|update|archive|unarchive` — the write path
// (PDASHOSS01-200).
// ---------------------------------------------------------------------------

const PAGE_ID: &str = "00000000-0000-0000-0000-0000000000f1";
const PARENT_PAGE_ID: &str = "00000000-0000-0000-0000-0000000000f2";

fn not_found() -> CannedResponse {
    CannedResponse {
        status: 404,
        status_text: "Not Found",
        body: r#"{"error":"Not found."}"#.into(),
    }
}

fn created(body: &str) -> CannedResponse {
    CannedResponse {
        status: 201,
        status_text: "Created",
        body: body.into(),
    }
}

fn body_json(req: &RecordedRequest) -> serde_json::Value {
    serde_json::from_str(&req.body).expect("request body is JSON")
}

fn no_page_body() -> pidash::cli::page::PageBodyArgs {
    pidash::cli::page::PageBodyArgs {
        body: None,
        body_file: None,
    }
}

fn update_args() -> pidash::cli::page::UpdateArgs {
    pidash::cli::page::UpdateArgs {
        page_id: PAGE_ID.into(),
        project: "ENG".into(),
        title: None,
        body: no_page_body(),
        parent: None,
        clear_parent: false,
        access: None,
        allow_empty: false,
    }
}

#[tokio::test]
async fn page_create_posts_to_the_project_pages_route() {
    let fake = start_fake(Box::new(|_req| created(PAGE_DETAIL))).await;

    pidash::cli::page::cmd_create(
        &client_for_run(&fake, "run-7"),
        pidash::cli::page::CreateArgs {
            project: "ENG".into(),
            title: "Conventions".into(),
            body: pidash::cli::page::PageBodyArgs {
                body: Some("# Rules".into()),
                body_file: None,
            },
            parent: Some(PARENT_PAGE_ID.into()),
            access: Some(pidash::cli::page::PageAccess::Private),
        },
    )
    .await
    .expect("page create");

    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(recorded[0].method, "POST");
    assert_eq!(
        recorded[0].path,
        "/api/v1/workspaces/acme/projects/ENG/pages/"
    );
    assert_eq!(recorded[0].run_id.as_deref(), Some("run-7"));
    assert_eq!(
        body_json(&recorded[0]),
        serde_json::json!({
            "name": "Conventions",
            "description_markdown": "# Rules",
            "parent": PARENT_PAGE_ID,
            "access": 1,
        })
    );
}

#[tokio::test]
async fn page_create_reads_the_body_from_a_file() {
    let fake = start_fake(Box::new(|_req| created(PAGE_DETAIL))).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("page.md");
    std::fs::write(&path, "# From a file\n\n- one\n").unwrap();

    pidash::cli::page::cmd_create(
        &client(&fake),
        pidash::cli::page::CreateArgs {
            project: "ENG".into(),
            title: "Conventions".into(),
            body: pidash::cli::page::PageBodyArgs {
                body: None,
                body_file: Some(path),
            },
            parent: None,
            access: None,
        },
    )
    .await
    .expect("page create --body-file");

    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(
        body_json(&recorded[0]),
        serde_json::json!({"name": "Conventions", "description_markdown": "# From a file\n\n- one\n"})
    );
}

#[tokio::test]
async fn page_update_sends_only_the_provided_keys() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(PAGE_DETAIL))).await;

    pidash::cli::page::cmd_update(
        &client(&fake),
        pidash::cli::page::UpdateArgs {
            body: pidash::cli::page::PageBodyArgs {
                body: Some("# New body".into()),
                body_file: None,
            },
            ..update_args()
        },
    )
    .await
    .expect("page update");

    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(recorded[0].method, "PATCH");
    assert_eq!(
        recorded[0].path,
        format!("/api/v1/workspaces/acme/projects/ENG/pages/{PAGE_ID}/")
    );
    assert_eq!(
        body_json(&recorded[0]),
        serde_json::json!({"description_markdown": "# New body"})
    );
}

#[tokio::test]
async fn page_update_clear_parent_sends_null() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(PAGE_DETAIL))).await;

    pidash::cli::page::cmd_update(
        &client(&fake),
        pidash::cli::page::UpdateArgs {
            title: Some("Renamed".into()),
            clear_parent: true,
            ..update_args()
        },
    )
    .await
    .expect("page update --clear-parent");

    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(
        body_json(&recorded[0]),
        serde_json::json!({"name": "Renamed", "parent": null})
    );
}

#[tokio::test]
async fn page_update_without_fields_fails_before_any_request() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(PAGE_DETAIL))).await;

    let err = pidash::cli::page::cmd_update(&client(&fake), update_args())
        .await
        .expect_err("an update with nothing to change is invalid");

    assert_eq!(err.exit_code, EXIT_INVALID);
    assert!(fake.recorded.lock().unwrap().is_empty());
}

#[tokio::test]
async fn page_update_rejects_a_non_uuid_page_id_before_any_request() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(PAGE_DETAIL))).await;

    let err = pidash::cli::page::cmd_update(
        &client(&fake),
        pidash::cli::page::UpdateArgs {
            page_id: "conventions".into(),
            title: Some("Renamed".into()),
            ..update_args()
        },
    )
    .await
    .expect_err("a slug is not a page id");

    assert_eq!(err.exit_code, EXIT_INVALID);
    assert!(fake.recorded.lock().unwrap().is_empty());
}

#[tokio::test]
async fn page_update_maps_a_locked_page_409_to_invalid() {
    let fake = start_fake(Box::new(|_req| CannedResponse {
        status: 409,
        status_text: "Conflict",
        body: r#"{"error":"Page is locked"}"#.into(),
    }))
    .await;

    let err = pidash::cli::page::cmd_update(
        &client(&fake),
        pidash::cli::page::UpdateArgs {
            title: Some("Renamed".into()),
            ..update_args()
        },
    )
    .await
    .expect_err("409 must surface");

    assert_eq!(err.exit_code, EXIT_INVALID);
}

#[tokio::test]
async fn page_update_maps_a_live_service_503_to_server() {
    let fake = start_fake(Box::new(|_req| CannedResponse {
        status: 503,
        status_text: "Service Unavailable",
        body: r#"{"error":"live document service unavailable"}"#.into(),
    }))
    .await;

    let err = pidash::cli::page::cmd_update(
        &client(&fake),
        pidash::cli::page::UpdateArgs {
            body: pidash::cli::page::PageBodyArgs {
                body: Some("# x".into()),
                body_file: None,
            },
            ..update_args()
        },
    )
    .await
    .expect_err("503 must surface");

    assert_eq!(err.exit_code, EXIT_SERVER);
}

#[tokio::test]
async fn page_archive_posts_to_the_archive_route() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(PAGE_DETAIL))).await;

    pidash::cli::page::cmd_archive(
        &client(&fake),
        pidash::cli::page::ArchiveArgs {
            page_id: PAGE_ID.into(),
            project: "ENG".into(),
        },
    )
    .await
    .expect("page archive");

    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(recorded[0].method, "POST");
    assert_eq!(
        recorded[0].path,
        format!("/api/v1/workspaces/acme/projects/ENG/pages/{PAGE_ID}/archive/")
    );
}

#[tokio::test]
async fn page_unarchive_deletes_the_archive_route() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(PAGE_DETAIL))).await;

    pidash::cli::page::cmd_unarchive(
        &client_for_run(&fake, "run-8"),
        pidash::cli::page::ArchiveArgs {
            page_id: PAGE_ID.into(),
            project: "ENG".into(),
        },
    )
    .await
    .expect("page unarchive");

    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(recorded[0].method, "DELETE");
    assert_eq!(
        recorded[0].path,
        format!("/api/v1/workspaces/acme/projects/ENG/pages/{PAGE_ID}/archive/")
    );
    assert_eq!(recorded[0].run_id.as_deref(), Some("run-8"));
}

#[tokio::test]
async fn page_archive_rejects_a_non_uuid_page_id_before_any_request() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(PAGE_DETAIL))).await;

    let err = pidash::cli::page::cmd_archive(
        &client(&fake),
        pidash::cli::page::ArchiveArgs {
            page_id: "conventions".into(),
            project: "ENG".into(),
        },
    )
    .await
    .expect_err("a slug is not a page id");

    assert_eq!(err.exit_code, EXIT_INVALID);
    assert!(fake.recorded.lock().unwrap().is_empty());
}

const TARGET_ID: &str = "00000000-0000-0000-0000-0000000000b2";

fn move_args(to: &str) -> pidash::cli::page::MoveArgs {
    pidash::cli::page::MoveArgs {
        page_id: PAGE_ID.into(),
        project: "ENG".into(),
        to: to.into(),
    }
}

#[tokio::test]
async fn page_move_posts_the_target_uuid_to_the_move_route() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(PAGE_DETAIL))).await;

    pidash::cli::page::cmd_move(&client_for_run(&fake, "run-9"), move_args(TARGET_ID))
        .await
        .expect("page move");

    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].method, "POST");
    assert_eq!(
        recorded[0].path,
        format!("/api/v1/workspaces/acme/projects/ENG/pages/{PAGE_ID}/move/")
    );
    let body: serde_json::Value = serde_json::from_str(&recorded[0].body).unwrap();
    assert_eq!(body, serde_json::json!({"target_project_id": TARGET_ID}));
    assert_eq!(recorded[0].run_id.as_deref(), Some("run-9"));
}

#[tokio::test]
async fn page_move_sends_a_target_identifier_as_is() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(PAGE_DETAIL))).await;

    pidash::cli::page::cmd_move(&client(&fake), move_args(" DOCS "))
        .await
        .expect("page move");

    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].method, "POST");
    let body: serde_json::Value = serde_json::from_str(&recorded[0].body).unwrap();
    assert_eq!(body, serde_json::json!({"target_project_id": "DOCS"}));
}

#[tokio::test]
async fn page_move_rejects_an_empty_target_before_any_request() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(PAGE_DETAIL))).await;

    let err = pidash::cli::page::cmd_move(&client(&fake), move_args("  "))
        .await
        .expect_err("empty --to");

    assert_eq!(err.exit_code, EXIT_INVALID);
    assert!(fake.recorded.lock().unwrap().is_empty());
}

#[tokio::test]
async fn page_move_maps_server_refusals_to_exit_codes() {
    let fake = start_fake(Box::new(|_req| CannedResponse {
        status: 403,
        status_text: "Forbidden",
        body: r#"{"detail":"You do not have permission to perform this action."}"#.into(),
    }))
    .await;
    let err = pidash::cli::page::cmd_move(&client(&fake), move_args(TARGET_ID))
        .await
        .expect_err("403 must surface");
    assert_eq!(err.exit_code, EXIT_AUTH);

    let fake = start_fake(Box::new(|_req| CannedResponse {
        status: 400,
        status_text: "Bad Request",
        body: r#"{"error":"Page is locked"}"#.into(),
    }))
    .await;
    let err = pidash::cli::page::cmd_move(&client(&fake), move_args(TARGET_ID))
        .await
        .expect_err("400 must surface");
    assert_eq!(err.exit_code, EXIT_INVALID);
}

#[tokio::test]
async fn page_move_rejects_a_non_uuid_page_id_before_any_request() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(PAGE_DETAIL))).await;

    let err = pidash::cli::page::cmd_move(
        &client(&fake),
        pidash::cli::page::MoveArgs {
            page_id: "conventions".into(),
            ..move_args(TARGET_ID)
        },
    )
    .await
    .expect_err("a slug is not a page id");

    assert_eq!(err.exit_code, EXIT_INVALID);
    assert!(fake.recorded.lock().unwrap().is_empty());
}

// The remaining page tests drive the real `pidash` binary, because stdin
// (`--body-file -`), clap conflicts, and the process exit code are only
// observable end to end. An empty config dir makes `CliEnv::resolve` fall
// through to the env vars pointing at the fake.

struct BinOutput {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

async fn run_pidash(fake: &Fake, args: &[&str], stdin: &str) -> BinOutput {
    let config_dir = tempfile::tempdir().unwrap();
    let api_url = format!("http://{}", fake.addr);
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let stdin = stdin.to_string();
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut command = Command::new(env!("CARGO_BIN_EXE_pidash"));
        // The binary copies each `OPENDASH_*` variable into its `PIDASH_*`
        // twin at start; drop the inherited ones so the removal below holds
        // inside an agent run, which carries both spellings.
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("OPENDASH_") {
                command.env_remove(name);
            }
        }
        let mut child = command
            .env("PIDASH_CONFIG_DIR", config_dir.path())
            .env("PIDASH_DATA_DIR", config_dir.path().join("data"))
            .env("PIDASH_API_URL", api_url)
            .env("PIDASH_WORKSPACE_SLUG", "acme")
            .env("PIDASH_TOKEN", "test-token")
            .env_remove("PIDASH_RUN_ID")
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn pidash");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        let out = child.wait_with_output().expect("wait pidash");
        BinOutput {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn page_create_body_file_dash_reads_stdin() {
    let fake = start_fake(Box::new(|_req| created(PAGE_DETAIL))).await;

    let out = run_pidash(
        &fake,
        &[
            "page",
            "create",
            "--project",
            "ENG",
            "--title",
            "X",
            "--body-file",
            "-",
        ],
        "# Piped\n\nfrom stdin\n",
    )
    .await;

    assert_eq!(out.code, Some(0), "stderr: {}", out.stderr);
    let printed: serde_json::Value = serde_json::from_str(out.stdout.trim()).unwrap();
    assert_eq!(printed["id"], PAGE_ID);
    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(recorded[0].method, "POST");
    assert_eq!(
        body_json(&recorded[0]),
        serde_json::json!({"name": "X", "description_markdown": "# Piped\n\nfrom stdin\n"})
    );
}

#[tokio::test]
async fn page_body_and_body_file_conflict_at_the_cli() {
    let fake = start_fake(Box::new(|_req| created(PAGE_DETAIL))).await;

    let out = run_pidash(
        &fake,
        &[
            "page",
            "create",
            "--project",
            "ENG",
            "--title",
            "X",
            "--body",
            "x",
            "--body-file",
            "-",
        ],
        "",
    )
    .await;

    assert_ne!(out.code, Some(0));
    assert!(
        out.stderr.contains("cannot be used with"),
        "stderr: {}",
        out.stderr
    );
    assert!(fake.recorded.lock().unwrap().is_empty());
}

#[tokio::test]
async fn page_update_without_fields_exits_2_without_a_request() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(PAGE_DETAIL))).await;

    let out = run_pidash(&fake, &["page", "update", PAGE_ID, "--project", "ENG"], "").await;

    assert_eq!(out.code, Some(EXIT_INVALID), "stderr: {}", out.stderr);
    assert!(out.stderr.contains("nothing to update"));
    assert!(fake.recorded.lock().unwrap().is_empty());
}

#[tokio::test]
async fn page_update_non_uuid_page_id_exits_2_without_a_request() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(PAGE_DETAIL))).await;

    let out = run_pidash(
        &fake,
        &[
            "page",
            "update",
            "conventions",
            "--project",
            "ENG",
            "--title",
            "Y",
        ],
        "",
    )
    .await;

    assert_eq!(out.code, Some(EXIT_INVALID), "stderr: {}", out.stderr);
    assert!(fake.recorded.lock().unwrap().is_empty());
}

// ---- issue create|patch --description-file ------------------------------
//
// Driven through the real binary for the same reason as the page tests:
// `--description-file -`, the clap conflict, and the exit code are only
// observable end to end.

const ISSUE_ID: &str = "00000000-0000-0000-0000-000000000001";
const ISSUE_PROJECT_ID: &str = "00000000-0000-0000-0000-0000000000aa";
const ISSUE_DETAIL: &str = r#"{"id":"00000000-0000-0000-0000-000000000001","project":"00000000-0000-0000-0000-0000000000aa","name":"demo"}"#;
/// What the server answers a work-item POST with: the issue serializer,
/// which carries `sequence_id` and (when the deployment has a web base URL)
/// `url`, but no `identifier`.
const ISSUE_CREATED: &str = r#"{"id":"00000000-0000-0000-0000-000000000001","project":"00000000-0000-0000-0000-0000000000aa","name":"demo","sequence_id":123,"url":"https://app.example/acme/browse/ENG-123"}"#;
const ISSUE_PROJECTS: &str =
    r#"[{"id":"00000000-0000-0000-0000-0000000000aa","identifier":"ENG","name":"Engineering"}]"#;

const ISSUE_PROJECT_DETAIL: &str =
    r#"{"id":"00000000-0000-0000-0000-0000000000aa","identifier":"ENG","name":"Engineering"}"#;

/// A work-item POST answer without `url`, as from a deployment that has no
/// web base URL configured.
const ISSUE_CREATED_NO_URL: &str = r#"{"id":"00000000-0000-0000-0000-000000000001","project":"00000000-0000-0000-0000-0000000000aa","name":"demo","sequence_id":123}"#;

/// Whether `reference` names the fake's one project the way the server
/// resolves a project ref: the identifier in any case, or the UUID in any
/// spelling.
fn names_issue_project(reference: &str) -> bool {
    reference.to_lowercase().replace('-', "") == ISSUE_PROJECT_ID.replace('-', "")
        || reference.eq_ignore_ascii_case("ENG")
}

/// The project ref in a `/api/v1/workspaces/acme/projects/{ref}/...` path.
fn project_ref_of(path: &str) -> &str {
    path.strip_prefix("/api/v1/workspaces/acme/projects/")
        .and_then(|rest| rest.split('/').next())
        .unwrap_or_default()
}

/// A server-like fake for `issue create`: the work-item POST answers
/// `created_body` for the known project and 404s any other ref, and the
/// project detail route answers `detail` (or 404 for an unknown ref).
fn issue_create_fake(created_body: &'static str, detail: CannedResponse) -> Handler {
    Box::new(move |req| {
        if req.method == "GET" && req.path == "/api/v1/workspaces/acme/projects/" {
            return CannedResponse::ok(ISSUE_PROJECTS);
        }
        if !names_issue_project(project_ref_of(&req.path)) {
            return not_found();
        }
        if req.method == "POST" {
            return created(created_body);
        }
        CannedResponse {
            status: detail.status,
            status_text: detail.status_text,
            body: detail.body.clone(),
        }
    })
}

fn forbidden() -> CannedResponse {
    CannedResponse {
        status: 403,
        status_text: "Forbidden",
        body: r#"{"error":"You don't have the required permissions."}"#.into(),
    }
}

fn issue_create_handler() -> Handler {
    issue_create_fake(ISSUE_CREATED, CannedResponse::ok(ISSUE_PROJECT_DETAIL))
}

/// The single work-item POST among the recorded requests.
fn the_create_post(recorded: &[RecordedRequest]) -> RecordedRequest {
    let posts: Vec<_> = recorded.iter().filter(|r| r.method == "POST").collect();
    assert_eq!(posts.len(), 1, "exactly one POST: {recorded:?}");
    posts[0].clone()
}
const LONG_BODY: &str = "# Cold start\n\n- [ ] fixtures\n  - nested\n\n```rust\nfn main() {}\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n";

/// An issue patch makes the by-identifier GET, then the PATCH; both can be
/// answered with the same issue payload.
fn issue_patch_handler() -> Handler {
    Box::new(|_req| CannedResponse::ok(ISSUE_DETAIL))
}

#[tokio::test]
async fn issue_create_description_file_sends_the_file_as_markdown() {
    let fake = start_fake(issue_create_handler()).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("body.md");
    std::fs::write(&path, LONG_BODY).unwrap();

    let out = run_pidash(
        &fake,
        &[
            "issue",
            "create",
            "--project",
            "ENG",
            "--title",
            "X",
            "--description-file",
            path.to_str().unwrap(),
        ],
        "",
    )
    .await;

    assert_eq!(out.code, Some(0), "stderr: {}", out.stderr);
    let recorded = fake.recorded.lock().unwrap();
    let post = the_create_post(&recorded);
    assert_eq!(
        post.path,
        "/api/v1/workspaces/acme/projects/ENG/work-items/"
    );
    assert_eq!(
        body_json(&post),
        serde_json::json!({"name": "X", "description_markdown": LONG_BODY})
    );
}

#[tokio::test]
async fn issue_create_description_file_dash_reads_stdin() {
    let fake = start_fake(issue_create_handler()).await;

    let out = run_pidash(
        &fake,
        &[
            "issue",
            "create",
            "--project",
            "ENG",
            "--title",
            "X",
            "--description-file",
            "-",
        ],
        LONG_BODY,
    )
    .await;

    assert_eq!(out.code, Some(0), "stderr: {}", out.stderr);
    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(
        body_json(&the_create_post(&recorded)),
        serde_json::json!({"name": "X", "description_markdown": LONG_BODY})
    );
}

#[tokio::test]
async fn issue_create_inline_description_is_sent_as_markdown() {
    let fake = start_fake(issue_create_handler()).await;

    let out = run_pidash(
        &fake,
        &[
            "issue",
            "create",
            "--project",
            "ENG",
            "--title",
            "X",
            "--description",
            "## Hi",
        ],
        "",
    )
    .await;

    assert_eq!(out.code, Some(0), "stderr: {}", out.stderr);
    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(
        body_json(&the_create_post(&recorded)),
        serde_json::json!({"name": "X", "description_markdown": "## Hi"})
    );
}

// ---- issue create output (PDASHOSS01-408) -------------------------------
//
// The JSON `issue create` prints is the server payload plus a CLI-built
// `identifier` (`PROJ-123`); `--output id` prints only that identifier, for
// scripts that file follow-ups and need the new key.

#[tokio::test]
async fn issue_create_prints_identifier_sequence_id_and_url() {
    let fake = start_fake(issue_create_handler()).await;

    let out = run_pidash(
        &fake,
        &["issue", "create", "--project", "eng", "--title", "X"],
        "",
    )
    .await;

    assert_eq!(out.code, Some(0), "stderr: {}", out.stderr);
    let printed: serde_json::Value = serde_json::from_str(out.stdout.trim()).unwrap();
    assert_eq!(printed["identifier"], "ENG-123");
    assert_eq!(printed["sequence_id"], 123);
    assert_eq!(printed["url"], "https://app.example/acme/browse/ENG-123");
    assert_eq!(printed["id"], ISSUE_ID);
    assert_eq!(printed["project"], ISSUE_PROJECT_ID);
}

#[tokio::test]
async fn issue_create_output_id_prints_only_the_identifier() {
    let fake = start_fake(issue_create_handler()).await;

    let out = run_pidash(
        &fake,
        &[
            "issue",
            "create",
            "--project",
            "ENG",
            "--title",
            "X",
            "--output",
            "id",
        ],
        "",
    )
    .await;

    assert_eq!(out.code, Some(0), "stderr: {}", out.stderr);
    assert_eq!(out.stdout, "ENG-123\n");
    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(
        body_json(&the_create_post(&recorded)),
        serde_json::json!({"name": "X"})
    );
}

#[tokio::test]
async fn issue_create_accepts_an_uppercase_project_uuid() {
    let fake = start_fake(issue_create_handler()).await;
    let upper = ISSUE_PROJECT_ID.to_uppercase();

    let out = run_pidash(
        &fake,
        &[
            "issue",
            "create",
            "--project",
            &upper,
            "--title",
            "X",
            "--output",
            "id",
        ],
        "",
    )
    .await;

    assert_eq!(out.code, Some(0), "stderr: {}", out.stderr);
    assert_eq!(out.stdout, "ENG-123\n");
}

#[tokio::test]
async fn issue_create_unknown_project_exits_not_found() {
    let fake = start_fake(issue_create_handler()).await;

    let out = run_pidash(
        &fake,
        &["issue", "create", "--project", "NOPE", "--title", "X"],
        "",
    )
    .await;

    assert_eq!(out.code, Some(EXIT_NOT_FOUND), "stderr: {}", out.stderr);
    assert!(out.stdout.is_empty(), "stdout: {}", out.stdout);
}

/// The key comes from the created work item's own `url`, so create needs
/// no project read: a caller the project-detail route refuses (403), but
/// who may create work items, still gets the identifier.
#[tokio::test]
async fn issue_create_does_not_need_project_read_access() {
    let fake = start_fake(issue_create_fake(ISSUE_CREATED, forbidden())).await;

    let out = run_pidash(
        &fake,
        &[
            "issue",
            "create",
            "--project",
            "ENG",
            "--title",
            "X",
            "--output",
            "id",
        ],
        "",
    )
    .await;

    assert_eq!(out.code, Some(0), "stderr: {}", out.stderr);
    assert_eq!(out.stdout, "ENG-123\n");
    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(recorded.len(), 1, "only the POST: {recorded:?}");
}

/// The identifier matches the created item's `url`, never an older
/// snapshot of the project identifier (here the detail route reports a
/// different one, as after a rename).
#[tokio::test]
async fn issue_create_identifier_agrees_with_the_created_url() {
    let renamed =
        r#"{"id":"00000000-0000-0000-0000-0000000000aa","identifier":"OPS","name":"Engineering"}"#;
    let fake = start_fake(issue_create_fake(
        ISSUE_CREATED,
        CannedResponse::ok(renamed),
    ))
    .await;

    let out = run_pidash(
        &fake,
        &[
            "issue",
            "create",
            "--project",
            ISSUE_PROJECT_ID,
            "--title",
            "X",
        ],
        "",
    )
    .await;

    assert_eq!(out.code, Some(0), "stderr: {}", out.stderr);
    let printed: serde_json::Value = serde_json::from_str(out.stdout.trim()).unwrap();
    assert_eq!(printed["identifier"], "ENG-123");
    assert_eq!(printed["url"], "https://app.example/acme/browse/ENG-123");
}

/// Without a `url` (no web base URL configured), create reads the created
/// item's project after the POST, by the UUID the POST returned.
#[tokio::test]
async fn issue_create_without_url_reads_the_project_after_creating() {
    let fake = start_fake(issue_create_fake(
        ISSUE_CREATED_NO_URL,
        CannedResponse::ok(ISSUE_PROJECT_DETAIL),
    ))
    .await;

    let out = run_pidash(
        &fake,
        &["issue", "create", "--project", "eng", "--title", "X"],
        "",
    )
    .await;

    assert_eq!(out.code, Some(0), "stderr: {}", out.stderr);
    let printed: serde_json::Value = serde_json::from_str(out.stdout.trim()).unwrap();
    assert_eq!(printed["identifier"], "ENG-123");
    assert_eq!(printed["sequence_id"], 123);
    assert!(printed.get("url").is_none());
    let recorded = fake.recorded.lock().unwrap();
    let methods: Vec<_> = recorded
        .iter()
        .map(|r| (r.method.as_str(), r.path.as_str()))
        .collect();
    assert_eq!(
        methods,
        vec![
            ("POST", "/api/v1/workspaces/acme/projects/eng/work-items/"),
            (
                "GET",
                "/api/v1/workspaces/acme/projects/00000000-0000-0000-0000-0000000000aa/"
            ),
        ]
    );
}

/// Without a `url` and without project read access the item is still
/// created: the JSON omits `identifier` and exits 0 (the server payload
/// is still printed), while `--output id` cannot print a key, says the
/// item was created, and exits `EXIT_COMMITTED_INCOMPLETE` — not
/// `EXIT_SERVER`, which a 5xx also maps to — so a script can tell a
/// confirmed write from a server failure and stop retrying.
#[tokio::test]
async fn issue_create_without_url_or_project_read_still_reports_the_created_item() {
    let fake = start_fake(issue_create_fake(ISSUE_CREATED_NO_URL, forbidden())).await;
    let out = run_pidash(
        &fake,
        &["issue", "create", "--project", "ENG", "--title", "X"],
        "",
    )
    .await;
    assert_eq!(out.code, Some(0), "stderr: {}", out.stderr);
    let printed: serde_json::Value = serde_json::from_str(out.stdout.trim()).unwrap();
    assert_eq!(printed["id"], ISSUE_ID);
    assert_eq!(printed["sequence_id"], 123);
    assert!(printed.get("identifier").is_none());

    let fake = start_fake(issue_create_fake(ISSUE_CREATED_NO_URL, forbidden())).await;
    let out = run_pidash(
        &fake,
        &[
            "issue",
            "create",
            "--project",
            "ENG",
            "--title",
            "X",
            "--output",
            "id",
        ],
        "",
    )
    .await;
    assert_eq!(
        out.code,
        Some(EXIT_COMMITTED_INCOMPLETE),
        "stderr: {}",
        out.stderr
    );
    assert_ne!(EXIT_COMMITTED_INCOMPLETE, EXIT_SERVER);
    assert!(out.stdout.is_empty(), "stdout: {}", out.stdout);
    assert!(out.stderr.contains(ISSUE_ID), "stderr: {}", out.stderr);
    assert!(out.stderr.contains("was created"), "stderr: {}", out.stderr);
}

/// The other side of the split: a create POST the server answers with a 5xx
/// is not a confirmed write, so `--output id` keeps `EXIT_SERVER` and never
/// the committed-write code.
#[tokio::test]
async fn issue_create_server_error_with_output_id_exits_server_not_committed() {
    let fake = start_fake(Box::new(|req| {
        if req.method == "POST" {
            return CannedResponse {
                status: 500,
                status_text: "Internal Server Error",
                body: r#"{"error":"boom"}"#.into(),
            };
        }
        CannedResponse::ok(ISSUE_PROJECTS)
    }))
    .await;
    let out = run_pidash(
        &fake,
        &[
            "issue",
            "create",
            "--project",
            "ENG",
            "--title",
            "X",
            "--output",
            "id",
        ],
        "",
    )
    .await;
    assert_eq!(out.code, Some(EXIT_SERVER), "stderr: {}", out.stderr);
    assert!(out.stdout.is_empty(), "stdout: {}", out.stdout);
}

#[tokio::test]
async fn issue_patch_description_file_sends_the_file_as_markdown() {
    let fake = start_fake(issue_patch_handler()).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("body.md");
    std::fs::write(&path, LONG_BODY).unwrap();

    let out = run_pidash(
        &fake,
        &[
            "issue",
            "patch",
            "ENG-1",
            "--description-file",
            path.to_str().unwrap(),
        ],
        "",
    )
    .await;

    assert_eq!(out.code, Some(0), "stderr: {}", out.stderr);
    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[1].method, "PATCH");
    assert_eq!(
        recorded[1].path,
        format!("/api/v1/workspaces/acme/projects/{ISSUE_PROJECT_ID}/work-items/{ISSUE_ID}/")
    );
    assert_eq!(
        body_json(&recorded[1]),
        serde_json::json!({"description_markdown": LONG_BODY})
    );
}

const SAME_STATE: &str = "11111111-2222-3333-4444-555555555555";

/// PDASHOSS01-406: `issue patch --state` naming the state the issue is
/// already in prints the advisory `state_unchanged` note from `cmd_patch`.
#[tokio::test]
async fn issue_patch_same_state_prints_state_unchanged_note() {
    let detail = format!(
        r#"{{"id":"{ISSUE_ID}","project":"{ISSUE_PROJECT_ID}","name":"demo","state":"{SAME_STATE}"}}"#
    );
    let fake = start_fake(Box::new(move |_req| CannedResponse::ok(detail.clone()))).await;

    let out = run_pidash(
        &fake,
        &["issue", "patch", "ENG-1", "--state", SAME_STATE],
        "",
    )
    .await;

    assert_eq!(out.code, Some(0), "stderr: {}", out.stderr);
    let printed: serde_json::Value = serde_json::from_str(out.stdout.trim()).unwrap();
    let note = &printed["state_unchanged"];
    assert_eq!(note["dispatch_expected"], serde_json::json!(false));
    assert_eq!(note["state"], serde_json::json!(SAME_STATE));
    assert!(
        note["hint"]
            .as_str()
            .unwrap()
            .contains("pidash issue run-ai ENG-1"),
        "{note}"
    );
    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(
        body_json(&recorded[1]),
        serde_json::json!({"state": SAME_STATE})
    );
}

/// A `--state` that differs from the issue's current state prints no note.
#[tokio::test]
async fn issue_patch_real_state_change_prints_no_note() {
    let detail = format!(
        r#"{{"id":"{ISSUE_ID}","project":"{ISSUE_PROJECT_ID}","name":"demo","state":"aaaaaaaa-2222-3333-4444-555555555555"}}"#
    );
    let fake = start_fake(Box::new(move |_req| CannedResponse::ok(detail.clone()))).await;

    let out = run_pidash(
        &fake,
        &["issue", "patch", "ENG-1", "--state", SAME_STATE],
        "",
    )
    .await;

    assert_eq!(out.code, Some(0), "stderr: {}", out.stderr);
    let printed: serde_json::Value = serde_json::from_str(out.stdout.trim()).unwrap();
    assert!(printed.get("state_unchanged").is_none(), "{printed}");
}

#[tokio::test]
async fn issue_patch_description_file_dash_reads_stdin() {
    let fake = start_fake(issue_patch_handler()).await;

    let out = run_pidash(
        &fake,
        &["issue", "patch", "ENG-1", "--description-file", "-"],
        "- [x] piped\n",
    )
    .await;

    assert_eq!(out.code, Some(0), "stderr: {}", out.stderr);
    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(
        body_json(&recorded[1]),
        serde_json::json!({"description_markdown": "- [x] piped\n"})
    );
}

#[tokio::test]
async fn issue_description_and_description_file_conflict_at_the_cli() {
    for args in [
        &[
            "issue",
            "create",
            "--project",
            "ENG",
            "--title",
            "X",
            "--description",
            "x",
            "--description-file",
            "-",
        ][..],
        &[
            "issue",
            "patch",
            "ENG-1",
            "--description",
            "x",
            "--description-file",
            "-",
        ][..],
    ] {
        let fake = start_fake(Box::new(|_req| created(ISSUE_DETAIL))).await;
        let out = run_pidash(&fake, args, "body").await;

        assert_ne!(out.code, Some(0), "{args:?}");
        assert!(
            out.stderr.contains("cannot be used with"),
            "stderr: {}",
            out.stderr
        );
        assert!(fake.recorded.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn issue_empty_description_file_or_stdin_exits_2_without_a_request() {
    let dir = tempfile::tempdir().unwrap();
    let empty = dir.path().join("empty.md");
    std::fs::write(&empty, "\n  \n").unwrap();
    let empty = empty.to_str().unwrap().to_string();

    for (args, stdin) in [
        (
            vec![
                "issue",
                "create",
                "--project",
                "ENG",
                "--title",
                "X",
                "--description-file",
                "-",
            ],
            "",
        ),
        (
            vec![
                "issue",
                "create",
                "--project",
                "ENG",
                "--title",
                "X",
                "--description-file",
                &empty,
            ],
            "",
        ),
        (
            vec!["issue", "patch", "ENG-1", "--description-file", "-"],
            "   \n",
        ),
        (
            vec!["issue", "patch", "ENG-1", "--description-file", &empty],
            "",
        ),
    ] {
        let fake = start_fake(issue_patch_handler()).await;
        let out = run_pidash(&fake, &args, stdin).await;

        assert_eq!(
            out.code,
            Some(EXIT_INVALID),
            "{args:?} stderr: {}",
            out.stderr
        );
        assert!(out.stderr.contains("is empty"), "stderr: {}", out.stderr);
        assert!(fake.recorded.lock().unwrap().is_empty(), "{args:?}");
    }
}

// --- labels --------------------------------------------------------------

const PROJECT: &str = "00000000-0000-0000-0000-0000000000aa";
const ENG_LABELS: &str =
    "/api/v1/workspaces/acme/projects/00000000-0000-0000-0000-0000000000aa/labels/";

/// A project label list, as the paginated endpoint returns it.
fn labels_page() -> String {
    r#"{"count":2,"next_cursor":null,"prev_cursor":null,"results":[
         {"id":"00000000-0000-0000-0000-00000000b001","name":"bug"},
         {"id":"00000000-0000-0000-0000-00000000b002","name":"Frontend"}]}"#
        .to_string()
}

#[tokio::test]
async fn label_names_resolve_against_the_project_label_list() {
    // `--label bug,Frontend` costs exactly one list fetch, and matching is
    // case-insensitive — the same contract `--state` already has.
    let fake = start_fake(Box::new(|req| {
        assert_eq!(req.method, "GET");
        assert!(
            req.path.starts_with(ENG_LABELS),
            "unexpected path: {}",
            req.path
        );
        CannedResponse::ok(labels_page())
    }))
    .await;
    let client = client(&fake);
    let ids = pidash::cli::resolve::resolve_label_refs(&client, PROJECT, "bug, frontend")
        .await
        .expect("resolve labels");
    assert_eq!(
        ids,
        vec![
            "00000000-0000-0000-0000-00000000b001".to_string(),
            "00000000-0000-0000-0000-00000000b002".to_string(),
        ]
    );
    assert_eq!(
        fake.recorded.lock().unwrap().len(),
        1,
        "resolving several names must not cost one request each",
    );
}

#[tokio::test]
async fn label_uuids_skip_the_list_fetch_entirely() {
    let fake = start_fake(Box::new(|_req| {
        panic!("a UUID-only --label must not hit the labels endpoint")
    }))
    .await;
    let client = client(&fake);
    let ids = pidash::cli::resolve::resolve_label_refs(
        &client,
        PROJECT,
        "00000000-0000-0000-0000-00000000b001",
    )
    .await
    .expect("resolve labels");
    assert_eq!(
        ids,
        vec!["00000000-0000-0000-0000-00000000b001".to_string()]
    );
    assert!(fake.recorded.lock().unwrap().is_empty());
}

#[tokio::test]
async fn unknown_label_name_is_not_found_and_lists_the_alternatives() {
    let fake = start_fake(Box::new(|_req| CannedResponse::ok(labels_page()))).await;
    let client = client(&fake);
    let err = pidash::cli::resolve::resolve_label_refs(&client, PROJECT, "chore")
        .await
        .expect_err("unknown label");
    assert_eq!(err.exit_code, EXIT_NOT_FOUND);
    assert_eq!(err.detail.as_deref(), Some("available: bug, Frontend"));
}

#[tokio::test]
async fn fetch_project_labels_walks_every_page() {
    // A project with more labels than one page must still resolve a name that
    // lives on the second page.
    let fake = start_fake(Box::new(|req| {
        if req.path.contains("cursor=p2") {
            CannedResponse::ok(
                r#"{"count":2,"next_cursor":null,"results":[
                     {"id":"l-2","name":"frontend"}]}"#,
            )
        } else {
            CannedResponse::ok(
                r#"{"count":2,"next_cursor":"p2","results":[
                     {"id":"l-1","name":"bug"}]}"#,
            )
        }
    }))
    .await;
    let client = client(&fake);
    let labels = pidash::cli::resolve::fetch_project_labels(&client, PROJECT)
        .await
        .expect("fetch labels");
    let names: Vec<&str> = labels.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, vec!["bug", "frontend"]);
    assert_eq!(fake.recorded.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn fetch_project_labels_stops_when_server_reports_no_next_page() {
    // PDASHOSS01-219. The Django paginator always emits a *fresh* next_cursor
    // (`1000:1:0`, `1000:2:0`, …) even past the last page, and signals the
    // end with `next_page_results: false`. Keying on the cursor alone looped
    // forever over empty pages; the CLI must stop after the first page here.
    let fake = start_fake(Box::new(|req| {
        let page: u32 = req
            .path
            .split("cursor=1000:")
            .nth(1)
            .and_then(|rest| rest.split(':').next())
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
        if page == 0 {
            CannedResponse::ok(
                r#"{"count":2,"next_cursor":"1000:1:0","next_page_results":false,"results":[
                     {"id":"l-1","name":"bug"},{"id":"l-2","name":"frontend"}]}"#,
            )
        } else {
            CannedResponse::ok(format!(
                r#"{{"count":0,"next_cursor":"1000:{}:0","next_page_results":false,"results":[]}}"#,
                page + 1
            ))
        }
    }))
    .await;
    let client = client(&fake);
    let labels = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        pidash::cli::resolve::fetch_project_labels(&client, PROJECT),
    )
    .await
    .expect("fetch_project_labels must terminate")
    .expect("fetch labels");
    let names: Vec<&str> = labels.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, vec!["bug", "frontend"]);
    assert_eq!(fake.recorded.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn fetch_project_labels_follows_next_page_results_true_across_pages() {
    // The real server envelope on a multi-page list: `next_page_results` is
    // true while more rows exist and false on the last page, where a fresh
    // cursor is still handed out. Page 2 must be fetched, page 3 must not.
    let fake = start_fake(Box::new(|req| {
        if req.path.contains("cursor=1000:1:0") {
            CannedResponse::ok(
                r#"{"count":1,"next_cursor":"1000:2:0","next_page_results":false,"results":[
                     {"id":"l-2","name":"frontend"}]}"#,
            )
        } else if req.path.contains("cursor=") {
            CannedResponse::ok(
                r#"{"count":0,"next_cursor":"1000:3:0","next_page_results":false,"results":[]}"#,
            )
        } else {
            CannedResponse::ok(
                r#"{"count":1,"next_cursor":"1000:1:0","next_page_results":true,"results":[
                     {"id":"l-1","name":"bug"}]}"#,
            )
        }
    }))
    .await;
    let client = client(&fake);
    let labels = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        pidash::cli::resolve::fetch_project_labels(&client, PROJECT),
    )
    .await
    .expect("fetch_project_labels must terminate")
    .expect("fetch labels");
    let names: Vec<&str> = labels.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, vec!["bug", "frontend"]);
    assert_eq!(fake.recorded.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn fetch_project_labels_stops_on_an_empty_page() {
    // Defence in depth for servers that omit `next_page_results`: an empty
    // page can never be followed by a non-empty one, so stop there.
    let fake = start_fake(Box::new(|req| {
        if req.path.contains("cursor=") {
            CannedResponse::ok(r#"{"count":0,"next_cursor":"again","results":[]}"#)
        } else {
            CannedResponse::ok(
                r#"{"count":1,"next_cursor":"p2","results":[{"id":"l-1","name":"bug"}]}"#,
            )
        }
    }))
    .await;
    let client = client(&fake);
    let labels = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        pidash::cli::resolve::fetch_project_labels(&client, PROJECT),
    )
    .await
    .expect("fetch_project_labels must terminate")
    .expect("fetch labels");
    assert_eq!(labels.len(), 1);
    assert_eq!(fake.recorded.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn label_create_posts_to_the_project_label_endpoint() {
    let fake = start_fake(Box::new(|req| {
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, ENG_LABELS);
        let body: serde_json::Value = serde_json::from_str(&req.body).expect("json body");
        assert_eq!(body, serde_json::json!({"name": "bug", "color": "#ff5630"}),);
        CannedResponse::ok(r#"{"id":"l-1","name":"bug"}"#)
    }))
    .await;
    let client = client(&fake);
    let args = pidash::cli::label::CreateArgs {
        project: pidash::cli::label::ProjectArg { project: None },
        name: "  bug  ".into(),
        color: Some("#ff5630".into()),
        description: None,
        parent: None,
    };
    pidash::cli::label::cmd_create(&client, PROJECT, args)
        .await
        .expect("create label");
    assert_eq!(
        fake.recorded.lock().unwrap()[0].api_key.as_deref(),
        Some("test-token")
    );
}

#[tokio::test]
async fn label_delete_resolves_the_name_then_deletes_by_uuid() {
    // The REST route is UUID-keyed, so a name costs one list fetch first.
    let fake = start_fake(Box::new(|req| {
        if req.method == "GET" {
            return CannedResponse::ok(labels_page());
        }
        assert_eq!(req.method, "DELETE");
        assert_eq!(
            req.path,
            format!("{ENG_LABELS}00000000-0000-0000-0000-00000000b001/"),
        );
        CannedResponse {
            status: 204,
            status_text: "No Content",
            body: String::new(),
        }
    }))
    .await;
    let client = client(&fake);
    let args = pidash::cli::label::DeleteArgs {
        label: "BUG".into(),
        project: pidash::cli::label::ProjectArg { project: None },
    };
    pidash::cli::label::cmd_delete(&client, PROJECT, args)
        .await
        .expect("delete label");
    let recorded = fake.recorded.lock().unwrap();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[1].method, "DELETE");
}

#[tokio::test]
async fn issue_patch_add_label_merges_with_the_issues_current_labels() {
    // `--add-label` is relative, but the API replaces the whole set — so the
    // PATCH must carry the existing labels plus the new one, taken from the
    // by-identifier GET the patch already makes.
    let fake = start_fake(Box::new(|req| {
        if req.method == "GET" && req.path.ends_with("/work-items/ENG-7/") {
            return CannedResponse::ok(
                r#"{"id":"00000000-0000-0000-0000-000000000007",
                    "project":"00000000-0000-0000-0000-0000000000aa",
                    "name":"handler",
                    "labels":["00000000-0000-0000-0000-00000000b002"]}"#,
            );
        }
        if req.method == "GET" {
            return CannedResponse::ok(labels_page());
        }
        assert_eq!(req.method, "PATCH");
        let body: serde_json::Value = serde_json::from_str(&req.body).expect("json body");
        assert_eq!(
            body["labels"],
            serde_json::json!([
                "00000000-0000-0000-0000-00000000b002",
                "00000000-0000-0000-0000-00000000b001",
            ]),
            "existing labels must survive an --add-label",
        );
        CannedResponse::ok(r#"{"id":"00000000-0000-0000-0000-000000000007"}"#)
    }))
    .await;
    let client = client(&fake);
    pidash::cli::issue::cmd_patch(
        &client,
        pidash::cli::issue::PatchArgs {
            identifier: "ENG-7".into(),
            state: None,
            title: None,
            description: Default::default(),
            priority: None,
            parent: None,
            clear_parent: false,
            label: None,
            add_label: vec!["bug".into()],
            remove_label: vec![],
            clear_labels: false,
            git_work_branch: None,
            runner: None,
            clear_runner: false,
            pod: None,
            work_type: None,
            clear_work_type: false,
            assignee: vec![],
            clear_assignees: false,
        },
    )
    .await
    .expect("patch");
}

#[tokio::test]
async fn issue_patch_clear_labels_sends_an_empty_array() {
    let fake = start_fake(Box::new(|req| {
        if req.method == "GET" {
            return CannedResponse::ok(
                r#"{"id":"00000000-0000-0000-0000-000000000007",
                    "project":"00000000-0000-0000-0000-0000000000aa",
                    "labels":["l-1"]}"#,
            );
        }
        let body: serde_json::Value = serde_json::from_str(&req.body).expect("json body");
        assert_eq!(body["labels"], serde_json::json!([]));
        CannedResponse::ok(r#"{"id":"00000000-0000-0000-0000-000000000007"}"#)
    }))
    .await;
    let client = client(&fake);
    pidash::cli::issue::cmd_patch(
        &client,
        pidash::cli::issue::PatchArgs {
            identifier: "ENG-7".into(),
            state: None,
            title: None,
            description: Default::default(),
            priority: None,
            parent: None,
            clear_parent: false,
            label: None,
            add_label: vec![],
            remove_label: vec![],
            clear_labels: true,
            git_work_branch: None,
            runner: None,
            clear_runner: false,
            pod: None,
            work_type: None,
            clear_work_type: false,
            assignee: vec![],
            clear_assignees: false,
        },
    )
    .await
    .expect("patch");
}

#[tokio::test]
async fn issue_patch_add_and_remove_share_one_label_lookup() {
    // Both flags resolve against a single label-list fetch: one GET for the
    // issue, one GET for the labels, one PATCH.
    let fake = start_fake(Box::new(|req| {
        if req.method == "GET" && req.path.ends_with("/work-items/ENG-7/") {
            return CannedResponse::ok(
                r#"{"id":"00000000-0000-0000-0000-000000000007",
                    "project":"00000000-0000-0000-0000-0000000000aa",
                    "labels":["00000000-0000-0000-0000-00000000b002"]}"#,
            );
        }
        if req.method == "GET" {
            return CannedResponse::ok(labels_page());
        }
        let body: serde_json::Value = serde_json::from_str(&req.body).expect("json body");
        assert_eq!(
            body["labels"],
            serde_json::json!(["00000000-0000-0000-0000-00000000b001"]),
            "remove must drop the old label and add must append the new one",
        );
        CannedResponse::ok(r#"{"id":"00000000-0000-0000-0000-000000000007"}"#)
    }))
    .await;
    let client = client(&fake);
    pidash::cli::issue::cmd_patch(
        &client,
        pidash::cli::issue::PatchArgs {
            identifier: "ENG-7".into(),
            state: None,
            title: None,
            description: Default::default(),
            priority: None,
            parent: None,
            clear_parent: false,
            label: None,
            add_label: vec!["bug".into()],
            remove_label: vec!["Frontend".into()],
            clear_labels: false,
            git_work_branch: None,
            runner: None,
            clear_runner: false,
            pod: None,
            work_type: None,
            clear_work_type: false,
            assignee: vec![],
            clear_assignees: false,
        },
    )
    .await
    .expect("patch");
    let recorded = fake.recorded.lock().unwrap();
    let label_gets = recorded
        .iter()
        .filter(|r| r.method == "GET" && r.path.contains("/labels/"))
        .count();
    assert_eq!(label_gets, 1, "add + remove must share one label lookup");
    assert_eq!(recorded.len(), 3, "expected issue GET, labels GET, PATCH");
}

// ---- `pidash issue busy` (PDASHOSS01-407) ----

const BUSY_RUN: &str = "c5752d81-5007-42f7-b633-863dc50dbc05";

/// An issue-detail body. `None` renders `"active_run":null` (an idle issue
/// on a server that reports the block).
fn busy_issue_body(active_run: Option<&str>, git_work_branch: &str) -> String {
    let run = format!(r#","active_run":{}"#, active_run.unwrap_or("null"));
    format!(
        r#"{{"id":"00000000-0000-0000-0000-000000000007","project":"00000000-0000-0000-0000-0000000000aa","name":"handler","git_work_branch":"{git_work_branch}"{run}}}"#
    )
}

fn running_block(branch: Option<&str>) -> String {
    let branch = match branch {
        Some(b) => format!(r#""{b}""#),
        None => "null".to_string(),
    };
    format!(
        r#"{{"id":"{BUSY_RUN}","status":"running","runner_id":"b71fe111-2222-3333-4444-555566667777","created_at":"2026-11-27T14:34:17+00:00","assigned_at":"2026-11-27T14:34:18+00:00","started_at":"2026-11-27T14:34:20+00:00","age_seconds":60,"runner_last_heartbeat_at":"2026-11-27T14:35:10+00:00","branch":{branch}}}"#
    )
}

#[tokio::test]
async fn issue_busy_reports_the_owning_run_and_its_branch() {
    let body = busy_issue_body(Some(&running_block(Some("pi-dash/eng-7"))), "pi-dash/eng-7");
    let fake = start_fake(Box::new(move |req| {
        assert_eq!(req.method, "GET");
        assert_eq!(req.path, "/api/v1/workspaces/acme/work-items/ENG-7/");
        CannedResponse::ok(body.clone())
    }))
    .await;
    let out = pidash::cli::issue::issue_busy(&client(&fake), "ENG-7")
        .await
        .expect("issue busy");
    assert_eq!(out["issue"], "ENG-7");
    assert_eq!(out["busy"], serde_json::json!(true));
    assert_eq!(out["owned_by_caller"], serde_json::json!(false));
    assert_eq!(out["branch"], "pi-dash/eng-7");
    assert_eq!(out["active_run"]["id"], BUSY_RUN);
    assert_eq!(out["active_run"]["status"], "running");
    assert_eq!(
        out["active_run"]["runner_last_heartbeat_at"],
        "2026-11-27T14:35:10+00:00"
    );
    let advice = out["advice"].as_str().unwrap();
    assert!(advice.contains(BUSY_RUN), "{advice}");
    assert!(advice.contains("pi-dash/eng-7"), "{advice}");
    assert!(advice.contains("comment on ENG-7"), "{advice}");
    // Read-only: one GET, no write.
    assert_eq!(fake.recorded.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn issue_busy_is_not_busy_for_the_run_that_owns_the_issue() {
    let body = busy_issue_body(Some(&running_block(Some("pi-dash/eng-7"))), "pi-dash/eng-7");
    let fake = start_fake(Box::new(move |_req| CannedResponse::ok(body.clone()))).await;
    let out = pidash::cli::issue::issue_busy(&client_for_run(&fake, BUSY_RUN), "ENG-7")
        .await
        .expect("issue busy");
    assert_eq!(out["busy"], serde_json::json!(false));
    assert_eq!(out["owned_by_caller"], serde_json::json!(true));
    assert_eq!(out["branch"], "pi-dash/eng-7");
}

#[tokio::test]
async fn issue_busy_is_busy_for_a_different_run() {
    let body = busy_issue_body(Some(&running_block(None)), "");
    let fake = start_fake(Box::new(move |_req| CannedResponse::ok(body.clone()))).await;
    let out = pidash::cli::issue::issue_busy(
        &client_for_run(&fake, "11111111-2222-3333-4444-555555555555"),
        "ENG-7",
    )
    .await
    .expect("issue busy");
    assert_eq!(out["busy"], serde_json::json!(true));
    assert_eq!(out["owned_by_caller"], serde_json::json!(false));
    // No branch recorded anywhere yet.
    assert_eq!(out["branch"], serde_json::Value::Null);
}

#[tokio::test]
async fn issue_busy_falls_back_to_the_issue_branch_on_an_older_server() {
    // A server whose `active_run` block has no `branch` key: the issue's
    // `git_work_branch` names the branch.
    let block = running_block(None).replace(r#","branch":null"#, "");
    let body = busy_issue_body(Some(&block), "feat/pinned");
    let fake = start_fake(Box::new(move |_req| CannedResponse::ok(body.clone()))).await;
    let out = pidash::cli::issue::issue_busy(&client(&fake), "ENG-7")
        .await
        .expect("issue busy");
    assert_eq!(out["busy"], serde_json::json!(true));
    assert_eq!(out["branch"], "feat/pinned");
}

#[tokio::test]
async fn issue_busy_is_free_without_an_active_run() {
    let body = busy_issue_body(None, "pi-dash/eng-7");
    let fake = start_fake(Box::new(move |_req| CannedResponse::ok(body.clone()))).await;
    let out = pidash::cli::issue::issue_busy(&client(&fake), "ENG-7")
        .await
        .expect("issue busy");
    assert_eq!(out["busy"], serde_json::json!(false));
    assert_eq!(out["owned_by_caller"], serde_json::json!(false));
    assert_eq!(out["active_run"], serde_json::Value::Null);
    assert_eq!(out["branch"], "pi-dash/eng-7");
}

#[tokio::test]
async fn issue_busy_refuses_to_call_the_branch_free_without_an_active_run_key() {
    // A server that predates the block (or a payload narrowed by
    // `?fields=`) omits `active_run` even while a run is active: the CLI
    // cannot tell that from an idle issue, so it must not say "free".
    let body = busy_issue_body(None, "pi-dash/eng-7").replace(r#","active_run":null"#, "");
    assert!(!body.contains("active_run"));
    let fake = start_fake(Box::new(move |_req| CannedResponse::ok(body.clone()))).await;
    let err = pidash::cli::issue::issue_busy(&client(&fake), "ENG-7")
        .await
        .expect_err("ownership cannot be verified");
    assert_eq!(err.exit_code, EXIT_SERVER);
    assert!(err.message.contains("cannot verify"), "{}", err.message);
    assert!(err.message.contains("active_run"), "{}", err.message);
}

#[tokio::test]
async fn issue_busy_rejects_a_malformed_active_run() {
    // Only an explicit `null` means idle. Any other non-object value is a
    // malformed answer: the CLI must not turn it into "the branch is free".
    for bad in ["true", "\"running\"", "[]", "0"] {
        let body = busy_issue_body(None, "pi-dash/eng-7")
            .replace(r#""active_run":null"#, &format!(r#""active_run":{bad}"#));
        assert!(body.contains(&format!(r#""active_run":{bad}"#)), "{body}");
        let fake = start_fake(Box::new(move |_req| CannedResponse::ok(body.clone()))).await;
        let err = pidash::cli::issue::issue_busy(&client(&fake), "ENG-7")
            .await
            .expect_err("a malformed block cannot prove the branch is free");
        assert_eq!(err.exit_code, EXIT_SERVER, "{bad}");
        assert!(
            err.message.contains("cannot verify"),
            "{bad}: {}",
            err.message
        );
    }
}

#[tokio::test]
async fn issue_busy_treats_an_active_run_without_an_id_as_busy() {
    // Fail closed: a non-null block means some run holds the slot, even if
    // its id is missing or blank, so the branch is never called free.
    for id in [r#""id":"","#, ""] {
        let block =
            running_block(Some("pi-dash/eng-7")).replace(&format!(r#""id":"{BUSY_RUN}","#), id);
        assert!(!block.contains(BUSY_RUN));
        let body = busy_issue_body(Some(&block), "pi-dash/eng-7");
        let fake = start_fake(Box::new(move |_req| CannedResponse::ok(body.clone()))).await;
        let out = pidash::cli::issue::issue_busy(&client_for_run(&fake, BUSY_RUN), "ENG-7")
            .await
            .expect("issue busy");
        assert_eq!(out["busy"], serde_json::json!(true), "{out}");
        assert_eq!(out["owned_by_caller"], serde_json::json!(false), "{out}");
        let advice = out["advice"].as_str().unwrap();
        assert!(advice.contains("do not push"), "{advice}");
    }
}

#[tokio::test]
async fn issue_busy_keeps_an_explicit_null_run_branch() {
    // The server sent `active_run.branch: null` (it knows no branch for the
    // run). The top-level `git_work_branch` may be a stale replica read, so
    // the CLI must not name it as the run's branch.
    let body = busy_issue_body(Some(&running_block(None)), "pi-dash/stale");
    let fake = start_fake(Box::new(move |_req| CannedResponse::ok(body.clone()))).await;
    let out = pidash::cli::issue::issue_busy(&client(&fake), "ENG-7")
        .await
        .expect("issue busy");
    assert_eq!(out["busy"], serde_json::json!(true));
    assert_eq!(out["branch"], serde_json::Value::Null, "{out}");
}

// ---- `state list` project forms (PDASHOSS01-403) ----

const STATES_BODY: &str = r#"{"count":2,"results":[{"id":"s1","name":"Todo","group":"unstarted"},{"id":"s2","name":"Done","group":"completed"}]}"#;
const PROJECT_UUID: &str = "e509f5c9-c6fd-4b1a-a89c-8cb863610500";

/// Fake that serves states for project `ENG` (and its UUID) and 404s
/// everything else, like the server does for an unknown project.
fn states_fake_handler() -> Handler {
    Box::new(|req| {
        let known = [
            "/api/v1/workspaces/acme/projects/ENG/states/".to_string(),
            format!("/api/v1/workspaces/acme/projects/{PROJECT_UUID}/states/"),
        ];
        if known.contains(&req.path) {
            CannedResponse::ok(STATES_BODY)
        } else if req.path == "/api/v1/workspaces/acme/work-items/ENG-7/" {
            CannedResponse::ok(format!(r#"{{"id":"i7","project":"{PROJECT_UUID}"}}"#))
        } else {
            CannedResponse {
                status: 404,
                status_text: "Not Found",
                body: r#"{"error":"Project not found"}"#.into(),
            }
        }
    })
}

async fn state_list(
    positional: Option<&str>,
    project: Option<&str>,
) -> (
    Result<serde_json::Value, pidash::api_client::CliError>,
    Vec<String>,
) {
    let fake = start_fake(states_fake_handler()).await;
    let client = client(&fake);
    let resp = pidash::cli::state::list_states(&client, positional, project, None, None).await;
    let paths = fake
        .recorded
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.path.clone())
        .collect();
    (resp, paths)
}

#[tokio::test]
async fn state_list_positional_project_slug_lists_project_states() {
    let (resp, paths) = state_list(Some("ENG"), None).await;
    let resp = resp.expect("slug positional succeeds");
    assert_eq!(resp["results"][0]["name"], "Todo");
    assert_eq!(paths, vec!["/api/v1/workspaces/acme/projects/ENG/states/"]);
}

#[tokio::test]
async fn state_list_positional_project_uuid_lists_project_states() {
    let (resp, paths) = state_list(Some(PROJECT_UUID), None).await;
    assert_eq!(resp.expect("uuid positional succeeds")["count"], 2);
    assert_eq!(
        paths,
        vec![format!(
            "/api/v1/workspaces/acme/projects/{PROJECT_UUID}/states/"
        )]
    );
}

#[tokio::test]
async fn state_list_project_flag_slug_lists_project_states() {
    let (resp, paths) = state_list(None, Some("ENG")).await;
    assert_eq!(resp.expect("--project succeeds")["count"], 2);
    assert_eq!(paths, vec!["/api/v1/workspaces/acme/projects/ENG/states/"]);
}

#[tokio::test]
async fn state_list_positional_issue_identifier_still_resolves_its_project() {
    let (resp, paths) = state_list(Some("ENG-7"), None).await;
    assert_eq!(resp.expect("issue positional succeeds")["count"], 2);
    assert_eq!(
        paths,
        vec![
            "/api/v1/workspaces/acme/work-items/ENG-7/".to_string(),
            format!("/api/v1/workspaces/acme/projects/{PROJECT_UUID}/states/"),
        ]
    );
}

#[tokio::test]
async fn state_list_unknown_project_names_the_project() {
    for (positional, flag) in [(Some("NOPE"), None), (None, Some("NOPE"))] {
        let (resp, _) = state_list(positional, flag).await;
        let err = resp.expect_err("unknown project fails");
        assert_eq!(err.exit_code, EXIT_NOT_FOUND);
        assert_eq!(err.message, "project 'NOPE' not found");
    }
}

/// A project target is one URL path segment (PDASHOSS01-409): a path,
/// query or fragment delimiter in it must not reach another endpoint. The
/// fake answers project detail with metadata, so an unencoded target such
/// as `ENG/?` would "succeed" with the wrong document.
#[tokio::test]
async fn state_list_project_target_stays_one_path_segment() {
    for (target, encoded) in [
        ("ENG/?", "ENG%2F%3F"),
        ("ENG/#", "ENG%2F%23"),
        ("ENG?x=1", "ENG%3Fx%3D1"),
        ("ENG/../OPS", "ENG%2F..%2FOPS"),
        ("ENG%2F", "ENG%252F"),
    ] {
        for (positional, flag) in [(Some(target), None), (None, Some(target))] {
            let fake = start_fake(Box::new(|req| {
                if req.path == "/api/v1/workspaces/acme/projects/ENG/" {
                    CannedResponse::ok(r#"{"id":"p1","identifier":"ENG"}"#)
                } else {
                    states_fake_handler()(req)
                }
            }))
            .await;
            let client = client(&fake);
            let resp = pidash::cli::state::list_states(&client, positional, flag, None, None).await;
            let paths: Vec<String> = fake
                .recorded
                .lock()
                .unwrap()
                .iter()
                .map(|r| r.path.clone())
                .collect();
            assert_eq!(
                paths,
                vec![format!(
                    "/api/v1/workspaces/acme/projects/{encoded}/states/"
                )],
                "target {target:?}"
            );
            let err = resp.expect_err("a delimiter-bearing target is not a known project");
            assert_eq!(err.exit_code, EXIT_NOT_FOUND);
            assert_eq!(err.message, format!("project '{target}' not found"));
        }
    }
}

/// `.` and `..` are dot segments: URL normalization removes them even
/// when percent-encoded, so they are rejected before any request.
#[tokio::test]
async fn state_list_rejects_dot_segment_project_targets() {
    for target in [".", ".."] {
        for (positional, flag) in [(Some(target), None), (None, Some(target))] {
            let (resp, paths) = state_list(positional, flag).await;
            let err = resp.expect_err("dot segment target fails");
            assert_eq!(err.exit_code, EXIT_INVALID, "target {target:?}");
            assert!(paths.is_empty(), "no request for {target:?}: {paths:?}");
        }
    }
}

const MISSING_UUID: &str = "00000000-0000-4000-8000-000000000000";
const MISSING_UUID_COMPACT: &str = "00000000000040008000000000000000";
const SECRET_UUID: &str = "22222222-2222-4222-8222-222222222222";
const DENIED_UUID: &str = "11111111-1111-4111-8111-111111111111";

/// Like the real servers: the states route checks project membership
/// before existence, so any UUID the caller is not a member of gets 403.
/// Project detail hides secret projects from non-members, so it answers
/// 404 for both a missing project and a secret one the caller has not
/// joined; only a visible project (`DENIED_UUID`) answers 200.
fn states_forbidden_handler() -> Handler {
    Box::new(|req| {
        let forbidden = CannedResponse {
            status: 403,
            status_text: "Forbidden",
            body: r#"{"detail":"You do not have permission to perform this action."}"#.into(),
        };
        let hidden = [MISSING_UUID, MISSING_UUID_COMPACT, SECRET_UUID]
            .map(|id| format!("/api/v1/workspaces/acme/projects/{id}/"));
        if hidden.contains(&req.path) {
            CannedResponse {
                status: 404,
                status_text: "Not Found",
                body: r#"{"error":"Project not found"}"#.into(),
            }
        } else if req.path == format!("/api/v1/workspaces/acme/projects/{DENIED_UUID}/") {
            CannedResponse::ok(format!(r#"{{"id":"{DENIED_UUID}","identifier":"ENG"}}"#))
        } else {
            forbidden
        }
    })
}

async fn state_list_forbidden(
    positional: Option<&str>,
    project: Option<&str>,
) -> (
    Result<serde_json::Value, pidash::api_client::CliError>,
    Vec<String>,
) {
    let fake = start_fake(states_forbidden_handler()).await;
    let client = client(&fake);
    let resp = pidash::cli::state::list_states(&client, positional, project, None, None).await;
    let paths = fake
        .recorded
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.path.clone())
        .collect();
    (resp, paths)
}

/// States 403 + detail 404 cannot tell a missing project from a secret
/// one the caller has not joined, so the error names the project but
/// stays a permission error (exit 3, HTTP 403), never "not found".
fn assert_hidden_project_error(
    resp: Result<serde_json::Value, pidash::api_client::CliError>,
    name: &str,
) {
    let err = resp.expect_err("hidden or missing uuid fails");
    assert_eq!(err.exit_code, EXIT_AUTH);
    assert_eq!(err.status, Some(403));
    assert_eq!(
        err.message,
        format!("project '{name}' not found or not accessible")
    );
}

#[tokio::test]
async fn state_list_unknown_project_uuid_names_the_project() {
    for (positional, flag) in [(Some(MISSING_UUID), None), (None, Some(MISSING_UUID))] {
        let (resp, paths) = state_list_forbidden(positional, flag).await;
        assert_hidden_project_error(resp, MISSING_UUID);
        assert_eq!(
            paths,
            vec![
                format!("/api/v1/workspaces/acme/projects/{MISSING_UUID}/states/"),
                format!("/api/v1/workspaces/acme/projects/{MISSING_UUID}/"),
            ]
        );
    }
}

#[tokio::test]
async fn state_list_secret_project_uuid_is_not_reported_as_missing() {
    for (positional, flag) in [(Some(SECRET_UUID), None), (None, Some(SECRET_UUID))] {
        let (resp, _) = state_list_forbidden(positional, flag).await;
        assert_hidden_project_error(resp, SECRET_UUID);
    }
}

#[tokio::test]
async fn state_list_compact_project_uuid_takes_the_uuid_error_path() {
    for (positional, flag) in [
        (Some(MISSING_UUID_COMPACT), None),
        (None, Some(MISSING_UUID_COMPACT)),
    ] {
        let (resp, paths) = state_list_forbidden(positional, flag).await;
        assert_hidden_project_error(resp, MISSING_UUID_COMPACT);
        assert_eq!(
            paths,
            vec![
                format!("/api/v1/workspaces/acme/projects/{MISSING_UUID_COMPACT}/states/"),
                format!("/api/v1/workspaces/acme/projects/{MISSING_UUID_COMPACT}/"),
            ]
        );
    }
}

#[tokio::test]
async fn state_list_denied_project_uuid_keeps_the_permission_error() {
    let (resp, _) = state_list_forbidden(Some(DENIED_UUID), None).await;
    let err = resp.expect_err("denied uuid fails");
    assert_eq!(err.exit_code, EXIT_AUTH);
    assert_eq!(err.status, Some(403));
    assert_eq!(
        err.message,
        "HTTP 403 Forbidden: permission denied: You do not have permission to perform this action."
    );
}

#[tokio::test]
async fn state_list_denied_project_slug_does_not_probe_project_detail() {
    let (resp, paths) = state_list_forbidden(Some("ENG"), None).await;
    assert_eq!(resp.expect_err("denied slug fails").exit_code, EXIT_AUTH);
    assert_eq!(paths, vec!["/api/v1/workspaces/acme/projects/ENG/states/"]);
}

// ---- assignees and `member list` (PDASHOSS01-443) ----

const MEMBERS_PATH: &str =
    "/api/v1/workspaces/acme/projects/00000000-0000-0000-0000-0000000000aa/members/";
const OWNER_ID: &str = "00000000-0000-0000-0000-00000000a001";
const DEV_ID: &str = "00000000-0000-0000-0000-00000000a002";

/// The v1 project members endpoint: a bare array of users.
fn members_body() -> String {
    format!(
        r#"[{{"id":"{OWNER_ID}","display_name":"owner","first_name":"Alex","last_name":"Kim","email":"owner@example.com"}},
            {{"id":"{DEV_ID}","display_name":"dev2","first_name":"Sam","last_name":"Lee","email":"sam@example.com"}}]"#
    )
}

const ENG7_ISSUE: &str = r#"{"id":"00000000-0000-0000-0000-000000000007",
    "project":"00000000-0000-0000-0000-0000000000aa",
    "state":"00000000-0000-0000-0000-0000000005a1",
    "labels":[], "assignees":[]}"#;

fn patch_args(assignee: Vec<String>, clear_assignees: bool) -> pidash::cli::issue::PatchArgs {
    pidash::cli::issue::PatchArgs {
        identifier: "ENG-7".into(),
        state: None,
        title: None,
        description: Default::default(),
        priority: None,
        parent: None,
        clear_parent: false,
        label: None,
        add_label: vec![],
        remove_label: vec![],
        clear_labels: false,
        git_work_branch: None,
        runner: None,
        clear_runner: false,
        pod: None,
        work_type: None,
        clear_work_type: false,
        assignee,
        clear_assignees,
    }
}

/// A fake that serves the issue GET and the member list, and answers the
/// PATCH by echoing the sent `assignees` back, like the v1 serializer.
fn assignee_patch_fake() -> Handler {
    Box::new(|req| {
        if req.method == "GET" && req.path.ends_with("/work-items/ENG-7/") {
            return CannedResponse::ok(ENG7_ISSUE);
        }
        if req.method == "GET" && req.path == MEMBERS_PATH {
            return CannedResponse::ok(members_body());
        }
        assert_eq!(req.method, "PATCH", "unexpected request {}", req.path);
        let body: serde_json::Value = serde_json::from_str(&req.body).expect("json body");
        CannedResponse::ok(
            serde_json::json!({"id": "00000000-0000-0000-0000-000000000007",
                               "assignees": body["assignees"]})
            .to_string(),
        )
    })
}

fn sent_patch(fake: &Fake) -> serde_json::Value {
    let recorded = fake.recorded.lock().unwrap();
    let patch = recorded
        .iter()
        .find(|r| r.method == "PATCH")
        .expect("a PATCH was sent");
    serde_json::from_str(&patch.body).expect("json body")
}

#[tokio::test]
async fn issue_patch_assignee_by_name_and_uuid_sends_member_ids() {
    let fake = start_fake(assignee_patch_fake()).await;
    let client = client(&fake);
    pidash::cli::issue::cmd_patch(
        &client,
        patch_args(vec!["Owner".into(), DEV_ID.into()], false),
    )
    .await
    .expect("patch");
    // Assigning a person writes only `assignees`: no `state`, so the
    // state-transition hook that dispatches agent runs never fires.
    assert_eq!(
        sent_patch(&fake),
        serde_json::json!({"assignees": [OWNER_ID, DEV_ID]})
    );
    let recorded = fake.recorded.lock().unwrap();
    let member_gets = recorded.iter().filter(|r| r.path == MEMBERS_PATH).count();
    assert_eq!(
        member_gets, 1,
        "all assignees resolve against one member fetch"
    );
    assert!(
        !recorded.iter().any(|r| r.path.contains("/run-ai/")),
        "assigning must not dispatch a run"
    );
}

#[tokio::test]
async fn issue_patch_clear_assignees_sends_an_empty_array_without_a_member_fetch() {
    let fake = start_fake(assignee_patch_fake()).await;
    let client = client(&fake);
    pidash::cli::issue::cmd_patch(&client, patch_args(vec![], true))
        .await
        .expect("patch");
    assert_eq!(sent_patch(&fake), serde_json::json!({"assignees": []}));
    assert!(
        !fake
            .recorded
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.path == MEMBERS_PATH)
    );
}

#[tokio::test]
async fn issue_patch_unknown_assignee_is_not_found_and_writes_nothing() {
    let fake = start_fake(assignee_patch_fake()).await;
    let client = client(&fake);
    let err = pidash::cli::issue::cmd_patch(&client, patch_args(vec!["nobody".into()], false))
        .await
        .expect_err("unknown user");
    assert_eq!(err.exit_code, EXIT_NOT_FOUND);
    assert_eq!(
        err.message,
        "--assignee 'nobody' is not a member of this project"
    );
    assert!(err.detail.unwrap().contains("owner ("));
    assert!(
        !fake
            .recorded
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.method == "PATCH")
    );
}

#[tokio::test]
async fn issue_patch_uuid_outside_the_project_is_not_found() {
    // The server silently drops a non-member, so a UUID is checked too.
    let fake = start_fake(assignee_patch_fake()).await;
    let client = client(&fake);
    let err = pidash::cli::issue::cmd_patch(
        &client,
        patch_args(vec!["00000000-0000-0000-0000-00000000ffff".into()], false),
    )
    .await
    .expect_err("non-member uuid");
    assert_eq!(err.exit_code, EXIT_NOT_FOUND);
}

/// `cmd_create` only reads `Paths` when `--project` is absent; these tests
/// always pass it, so the directories are never touched.
fn unused_paths() -> pidash::util::paths::Paths {
    let dir = std::env::temp_dir().join("pidash-unused-paths");
    pidash::util::paths::Paths {
        config_dir: dir.clone(),
        data_dir: dir.clone(),
        runtime_dir: dir.clone(),
        machine_context_dir: dir,
    }
}

fn create_args(assignee: Vec<String>) -> pidash::cli::issue::CreateArgs {
    pidash::cli::issue::CreateArgs {
        project: Some(PROJECT.into()),
        title: "Hand-off".into(),
        description: Default::default(),
        priority: None,
        state: None,
        parent: None,
        label: None,
        runner: None,
        pod: None,
        assignee,
        output: pidash::cli::issue::CreateOutput::Json,
    }
}

#[tokio::test]
async fn issue_create_assignee_by_email_and_uuid_sends_member_ids() {
    let fake = start_fake(Box::new(|req| {
        if req.method == "GET" && req.path == MEMBERS_PATH {
            return CannedResponse::ok(members_body());
        }
        assert_eq!(req.method, "POST", "unexpected request {}", req.path);
        let body: serde_json::Value = serde_json::from_str(&req.body).expect("json body");
        CannedResponse::ok(
            serde_json::json!({"id": "00000000-0000-0000-0000-000000000009",
                               "identifier": "ENG-9", "sequence_id": 9,
                               "assignees": body["assignees"]})
            .to_string(),
        )
    }))
    .await;
    let client = client(&fake);
    let paths = unused_paths();
    pidash::cli::issue::cmd_create(
        &client,
        &paths,
        create_args(vec!["sam@example.com".into(), OWNER_ID.into()]),
    )
    .await
    .expect("create");
    let recorded = fake.recorded.lock().unwrap();
    let post = recorded.iter().find(|r| r.method == "POST").expect("POST");
    let body: serde_json::Value = serde_json::from_str(&post.body).unwrap();
    assert_eq!(body["assignees"], serde_json::json!([DEV_ID, OWNER_ID]));
    assert!(body.get("state").is_none());
}

#[tokio::test]
async fn issue_create_unknown_assignee_creates_nothing() {
    let fake = start_fake(Box::new(|req| {
        assert_eq!(req.method, "GET", "nothing may be written");
        CannedResponse::ok(members_body())
    }))
    .await;
    let client = client(&fake);
    let paths = unused_paths();
    let err = pidash::cli::issue::cmd_create(&client, &paths, create_args(vec!["ghost".into()]))
        .await
        .expect_err("unknown user");
    assert_eq!(err.exit_code, EXIT_NOT_FOUND);
}

#[tokio::test]
async fn member_list_hits_the_project_members_endpoint() {
    let fake = start_fake(Box::new(|req| {
        assert_eq!(req.method, "GET");
        assert_eq!(req.path, MEMBERS_PATH);
        CannedResponse::ok(members_body())
    }))
    .await;
    let client = client(&fake);
    pidash::cli::member::cmd_list(&client, PROJECT)
        .await
        .expect("member list");
    assert_eq!(fake.recorded.lock().unwrap().len(), 1);
}
