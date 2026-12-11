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
  // 2: who works on which files (parallel sessions and worktrees)
  `
  ALTER TABLE sessions ADD COLUMN claude_pid INTEGER;
  ALTER TABLE sessions ADD COLUMN root TEXT;
  ALTER TABLE sessions ADD COLUMN branch TEXT;
  CREATE TABLE file_touches (
    session_id  TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    repo        TEXT NOT NULL,             -- shared git dir: same for every worktree of a clone
    path        TEXT NOT NULL,             -- repository-relative; a claim ending in "/" covers a folder
    kind        TEXT NOT NULL,             -- edit | claim
    note        TEXT,
    at          INTEGER NOT NULL,
    PRIMARY KEY (session_id, repo, path, kind)
  );
  CREATE INDEX idx_touches_repo ON file_touches(repo, path);
  `,
  // 3: history: features, decisions and bugs with their steps; git context; commits
  `
  ALTER TABLE sessions ADD COLUMN repo_id TEXT;                 -- remote URL (or local repo key)
  ALTER TABLE sessions ADD COLUMN transcript_offset INTEGER NOT NULL DEFAULT 0;
  ALTER TABLE observations ADD COLUMN branch TEXT;
  ALTER TABLE observations ADD COLUMN commit_sha TEXT;

  CREATE TABLE items (
    id          INTEGER PRIMARY KEY,
    repo_id     TEXT NOT NULL,
    kind        TEXT NOT NULL,              -- feature | decision | bug
    title       TEXT NOT NULL,
    status      TEXT NOT NULL,              -- feature: in_progress|in_review|merged|abandoned; decision: accepted|superseded; bug: open|fixing|fixed|wontfix
    feature     TEXT,                       -- code-map feature key it belongs to
    summary     TEXT NOT NULL DEFAULT '',
    details     TEXT NOT NULL DEFAULT '{}', -- JSON: context/decision/reasons/alternatives or symptom/cause/fix/test
    files       TEXT NOT NULL DEFAULT '[]',
    branch      TEXT,
    commits     TEXT NOT NULL DEFAULT '[]',
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
  );
  CREATE INDEX idx_items_repo ON items(repo_id, kind, status);
  CREATE INDEX idx_items_feature ON items(repo_id, feature);
  CREATE VIRTUAL TABLE items_fts USING fts5(
    title, summary, details, feature, content='items', content_rowid='id', tokenize='unicode61 remove_diacritics 2'
  );
  CREATE TRIGGER items_ai AFTER INSERT ON items BEGIN
    INSERT INTO items_fts(rowid, title, summary, details, feature) VALUES (new.id, new.title, new.summary, new.details, new.feature);
  END;
  CREATE TRIGGER items_ad AFTER DELETE ON items BEGIN
    INSERT INTO items_fts(items_fts, rowid, title, summary, details, feature) VALUES ('delete', old.id, old.title, old.summary, old.details, old.feature);
  END;
  CREATE TRIGGER items_au AFTER UPDATE ON items BEGIN
    INSERT INTO items_fts(items_fts, rowid, title, summary, details, feature) VALUES ('delete', old.id, old.title, old.summary, old.details, old.feature);
    INSERT INTO items_fts(rowid, title, summary, details, feature) VALUES (new.id, new.title, new.summary, new.details, new.feature);
  END;

  -- Steps of an item: created, status changes, notes, commits.
  CREATE TABLE item_events (
    id          INTEGER PRIMARY KEY,
    item_id     INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    at          INTEGER NOT NULL,
    status      TEXT,
    note        TEXT NOT NULL DEFAULT '',
    session_id  TEXT,
    branch      TEXT,
    commit_sha  TEXT
  );
  CREATE INDEX idx_item_events_item ON item_events(item_id, at);

  CREATE TABLE commits (
    repo_id     TEXT NOT NULL,
    sha         TEXT NOT NULL,
    subject     TEXT NOT NULL,
    author      TEXT NOT NULL,
    at          INTEGER NOT NULL,
    merged_branch TEXT,                     -- branch a merge/squash commit brought in, when known
    pr          INTEGER,
    files       TEXT NOT NULL DEFAULT '[]',
    PRIMARY KEY (repo_id, sha)
  );
  CREATE INDEX idx_commits_branch ON commits(repo_id, merged_branch);
  `,
  // 4: stable ids so items and steps can be shared as files (.agentmem/) across machines
  `
  ALTER TABLE items ADD COLUMN uid TEXT;
  ALTER TABLE item_events ADD COLUMN uid TEXT;
  UPDATE items SET uid = lower(hex(randomblob(8))) WHERE uid IS NULL;
  UPDATE item_events SET uid = lower(hex(randomblob(8))) WHERE uid IS NULL;
  CREATE UNIQUE INDEX idx_items_uid ON items(uid);
  CREATE UNIQUE INDEX idx_item_events_uid ON item_events(uid);
  `,
  // 5: lifecycle: what was used, what is pinned, soft delete; item versions; observation feature
  `
  ALTER TABLE observations ADD COLUMN feature TEXT;
  ALTER TABLE observations ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;
  ALTER TABLE observations ADD COLUMN used_at INTEGER;
  ALTER TABLE observations ADD COLUMN deleted_at INTEGER;
  ALTER TABLE items ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;
  ALTER TABLE items ADD COLUMN used_at INTEGER;
  ALTER TABLE items ADD COLUMN deleted_at INTEGER;
  ALTER TABLE items ADD COLUMN version INTEGER NOT NULL DEFAULT 1;
  `,
];

export function migrate(db: DatabaseSync): number {
  // Each step re-reads the version inside its write transaction, so several
  // processes opening the database at once (hooks, MCP, worker) migrate it once.
  for (;;) {
    db.exec("BEGIN IMMEDIATE");
    try {
      const { user_version: v } = db.prepare("PRAGMA user_version").get() as { user_version: number };
      if (v >= MIGRATIONS.length) {
        db.exec("COMMIT");
        return v;
      }
      db.exec(MIGRATIONS[v]!);
      db.exec(`PRAGMA user_version = ${v + 1}`);
      db.exec("COMMIT");
    } catch (err) {
      db.exec("ROLLBACK");
      throw err;
    }
  }
}
