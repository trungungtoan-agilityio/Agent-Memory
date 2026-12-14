//! What a lot sends to the compressor (plan v5): fewer, smaller events with the
//! same meaning. All events of the lot are still marked done; only what is sent
//! changes.
//!
//! - exact repeats (same tool and input) are sent once, with the last output;
//! - consecutive edits of one file become one event;
//! - read-only shell commands (`ls`, `pwd`, `git status`, …) and changes to lock
//!   files or build output are left out, unless they failed;
//! - long outputs keep their head and their tail;
//! - binary output is replaced by a note.

use crate::memory::store::RawEvent;

const EDITS: &[&str] = &["Edit", "MultiEdit", "Write", "NotebookEdit"];
const NOISE_PATHS: &[&str] = &[
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "bun.lockb",
    "Cargo.lock",
    "go.sum",
    "poetry.lock",
    "Pipfile.lock",
    "composer.lock",
    "Gemfile.lock",
    "pubspec.lock",
    "Podfile.lock",
];
const NOISE_DIRS: &[&str] = &[
    "/dist/",
    "/build/",
    "/node_modules/",
    "/.next/",
    "/target/",
    "/coverage/",
    "/.dart_tool/",
];
const READ_ONLY: &[&str] = &[
    "ls", "pwd", "cd", "echo", "cat", "head", "tail", "wc", "which", "clear", "date", "whoami",
    "tree",
];
const READ_ONLY_GIT: &[&str] = &["status", "diff", "log", "show", "branch", "remote", "fetch"];

/// Longest output sent: its head and tail.
pub const OUTPUT_HEAD: usize = 2000;
pub const OUTPUT_TAIL: usize = 1000;

fn field<'a>(input: &'a str, key: &str) -> Option<&'a str> {
    // inputs are stored as JSON text; read one string field without parsing everything twice
    let v: serde_json::Value = serde_json::from_str(input).ok()?;
    let s = v.get(key)?.as_str()?;
    Some(&input[input.find(s)?..input.find(s)? + s.len()])
}

fn failed(e: &RawEvent) -> bool {
    let o = e.output.to_lowercase();
    [
        "error",
        "failed",
        "exception",
        "panicked",
        "traceback",
        "exit code",
        "not found",
        "denied",
    ]
    .iter()
    .any(|w| o.contains(w))
}

fn noise(e: &RawEvent) -> bool {
    if failed(e) {
        return false;
    }
    if EDITS.contains(&e.tool_name.as_str()) {
        let path = field(&e.input, "file_path")
            .or_else(|| field(&e.input, "notebook_path"))
            .unwrap_or("");
        let p = format!("/{path}");
        return NOISE_PATHS.iter().any(|n| p.ends_with(&format!("/{n}")))
            || NOISE_DIRS.iter().any(|d| p.contains(d));
    }
    if e.tool_name == "Bash" {
        let cmd = field(&e.input, "command").unwrap_or("").trim();
        // every part of a simple pipeline/sequence must be read-only
        return !cmd.is_empty()
            && cmd
                .split(['|', ';', '&'])
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .all(|part| {
                    let mut w = part.split_whitespace();
                    match w.next() {
                        Some("git") => w.next().is_some_and(|sub| READ_ONLY_GIT.contains(&sub)),
                        Some(first) => READ_ONLY.contains(&first),
                        None => true,
                    }
                });
    }
    false
}

fn binary(s: &str) -> bool {
    let sample: Vec<char> = s.chars().take(2000).collect();
    let odd = sample
        .iter()
        .filter(|c| **c == '\u{FFFD}' || (c.is_control() && !matches!(c, '\n' | '\r' | '\t')))
        .count();
    !sample.is_empty() && odd * 10 > sample.len()
}

/// Head and tail of a long text, with what was cut in between.
pub fn head_tail(s: &str, head: usize, tail: usize) -> String {
    let n = s.chars().count();
    if n <= head + tail + 40 {
        return s.to_string();
    }
    let h: String = s.chars().take(head).collect();
    let t: String = s.chars().skip(n - tail).collect();
    format!("{h}\n…[{} characters cut]…\n{t}", n - head - tail)
}

