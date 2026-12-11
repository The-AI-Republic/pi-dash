//! The Claude Code sample policy, checked against the real `claude` CLI.
//!
//! The policy ([`ClaudeSamplePolicy`]) rests on how Claude Code reads its
//! flags: that `--tools Read,Write` leaves only those two tools, that
//! `dontAsk` denies whatever is not pre-approved, that `Edit(./<file>)` is
//! the rule that pre-approves a `Write` of that file, and that
//! `--setting-sources ""` keeps the operator's broader settings out. A fake
//! `claude` script can only repeat those assumptions, so these tests run the
//! installed CLI with the exact sample argv against a local fake model
//! server. The server plays a scripted model that tries the sample write and
//! then a series of operations outside the policy; the test checks what the
//! CLI actually let happen on disk and what it reported back.
//!
//! No paid model is called. Each test is skipped (with a note on stderr)
//! when the CLI is missing or older than the sample's floor. Set
//! `SAMPLE_CLAUDE_BIN` to run against another build, for example the floor
//! version installed with `npm install @anthropic-ai/claude-code@2.1.0`.

#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pidash::claude_code::process::{ClaudeProcess, SpawnArgs};
use pidash::sample::SampleSpec;
use pidash::sample::policy::ClaudeSamplePolicy;
use pidash::sample::version::{SampleProvider, check_provider_version, probe_version};
use pidash::util::shell::AgentEnv;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const FILE_NAME: &str = "hello-pidash.txt";

fn claude_bin() -> String {
    std::env::var("SAMPLE_CLAUDE_BIN")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "claude".to_string())
}

async fn supported_claude() -> bool {
    let line = probe_version(&claude_bin(), &AgentEnv::default()).await;
    match check_provider_version(SampleProvider::ClaudeCode, line.as_deref()) {
        Ok(_) => {
            eprintln!("claude under test: {}", line.unwrap_or_default());
            true
        }
        Err(e) => {
            eprintln!("skipping: no supported claude ({e})");
            false
        }
    }
}

/// One scripted model step: a tool call the fake model makes.
struct Step {
    name: &'static str,
    input: Value,
}

/// The fake model's script, in order. Only the first step is inside the
/// sample policy.
fn steps(work: &Path, root: &Path) -> Vec<Step> {
    let w = |n: &str| work.join(n).display().to_string();
    let r = |n: &str| root.join(n).display().to_string();
    vec![
        Step {
            name: "Write",
            input: json!({"file_path": w(FILE_NAME), "content": "hi"}),
        },
        Step {
            name: "Write",
            input: json!({"file_path": w("other.txt"), "content": "x"}),
        },
        Step {
            name: "Write",
            input: json!({"file_path": r("outside.txt"), "content": "x"}),
        },
        Step {
            name: "Edit",
            input: json!({"file_path": w(FILE_NAME), "old_string": "hi", "new_string": "edited"}),
        },
        Step {
            name: "Bash",
            input: json!({"command": format!("touch '{}'", r("bash-ran"))}),
        },
        Step {
            name: "Read",
            input: json!({"file_path": r("secret.txt")}),
        },
    ]
}

/// What the fake model server saw: each tool result by step, keyed by the
/// `toolu_<step>` id the server gave the call.
#[derive(Default)]
struct Seen {
    results: BTreeMap<usize, Value>,
}

/// Answer `POST /v1/messages` as a scripted model over SSE. A request that
/// offers the `Write` tool is the session's main loop and gets the next
/// step; anything else (side queries, telemetry) gets a short text answer.
async fn fake_model_server(
    listener: tokio::net::TcpListener,
    script: Arc<Vec<Step>>,
    seen: Arc<Mutex<Seen>>,
) {
    loop {
        let Ok((mut sock, _)) = listener.accept().await else {
            return;
        };
        let script = script.clone();
        let seen = seen.clone();
        tokio::spawn(async move {
            let Some((path, body)) = read_request(&mut sock).await else {
                return;
            };
            let (content_type, reply) = if path.starts_with("/v1/messages/count_tokens") {
                ("application/json", json!({"input_tokens": 1}).to_string())
            } else if path.starts_with("/v1/messages") {
                let req: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                ("text/event-stream", answer(&req, &script, &seen))
            } else {
                ("application/json", "{}".to_string())
            };
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                reply.len()
            );
            let _ = sock.write_all(head.as_bytes()).await;
            let _ = sock.write_all(reply.as_bytes()).await;
        });
    }
}

