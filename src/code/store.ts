import { DatabaseSync, type SQLInputValue } from "node:sqlite";
import { basename, dirname, posix } from "node:path";
import type { Extraction, SymbolKind } from "./extract.js";
import { pathTerms, queryWords, searchTerms } from "./names.js";
import { migrateCode } from "./schema.js";

export interface FileRow {
  id: number;
  path: string;
  lang: string;
  hash: string;
  size: number;
  lines: number;
  is_test: number;
  indexed_at: number;
}

export interface SymbolRow {
  id: number;
  file_id: number;
  parent_id: number | null;
  name: string;
  qualname: string;
  kind: SymbolKind;
  exported: number;
  start_line: number;
  end_line: number;
  signature: string;
  doc: string;
}

export interface SymbolHit extends SymbolRow {
  path: string;
  is_test: number;
  score: number;
}

export interface EdgeRow {
  id: number;
  file_id: number;
  from_symbol_id: number | null;
  kind: string;
  target: string;
  module: string | null;
  line: number;
  target_file_id: number | null;
  target_symbol_id: number | null;
}

export interface WhereOptions {
  limit?: number;
  kinds?: SymbolKind[];
  includeTests?: boolean;
  /** Extra words to search for (from the glossary), weighted like the query. */
  expansions?: string[];
}

/** Names too common to resolve across files by name alone. */
const AMBIGUOUS = new Set([
  "get", "set", "map", "filter", "find", "push", "then", "catch", "on", "emit", "call", "apply", "bind",
  "toString", "parse", "stringify", "log", "error", "warn", "info", "debug", "run", "init", "start",
  "stop", "close", "open", "read", "write", "send", "update", "create", "delete", "remove", "add",
  "has", "keys", "values", "entries", "forEach", "reduce", "slice", "join", "split", "includes",
  "resolve", "reject", "next", "default", "constructor", "render", "use", "handle", "execute", "load",
]);

const RESOLVE_EXTS = [".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"];

/** The code index of one working tree. */
export class CodeIndex {
  readonly db: DatabaseSync;

  constructor(path: string) {
    this.db = new DatabaseSync(path);
    this.db.exec("PRAGMA busy_timeout = 60000; PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL;");
    migrateCode(this.db);
  }

  close(): void {
    this.db.close();
  }

  getMeta(key: string): string | undefined {
    return (this.db.prepare("SELECT value FROM meta WHERE key = ?").get(key) as { value: string } | undefined)?.value;
  }

  setMeta(key: string, value: string): void {
    this.db.prepare("INSERT INTO meta (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value").run(key, value);
  }

  fileHashes(): Map<string, string> {
    const rows = this.db.prepare("SELECT path, hash FROM files").all() as unknown as { path: string; hash: string }[];
    return new Map(rows.map((r) => [r.path, r.hash]));
  }

  getFile(path: string): FileRow | undefined {
    return this.db.prepare("SELECT * FROM files WHERE path = ?").get(path) as FileRow | undefined;
  }

  fileById(id: number): FileRow | undefined {
    return this.db.prepare("SELECT * FROM files WHERE id = ?").get(id) as FileRow | undefined;
  }

  removeFile(path: string): void {
    const file = this.getFile(path);
    if (!file) return;
    this.db.prepare("DELETE FROM symbols_fts WHERE rowid IN (SELECT id FROM symbols WHERE file_id = ?)").run(file.id);
    this.db.prepare("UPDATE edges SET target_file_id = NULL, target_symbol_id = NULL WHERE target_file_id = ?").run(file.id);
    this.db.prepare("DELETE FROM files WHERE id = ?").run(file.id);
  }

