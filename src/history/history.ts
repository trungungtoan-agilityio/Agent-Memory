import { randomBytes } from "node:crypto";
import type { DatabaseSync, SQLInputValue } from "node:sqlite";
import { toFtsQuery } from "../db/store.js";

/**
 * Lasting history of a repository: features (from first work to merge),
 * decisions (what was chosen and why) and bugs (found → fixed), each with
 * its steps. Items are keyed by repository id (the origin URL), so they can
 * later be shared with a team.
 */

export const ITEM_KINDS = ["feature", "decision", "bug"] as const;
export type ItemKind = (typeof ITEM_KINDS)[number];

export const STATUSES: Record<ItemKind, readonly string[]> = {
  feature: ["in_progress", "in_review", "merged", "abandoned"],
  decision: ["accepted", "superseded"],
  bug: ["open", "fixing", "fixed", "wontfix"],
};
const DONE = new Set(["merged", "abandoned", "superseded", "fixed", "wontfix"]);

export interface ItemDetails {
  context?: string;
  decision?: string;
  reasons?: string;
  alternatives?: string;
  symptom?: string;
  cause?: string;
  fix?: string;
  test?: string;
}

export interface ItemDraft {
  kind: ItemKind;
  title: string;
  status: string;
  summary: string;
  feature: string | null;
  details: ItemDetails;
  files: string[];
}

export interface Item extends Omit<ItemDraft, "details" | "files"> {
  id: number;
  /** Stable id shared across machines (file name in .agentmem/). */
  uid: string;
  repo_id: string;
  details: ItemDetails;
  files: string[];
  branch: string | null;
  commits: string[];
  created_at: number;
  updated_at: number;
  /** +1 on every change; when shared copies differ, the higher version wins. */
  version: number;
  pinned: boolean;
  used_at: number | null;
  deleted_at: number | null;
}

export interface ItemEvent {
  id: number;
  uid: string;
  item_id: number;
  at: number;
  status: string | null;
  note: string;
  session_id: string | null;
  branch: string | null;
  commit_sha: string | null;
}

export interface Where {
  sessionId?: string | null;
  branch?: string | null;
  commit?: string | null;
}

export interface CommitInfo {
  sha: string;
  subject: string;
  author: string;
  at: number;
  mergedBranch: string | null;
  pr: number | null;
  files: string[];
}

type Row = Record<string, SQLInputValue>;
const json = <T>(v: unknown, d: T): T => {
  try {
    return JSON.parse(String(v ?? "")) as T;
  } catch {
    return d;
  }
};

function toItem(r: Row): Item {
  return {
    id: Number(r.id),
    uid: String(r.uid ?? ""),
    repo_id: String(r.repo_id),
    kind: String(r.kind) as ItemKind,
    title: String(r.title),
    status: String(r.status),
    feature: r.feature == null ? null : String(r.feature),
    summary: String(r.summary ?? ""),
    details: json<ItemDetails>(r.details, {}),
    files: json<string[]>(r.files, []),
    branch: r.branch == null ? null : String(r.branch),
    commits: json<string[]>(r.commits, []),
    created_at: Number(r.created_at),
    updated_at: Number(r.updated_at),
    version: Number(r.version ?? 1),
    pinned: Number(r.pinned ?? 0) === 1,
    used_at: r.used_at == null ? null : Number(r.used_at),
    deleted_at: r.deleted_at == null ? null : Number(r.deleted_at),
  };
}

/** Sortable unique id: time, then randomness. */
export function newUid(now = Date.now()): string {
  return `${now.toString(36).padStart(9, "0")}${randomBytes(5).toString("hex")}`;
}

export function validStatus(kind: ItemKind, status: string): string {
  return STATUSES[kind].includes(status) ? status : STATUSES[kind][0]!;
}

export class History {
  constructor(private readonly db: DatabaseSync) {}

  private event(itemId: number, status: string | null, note: string, where: Where, now: number, uid = newUid(now)): void {
    this.db
      .prepare("INSERT OR IGNORE INTO item_events (item_id, at, status, note, session_id, branch, commit_sha, uid) VALUES (?, ?, ?, ?, ?, ?, ?, ?)")
      .run(itemId, now, status, note, where.sessionId ?? null, where.branch ?? null, where.commit ?? null, uid);
  }