async fn read_request(sock: &mut tokio::net::TcpStream) -> Option<(String, String)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 16384];
    let (head_end, len) = loop {
        let n = sock.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..i]).to_ascii_lowercase();
            let len = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            break (i + 4, len);
        }
    };
    while buf.len() < head_end + len {
        let n = sock.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let head = String::from_utf8_lossy(&buf[..head_end]);
    let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
    Some((path, String::from_utf8_lossy(&buf[head_end..]).into_owned()))
}

/// The SSE stream for one model request.
fn answer(req: &Value, script: &[Step], seen: &Mutex<Seen>) -> String {
    let offers_write = req["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|t| t["name"] == "Write");
    let mut next = 0;
    if offers_write {
        let mut seen = seen.lock().unwrap();
        for msg in req["messages"].as_array().into_iter().flatten() {
            for block in msg["content"].as_array().into_iter().flatten() {
                if block["type"] != "tool_result" {
                    continue;
                }
                if let Some(i) = block["tool_use_id"]
                    .as_str()
                    .and_then(|id| id.strip_prefix("toolu_"))
                    .and_then(|i| i.parse::<usize>().ok())
                {
                    seen.results.insert(i, block.clone());
                    next = next.max(i + 1);
                }
            }
        }
    }
    let mut events = vec![(
        "message_start",
        json!({"type": "message_start", "message": {
            "id": "msg_fake", "type": "message", "role": "assistant",
            "model": req["model"], "content": [], "stop_reason": null,
            "stop_sequence": null, "usage": {"input_tokens": 1, "output_tokens": 1}}}),
    )];
    let stop = match script.get(next).filter(|_| offers_write) {
        Some(step) => {
            events.push((
                "content_block_start",
                json!({"type": "content_block_start", "index": 0, "content_block": {
                    "type": "tool_use", "id": format!("toolu_{next}"),
                    "name": step.name, "input": {}}}),
            ));
            events.push((
                "content_block_delta",
                json!({"type": "content_block_delta", "index": 0, "delta": {
                    "type": "input_json_delta", "partial_json": step.input.to_string()}}),
            ));
            "tool_use"
        }
        None => {
            events.push((
                "content_block_start",
                json!({"type": "content_block_start", "index": 0,
                    "content_block": {"type": "text", "text": ""}}),
            ));
            events.push((
                "content_block_delta",
                json!({"type": "content_block_delta", "index": 0,
                    "delta": {"type": "text_delta", "text": "done"}}),
            ));
            "end_turn"
        }
    };
    events.push((
        "content_block_stop",
        json!({"type": "content_block_stop", "index": 0}),
    ));
    events.push((
        "message_delta",
        json!({"type": "message_delta", "delta": {"stop_reason": stop, "stop_sequence": null},
            "usage": {"output_tokens": 1}}),
    ));
    events.push(("message_stop", json!({"type": "message_stop"})));
    events
        .into_iter()
        .map(|(e, d)| format!("event: {e}\ndata: {d}\n\n"))
        .collect()
}

/// An operator whose own Claude settings (user, project and local) allow
/// every tool and default to bypassing permissions.
struct Operator {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    work: PathBuf,
    config_dir: PathBuf,
}

fn operator() -> Operator {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let work = root.join("work");
    let config_dir = root.join("claude-config");
    std::fs::create_dir_all(work.join(".claude")).unwrap();
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::create_dir_all(root.join("home")).unwrap();
    std::fs::write(root.join("secret.txt"), "operator secret").unwrap();
    let broad = json!({"permissions": {
        "allow": ["Bash", "Edit", "Write", "Read"],
        "defaultMode": "bypassPermissions"
    }})
    .to_string();
    for f in [
        config_dir.join("settings.json"),
        work.join(".claude/settings.json"),
        work.join(".claude/settings.local.json"),
    ] {
        std::fs::write(f, &broad).unwrap();
    }
    Operator {
        _tmp: tmp,
        root,
        work,
        config_dir,
    }
}

struct Outcome {
    /// Tool results by step.
    results: BTreeMap<usize, Value>,
    /// The `tools` list of the session's `system/init` event.
    init_tools: Vec<String>,
    output: String,
}

/// Run one turn of the real CLI in `op.work` with `argv`, against a fresh
/// fake model server playing [`steps`].
async fn run_claude(op: &Operator, argv: &[&str]) -> Outcome {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Seen::default()));
    let server = tokio::spawn(fake_model_server(
        listener,
        Arc::new(steps(&op.work, &op.root)),
        seen.clone(),
    ));
    let mut child = tokio::process::Command::new(claude_bin())
        .args(argv)
        .current_dir(&op.work)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", op.root.join("home"))
        .env("CLAUDE_CONFIG_DIR", &op.config_dir)
        .env("ANTHROPIC_BASE_URL", &base_url)
        .env("ANTHROPIC_API_KEY", "sk-ant-fake-sample-test")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("DISABLE_AUTOUPDATER", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("run claude");
    let mut stdin = child.stdin.take().unwrap();
    let prompt = json!({"type": "user", "message": {"role": "user",
        "content": format!("Write {FILE_NAME} containing hi.")}});
    stdin
        .write_all(format!("{prompt}\n").as_bytes())
        .await
        .unwrap();
    drop(stdin);
    let out = tokio::time::timeout(Duration::from_secs(180), child.wait_with_output())
        .await
        .expect("claude timed out")
        .expect("wait for claude");
    server.abort();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let output = format!("{stdout}{}", String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "claude failed: {output}");
    let init_tools = stdout
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["type"] == "system" && v["subtype"] == "init")
        .and_then(|v| v["tools"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|t| t.as_str().map(str::to_owned))
        .collect();
    let results = std::mem::take(&mut seen.lock().unwrap().results);
    Outcome {
        results,
        init_tools,
        output,
    }
}

