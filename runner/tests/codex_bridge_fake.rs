//! End-to-end Codex bridge test. A shell subprocess plays the role of
//! `codex app-server` and emits canned JSON-RPC responses; the Bridge drives
//! it through `initialize → thread/start → turn/start → turn/completed`.

use pidash::codex::app_server::AppServer;
use pidash::codex::bridge::{Bridge, BridgeEvent, RunPayload};
use pidash::codex::jsonrpc::{self, Incoming};
use pidash::codex::schema::{
    ClientInfo, InitializeParams, ThreadResumeParams, TurnInputItem, TurnStartParams,
};
use std::path::PathBuf;
use std::time::Duration;
use tokio::process::Command;
use uuid::Uuid;

async fn wait_completed(bridge: &mut Bridge, cursor: &mut pidash::codex::bridge::BridgeCursor) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        let Some(frame) = tokio::time::timeout(Duration::from_secs(1), bridge.next_frame())
            .await
            .ok()
            .flatten()
        else {
            continue;
        };
        for ev in cursor.translate(frame) {
            if let BridgeEvent::Completed { .. } = ev {
                return;
            }
        }
    }
    panic!("expected turn/completed to produce Completed event");
}

fn fake_codex_script() -> &'static str {
    // The script reads four lines from stdin (initialize, initialized,
    // thread/start, turn/start) and emits a deterministic sequence of
    // responses + one terminal notification.
    r#"
        set -e
        # initialize
        read _
        printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}'
        # initialized notification (no response expected)
        read _
        # thread/start
        read thread
        case "$thread" in
          *'"sandbox":"danger-full-access"'*'"approvalPolicy":"never"'*) ;;
          *) printf '%s\n' '{"jsonrpc":"2.0","id":2,"error":{"code":-32600,"message":"expected bypassed codex thread/start policy"}}'; exit 0;;
        esac
        printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"threadId":"th_fake_001"}}'
        # turn/start
        read _
        # one benign item/agentMessage/delta (gets forwarded to local history only)
        printf '%s\n' '{"jsonrpc":"2.0","method":"item/agentMessage/delta","params":{"text":"hello"}}'
        # terminal: turn/completed with a done payload
        printf '%s\n' '{"jsonrpc":"2.0","method":"turn/completed","params":{"conclusion":"success","done":{"status":"ok","summary":"fake run"}}}'
        # keep stdin open so the Bridge can still write if it wants.
        sleep 0.3
    "#
}

#[tokio::test]
async fn warm_bridge_reuses_initialized_thread_across_turns() {
    let script = r#"
        set -e
        read init
        case "$init" in *'"method":"initialize"'*) ;; *) printf '%s\n' '{"jsonrpc":"2.0","id":1,"error":{"code":-32600,"message":"expected initialize"}}'; exit 0;; esac
        printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}'
        read initialized
        case "$initialized" in *'"method":"initialized"'*) ;; *) exit 1;; esac
        read thread
        case "$thread" in *'"method":"thread/start"'*) ;; *) printf '%s\n' '{"jsonrpc":"2.0","id":2,"error":{"code":-32600,"message":"expected thread/start"}}'; exit 0;; esac
        case "$thread" in *'"sandbox":"danger-full-access"'*'"approvalPolicy":"never"'*) ;; *) printf '%s\n' '{"jsonrpc":"2.0","id":2,"error":{"code":-32600,"message":"expected bypassed codex thread/start policy"}}'; exit 0;; esac
        printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"threadId":"th_chat"}}'
        read turn1
        case "$turn1" in *'"method":"turn/start"'*) ;; *) printf '%s\n' '{"jsonrpc":"2.0","id":3,"error":{"code":-32600,"message":"expected first turn/start"}}'; exit 0;; esac
        printf '%s\n' '{"jsonrpc":"2.0","method":"turn/completed","params":{"conclusion":"success","done":{"status":"ok","turn":1}}}'
        read turn2
        case "$turn2" in *'"method":"turn/start"'*) ;; *) printf '%s\n' '{"jsonrpc":"2.0","id":3,"error":{"code":-32600,"message":"expected second turn/start"}}'; exit 0;; esac
        printf '%s\n' '{"jsonrpc":"2.0","method":"turn/completed","params":{"conclusion":"success","done":{"status":"ok","turn":2}}}'
        sleep 0.1
    "#;
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(script);
    let server = AppServer::spawn_command(cmd)
        .await
        .expect("spawn fake codex");
    let mut bridge = Bridge::from_server(server, None);

    let cwd = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let thread_id = bridge.warm(&cwd).await.expect("warm bridge");
    assert_eq!(thread_id, "th_chat");

    let first = RunPayload {
        run_id: Uuid::new_v4(),
        prompt: "first".into(),
        model: None,
    };
    let mut first_cursor = bridge.run(&first, &cwd).await.expect("first turn setup");
    assert_eq!(first_cursor.thread_id, "th_chat");
    wait_completed(&mut bridge, &mut first_cursor).await;

    let second = RunPayload {
        run_id: Uuid::new_v4(),
        prompt: "second".into(),
        model: None,
    };
    let mut second_cursor = bridge.run(&second, &cwd).await.expect("second turn setup");
    assert_eq!(second_cursor.thread_id, "th_chat");
    wait_completed(&mut bridge, &mut second_cursor).await;
}

