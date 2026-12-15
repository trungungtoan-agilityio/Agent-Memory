//! The local worker: hook events, the queue, the code maps, the API.

pub mod compact;
pub mod compressor;
pub mod ingest;
pub mod processor;
pub mod registry;
pub mod server;

use crate::code::git::{current_branch, head_commit, repo_id};
use crate::config::{ensure_home, load_settings};
use crate::memory::git_sync::sync_repo;
use crate::memory::history::History;
use crate::memory::store::{now_ms, Session, Store};
use crate::memory::team::{By, TeamFiles};
use compressor::Compressor;
use processor::{HistoryContext, Place, Processor};
use registry::Registry;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub fn log(msg: &str) {
    eprintln!("{} {msg}", crate::memory::time::iso(now_ms()));
}

struct Context {
    registry: Arc<Registry>,
}

impl HistoryContext for Context {
    fn place(&self, s: &Session) -> Option<Place> {
        let (root, repo) = (s.root.clone()?, s.repo_id.clone()?);
        let p = Path::new(&root);
        Some(Place {
            repo_id: repo,
            branch: current_branch(p),
            commit: head_commit(p),
            root,
        })
    }
    fn feature_of(&self, root: &str, files: &[String]) -> Option<String> {
        let tree = self.registry.get(Path::new(root))?;
        let code = tree.code.lock().ok()?;
        code.feature_of(files)
    }
    fn saved(&self, store: &Store, place: &Place, ids: &[i64]) {
        let team = TeamFiles::new(Path::new(&place.root));
        if team.enabled() {
            team.export_from(
                &History::new(&store.db),
                &place.repo_id,
                Some(ids),
                By::Agent,
            );
        }
    }
}

