import { DatabaseSync, type SQLInputValue } from "node:sqlite";
import type {
  Observation,
  ObservationDraft,
  ObservationType,
  Prompt,
  RawEvent,
  Session,
  Summary,
  SummaryDraft,
} from "../types.js";
import { migrate } from "./schema.js";

type Row = Record<string, SQLInputValue>;

/** What can be pinned or forgotten. */
export type MemoryKind = "observation" | "item";
const TABLE: Record<MemoryKind, string> = { observation: "observations", item: "items" };

export interface WorkTouch {
  session_id: string;
  path: string;
  kind: "edit" | "claim";
  note: string | null;
  at: number;
  root: string | null;
  branch: string | null;
}

export interface SearchOptions {
  query?: string;
  project?: string;
  type?: ObservationType;
  limit?: number;
}

/** All reads and writes of the memory database. */
export class Store {
  readonly db: DatabaseSync;

  constructor(path: string) {
    this.db = new DatabaseSync(path);
    this.db.exec("PRAGMA busy_timeout = 60000; PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;");
    migrate(this.db);
  }

  close(): void {
    this.db.close();
  }

  // ---- sessions -----------------------------------------------------------

  /** Create the session if new; returns it either way. */
  upsertSession(id: string, project: string, cwd: string, now = Date.now()): Session {
    this.db
      .prepare(
        `INSERT INTO sessions (id, project, cwd, started_at) VALUES (?, ?, ?, ?)
         ON CONFLICT(id) DO UPDATE SET status = 'active', ended_at = NULL`,
      )
      .run(id, project, cwd, now);
    return this.getSession(id)!;
  }

  getSession(id: string): Session | undefined {
    return this.db.prepare("SELECT * FROM sessions WHERE id = ?").get(id) as Session | undefined;
  }

  endSession(id: string, now = Date.now()): void {
    this.db.prepare("UPDATE sessions SET status = 'ended', ended_at = ? WHERE id = ?").run(now, id);
    this.db.prepare("DELETE FROM file_touches WHERE session_id = ? AND kind = 'claim'").run(id);
  }

  listSessions(project?: string, limit = 50): Session[] {
    const sql = project
      ? "SELECT * FROM sessions WHERE project = ? ORDER BY started_at DESC LIMIT ?"
      : "SELECT * FROM sessions ORDER BY started_at DESC LIMIT ?";
    const args = project ? [project, limit] : [limit];
    return this.db.prepare(sql).all(...args) as unknown as Session[];
  }

  listProjects(): { project: string; sessions: number; observations: number }[] {
    return this.db
      .prepare(
        `SELECT s.project AS project, COUNT(DISTINCT s.id) AS sessions,
                (SELECT COUNT(*) FROM observations o WHERE o.project = s.project) AS observations
         FROM sessions s GROUP BY s.project ORDER BY MAX(s.started_at) DESC`,
      )
      .all() as unknown as { project: string; sessions: number; observations: number }[];
  }

  /** Where a session runs: its Claude Code process, working tree and branch. */
  setSessionPlace(id: string, place: { claudePid?: number | null; root?: string | null; branch?: string | null; repoId?: string | null }): void {
    this.db
      .prepare(
        "UPDATE sessions SET claude_pid = COALESCE(?, claude_pid), root = COALESCE(?, root), branch = COALESCE(?, branch), repo_id = COALESCE(?, repo_id) WHERE id = ?",
      )
      .run(place.claudePid ?? null, place.root ?? null, place.branch ?? null, place.repoId ?? null, id);
  }

  setTranscriptOffset(id: string, offset: number): void {
    this.db.prepare("UPDATE sessions SET transcript_offset = ? WHERE id = ?").run(offset, id);
  }

  /** The newest active session of a Claude Code process (MCP servers only know the process). */
  sessionByClaudePid(pid: number): Session | undefined {
    return this.db
      .prepare("SELECT * FROM sessions WHERE claude_pid = ? AND status = 'active' ORDER BY started_at DESC LIMIT 1")
      .get(pid) as Session | undefined;
  }