  create(repoId: string, d: ItemDraft, where: Where = {}, now = Date.now()): number {
    const status = validStatus(d.kind, d.status);
    const commits = where.commit ? [where.commit] : [];
    const id = Number(
      this.db
        .prepare(
          `INSERT INTO items (repo_id, kind, title, status, feature, summary, details, files, branch, commits, created_at, updated_at, uid)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
        )
        .run(repoId, d.kind, d.title, status, d.feature, d.summary, JSON.stringify(d.details), JSON.stringify(d.files), where.branch ?? null, JSON.stringify(commits), now, now, newUid(now))
        .lastInsertRowid,
    );
    this.event(id, status, d.summary || "created", where, now);
    return id;
  }

  byUid(uid: string): Item | undefined {
    const r = this.db.prepare("SELECT * FROM items WHERE uid = ?").get(uid) as Row | undefined;
    return r ? toItem(r) : undefined;
  }

  /**
   * Bring in an item shared by someone else. The higher version wins for the
   * item's fields (same version: the later update); steps are merged by their
   * ids. Returns true when anything changed.
   */
  importRecord(repoId: string, rec: ItemRecord): boolean {
    const kind = (ITEM_KINDS as readonly string[]).includes(rec.kind) ? rec.kind : null;
    if (!rec.uid || !kind || !rec.title) return false;
    const updated = Date.parse(rec.updated_at) || Date.now();
    const created = Date.parse(rec.created_at) || updated;
    let item = this.byUid(rec.uid);
    let changed = false;
    const version = Number(rec.version ?? 1);
    const deleted = rec.deleted_at ? Date.parse(rec.deleted_at) || null : null;
    const fields = [rec.title, validStatus(kind, rec.status), rec.feature ?? null, rec.summary ?? "", JSON.stringify(rec.details ?? {}), JSON.stringify(rec.files ?? []), rec.branch ?? null, JSON.stringify(rec.commits ?? []), version, deleted] as const;
    if (!item) {
      this.db
        .prepare(
          `INSERT INTO items (repo_id, kind, title, status, feature, summary, details, files, branch, commits, version, deleted_at, created_at, updated_at, uid)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
        )
        .run(repoId, kind, ...fields, created, updated, rec.uid);
      item = this.byUid(rec.uid)!;
      changed = true;
    } else if (version > item.version || (version === item.version && updated > item.updated_at)) {
      this.db
        .prepare(
          "UPDATE items SET title = ?, status = ?, feature = ?, summary = ?, details = ?, files = ?, branch = ?, commits = ?, version = ?, deleted_at = ?, updated_at = ? WHERE id = ?",
        )
        .run(...fields, updated, item.id);
      changed = true;
    }
    for (const s of rec.steps ?? []) {
      if (!s.uid) continue;
      const before = this.db.prepare("SELECT 1 FROM item_events WHERE uid = ?").get(s.uid);
      if (before) continue;
      this.event(item.id, s.status, s.note ?? "", { branch: s.branch, commit: s.commit }, Date.parse(s.at) || updated, s.uid);
      changed = true;
    }
    return changed;
  }

  get(id: number): Item | undefined {
    const r = this.db.prepare("SELECT * FROM items WHERE id = ?").get(id) as Row | undefined;
    return r ? toItem(r) : undefined;
  }

  /** Record a step: a status change and/or a note; merges files and commits. */
  update(id: number, u: { status?: string | null; note?: string; files?: string[]; feature?: string | null }, where: Where = {}, now = Date.now()): boolean {
    const item = this.get(id);
    if (!item) return false;
    const status = u.status ? validStatus(item.kind, u.status) : item.status;
    const files = [...new Set([...item.files, ...(u.files ?? [])])];
    const commits = where.commit && !item.commits.includes(where.commit) ? [...item.commits, where.commit] : item.commits;
    this.db
      .prepare(
        "UPDATE items SET status = ?, files = ?, commits = ?, feature = COALESCE(feature, ?), branch = COALESCE(branch, ?), updated_at = ?, version = version + 1 WHERE id = ?",
      )
      .run(status, JSON.stringify(files), JSON.stringify(commits), u.feature ?? null, where.branch ?? null, now, id);
    this.event(id, status !== item.status ? status : null, u.note ?? "", where, now);
    return true;
  }