/// Run the worker in the foreground until killed.
pub fn run(compressor: Option<Arc<dyn Compressor>>) -> Result<(), String> {
    let settings = load_settings()?;
    let home = ensure_home().map_err(|e| e.to_string())?;
    let db = home.join("agent-memory.db");
    let store = Store::open(&db).map_err(|e| e.to_string())?;
    // clean up now and every day: forgotten things after 30 days, raw tool I/O and
    // prompts after rawRetentionDays (#30)
    let clean = {
        let (db, days) = (db.clone(), settings.raw_retention_days);
        move || {
            let Ok(store) = Store::open(&db) else { return };
            let now = now_ms();
            let forgotten = store.purge_forgotten(30, now);
            let (events, prompts) = store.purge_raw(days, now, false);
            if forgotten + events + prompts > 0 {
                log(&format!("purged {forgotten} forgotten things, {events} raw tool events, {prompts} prompts"));
            }
            if events + prompts > 1000 {
                store.vacuum();
            }
        }
    };
    clean();
    std::thread::Builder::new()
        .name("purge".into())
        .spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_secs(24 * 3600));
            clean();
        })
        .expect("purge thread");
    let server = tiny_http::Server::http(("127.0.0.1", settings.port)).map_err(|e| {
        format!(
            "port {} is in use or unavailable ({e}); is a worker already running?",
            settings.port
        )
    })?;
    let logf: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(log);
    let registry = Registry::new(&home, settings.code_map.max_files, true, logf.clone());
    // presence: every 5 minutes, publish this machine's work for trees whose team shares it
    {
        let (registry, db, log) = (registry.clone(), db.clone(), logf.clone());
        std::thread::Builder::new()
            .name("presence".into())
            .spawn(move || {
                // what was pushed last per tree: nothing new → no push (except an hourly refresh)
                let mut last: HashMap<PathBuf, (Vec<crate::memory::presence::Work>, i64)> =
                    HashMap::new();
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(300));
                    for root in registry.list() {
                        if !crate::config::settings_for(Some(&root))
                            .is_ok_and(|s| s.presence.enabled)
                        {
                            continue;
                        }
                        let Ok(store) = Store::open(&db) else {
                            continue;
                        };
                        use crate::memory::presence;
                        let now = now_ms();
                        let id = presence::machine_id(&root);
                        let key = crate::code::git::repo_key(&root)
                            .to_string_lossy()
                            .into_owned();
                        let work = presence::local_work(&store, &key, now);
                        if last
                            .get(&root)
                            .is_some_and(|(w, at)| *w == work && now - at < 3_600_000)
                        {
                            continue;
                        }
                        let me = presence::Presence {
                            id: id.clone(),
                            who: presence::who(&root, &id),
                            updated_at: now,
                            work: work.clone(),
                        };
                        match presence::publish(&root, &me, now) {
                            Ok(()) => {
                                last.insert(root.clone(), (work, now));
                            }
                            Err(e) => log(&format!("presence {}: {e}", root.display())),
                        }
                    }
                }
            })
            .expect("presence thread");
    }
    let ctx: Arc<dyn HistoryContext> = Arc::new(Context {
        registry: registry.clone(),
    });
    let processor = Processor {
        store: Store::open(&db).map_err(|e| e.to_string())?,
        compressor: compressor.clone(),
        batch_size: settings.batch_size as i64,
        max_attempts: settings.max_attempts as i64,
        context: Some(ctx),
        log: logf.clone(),
        queue: crate::worker::processor::QueueSettings {
            batch_enabled: settings.batch_api,
            ..Default::default()
        },
        served: Default::default(),
        last_poll: Default::default(),
    };
    if compressor.is_none() {
        log("no compressor configured: events are queued, not compressed");
    }
    let handle = processor::spawn(processor, Duration::from_secs(60));
    let mut ingest = ingest::Ingest::new(
        store,
        settings.clone(),
        Some(registry.clone()),
        handle.clone(),
    );
    ingest.personal = crate::config::personal_config()?;
    ingest.compressing = compressor.is_some();
    if compressor.is_none() {
        log("compression is off: no ANTHROPIC_API_KEY or ANTHROPIC_AUTH_TOKEN; tool calls are not stored");
    }

    // at session start: read teammates' .agentmem, then new commits (at most every 5 min per tree)
    let last_sync: Arc<Mutex<HashMap<PathBuf, i64>>> = Arc::new(Mutex::new(HashMap::new()));
    let db2 = db.clone();
    ingest.on_session_start = Some(Box::new(move |cwd: &Path| {
        let Some(root) = crate::code::git::git_top_level(cwd) else {
            return;
        };
        {
            let mut m = last_sync.lock().unwrap();
            if now_ms() - m.get(&root).copied().unwrap_or(0) < 5 * 60_000 {
                return;
            }
            m.insert(root.clone(), now_ms());
        }
        let db = db2.clone();
        std::thread::spawn(move || {
            let Ok(store) = Store::open(&db) else { return };
            let h = History::new(&store.db);
            let team = TeamFiles::new(&root);
            let id = repo_id(&root);
            if team.enabled() {
                let n = team.import_into(&h, &id);
                if n > 0 {
                    log(&format!(
                        "team {}: {n} items read from .agentmem",
                        root.display()
                    ));
                }
            }
            let (added, merged, mut changed) = sync_repo(&h, &root, now_ms());
            // pull requests and issues, when the team or the person turned it on
            if crate::config::settings_for(Some(&root)).is_ok_and(|s| s.github.auto_sync) {
                let labels = crate::config::settings_for(Some(&root))
                    .map(|s| s.github.bug_labels)
                    .unwrap_or_default();
                match crate::memory::github::GitHub::for_repo(&root).and_then(|gh| {
                    crate::memory::github::sync(
                        &h,
                        &root,
                        &gh,
                        &crate::config::home_dir(),
                        &labels,
                        now_ms(),
                    )
                }) {
                    Ok(r) => {
                        if r.pull_requests + r.issues_new + r.issues_changed > 0 {
                            log(&format!(
                                "github {}: {} pull requests, {} new issues, {} changed",
                                root.display(),
                                r.pull_requests,
                                r.issues_new,
                                r.issues_changed
                            ));
                        }
                        changed.extend(r.changed);
                    }
                    Err(e) => log(&format!("github {}: {e}", root.display())),
                }
            }
            if team.enabled() && !changed.is_empty() {
                team.export_from(&h, &id, Some(&changed), By::Agent);
            }
            if added > 0 {
                log(&format!(
                    "git sync {}: {added} commits, {merged} items merged/fixed",
                    root.display()
                ));
            }
        });
    }));
    let pid_file = home.join("worker.pid");
    let _ = std::fs::write(&pid_file, std::process::id().to_string());
    log(&format!(
        "worker (rust) listening on http://127.0.0.1:{}",
        settings.port
    ));
    handle.kick();
    // a new token each start (#27); clients read it from the file
    let token = crate::auth::new_token();
    crate::auth::write_token(&home, &token)
        .map_err(|e| format!("cannot write the worker token: {e}"))?;
    server::serve(server, Arc::new(ingest), 4, Some(token));
    let _ = std::fs::remove_file(crate::auth::token_path(&home));
    let _ = std::fs::remove_file(pid_file);
    Ok(())
}
