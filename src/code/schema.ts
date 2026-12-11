import type { DatabaseSync } from "node:sqlite";

/**
 * Schema of a code index (one database per repository working tree).
 * Append new migrations at the end; never edit an old one.
 */
export const CODE_MIGRATIONS: string[] = [
  // 1: files, symbols, edges
  `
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
  `,
  // 2: features (groups of files) with names people use for them
  `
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
  `,
  // 3: indexes for foreign keys: without them, deleting a file's symbols scanned every edge
  `
  CREATE INDEX IF NOT EXISTS idx_symbols_parent ON symbols(parent_id);
  CREATE INDEX IF NOT EXISTS idx_edges_from_symbol ON edges(from_symbol_id);
  `,
];

export function migrateCode(db: DatabaseSync): number {
  // Each step re-reads the version inside its write transaction, so several
  // processes opening the database at once (hooks, MCP, worker) migrate it once.
  for (;;) {
    db.exec("BEGIN IMMEDIATE");
    try {
      const { user_version: v } = db.prepare("PRAGMA user_version").get() as { user_version: number };
      if (v >= CODE_MIGRATIONS.length) {
        db.exec("COMMIT");
        return v;
      }
      db.exec(CODE_MIGRATIONS[v]!);
      db.exec(`PRAGMA user_version = ${v + 1}`);
      db.exec("COMMIT");
    } catch (err) {
      db.exec("ROLLBACK");
      throw err;
    }
  }
}
