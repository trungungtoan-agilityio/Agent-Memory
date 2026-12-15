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
    pub queue: QueueSettings,
    /// when each session was last served (taking turns)
    pub served: Mutex<std::collections::HashMap<String, i64>>,
    pub last_poll: Mutex<i64>,
}

/// How the queue mixes direct calls and Message Batches.
#[derive(Debug, Clone)]
pub struct QueueSettings {
    pub batch_enabled: bool,
    /// lots waiting before a batch is sent
    pub batch_min: usize,
    /// … or how long the oldest may wait
    pub batch_wait_ms: i64,
    /// most lots in one batch
    pub batch_max: usize,
    /// a lot waiting this long is sent directly
    pub escalate_ms: i64,
    /// how often ended batches are looked for
    pub poll_ms: i64,
}

impl Default for QueueSettings {
    fn default() -> Self {
        QueueSettings {
            batch_enabled: true,
            batch_min: 5,
            batch_wait_ms: 10 * 60_000,
            batch_max: 100,
            escalate_ms: 30 * 60_000,
            poll_ms: 60_000,
        }
    }
}

/// A session's next lot, ready to send.
struct Lot {
    compressor: Arc<dyn Compressor>,
    max_attempts: i64,
    /// every event of the lot (all are done once compressed)
    events: Vec<crate::memory::store::RawEvent>,
    /// what is sent: repeats, noise and bulk removed (plan v5)
    send: Vec<crate::memory::store::RawEvent>,
    prompts: Vec<crate::memory::store::Prompt>,
    open: Vec<crate::memory::history::Item>,
}

impl Processor {
    /// One step of the queue. Returns false when there is nothing to do now.
    ///
    /// Priority (plan v5): sessions still running are compressed at once, by direct
    /// calls, taking turns so that no session holds the queue; a lot that has waited
    /// longer than `escalate_ms` too. Lots of ended sessions go into one Message
    /// Batch (half the price) once `batch_min` lots wait or the oldest has waited
    /// `batch_wait_ms`. Without batch support everything is direct.
    pub fn step(&self) -> bool {
        let Some(compressor) = &self.compressor else {
            return false;
        };
        self.poll_batches(compressor);
        let waiting = self.store.pending_sessions();
        if waiting.is_empty() {
            return false;
        }
        let now = now_ms();
        let q = &self.queue;
        let batching = q.batch_enabled && compressor.batch().is_some();
        let direct: Vec<&(String, String, i64)> = waiting
            .iter()
            .filter(|(_, status, oldest)| {
                !batching || status == "active" || now - oldest >= q.escalate_ms
            })
            .collect();
        if !direct.is_empty() {
            // the session served longest ago goes first
            let pick = {
                let served = self.served.lock().unwrap();
                direct
                    .iter()
                    .min_by_key(|(s, _, oldest)| (served.get(s).copied().unwrap_or(0), *oldest))
                    .map(|(s, _, _)| s.clone())
            };
            let Some(pick) = pick else { return false };
            self.served.lock().unwrap().insert(pick.clone(), now);
            return self.direct(compressor, &pick);
        }
        let ready = waiting.len() >= q.batch_min
            || waiting
                .iter()
                .any(|(_, _, oldest)| now - oldest >= q.batch_wait_ms);
        if ready {
            self.submit_batch(compressor, &waiting);
        }
        false
    }

    /// The next lot of a session, with the compressor and limits of its repository.
    fn prepare(&self, compressor: &Arc<dyn Compressor>, session_id: &str) -> Option<Lot> {
        let session = self.store.get_session(session_id)?;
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
        let compressor = local
            .as_ref()
            .and_then(|s| compressor.configured(&s.model, &s.effort))
            .unwrap_or_else(|| compressor.clone());
        let events = self.store.pending_events(session_id, batch);
        if events.is_empty() {
            return None;
        }
        let h = History::new(&self.store.db);
        let open = place
            .as_ref()
            .map(|p| h.open(&p.repo_id, 30))
            .unwrap_or_default();
        // only the requests these events answer: the one in force at the first event, and later ones
        let all = self.store.prompts_for(session_id);
        let first_at = events.first().map(|e| e.created_at).unwrap_or(0);
        let from = all
            .iter()
            .rposition(|p| p.created_at <= first_at)
            .unwrap_or(0);
        let prompts: Vec<_> = all[from..].iter().rev().take(5).rev().cloned().collect();
        let send = super::compact::compact(&events);
        Some(Lot {
            compressor,
            max_attempts,
            events,
            send,
            prompts,
            open,
        })
    }

