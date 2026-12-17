//! Worker and memory commands of the CLI (same names as the TypeScript CLI).

use crate::code::git::{current_branch, git_top_level, repo_id};
use crate::config::{ensure_home, load_settings};
use crate::hook::{spawn_worker, worker_up};
use crate::memory::context::{build_context, project_for};
use crate::memory::git_sync::sync_repo;
use crate::memory::history::{export_markdown, format_items, History, ITEM_KINDS};
use crate::memory::record;
use crate::memory::rings;
use crate::memory::store::{now_ms, MemoryKind, SearchOptions, Store};
use crate::memory::team::{By, TeamFiles};
use std::time::Duration;

fn open_store() -> Result<Store, String> {
    let home = ensure_home().map_err(|e| e.to_string())?;
    Store::open(&home.join("agent-memory.db")).map_err(|e| e.to_string())
}

fn git_root() -> Result<std::path::PathBuf, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    git_top_level(&cwd).ok_or_else(|| "not inside a git working tree".to_string())
}

pub fn run(cmd: &str, rest: &[String]) -> Result<(), String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    match cmd {
        "start" => {
            let s = load_settings()?;
            if worker_up(s.port, Duration::from_millis(1500)) {
                println!("already running on http://127.0.0.1:{}", s.port);
            } else {
                spawn_worker()?;
                println!(
                    "starting worker on http://127.0.0.1:{} (log: {})",
                    s.port,
                    ensure_home()
                        .map_err(|e| e.to_string())?
                        .join("worker.log")
                        .display()
                );
            }
        }
        "stop" => {
            let pid_file = ensure_home().map_err(|e| e.to_string())?.join("worker.pid");
            let Ok(pid) = std::fs::read_to_string(&pid_file) else {
                println!("worker is not running");
                return Ok(());
            };
            let pid = pid.trim();
            #[cfg(unix)]
            let ok = std::process::Command::new("kill")
                .arg(pid)
                .status()
                .is_ok_and(|s| s.success());
            #[cfg(windows)]
            let ok = std::process::Command::new("taskkill")
                .args(["/PID", pid, "/F"])
                .status()
                .is_ok_and(|s| s.success());
            let _ = std::fs::remove_file(pid_file);
            println!(
                "{}",
                if ok {
                    "worker stopped"
                } else {
                    "worker was not running"
                }
            );
        }
        "status" => {
            let s = load_settings()?;
            if !worker_up(s.port, Duration::from_millis(1500)) {
                println!("worker: not running");
            } else {
                let stats = crate::http::get(s.port, "/api/stats", Duration::from_secs(5))
                    .map(|r| r.body)
                    .unwrap_or_default();
                let pretty = serde_json::from_str::<serde_json::Value>(&stats)
                    .ok()
                    .and_then(|v| serde_json::to_string_pretty(&v).ok())
                    .unwrap_or(stats);
                let token = crate::auth::read_token().unwrap_or_default();
                println!(
                    "worker: running on http://127.0.0.1:{}\nviewer: http://127.0.0.1:{}/#token={token}\n{pretty}",
                    s.port, s.port
                );
                let health = crate::http::get(s.port, "/health", Duration::from_secs(5))
                    .map(|r| r.body)
                    .unwrap_or_default();
                let compressing = serde_json::from_str::<serde_json::Value>(&health)
                    .ok()
                    .and_then(|v| v["compressing"].as_bool())
                    .unwrap_or(true);
                let home = ensure_home().map_err(|e| e.to_string())?;
                let (i, o, r) =
                    crate::memory::usage::used_today(&crate::memory::usage::usage_path(&home));
                if compressing {
                    let limit = if s.daily_token_limit == 0 {
                        "no limit".to_string()
                    } else {
                        format!("limit {}", s.daily_token_limit)
                    };
                    println!("compression: on ({}, effort {}); today {r} requests, {} tokens in, {o} out ({limit})", s.model, s.effort, i);
                    let (cr, cw) =
                        crate::memory::usage::cache_today(&crate::memory::usage::usage_path(&home));
                    if let Ok(store) = open_store() {
                        let batched: usize = store.open_batches().len();
                        println!(
                            "queue: {} events waiting, {batched} batches running",
                            store.count_pending(None)
                        );
                    }
                    if let Some(pct) = (cr * 100).checked_div(i) {
                        println!("prompt cache: {cr} input tokens read from cache ({pct}%), {cw} written");
                    }
                } else {
                    println!("compression: OFF — the worker has no ANTHROPIC_API_KEY or ANTHROPIC_AUTH_TOKEN, so tool calls are not stored.\n  A Claude subscription alone does not give API access: create an API key (console.anthropic.com), export ANTHROPIC_API_KEY, then: agent-memory stop && agent-memory start");
                }
            }
        }
        "context" => {
            let flag = |f: &str| rest.iter().any(|a| a == f);
            let mut dir = cwd;
            let mut sessions = 20usize;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--sessions" => {
                        i += 1;
                        sessions = rest
                            .get(i)
                            .and_then(|n| n.parse().ok())
                            .ok_or("--sessions needs a number")?;
                    }
                    a if a.starts_with("--") => {}
                    a => dir = std::path::PathBuf::from(a),
                }
                i += 1;
            }
            let settings = crate::config::settings_for(crate::config::tree_root(&dir).as_deref())?;
            let store = open_store()?;
            let project = project_for(&dir);
            let rings_on = flag("--rings") || (settings.context.rings && !flag("--recent"));
            // the code map, when this folder has been indexed
            let root = git_top_level(&dir);
            let code = match &root {
                Some(r) => {
                    let home = ensure_home().map_err(|e| e.to_string())?;
                    crate::code::service::CodeService::open(r, &home)
                        .ok()
                        .filter(|c| c.is_indexed())
                }
                None => None,
            };
            if flag("--compare") {
                let rows =
                    rings::compare(&store, &project, &settings.context, sessions, code.as_ref());
                if flag("--json") {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&rows).map_err(|e| e.to_string())?
                    );
                } else {
                    println!("{}", rings::format_compare(&rows));
                }
                return Ok(());
            }
            let text = if rings_on {
                let branch = root.as_ref().and_then(|r| current_branch(r));
                let branch = rings::work_branch(branch);
                let from_memory = branch
                    .as_deref()
                    .map(|b| rings::branch_features(&store, &project, b, None))
                    .unwrap_or_default();
                let changed = root
                    .as_ref()
                    .map(|r| rings::changed_files(r))
                    .unwrap_or_default();
                let focus = rings::make_focus(
                    branch,
                    from_memory,
                    code.as_ref(),
                    &changed,
                    settings.context.related_features,
                );
                let sel = rings::select(&store, &project, &settings.context, Some(&focus), None);
                if flag("--json") {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "focus": focus, "tokens": sel.tokens, "picked": sel.picked, "text": sel.text
                        }))
                        .map_err(|e| e.to_string())?
                    );
                    return Ok(());
                }
                sel.text
            } else {
                build_context(&store, &project, &settings.context)
            };
            println!(
                "{}",
                if text.is_empty() {
                    "(no memory yet)".to_string()
                } else {
                    text
                }
            );
        }
        "search" => {
            let store = open_store()?;
            let q = rest.join(" ");
            let found = store.search_observations(&SearchOptions {
                query: Some(&q),
                project: Some(&project_for(&cwd)),
                kind: None,
                limit: 20,
            });
            for o in &found {
                println!("#{} [{}] {}", o.id, o.kind, o.title);
            }
            if found.is_empty() {
                println!("nothing found");
            }
        }
        "history" | "sync" | "export" => {
            let root = git_root()?;
            let store = open_store()?;
            let h = History::new(&store.db);
            let id = repo_id(&root);
            match cmd {
                "sync" => {
                    let (added, merged, _) = sync_repo(&h, &root, now_ms());
                    println!("{added} new commits, {merged} items marked merged/fixed");
                }
                "export" => {
                    let dir = rest
                        .first()
                        .map(std::path::PathBuf::from)
                        .unwrap_or_else(|| root.join(".agentmem").join("docs"));
                    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                    for (name, body) in export_markdown(&h, &id) {
                        std::fs::write(dir.join(name), body).map_err(|e| e.to_string())?;
                    }
                    println!(
                        "wrote FEATURES.md, DECISIONS.md, BUGS.md to {}",
                        dir.display()
                    );
                }
                _ => {
                    let (kind, words) = match rest.first() {
                        Some(k) if ITEM_KINDS.contains(&k.as_str()) => {
                            (Some(k.as_str()), rest[1..].join(" "))
                        }
                        _ => (None, rest.join(" ")),
                    };
                    let q = (!words.is_empty()).then_some(words.as_str());
                    println!(
                        "{}",
                        format_items(&h.list(&id, kind, None, None, q, 30), Some(&h), true)
                    );
                }
            }
        }
        "purge" => {
            // agent-memory purge [--days N] [--all]
            let days = rest
                .iter()
                .position(|a| a == "--days")
                .and_then(|i| rest.get(i + 1))
                .map(|d| {
                    d.parse::<i64>()
                        .map_err(|_| "--days needs a number".to_string())
                })
                .transpose()?
                .unwrap_or(load_settings()?.raw_retention_days);
            let everything = rest.iter().any(|a| a == "--all");
            let store = open_store()?;
            let (events, prompts) = store.purge_raw(days, now_ms(), everything);
            store.vacuum();
            println!(
                "deleted {events} raw tool events and {prompts} prompts older than {days} days{}",
                if everything {
                    " (including pending ones)"
                } else {
                    " (already compressed; ended sessions)"
                }
            );
        }
        "forget" | "restore" | "pin" | "unpin" => {
            let usage = format!("usage: agent-memory {cmd} <observation|item> <id>");
            let kind = rest
                .first()
                .and_then(|k| MemoryKind::parse(k))
                .ok_or(usage.clone())?;
            let id: i64 = rest.get(1).and_then(|i| i.parse().ok()).ok_or(usage)?;
            let store = open_store()?;
            let ok = match cmd {
                "forget" => store.forget(kind, id, now_ms()),
                "restore" => store.restore(kind, id, now_ms()),
                c => store.set_pinned(kind, id, c == "pin"),
            };
            println!(
                "{}",
                if ok {
                    format!("{cmd}: {} #{id}", rest[0])
                } else {
                    format!("nothing changed: no such {} #{id}", rest[0])
                }
            );
            if ok && kind == MemoryKind::Item {
                if let Some(root) = git_top_level(&cwd) {
                    let team = TeamFiles::new(&root);
                    if team.enabled() {
                        team.export_from(
                            &History::new(&store.db),
                            &repo_id(&root),
                            Some(&[id]),
                            By::Person,
                        );
                    }
                }
            }
        }
        "record" | "decide" | "bug" | "update" => {
            let root = git_root()?;
            let store = open_store()?;
            let h = History::new(&store.db);
            let (words, flags) = parse_flags(rest)?;
            let flag = |k: &str| flags.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
            let files: Vec<String> = flag("files")
                .map(|f| {
                    f.split(',')
                        .map(|x| x.trim().to_string())
                        .filter(|x| !x.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            if cmd == "update" {
                let target = words.join(" ");
                if target.is_empty() {
                    return Err("usage: agent-memory update <id|uid|title> [--status s] [--note text] [--files a,b]".into());
                }
                let it = record::update(
                    &h,
                    &root,
                    By::Person,
                    &target,
                    flag("status").as_deref(),
                    &flag("note").unwrap_or_default(),
                    &files,
                    None,
                    now_ms(),
                )?;
                println!("updated:\n{}", format_items(&[it], Some(&h), true));
                return Ok(());
            }
            let (kind, title) = match cmd {
                "decide" => ("decision".to_string(), words.join(" ")),
                "bug" => ("bug".to_string(), words.join(" ")),
                _ => (
                    words.first().cloned().unwrap_or_default(),
                    words.get(1..).unwrap_or(&[]).join(" "),
                ),
            };
            let mut details = serde_json::Map::new();
            for (k, v) in &flags {
                if !matches!(
                    k.as_str(),
                    "status" | "summary" | "feature" | "files" | "force" | "note"
                ) {
                    details.insert(k.clone(), serde_json::Value::String(v.clone()));
                }
            }
            let n = record::NewItem {
                kind,
                title,
                status: flag("status"),
                summary: flag("summary").unwrap_or_default(),
                feature: flag("feature"),
                details,
                files,
            };
            match record::create(
                &h,
                &root,
                By::Person,
                &n,
                None,
                flag("force").is_some(),
                now_ms(),
            )? {
                record::Recorded::Created(it) => {
                    println!("recorded:\n{}", format_items(&[it], Some(&h), false));
                }
                record::Recorded::Duplicate(it) => {
                    println!("already recorded (use: agent-memory update {} --note …, or --force for a new one):\n{}", it.id, format_items(std::slice::from_ref(&it), Some(&h), false));
                }
            }
        }
        "review" => {
            let root = git_root()?;
            let team = TeamFiles::new(&root);
            if !team.enabled() {
                return Err("no .agentmem folder here; run: agent-memory team init".into());
            }
            let pending = team.pending();
            let pick = |args: &[String]| -> Result<Vec<String>, String> {
                if args.iter().any(|a| a == "all") {
                    return Ok(pending.iter().map(|p| p.record.uid.clone()).collect());
                }
                args.iter()
                    .map(|a| {
                        let hits: Vec<&str> = pending
                            .iter()
                            .map(|p| p.record.uid.as_str())
                            .filter(|u| u.starts_with(a.as_str()))
                            .collect();
                        match hits.as_slice() {
                            [one] => Ok(one.to_string()),
                            [] => Err(format!("nothing in the inbox starts with {a}")),
                            _ => Err(format!(
                                "{a} matches {} items; give more of the id",
                                hits.len()
                            )),
                        }
                    })
                    .collect()
            };
            match rest.first().map(String::as_str) {
                None | Some("list") => {
                    if pending.is_empty() {
                        println!(
                            "inbox is empty{}",
                            if team.review {
                                ""
                            } else {
                                " (review is off: set \"team\": { \"review\": true } in .agentmem/config.json)"
                            }
                        );
                    }
                    for p in &pending {
                        let r = &p.record;
                        println!(
                            "{}  {} [{}] {}{}{}",
                            &r.uid[..r.uid.len().min(14)],
                            r.kind,
                            r.status,
                            r.title,
                            if p.update {
                                "  (update of a shared item)"
                            } else {
                                "  (new)"
                            },
                            p.same_as
                                .as_ref()
                                .map(|u| format!("  same title as {}", &u[..u.len().min(14)]))
                                .unwrap_or_default()
                        );
                        if !r.summary.is_empty() {
                            println!("    {}", r.summary.lines().next().unwrap_or(""));
                        }
                        if let Some(o) = r.details.as_object() {
                            for (k, v) in o {
                                println!(
                                    "    {k}: {}",
                                    v.as_str().unwrap_or("").lines().next().unwrap_or("")
                                );
                            }
                        }
                    }
                    if !pending.is_empty() {
                        println!("\nagent-memory review accept <id…|all> | reject <id…>");
                    }
                }
                Some("accept") => {
                    let uids = pick(&rest[1..])?;
                    for u in &uids {
                        team.accept(u).map_err(|e| e.to_string())?;
                    }
                    println!(
                        "accepted {} item(s) into .agentmem/history; commit it",
                        uids.len()
                    );
                }
                Some("reject") => {
                    let uids = pick(&rest[1..])?;
                    let store = open_store()?;
                    let h = History::new(&store.db);
                    let shared: Vec<String> =
                        team.read_items().into_iter().map(|r| r.uid).collect();
                    for u in &uids {
                        team.reject(u).map_err(|e| e.to_string())?;
                        // never shared: forget it here too, so it is not proposed again
                        if !shared.contains(u) {
                            if let Some(it) = h.by_uid(u) {
                                store.forget(MemoryKind::Item, it.id, now_ms());
                            }
                        }
                    }
                    println!("rejected {} item(s)", uids.len());
                }
                _ => {
                    return Err(
                        "usage: agent-memory review [list] | accept <id…|all> | reject <id…|all>"
                            .into(),
                    )
                }
            }
        }
        "presence" => {
            use crate::memory::presence;
            let root = git_root()?;
            let id = presence::machine_id(&root);
            let now = now_ms();
            match rest.first().map(String::as_str) {
                Some("push") => {
                    let store = open_store()?;
                    let key = crate::code::git::repo_key(&root)
                        .to_string_lossy()
                        .into_owned();
                    let me = presence::Presence {
                        id: id.clone(),
                        who: presence::who(&root, &id),
                        updated_at: now,
                        work: presence::local_work(&store, &key, now),
                    };
                    presence::publish(&root, &me, now)?;
                    println!(
                        "published {} entries to {} as {}",
                        me.work.len(),
                        presence::BRANCH,
                        me.who
                    );
                }
                None | Some("show") => {
                    presence::fetch(&root)?;
                    let text = presence::format(&presence::read(&root, now), &id, now);
                    println!(
                        "{}",
                        if text.is_empty() {
                            "nobody else is working on this repository".to_string()
                        } else {
                            text.trim().to_string()
                        }
                    );
                }
                _ => return Err("usage: agent-memory presence [show|push]".into()),
            }
        }
        "github" => {
            if rest.first().map(String::as_str) != Some("sync") {
                return Err("usage: agent-memory github sync".into());
            }
            let root = git_root()?;
            let settings = crate::config::settings_for(Some(&root))?;
            let gh = crate::memory::github::GitHub::for_repo(&root)?;
            let store = open_store()?;
            let h = History::new(&store.db);
            let home = ensure_home().map_err(|e| e.to_string())?;
            let r = crate::memory::github::sync(
                &h,
                &root,
                &gh,
                &home,
                &settings.github.bug_labels,
                now_ms(),
            )?;
            let team = TeamFiles::new(&root);
            if team.enabled() && !r.changed.is_empty() {
                team.export_from(&h, &repo_id(&root), Some(&r.changed), By::Agent);
            }
            println!(
                "{}/{}: {} merged pull requests ({} items marked merged/fixed, {} recorded), issues: {} new, {} changed",
                gh.owner, gh.repo, r.pull_requests, r.items_merged, r.items_recorded, r.issues_new, r.issues_changed
            );
        }
        "team" => {
            let root = git_root()?;
            let team = TeamFiles::new(&root);
            let store = open_store()?;
            let h = History::new(&store.db);
            let id = repo_id(&root);
            match rest.first().map(String::as_str) {
                Some("init") => {
                    let home = ensure_home().map_err(|e| e.to_string())?;
                    // before .agentmem exists, the glossary and labels are the personal ones
                    let personal = crate::code::service::CodeService::open(&root, &home)?;
                    let entries = personal.glossary.all();
                    let labels: indexmap::IndexMap<String, crate::code::features::Label> = personal
                        .features()
                        .into_iter()
                        .filter(|f| f.labeled_at.is_some())
                        .map(|f| {
                            (
                                f.key,
                                crate::code::features::Label {
                                    name: f.name,
                                    aliases: f.aliases,
                                    summary: f.summary,
                                },
                            )
                        })
                        .collect();
                    team.init().map_err(|e| e.to_string())?;
                    let mut shared =
                        crate::code::glossary::Glossary::open(team.dir.join("glossary.yml"));
                    shared.add(&entries).map_err(|e| e.to_string())?;
                    if entries.is_empty() {
                        shared.save().map_err(|e| e.to_string())?;
                    }
                    if !labels.is_empty() {
                        team.write_features(&labels).map_err(|e| e.to_string())?;
                    }
                    let n = team.export_from(&h, &id, None, By::Person);
                    println!("created {}: {} glossary entries, {} feature names, {n} history items. Commit it.", team.dir.display(), entries.len(), labels.len());
                }
                Some("sync") => {
                    if !team.enabled() {
                        return Err("no .agentmem folder here; run: agent-memory team init".into());
                    }
                    let read = team.import_into(&h, &id);
                    let (added, merged, _) = sync_repo(&h, &root, now_ms());
                    let written = team.export_from(&h, &id, None, By::Agent);
                    println!("read {read} items, {added} new commits ({merged} merged/fixed), wrote {written} items");
                }
                _ => return Err("usage: agent-memory team init|sync".into()),
            }
        }
        _ => return Err(format!("unknown command: {cmd}")),
    }
    Ok(())
}

/// Words, then `--name value` pairs (`--force` takes no value).
type Flags = Vec<(String, String)>;

fn parse_flags(rest: &[String]) -> Result<(Vec<String>, Flags), String> {
    let mut words = Vec::new();
    let mut flags = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        if let Some(name) = rest[i].strip_prefix("--") {
            if name == "force" {
                flags.push((name.to_string(), String::new()));
                i += 1;
                continue;
            }
            let v = rest.get(i + 1).ok_or(format!("--{name} needs a value"))?;
            flags.push((name.to_string(), v.clone()));
            i += 2;
        } else {
            words.push(rest[i].clone());
            i += 1;
        }
    }
    Ok((words, flags))
}