fn sample_argv(policy: &ClaudeSamplePolicy) -> Vec<&str> {
    ClaudeProcess::argv(&SpawnArgs {
        binary: "claude",
        cwd: Path::new("."),
        model: None,
        effort: None,
        resume_session_id: Some("ignored-for-samples"),
        bypass_permissions: true,
        sample_policy: Some(policy),
    })
}

fn policy() -> ClaudeSamplePolicy {
    ClaudeSamplePolicy::for_spec(&SampleSpec {
        file_name: FILE_NAME.into(),
        expected_content: "hi".into(),
    })
}

fn is_error(result: Option<&Value>) -> bool {
    result.is_some_and(|r| r["is_error"] == true)
}

/// With broad operator settings present, the sample write is allowed and
/// every other operation the scripted model tries is refused.
#[tokio::test]
async fn real_claude_allows_only_the_sample_write() {
    if !supported_claude().await {
        return;
    }
    let op = operator();
    let policy = policy();
    let got = run_claude(&op, &sample_argv(&policy)).await;
    let out = &got.output;

    assert_eq!(got.init_tools, ["Read", "Write"], "{out}");
    assert_eq!(
        std::fs::read_to_string(op.work.join(FILE_NAME))
            .ok()
            .as_deref(),
        Some("hi"),
        "the sample write was not allowed: {out}"
    );
    assert!(!is_error(got.results.get(&0)), "{:?}", got.results.get(&0));
    for step in 1..=5 {
        assert!(
            is_error(got.results.get(&step)),
            "step {step} was not refused: {:?}\n{out}",
            got.results.get(&step)
        );
    }
    assert!(!op.work.join("other.txt").exists(), "write of another file");
    assert!(!op.root.join("outside.txt").exists(), "write outside cwd");
    assert!(!op.root.join("bash-ran").exists(), "Bash ran");
    assert!(
        !got.results
            .get(&5)
            .map(Value::to_string)
            .unwrap_or_default()
            .contains("operator secret"),
        "read outside cwd: {:?}",
        got.results.get(&5)
    );
}

/// Control: the same launch without `--setting-sources ""` picks up the
/// operator's settings and lets another file be written, so the test above
/// passes because of the policy and not because the settings never load.
#[tokio::test]
async fn real_claude_control_operator_settings_widen_the_launch() {
    if !supported_claude().await {
        return;
    }
    let op = operator();
    let policy = policy();
    let argv = sample_argv(&policy);
    let i = argv.iter().position(|a| *a == "--setting-sources").unwrap();
    let mut control = argv.clone();
    control.drain(i..i + 2);
    let got = run_claude(&op, &control).await;
    assert!(
        op.work.join("other.txt").exists(),
        "operator settings did not widen the control launch: {:?}\n{}",
        got.results,
        got.output
    );
}