    fn direct(&self, compressor: &Arc<dyn Compressor>, session_id: &str) -> bool {
        let Some(lot) = self.prepare(compressor, session_id) else {
            return false;
        };
        let ids: Vec<i64> = lot.events.iter().map(|e| e.id).collect();
        if lot.send.is_empty() {
            // nothing worth remembering (only reads and lock files): done without a call
            let _ = self.store.mark_events_done(&ids);
            return true;
        }
        match lot.compressor.observe(&lot.prompts, &lot.send, &lot.open) {
            Ok(result) => self.apply(session_id, &ids, result, lot.max_attempts),
            Err(CompressError::Later(m)) => {
                (self.log)(&format!("compression paused: {m}"));
                return false;
            }
            Err(e) => {
                let max = if matches!(e, CompressError::Refused(_)) {
                    1
                } else {
                    lot.max_attempts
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

    /// Store a compressed lot: observations, new items, updates; the events are done.
    fn apply(
        &self,
        session_id: &str,
        ids: &[i64],
        result: super::compressor::ObserveResult,
        max_attempts: i64,
    ) {
        let Some(session) = self.store.get_session(session_id) else {
            return;
        };
        let place = self.context.as_ref().and_then(|c| c.place(&session));
        let h = History::new(&self.store.db);
        let w = Where {
            session_id: Some(session_id.to_string()),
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
                session_id,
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
            self.store.mark_events_done(ids)?;
            self.store.db.execute_batch("COMMIT")?;
            Ok(saved)
        };
        match write() {
            Ok(saved) => {
                if let (Some(p), Some(c), false) = (&place, &self.context, saved.is_empty()) {
                    c.saved(&self.store, p, &saved);
                }
                (self.log)(&format!(
                    "session {session_id}: {} events -> {} observations, {} new items, {} updates",
                    ids.len(),
                    result.observations.len(),
                    result.items.len(),
                    result.updates.len()
                ));
            }
            Err(e) => {
                let _ = self.store.db.execute_batch("ROLLBACK");
                (self.log)(&format!("session {session_id}: could not store: {e}"));
                let _ = self
                    .store
                    .mark_events_failed(ids, &e.to_string(), max_attempts);
            }
        }
    }

    /// One Message Batch with a lot of each waiting session (up to `batch_max`).
    fn submit_batch(&self, compressor: &Arc<dyn Compressor>, waiting: &[(String, String, i64)]) {
        let Some(batcher) = compressor.batch() else {
            return;
        };
        let mut requests: Vec<(String, serde_json::Value)> = Vec::new();
        let mut lots: Vec<Vec<i64>> = Vec::new();
        for (session_id, _, _) in waiting.iter().take(self.queue.batch_max) {
            let Some(lot) = self.prepare(compressor, session_id) else {
                continue;
            };
            let Some(b) = lot.compressor.batch() else {
                continue;
            };
            if lot.send.is_empty() {
                let ids: Vec<i64> = lot.events.iter().map(|e| e.id).collect();
                let _ = self.store.mark_events_done(&ids);
                continue;
            }
            match b.observe_request(&lot.prompts, &lot.send, &lot.open) {
                Ok(params) => {
                    let ids: Vec<i64> = lot.events.iter().map(|e| e.id).collect();
                    let (first, last) = (ids[0], ids[ids.len() - 1]);
                    requests.push((format!("e{first}-{last}"), params));
                    lots.push(ids);
                }
                Err(CompressError::Later(m)) => {
                    (self.log)(&format!("compression paused: {m}"));
                    return;
                }
                Err(e) => (self.log)(&format!(
                    "session {session_id}: cannot build a batch request: {e}"
                )),
            }
        }
        if requests.is_empty() {
            return;
        }
        match batcher.submit(&requests) {
            Ok(id) => {
                for ids in &lots {
                    let _ = self.store.mark_events_batched(ids, &id);
                }
                (self.log)(&format!(
                    "batch {id}: {} lots of ended sessions sent",
                    requests.len()
                ));
            }
            Err(e) => {
                (self.log)(&format!("batch could not be sent: {e}"));
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }

    /// Bring in the results of batches that have ended (at most every `poll_ms`).
    fn poll_batches(&self, compressor: &Arc<dyn Compressor>) {
        let Some(batcher) = compressor.batch() else {
            return;
        };
        {
            let mut last = self.last_poll.lock().unwrap();
            let now = now_ms();
            if now - *last < self.queue.poll_ms {
                return;
            }
            *last = now;
        }
        for (batch, sent_at) in self.store.open_batches() {
            match batcher.results(&batch) {
                Ok(None) => {
                    // still running; after a day the API expires it: try again
                    if now_ms() - sent_at > 25 * 3_600_000 {
                        let _ = self.store.unbatch(&batch, "batch expired");
                    }
                }
                Ok(Some(results)) => {
                    for (cid, res) in results {
                        let Some((first, last)) = cid
                            .strip_prefix('e')
                            .and_then(|r| r.split_once('-'))
                            .and_then(|(a, b)| {
                                Some((a.parse::<i64>().ok()?, b.parse::<i64>().ok()?))
                            })
                        else {
                            continue;
                        };
                        let (session, ids) = self.store.events_in_batch(&batch, first, last);
                        if ids.is_empty() {
                            continue;
                        }
                        match res {
                            Ok(r) => self.apply(&session, &ids, r, self.max_attempts),
                            Err(e) => {
                                let max = if matches!(e, CompressError::Refused(_)) {
                                    1
                                } else {
                                    self.max_attempts
                                };
                                let _ = self.store.mark_events_failed(&ids, &e.to_string(), max);
                            }
                        }
                    }
                    // anything the batch did not answer goes back to the queue
                    let _ = self.store.unbatch(&batch, "no result in the batch");
                }
                Err(e) => (self.log)(&format!("batch {batch}: {e}")),
            }
        }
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
