//! The hook binary against a fake worker: what it sends, what it prints.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

/// A worker that answers /health and records the events it gets.
type Seen = Arc<Mutex<Vec<(String, String)>>>;

fn fake_worker(answer: &'static str) -> (u16, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
            let mut len = 0;
            loop {
                let mut l = String::new();
                reader.read_line(&mut l).unwrap();
                if l == "\r\n" || l.is_empty() {
                    break;
                }
                if let Some(v) = l.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            let reply = if path == "/health" {
                "{\"ok\":true}"
            } else {
                answer
            };
            log.lock()
                .unwrap()
                .push((path, String::from_utf8(body).unwrap()));
            // chunked, like Node's http server
            let mut s = stream;
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                reply.len(),
                reply
            );
        }
    });
    (port, seen)
}

fn run_hook(port: u16, event: &str, stdin: &str) -> (String, String) {
    let home = std::env::temp_dir().join(format!("am-hook-test-{port}"));
    let mut child = Command::new(env!("CARGO_BIN_EXE_agent-memory"))
        .args(["hook", event])
        .env("AGENT_MEMORY_HOME", &home)
        .env("AGENT_MEMORY_PORT", port.to_string())
        .env("AGENT_MEMORY_WORKER_CMD", r#"["false"]"#)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "a hook must always exit 0");
    (
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

#[test]
fn session_start_prints_the_context() {
    let (port, seen) = fake_worker(r##"{"context":"# Memory for \"acme/shop\""}"##);
    let (out, err) = run_hook(port, "session-start", r#"{"session_id":"s1","cwd":"/tmp"}"#);
    assert_eq!(err, "");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        v["hookSpecificOutput"]["additionalContext"],
        "# Memory for \"acme/shop\""
    );
    let seen = seen.lock().unwrap();
    let (path, body) = seen.iter().find(|(p, _)| p != "/health").unwrap();
    assert_eq!(path, "/events/session-start");
    let sent: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(sent["session_id"], "s1");
    assert!(sent["_claude_pid"].as_u64().unwrap() > 0);
}

#[test]
fn pre_tool_prints_the_decision_and_tool_prints_nothing() {
    let (port, _) = fake_worker(
        r#"{"output":{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny"}}}"#,
    );
    let (out, _) = run_hook(port, "pre-tool", r#"{"session_id":"s","tool_name":"Edit"}"#);
    assert!(out.contains("\"permissionDecision\":\"deny\""));
    let (out, _) = run_hook(port, "tool", r#"{"session_id":"s"}"#);
    assert_eq!(out, "");
}

#[test]
fn no_worker_means_a_message_and_exit_0() {
    let free = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port(); // closed again: nobody listens
    let start = std::time::Instant::now();
    let (out, err) = run_hook(free, "prompt", r#"{"session_id":"s","prompt":"hi"}"#);
    assert_eq!(out, "");
    assert!(err.contains("worker"), "{err}");
    assert!(start.elapsed().as_secs() < 12);
}

#[test]
fn plugin_files_run_the_binary_for_known_events() {
    let hooks: serde_json::Value =
        serde_json::from_str(include_str!("../../../hooks/hooks.json")).unwrap();
    let mut seen = Vec::new();
    for groups in hooks["hooks"].as_object().unwrap().values() {
        for g in groups.as_array().unwrap() {
            for h in g["hooks"].as_array().unwrap() {
                let cmd = h["command"].as_str().unwrap();
                let event = cmd
                    .strip_prefix("\"${CLAUDE_PLUGIN_ROOT}/scripts/run.sh\" hook ")
                    .expect(cmd);
                assert!(agent_memory::hook::route(event).is_some(), "{event}");
                seen.push(event.to_string());
            }
        }
    }
    seen.sort();
    assert_eq!(
        seen,
        [
            "pre-tool",
            "prompt",
            "session-end",
            "session-start",
            "stop",
            "tool"
        ]
    );
    let mcp: serde_json::Value = serde_json::from_str(include_str!("../../../.mcp.json")).unwrap();
    assert_eq!(
        mcp["mcpServers"]["agent-memory"]["command"],
        "${CLAUDE_PLUGIN_ROOT}/scripts/run.sh"
    );
    assert_eq!(mcp["mcpServers"]["agent-memory"]["args"][0], "mcp");
}
