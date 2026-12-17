//! What the worker does with each hook event. A port of `src/worker/ingest.ts`.

use super::processor::ProcessorHandle;
use super::registry::{Registry, Tree};
use crate::code::git::{current_branch, git_top_level, repo_id};
use crate::code::guard::{check_edit, relative_in_root, EditInput};
use crate::config::{is_skipped_tool, team_config, tree_root, with_team, Settings};
use crate::memory::context::{build_context, project_for};
use crate::memory::history::History;
use crate::memory::privacy::{clean_value, is_fully_private, scrub};
use crate::memory::rings;
use crate::memory::secrets::never_send;
use crate::memory::store::{now_ms, Store};
use crate::memory::transcript::read_assistant_text;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub struct BadPayload(pub String);

/// Said at session start when the worker cannot compress.
pub const NO_COMPRESSION: &str = "(agent-memory: compression is off because the worker has no ANTHROPIC_API_KEY or ANTHROPIC_AUTH_TOKEN; tool calls are not recorded. The code map, the history and team memory still work. `agent-memory status` shows how to turn it on.)";

struct Base {
    session_id: String,
    cwd: PathBuf,
    claude_pid: Option<i64>,
}

fn base(body: &Value) -> Result<Base, BadPayload> {
    let session_id = body
        .get("session_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BadPayload("session_id is required".into()))?;
    Ok(Base {
        session_id: session_id.to_string(),
        cwd: PathBuf::from(body.get("cwd").and_then(|v| v.as_str()).unwrap_or(".")),
        claude_pid: body.get("_claude_pid").and_then(|v| v.as_i64()),
    })
}

fn str_field<'a>(body: &'a Value, k: &str) -> Result<&'a str, BadPayload> {
    body.get(k)
        .and_then(|v| v.as_str())
        .ok_or_else(|| BadPayload(format!("{k} is required")))
}

/// Called at session start with the session's folder.
pub type SessionStartHook = Box<dyn Fn(&Path) + Send + Sync>;

pub struct Ingest {
    pub store: Mutex<Store>,
    pub settings: Settings,
    /// The person's settings as written, laid over a team's config.
    pub personal: Value,
    /// Settings per working tree: (mtime of its `.agentmem/config.json`, settings).
    team: Mutex<HashMap<PathBuf, (Option<std::time::SystemTime>, Settings)>>,
    pub registry: Option<Arc<Registry>>,
    pub processor: ProcessorHandle,
    /// Called at session start with the working tree (git sync, team import).
    pub on_session_start: Option<SessionStartHook>,
    warned: Mutex<HashMap<String, HashSet<String>>>,
    /// false when the worker has no Claude credentials: tool calls are then not stored (#29)
    pub compressing: bool,
    /// where transcripts may be read from (default: Claude Code's projects folder)
    pub transcripts: Option<PathBuf>,
    /// teammates' presence per working tree, read at most once a minute
    presence: Mutex<HashMap<PathBuf, (std::time::Instant, Vec<crate::memory::presence::Presence>)>>,
    placed: Mutex<HashMap<String, i64>>,
}

const EDITS: &[&str] = &["Edit", "MultiEdit", "Write", "NotebookEdit"];

impl Ingest {
    pub fn new(
        store: Store,
        settings: Settings,
        registry: Option<Arc<Registry>>,
        processor: ProcessorHandle,
    ) -> Ingest {
        Ingest {
            store: Mutex::new(store),
            settings,
            personal: json!({}),
            team: Mutex::new(HashMap::new()),
            registry,
            processor,
            on_session_start: None,
            warned: Mutex::new(HashMap::new()),
            compressing: true,
            transcripts: None,
            presence: Mutex::new(HashMap::new()),
            placed: Mutex::new(HashMap::new()),
        }
    }

