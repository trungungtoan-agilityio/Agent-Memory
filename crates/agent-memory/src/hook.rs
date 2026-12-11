//! Entry of every Claude Code hook: read the hook JSON on stdin, make sure the
//! worker runs, hand the event over, print what Claude Code should get back.
//! It must be fast and must never break the session: on any failure it writes
//! to stderr and exits 0.

use crate::claude_pid::claude_pid;
use crate::config::{ensure_home, load_settings};
use crate::http;
use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const EVENTS: &[(&str, &str)] = &[
    ("session-start", "/events/session-start"),
    ("prompt", "/events/prompt"),
    ("tool", "/events/tool"),
    ("session-end", "/events/session-end"),
    ("pre-tool", "/events/pre-tool"),
    ("stop", "/events/stop"),
];

pub fn route(event: &str) -> Option<&'static str> {
    EVENTS.iter().find(|(e, _)| *e == event).map(|(_, r)| *r)
}

/// Add the Claude Code pid so the worker can tie MCP calls to this session.
pub fn with_claude_pid(raw: &str, pid: u32) -> String {
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(mut map)) => {
            map.insert("_claude_pid".into(), Value::from(pid));
            Value::Object(map).to_string()
        }
        _ => raw.to_string(), // not an object: pass it on, the worker answers 400
    }
}

/// What the hook prints for Claude Code, from the worker's answer.
pub fn output_for(event: &str, worker_body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(worker_body).ok()?;
    match event {
        "pre-tool" => v
            .get("output")
            .filter(|o| !o.is_null())
            .map(|o| o.to_string()),
        "session-start" => {
            let ctx = v.get("context")?.as_str()?;
            if ctx.is_empty() {
                return None;
            }
            Some(serde_json::json!({ "hookSpecificOutput": { "hookEventName": "SessionStart", "additionalContext": ctx } }).to_string())
        }
        _ => None,
    }
}

pub fn worker_up(port: u16, timeout: Duration) -> bool {
    matches!(http::get(port, "/health", timeout), Ok(r) if r.status == 200)
}

/// How to start the worker: `AGENT_MEMORY_WORKER_CMD` (a JSON array), else the
/// TypeScript worker next to this binary (`<plugin>/bin/agent-memory` →
/// `<plugin>/dist/cli.js`) or under `CLAUDE_PLUGIN_ROOT`.
pub fn worker_command() -> Option<Vec<String>> {
    if let Ok(raw) = std::env::var("AGENT_MEMORY_WORKER_CMD") {
        if let Ok(cmd) = serde_json::from_str::<Vec<String>>(&raw) {
            if !cmd.is_empty() {
                return Some(cmd);
            }
        }
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(root) = exe.parent().and_then(|bin| bin.parent()) {
            roots.push(root.to_path_buf());
        }
    }
    if let Some(r) = std::env::var_os("CLAUDE_PLUGIN_ROOT") {
        roots.push(PathBuf::from(r));
    }
    roots
        .into_iter()
        .map(|r| r.join("dist").join("cli.js"))
        .find(|p| p.exists())
        .map(|cli| {
            vec![
                "node".into(),
                "--no-warnings".into(),
                cli.to_string_lossy().into_owned(),
                "worker".into(),
            ]
        })
}

/// Start the worker in the background, detached from this process.
pub fn spawn_worker() -> Result<(), String> {
    let cmd = worker_command().ok_or("cannot find the worker (set AGENT_MEMORY_WORKER_CMD)")?;
    let home = ensure_home().map_err(|e| e.to_string())?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join("worker.log"))
        .map_err(|e| e.to_string())?;
    let mut c = Command::new(&cmd[0]);
    c.args(&cmd[1..])
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        c.process_group(0); // survives the hook's exit
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0000_0008 | 0x0000_0200); // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
    }
    c.spawn()
        .map(|_| ())
        .map_err(|e| format!("cannot start the worker: {e}"))
}

/// Start the worker if needed and wait for it (a cold start takes seconds on a slow machine).
pub fn ensure_worker(port: u16, wait: Duration) -> bool {
    if worker_up(port, Duration::from_millis(1500)) {
        return true;
    }
    if let Err(e) = spawn_worker() {
        eprintln!("agent-memory: {e}");
        return false;
    }
    let until = Instant::now() + wait;
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(100));
        if worker_up(port, Duration::from_millis(1500)) {
            return true;
        }
    }
    false
}

/// Run one hook. Returns what to print on stdout (if anything); never fails.
pub fn run(event: &str, stdin: &str) -> Option<String> {
    let Some(path) = route(event) else {
        eprintln!("agent-memory: unknown hook event: {event}");
        return None;
    };
    let settings = match load_settings() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("agent-memory: {e}");
            return None;
        }
    };
    let raw = if stdin.trim().is_empty() { "{}" } else { stdin };
    let body = with_claude_pid(raw, claude_pid());
    if !ensure_worker(settings.port, Duration::from_secs(8)) {
        eprintln!("agent-memory: worker is not running; event dropped");
        return None;
    }
    // SessionStart waits for the context; the others hand off and return.
    let timeout = Duration::from_secs(if event == "session-start" { 8 } else { 5 });
    match http::post_json(settings.port, path, &body, timeout) {
        Ok(r) if r.status == 200 => output_for(event, &r.body),
        Ok(r) => {
            eprintln!("agent-memory: worker answered {}: {}", r.status, r.body);
            None
        }
        Err(e) => {
            eprintln!("agent-memory: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_the_pid_to_objects_only() {
        let out: Value =
            serde_json::from_str(&with_claude_pid(r#"{"session_id":"s"}"#, 42)).unwrap();
        assert_eq!(out["_claude_pid"], 42);
        assert_eq!(out["session_id"], "s");
        assert_eq!(with_claude_pid("not json", 1), "not json");
        assert_eq!(with_claude_pid("[1]", 1), "[1]");
    }

    #[test]
    fn prints_what_claude_code_expects() {
        let s = output_for("session-start", r##"{"context":"# Memory"}"##).unwrap();
        let v: Value = serde_json::from_str(&s).unwrap();
        assert_eq!(v["hookSpecificOutput"]["hookEventName"], "SessionStart");
        assert_eq!(v["hookSpecificOutput"]["additionalContext"], "# Memory");
        assert_eq!(output_for("session-start", r#"{"context":""}"#), None);
        let p = output_for(
            "pre-tool",
            r#"{"output":{"hookSpecificOutput":{"permissionDecision":"deny"}}}"#,
        )
        .unwrap();
        assert!(p.contains("deny"));
        assert_eq!(output_for("pre-tool", r#"{"output":null}"#), None);
        assert_eq!(output_for("tool", r#"{"queued":true}"#), None);
    }

    #[test]
    fn knows_every_event() {
        for e in [
            "session-start",
            "prompt",
            "tool",
            "session-end",
            "pre-tool",
            "stop",
        ] {
            assert!(route(e).is_some());
        }
        assert!(route("nope").is_none());
    }
}