/// The events worth sending, in order.
pub fn compact(events: &[RawEvent]) -> Vec<RawEvent> {
    let mut out: Vec<RawEvent> = Vec::new();
    for e in events {
        if noise(e) {
            continue;
        }
        let mut e = e.clone();
        e.output = if binary(&e.output) {
            "[binary output omitted]".into()
        } else {
            head_tail(&e.output, OUTPUT_HEAD, OUTPUT_TAIL)
        };
        // the same call again: keep one, with the latest output
        if let Some(prev) = out
            .iter_mut()
            .find(|p| p.tool_name == e.tool_name && p.input == e.input)
        {
            prev.output = e.output;
            continue;
        }
        // consecutive edits of one file: one event
        if EDITS.contains(&e.tool_name.as_str()) {
            let path = field(&e.input, "file_path").map(String::from);
            if let (Some(last), Some(path)) = (out.last_mut(), path) {
                if EDITS.contains(&last.tool_name.as_str())
                    && field(&last.input, "file_path") == Some(path.as_str())
                {
                    last.input = head_tail(
                        &format!("{}\n{}", last.input, e.input),
                        OUTPUT_HEAD * 2,
                        OUTPUT_TAIL,
                    );
                    last.output = e.output;
                    last.tool_name = "Edit".into();
                    continue;
                }
            }
        }
        out.push(e);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(id: i64, tool: &str, input: serde_json::Value, output: &str) -> RawEvent {
        RawEvent {
            id,
            session_id: "s".into(),
            tool_name: tool.into(),
            input: input.to_string(),
            output: output.into(),
            created_at: id,
        }
    }

    #[test]
    fn compacts_without_losing_meaning() {
        let big = "x".repeat(10_000);
        let events = vec![
            ev(
                1,
                "Bash",
                serde_json::json!({ "command": "git status" }),
                "clean",
            ),
            ev(
                2,
                "Bash",
                serde_json::json!({ "command": "ls -la | head" }),
                "a b",
            ),
            ev(
                3,
                "Bash",
                serde_json::json!({ "command": "cat missing.txt" }),
                "cat: missing.txt: No such file or directory (not found)",
            ),
            ev(
                4,
                "Edit",
                serde_json::json!({ "file_path": "src/a.ts", "old_string": "1", "new_string": "2" }),
                "ok",
            ),
            ev(
                5,
                "Edit",
                serde_json::json!({ "file_path": "src/a.ts", "old_string": "2", "new_string": "3" }),
                "ok",
            ),
            ev(
                6,
                "Write",
                serde_json::json!({ "file_path": "package-lock.json", "content": "{}" }),
                "ok",
            ),
            ev(
                7,
                "Bash",
                serde_json::json!({ "command": "npm test" }),
                "1 failing",
            ),
            ev(
                8,
                "Bash",
                serde_json::json!({ "command": "npm test" }),
                &big,
            ),
            ev(
                9,
                "Bash",
                serde_json::json!({ "command": "./render-logo.sh" }),
                "\u{0}\u{1}\u{2}\u{3}\u{FFFD}\u{FFFD}abc",
            ),
        ];
        let c = compact(&events);
        let tools: Vec<String> = c
            .iter()
            .map(|e| format!("{}:{}", e.id, e.tool_name))
            .collect();
        assert_eq!(tools, ["3:Bash", "4:Edit", "7:Bash", "9:Bash"], "{tools:?}");
        assert!(
            c[1].input.contains("\"new_string\":\"2\"")
                && c[1].input.contains("\"new_string\":\"3\""),
            "both edits kept in one event"
        );
        assert!(
            c[2].output.contains("characters cut") && c[2].output.len() < 3_200,
            "the repeat keeps the latest output, cut to head and tail"
        );
        assert_eq!(c[3].output, "[binary output omitted]");
        let before: usize = events.iter().map(|e| e.input.len() + e.output.len()).sum();
        let after: usize = c.iter().map(|e| e.input.len() + e.output.len()).sum();
        assert!(after * 3 < before, "{before} -> {after}");
    }

    #[test]
    fn keeps_failures_of_read_only_commands() {
        let e = ev(
            1,
            "Bash",
            serde_json::json!({ "command": "git status" }),
            "fatal: not a git repository (error)",
        );
        assert_eq!(compact(&[e]).len(), 1);
    }
}
