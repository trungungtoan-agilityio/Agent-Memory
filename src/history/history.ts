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
  repo_id: string;
  details: ItemDetails;
  files: string[];
  branch: string | null;
  commits: string[];
  created_at: number;
  updated_at: number;
}

export interface ItemEvent {
  id: number;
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
  };
}

export function validStatus(kind: ItemKind, status: string): string {
  return STATUSES[kind].includes(status) ? status : STATUSES[kind][0]!;
}

export class History {
  constructor(private readonly db: DatabaseSync) {}

  private event(itemId: number, status: string | null, note: string, where: Where, now: number): void {
    this.db
      .prepare("INSERT INTO item_events (item_id, at, status, note, session_id, branch, commit_sha) VALUES (?, ?, ?, ?, ?, ?, ?)")
      .run(itemId, now, status, note, where.sessionId ?? null, where.branch ?? null, where.commit ?? null);
  }

  create(repoId: string, d: ItemDraft, where: Where = {}, now = Date.now()): number {
    const status = validStatus(d.kind, d.status);
    const commits = where.commit ? [where.commit] : [];
    const id = Number(
      this.db
        .prepare(
          `INSERT INTO items (repo_id, kind, title, status, feature, summary, details, files, branch, commits, created_at, updated_at)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
        )
        .run(repoId, d.kind, d.title, status, d.feature, d.summary, JSON.stringify(d.details), JSON.stringify(d.files), where.branch ?? null, JSON.stringify(commits), now, now)
        .lastInsertRowid,
    );
    this.event(id, status, d.summary || "created", where, now);
    return id;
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
      .prepare("UPDATE items SET status = ?, files = ?, commits = ?, feature = COALESCE(feature, ?), branch = COALESCE(branch, ?), updated_at = ? WHERE id = ?")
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
          `SELECT * FROM items WHERE repo_id = ? AND (status NOT IN (${done}) OR (kind = 'decision' AND status = 'accepted'))
           ORDER BY updated_at DESC LIMIT ?`,
        )
        .all(repoId, ...DONE, limit) as Row[]
    ).map(toItem);
  }

  list(o: { repoId: string; kind?: ItemKind; status?: string; feature?: string; query?: string; limit?: number }): Item[] {
    const where = ["i.repo_id = ?"];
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
  addCommits(repoId: string, commits: CommitInfo[], now = Date.now()): { added: number; merged: number } {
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
          .prepare("SELECT * FROM items WHERE repo_id = ? AND branch = ? AND status IN ('in_progress','in_review','open','fixing')")
          .all(repoId, c.mergedBranch) as Row[]
      ).map(toItem);
      for (const it of items) {
        const status = it.kind === "feature" ? "merged" : it.kind === "bug" ? "fixed" : it.status;
        this.update(it.id, { status, note: `merged: ${c.subject}${c.pr ? ` (#${c.pr})` : ""}` }, { commit: c.sha }, now);
        merged++;
      }
    }
    return { added, merged };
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