  // ---- parallel work ------------------------------------------------------

  touch(sessionId: string, repo: string, path: string, kind: "edit" | "claim", note: string | null = null, now = Date.now()): void {
    this.db
      .prepare(
        `INSERT INTO file_touches (session_id, repo, path, kind, note, at) VALUES (?, ?, ?, ?, ?, ?)
         ON CONFLICT DO UPDATE SET at = excluded.at, note = COALESCE(excluded.note, file_touches.note)`,
      )
      .run(sessionId, repo, path, kind, note, now);
  }

  release(sessionId: string, repo: string, path?: string): number {
    const res = path
      ? this.db.prepare("DELETE FROM file_touches WHERE session_id = ? AND repo = ? AND kind = 'claim' AND path = ?").run(sessionId, repo, path)
      : this.db.prepare("DELETE FROM file_touches WHERE session_id = ? AND repo = ? AND kind = 'claim'").run(sessionId, repo);
    return Number(res.changes);
  }

  /** Other active sessions that edited or claimed this file (or a folder holding it) recently. */
  othersOn(repo: string, path: string, sessionId: string, sinceMs: number, now = Date.now()): WorkTouch[] {
    return this.db
      .prepare(
        `SELECT t.session_id, t.path, t.kind, t.note, t.at, s.root, s.branch FROM file_touches t JOIN sessions s ON s.id = t.session_id
         WHERE t.repo = ? AND t.session_id != ? AND s.status = 'active' AND (t.kind = 'claim' OR t.at >= ?)
           AND (t.path = ? OR (substr(t.path, -1) = '/' AND substr(?, 1, length(t.path)) = t.path))
         ORDER BY t.at DESC`,
      )
      .all(repo, sessionId, now - sinceMs, path, path) as unknown as WorkTouch[];
  }

  /** Active sessions on a repository and what they touched recently. */
  activeWork(repo: string, sinceMs: number, now = Date.now()): WorkTouch[] {
    return this.db
      .prepare(
        `SELECT t.session_id, t.path, t.kind, t.note, t.at, s.root, s.branch FROM file_touches t JOIN sessions s ON s.id = t.session_id
         WHERE t.repo = ? AND s.status = 'active' AND (t.kind = 'claim' OR t.at >= ?) ORDER BY t.session_id, t.at DESC`,
      )
      .all(repo, now - sinceMs) as unknown as WorkTouch[];
  }

  // ---- prompts ------------------------------------------------------------

  addPrompt(sessionId: string, text: string, now = Date.now()): Prompt {
    const next = this.db
      .prepare("SELECT COALESCE(MAX(prompt_number), 0) + 1 AS n FROM prompts WHERE session_id = ?")
      .get(sessionId) as { n: number };
    const res = this.db
      .prepare("INSERT INTO prompts (session_id, prompt_number, text, created_at) VALUES (?, ?, ?, ?)")
      .run(sessionId, next.n, text, now);
    return { id: Number(res.lastInsertRowid), session_id: sessionId, prompt_number: next.n, text, created_at: now };
  }

  promptsFor(sessionId: string): Prompt[] {
    return this.db
      .prepare("SELECT * FROM prompts WHERE session_id = ? ORDER BY prompt_number")
      .all(sessionId) as unknown as Prompt[];
  }

  // ---- raw events (the work queue) ----------------------------------------

  addRawEvent(sessionId: string, toolName: string, input: string, output: string, now = Date.now()): number {
    const res = this.db
      .prepare("INSERT INTO raw_events (session_id, tool_name, input, output, created_at) VALUES (?, ?, ?, ?, ?)")
      .run(sessionId, toolName, input, output, now);
    return Number(res.lastInsertRowid);
  }