    /// The settings for work in `cwd`: the worker's, with the working tree's
    /// `.agentmem/config.json` laid over them (re-read when the file changes).
    pub fn settings_at(&self, cwd: &Path) -> Settings {
        let Some(root) = tree_root(cwd) else {
            return self.settings.clone();
        };
        let file = root.join(".agentmem").join("config.json");
        let mtime = std::fs::metadata(&file).and_then(|m| m.modified()).ok();
        let mut cache = self.team.lock().unwrap();
        if let Some((m, s)) = cache.get(&root) {
            if *m == mtime {
                return s.clone();
            }
        }
        let s = match team_config(&root) {
            Ok(Some(team)) => with_team(&self.settings, &team, &self.personal),
            Ok(None) => self.settings.clone(),
            Err(e) => {
                eprintln!("{e}");
                self.settings.clone()
            }
        };
        cache.insert(root, (mtime, s.clone()));
        s
    }

    fn tree(&self, cwd: &Path) -> Option<Arc<Tree>> {
        self.registry.as_ref().and_then(|r| r.get(cwd))
    }

    fn session(&self, store: &Store, b: &Base) {
        let _ = store.upsert_session(
            &b.session_id,
            &project_for(&b.cwd),
            &b.cwd.to_string_lossy(),
            now_ms(),
        );
        let mut placed = self.placed.lock().unwrap();
        let now = now_ms();
        if now - placed.get(&b.session_id).copied().unwrap_or(0) > 60_000 {
            placed.insert(b.session_id.clone(), now);
            let tree = self.tree(&b.cwd);
            let root = tree.as_ref().map(|t| t.root.clone());
            let _ = store.set_session_place(
                &b.session_id,
                b.claude_pid,
                root.as_ref()
                    .map(|r| r.to_string_lossy().into_owned())
                    .as_deref(),
                root.as_ref().and_then(|r| current_branch(r)).as_deref(),
                root.as_ref().map(|r| repo_id(r)).as_deref(),
            );
        }
    }

    fn read_transcript(&self, store: &Store, session: &str, path: Option<&str>) -> usize {
        let Some(path) = path else { return 0 };
        // only Claude Code's own transcripts, never a path of the caller's choosing (#27)
        let dir = self
            .transcripts
            .clone()
            .or_else(crate::auth::transcripts_dir);
        if !crate::auth::transcript_allowed(path, dir.as_deref()) {
            return 0;
        }
        let from = store
            .get_session(session)
            .map(|s| s.transcript_offset)
            .unwrap_or(0)
            .max(0) as u64;
        let (texts, offset) = read_assistant_text(path, from, 2 * 1024 * 1024);
        for t in &texts {
            let _ = store.add_raw_event(
                session,
                "assistant",
                "",
                &clean_value(&Value::String(t.clone()), self.settings.max_tool_chars),
                now_ms(),
            );
        }
        if offset != from {
            let _ = store.set_transcript_offset(session, offset as i64);
        }
        texts.len()
    }

    pub fn session_start(&self, body: &Value) -> Result<Value, BadPayload> {
        let b = base(body)?;
        let project = {
            let store = self.store.lock().unwrap();
            self.session(&store, &b);
            store
                .get_session(&b.session_id)
                .map(|s| s.project)
                .unwrap_or_default()
        };
        if let Some(f) = &self.on_session_start {
            f(&b.cwd);
        }
        let settings = self.settings_at(&b.cwd);
        let memory = if settings.context.rings {
            let focus = self.focus(&b.cwd, &b.session_id, &project, &settings.context);
            rings::select(
                &self.store.lock().unwrap(),
                &project,
                &settings.context,
                Some(&focus),
                None,
            )
            .text
        } else {
            build_context(&self.store.lock().unwrap(), &project, &settings.context)
        };
        let map = self.code_map_context(&b.cwd, settings.code_map.context_tokens);
        let off = if self.compressing {
            String::new()
        } else {
            NO_COMPRESSION.to_string()
        };
        let context = [memory, map, off]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        Ok(json!({ "context": context }))
    }