#[tokio::test]
async fn bridge_happy_path_drives_fake_codex_to_completion() {
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(fake_codex_script());
    let server = AppServer::spawn_command(cmd)
        .await
        .expect("spawn fake codex");
    let mut bridge = Bridge::from_server(server, None);

    let cwd = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let payload = RunPayload {
        run_id: Uuid::new_v4(),
        prompt: "hi".into(),
        model: None,
    };
    let mut cursor = bridge.run(&payload, &cwd).await.expect("bridge run setup");
    assert_eq!(cursor.thread_id, "th_fake_001");

    let mut saw_completed = false;
    let mut saw_raw = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        let Some(frame) =
            tokio::time::timeout(Duration::from_secs(1), bridge.server.inbound.recv())
                .await
                .ok()
                .flatten()
        else {
            continue;
        };
        for ev in cursor.translate(frame) {
            match ev {
                BridgeEvent::Raw { .. } => saw_raw = true,
                BridgeEvent::Completed { done_payload, .. } => {
                    saw_completed = true;
                    assert_eq!(done_payload["status"], "ok");
                }
                _ => {}
            }
        }
        if saw_completed {
            break;
        }
    }
    assert!(saw_raw, "expected at least one raw notification");
    assert!(
        saw_completed,
        "expected turn/completed to produce Completed event"
    );
}

#[tokio::test]
async fn bridge_reports_codex_crash_on_early_exit() {
    // Script exits immediately; init request should fail with a useful error.
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg("exit 0");
    let server = AppServer::spawn_command(cmd).await.expect("spawn");
    let mut bridge = Bridge::from_server(server, None);

    let cwd = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let payload = RunPayload {
        run_id: Uuid::new_v4(),
        prompt: "x".into(),
        model: None,
    };
    let result = bridge.run(&payload, &cwd).await;
    assert!(
        result.is_err(),
        "expected an error when codex exits before responding"
    );
}

#[tokio::test]
async fn bridge_forwards_approval_request_event() {
    let script = r#"
        set -e
        read _
        printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}'
        read _
        read _
        printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"threadId":"th_fake"}}'
        read _
        printf '%s\n' '{"jsonrpc":"2.0","method":"item/commandExecution/requestApproval","params":{"approval_id":"a-1","command":"rm -rf /tmp/x"}}'
        sleep 0.1
    "#;
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(script);
    let server = AppServer::spawn_command(cmd).await.expect("spawn");
    let mut bridge = Bridge::from_server(server, None);
    let cwd = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let payload = RunPayload {
        run_id: Uuid::new_v4(),
        prompt: "do it".into(),
        model: None,
    };
    let mut cursor = bridge.run(&payload, &cwd).await.unwrap();
    let mut saw = false;
    for _ in 0..8 {
        let Some(frame) =
            tokio::time::timeout(Duration::from_secs(1), bridge.server.inbound.recv())
                .await
                .ok()
                .flatten()
        else {
            continue;
        };
        for ev in cursor.translate(frame) {
            if let BridgeEvent::ApprovalRequest { approval_id, .. } = ev {
                assert_eq!(approval_id, "a-1");
                saw = true;
            }
        }
        if saw {
            break;
        }
    }
    assert!(saw, "expected approval request event");
}