  /** The session with the oldest pending event, or undefined when the queue is empty. */
  nextPendingSession(): string | undefined {
    const row = this.db
      .prepare("SELECT session_id FROM raw_events WHERE status = 'pending' ORDER BY id LIMIT 1")
      .get() as { session_id: string } | undefined;
    return row?.session_id;
  }

  pendingEvents(sessionId: string, limit: number): RawEvent[] {
    return this.db
      .prepare("SELECT * FROM raw_events WHERE session_id = ? AND status = 'pending' ORDER BY id LIMIT ?")
      .all(sessionId, limit) as unknown as RawEvent[];
  }

  countPending(sessionId?: string): number {
    const row = (
      sessionId
        ? this.db.prepare("SELECT COUNT(*) AS n FROM raw_events WHERE status = 'pending' AND session_id = ?").get(sessionId)
        : this.db.prepare("SELECT COUNT(*) AS n FROM raw_events WHERE status = 'pending'").get()
    ) as { n: number };
    return row.n;
  }

  markEventsDone(ids: number[]): void {
    const stmt = this.db.prepare("UPDATE raw_events SET status = 'done', error = NULL WHERE id = ?");
    for (const id of ids) stmt.run(id);
  }

  /** Count a failed attempt; after `maxAttempts` the event is parked as failed. */
  markEventsFailed(ids: number[], error: string, maxAttempts: number): void {
    const stmt = this.db.prepare(
      `UPDATE raw_events SET attempts = attempts + 1, error = ?,
         status = CASE WHEN attempts + 1 >= ? THEN 'failed' ELSE 'pending' END
       WHERE id = ?`,
    );
    for (const id of ids) stmt.run(error, maxAttempts, id);
  }

  // ---- observations -------------------------------------------------------

