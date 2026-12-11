import type { SymbolKind } from "./extract.js";
import { FEATURES_VERSION, rebuildFeatures } from "./features.js";
import { TeamFiles } from "../history/team.js";
import { Glossary, type GlossaryEntry } from "./glossary.js";
import type { ParseCache } from "./cache.js";
import { indexPath, indexRepo, repoKey, repoRoot, type IndexReport } from "./indexer.js";
import type { FeatureSketch, Labeler } from "./labeler.js";
import { foldAccents, queryWords, splitIdentifier } from "./names.js";

/** Vietnamese words typed without accents that never name code. */
const VI_FILLER = new Set(
  "va voi cua cho cac nhung duoc moi nay do khi de trong ra len vao lai thi la co khong mot hai nao gi dang da se".split(" "),
);
import { CodeIndex, type SymbolHit, type SymbolRow } from "./store.js";

export interface FeatureRow {
  id: number;
  key: string;
  name: string;
  aliases: string[];
  summary: string;
  labeled_at: number | null;
  files: number;
}

export interface FeatureDetail {
  feature: FeatureRow;
  files: string[];
  tests: string[];
  entries: { qualname: string; kind: string; path: string; start_line: number }[];
  events: { kind: string; target: string }[];
}

function parseList(v: string): string[] {
  try {
    const x: unknown = JSON.parse(v);
    return Array.isArray(x) ? x.map(String) : [];
  } catch {
    return [];
  }
}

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
  /** Set by a file watcher: the next ensureFresh re-indexes regardless of age. */
  dirty = false;
  /** Last time a session asked for this working tree. */
  lastUsed = Date.now();

  readonly glossary: Glossary;
  /** Same for every worktree of one repository. */
  readonly repo: string;
  private readonly cache?: ParseCache;

  private readonly maxFiles?: number;

  constructor(cwd: string, home?: string, opts: { cache?: ParseCache; maxFiles?: number } = {}) {
    this.maxFiles = opts.maxFiles;
    this.root = repoRoot(cwd);
    this.repo = repoKey(this.root);
    this.cache = opts.cache;
    const path = indexPath(this.root, home);
    this.index = new CodeIndex(path);
    this.glossary = new Glossary(Glossary.locate(this.root, path));
  }

  /** True once the working tree has been indexed at least once. */
  isIndexed(): boolean {
    return this.index.getMeta("indexed_at") !== undefined;
  }

  /** Re-index when the last pass is older than `maxAgeMs` (only changed files are parsed). */
  async ensureFresh(maxAgeMs = 30_000): Promise<IndexReport | null> {
    if (Date.now() - this.lastRefresh < maxAgeMs && !this.dirty) return null;
    this.dirty = false;
    return this.refresh();
  }

  refresh(onProgress?: (done: number, total: number) => void): Promise<IndexReport> {
    this.refreshing ??= indexRepo(this.root, this.index, onProgress, this.cache, this.maxFiles)
      .then((report) => {
        const stale = this.index.getMeta("features_version") !== FEATURES_VERSION;
        const team = new TeamFiles(this.root);
        const labels = team.enabled() ? team.readFeatures() : {};
        const labelsChanged = JSON.stringify(labels) !== (this.index.getMeta("team_labels") ?? "{}");
        if (report.parsed || report.removed || stale || labelsChanged) {
          rebuildFeatures(this.index, labels);
          this.index.setMeta("team_labels", JSON.stringify(labels));
        }
        this.glossary.reload();
        return report;
      })
      .finally(() => {
        this.lastRefresh = Date.now();
        this.refreshing = null;
      });
    return this.refreshing;
  }

  /**
   * Translate a request into code words. Phrases found in the glossary or in
   * feature aliases become terms (with their alternatives); the remaining
   * words are kept when they could be code words (English, identifiers) and
   * dropped when they are Vietnamese (accented, or common filler words).
   */
  expand(query: string): { terms: string[][][]; features: FeatureRow[]; glossary: GlossaryEntry[] } {
    const fold = (t: string) => foldAccents(t).replace(/[^\p{L}\p{N}]+/gu, " ").trim();
    const original = query.split(/[^\p{L}\p{N}_]+/u).filter(Boolean);
    const tokens = original.map((t) => fold(t));
    type Phrase = { words: string[]; alts: string[][]; entry?: GlossaryEntry; feature?: FeatureRow };
    const phrases: Phrase[] = [];
    for (const e of this.glossary.all()) {
      phrases.push({ words: fold(e.term).split(" "), alts: e.code.map((c) => queryWords(c)), entry: e });
    }
    const features = this.features();
    for (const f of features) {
      for (const a of f.aliases) {
        const words = fold(a).split(" ").filter(Boolean);
        if (words.join("").length > 1) phrases.push({ words, alts: [f.key.split("-")], feature: f });
      }
    }
    phrases.sort((x, y) => y.words.length - x.words.length); // longest phrase first

    const terms: string[][][] = [];
    const usedGlossary: GlossaryEntry[] = [];
    const usedFeatures = new Map<number, FeatureRow>();
    for (let i = 0; i < tokens.length; ) {
      const hit = phrases.find((p) => p.words.every((w, k) => tokens[i + k] === w));
      if (hit) {
        // the same phrase may be in the glossary and an alias: one term, all alternatives
        const same = phrases.filter((p) => p.words.join(" ") === hit.words.join(" "));
        terms.push(same.flatMap((p) => p.alts));
        for (const p of same) {
          if (p.entry) usedGlossary.push(p.entry);
          if (p.feature) usedFeatures.set(p.feature.id, p.feature);
        }
        i += hit.words.length;
        continue;
      }
      const raw = original[i]!;
      const vietnamese = /[^\p{ASCII}]/u.test(raw) || VI_FILLER.has(tokens[i]!);
      if (!vietnamese) {
        const words = splitIdentifier(raw);
        if (words.length) terms.push([words]);
      }
      i++;
    }
    return { terms, features: [...usedFeatures.values()], glossary: usedGlossary };
  }

  /**
   * Find code by words. Vietnamese or product words are translated through
   * the glossary and feature aliases; hits inside a matching feature rank higher.
   */
  whereIs(query: string, opts: { limit?: number; kinds?: SymbolKind[]; includeTests?: boolean } = {}): SymbolHit[] {
    const { terms, features } = this.expand(query);
    const limit = opts.limit ?? 20;
    if (!terms.length) return [];
    const hits = this.index.whereIs(query, { ...opts, limit: limit * 2, terms });
    if (features.length) {
      const inFeature = new Set(
        (
          this.index.db
            .prepare(`SELECT file_id FROM feature_files WHERE feature_id IN (${features.map(() => "?").join(",")})`)
            .all(...features.map((f) => f.id)) as { file_id: number }[]
        ).map((r) => r.file_id),
      );
      for (const h of hits) if (inFeature.has(h.file_id)) h.score += 1.5;
      hits.sort((a, b) => b.score - a.score);
    }
    return hits.slice(0, limit);
  }

  // ---- features ---------------------------------------------------------------

  features(): FeatureRow[] {
    return (
      this.index.db
        .prepare(
          `SELECT f.*, COUNT(ff.file_id) AS files FROM features f LEFT JOIN feature_files ff ON ff.feature_id = f.id
           GROUP BY f.id ORDER BY files DESC, f.key`,
        )
        .all() as unknown as (Omit<FeatureRow, "aliases"> & { aliases: string })[]
    ).map((r) => ({ ...r, aliases: parseList(r.aliases) }));
  }

  /** The feature most of these repository-relative files belong to. */
  featureOf(files: string[]): string | null {
    if (!files.length) return null;
    const count = new Map<string, number>();
    const q = this.index.db.prepare(
      "SELECT f.key FROM feature_files ff JOIN features f ON f.id = ff.feature_id JOIN files fi ON fi.id = ff.file_id WHERE fi.path = ?",
    );
    for (const p of files) {
      const rel = p.startsWith(this.root + "/") ? p.slice(this.root.length + 1) : p.replace(/^\.\//, "");
      const row = q.get(rel) as { key: string } | undefined;
      if (row) count.set(row.key, (count.get(row.key) ?? 0) + 1);
    }
    return [...count.entries()].sort((a, b) => b[1] - a[1])[0]?.[0] ?? null;
  }

  /** What a feature is made of: files, entry points, tests, events. */
  featureDetail(featureId: number, limit = 15): FeatureDetail | undefined {
    const f = this.features().find((x) => x.id === featureId);
    if (!f) return undefined;
    const db = this.index.db;
    const files = db
      .prepare(
        `SELECT fi.path, fi.is_test, (SELECT COUNT(*) FROM edges e WHERE e.target_file_id = fi.id AND e.file_id != fi.id) AS inbound
         FROM feature_files ff JOIN files fi ON fi.id = ff.file_id WHERE ff.feature_id = ? ORDER BY fi.is_test, inbound DESC, fi.path`,
      )
      .all(featureId) as unknown as { path: string; is_test: number; inbound: number }[];
    const entries = db
      .prepare(
        `SELECT s.qualname, s.kind, fi.path, s.start_line FROM symbols s JOIN files fi ON fi.id = s.file_id
         JOIN feature_files ff ON ff.file_id = fi.id
         WHERE ff.feature_id = ? AND fi.is_test = 0 AND (s.kind IN ('route','component','class') OR (s.exported = 1 AND s.kind = 'function'))
         ORDER BY CASE s.kind WHEN 'route' THEN 0 WHEN 'class' THEN 1 WHEN 'component' THEN 2 ELSE 3 END, fi.path, s.start_line LIMIT ?`,
      )
      .all(featureId, limit * 2) as unknown as { qualname: string; kind: string; path: string; start_line: number }[];
    const events = db
      .prepare(
        `SELECT DISTINCT e.kind, e.target FROM edges e JOIN feature_files ff ON ff.file_id = e.file_id
         WHERE ff.feature_id = ? AND e.kind IN ('emit','listen') ORDER BY e.target`,
      )
      .all(featureId) as unknown as { kind: string; target: string }[];
    return {
      feature: f,
      files: files.filter((x) => !x.is_test).slice(0, limit).map((x) => x.path),
      tests: files.filter((x) => x.is_test).slice(0, limit).map((x) => x.path),
      entries,
      events,
    };
  }

  /** Features that match the words, best first: by name/alias, glossary, then code hits. */
  findFeature(query: string, limit = 3): FeatureDetail[] {
    const { features: named } = this.expand(query);
    const scores = new Map<number, number>();
    for (const f of named) scores.set(f.id, (scores.get(f.id) ?? 0) + 10);
    const hits = this.whereIs(query, { limit: 40 });
    const featureOf = this.index.db.prepare("SELECT feature_id FROM feature_files WHERE file_id = ?");
    for (const h of hits) {
      const row = featureOf.get(h.file_id) as { feature_id: number } | undefined;
      if (row) scores.set(row.feature_id, (scores.get(row.feature_id) ?? 0) + Math.max(0, h.score));
    }
    return [...scores.entries()]
      .sort((a, b) => b[1] - a[1])
      .slice(0, limit)
      .map(([id]) => this.featureDetail(id)!)
      .filter(Boolean);
  }

  /** One line per feature, biggest first, within a rough token budget. */
  featureMap(tokenBudget = 1500): string {
    const lines: string[] = [];
    let used = 0;
    for (const f of this.features()) {
      const aliases = f.aliases.length ? ` (${f.aliases.slice(0, 3).join(", ")})` : "";
      const line = `- ${f.name}${aliases} — ${f.files} files [${f.key}]`;
      used += Math.ceil(line.length / 4);
      if (used > tokenBudget) {
        lines.push(`- … ${this.features().length - lines.length} more (use find_feature)`);
        break;
      }
      lines.push(line);
    }
    return lines.join("\n");
  }

  /** Sketches of features for the labeler: unlabeled ones only unless `all`. */
  sketches(all = false): FeatureSketch[] {
    const db = this.index.db;
    return this.features()
      .filter((f) => all || f.labeled_at == null)
      .map((f) => {
        const paths = (
          db.prepare("SELECT fi.path FROM feature_files ff JOIN files fi ON fi.id = ff.file_id WHERE ff.feature_id = ? ORDER BY fi.is_test, fi.path LIMIT 12").all(f.id) as { path: string }[]
        ).map((r) => r.path);
        const symbols = (
          db
            .prepare(
              `SELECT DISTINCT s.name FROM symbols s JOIN feature_files ff ON ff.file_id = s.file_id JOIN files fi ON fi.id = s.file_id
               WHERE ff.feature_id = ? AND fi.is_test = 0 AND s.kind IN ('class','component','function','method','interface','type')
               ORDER BY s.exported DESC, s.kind LIMIT 20`,
            )
            .all(f.id) as { name: string }[]
        ).map((r) => r.name);
        const routes = (
          db.prepare("SELECT s.name FROM symbols s JOIN feature_files ff ON ff.file_id = s.file_id WHERE ff.feature_id = ? AND s.kind = 'route' LIMIT 10").all(f.id) as { name: string }[]
        ).map((r) => r.name);
        const events = (
          db.prepare("SELECT DISTINCT e.target FROM edges e JOIN feature_files ff ON ff.file_id = e.file_id WHERE ff.feature_id = ? AND e.kind IN ('emit','listen') LIMIT 10").all(f.id) as { target: string }[]
        ).map((r) => r.target);
        return { key: f.key, paths, symbols, routes, events };
      });
  }

  /** Name features and grow the glossary with a labeler, in batches. */
  async labelFeatures(labeler: Labeler, opts: { all?: boolean; batch?: number } = {}): Promise<{ labeled: number; glossaryAdded: number }> {
    const sketches = this.sketches(opts.all);
    const batch = opts.batch ?? 20;
    let labeled = 0;
    let glossaryAdded = 0;
    const update = this.index.db.prepare("UPDATE features SET name = ?, aliases = ?, summary = ?, labeled_at = ? WHERE key = ?");
    for (let i = 0; i < sketches.length; i += batch) {
      const result = await labeler.label(sketches.slice(i, i + batch));
      for (const f of result.features) {
        update.run(f.name, JSON.stringify(f.aliases), f.summary, Date.now(), f.key);
        labeled++;
      }
      const team = new TeamFiles(this.root);
      if (team.enabled() && result.features.length) {
        team.writeFeatures(Object.fromEntries(result.features.map((f) => [f.key, { name: f.name, aliases: f.aliases, summary: f.summary }])));
      }
      glossaryAdded += this.glossary.add(result.glossary);
    }
    return { labeled, glossaryAdded };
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

export function formatFeatures(items: FeatureDetail[]): string {
  if (!items.length) return "No matching feature.";
  return items
    .map(({ feature: f, files, tests, entries, events }) => {
      const out = [`## ${f.name} [${f.key}] — ${f.files} files`];
      if (f.aliases.length) out.push(`Also called: ${f.aliases.join(", ")}`);
      if (f.summary) out.push(f.summary);
      if (entries.length) out.push(`Entry points:\n${entries.slice(0, 12).map((e) => `- ${e.path}:${e.start_line} [${e.kind}] ${e.qualname}`).join("\n")}`);
      out.push(`Files:\n${files.map((p) => `- ${p}`).join("\n")}`);
      if (tests.length) out.push(`Tests:\n${tests.map((p) => `- ${p}`).join("\n")}`);
      if (events.length) out.push(`Events: ${events.map((e) => `${e.kind} ${e.target}`).join(", ")}`);
      return out.join("\n");
    })
    .join("\n\n");
}
