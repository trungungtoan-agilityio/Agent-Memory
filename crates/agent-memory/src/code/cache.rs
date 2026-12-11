//! Parse results keyed by file content, shared by every working tree on the
//! machine. Separate from the TypeScript cache (its own file) because the two
//! extractors may differ in small ways.

use super::extract::{Extraction, EXTRACT_VERSION};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;

pub struct ParseCache {
    db: Connection,
    pub hits: usize,
    pub misses: usize,
}

impl ParseCache {
    pub fn open(path: &Path) -> rusqlite::Result<ParseCache> {
        let db = Connection::open(path)?;
        db.execute_batch(
            "PRAGMA busy_timeout = 60000; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS parses (hash TEXT NOT NULL, lang TEXT NOT NULL, version INTEGER NOT NULL,
               data TEXT NOT NULL, used_at INTEGER NOT NULL, PRIMARY KEY (hash, lang, version));",
        )?;
        Ok(ParseCache {
            db,
            hits: 0,
            misses: 0,
        })
    }

    pub fn get(&mut self, hash: &str, lang: &str) -> Option<Extraction> {
        let data: Option<String> = self
            .db
            .query_row(
                "SELECT data FROM parses WHERE hash = ? AND lang = ? AND version = ?",
                params![hash, lang, EXTRACT_VERSION],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        match data.and_then(|d| serde_json::from_str(&d).ok()) {
            Some(x) => {
                self.hits += 1;
                Some(x)
            }
            None => {
                self.misses += 1;
                None
            }
        }
    }

    pub fn put_many(
        &self,
        items: &[(String, String, Extraction)],
        now: i64,
    ) -> rusqlite::Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        self.db.execute_batch("BEGIN IMMEDIATE")?;
        {
            let mut st = self.db.prepare_cached(
                "INSERT INTO parses (hash, lang, version, data, used_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT DO UPDATE SET data = excluded.data, used_at = excluded.used_at",
            )?;
            for (hash, lang, x) in items {
                st.execute(params![
                    hash,
                    lang,
                    EXTRACT_VERSION,
                    serde_json::to_string(x).unwrap_or_default(),
                    now
                ])?;
            }
        }
        self.db.execute_batch("COMMIT")
    }

    pub fn prune(&self, days: i64, now: i64) -> rusqlite::Result<usize> {
        self.db.execute(
            "DELETE FROM parses WHERE used_at < ? OR version != ?",
            params![now - days * 86_400_000, EXTRACT_VERSION],
        )
    }
}
