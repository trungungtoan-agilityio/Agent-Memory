//! Worker and memory commands of the CLI (same names as the TypeScript CLI).

use crate::code::git::{git_top_level, repo_id};
use crate::config::{ensure_home, load_settings};
use crate::hook::{spawn_worker, worker_up};
use crate::memory::context::{build_context, project_for};
use crate::memory::git_sync::sync_repo;
use crate::memory::history::{export_markdown, format_items, History, ITEM_KINDS};
use crate::memory::store::{now_ms, MemoryKind, SearchOptions, Store};
use crate::memory::team::TeamFiles;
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
                println!("worker: running on http://127.0.0.1:{}\n{pretty}", s.port);
            }
        }
        "context" => {
            let dir = rest.first().map(std::path::PathBuf::from).unwrap_or(cwd);
            let text = build_context(
                &open_store()?,
                &project_for(&dir),
                &load_settings()?.context,
            );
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
                        team.export_from(&History::new(&store.db), &repo_id(&root), Some(&[id]));
                    }
                }
            }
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
                    let n = team.export_from(&h, &id, None);
                    println!("created {}: {} glossary entries, {} feature names, {n} history items. Commit it.", team.dir.display(), entries.len(), labels.len());
                }
                Some("sync") => {
                    if !team.enabled() {
                        return Err("no .agentmem folder here; run: agent-memory team init".into());
                    }
                    let read = team.import_into(&h, &id);
                    let (added, merged, _) = sync_repo(&h, &root, now_ms());
                    let written = team.export_from(&h, &id, None);
                    println!("read {read} items, {added} new commits ({merged} merged/fixed), wrote {written} items");
                }
                _ => return Err("usage: agent-memory team init|sync".into()),
            }
        }
        _ => return Err(format!("unknown command: {cmd}")),
    }
    Ok(())
}
