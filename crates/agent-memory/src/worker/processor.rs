//! Drains the raw-event queue in a thread of its own: one session at a time,
//! in batches, into observations and history; summaries at session end.
//! A port of `src/worker/processor.ts`.

use super::compressor::{CompressError, Compressor};
use crate::memory::history::{History, Where};
use crate::memory::store::{now_ms, Session, Store};
use std::collections::HashSet;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Where a session works: repository id, working tree, branch, commit.
pub struct Place {
    pub repo_id: String,
    pub root: String,
    pub branch: Option<String>,
    pub commit: Option<String>,
}

pub trait HistoryContext: Send + Sync {
    fn place(&self, s: &Session) -> Option<Place>;
    fn feature_of(&self, root: &str, files: &[String]) -> Option<String>;
    /// Items created or changed in a batch (e.g. to write the team's files).
    fn saved(&self, _store: &Store, _place: &Place, _ids: &[i64]) {}
}

pub struct Processor {
    pub store: Store,
    pub compressor: Option<Arc<dyn Compressor>>,
    pub batch_size: i64,
    pub max_attempts: i64,
    pub context: Option<Arc<dyn HistoryContext>>,
    pub log: Arc<dyn Fn(&str) + Send + Sync>,
}

impl Processor {
    /// One batch. Returns false when there is nothing to do (or no compressor).
    pub fn step(&self) -> bool {
        let Some(compressor) = &self.compressor else {
            return false;
        };
        let Some(session_id) = self.store.next_pending_session() else {
            return false;
        };
        let Some(session) = self.store.get_session(&session_id) else {
            return false;
        };
        let place = self.context.as_ref().and_then(|c| c.place(&session));
        // the repository's settings (team .agentmem/config.json + the person's) choose
        // model, effort, batch size and attempts (#29)
        let local = place
            .as_ref()
            .and_then(|p| crate::config::settings_for(Some(std::path::Path::new(&p.root))).ok());
        let batch = local
            .as_ref()
            .map(|s| s.batch_size as i64)
            .unwrap_or(self.batch_size)
            .max(1);
        let max_attempts = local
            .as_ref()
            .map(|s| s.max_attempts as i64)
            .unwrap_or(self.max_attempts)
            .max(1);
        let configured = local
            .as_ref()
            .and_then(|s| compressor.configured(&s.model, &s.effort));
        let compressor = configured.as_ref().unwrap_or(compressor);
        let events = self.store.pending_events(&session_id, batch);
        if events.is_empty() {
            return false;
        }
        let ids: Vec<i64> = events.iter().map(|e| e.id).collect();
        let h = History::new(&self.store.db);
        let open = place
            .as_ref()
            .map(|p| h.open(&p.repo_id, 30))
            .unwrap_or_default();
        // only the requests these events answer: the one in force at the first event, and later ones
        let all = self.store.prompts_for(&session_id);
        let first_at = events.first().map(|e| e.created_at).unwrap_or(0);
        let from = all
            .iter()
            .rposition(|p| p.created_at <= first_at)
            .unwrap_or(0);
        let prompts: Vec<_> = all[from..].iter().rev().take(5).rev().cloned().collect();
        match compressor.observe(&prompts, &events, &open) {
            Ok(result) => {
                let w = Where {
                    session_id: Some(session_id.clone()),
                    branch: place.as_ref().and_then(|p| p.branch.clone()),
                    commit: place.as_ref().and_then(|p| p.commit.clone()),
                };
                let write = || -> rusqlite::Result<Vec<i64>> {
                    let mut saved = Vec::new();
                    self.store.db.execute_batch("BEGIN IMMEDIATE")?;
                    let root = place.as_ref().map(|p| p.root.clone());
                    let feature_of = |files: &[String]| match (&self.context, &root) {
                        (Some(c), Some(r)) => c.feature_of(r, files),
                        _ => None,
                    };
                    let now = now_ms();
                    self.store.add_observations(
                        &session_id,
                        &session.project,
                        &result.observations,
                        now,
                        w.branch.as_deref(),
                        w.commit.as_deref(),
                        &feature_of,
                    )?;
                    if let Some(p) = &place {
                        for item in &result.items {
                            let mut d = item.clone();
                            d.feature = feature_of(&item.files);
                            saved.push(h.create(&p.repo_id, &d, &w, now)?);
                        }
                        for u in &result.updates {
                            let status = Some(u.status.as_str()).filter(|s| !s.is_empty());
                            if h.update(u.id, status, &u.note, &[], None, &w, now)? {
                                saved.push(u.id);
                            }
                        }
                    }
                    self.store.mark_events_done(&ids)?;
                    self.store.db.execute_batch("COMMIT")?;
                    Ok(saved)
                };
                match write() {
                    Ok(saved) => {
                        if let (Some(p), Some(c), false) = (&place, &self.context, saved.is_empty())
                        {
                            c.saved(&self.store, p, &saved);
                        }
                    }
                    Err(e) => {
                        let _ = self.store.db.execute_batch("ROLLBACK");
                        (self.log)(&format!("session {session_id}: could not store: {e}"));
                        let _ = self
                            .store
                            .mark_events_failed(&ids, &e.to_string(), max_attempts);
                        return true;
                    }
                }
                (self.log)(&format!(
                    "session {session_id}: {} events -> {} observations, {} new items, {} updates",
                    events.len(),
                    result.observations.len(),
                    result.items.len(),
                    result.updates.len()
                ));
            }
            Err(CompressError::Later(m)) => {
                (self.log)(&format!("compression paused: {m}"));
                return false;
            }
            Err(e) => {
                let max = if matches!(e, CompressError::Refused(_)) {
                    1
                } else {
                    max_attempts
                };
                let _ = self.store.mark_events_failed(&ids, &e.to_string(), max);
                (self.log)(&format!("session {session_id}: compression failed: {e}"));
                if !matches!(e, CompressError::Refused(_)) {
                    std::thread::sleep(Duration::from_millis(500)); // a broken key must not spin
                }
            }
        }
        true
    }

