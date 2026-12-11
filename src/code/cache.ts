import { DatabaseSync } from "node:sqlite";
import { join } from "node:path";
import { existsSync, mkdirSync } from "node:fs";
import { homeDir } from "../config.js";
import { EXTRACT_VERSION, type Extraction } from "./extract.js";

/**
 * Parse results keyed by file content (sha1 + language), shared by every
 * working tree on the machine. Worktrees and branches of one repository
 * share most files, so the second one indexes almost without parsing.
 */
export class ParseCache {
  private readonly db: DatabaseSync;
  private readonly getStmt;
  private readonly putStmt;
  private readonly touchStmt;
  hits = 0;
  misses = 0;

  /** Bump when extract() output changes, so stale entries are ignored. */
  static readonly VERSION = EXTRACT_VERSION;

  constructor(path = ParseCache.defaultPath()) {
    this.db = new DatabaseSync(path);
    this.db.exec(`PRAGMA busy_timeout = 60000; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;
      CREATE TABLE IF NOT EXISTS parses (
        hash TEXT NOT NULL, lang TEXT NOT NULL, version INTEGER NOT NULL,
        data TEXT NOT NULL, used_at INTEGER NOT NULL,
        PRIMARY KEY (hash, lang, version)
      );`);
    this.getStmt = this.db.prepare("SELECT data FROM parses WHERE hash = ? AND lang = ? AND version = ?");
    this.putStmt = this.db.prepare(
      "INSERT INTO parses (hash, lang, version, data, used_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT DO UPDATE SET data = excluded.data, used_at = excluded.used_at",
    );
    this.touchStmt = this.db.prepare("UPDATE parses SET used_at = ? WHERE hash = ? AND lang = ? AND version = ?");
  }

  static defaultPath(home = homeDir()): string {
    const dir = join(home, "code");
    if (!existsSync(dir)) mkdirSync(dir, { recursive: true });
    return join(dir, "parse-cache.db");
  }

  get(hash: string, lang: string): Extraction | undefined {
    const row = this.getStmt.get(hash, lang, ParseCache.VERSION) as { data: string } | undefined;
    if (!row) {
      this.misses++;
      return undefined;
    }
    this.hits++;
    this.touchStmt.run(Date.now(), hash, lang, ParseCache.VERSION);
    return JSON.parse(row.data) as Extraction;
  }

  put(hash: string, lang: string, extraction: Extraction): void {
    this.putStmt.run(hash, lang, ParseCache.VERSION, JSON.stringify(extraction), Date.now());
  }

  /** Store many results in one transaction (much faster than one by one). */
  putMany(items: { hash: string; lang: string; extraction: Extraction }[]): void {
    if (!items.length) return;
    this.db.exec("BEGIN IMMEDIATE");
    try {
      for (const it of items) this.put(it.hash, it.lang, it.extraction);
      this.db.exec("COMMIT");
    } catch (err) {
      this.db.exec("ROLLBACK");
      throw err;
    }
  }

  /** Drop entries not used for `days` days or from older versions. */
  prune(days = 30): number {
    const cutoff = Date.now() - days * 86_400_000;
    return Number(this.db.prepare("DELETE FROM parses WHERE used_at < ? OR version != ?").run(cutoff, ParseCache.VERSION).changes);
  }

  close(): void {
    this.db.close();
  }
}