    /// What the session's work is about, for the context by rings (plan v5 step 5).
    fn focus(
        &self,
        cwd: &Path,
        session: &str,
        project: &str,
        opts: &crate::config::ContextSettings,
    ) -> rings::Focus {
        let tree = self.tree(cwd);
        let root = tree
            .as_ref()
            .map(|t| t.root.clone())
            .or_else(|| git_top_level(cwd));
        let from_memory = {
            let store = self.store.lock().unwrap();
            let branch = store
                .get_session(session)
                .and_then(|s| s.branch)
                .or_else(|| root.as_ref().and_then(|r| current_branch(r)));
            let branch = rings::work_branch(branch);
            let features = branch
                .as_deref()
                .map(|b| rings::branch_features(&store, project, b, None))
                .unwrap_or_default();
            (branch, features)
        };
        let (branch, features) = from_memory;
        // Lock order everywhere: a code map is never locked while the store is held.
        match &tree {
            Some(t) => {
                let changed = rings::changed_files(&t.root);
                let code = t.code.lock().unwrap();
                rings::make_focus(
                    branch,
                    features,
                    Some(&code),
                    &changed,
                    opts.related_features,
                )
            }
            None => rings::make_focus(branch, features, None, &[], opts.related_features),
        }
    }

    /// The feature map of the working tree, once it has been indexed.
    fn code_map_context(&self, cwd: &Path, tokens: usize) -> String {
        if tokens == 0 {
            return String::new();
        }
        let Some(tree) = self.tree(cwd) else {
            return String::new();
        };
        let code = tree.code.lock().unwrap();
        if !code.is_indexed() {
            return String::new();
        }
        let map = code.feature_map(tokens);
        if map.is_empty() {
            return String::new();
        }
        format!("# Code map of this repository (agent-memory)\nBefore searching files or writing new code, use the agent-memory tools: find (by words, Vietnamese and product terms included; mode feature for a feature and its history), info, impact.\n{map}")
    }

    pub fn prompt(&self, body: &Value) -> Result<Value, BadPayload> {
        let b = base(body)?;
        let prompt = str_field(body, "prompt")?;
        let store = self.store.lock().unwrap();
        self.session(&store, &b);
        if is_fully_private(prompt) {
            return Ok(json!({ "stored": false }));
        }
        let _ = store.add_prompt(&b.session_id, &scrub(prompt), now_ms());
        Ok(json!({ "stored": true }))
    }

    pub fn tool(&self, body: &Value) -> Result<Value, BadPayload> {
        let b = base(body)?;
        let tool = str_field(body, "tool_name")?;
        let input = body.get("tool_input").cloned().unwrap_or(Value::Null);
        let settings = self.settings_at(&b.cwd);
        // Lock order everywhere: a code map is never locked while the store is held.
        let touched = if EDITS.contains(&tool) {
            self.tree(&b.cwd).and_then(|tree| {
                let file = input
                    .get("file_path")
                    .or_else(|| input.get("notebook_path"))
                    .and_then(|v| v.as_str());
                let rel = file.and_then(|f| relative_in_root(&tree.root, &b.cwd, f))?;
                let repo = tree
                    .code
                    .lock()
                    .unwrap()
                    .repo
                    .to_string_lossy()
                    .into_owned();
                Some((repo, rel))
            })
        } else {
            None
        };
        let store = self.store.lock().unwrap();
        if EDITS.contains(&tool) {
            self.session(&store, &b);
            if let Some((repo, rel)) = &touched {
                let _ = store.touch(&b.session_id, repo, rel, "edit", None, now_ms());
            }
        }
        if is_skipped_tool(tool, &settings.skip_tools) {
            return Ok(json!({ "queued": false }));
        }
        // nothing would ever compress them: keep no raw tool input/output (#29)
        if !self.compressing {
            return Ok(
                json!({ "queued": false, "reason": "compression is off: no Claude API credentials" }),
            );
        }
        self.session(&store, &b);
        let max = settings.max_tool_chars;
        if let Some(path) = secret_file(&input, &settings.never_send) {
            // a secret file: record that it was touched, never what it holds
            let note = format!("[content of {path} withheld: secret file]");
            let _ = store.add_raw_event(&b.session_id, tool, &note, &note, now_ms());
        } else {
            let _ = store.add_raw_event(
                &b.session_id,
                tool,
                &clean_value(&input, max),
                &clean_value(
                    &strip_secret_lines(
                        body.get("tool_response").unwrap_or(&Value::Null),
                        &settings.never_send,
                    ),
                    max,
                ),
                now_ms(),
            );
        }
        if store.count_pending(Some(&b.session_id)) >= settings.batch_size as i64 {
            self.processor.kick();
        }
        Ok(json!({ "queued": true }))
    }

