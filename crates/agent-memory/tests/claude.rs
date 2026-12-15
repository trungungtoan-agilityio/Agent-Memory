//! The Claude API client against a fake API: request shape, replies, errors.

use agent_memory::claude::{label, Claude, ClaudeCompressor, Sketch};
use agent_memory::memory::store::{Prompt, RawEvent};
use agent_memory::worker::compressor::{CompressError, Compressor};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

/// A fake API: answers each request with the next scripted (status, body); records requests.
type Seen = Arc<Mutex<Vec<(Vec<(String, String)>, Value)>>>;

fn fake_api(script: Vec<(u16, Value)>) -> (String, Seen) {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        let mut script = script.into_iter();
        for mut req in server.incoming_requests() {
            let headers = req
                .headers()
                .iter()
                .map(|h| {
                    (
                        h.field.as_str().to_string().to_lowercase(),
                        h.value.as_str().to_string(),
                    )
                })
                .collect();
            let mut body = String::new();
            req.as_reader().read_to_string(&mut body).unwrap();
            log.lock()
                .unwrap()
                .push((headers, serde_json::from_str(&body).unwrap_or(Value::Null)));
            let (status, reply) = script.next().unwrap_or((500, json!({})));
            let mut res =
                tiny_http::Response::from_string(reply.to_string()).with_status_code(status);
            if status == 429 {
                res = res.with_header(tiny_http::Header::from_bytes("retry-after", "0").unwrap());
            }
            let _ = req.respond(res);
        }
    });
    (format!("http://127.0.0.1:{port}"), seen)
}

/// The text of a string or of a list of text blocks.
fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    }
}

fn reply(v: Value) -> (u16, Value) {
    (
        200,
        json!({ "stop_reason": "end_turn", "content": [{ "type": "text", "text": v.to_string() }] }),
    )
}

fn event() -> RawEvent {
    RawEvent {
        id: 7,
        session_id: "s".into(),
        tool_name: "Edit".into(),
        input: "{}".into(),
        output: "ok".into(),
        created_at: 0,
    }
}

