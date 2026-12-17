//! The memory database: sessions, prompts, the raw-event queue, observations,
//! summaries, who-works-where, lifecycle. A port of `src/db/store.ts` on the
//! same schema, so data written by the TypeScript version (0.1) is read as is.

use super::schema::MIGRATIONS;
use crate::code::schema::migrate;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub fn now_ms() -> i64 {
    crate::code::indexer::now_ms()
}

#[derive(Debug, Clone, Serialize)]
pub struct Session {
    pub id: String,
    pub project: String,
    pub cwd: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub status: String,
    pub claude_pid: Option<i64>,
    pub root: Option<String>,
    pub branch: Option<String>,
    pub repo_id: Option<String>,
    pub transcript_offset: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Prompt {
    pub id: i64,
    pub session_id: String,
    pub prompt_number: i64,
    pub text: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct RawEvent {
    pub id: i64,
    pub session_id: String,
    pub tool_name: String,
    pub input: String,
    pub output: String,
    pub created_at: i64,
}

pub const OBSERVATION_TYPES: &[&str] = &[
    "decision",
    "bugfix",
    "feature",
    "refactor",
    "discovery",
    "change",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ObservationDraft {
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    pub narrative: String,
    #[serde(default)]
    pub facts: Vec<String>,
    #[serde(default)]
    pub concepts: Vec<String>,
    #[serde(default)]
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Observation {
    pub id: i64,
    pub session_id: String,
    pub project: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    pub narrative: String,
    pub facts: Vec<String>,
    pub concepts: Vec<String>,
    pub files: Vec<String>,
    pub created_at: i64,
    pub feature: Option<String>,
    pub pinned: bool,
    pub used_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SummaryDraft {
    pub request: String,
    pub investigated: String,
    pub learned: String,
    pub completed: String,
    pub next_steps: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    pub id: i64,
    pub session_id: String,
    pub project: String,
    pub request: String,
    pub investigated: String,
    pub learned: String,
    pub completed: String,
    pub next_steps: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkTouch {
    pub session_id: String,
    pub path: String,
    pub kind: String,
    pub note: Option<String>,
    pub at: i64,
    pub root: Option<String>,
    pub branch: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MemoryKind {
    Observation,
    Item,
}

impl MemoryKind {
    pub fn parse(s: &str) -> Option<MemoryKind> {
        match s {
            "observation" => Some(MemoryKind::Observation),
            "item" => Some(MemoryKind::Item),
            _ => None,
        }
    }
    fn table(self) -> &'static str {
        match self {
            MemoryKind::Observation => "observations",
            MemoryKind::Item => "items",
        }
    }
}

#[derive(Default)]
pub struct SearchOptions<'a> {
    pub query: Option<&'a str>,
    pub project: Option<&'a str>,
    pub kind: Option<&'a str>,
    pub limit: usize,
}

fn list(v: Option<String>) -> Vec<String> {
    v.and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn session_from(r: &Row) -> rusqlite::Result<Session> {
    Ok(Session {
        id: r.get("id")?,
        project: r.get("project")?,
        cwd: r.get("cwd")?,
        started_at: r.get("started_at")?,
        ended_at: r.get("ended_at")?,
        status: r.get("status")?,
        claude_pid: r.get("claude_pid")?,
        root: r.get("root")?,
        branch: r.get("branch")?,
        repo_id: r.get("repo_id")?,
        transcript_offset: r.get("transcript_offset")?,
    })
}

pub(crate) fn observation_from(r: &Row) -> rusqlite::Result<Observation> {
    Ok(Observation {
        id: r.get("id")?,
        session_id: r.get("session_id")?,
        project: r.get("project")?,
        kind: r.get("type")?,
        title: r.get("title")?,
        narrative: r.get("narrative")?,
        facts: list(r.get("facts")?),
        concepts: list(r.get("concepts")?),
        files: list(r.get("files")?),
        created_at: r.get("created_at")?,
        feature: r.get("feature")?,
        pinned: r.get::<_, i64>("pinned")? == 1,
        used_at: r.get("used_at")?,
    })
}

pub(crate) fn summary_from(r: &Row) -> rusqlite::Result<Summary> {
    Ok(Summary {
        id: r.get("id")?,
        session_id: r.get("session_id")?,
        project: r.get("project")?,
        request: r.get("request")?,
        investigated: r.get("investigated")?,
        learned: r.get("learned")?,
        completed: r.get("completed")?,
        next_steps: r.get("next_steps")?,
        created_at: r.get("created_at")?,
    })
}

fn touch_from(r: &Row) -> rusqlite::Result<WorkTouch> {
    Ok(WorkTouch {
        session_id: r.get(0)?,
        path: r.get(1)?,
        kind: r.get(2)?,
        note: r.get(3)?,
        at: r.get(4)?,
        root: r.get(5)?,
        branch: r.get(6)?,
    })
}

/// Free text → a safe FTS5 query: quoted prefix terms joined with OR.
pub fn to_fts_query(text: &str) -> String {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .map(|w| format!("\"{}\"*", w.replace('"', "")))
        .collect::<Vec<_>>()
        .join(" OR ")
}

pub struct Store {
    pub db: Connection,
}

impl Store {
    pub fn open(path: &Path) -> rusqlite::Result<Store> {
        let db = Connection::open(path)?;
        db.execute_batch(
            "PRAGMA busy_timeout = 60000; PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;",
        )?;
        migrate(&db, MIGRATIONS)?;
        Ok(Store { db })
    }

    fn all<T>(
        &self,
        sql: &str,
        args: impl rusqlite::Params,
        f: impl FnMut(&Row) -> rusqlite::Result<T>,
    ) -> Vec<T> {
        self.db
            .prepare_cached(sql)
            .and_then(|mut st| st.query_map(args, f)?.collect())
            .unwrap_or_default()
    }

    // ---- sessions -----------------------------------------------------------

    pub fn upsert_session(
        &self,
        id: &str,
        project: &str,
        cwd: &str,
        now: i64,
    ) -> rusqlite::Result<Session> {
        self.db.execute(
            "INSERT INTO sessions (id, project, cwd, started_at) VALUES (?, ?, ?, ?) ON CONFLICT(id) DO UPDATE SET status = 'active', ended_at = NULL",
            params![id, project, cwd, now],
        )?;
        Ok(self.get_session(id).expect("just written"))
    }

    pub fn get_session(&self, id: &str) -> Option<Session> {
        self.db
            .query_row("SELECT * FROM sessions WHERE id = ?", [id], session_from)
            .optional()
            .ok()
            .flatten()
    }

    pub fn end_session(&self, id: &str, now: i64) -> rusqlite::Result<()> {
        self.db.execute(
            "UPDATE sessions SET status = 'ended', ended_at = ? WHERE id = ?",
            params![now, id],
        )?;
        self.db.execute(
            "DELETE FROM file_touches WHERE session_id = ? AND kind = 'claim'",
            [id],
        )?;
        Ok(())
    }

    pub fn list_sessions(&self, project: Option<&str>, limit: i64) -> Vec<Session> {
        match project {
            Some(p) => self.all(
                "SELECT * FROM sessions WHERE project = ? ORDER BY started_at DESC LIMIT ?",
                params![p, limit],
                session_from,
            ),
            None => self.all(
                "SELECT * FROM sessions ORDER BY started_at DESC LIMIT ?",
                [limit],
                session_from,
            ),
        }
    }

    pub fn list_projects(&self) -> Vec<(String, i64, i64)> {
        self.all(
            "SELECT s.project, COUNT(DISTINCT s.id), (SELECT COUNT(*) FROM observations o WHERE o.project = s.project)
             FROM sessions s GROUP BY s.project ORDER BY MAX(s.started_at) DESC",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
    }

    pub fn set_session_place(
        &self,
        id: &str,
        claude_pid: Option<i64>,
        root: Option<&str>,
        branch: Option<&str>,
        repo_id: Option<&str>,
    ) -> rusqlite::Result<()> {
        self.db.execute(
            "UPDATE sessions SET claude_pid = COALESCE(?, claude_pid), root = COALESCE(?, root), branch = COALESCE(?, branch), repo_id = COALESCE(?, repo_id) WHERE id = ?",
            params![claude_pid, root, branch, repo_id, id],
        )?;
        Ok(())
    }

    pub fn set_transcript_offset(&self, id: &str, offset: i64) -> rusqlite::Result<()> {
        self.db.execute(
            "UPDATE sessions SET transcript_offset = ? WHERE id = ?",
            params![offset, id],
        )?;
        Ok(())
    }

    pub fn session_by_claude_pid(&self, pid: i64) -> Option<Session> {
        self.db
            .query_row("SELECT * FROM sessions WHERE claude_pid = ? AND status = 'active' ORDER BY started_at DESC LIMIT 1", [pid], session_from)
            .optional()
            .ok()
            .flatten()
    }

    // ---- parallel work --------------------------------------------------------

    pub fn touch(
        &self,
        session: &str,
        repo: &str,
        path: &str,
        kind: &str,
        note: Option<&str>,
        now: i64,
    ) -> rusqlite::Result<()> {
        self.db.execute(
            "INSERT INTO file_touches (session_id, repo, path, kind, note, at) VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT DO UPDATE SET at = excluded.at, note = COALESCE(excluded.note, file_touches.note)",
            params![session, repo, path, kind, note, now],
        )?;
        Ok(())
    }

    pub fn release(&self, session: &str, repo: &str, path: Option<&str>) -> usize {
        match path {
            Some(p) => self.db.execute("DELETE FROM file_touches WHERE session_id = ? AND repo = ? AND kind = 'claim' AND path = ?", params![session, repo, p]),
            None => self.db.execute("DELETE FROM file_touches WHERE session_id = ? AND repo = ? AND kind = 'claim'", params![session, repo]),
        }
        .unwrap_or(0)
    }

    pub fn others_on(
        &self,
        repo: &str,
        path: &str,
        session: &str,
        since_ms: i64,
        now: i64,
    ) -> Vec<WorkTouch> {
        self.all(
            "SELECT t.session_id, t.path, t.kind, t.note, t.at, s.root, s.branch FROM file_touches t JOIN sessions s ON s.id = t.session_id
             WHERE t.repo = ?1 AND t.session_id != ?2 AND s.status = 'active' AND (t.kind = 'claim' OR t.at >= ?3)
               AND (t.path = ?4 OR (substr(t.path, -1) = '/' AND substr(?4, 1, length(t.path)) = t.path))
             ORDER BY t.at DESC",
            params![repo, session, now - since_ms, path],
            touch_from,
        )
    }

    pub fn active_work(&self, repo: &str, since_ms: i64, now: i64) -> Vec<WorkTouch> {
        self.all(
            "SELECT t.session_id, t.path, t.kind, t.note, t.at, s.root, s.branch FROM file_touches t JOIN sessions s ON s.id = t.session_id
             WHERE t.repo = ? AND s.status = 'active' AND (t.kind = 'claim' OR t.at >= ?) ORDER BY t.session_id, t.at DESC",
            params![repo, now - since_ms],
            touch_from,
        )
    }

    // ---- prompts and the queue -------------------------------------------------

    pub fn add_prompt(&self, session: &str, text: &str, now: i64) -> rusqlite::Result<i64> {
        let n: i64 = self.db.query_row(
            "SELECT COALESCE(MAX(prompt_number), 0) + 1 FROM prompts WHERE session_id = ?",
            [session],
            |r| r.get(0),
        )?;
        self.db.execute(
            "INSERT INTO prompts (session_id, prompt_number, text, created_at) VALUES (?, ?, ?, ?)",
            params![session, n, text, now],
        )?;
        Ok(n)
    }

    pub fn prompts_for(&self, session: &str) -> Vec<Prompt> {
        self.all("SELECT id, session_id, prompt_number, text, created_at FROM prompts WHERE session_id = ? ORDER BY prompt_number", [session], |r| {
            Ok(Prompt { id: r.get(0)?, session_id: r.get(1)?, prompt_number: r.get(2)?, text: r.get(3)?, created_at: r.get(4)? })
        })
    }

    pub fn add_raw_event(
        &self,
        session: &str,
        tool: &str,
        input: &str,
        output: &str,
        now: i64,
    ) -> rusqlite::Result<i64> {
        self.db.execute("INSERT INTO raw_events (session_id, tool_name, input, output, created_at) VALUES (?, ?, ?, ?, ?)", params![session, tool, input, output, now])?;
        Ok(self.db.last_insert_rowid())
    }

    pub fn next_pending_session(&self) -> Option<String> {
        self.db
            .query_row(
                "SELECT session_id FROM raw_events WHERE status = 'pending' ORDER BY id LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    pub fn pending_events(&self, session: &str, limit: i64) -> Vec<RawEvent> {
        self.all(
            "SELECT id, session_id, tool_name, input, output, created_at FROM raw_events WHERE session_id = ? AND status = 'pending' ORDER BY id LIMIT ?",
            params![session, limit],
            |r| Ok(RawEvent { id: r.get(0)?, session_id: r.get(1)?, tool_name: r.get(2)?, input: r.get(3)?, output: r.get(4)?, created_at: r.get(5)? }),
        )
    }

    pub fn count_pending(&self, session: Option<&str>) -> i64 {
        match session {
            Some(s) => self.db.query_row(
                "SELECT COUNT(*) FROM raw_events WHERE status = 'pending' AND session_id = ?",
                [s],
                |r| r.get(0),
            ),
            None => self.db.query_row(
                "SELECT COUNT(*) FROM raw_events WHERE status = 'pending'",
                [],
                |r| r.get(0),
            ),
        }
        .unwrap_or(0)
    }

    /// Sessions with events waiting: (session, its status, when its oldest waiting event came).
    pub fn pending_sessions(&self) -> Vec<(String, String, i64)> {
        self.db
            .prepare(
                "SELECT r.session_id, COALESCE(s.status, 'ended'), MIN(r.created_at) FROM raw_events r LEFT JOIN sessions s ON s.id = r.session_id
                 WHERE r.status = 'pending' GROUP BY r.session_id ORDER BY MIN(r.id)",
            )
            .and_then(|mut st| st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect())
            .unwrap_or_default()
    }

    pub fn mark_events_batched(&self, ids: &[i64], batch: &str) -> rusqlite::Result<()> {
        let now = now_ms();
        let mut st = self.db.prepare_cached(
            "UPDATE raw_events SET status = 'batched', batch_id = ?, batched_at = ? WHERE id = ?",
        )?;
        for id in ids {
            st.execute(params![batch, now, id])?;
        }
        Ok(())
    }

    /// Batches still waiting for results: (id, when sent).
    pub fn open_batches(&self) -> Vec<(String, i64)> {
        self.db
            .prepare("SELECT batch_id, MIN(batched_at) FROM raw_events WHERE status = 'batched' AND batch_id IS NOT NULL GROUP BY batch_id")
            .and_then(|mut st| st.query_map([], |r| Ok((r.get(0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(0))))?.collect())
            .unwrap_or_default()
    }

    /// The events of one batch request (ids first..=last): (session, ids).
    pub fn events_in_batch(&self, batch: &str, first: i64, last: i64) -> (String, Vec<i64>) {
        let rows: Vec<(String, i64)> = self
            .db
            .prepare("SELECT session_id, id FROM raw_events WHERE batch_id = ? AND status = 'batched' AND id BETWEEN ? AND ? ORDER BY id")
            .and_then(|mut st| st.query_map(params![batch, first, last], |r| Ok((r.get(0)?, r.get(1)?)))?.collect())
            .unwrap_or_default();
        let session = rows.first().map(|r| r.0.clone()).unwrap_or_default();
        (session, rows.into_iter().map(|r| r.1).collect())
    }

    /// Events of a batch without a result go back to the queue.
    pub fn unbatch(&self, batch: &str, why: &str) -> rusqlite::Result<usize> {
        self.db.execute(
            "UPDATE raw_events SET status = 'pending', batch_id = NULL, error = ? WHERE batch_id = ? AND status = 'batched'",
            params![why, batch],
        )
    }

    pub fn mark_events_done(&self, ids: &[i64]) -> rusqlite::Result<()> {
        let mut st = self
            .db
            .prepare_cached("UPDATE raw_events SET status = 'done', error = NULL WHERE id = ?")?;
        for id in ids {
            st.execute([id])?;
        }
        Ok(())
    }

    /// Count a failed attempt; after `max_attempts` the event is parked as failed.
    pub fn mark_events_failed(
        &self,
        ids: &[i64],
        error: &str,
        max_attempts: i64,
    ) -> rusqlite::Result<()> {
        let mut st = self.db.prepare_cached(
            "UPDATE raw_events SET attempts = attempts + 1, error = ?, batch_id = NULL, status = CASE WHEN attempts + 1 >= ? THEN 'failed' ELSE 'pending' END WHERE id = ?",
        )?;
        for id in ids {
            st.execute(params![error, max_attempts, id])?;
        }
        Ok(())
    }

    // ---- observations ---------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn add_observations(
        &self,
        session: &str,
        project: &str,
        drafts: &[ObservationDraft],
        now: i64,
        branch: Option<&str>,
        commit: Option<&str>,
        feature_of: &dyn Fn(&[String]) -> Option<String>,
    ) -> rusqlite::Result<Vec<i64>> {
        let mut st = self.db.prepare_cached(
            "INSERT INTO observations (session_id, project, type, title, narrative, facts, concepts, files, created_at, branch, commit_sha, feature)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )?;
        let mut ids = Vec::new();
        for d in drafts {
            let j = |v: &Vec<String>| serde_json::to_string(v).unwrap_or_else(|_| "[]".into());
            st.execute(params![
                session,
                project,
                d.kind,
                d.title,
                d.narrative,
                j(&d.facts),
                j(&d.concepts),
                j(&d.files),
                now,
                branch,
                commit,
                feature_of(&d.files)
            ])?;
            ids.push(self.db.last_insert_rowid());
        }
        Ok(ids)
    }

    pub fn get_observations(&self, ids: &[i64]) -> Vec<Observation> {
        if ids.is_empty() {
            return Vec::new();
        }
        let sql = format!(
            "SELECT * FROM observations WHERE id IN ({}) AND deleted_at IS NULL ORDER BY id",
            vec!["?"; ids.len()].join(",")
        );
        self.db
            .prepare(&sql)
            .and_then(|mut st| {
                st.query_map(params_from_iter(ids), observation_from)?
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn recent_observations(&self, project: Option<&str>, limit: i64) -> Vec<Observation> {
        match project {
            Some(p) => self.all(
                "SELECT * FROM observations WHERE project = ? AND deleted_at IS NULL ORDER BY created_at DESC, id DESC LIMIT ?",
                params![p, limit],
                observation_from,
            ),
            None => self.all("SELECT * FROM observations WHERE deleted_at IS NULL ORDER BY created_at DESC, id DESC LIMIT ?", [limit], observation_from),
        }
    }

    pub fn observations_for_session(&self, session: &str) -> Vec<Observation> {
        self.all(
            "SELECT * FROM observations WHERE session_id = ? AND deleted_at IS NULL ORDER BY id",
            [session],
            observation_from,
        )
    }

    /// Observations around one id (same project), oldest first.
    pub fn timeline(&self, anchor: i64, before: i64, after: i64) -> Vec<Observation> {
        let Some(a) = self.get_observations(&[anchor]).into_iter().next() else {
            return Vec::new();
        };
        let mut older = self.all(
            "SELECT * FROM observations WHERE project = ? AND id < ? AND deleted_at IS NULL ORDER BY id DESC LIMIT ?",
            params![a.project, anchor, before],
            observation_from,
        );
        older.reverse();
        let newer = self.all(
            "SELECT * FROM observations WHERE project = ? AND id > ? AND deleted_at IS NULL ORDER BY id ASC LIMIT ?",
            params![a.project, anchor, after],
            observation_from,
        );
        older
            .into_iter()
            .chain(std::iter::once(a))
            .chain(newer)
            .collect()
    }

    pub fn search_observations(&self, o: &SearchOptions) -> Vec<Observation> {
        let limit = if o.limit == 0 { 20 } else { o.limit } as i64;
        let mut wh = vec!["o.deleted_at IS NULL".to_string()];
        let mut args: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(p) = o.project {
            wh.push("o.project = ?".into());
            args.push(p.to_string().into());
        }
        if let Some(t) = o.kind {
            wh.push("o.type = ?".into());
            args.push(t.to_string().into());
        }
        let fts = o.query.map(to_fts_query).unwrap_or_default();
        let sql = if fts.is_empty() {
            format!("SELECT o.* FROM observations o WHERE {} ORDER BY o.created_at DESC, o.id DESC LIMIT ?", wh.join(" AND "))
        } else {
            args.insert(0, fts.into());
            format!(
                "SELECT o.* FROM observations_fts f JOIN observations o ON o.id = f.rowid WHERE observations_fts MATCH ? AND {} ORDER BY bm25(observations_fts) LIMIT ?",
                wh.join(" AND ")
            )
        };
        args.push(limit.into());
        self.db
            .prepare(&sql)
            .and_then(|mut st| {
                st.query_map(params_from_iter(args), observation_from)?
                    .collect()
            })
            .unwrap_or_default()
    }

    // ---- lifecycle ----------------------------------------------------------------

    pub fn mark_used(&self, kind: MemoryKind, ids: &[i64], now: i64) {
        let sql = format!("UPDATE {} SET used_at = ? WHERE id = ?", kind.table());
        for id in ids {
            let _ = self.db.execute(&sql, params![now, id]);
        }
    }

    pub fn set_pinned(&self, kind: MemoryKind, id: i64, pinned: bool) -> bool {
        self.db
            .execute(
                &format!(
                    "UPDATE {} SET pinned = ? WHERE id = ? AND deleted_at IS NULL",
                    kind.table()
                ),
                params![pinned as i64, id],
            )
            .unwrap_or(0)
            > 0
    }

    /// Hide; an item's deletion counts as a new version so it reaches the team.
    pub fn forget(&self, kind: MemoryKind, id: i64, now: i64) -> bool {
        let r = match kind {
            MemoryKind::Item => self
                .db
                .execute("UPDATE items SET deleted_at = ?, pinned = 0, version = version + 1, updated_at = ? WHERE id = ? AND deleted_at IS NULL", params![now, now, id]),
            MemoryKind::Observation => self.db.execute("UPDATE observations SET deleted_at = ?, pinned = 0 WHERE id = ? AND deleted_at IS NULL", params![now, id]),
        };
        r.unwrap_or(0) > 0
    }

    pub fn restore(&self, kind: MemoryKind, id: i64, now: i64) -> bool {
        let r = match kind {
            MemoryKind::Item => self.db.execute("UPDATE items SET deleted_at = NULL, version = version + 1, updated_at = ? WHERE id = ? AND deleted_at IS NOT NULL", params![now, id]),
            MemoryKind::Observation => self.db.execute("UPDATE observations SET deleted_at = NULL WHERE id = ? AND deleted_at IS NOT NULL", [id]),
        };
        r.unwrap_or(0) > 0
    }

    /// Delete raw tool events already compressed (or given up on) and the prompts
    /// of ended sessions, older than `days` (#30). `everything`: pending events and
    /// prompts of active sessions too. Returns (events, prompts).
    pub fn purge_raw(&self, days: i64, now: i64, everything: bool) -> (usize, usize) {
        let cutoff = now - days.max(0) * 86_400_000;
        let events = if everything {
            self.db
                .execute("DELETE FROM raw_events WHERE created_at < ?", [cutoff])
        } else {
            self.db.execute(
                "DELETE FROM raw_events WHERE status IN ('done', 'failed') AND created_at < ?",
                [cutoff],
            )
        }
        .unwrap_or(0);
        let prompts = if everything {
            self.db.execute("DELETE FROM prompts WHERE created_at < ?", [cutoff])
        } else {
            self.db.execute(
                "DELETE FROM prompts WHERE created_at < ? AND session_id IN (SELECT id FROM sessions WHERE status != 'active')",
                [cutoff],
            )
        }
        .unwrap_or(0);
        (events, prompts)
    }

    /// Give the space of deleted rows back to the disk.
    pub fn vacuum(&self) {
        let _ = self.db.execute_batch("VACUUM");
    }

    pub fn purge_forgotten(&self, days: i64, now: i64) -> usize {
        let cutoff = now - days * 86_400_000;
        ["observations", "items"]
            .iter()
            .map(|t| {
                self.db
                    .execute(
                        &format!("DELETE FROM {t} WHERE deleted_at IS NOT NULL AND deleted_at < ?"),
                        [cutoff],
                    )
                    .unwrap_or(0)
            })
            .sum()
    }

    pub fn pinned_observations(&self, project: &str) -> Vec<Observation> {
        self.all("SELECT * FROM observations WHERE project = ? AND pinned = 1 AND deleted_at IS NULL ORDER BY created_at DESC", [project], observation_from)
    }

    // ---- summaries --------------------------------------------------------------

    pub fn add_summary(
        &self,
        session: &str,
        project: &str,
        d: &SummaryDraft,
        now: i64,
    ) -> rusqlite::Result<i64> {
        self.db.execute(
            "INSERT INTO summaries (session_id, project, request, investigated, learned, completed, next_steps, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            params![session, project, d.request, d.investigated, d.learned, d.completed, d.next_steps, now],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    pub fn recent_summaries(&self, project: Option<&str>, limit: i64) -> Vec<Summary> {
        match project {
            Some(p) => self.all("SELECT * FROM summaries WHERE project = ? ORDER BY created_at DESC, id DESC LIMIT ?", params![p, limit], summary_from),
            None => self.all("SELECT * FROM summaries ORDER BY created_at DESC, id DESC LIMIT ?", [limit], summary_from),
        }
    }

    pub fn search_summaries(&self, query: &str, project: Option<&str>, limit: i64) -> Vec<Summary> {
        let fts = to_fts_query(query);
        if fts.is_empty() {
            return self.recent_summaries(project, limit);
        }
        match project {
            Some(p) => self.all(
                "SELECT s.* FROM summaries_fts f JOIN summaries s ON s.id = f.rowid WHERE summaries_fts MATCH ? AND s.project = ? ORDER BY bm25(summaries_fts) LIMIT ?",
                params![fts, p, limit],
                summary_from,
            ),
            None => self.all(
                "SELECT s.* FROM summaries_fts f JOIN summaries s ON s.id = f.rowid WHERE summaries_fts MATCH ? ORDER BY bm25(summaries_fts) LIMIT ?",
                params![fts, limit],
                summary_from,
            ),
        }
    }

    pub fn stats(&self) -> Vec<(&'static str, i64)> {
        let q = |sql: &str| {
            self.db
                .query_row(sql, [], |r| r.get::<_, i64>(0))
                .unwrap_or(0)
        };
        vec![
            ("sessions", q("SELECT COUNT(*) FROM sessions")),
            ("prompts", q("SELECT COUNT(*) FROM prompts")),
            ("observations", q("SELECT COUNT(*) FROM observations")),
            ("summaries", q("SELECT COUNT(*) FROM summaries")),
            (
                "pending",
                q("SELECT COUNT(*) FROM raw_events WHERE status = 'pending'"),
            ),
            (
                "failed",
                q("SELECT COUNT(*) FROM raw_events WHERE status = 'failed'"),
            ),
        ]
    }
}