    pub fn pre_tool(&self, body: &Value) -> Result<Value, BadPayload> {
        let b = base(body)?;
        let tool = str_field(body, "tool_name")?;
        if !matches!(tool, "Edit" | "MultiEdit" | "Write") {
            return Ok(json!({ "output": null }));
        }
        let input_v = body.get("tool_input").cloned().unwrap_or(json!({}));
        let settings = self.settings_at(&b.cwd);
        let tree = self.tree(&b.cwd);
        let repo = tree
            .as_ref()
            .map(|t| t.code.lock().unwrap().repo.to_string_lossy().into_owned());
        let rel = tree.as_ref().and_then(|t| {
            input_v
                .get("file_path")
                .and_then(|v| v.as_str())
                .and_then(|f| relative_in_root(&t.root, &b.cwd, f))
        });
        let others = {
            let store = self.store.lock().unwrap();
            self.session(&store, &b);
            match (&repo, &rel) {
                (Some(repo), Some(r)) => {
                    store.others_on(repo, r, &b.session_id, 2 * 3_600_000, now_ms())
                }
                _ => Vec::new(),
            }
        };
        let Some(tree) = tree else {
            return Ok(json!({ "output": null }));
        };
        let code = tree.code.lock().unwrap();
        let root_s = code.root.to_string_lossy().into_owned();
        let notes: Vec<String> = others
            .iter()
            .map(|o| {
                let worktree = match &o.root {
                    Some(r) if *r != root_s => format!(", worktree {r}"),
                    _ => String::new(),
                };
                let what = if o.kind == "claim" { format!("claimed {}", o.path) } else { "edited this file".to_string() };
                let mins = ((now_ms() - o.at) as f64 / 60_000.0).round().max(1.0) as i64;
                let note = o.note.as_ref().map(|n| format!(": {n}")).unwrap_or_default();
                format!(
                    "- Another session ({}, branch {}{worktree}) {what} {mins} min ago{note}. Coordinate (work) to avoid conflicting changes.",
                    o.session_id.chars().take(8).collect::<String>(),
                    o.branch.as_deref().unwrap_or("?")
                )
            })
            .collect();
        let mut notes = notes;
        let mut keys: Vec<String> = others
            .iter()
            .map(|o| format!("other:{}", o.session_id))
            .collect();
        // teammates on other machines (agentmem/presence, read from the local ref)
        if let (true, Some(r)) = (settings.presence.enabled, &rel) {
            let root = tree.root.clone();
            let all = {
                let mut cache = self.presence.lock().unwrap();
                let fresh = cache
                    .get(&root)
                    .is_some_and(|(t, _)| t.elapsed().as_secs() < 60);
                if !fresh {
                    cache.insert(
                        root.clone(),
                        (
                            std::time::Instant::now(),
                            crate::memory::presence::read(&root, now_ms()),
                        ),
                    );
                }
                cache.get(&root).map(|(_, v)| v.clone()).unwrap_or_default()
            };
            let me = crate::memory::presence::machine_id(&root);
            for (p, w) in crate::memory::presence::others_on(&all, &me, r) {
                let mins = ((now_ms() - w.at) / 60_000).max(1);
                notes.push(format!(
                    "- {} on another machine {} this file {mins} min ago (branch {}){}. Coordinate before changing it.",
                    p.who,
                    if w.kind == "claim" { "claimed" } else { "edited" },
                    w.branch.as_deref().unwrap_or("?"),
                    w.note.as_ref().map(|n| format!(": {n}")).unwrap_or_default()
                ));
                keys.push(format!("remote:{}", p.id));
            }
        }
        let input: EditInput = serde_json::from_value(input_v).unwrap_or_default();
        let mut warned = self.warned.lock().unwrap();
        let set = warned.entry(b.session_id.clone()).or_default();
        let d = check_edit(
            &code,
            tool,
            &input,
            &b.cwd,
            &settings.guard.mode,
            settings.guard.impact_files,
            set,
            notes,
            keys,
        );
        Ok(match d {
            None => json!({ "output": null }),
            Some(d) => {
                // Letting an edit through never grants permission: no permissionDecision,
                // so the user's permission mode and ask rules still apply (#26).
                // Only a block is a decision (deny).
                let out = if d.allow {
                    json!({ "hookEventName": "PreToolUse", "additionalContext": d.message })
                } else {
                    json!({ "hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": d.message })
                };
                json!({ "output": { "hookSpecificOutput": out } })
            }
        })
    }