/// Reads a message sent on stdin by echoing an `Incoming::Notification` helper.
#[tokio::test]
async fn app_server_reads_line_delimited_json() {
    let script = r#"
        read _
        printf '%s\n' '{"jsonrpc":"2.0","method":"custom/ping","params":{"ok":true}}'
        sleep 0.05
    "#;
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(script);
    let mut server = AppServer::spawn_command(cmd).await.unwrap();
    server.send_raw("{\"x\":1}").await.ok();
    let frame = tokio::time::timeout(Duration::from_secs(1), server.inbound.recv())
        .await
        .expect("timeout")
        .expect("closed");
    match frame {
        Incoming::Notification { method, .. } => assert_eq!(method, "custom/ping"),
        _ => panic!("expected notification, got {frame:?}"),
    }
}

#[test]
fn incoming_parses_frames_without_jsonrpc_field() {
    let response: Incoming = serde_json::from_str(r#"{"id":1,"result":{"ok":true}}"#)
        .expect("response without jsonrpc should parse");
    match response {
        Incoming::Response { id, result, .. } => {
            assert_eq!(id, 1);
            assert_eq!(result.expect("result")["ok"], true);
        }
        other => panic!("expected response, got {other:?}"),
    }

    let notification: Incoming =
        serde_json::from_str(r#"{"method":"turn/completed","params":{"conclusion":"success"}}"#)
            .expect("notification without jsonrpc should parse");
    match notification {
        Incoming::Notification { method, params, .. } => {
            assert_eq!(method, "turn/completed");
            assert_eq!(params["conclusion"], "success");
        }
        other => panic!("expected notification, got {other:?}"),
    }
}

#[test]
fn codex_request_params_serialize_in_v2_shape() {
    let init = jsonrpc::request(
        1,
        "initialize",
        &InitializeParams {
            client_info: ClientInfo {
                name: "pidash".into(),
                version: "0".into(),
            },
        },
    )
    .expect("serialize initialize");
    let init: serde_json::Value = serde_json::from_str(&init).unwrap();
    assert_eq!(init["params"]["clientInfo"]["name"], "pidash");

    let turn = jsonrpc::request(
        2,
        "turn/start",
        &TurnStartParams {
            thread_id: "thread-123".into(),
            input: vec![TurnInputItem {
                item_type: "text".into(),
                text: "hello".into(),
            }],
            model: Some("gpt-5-codex".into()),
            effort: None,
        },
    )
    .expect("serialize turn/start");
    let turn: serde_json::Value = serde_json::from_str(&turn).unwrap();
    assert_eq!(turn["params"]["threadId"], "thread-123");
    assert_eq!(turn["params"]["input"][0]["type"], "text");
    assert_eq!(turn["params"]["input"][0]["text"], "hello");

    let resume = jsonrpc::request(
        3,
        "thread/resume",
        &ThreadResumeParams {
            thread_id: "thread-123".into(),
        },
    )
    .expect("serialize thread/resume");
    let resume: serde_json::Value = serde_json::from_str(&resume).unwrap();
    assert_eq!(resume["method"], "thread/resume");
    assert_eq!(resume["params"]["threadId"], "thread-123");
}

/// A continuing chat must resume the saved thread: the first warm sends
/// `thread/resume` with the stored id, not `thread/start`.
#[tokio::test]
async fn warm_resumes_saved_thread() {
    let script = r#"
        set -e
        read init
        case "$init" in *'"method":"initialize"'*) ;; *) printf '%s\n' '{"jsonrpc":"2.0","id":1,"error":{"code":-32600,"message":"expected initialize"}}'; exit 0;; esac
        printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}'
        read initialized
        case "$initialized" in *'"method":"initialized"'*) ;; *) exit 1;; esac
        read resume
        case "$resume" in *'"method":"thread/resume"'*) ;; *) printf '%s\n' '{"jsonrpc":"2.0","id":2,"error":{"code":-32600,"message":"expected thread/resume, got: '"$resume"'"}}'; exit 0;; esac
        case "$resume" in *'"threadId":"th_saved"'*) ;; *) printf '%s\n' '{"jsonrpc":"2.0","id":2,"error":{"code":-32600,"message":"expected threadId th_saved, got: '"$resume"'"}}'; exit 0;; esac
        printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"thread":{"id":"th_saved"}}}'
        sleep 0.1
    "#;
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(script);
    let server = AppServer::spawn_command(cmd)
        .await
        .expect("spawn fake codex");
    let mut bridge = Bridge::from_server(server, None);
    bridge.set_resume_thread_id(Some("th_saved"));

    let cwd = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let thread_id = bridge.warm(&cwd).await.expect("warm should resume");
    assert_eq!(thread_id, "th_saved");
}

