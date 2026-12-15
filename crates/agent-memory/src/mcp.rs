//! The MCP server on stdio (JSON-RPC 2.0, one message per line), written by
//! hand so the process stays a few megabytes. Same tools, descriptions and
//! schemas as the TypeScript server (`mcp_tools.json` is dumped from it).
//! Code tools run in the worker (one index for every window); memory tools
//! read the memory database directly.

use crate::claude_pid::claude_pid;
use crate::code::git::{git_top_level, repo_id, repo_key, repo_root};
use crate::config::{ensure_home, load_settings, Settings};
use crate::memory::context::project_for;
use crate::memory::history::{format_items, History};
use crate::memory::record;
use crate::memory::store::{
    now_ms, MemoryKind, Observation, SearchOptions, Store, Summary, WorkTouch,
};
use crate::memory::team::{By, TeamFiles};
use crate::memory::time::iso;
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::path::PathBuf;

const TOOLS: &str = include_str!("mcp_tools.json");

fn line(o: &Observation) -> String {
    format!(
        "#{} [{}] {} {}",
        o.id,
        o.kind,
        &iso(o.created_at)[..10],
        o.title
    )
}

fn full(o: &Observation) -> String {
    let mut parts = vec![
        format!("## #{} [{}] {}", o.id, o.kind, o.title),
        format!(
            "project: {} · session: {} · {}",
            o.project,
            o.session_id,
            iso(o.created_at)
        ),
        o.narrative.clone(),
    ];
    if !o.facts.is_empty() {
        parts.push(format!(
            "Facts:\n{}",
            o.facts
                .iter()
                .map(|f| format!("- {f}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    if !o.files.is_empty() {
        parts.push(format!("Files: {}", o.files.join(", ")));
    }
    if !o.concepts.is_empty() {
        parts.push(format!("Concepts: {}", o.concepts.join(", ")));
    }
    parts.join("\n")
}

fn summary_text(s: &Summary) -> String {
    format!(
        "## Session {} ({})\nRequest: {}\nCompleted: {}\nLearned: {}\nNext: {}",
        s.session_id,
        &iso(s.created_at)[..10],
        s.request,
        s.completed,
        s.learned,
        s.next_steps
    )
}

fn ago(ms: i64) -> String {
    let m = (ms as f64 / 60_000.0).round() as i64;
    if m < 1 {
        "just now".into()
    } else if m < 60 {
        format!("{m} min ago")
    } else {
        format!("{} h ago", (m as f64 / 60.0).round() as i64)
    }
}

fn format_work(rows: &[WorkTouch], me: Option<&str>, now: i64) -> String {
    if rows.is_empty() {
        return "No other session is working on this repository right now.".into();
    }
    let mut by: indexmap::IndexMap<&str, Vec<&WorkTouch>> = indexmap::IndexMap::new();
    for r in rows {
        by.entry(r.session_id.as_str()).or_default().push(r);
    }
    by.iter()
        .map(|(id, list)| {
            let head = format!(
                "## Session {}{} — branch {} at {}",
                id.chars().take(8).collect::<String>(),
                if Some(*id) == me {
                    " (this session)"
                } else {
                    ""
                },
                list[0].branch.as_deref().unwrap_or("?"),
                list[0].root.as_deref().unwrap_or("?")
            );
            let lines = list.iter().take(20).map(|t| {
                format!(
                    "- {} {} {}{}",
                    if t.kind == "claim" {
                        "claimed"
                    } else {
                        "edited"
                    },
                    t.path,
                    ago(now - t.at),
                    t.note
                        .as_ref()
                        .map(|n| format!(" — {n}"))
                        .unwrap_or_default()
                )
            });
            std::iter::once(head)
                .chain(lines)
                .collect::<Vec<_>>()
                .join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Runs a code tool (through the worker, or here).
pub type CodeCaller = Box<dyn Fn(&str, &Value) -> Result<String, String>>;

pub struct McpServer {
    pub store: Store,
    pub cwd: PathBuf,
    pub settings: Settings,
    pub claude_pid: i64,
    /// Run a code tool; default: through the worker, else in this process.
    pub call_code: CodeCaller,
}

/// A merged tool call → the handler it stands for, with its arguments.
fn route(name: &str, a: &Value) -> Option<(&'static str, Value)> {
    let action = a
        .get("action")
        .or_else(|| a.get("mode"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let mut args = a.clone();
    let set = |args: &mut Value, k: &str, v: Value| {
        if let Some(o) = args.as_object_mut() {
            o.insert(k.into(), v);
        }
    };
    let old = match (name, action) {
        ("memory", "" | "search") => "search",
        ("memory", "timeline") => "timeline",
        ("memory", "get") => "get_observations",
        ("memory", "recent") => "recent_sessions",
        ("history", "record") => "record",
        ("history", _) => "history",
        ("manage", "pin") => "pin",
        ("manage", "unpin") => {
            set(&mut args, "unpin", Value::Bool(true));
            "pin"
        }
        ("manage", "forget") => "forget",
        ("manage", "restore") => {
            set(&mut args, "restore", Value::Bool(true));
            "forget"
        }
        ("find", "" | "code") => "where_is",
        ("find", "feature") => "find_feature",
        ("find", "map") => "feature_map",
        ("find", "similar") => {
            if args.get("name").is_none() {
                let q = args.get("query").cloned().unwrap_or(Value::Null);
                set(&mut args, "name", q);
            }
            "similar_code"
        }
        ("info", _) => "symbol_info",
        ("work", "" | "who") => "who_is_working",
        ("work", "claim") => "claim",
        ("work", "release") => {
            set(&mut args, "release", Value::Bool(true));
            "claim"
        }
        ("memory" | "manage" | "find" | "work", _) => return None,
        _ => return None,
    };
    // a handler of the same name (history): no routing, or it would call itself
    (old != name).then_some((old, args))
}

fn s<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(|v| v.as_str())
}

fn i(a: &Value, k: &str) -> Option<i64> {
    a.get(k).and_then(|v| v.as_i64())
}

impl McpServer {
    fn default_project(&self) -> String {
        project_for(&self.cwd)
    }

    pub fn tools(&self) -> Value {
        let mut tools: Value = serde_json::from_str(TOOLS).expect("tools json");
        let project = self.default_project();
        for t in tools.as_array_mut().into_iter().flatten() {
            if t["name"] == "memory" {
                if let Some(d) = t.pointer_mut("/inputSchema/properties/project/description") {
                    *d = Value::String(format!(
                        "Project name; defaults to \"{project}\". Use \"*\" for all projects."
                    ));
                }
            }
        }
        tools
    }

    fn project_arg(&self, a: &Value) -> Option<String> {
        match s(a, "project") {
            Some("*") => None,
            Some(p) => Some(p.to_string()),
            None => Some(self.default_project()),
        }
    }

    /// Run one tool; Err is shown to Claude as a tool error.
    pub fn call(&self, name: &str, a: &Value) -> Result<String, String> {
        // the 8 tools listed (plan v5) map onto the handlers below; the old names still work
        if let Some((old, args)) = route(name, a) {
            return self.call(old, &args);
        }
        if matches!(name, "memory" | "manage" | "find" | "work") {
            let action = a
                .get("action")
                .or_else(|| a.get("mode"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            return Err(format!("{name}: unknown action \"{action}\""));
        }
        let now = now_ms();
        Ok(match name {
            "search" => {
                let p = self.project_arg(a);
                let q = s(a, "query");
                let obs = self.store.search_observations(&SearchOptions {
                    query: q,
                    project: p.as_deref(),
                    kind: s(a, "type"),
                    limit: i(a, "limit").unwrap_or(20) as usize,
                });
                let sums = q
                    .map(|q| self.store.search_summaries(q, p.as_deref(), 5))
                    .unwrap_or_default();
                let mut out = vec![if obs.is_empty() {
                    "No observations found.".to_string()
                } else {
                    format!(
                        "Observations:\n{}",
                        obs.iter().map(line).collect::<Vec<_>>().join("\n")
                    )
                }];
                if !sums.is_empty() {
                    out.push(format!(
                        "Sessions:\n{}",
                        sums.iter()
                            .map(|s| format!("- {}: {}", s.session_id, s.request))
                            .collect::<Vec<_>>()
                            .join("\n")
                    ));
                }
                out.join("\n\n")
            }
            "timeline" => {
                let id = i(a, "id").ok_or("id is required")?;
                let items = self.store.timeline(
                    id,
                    i(a, "before").unwrap_or(5),
                    i(a, "after").unwrap_or(5),
                );
                if items.is_empty() {
                    format!("No observation #{id}.")
                } else {
                    items
                        .iter()
                        .map(|o| format!("{}{}", if o.id == id { "→ " } else { "  " }, line(o)))
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            }
            "get_observations" => {
                let ids: Vec<i64> = a
                    .get("ids")
                    .and_then(|v| v.as_array())
                    .map(|v| v.iter().filter_map(|x| x.as_i64()).collect())
                    .unwrap_or_default();
                let items = self.store.get_observations(&ids);
                self.store.mark_used(
                    MemoryKind::Observation,
                    &items.iter().map(|o| o.id).collect::<Vec<_>>(),
                    now,
                );
                if items.is_empty() {
                    "None of these ids exist.".into()
                } else {
                    items.iter().map(full).collect::<Vec<_>>().join("\n\n")
                }
            }
            "recent_sessions" => {
                let items = self
                    .store
                    .recent_summaries(self.project_arg(a).as_deref(), i(a, "limit").unwrap_or(5));
                if items.is_empty() {
                    "No session summaries yet.".into()
                } else {
                    items
                        .iter()
                        .map(summary_text)
                        .collect::<Vec<_>>()
                        .join("\n\n")
                }
            }
            "history" => {
                let Some(root) = git_top_level(&self.cwd) else {
                    return Ok("Not inside a git working tree.".into());
                };
                let h = History::new(&self.store.db);
                let items = h.list(
                    &repo_id(&root),
                    s(a, "kind"),
                    s(a, "status"),
                    s(a, "feature"),
                    s(a, "query"),
                    i(a, "limit").unwrap_or(20),
                );
                let steps = a.get("steps").and_then(|v| v.as_bool()).unwrap_or(false);
                if steps {
                    self.store.mark_used(
                        MemoryKind::Item,
                        &items.iter().map(|x| x.id).collect::<Vec<_>>(),
                        now,
                    );
                }
                format_items(&items, Some(&h), steps)
            }
            "record" => {
                let Some(root) = git_top_level(&self.cwd) else {
                    return Ok("Not inside a git working tree.".into());
                };
                let h = History::new(&self.store.db);
                let (_, me) = self.place();
                let files: Vec<String> = a
                    .get("files")
                    .and_then(|v| v.as_array())
                    .map(|v| {
                        v.iter()
                            .filter_map(|x| x.as_str())
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default();
                if let Some(target) = s(a, "id")
                    .map(String::from)
                    .or_else(|| i(a, "id").map(|n| n.to_string()))
                {
                    let it = record::update(
                        &h,
                        &root,
                        By::Agent,
                        &target,
                        s(a, "status"),
                        s(a, "note").unwrap_or(""),
                        &files,
                        me.as_deref(),
                        now,
                    )?;
                    format!("Updated:\n{}", format_items(&[it], Some(&h), true))
                } else {
                    let n = record::NewItem {
                        kind: s(a, "kind").unwrap_or("").to_string(),
                        title: s(a, "title").unwrap_or("").to_string(),
                        status: s(a, "status").map(String::from),
                        summary: s(a, "summary").unwrap_or("").to_string(),
                        feature: s(a, "feature").map(String::from),
                        details: a
                            .get("details")
                            .and_then(|d| d.as_object())
                            .cloned()
                            .unwrap_or_default(),
                        files,
                    };
                    match record::create(&h, &root, By::Agent, &n, me.as_deref(), false, now)? {
                        record::Recorded::Created(it) => format!("Recorded:\n{}", format_items(&[it], Some(&h), false)),
                        record::Recorded::Duplicate(it) => format!("Already recorded as #{} (not duplicated); call record with id {} to add a step:\n{}", it.id, it.id, format_items(std::slice::from_ref(&it), Some(&h), false)),
                    }
                }
            }
            "pin" => {
                let (kind, id) = self.kind_id(a)?;
                let unpin = a.get("unpin").and_then(|v| v.as_bool()).unwrap_or(false);
                let k = s(a, "kind").unwrap_or("");
                if self.store.set_pinned(kind, id, !unpin) {
                    format!("{} {k} #{id}.", if unpin { "Unpinned" } else { "Pinned" })
                } else {
                    format!("No {k} #{id}.")
                }
            }
            "forget" => {
                let (kind, id) = self.kind_id(a)?;
                let restore = a.get("restore").and_then(|v| v.as_bool()).unwrap_or(false);
                let ok = if restore {
                    self.store.restore(kind, id, now)
                } else {
                    self.store.forget(kind, id, now)
                };
                if ok && kind == MemoryKind::Item {
                    if let Some(root) = git_top_level(&self.cwd) {
                        let team = TeamFiles::new(&root);
                        if team.enabled() {
                            team.export_from(
                                &History::new(&self.store.db),
                                &repo_id(&root),
                                Some(&[id]),
                                By::Agent,
                            );
                        }
                    }
                }
                let k = s(a, "kind").unwrap_or("");
                if ok {
                    format!("{} {k} #{id}.", if restore { "Restored" } else { "Forgot" })
                } else {
                    format!("No {}{k} #{id}.", if restore { "forgotten " } else { "" })
                }
            }
            "who_is_working" => {
                let (repo, me) = self.place();
                let mut text = format_work(
                    &self.store.active_work(&repo, 2 * 3_600_000, now),
                    me.as_deref(),
                    now,
                );
                // teammates on other machines, when the team shares presence
                let root = repo_root(&self.cwd);
                if crate::config::settings_for(Some(&root)).is_ok_and(|s| s.presence.enabled) {
                    let _ = crate::memory::presence::fetch(&root);
                    let all = crate::memory::presence::read(&root, now);
                    text.push_str(&crate::memory::presence::format(
                        &all,
                        &crate::memory::presence::machine_id(&root),
                        now,
                    ));
                }
                text
            }
            "claim" => {
                let (repo, me) = self.place();
                let Some(me) = me else {
                    return Ok("This session is not known yet (no hook event received); claims need the agent-memory hooks.".into());
                };
                let paths: Vec<String> = a
                    .get("paths")
                    .and_then(|v| v.as_array())
                    .map(|v| {
                        v.iter()
                            .filter_map(|x| x.as_str())
                            .map(|p| p.trim_start_matches("./").to_string())
                            .collect()
                    })
                    .unwrap_or_default();
                if a.get("release").and_then(|v| v.as_bool()).unwrap_or(false) {
                    let n: usize = paths
                        .iter()
                        .map(|p| self.store.release(&me, &repo, Some(p)))
                        .sum();
                    format!("Released {n} claim(s).")
                } else {
                    for p in &paths {
                        let _ = self.store.touch(&me, &repo, p, "claim", s(a, "note"), now);
                    }
                    format!("Claimed {}.", paths.join(", "))
                }
            }
            n if crate::code::tools::CODE_TOOLS.contains(&n) => (self.call_code)(n, a)?,
            _ => return Err(format!("unknown tool: {name}")),
        })
    }

    fn kind_id(&self, a: &Value) -> Result<(MemoryKind, i64), String> {
        let kind = s(a, "kind")
            .and_then(MemoryKind::parse)
            .ok_or("kind must be observation or item")?;
        Ok((kind, i(a, "id").ok_or("id is required")?))
    }

    fn place(&self) -> (String, Option<String>) {
        let root = repo_root(&self.cwd);
        let repo = repo_key(&root).to_string_lossy().into_owned();
        (
            repo,
            self.store
                .session_by_claude_pid(self.claude_pid)
                .map(|s| s.id),
        )
    }

    /// Answer one JSON-RPC message; None for notifications.
    pub fn handle(&self, msg: &Value) -> Option<Value> {
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let id = id?; // notifications get no answer
        let result = match method {
            "initialize" => Ok(json!({
                "protocolVersion": msg.pointer("/params/protocolVersion").and_then(|v| v.as_str()).unwrap_or("2025-06-18"),
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "agent-memory", "version": env!("CARGO_PKG_VERSION") }
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": self.tools() })),
            "tools/call" => {
                let name = msg
                    .pointer("/params/name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let args = msg
                    .pointer("/params/arguments")
                    .cloned()
                    .unwrap_or(json!({}));
                Ok(match self.call(name, &args) {
                    Ok(text) => json!({ "content": [{ "type": "text", "text": text }] }),
                    Err(e) => {
                        json!({ "content": [{ "type": "text", "text": e }], "isError": true })
                    }
                })
            }
            _ => Err(json!({ "code": -32601, "message": format!("method not found: {method}") })),
        };
        Some(match result {
            Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
            Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": e }),
        })
    }
}

/// Code tools through the worker (started if needed), else in this process.
fn code_caller(settings: Settings, cwd: PathBuf, home: PathBuf) -> CodeCaller {
    let local: std::cell::RefCell<Option<crate::code::service::CodeService>> =
        std::cell::RefCell::new(None);
    Box::new(move |name: &str, args: &Value| {
        if std::env::var("AGENT_MEMORY_LOCAL_CODE").as_deref() != Ok("1")
            && crate::hook::ensure_worker(settings.port, std::time::Duration::from_secs(20))
        {
            let body =
                json!({ "cwd": cwd.to_string_lossy(), "name": name, "args": args }).to_string();
            match crate::http::post_json(
                settings.port,
                "/code/tool",
                &body,
                std::time::Duration::from_secs(300),
            ) {
                Ok(r) if r.status == 200 => {
                    let v: Value = serde_json::from_str(&r.body).map_err(|e| e.to_string())?;
                    return v["text"]
                        .as_str()
                        .map(String::from)
                        .ok_or_else(|| "worker answered without text".to_string());
                }
                Ok(r) if r.status != 404 => {
                    return Err(format!("worker answered {}: {}", r.status, r.body))
                }
                _ => {} // no working tree there, or the worker went away: run here
            }
        }
        let mut slot = local.borrow_mut();
        if slot.is_none() {
            let mut code = crate::code::service::CodeService::open(&cwd, &home)?;
            code.refresh(None)?;
            *slot = Some(code);
        }
        crate::code::tools::run_code_tool(slot.as_mut().unwrap(), name, args, None)
    })
}

/// Serve MCP on stdin/stdout until stdin closes.
pub fn run() -> Result<(), String> {
    let settings = load_settings()?;
    let home = ensure_home().map_err(|e| e.to_string())?;
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let server = McpServer {
        store: Store::open(&home.join("agent-memory.db")).map_err(|e| e.to_string())?,
        call_code: code_caller(settings.clone(), cwd.clone(), home),
        cwd,
        settings,
        claude_pid: claude_pid() as i64,
    };
    serve(&server, std::io::stdin().lock(), std::io::stdout().lock());
    Ok(())
}

pub fn serve(server: &McpServer, input: impl BufRead, mut output: impl Write) {
    for line in input.lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => server.handle(&msg),
            Err(_) => Some(
                json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "parse error" } }),
            ),
        };
        if let Some(r) = reply {
            if writeln!(output, "{r}")
                .and_then(|_| output.flush())
                .is_err()
            {
                break;
            }
        }
    }
}