    pub fn summarize(&self, session_id: &str) {
        let Some(compressor) = &self.compressor else {
            return;
        };
        if self.store.count_pending(Some(session_id)) > 0 {
            return;
        }
        let Some(session) = self.store.get_session(session_id) else {
            return;
        };
        let place = self.context.as_ref().and_then(|c| c.place(&session));
        let configured = place
            .as_ref()
            .and_then(|p| crate::config::settings_for(Some(std::path::Path::new(&p.root))).ok())
            .and_then(|s| compressor.configured(&s.model, &s.effort));
        let compressor = configured.as_ref().unwrap_or(compressor);
        match compressor.summarize(
            &self.store.prompts_for(session_id),
            &self.store.observations_for_session(session_id),
        ) {
            Ok(Some(d)) => {
                if self
                    .store
                    .add_summary(session_id, &session.project, &d, now_ms())
                    .is_ok()
                {
                    (self.log)(&format!("session {session_id}: summary written"));
                }
            }
            Ok(None) => {}
            Err(e) => (self.log)(&format!("session {session_id}: summary failed: {e}")),
        }
    }
}

pub enum Msg {
    Kick,
    Summary(String),
}

/// The processor runs in its own thread; this is how others wake it.
#[derive(Clone)]
pub struct ProcessorHandle {
    tx: Arc<Mutex<Sender<Msg>>>,
}

impl ProcessorHandle {
    pub fn kick(&self) {
        let _ = self.tx.lock().map(|t| t.send(Msg::Kick));
    }
    pub fn request_summary(&self, session: &str) {
        let _ = self
            .tx
            .lock()
            .map(|t| t.send(Msg::Summary(session.to_string())));
    }
    /// A handle that goes nowhere (tests of the ingest alone).
    pub fn detached() -> ProcessorHandle {
        let (tx, _rx) = channel();
        ProcessorHandle {
            tx: Arc::new(Mutex::new(tx)),
        }
    }
}

/// Start the processor thread: it drains on every kick and every `sweep`.
pub fn spawn(p: Processor, sweep: Duration) -> ProcessorHandle {
    let (tx, rx) = channel::<Msg>();
    std::thread::Builder::new()
        .name("processor".into())
        .spawn(move || {
            let mut wanted: HashSet<String> = HashSet::new();
            loop {
                match rx.recv_timeout(sweep) {
                    Ok(Msg::Summary(s)) => {
                        wanted.insert(s);
                    }
                    Ok(Msg::Kick) | Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
                while let Ok(m) = rx.try_recv() {
                    if let Msg::Summary(s) = m {
                        wanted.insert(s);
                    }
                }
                while p.step() {}
                for s in wanted.clone() {
                    if p.store.count_pending(Some(&s)) == 0 {
                        wanted.remove(&s);
                        p.summarize(&s);
                    }
                }
            }
        })
        .expect("processor thread");
    ProcessorHandle {
        tx: Arc::new(Mutex::new(tx)),
    }
}
