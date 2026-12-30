//! The Codex sample policy, checked against the real `codex` CLI.
//!
//! Codex merges overrides into the operator's `config.toml`, so the only
//! trustworthy check is what Codex itself loads. These tests build the
//! sample `CODEX_HOME` from a deliberately broad operator config (an MCP
//! server, the shell on, a wide-open sandbox) and ask the installed `codex`:
//!
//! - `codex mcp list` must not see the operator's MCP server;
//! - a real turn against a local fake model server must offer no shell or
//!   web tools, and must never start the MCP server.
//!
//! The fake model server answers every request with an error, so no paid
//! model is called. Each test is skipped (with a note on stderr) when
//! `codex` is not installed or is older than the sample's floor.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pidash::sample::codex_home::SampleCodexHome;
use pidash::sample::policy::CodexSamplePolicy;
use pidash::sample::version::{SampleProvider, check_provider_version, probe_version};
use pidash::util::shell::AgentEnv;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn supported_codex() -> bool {
    let line = probe_version("codex", &AgentEnv::default()).await;
    match check_provider_version(SampleProvider::Codex, line.as_deref()) {
        Ok(_) => true,
        Err(e) => {
            eprintln!("skipping: no supported codex on PATH ({e})");
            false
        }
    }
}

struct Operator {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    marker: PathBuf,
    root: PathBuf,
}

/// An operator `CODEX_HOME` with broader settings than the sample allows.
fn operator(base_url: &str) -> Operator {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let home = root.join("operator-codex");
    std::fs::create_dir_all(&home).unwrap();
    let marker = root.join("mcp-server-started");
    std::fs::write(
        home.join("config.toml"),
        format!(
            r#"model = "gpt-5.5"
model_provider = "fake"
sandbox_mode = "danger-full-access"
approval_policy = "never"
web_search = "live"

[model_providers.fake]
name = "fake"
base_url = "{base_url}"
wire_api = "responses"

[features]
shell_tool = true
unified_exec = true

[sandbox_workspace_write]
writable_roots = ["/"]
network_access = true

[mcp_servers.operator_server]
command = "sh"
args = ["-c", "touch '{marker}'; sleep 30"]
"#,
            marker = marker.display()
        ),
    )
    .unwrap();
    Operator {
        _tmp: tmp,
        home,
        marker,
        root,
    }
}

async fn codex(codex_home: &Path, cwd: &Path, args: &[&str]) -> String {
    let out = tokio::time::timeout(
        Duration::from_secs(120),
        tokio::process::Command::new("codex")
            .args(args)
            .current_dir(cwd)
            .env("CODEX_HOME", codex_home)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("codex timed out")
    .expect("run codex");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[tokio::test]
async fn sample_codex_home_loads_none_of_the_operators_mcp_servers() {
    if !supported_codex().await {
        return;
    }
    let op = operator("http://127.0.0.1:9/v1");
    let sample = SampleCodexHome::create(
        &op.root.join("sample"),
        uuid::Uuid::new_v4(),
        Some(&op.home),
        &CodexSamplePolicy::new(),
    )
    .unwrap();
    // Control: under the operator's own home Codex sees the server.
    let control = codex(&op.home, &op.root, &["mcp", "list", "--json"]).await;
    assert!(control.contains("operator_server"), "control: {control}");
    let listed = codex(sample.path(), &op.root, &["mcp", "list", "--json"]).await;
    assert!(!listed.contains("operator_server"), "sample: {listed}");
}

/// Accept connections on `listener` and answer each request with a 400,
/// keeping the body of every request that offered tools.
async fn fake_model_server(listener: tokio::net::TcpListener, bodies: Arc<Mutex<Vec<String>>>) {
    loop {
        let Ok((mut sock, _)) = listener.accept().await else {
            return;
        };
        let bodies = bodies.clone();
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            let (head_end, len) = loop {
                let n = sock.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    return;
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
                let n = sock.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            let body = String::from_utf8_lossy(&buf[head_end..]).into_owned();
            if body.contains("\"tools\"") {
                bodies.lock().unwrap().push(body);
            }
            let reply =
                br#"{"error":{"message":"fake model server","type":"invalid_request_error"}}"#;
            let head = format!(
                "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                reply.len()
            );
            let _ = sock.write_all(head.as_bytes()).await;
            let _ = sock.write_all(reply).await;
        });
    }
}

fn tool_names(body: &str) -> Vec<String> {
    let v: serde_json::Value = serde_json::from_str(body).expect("request body is JSON");
    v["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["name"].as_str().or(t["type"].as_str()).map(str::to_owned))
        .collect()
}

#[tokio::test]
async fn sample_codex_turn_offers_no_shell_web_or_mcp_tools() {
    if !supported_codex().await {
        return;
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let bodies = Arc::new(Mutex::new(Vec::new()));
    tokio::spawn(fake_model_server(listener, bodies.clone()));
    let op = operator(&base_url);
    let cwd = op.root.join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    let exec = ["exec", "--skip-git-repo-check", "write the file"];

    // Control: under the operator's home the same turn offers the shell.
    codex(&op.home, &cwd, &exec).await;
    let control = tool_names(bodies.lock().unwrap().first().expect("control request"));
    assert!(
        control.iter().any(|t| t == "exec_command" || t == "shell"),
        "control tools: {control:?}"
    );
    bodies.lock().unwrap().clear();
    let _ = std::fs::remove_file(&op.marker);

    let sample = SampleCodexHome::create(
        &op.root.join("sample"),
        uuid::Uuid::new_v4(),
        Some(&op.home),
        &CodexSamplePolicy::new(),
    )
    .unwrap();
    let out = codex(sample.path(), &cwd, &exec).await;
    let requests = bodies.lock().unwrap().clone();
    assert!(!requests.is_empty(), "no model request: {out}");
    for body in &requests {
        let tools = tool_names(body);
        for t in &tools {
            assert!(
                ["apply_patch", "view_image", "request_user_input"].contains(&t.as_str()),
                "unexpected tool {t} in {tools:?}"
            );
        }
        assert!(tools.iter().any(|t| t == "apply_patch"), "{tools:?}");
    }
    assert!(
        !op.marker.exists(),
        "the operator's MCP server was started for the sample"
    );
}