  /** Items still in progress, plus recent decisions: what the compressor may update. */
  open(repoId: string, limit = 30): Item[] {
    const done = [...DONE].map(() => "?").join(",");
    return (
      this.db
        .prepare(
          `SELECT * FROM items WHERE repo_id = ? AND deleted_at IS NULL AND (status NOT IN (${done}) OR (kind = 'decision' AND status = 'accepted'))
           ORDER BY updated_at DESC LIMIT ?`,
        )
        .all(repoId, ...DONE, limit) as Row[]
    ).map(toItem);
  }

  /** Every item of a repository, forgotten ones included (for sharing). */
  all(repoId: string): Item[] {
    return (this.db.prepare("SELECT * FROM items WHERE repo_id = ? ORDER BY id").all(repoId) as Row[]).map(toItem);
  }

  pinned(repoId: string): Item[] {
    return (this.db.prepare("SELECT * FROM items WHERE repo_id = ? AND pinned = 1 AND deleted_at IS NULL ORDER BY updated_at DESC").all(repoId) as Row[]).map(toItem);
  }

  list(o: { repoId: string; kind?: ItemKind; status?: string; feature?: string; query?: string; limit?: number }): Item[] {
    const where = ["i.repo_id = ?", "i.deleted_at IS NULL"];
    const args: SQLInputValue[] = [o.repoId];
    const filter = (col: string, v: string | undefined) => {
      if (!v) return;
      where.push(`i.${col} = ?`);
      args.push(v);
    };
    filter("kind", o.kind);
    filter("status", o.status);
    filter("feature", o.feature);
    const match = o.query ? toFtsQuery(o.query) : "";
    const sql = match
      ? `SELECT i.* FROM items_fts f JOIN items i ON i.id = f.rowid WHERE items_fts MATCH ? AND ${where.join(" AND ")} ORDER BY bm25(items_fts) LIMIT ?`
      : `SELECT i.* FROM items i WHERE ${where.join(" AND ")} ORDER BY i.updated_at DESC LIMIT ?`;
    return (this.db.prepare(sql).all(...(match ? [match] : []), ...args, o.limit ?? 30) as Row[]).map(toItem);
  }

  steps(itemId: number): ItemEvent[] {
    return this.db.prepare("SELECT * FROM item_events WHERE item_id = ? ORDER BY at, id").all(itemId) as unknown as ItemEvent[];
  }

  // ---- git ---------------------------------------------------------------------

  lastCommitAt(repoId: string): number {
    return (this.db.prepare("SELECT COALESCE(MAX(at), 0) AS t FROM commits WHERE repo_id = ?").get(repoId) as { t: number }).t;
  }