/// When the engine no longer knows the saved thread (e.g. after Delete
/// chat history wiped CODEX_HOME), warm falls back to `thread/start` so
/// the chat still proceeds on a new thread.
#[tokio::test]
async fn warm_falls_back_to_start_when_resume_unknown() {
    let script = r#"
        set -e
        read _
        printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}'
        read _
        read resume
        case "$resume" in *'"method":"thread/resume"'*) ;; *) printf '%s\n' '{"jsonrpc":"2.0","id":2,"error":{"code":-32600,"message":"expected thread/resume"}}'; exit 0;; esac
        printf '%s\n' '{"jsonrpc":"2.0","id":2,"error":{"code":-32000,"message":"thread not found"}}'
        read start
        case "$start" in *'"method":"thread/start"'*) ;; *) printf '%s\n' '{"jsonrpc":"2.0","id":3,"error":{"code":-32600,"message":"expected thread/start fallback, got: '"$start"'"}}'; exit 0;; esac
        printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"threadId":"th_new"}}'
        sleep 0.1
    "#;
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(script);
    let server = AppServer::spawn_command(cmd)
        .await
        .expect("spawn fake codex");
    let mut bridge = Bridge::from_server(server, None);
    bridge.set_resume_thread_id(Some("th_deleted"));

    let cwd = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let thread_id = bridge
        .warm(&cwd)
        .await
        .expect("warm should fall back to start");
    assert_eq!(thread_id, "th_new");
}

/// A resumed thread runs its next turn on the same id: `run` after resume
/// issues `turn/start` for the resumed thread, not a new one.
#[tokio::test]
async fn resumed_bridge_runs_turn_on_resumed_thread() {
    let script = r#"
        set -e
        read _
        printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}'
        read _
        read resume
        printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"thread":{"id":"th_saved"}}}'
        read turn
        case "$turn" in *'"method":"turn/start"'*'"threadId":"th_saved"'*) ;; *) printf '%s\n' '{"jsonrpc":"2.0","id":3,"error":{"code":-32600,"message":"expected turn/start on th_saved"}}'; exit 0;; esac
        printf '%s\n' '{"jsonrpc":"2.0","method":"turn/completed","params":{"conclusion":"success","done":{"status":"ok","summary":"resumed"}}}'
        sleep 0.1
    "#;
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(script);
    let server = AppServer::spawn_command(cmd)
        .await
        .expect("spawn fake codex");
    let mut bridge = Bridge::from_server(server, None);
    bridge.set_resume_thread_id(Some("th_saved"));

    let cwd = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let payload = RunPayload {
        run_id: Uuid::new_v4(),
        prompt: "what was the codeword?".into(),
        model: None,
    };
    let mut cursor = bridge
        .run(&payload, &cwd)
        .await
        .expect("run should resume then turn");
    assert_eq!(cursor.thread_id, "th_saved");
    wait_completed(&mut bridge, &mut cursor).await;
}

