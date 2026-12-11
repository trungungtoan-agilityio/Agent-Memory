import { indexRepo, openIndex, repoRoot, type IndexReport } from "./indexer.js";
import type { SymbolKind } from "./extract.js";
import type { CodeIndex, SymbolHit, SymbolRow } from "./store.js";

export interface SymbolInfo {
  symbol: SymbolRow & { path: string };
  members: SymbolRow[];
  uses: { kind: string; target: string; path: string | null; line: number }[];
  usedBy: { kind: string; from: string; path: string; line: number }[];
}

/**
 * The code index of one working tree, kept fresh on demand. Used by the CLI,
 * the MCP server and (later) the worker.
 */
export class CodeService {
  readonly root: string;
  readonly index: CodeIndex;
  private lastRefresh = 0;
  private refreshing: Promise<IndexReport> | null = null;

  constructor(cwd: string, home?: string) {
    this.root = repoRoot(cwd);
    this.index = openIndex(this.root, home);
  }

  /** Re-index when the last pass is older than `maxAgeMs` (only changed files are parsed). */
  async ensureFresh(maxAgeMs = 30_000): Promise<IndexReport | null> {
    if (Date.now() - this.lastRefresh < maxAgeMs) return null;
    return this.refresh();
  }

  refresh(onProgress?: (done: number, total: number) => void): Promise<IndexReport> {
    this.refreshing ??= indexRepo(this.root, this.index, onProgress).finally(() => {
      this.lastRefresh = Date.now();
      this.refreshing = null;
    });
    return this.refreshing;
  }

  whereIs(query: string, opts: { limit?: number; kinds?: SymbolKind[]; includeTests?: boolean; expansions?: string[] } = {}): SymbolHit[] {
    return this.index.whereIs(query, opts);
  }

  /** Definition, members, what it uses and what uses it (direct only). */
  info(nameOrId: string | number, limit = 30): SymbolInfo[] {
    const defs =
      typeof nameOrId === "number"
        ? [this.index.symbol(nameOrId)].filter((s): s is NonNullable<typeof s> => !!s)
        : this.index.symbolsNamed(nameOrId);
    return defs.slice(0, 5).map((symbol) => {
      const members = this.index.db
        .prepare("SELECT * FROM symbols WHERE parent_id = ? ORDER BY start_line LIMIT ?")
        .all(symbol.id, limit) as unknown as SymbolRow[];
      const uses = (
        this.index.db
          .prepare(
            `SELECT e.kind, e.target, f.path AS path, e.line FROM edges e LEFT JOIN files f ON f.id = e.target_file_id
             WHERE e.from_symbol_id = ? AND e.kind != 'import' ORDER BY e.line LIMIT ?`,
          )
          .all(symbol.id, limit) as unknown as { kind: string; target: string; path: string | null; line: number }[]
      );
      const usedBy = this.index.db
        .prepare(
          `SELECT e.kind, COALESCE(s.qualname, '(file)') AS "from", f.path AS path, e.line
           FROM edges e JOIN files f ON f.id = e.file_id LEFT JOIN symbols s ON s.id = e.from_symbol_id
           WHERE e.target_symbol_id = ? ORDER BY f.is_test, f.path, e.line LIMIT ?`,
        )
        .all(symbol.id, limit) as unknown as { kind: string; from: string; path: string; line: number }[];
      return { symbol, members, uses, usedBy };
    });
  }

  close(): void {
    this.index.close();
  }
}

// ---- text formatting shared by CLI and MCP ------------------------------------

export function formatHits(hits: SymbolHit[]): string {
  if (!hits.length) return "Nothing found.";
  return hits
    .map((h) => {
      const sig = h.kind === "file" ? "" : `  — ${h.signature}`;
      return `${h.path}:${h.start_line}  [${h.kind}${h.exported ? ", exported" : ""}] ${h.qualname}${sig}`;
    })
    .join("\n");
}

export function formatInfo(items: SymbolInfo[]): string {
  if (!items.length) return "No symbol with that name.";
  return items
    .map(({ symbol: s, members, uses, usedBy }) => {
      const out = [`## ${s.qualname} [${s.kind}] ${s.path}:${s.start_line}-${s.end_line}`, s.signature];
      if (s.doc) out.push(s.doc);
      if (members.length) out.push(`Members:\n${members.map((m) => `- ${m.name} [${m.kind}] :${m.start_line}`).join("\n")}`);
      if (uses.length) out.push(`Uses:\n${uses.map((u) => `- ${u.kind} ${u.target}${u.path ? ` (${u.path})` : ""} :${u.line}`).join("\n")}`);
      out.push(
        usedBy.length
          ? `Used by (${usedBy.length}${usedBy.length >= 30 ? "+" : ""}):\n${usedBy.map((u) => `- ${u.path}:${u.line} ${u.kind} from ${u.from}`).join("\n")}`
          : "Used by: nothing found in the index.",
      );
      return out.join("\n");
    })
    .join("\n\n");
}