  addObservations(
    sessionId: string,
    project: string,
    drafts: ObservationDraft[],
    now = Date.now(),
    git: { branch?: string | null; commit?: string | null; featureOf?: (files: string[]) => string | null } = {},
  ): number[] {
    const stmt = this.db.prepare(
      `INSERT INTO observations (session_id, project, type, title, narrative, facts, concepts, files, created_at, branch, commit_sha, feature)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
    );
    return drafts.map((d) =>
      Number(
        stmt.run(
          sessionId,
          project,
          d.type,
          d.title,
          d.narrative,
          JSON.stringify(d.facts),
          JSON.stringify(d.concepts),
          JSON.stringify(d.files),
          now,
          git.branch ?? null,
          git.commit ?? null,
          git.featureOf?.(d.files) ?? null,
        ).lastInsertRowid,
      ),
    );
  }

  getObservations(ids: number[]): Observation[] {
    if (ids.length === 0) return [];
    const marks = ids.map(() => "?").join(",");
    return (this.db.prepare(`SELECT * FROM observations WHERE id IN (${marks}) AND deleted_at IS NULL ORDER BY id`).all(...ids) as Row[]).map(
      toObservation,
    );
  }

  recentObservations(project: string | undefined, limit: number): Observation[] {
    const sql = project
      ? "SELECT * FROM observations WHERE project = ? AND deleted_at IS NULL ORDER BY created_at DESC, id DESC LIMIT ?"
      : "SELECT * FROM observations WHERE deleted_at IS NULL ORDER BY created_at DESC, id DESC LIMIT ?";
    const args = project ? [project, limit] : [limit];
    return (this.db.prepare(sql).all(...args) as Row[]).map(toObservation);
  }

  observationsForSession(sessionId: string): Observation[] {
    return (
      this.db.prepare("SELECT * FROM observations WHERE session_id = ? AND deleted_at IS NULL ORDER BY id").all(sessionId) as Row[]
    ).map(toObservation);
  }

  /** Observations around one id (same project), oldest first. */
  timeline(anchorId: number, before: number, after: number): Observation[] {
    const anchor = this.getObservations([anchorId])[0];
    if (!anchor) return [];
    const older = this.db
      .prepare("SELECT * FROM observations WHERE project = ? AND id < ? AND deleted_at IS NULL ORDER BY id DESC LIMIT ?")
      .all(anchor.project, anchorId, before) as Row[];
    const newer = this.db
      .prepare("SELECT * FROM observations WHERE project = ? AND id > ? AND deleted_at IS NULL ORDER BY id ASC LIMIT ?")
      .all(anchor.project, anchorId, after) as Row[];
    return [...older.reverse().map(toObservation), anchor, ...newer.map(toObservation)];
  }

  /** Full-text search (FTS5, ranked by bm25) or, without a query, the newest. */
  searchObservations(opts: SearchOptions): Observation[] {
    const limit = opts.limit ?? 20;
    const where: string[] = ["o.deleted_at IS NULL"];
    const args: SQLInputValue[] = [];
    if (opts.project) {
      where.push("o.project = ?");
      args.push(opts.project);
    }
    if (opts.type) {
      where.push("o.type = ?");
      args.push(opts.type);
    }
    const match = opts.query ? toFtsQuery(opts.query) : "";
    if (!match) {
      const cond = `WHERE ${where.join(" AND ")}`;
      return (
        this.db
          .prepare(`SELECT o.* FROM observations o ${cond} ORDER BY o.created_at DESC, o.id DESC LIMIT ?`)
          .all(...args, limit) as Row[]
      ).map(toObservation);
    }
    where.unshift("observations_fts MATCH ?");
    args.unshift(match);
    const sql = `SELECT o.* FROM observations_fts f JOIN observations o ON o.id = f.rowid
                 WHERE ${where.join(" AND ")} ORDER BY bm25(observations_fts) LIMIT ?`;
    return (this.db.prepare(sql).all(...args, limit) as Row[]).map(toObservation);
  }

  // ---- lifecycle: used, pinned, forgotten -------------------------------------

  /** Remember that these were read in full (ranking and clean-up use it). */
  markUsed(kind: MemoryKind, ids: number[], now = Date.now()): void {
    const stmt = this.db.prepare(`UPDATE ${TABLE[kind]} SET used_at = ? WHERE id = ?`);
    for (const id of ids) stmt.run(now, id);
  }

  /** Pinned observations and items are always given to a new session. */
  setPinned(kind: MemoryKind, id: number, pinned: boolean): boolean {
    return Number(this.db.prepare(`UPDATE ${TABLE[kind]} SET pinned = ? WHERE id = ? AND deleted_at IS NULL`).run(pinned ? 1 : 0, id).changes) > 0;
  }

  /** Hide an observation or item; it can be restored until it is purged (30 days). */
  forget(kind: MemoryKind, id: number, now = Date.now()): boolean {
    // an item's deletion is shared with the team: it counts as a new version
    const bump = kind === "item" ? ", version = version + 1, updated_at = ?" : "";
    const args = kind === "item" ? [now, now, id] : [now, id];
    return Number(this.db.prepare(`UPDATE ${TABLE[kind]} SET deleted_at = ?, pinned = 0${bump} WHERE id = ? AND deleted_at IS NULL`).run(...args).changes) > 0;
  }

  restore(kind: MemoryKind, id: number, now = Date.now()): boolean {
    const bump = kind === "item" ? ", version = version + 1, updated_at = ?" : "";
    const args = kind === "item" ? [now, id] : [id];
    return Number(this.db.prepare(`UPDATE ${TABLE[kind]} SET deleted_at = NULL${bump} WHERE id = ? AND deleted_at IS NOT NULL`).run(...args).changes) > 0;
  }

  /** Delete for good what was forgotten more than `days` days ago. */
  purgeForgotten(days = 30, now = Date.now()): number {
    const cutoff = now - days * 86_400_000;
    let n = 0;
    for (const table of Object.values(TABLE)) n += Number(this.db.prepare(`DELETE FROM ${table} WHERE deleted_at IS NOT NULL AND deleted_at < ?`).run(cutoff).changes);
    return n;
  }

  pinnedObservations(project: string): Observation[] {
    return (
      this.db.prepare("SELECT * FROM observations WHERE project = ? AND pinned = 1 AND deleted_at IS NULL ORDER BY created_at DESC").all(project) as Row[]
    ).map(toObservation);
  }

  // ---- summaries ----------------------------------------------------------

  addSummary(sessionId: string, project: string, draft: SummaryDraft, now = Date.now()): number {
    const res = this.db
      .prepare(
        `INSERT INTO summaries (session_id, project, request, investigated, learned, completed, next_steps, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)`,
      )
      .run(
        sessionId,
        project,
        draft.request,
        draft.investigated,
        draft.learned,
        draft.completed,
        draft.next_steps,
        now,
      );
    return Number(res.lastInsertRowid);
  }

  recentSummaries(project: string | undefined, limit: number): Summary[] {
    const sql = project
      ? "SELECT * FROM summaries WHERE project = ? ORDER BY created_at DESC, id DESC LIMIT ?"
      : "SELECT * FROM summaries ORDER BY created_at DESC, id DESC LIMIT ?";
    const args = project ? [project, limit] : [limit];
    return this.db.prepare(sql).all(...args) as unknown as Summary[];
  }

  searchSummaries(query: string, project?: string, limit = 10): Summary[] {
    const match = toFtsQuery(query);
    if (!match) return this.recentSummaries(project, limit);
    const cond = project ? "AND s.project = ?" : "";
    const args: SQLInputValue[] = project ? [match, project, limit] : [match, limit];
    return this.db
      .prepare(
        `SELECT s.* FROM summaries_fts f JOIN summaries s ON s.id = f.rowid
         WHERE summaries_fts MATCH ? ${cond} ORDER BY bm25(summaries_fts) LIMIT ?`,
      )
      .all(...args) as unknown as Summary[];
  }

  stats(): Record<string, number> {
    const count = (sql: string) => (this.db.prepare(sql).get() as { n: number }).n;
    return {
      sessions: count("SELECT COUNT(*) AS n FROM sessions"),
      prompts: count("SELECT COUNT(*) AS n FROM prompts"),
      observations: count("SELECT COUNT(*) AS n FROM observations"),
      summaries: count("SELECT COUNT(*) AS n FROM summaries"),
      pending: count("SELECT COUNT(*) AS n FROM raw_events WHERE status = 'pending'"),
      failed: count("SELECT COUNT(*) AS n FROM raw_events WHERE status = 'failed'"),
    };
  }
}

function parseList(value: unknown): string[] {
  try {
    const parsed: unknown = JSON.parse(String(value ?? "[]"));
    return Array.isArray(parsed) ? parsed.map(String) : [];
  } catch {
    return [];
  }
}

function toObservation(row: Row): Observation {
  return {
    id: Number(row.id),
    session_id: String(row.session_id),
    project: String(row.project),
    type: String(row.type) as ObservationType,
    title: String(row.title),
    narrative: String(row.narrative),
    facts: parseList(row.facts),
    concepts: parseList(row.concepts),
    files: parseList(row.files),
    created_at: Number(row.created_at),
    feature: row.feature == null ? null : String(row.feature),
    pinned: Number(row.pinned ?? 0) === 1,
    used_at: row.used_at == null ? null : Number(row.used_at),
  };
}

/**
 * Turn free text into a safe FTS5 query: each word becomes a quoted prefix
 * term, joined with OR, so user input can never be an FTS syntax error.
 */
export function toFtsQuery(text: string): string {
  const words = text
    .split(/[^\p{L}\p{N}_]+/u)
    .map((w) => w.trim())
    .filter((w) => w.length > 0);
  return words.map((w) => `"${w.replaceAll('"', "")}"*`).join(" OR ");
}
