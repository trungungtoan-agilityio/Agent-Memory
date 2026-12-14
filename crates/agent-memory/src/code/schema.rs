//! Schema of a code index; the same migrations as `src/code/schema.ts`.
//! Append new migrations at the end; never edit an old one.

use rusqlite::Connection;

pub const CODE_MIGRATIONS: &[&str] = &[
    r#"
  CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);

  CREATE TABLE files (
    id          INTEGER PRIMARY KEY,
    path        TEXT NOT NULL UNIQUE,     -- repository-relative, POSIX separators
    lang        TEXT NOT NULL,
    hash        TEXT NOT NULL,            -- sha1 of the content
    size        INTEGER NOT NULL,
    lines       INTEGER NOT NULL,
    is_test     INTEGER NOT NULL DEFAULT 0,
    indexed_at  INTEGER NOT NULL
  );

  CREATE TABLE symbols (
    id          INTEGER PRIMARY KEY,
    file_id     INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    parent_id   INTEGER REFERENCES symbols(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    qualname    TEXT NOT NULL,
    kind        TEXT NOT NULL,
    exported    INTEGER NOT NULL DEFAULT 0,
    start_line  INTEGER NOT NULL,
    end_line    INTEGER NOT NULL,
    signature   TEXT NOT NULL DEFAULT '',
    doc         TEXT NOT NULL DEFAULT ''
  );
  CREATE INDEX idx_symbols_file ON symbols(file_id);
  CREATE INDEX idx_symbols_name ON symbols(name);

  -- Search text per symbol; rowid = symbols.id.
  CREATE VIRTUAL TABLE symbols_fts USING fts5(
    terms, path, doc, tokenize='unicode61 remove_diacritics 2'
  );

  CREATE TABLE edges (
    id                INTEGER PRIMARY KEY,
    file_id           INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    from_symbol_id    INTEGER REFERENCES symbols(id) ON DELETE CASCADE,
    kind              TEXT NOT NULL,
    target            TEXT NOT NULL,
    module            TEXT,
    line              INTEGER NOT NULL,
    target_file_id    INTEGER,
    target_symbol_id  INTEGER
  );
  CREATE INDEX idx_edges_file ON edges(file_id);
  CREATE INDEX idx_edges_target ON edges(kind, target);
  CREATE INDEX idx_edges_target_symbol ON edges(target_symbol_id);
  CREATE INDEX idx_edges_target_file ON edges(target_file_id);
  "#,
    r#"
  CREATE TABLE features (
    id          INTEGER PRIMARY KEY,
    key         TEXT NOT NULL UNIQUE,      -- stable id from the folder or name, e.g. "receipts"
    name        TEXT NOT NULL,             -- English name
    aliases     TEXT NOT NULL DEFAULT '[]',-- JSON: other names (Vietnamese, product terms)
    summary     TEXT NOT NULL DEFAULT '',
    labeled_at  INTEGER                    -- when Claude last named it; NULL = never
  );
  CREATE TABLE feature_files (
    feature_id  INTEGER NOT NULL REFERENCES features(id) ON DELETE CASCADE,
    file_id     INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    PRIMARY KEY (feature_id, file_id)
  );
  CREATE INDEX idx_feature_files_file ON feature_files(file_id);
  "#,
    r#"
  CREATE INDEX IF NOT EXISTS idx_symbols_parent ON symbols(parent_id);
  CREATE INDEX IF NOT EXISTS idx_edges_from_symbol ON edges(from_symbol_id);
  "#,
    // #33: size and modification time per file, so unchanged files are not read again
    r#"
  CREATE TABLE IF NOT EXISTS file_stats (
    path   TEXT PRIMARY KEY,
    mtime  INTEGER NOT NULL,
    size   INTEGER NOT NULL
  );
  "#,
];

/// Run missing migrations. Each step re-reads the version inside its write
/// transaction, so several processes opening the index at once migrate it once.
pub fn migrate(db: &Connection, migrations: &[&str]) -> rusqlite::Result<usize> {
    loop {
        db.execute_batch("BEGIN IMMEDIATE")?;
        let v = db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? as usize;
        if v >= migrations.len() {
            db.execute_batch("COMMIT")?;
            return Ok(v);
        }
        let step = db
            .execute_batch(migrations[v])
            .and_then(|_| db.execute_batch(&format!("PRAGMA user_version = {}", v + 1)));
        match step {
            Ok(()) => db.execute_batch("COMMIT")?,
            Err(e) => {
                let _ = db.execute_batch("ROLLBACK");
                return Err(e);
            }
        }
    }
}