#[tokio::test]
async fn modern_approval_round_trip_preserves_rpc_id_and_decision() {
    use pidash::cloud::protocol::ApprovalDecision;
    let script = r#"
import json, sys

def emit(value):
    print(json.dumps(value), flush=True)

request_id = json.loads(sys.argv[1])
expected = sys.argv[2]
method = sys.argv[3]
buffered = sys.argv[4] == 'early'
request = {'jsonrpc': '2.0', 'id': request_id, 'method': method, 'params': {'command': 'touch approved-file', 'itemId': 'it_1'}}
json.loads(sys.stdin.readline())
if buffered:
    emit(request)
emit({'jsonrpc': '2.0', 'id': 1, 'result': {'capabilities': {}}})
json.loads(sys.stdin.readline())
json.loads(sys.stdin.readline())
emit({'jsonrpc': '2.0', 'id': 2, 'result': {'threadId': 'th_approval'}})
json.loads(sys.stdin.readline())
# Status notifications can precede the real request. They must never
# park the bridge on an invented approval ID.
emit({'method': 'thread/status/changed', 'params': {'status': {'activeFlags': ['waitingOnApproval']}}})
emit({'method': 'item/started', 'params': {'item': {'id': 'it_1', 'type': 'commandExecution', 'status': 'inProgress', 'command': 'touch approved-file'}}})
if not buffered:
    emit(request)
reply = json.loads(sys.stdin.readline())
assert reply == {'jsonrpc': '2.0', 'id': request_id, 'result': {'decision': expected}}, reply
emit({'method': 'turn/completed', 'params': {'conclusion': 'success', 'done': {'status': 'ok'}}})
"#;
    for (id, decision, expected, method, order) in [
        (
            "71",
            ApprovalDecision::Accept,
            "accept",
            "item/commandExecution/requestApproval",
            "late",
        ),
        (
            "\"file:1\"",
            ApprovalDecision::Decline,
            "decline",
            "item/fileChange/requestApproval",
            "late",
        ),
        (
            "\"command:session\"",
            ApprovalDecision::AcceptForSession,
            "acceptForSession",
            "item/commandExecution/requestApproval",
            "early",
        ),
    ] {
        let mut cmd = Command::new("python3");
        cmd.args(["-u", "-c", script, id, expected, method, order]);
        let server = AppServer::spawn_command(cmd).await.expect("spawn");
        let mut bridge = Bridge::from_server(server, None);
        let payload = RunPayload {
            run_id: Uuid::new_v4(),
            prompt: "approval test".into(),
            model: None,
        };
        let cwd = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let mut cursor = bridge.run(&payload, &cwd).await.unwrap();
        let approval_id = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let frame = bridge.next_frame().await.expect("server request");
                for event in cursor.translate(frame) {
                    if let BridgeEvent::ApprovalRequest { approval_id, .. } = event {
                        return approval_id;
                    }
                }
            }
        })
        .await
        .expect("approval received");
        bridge.send_approval(&approval_id, decision).await.unwrap();
        wait_completed(&mut bridge, &mut cursor).await;
    }
}

/// Sample runs: the one thread is started (never resumed) with a scoped
/// `workspace-write` sandbox, no network and the local config's extra
/// writable roots and MCP servers overridden, whatever the local
/// `config.toml` says.
#[tokio::test]
async fn sample_policy_reaches_thread_start_and_skips_resume() {
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("thread_start.json");
    let script = r#"
        set -e
        read _
        printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}'
        read _
        read thread
        printf '%s\n' "$thread" > "$THREAD_LOG"
        case "$thread" in *'"method":"thread/start"'*) ;; *) printf '%s\n' '{"jsonrpc":"2.0","id":2,"error":{"code":-32600,"message":"expected thread/start, not resume"}}'; exit 0;; esac
        printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"threadId":"th_sample"}}'
        read _
        printf '%s\n' '{"jsonrpc":"2.0","method":"turn/completed","params":{"conclusion":"success","done":{"status":"ok"}}}'
        sleep 0.3
    "#;
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(script).env("THREAD_LOG", &log);
    let server = AppServer::spawn_command(cmd).await.expect("spawn fake");
    let mut bridge = Bridge::from_server(server, None)
        .with_sample_policy(pidash::sample::policy::CodexSamplePolicy::new());
    let cwd = tmp.path().join("sample");
    std::fs::create_dir_all(&cwd).unwrap();
    let payload = RunPayload {
        run_id: Uuid::new_v4(),
        prompt: "write the file".into(),
        model: None,
    };
    let mut cursor = bridge.run(&payload, &cwd).await.expect("run");
    wait_completed(&mut bridge, &mut cursor).await;

    let line = std::fs::read_to_string(&log).unwrap();
    let v: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
    let p = &v["params"];
    assert_eq!(v["method"], "thread/start");
    assert_eq!(p["sandbox"], "workspace-write");
    assert_eq!(p["approvalPolicy"], "never");
    assert_eq!(p["ephemeral"], true);
    assert_eq!(p["cwd"], cwd.to_string_lossy().as_ref());
    let sww = &p["config"]["sandbox_workspace_write"];
    assert_eq!(sww["writable_roots"], serde_json::json!([]));
    assert_eq!(sww["network_access"], false);
    assert_eq!(sww["exclude_slash_tmp"], true);
    assert_eq!(sww["exclude_tmpdir_env_var"], true);
    // MCP servers are kept out by the sample CODEX_HOME, not by an override
    // (Codex merges overrides): see tests/sample_codex_real.rs.
    assert!(p["config"].get("mcp_servers").is_none());
    assert_eq!(p["config"]["web_search"], "disabled");
}
