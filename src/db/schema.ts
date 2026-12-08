import type { DatabaseSync } from "node:sqlite";

/**
 * Ordered migrations. Each one runs once; `PRAGMA user_version` holds how many
 * have run. Add new migrations at the end, never edit an old one.
 */
export const MIGRATIONS: string[] = [
  // 1: core tables
  `
  CREATE TABLE sessions (
    id          TEXT PRIMARY KEY,           -- Claude Code session_id
    project     TEXT NOT NULL,
    cwd         TEXT NOT NULL,
    started_at  INTEGER NOT NULL,
    ended_at    INTEGER,
    status      TEXT NOT NULL DEFAULT 'active'  -- active | ended
  );
  CREATE INDEX idx_sessions_project ON sessions(project, started_at DESC);

  CREATE TABLE prompts (
    id             INTEGER PRIMARY KEY,
    session_id     TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    prompt_number  INTEGER NOT NULL,
    text           TEXT NOT NULL,
    created_at     INTEGER NOT NULL
  );
  CREATE INDEX idx_prompts_session ON prompts(session_id, prompt_number);

  -- Raw tool events waiting for (or done with) compression.
  CREATE TABLE raw_events (
    id          INTEGER PRIMARY KEY,
    session_id  TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    tool_name   TEXT NOT NULL,
    input       TEXT NOT NULL,
    output      TEXT NOT NULL,
    created_at  INTEGER NOT NULL,
    status      TEXT NOT NULL DEFAULT 'pending',  -- pending | done | failed
    attempts    INTEGER NOT NULL DEFAULT 0,
    error       TEXT
  );
  CREATE INDEX idx_raw_events_status ON raw_events(status, session_id, id);

  CREATE TABLE observations (
    id          INTEGER PRIMARY KEY,
    session_id  TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    project     TEXT NOT NULL,
    type        TEXT NOT NULL,        -- decision | bugfix | feature | refactor | discovery | change
    title       TEXT NOT NULL,
    narrative   TEXT NOT NULL,
    facts       TEXT NOT NULL DEFAULT '[]',     -- JSON string[]
    concepts    TEXT NOT NULL DEFAULT '[]',     -- JSON string[]
    files       TEXT NOT NULL DEFAULT '[]',     -- JSON string[]
    created_at  INTEGER NOT NULL
  );
  CREATE INDEX idx_observations_project ON observations(project, created_at DESC);
  CREATE INDEX idx_observations_session ON observations(session_id, id);

  CREATE VIRTUAL TABLE observations_fts USING fts5(
    title, narrative, facts, concepts, files,
    content='observations', content_rowid='id', tokenize='unicode61 remove_diacritics 2'
  );
  CREATE TRIGGER observations_ai AFTER INSERT ON observations BEGIN
    INSERT INTO observations_fts(rowid, title, narrative, facts, concepts, files)
    VALUES (new.id, new.title, new.narrative, new.facts, new.concepts, new.files);
  END;
  CREATE TRIGGER observations_ad AFTER DELETE ON observations BEGIN
    INSERT INTO observations_fts(observations_fts, rowid, title, narrative, facts, concepts, files)
    VALUES ('delete', old.id, old.title, old.narrative, old.facts, old.concepts, old.files);
  END;

  CREATE TABLE summaries (
    id            INTEGER PRIMARY KEY,
    session_id    TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    project       TEXT NOT NULL,
    request       TEXT NOT NULL,
    investigated  TEXT NOT NULL,
    learned       TEXT NOT NULL,
    completed     TEXT NOT NULL,
    next_steps    TEXT NOT NULL,
    created_at    INTEGER NOT NULL
  );
  CREATE INDEX idx_summaries_project ON summaries(project, created_at DESC);

  CREATE VIRTUAL TABLE summaries_fts USING fts5(
    request, investigated, learned, completed, next_steps,
    content='summaries', content_rowid='id', tokenize='unicode61 remove_diacritics 2'
  );
  CREATE TRIGGER summaries_ai AFTER INSERT ON summaries BEGIN
    INSERT INTO summaries_fts(rowid, request, investigated, learned, completed, next_steps)
    VALUES (new.id, new.request, new.investigated, new.learned, new.completed, new.next_steps);
  END;
  CREATE TRIGGER summaries_ad AFTER DELETE ON summaries BEGIN
    INSERT INTO summaries_fts(summaries_fts, rowid, request, investigated, learned, completed, next_steps)
    VALUES ('delete', old.id, old.request, old.investigated, old.learned, old.completed, old.next_steps);
  END;
  `,
];

export function migrate(db: DatabaseSync): number {
  const row = db.prepare("PRAGMA user_version").get() as { user_version: number };
  let version = row.user_version;
  while (version < MIGRATIONS.length) {
    const sql = MIGRATIONS[version]!;
    db.exec("BEGIN");
    try {
      db.exec(sql);
      db.exec(`PRAGMA user_version = ${version + 1}`);
      db.exec("COMMIT");
    } catch (err) {
      db.exec("ROLLBACK");
      throw err;
    }
    version++;
  }
  return version;
}