    pub fn stop(&self, body: &Value) -> Result<Value, BadPayload> {
        let b = base(body)?;
        let store = self.store.lock().unwrap();
        self.session(&store, &b);
        let read = self.read_transcript(
            &store,
            &b.session_id,
            body.get("transcript_path").and_then(|v| v.as_str()),
        );
        if store.count_pending(Some(&b.session_id)) > 0 {
            self.processor.kick();
        }
        Ok(json!({ "read": read }))
    }

    pub fn session_end(&self, body: &Value) -> Result<Value, BadPayload> {
        let b = base(body)?;
        let store = self.store.lock().unwrap();
        self.session(
            &store,
            &Base {
                claude_pid: None,
                ..b
            },
        );
        let b = base(body)?;
        self.read_transcript(
            &store,
            &b.session_id,
            body.get("transcript_path").and_then(|v| v.as_str()),
        );
        let _ = store.end_session(&b.session_id, now_ms());
        self.processor.request_summary(&b.session_id);
        self.processor.kick();
        Ok(json!({ "ok": true }))
    }

    /// History of these code-map features, for find_feature.
    pub fn history_text(&self, root: &Path, keys: &[String]) -> String {
        let store = self.store.lock().unwrap();
        let h = History::new(&store.db);
        let id = repo_id(root);
        keys.iter()
            .map(|k| {
                crate::memory::history::format_items(
                    &h.list(&id, None, None, Some(k), None, 8),
                    None,
                    false,
                )
            })
            .filter(|t| t != "No history yet.")
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

/// Every string in a tool response with lines of secret files withheld.
fn strip_secret_lines(v: &Value, extra: &[String]) -> Value {
    match v {
        Value::String(s) => {
            Value::String(crate::memory::secrets::strip_secret_file_lines(s, extra))
        }
        Value::Array(a) => Value::Array(a.iter().map(|x| strip_secret_lines(x, extra)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| (k.clone(), strip_secret_lines(x, extra)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// The secret file a tool call reads or writes, if any (file_path, or a word of a shell command).
fn secret_file(input: &Value, extra: &[String]) -> Option<String> {
    for k in ["file_path", "notebook_path", "path"] {
        if let Some(p) = input.get(k).and_then(|v| v.as_str()) {
            if never_send(p, extra) {
                return Some(p.to_string());
            }
        }
    }
    let cmd = input.get("command").and_then(|v| v.as_str()).unwrap_or("");
    cmd.split(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | ';' | '|' | '&' | '<' | '>'))
        .find(|w| !w.is_empty() && never_send(w, extra))
        .map(String::from)
}