  /**
   * Store new commits of the default branch. A merge or squash commit that
   * names a branch marks that branch's features merged and its bugs fixed.
   */
  addCommits(repoId: string, commits: CommitInfo[], now = Date.now()): { added: number; merged: number; changed: number[] } {
    const changed: number[] = [];
    const ins = this.db.prepare(
      "INSERT OR IGNORE INTO commits (repo_id, sha, subject, author, at, merged_branch, pr, files) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    );
    let added = 0;
    let merged = 0;
    for (const c of commits) {
      const res = ins.run(repoId, c.sha, c.subject, c.author, c.at, c.mergedBranch, c.pr, JSON.stringify(c.files));
      if (!res.changes) continue;
      added++;
      if (!c.mergedBranch) continue;
      const items = (
        this.db
          .prepare("SELECT * FROM items WHERE repo_id = ? AND branch = ? AND deleted_at IS NULL AND status IN ('in_progress','in_review','open','fixing')")
          .all(repoId, c.mergedBranch) as Row[]
      ).map(toItem);
      for (const it of items) {
        const status = it.kind === "feature" ? "merged" : it.kind === "bug" ? "fixed" : it.status;
        this.update(it.id, { status, note: `merged: ${c.subject}${c.pr ? ` (#${c.pr})` : ""}` }, { commit: c.sha }, now);
        merged++;
        changed.push(it.id);
      }
    }
    return { added, merged, changed };
  }

  commitsTouching(repoId: string, files: string[], limit = 10): { sha: string; subject: string; at: number; pr: number | null }[] {
    if (!files.length) return [];
    const rows = this.db
      .prepare("SELECT sha, subject, at, pr, files FROM commits WHERE repo_id = ? ORDER BY at DESC LIMIT 2000")
      .all(repoId) as unknown as { sha: string; subject: string; at: number; pr: number | null; files: string }[];
    const set = new Set(files);
    return rows.filter((r) => json<string[]>(r.files, []).some((f) => set.has(f))).slice(0, limit).map(({ files: _f, ...r }) => r);
  }
}

// ---- sharing as files ------------------------------------------------------------

/** An item and its steps as stored in .agentmem/ (no local ids). */
export interface ItemRecord {
  uid: string;
  kind: ItemKind;
  title: string;
  status: string;
  feature: string | null;
  summary: string;
  details: ItemDetails;
  files: string[];
  branch: string | null;
  commits: string[];
  created_at: string;
  updated_at: string;
  /** Absent in files written before versions existed: counts as 1. */
  version?: number;
  deleted_at?: string | null;
  steps: StepRecord[];
}

export interface StepRecord {
  uid: string;
  at: string;
  status: string | null;
  note: string;
  branch: string | null;
  commit: string | null;
}

export function toRecord(history: History, item: Item): ItemRecord {
  return {
    uid: item.uid,
    kind: item.kind,
    title: item.title,
    status: item.status,
    feature: item.feature,
    summary: item.summary,
    details: item.details,
    files: item.files,
    branch: item.branch,
    commits: item.commits,
    version: item.version,
    deleted_at: item.deleted_at ? new Date(item.deleted_at).toISOString() : null,
    created_at: new Date(item.created_at).toISOString(),
    updated_at: new Date(item.updated_at).toISOString(),
    steps: history.steps(item.id).map((s) => ({
      uid: s.uid,
      at: new Date(s.at).toISOString(),
      status: s.status,
      note: s.note,
      branch: s.branch,
      commit: s.commit_sha,
    })),
  };
}

// ---- text ----------------------------------------------------------------------

const day = (ms: number) => new Date(ms).toISOString().slice(0, 10);

function detailLines(it: Item): string[] {
  const d = it.details;
  const pairs: [string, string | undefined][] =
    it.kind === "decision"
      ? [["Context", d.context], ["Decision", d.decision], ["Why", d.reasons], ["Alternatives", d.alternatives]]
      : it.kind === "bug"
        ? [["Symptom", d.symptom], ["Cause", d.cause], ["Fix", d.fix], ["Test", d.test]]
        : [["Context", d.context]];
  return pairs.filter(([, v]) => v && v.trim()).map(([k, v]) => `${k}: ${v}`);
}

export function formatItems(items: Item[], history?: History, withSteps = false): string {
  if (!items.length) return "No history yet.";
  return items
    .map((it) => {
      const head = `## #${it.id} [${it.kind}, ${it.status}] ${it.title}`;
      const meta = [it.feature && `feature ${it.feature}`, it.branch && `branch ${it.branch}`, it.commits.length && `commits ${it.commits.map((c) => c.slice(0, 7)).join(", ")}`, `updated ${day(it.updated_at)}`]
        .filter(Boolean)
        .join(" · ");
      const out = [head, meta];
      if (it.summary) out.push(it.summary);
      out.push(...detailLines(it));
      if (it.files.length) out.push(`Files: ${it.files.slice(0, 10).join(", ")}`);
      if (withSteps && history) {
        const steps = history.steps(it.id);
        if (steps.length) out.push(`Steps:\n${steps.map((s) => `- ${day(s.at)}${s.status ? ` → ${s.status}` : ""} ${s.note}${s.commit_sha ? ` (${s.commit_sha.slice(0, 7)})` : ""}`).join("\n")}`);
      }
      return out.join("\n");
    })
    .join("\n\n");
}

/** Markdown documents for a repository (to commit for the team, later). */
export function exportMarkdown(history: History, repoId: string): Record<"FEATURES.md" | "DECISIONS.md" | "BUGS.md", string> {
  const doc = (kind: ItemKind, title: string) => {
    const items = history.list({ repoId, kind, limit: 10_000 });
    return `# ${title}\n\n_Generated by agent-memory from ${repoId}. Do not edit by hand._\n\n${formatItems(items, history, true).replace(/^## /gm, "### ")}\n`;
  };
  return { "FEATURES.md": doc("feature", "Features"), "DECISIONS.md": doc("decision", "Decisions"), "BUGS.md": doc("bug", "Bugs") };
}