#[test]
fn compressor_sends_a_structured_request_and_cleans_the_answer() {
    let answer = json!({
        "observations": [{ "type": "change", "title": "T", "narrative": "N", "facts": [], "concepts": ["DB"], "files": [] }],
        "items": [{ "kind": "decision", "title": "Use FTS5", "status": "accepted", "summary": "", "details": { "context": "", "decision": "FTS5", "reasons": "no server", "alternatives": "", "symptom": "", "cause": "", "fix": "", "test": "" }, "files": [] }],
        "updates": [{ "id": 99, "status": "fixed", "note": "unknown id" }]
    });
    let (base, seen) = fake_api(vec![reply(answer)]);
    let c = ClaudeCompressor(Claude::with_key(&base, "sk-test", "claude-opus-5-5", "low"));
    let prompts = vec![Prompt {
        id: 1,
        session_id: "s".into(),
        prompt_number: 1,
        text: "add search".into(),
        created_at: 0,
    }];
    let r = c.observe(&prompts, &[event()], &[]).unwrap();
    assert_eq!(r.observations[0].concepts, ["db"]);
    assert_eq!(
        r.items[0].details,
        json!({ "decision": "FTS5", "reasons": "no server" })
    );
    assert!(r.updates.is_empty()); // not an open item
    let (headers, body) = seen.lock().unwrap()[0].clone();
    let h = |k: &str| {
        headers
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    assert_eq!(h("x-api-key"), "sk-test");
    assert_eq!(h("anthropic-version"), "2026-10-21");
    assert!(h("anthropic-beta").contains("server-side-fallback-2026-07-01"));
    assert_eq!(body["model"], "claude-opus-5-5");
    assert_eq!(body["fallbacks"], "default");
    assert_eq!(body["output_config"]["effort"], "low");
    assert_eq!(body["output_config"]["format"]["type"], "json_schema");
    assert_eq!(
        body["output_config"]["format"]["schema"]["additionalProperties"],
        false
    );
    assert!(text_of(&body["messages"][0]["content"]).contains("<tool_call id=\"7\" tool=\"Edit\">"));
    assert!(text_of(&body["system"])
        .starts_with("You keep the long-term memory of a coding assistant."));
}

#[test]
fn refusals_retries_and_errors() {
    let (base, _) = fake_api(vec![(
        200,
        json!({ "stop_reason": "refusal", "stop_details": { "category": "cyber" }, "content": [] }),
    )]);
    let c = ClaudeCompressor(Claude::with_key(&base, "k", "m", "low"));
    assert!(
        matches!(c.observe(&[], &[event()], &[]), Err(CompressError::Refused(cat)) if cat == "cyber")
    );

    let ok = json!({ "observations": [], "items": [], "updates": [] });
    let (base, seen) = fake_api(vec![
        (429, json!({ "error": { "message": "slow down" } })),
        reply(ok),
    ]);
    let c = ClaudeCompressor(Claude::with_key(&base, "k", "m", "low"));
    assert!(c.observe(&[], &[event()], &[]).is_ok());
    assert_eq!(seen.lock().unwrap().len(), 2); // retried once

    let (base, _) = fake_api(vec![(400, json!({ "error": { "message": "bad model" } }))]);
    let c = ClaudeCompressor(Claude::with_key(&base, "k", "m", "low"));
    match c.observe(&[], &[event()], &[]) {
        Err(CompressError::Failed(m)) => assert_eq!(m, "Claude API 400: bad model"),
        other => panic!("{other:?}"),
    }
    assert!(c.observe(&[], &[], &[]).unwrap().observations.is_empty()); // nothing to send, no call
    assert!(c.summarize(&[], &[]).unwrap().is_none());
}

#[test]
fn labeler_drops_unknown_keys_and_empty_terms() {
    let answer = json!({
        "features": [{ "key": "receipt", "name": "Receipts", "aliases": ["phiếu thu"], "summary": "s" }, { "key": "invented", "name": "X", "aliases": [], "summary": "" }],
        "glossary": [{ "term": "phiếu thu", "code": ["receipt"] }, { "term": " ", "code": ["x"] }]
    });
    let (base, seen) = fake_api(vec![reply(answer)]);
    let claude = Claude::with_key(&base, "k", "claude-opus-5-5", "low");
    let sketch = Sketch {
        key: "receipt".into(),
        paths: vec!["src/receipts/a.ts".into()],
        symbols: vec!["ReceiptService".into()],
        routes: vec![],
        events: vec![],
    };
    let (features, glossary) = label(&claude, "Vietnamese", &[sketch]).unwrap();
    assert_eq!(
        features.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
        ["receipt"]
    );
    assert_eq!(glossary.len(), 1);
    let body = seen.lock().unwrap()[0].1.clone();
    assert!(text_of(&body["system"]).contains("in Vietnamese and in product terms"));
    assert!(text_of(&body["messages"][0]["content"]).starts_with("<feature key=\"receipt\">"));
}

#[test]
fn worker_processor_stores_what_claude_answers() {
    use agent_memory::config::Settings;
    use agent_memory::memory::store::Store;
    use agent_memory::worker::ingest::Ingest;
    use agent_memory::worker::processor::{Processor, ProcessorHandle};
    let obs = json!({ "observations": [{ "type": "bugfix", "title": "Fixed rounding", "narrative": "Rounded after tax.", "facts": ["money.ts"], "concepts": ["money"], "files": ["src/money.ts"] }], "items": [], "updates": [] });
    let summary = json!({ "request": "fix totals", "investigated": "money", "learned": "round late", "completed": "fix", "next_steps": "" });
    let (base, seen) = fake_api(vec![reply(obs), reply(summary)]);
    let dir = std::env::temp_dir().join(format!("am-claude-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("m.db");
    let ing = Ingest::new(
        Store::open(&db).unwrap(),
        Settings::default(),
        None,
        ProcessorHandle::detached(),
    );
    ing.prompt(&json!({ "session_id": "s", "cwd": "/tmp/shop", "prompt": "fix totals" }))
        .ok()
        .unwrap();
    ing.tool(&json!({ "session_id": "s", "cwd": "/tmp/shop", "tool_name": "Edit", "tool_input": {}, "tool_response": "ok" })).ok().unwrap();
    let p = Processor {
        store: Store::open(&db).unwrap(),
        compressor: Some(Arc::new(ClaudeCompressor(Claude::with_key(
            &base,
            "k",
            "claude-opus-5-5",
            "low",
        )))),
        batch_size: 10,
        max_attempts: 3,
        context: None,
        log: Arc::new(|_| {}),
        queue: Default::default(),
        served: Default::default(),
        last_poll: Default::default(),
    };
    assert!(p.step());
    p.summarize("s");
    let o = p.store.observations_for_session("s");
    assert_eq!(
        (o[0].kind.as_str(), o[0].title.as_str()),
        ("bugfix", "Fixed rounding")
    );
    assert_eq!(
        p.store.recent_summaries(Some("shop"), 5)[0].learned,
        "round late"
    );
    assert!(
        text_of(&seen.lock().unwrap()[0].1["messages"][0]["content"])
            .contains("<request n=\"1\">\nfix totals\n</request>")
    );
}

#[test]
fn haiku_without_fallbacks_usage_is_counted_and_capped() {
    let empty = json!({ "observations": [], "items": [], "updates": [] });
    let mut ok = reply(empty.clone());
    ok.1["usage"] =
        json!({ "input_tokens": 1200, "output_tokens": 300, "cache_read_input_tokens": 100 });
    let (base, seen) = fake_api(vec![ok.clone(), ok]);
    let usage = std::env::temp_dir().join(format!("am-usage-claude-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&usage);
    let mut claude = Claude::with_key(&base, "k", "claude-haiku-5-5", "low");
    claude.usage_file = Some(usage.clone());
    claude.daily_limit = 1500;
    let c = ClaudeCompressor(claude);
    c.observe(&[], &[event()], &[]).unwrap();
    // Haiku has no server-side fallbacks: neither the field nor the beta header is sent (#28)
    let (headers, body) = seen.lock().unwrap()[0].clone();
    assert!(body.get("fallbacks").is_none(), "{body}");
    assert!(!headers
        .iter()
        .any(|(k, v)| k == "anthropic-beta" && v.contains("server-side-fallback")));
    assert_eq!(body["model"], "claude-haiku-5-5");
    assert_eq!(
        agent_memory::memory::usage::used_today(&usage),
        (1300, 300, 1)
    );
    // the limit (1,500) is reached: the next batch waits without calling the API
    match c.observe(&[], &[event()], &[]) {
        Err(CompressError::Later(m)) => assert!(m.contains("daily token limit")),
        other => panic!(
            "expected Later, got {:?}",
            other.map(|_| ()).map_err(|e| e.to_string())
        ),
    }
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert!(
        agent_memory::claude::has_fallbacks("claude-opus-5-5")
            && agent_memory::claude::has_fallbacks("claude-sonnet-5-5")
    );
    assert!(!agent_memory::claude::has_fallbacks("claude-haiku-5-5"));
}

struct Repo(std::path::PathBuf);
impl agent_memory::worker::processor::HistoryContext for Repo {
    fn place(
        &self,
        _s: &agent_memory::memory::store::Session,
    ) -> Option<agent_memory::worker::processor::Place> {
        Some(agent_memory::worker::processor::Place {
            repo_id: "r".into(),
            root: self.0.to_string_lossy().into(),
            branch: None,
            commit: None,
        })
    }
    fn feature_of(&self, _root: &str, _files: &[String]) -> Option<String> {
        None
    }
}

#[test]
fn the_repository_settings_choose_model_and_batch_size() {
    use agent_memory::memory::store::Store;
    use agent_memory::worker::ingest::Ingest;
    use agent_memory::worker::processor::{Processor, ProcessorHandle};
    let dir = std::env::temp_dir().join(format!("am-repo-settings-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".agentmem")).unwrap();
    std::fs::write(
        dir.join(".agentmem/config.json"),
        r#"{ "model": "claude-sonnet-5-5", "effort": "medium", "batchSize": 2 }"#,
    )
    .unwrap();
    let db = dir.join("m.db");
    let ing = Ingest::new(
        Store::open(&db).unwrap(),
        agent_memory::config::Settings::default(),
        None,
        ProcessorHandle::detached(),
    );
    // three different files (identical calls would be sent once)
    for n in 0..3 {
        ing.tool(&json!({ "session_id": "s", "cwd": "/tmp/x", "tool_name": "Edit", "tool_input": { "file_path": format!("src/f{n}.ts") }, "tool_response": "ok" })).ok().unwrap();
    }
    let empty = json!({ "observations": [], "items": [], "updates": [] });
    let (base, seen) = fake_api(vec![reply(empty.clone()), reply(empty)]);
    let p = Processor {
        store: Store::open(&db).unwrap(),
        compressor: Some(Arc::new(ClaudeCompressor(Claude::with_key(
            &base,
            "k",
            "claude-haiku-5-5",
            "low",
        )))),
        batch_size: 10,
        max_attempts: 3,
        context: Some(Arc::new(Repo(dir.clone()))),
        log: Arc::new(|_| {}),
        queue: Default::default(),
        served: Default::default(),
        last_poll: Default::default(),
    };
    assert!(p.step());
    let (_, body) = seen.lock().unwrap()[0].clone();
    assert_eq!(
        (
            body["model"].as_str(),
            body["output_config"]["effort"].as_str()
        ),
        (Some("claude-sonnet-5-5"), Some("medium"))
    );
    assert_eq!(body["fallbacks"], "default", "Sonnet 5.5 has fallbacks");
    let calls = text_of(&body["messages"][0]["content"])
        .matches("<tool_call ")
        .count();
    assert_eq!(calls, 2, "the team's batch size");
}

#[test]
fn without_credentials_nothing_raw_is_kept() {
    use agent_memory::memory::store::Store;
    use agent_memory::worker::ingest::{Ingest, NO_COMPRESSION};
    use agent_memory::worker::processor::ProcessorHandle;
    let db = std::env::temp_dir().join(format!("am-nocred-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&db);
    let mut ing = Ingest::new(
        Store::open(&db).unwrap(),
        agent_memory::config::Settings::default(),
        None,
        ProcessorHandle::detached(),
    );
    ing.compressing = false;
    let r = ing.tool(&json!({ "session_id": "s", "cwd": "/tmp/x", "tool_name": "Bash", "tool_input": { "command": "ls" }, "tool_response": "a b" })).ok().unwrap();
    assert_eq!(r["queued"], false);
    assert_eq!(Store::open(&db).unwrap().count_pending(None), 0);
    let ctx = ing
        .session_start(&json!({ "session_id": "s", "cwd": "/tmp/x" }))
        .ok()
        .unwrap();
    assert!(ctx["context"].as_str().unwrap().contains(NO_COMPRESSION));
}

#[test]
fn system_prompt_and_open_items_are_cached() {
    use agent_memory::memory::history::Item;
    let empty = json!({ "observations": [], "items": [], "updates": [] });
    let mut ok = reply(empty);
    ok.1["usage"] = json!({ "input_tokens": 100, "output_tokens": 20, "cache_read_input_tokens": 900, "cache_creation_input_tokens": 0 });
    let (base, seen) = fake_api(vec![ok]);
    let usage = std::env::temp_dir().join(format!("am-usage-cache-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&usage);
    let mut claude = Claude::with_key(&base, "k", "claude-haiku-5-5", "low");
    claude.usage_file = Some(usage.clone());
    let open = vec![Item {
        id: 3,
        uid: "u".into(),
        repo_id: "r".into(),
        kind: "feature".into(),
        title: "Receipt PDF".into(),
        status: "in_progress".into(),
        feature: None,
        summary: String::new(),
        details: json!({}),
        files: vec![],
        branch: None,
        commits: vec![],
        created_at: 0,
        updated_at: 0,
        version: 1,
        pinned: false,
        used_at: None,
        deleted_at: None,
    }];
    ClaudeCompressor(claude)
        .observe(&[], &[event()], &open)
        .unwrap();
    let body = seen.lock().unwrap()[0].1.clone();
    assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
    let blocks = body["messages"][0]["content"].as_array().unwrap();
    assert!(blocks[0]["text"]
        .as_str()
        .unwrap()
        .starts_with("<open_items>"));
    assert_eq!(
        blocks[0]["cache_control"]["type"], "ephemeral",
        "open items end the cached prefix"
    );
    assert!(blocks[1].get("cache_control").is_none());
    assert!(blocks[1]["text"]
        .as_str()
        .unwrap()
        .contains("<tool_call id=\"7\""));
    assert_eq!(agent_memory::memory::usage::cache_today(&usage), (900, 0));
    assert_eq!(agent_memory::memory::usage::used_today(&usage).0, 1000);
}

/// A fake API with Message Batches: direct calls answer at once; a batch ends on its second poll.
fn fake_batches(fail_one: bool) -> (String, Arc<Mutex<Vec<String>>>) {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let base = format!("http://127.0.0.1:{port}");
    let log = Arc::new(Mutex::new(Vec::new()));
    let (seen, b2) = (log.clone(), base.clone());
    std::thread::spawn(move || {
        let ok = |n: usize| json!({ "stop_reason": "end_turn", "content": [{ "type": "text", "text": json!({ "observations": [{ "type": "change", "title": format!("Done {n}"), "narrative": "N", "facts": [], "concepts": [], "files": [] }], "items": [], "updates": [] }).to_string() }] });
        let mut ids: Vec<String> = Vec::new();
        let mut polls = 0;
        for mut req in server.incoming_requests() {
            let mut body = String::new();
            req.as_reader().read_to_string(&mut body).unwrap();
            let (m, url) = (req.method().to_string(), req.url().to_string());
            seen.lock().unwrap().push(format!("{m} {url}"));
            let reply = if url == "/v1/messages" {
                ok(0).to_string()
            } else if m == "POST" && url == "/v1/messages/batches" {
                let v: Value = serde_json::from_str(&body).unwrap();
                ids = v["requests"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| r["custom_id"].as_str().unwrap().to_string())
                    .collect();
                json!({ "id": "msgbatch_1", "processing_status": "in_progress" }).to_string()
            } else if url == "/v1/messages/batches/msgbatch_1" {
                polls += 1;
                let status = if polls >= 2 { "ended" } else { "in_progress" };
                json!({ "id": "msgbatch_1", "processing_status": status, "results_url": format!("{b2}/results/msgbatch_1") }).to_string()
            } else if url == "/results/msgbatch_1" {
                ids.iter().enumerate().map(|(n, id)| {
                    if fail_one && n == 1 {
                        json!({ "custom_id": id, "result": { "type": "errored", "error": { "type": "error", "error": { "type": "overloaded_error", "message": "overloaded" } } } }).to_string()
                    } else {
                        json!({ "custom_id": id, "result": { "type": "succeeded", "message": ok(n + 1) } }).to_string()
                    }
                }).collect::<Vec<_>>().join("\n")
            } else {
                "{}".into()
            };
            let _ = req.respond(tiny_http::Response::from_string(reply));
        }
    });
    (base, log)
}

#[test]
fn running_sessions_go_direct_ended_ones_go_in_a_batch() {
    use agent_memory::memory::store::Store;
    use agent_memory::worker::ingest::Ingest;
    use agent_memory::worker::processor::{Processor, ProcessorHandle, QueueSettings};
    let dir = std::env::temp_dir().join(format!("am-batch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("m.db");
    let ing = Ingest::new(
        Store::open(&db).unwrap(),
        agent_memory::config::Settings::default(),
        None,
        ProcessorHandle::detached(),
    );
    for s in ["live", "done1", "done2", "done3"] {
        ing.tool(&json!({ "session_id": s, "cwd": "/tmp/x", "tool_name": "Edit", "tool_input": {}, "tool_response": "ok" })).ok().unwrap();
        if s != "live" {
            ing.session_end(&json!({ "session_id": s, "cwd": "/tmp/x" }))
                .ok()
                .unwrap();
        }
    }
    let (base, seen) = fake_batches(true);
    let p = Processor {
        store: Store::open(&db).unwrap(),
        compressor: Some(Arc::new(ClaudeCompressor(Claude::with_key(
            &base,
            "k",
            "claude-haiku-5-5",
            "low",
        )))),
        batch_size: 10,
        max_attempts: 3,
        context: None,
        log: Arc::new(|_| {}),
        queue: QueueSettings {
            batch_min: 2,
            poll_ms: 0,
            ..Default::default()
        },
        served: Default::default(),
        last_poll: Default::default(),
    };
    // the running session is compressed at once, directly
    assert!(p.step());
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|s| *s == "POST /v1/messages")
            .count(),
        1
    );
    // the ended sessions wait for one batch
    assert!(!p.step());
    assert!(seen
        .lock()
        .unwrap()
        .contains(&"POST /v1/messages/batches".to_string()));
    assert_eq!(p.store.count_pending(None), 0, "batched, not pending");
    // first poll: still running; second: ended, results stored
    assert!(!p.step());
    assert_eq!(p.store.recent_observations(None, 10).len(), 1);
    assert!(!p.step());
    let titles: Vec<String> = p
        .store
        .recent_observations(None, 10)
        .into_iter()
        .map(|o| o.title)
        .collect();
    assert_eq!(titles.len(), 3, "{titles:?}");
    // the errored request goes back to the queue (attempt counted) instead of being lost
    assert_eq!(p.store.count_pending(None), 1);
    assert!(p.store.open_batches().is_empty());
}