  /** Replace everything known about one file. Call inside a transaction for speed. */
  putFile(
    info: { path: string; lang: string; hash: string; size: number; lines: number; isTest: boolean },
    extraction: Extraction,
    now = Date.now(),
  ): number {
    this.removeFile(info.path);
    const fileId = Number(
      this.db
        .prepare("INSERT INTO files (path, lang, hash, size, lines, is_test, indexed_at) VALUES (?, ?, ?, ?, ?, ?, ?)")
        .run(info.path, info.lang, info.hash, info.size, info.lines, info.isTest ? 1 : 0, now).lastInsertRowid,
    );
    const insSym = this.db.prepare(
      `INSERT INTO symbols (file_id, parent_id, name, qualname, kind, exported, start_line, end_line, signature, doc)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
    );
    const insFts = this.db.prepare("INSERT INTO symbols_fts (rowid, terms, path, doc) VALUES (?, ?, ?, ?)");
    const pTerms = pathTerms(info.path);

    // One "file" symbol so files themselves can be found by name.
    const fileName = basename(info.path).replace(/\.[^.]+$/, "");
    const fileSym = Number(
      insSym.run(fileId, null, basename(info.path), info.path, "file", 0, 1, Math.max(1, info.lines), info.path, "").lastInsertRowid,
    );
    insFts.run(fileSym, searchTerms(fileName), pTerms, "");

    const ids: number[] = [];
    for (const s of extraction.symbols) {
      const parent = s.parent != null ? (ids[s.parent] ?? null) : null;
      const id = Number(
        insSym.run(fileId, parent, s.name, s.qualname, s.kind, s.exported ? 1 : 0, s.start, s.end, s.signature, s.doc)
          .lastInsertRowid,
      );
      ids.push(id);
      insFts.run(id, searchTerms(s.name, s.qualname), pTerms, s.doc);
    }
    const insEdge = this.db.prepare(
      "INSERT INTO edges (file_id, from_symbol_id, kind, target, module, line) VALUES (?, ?, ?, ?, ?, ?)",
    );
    for (const e of extraction.edges) {
      insEdge.run(fileId, e.from != null ? (ids[e.from] ?? null) : null, e.kind, e.target, e.module, e.line);
    }
    return fileId;
  }

  /**
   * Link edges to the files and symbols they point at: imports by module
   * path, calls by name (same file, then imported files, then a unique
   * definition anywhere). Cheap enough to run after every index pass.
   */
  async resolve(aliases: Record<string, string[]> = {}): Promise<{ resolved: number; total: number }> {
    let lastYield = Date.now();
    // big repos have 100k+ edges: let the worker answer hooks now and then
    const maybeYield = async () => {
      if (Date.now() - lastYield < 30) return;
      await new Promise((r) => setImmediate(r));
      lastYield = Date.now();
    };
    const files = this.db.prepare("SELECT id, path FROM files").all() as unknown as { id: number; path: string }[];
    const byPath = new Map(files.map((f) => [f.path, f.id]));
    const pathOf = new Map(files.map((f) => [f.id, f.path]));

    const syms = this.db
      .prepare("SELECT s.id, s.file_id, s.name, s.kind, s.exported, f.is_test FROM symbols s JOIN files f ON f.id = s.file_id WHERE s.kind NOT IN ('file','test','route')")
      .all() as unknown as { id: number; file_id: number; name: string; kind: string; exported: number; is_test: number }[];
    const byName = new Map<string, typeof syms>();
    for (const s of syms) {
      const list = byName.get(s.name) ?? [];
      list.push(s);
      byName.set(s.name, list);
    }

    const resolveModule = (fromPath: string, spec: string): number | null => {
      const bases: string[] = [];
      if (spec.startsWith(".")) bases.push(posix.normalize(posix.join(dirname(fromPath), spec)));
      else if (spec.startsWith("/")) bases.push(spec.slice(1));
      else {
        for (const [prefix, targets] of Object.entries(aliases)) {
          const p = prefix.replace(/\*$/, "");
          if (spec.startsWith(p)) for (const t of targets) bases.push(posix.normalize(t.replace(/\*$/, "") + spec.slice(p.length)));
        }
      }
      for (const base of bases) {
        const stripped = base.replace(/\.(m|c)?js$/, "");
        const candidates = [base, ...RESOLVE_EXTS.map((e) => stripped + e), ...RESOLVE_EXTS.map((e) => `${stripped}/index${e}`)];
        for (const c of candidates) {
          const id = byPath.get(c.replace(/^\.\//, ""));
          if (id != null) return id;
        }
      }
      return null;
    };

    const edges = this.db.prepare("SELECT id, file_id, kind, target, module FROM edges WHERE kind NOT IN ('emit','listen')").all() as unknown as {
      id: number; file_id: number; kind: string; target: string; module: string | null;
    }[];

    // imports first: they decide which files a name may come from
    const importsOf = new Map<number, Set<number>>();
    const update = this.db.prepare("UPDATE edges SET target_file_id = ?, target_symbol_id = ? WHERE id = ?");
    let resolved = 0;
    this.db.exec("BEGIN IMMEDIATE");
    try {
      for (const e of edges) {
        await maybeYield();
        if (e.kind !== "import" || !e.module) continue;
        const fileId = resolveModule(pathOf.get(e.file_id)!, e.module);
        let symId: number | null = null;
        if (fileId != null) {
          let set = importsOf.get(e.file_id);
          if (!set) importsOf.set(e.file_id, (set = new Set()));
          set.add(fileId);
          if (e.target !== "*" && e.target !== "default") {
            symId = byName.get(e.target)?.find((s) => s.file_id === fileId)?.id ?? null;
          }
          resolved++;
        }
        update.run(fileId, symId, e.id);
      }
      for (const e of edges) {
        await maybeYield();
        if (e.kind === "import") continue;
        const name = e.target.includes(".") ? e.target.split(".").pop()! : e.target;
        const candidates = byName.get(name);
        let hit: (typeof syms)[number] | undefined;
        if (candidates?.length) {
          hit =
            candidates.find((s) => s.file_id === e.file_id) ??
            candidates.find((s) => importsOf.get(e.file_id)?.has(s.file_id));
          if (!hit && !AMBIGUOUS.has(name) && name.length >= 3) {
            const nonTest = candidates.filter((s) => !s.is_test);
            if (nonTest.length === 1) hit = nonTest[0];
          }
        }
        if (hit) resolved++;
        update.run(hit?.file_id ?? null, hit?.id ?? null, e.id);
      }
      this.db.exec("COMMIT");
    } catch (err) {
      this.db.exec("ROLLBACK");
      throw err;
    }
    return { resolved, total: edges.length };
  }

  // ---- queries --------------------------------------------------------------

  /**
   * Find where something lives. Words are matched against symbol names
   * (split into words), file paths and doc comments; results that match more
   * of the words, are exported and are not tests rank first.
   */
  whereIs(query: string, opts: WhereOptions = {}): SymbolHit[] {
    const limit = opts.limit ?? 20;
    const words = queryWords(query);
    const extra = (opts.expansions ?? []).flatMap((e) => queryWords(e));
    const all = [...new Set([...words, ...extra])].filter((w) => w.length > 1 || /\d/.test(w));
    if (all.length === 0) return [];
    const match = all.map((w) => `"${w.replaceAll('"', "")}"*`).join(" OR ");
    const kindFilter = opts.kinds?.length ? `AND s.kind IN (${opts.kinds.map(() => "?").join(",")})` : "";
    const testFilter = opts.includeTests ? "" : "AND f.is_test = 0";
    const rows = this.db
      .prepare(
        `SELECT s.*, f.path AS path, f.is_test AS is_test, bm25(symbols_fts, 8.0, 2.0, 1.0) AS rank, symbols_fts.terms AS terms, symbols_fts.path AS pterms
         FROM symbols_fts JOIN symbols s ON s.id = symbols_fts.rowid JOIN files f ON f.id = s.file_id
         WHERE symbols_fts MATCH ? ${kindFilter} ${testFilter}
         ORDER BY rank LIMIT ?`,
      )
      .all(match, ...(opts.kinds ?? []), limit * 8) as unknown as (SymbolHit & { rank: number; terms: string; pterms: string })[];

    const expansionGroups = (opts.expansions ?? []).map((e) => queryWords(e)).filter((g) => g.length);
    const has = (hay: string, w: string) => hay.split(" ").some((t) => t.startsWith(w));
    const unionWords = [...new Set(expansionGroups.flat())];
    const cover = (hay: string, g: string[]) => (g.length ? g.filter((w) => has(hay, w)).length / g.length : 0);
    const scored = rows.map((r) => {
      const hay = `${r.terms} ${r.pterms}`;
      // The query's own words count most. Expansions count a little less: covering all
      // of them together ("tạo"→create + "phiếu thu"→receipt) beats covering one.
      const single = Math.max(0, ...expansionGroups.map((g) => cover(hay, g)));
      const coverage = Math.max(cover(hay, words), 0.8 * Math.max(cover(hay, unionWords), 0.75 * single));
      const nameHit =
        words.length && words.every((w) => has(r.terms, w)) ? 1 : 0.6 * cover(r.terms, unionWords);
      const kindBoost = r.kind === "file" ? 0.1 : r.kind === "class" || r.kind === "component" || r.kind === "route" ? 0.4 : 0.2;
      const score = coverage * 3 + nameHit * 2 + (r.exported ? 0.5 : 0) + kindBoost - r.rank * 0.05;
      return { ...r, score };
    });
    scored.sort((a, b) => b.score - a.score);
    return scored.slice(0, limit).map(({ terms: _t, pterms: _p, rank: _r, ...rest }) => rest as SymbolHit);
  }

  symbol(id: number): (SymbolRow & { path: string }) | undefined {
    return this.db
      .prepare("SELECT s.*, f.path AS path FROM symbols s JOIN files f ON f.id = s.file_id WHERE s.id = ?")
      .get(id) as (SymbolRow & { path: string }) | undefined;
  }

  /** Symbols with this exact name (or qualified name). */
  symbolsNamed(name: string): (SymbolRow & { path: string })[] {
    return this.db
      .prepare(
        "SELECT s.*, f.path AS path FROM symbols s JOIN files f ON f.id = s.file_id WHERE (s.name = ? OR s.qualname = ?) AND s.kind != 'file' ORDER BY f.is_test, s.exported DESC",
      )
      .all(name, name) as unknown as (SymbolRow & { path: string })[];
  }

  symbolsInFile(fileId: number): SymbolRow[] {
    return this.db.prepare("SELECT * FROM symbols WHERE file_id = ? AND kind != 'file' ORDER BY start_line").all(fileId) as unknown as SymbolRow[];
  }

  /** The innermost symbol of a file that contains a line. */
  symbolAt(fileId: number, lineNo: number): SymbolRow | undefined {
    return this.db
      .prepare(
        "SELECT * FROM symbols WHERE file_id = ? AND kind NOT IN ('file','test') AND start_line <= ? AND end_line >= ? ORDER BY (end_line - start_line) LIMIT 1",
      )
      .get(fileId, lineNo, lineNo) as SymbolRow | undefined;
  }

  edgesFrom(symbolId: number): EdgeRow[] {
    return this.db.prepare("SELECT * FROM edges WHERE from_symbol_id = ? ORDER BY line").all(symbolId) as unknown as EdgeRow[];
  }

  stats(): Record<string, number> {
    const n = (sql: string, ...a: SQLInputValue[]) => (this.db.prepare(sql).get(...a) as { n: number }).n;
    return {
      files: n("SELECT COUNT(*) AS n FROM files"),
      symbols: n("SELECT COUNT(*) AS n FROM symbols WHERE kind != 'file'"),
      edges: n("SELECT COUNT(*) AS n FROM edges"),
      resolvedEdges: n("SELECT COUNT(*) AS n FROM edges WHERE target_file_id IS NOT NULL"),
      routes: n("SELECT COUNT(*) AS n FROM symbols WHERE kind = 'route'"),
      tests: n("SELECT COUNT(*) AS n FROM symbols WHERE kind = 'test'"),
      events: n("SELECT COUNT(DISTINCT target) AS n FROM edges WHERE kind IN ('emit','listen')"),
    };
  }
}
