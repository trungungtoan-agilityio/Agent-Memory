import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, readFileSync, statSync } from "node:fs";
import { basename, join, relative, sep } from "node:path";
import { homeDir } from "../config.js";
import type { ParseCache } from "./cache.js";
import { EXTRACT_VERSION, extract, isTestPath, type Extraction } from "./extract.js";
import { languageFor, parserFor } from "./languages.js";
import { CodeIndex } from "./store.js";
import { git } from "./git.js";

export { currentBranch, repoKey, repoRoot } from "./git.js";

export const MAX_FILE_BYTES = 1024 * 1024;
const SKIP_DIRS = new Set(["node_modules", ".git", "dist", "build", "out", "coverage", ".next", ".nuxt", ".turbo", ".cache", "vendor"]);





/** Where the index of a working tree lives: `<home>/code/<name>-<hash>.db`. */
export function indexPath(root: string, home = homeDir()): string {
  const dir = join(home, "code");
  if (!existsSync(dir)) mkdirSync(dir, { recursive: true });
  const id = createHash("sha1").update(root).digest("hex").slice(0, 10);
  return join(dir, `${basename(root).replace(/[^\w.-]/g, "_")}-${id}.db`);
}

export function openIndex(root: string, home?: string): CodeIndex {
  return new CodeIndex(indexPath(root, home));
}

/** Source files of a working tree: tracked and untracked-but-not-ignored. */
export function listSourceFiles(root: string): string[] {
  const out = git(root, ["ls-files", "-z", "--cached", "--others", "--exclude-standard"]);
  let files: string[];
  if (out !== null) {
    files = out.split("\0").filter(Boolean);
  } else {
    files = [];
    const walk = (dir: string) => {
      for (const entry of readdirSync(dir, { withFileTypes: true })) {
        if (entry.isDirectory()) {
          if (!SKIP_DIRS.has(entry.name) && !entry.name.startsWith(".")) walk(join(dir, entry.name));
        } else if (entry.isFile()) files.push(relative(root, join(dir, entry.name)).split(sep).join("/"));
      }
    };
    walk(root);
  }
  return [...new Set(files)].filter((f) => languageFor(f) && !f.split("/").some((part) => SKIP_DIRS.has(part))).sort();
}

/** `compilerOptions.paths` from tsconfig/jsconfig, made relative to the root. */
export function readPathAliases(root: string): Record<string, string[]> {
  for (const name of ["tsconfig.json", "jsconfig.json"]) {
    const file = join(root, name);
    if (!existsSync(file)) continue;
    try {
      const text = readFileSync(file, "utf8")
        .replace(/\/\*[\s\S]*?\*\//g, "")
        .replace(/(^|[^:"'])\/\/.*$/gm, "$1")
        .replace(/,(\s*[}\]])/g, "$1");
      const cfg = JSON.parse(text) as { compilerOptions?: { baseUrl?: string; paths?: Record<string, string[]> } };
      const base = (cfg.compilerOptions?.baseUrl ?? ".").replace(/^\.\/?/, "");
      const out: Record<string, string[]> = {};
      for (const [k, v] of Object.entries(cfg.compilerOptions?.paths ?? {})) {
        out[k] = v.map((t) => (base ? `${base}/${t}` : t).replace(/^\.\//, ""));
      }
      return out;
    } catch {
      return {};
    }
  }
  return {};
}

export interface IndexReport {
  root: string;
  files: number;
  parsed: number;
  removed: number;
  skipped: number;
  ms: number;
  resolved: number;
  edges: number;
}

/**
 * Bring the index of a working tree up to date. Only files whose content hash
 * changed are parsed again; deleted files are dropped.
 */
export async function indexRepo(
  root: string,
  index: CodeIndex,
  onProgress?: (done: number, total: number) => void,
  cache?: ParseCache,
  maxFiles = Infinity,
): Promise<IndexReport> {
  const started = Date.now();
  const files = listSourceFiles(root);
  if (files.length > maxFiles) {
    throw new Error(`${root} has ${files.length} source files, more than codeMap.maxFiles (${maxFiles}); not indexed`);
  }
  // a newer extractor sees more: parse everything again once
  const sameExtractor = index.getMeta("extract_version") === String(EXTRACT_VERSION);
  const known = sameExtractor ? index.fileHashes() : new Map<string, string>();
  const seen = new Set<string>();
  let parsed = 0;
  let skipped = 0;

  const BATCH = 200;
  let lastYield = Date.now();
  for (let i = 0; i < files.length; i += BATCH) {
    // Read and parse outside the write transaction, so other processes using
    // this index (or the parse cache) wait only for the short write below.
    const ready: { info: Parameters<CodeIndex["putFile"]>[0]; extraction: Extraction }[] = [];
    const fresh: { hash: string; lang: string; extraction: Extraction }[] = [];
    for (const path of files.slice(i, i + BATCH)) {
      if (Date.now() - lastYield > 30) {
        await new Promise((r) => setImmediate(r)); // parsing is synchronous: let the worker answer hooks
        lastYield = Date.now();
      }
      const abs = join(root, path);
      let content: Buffer;
      try {
        if (statSync(abs).size > MAX_FILE_BYTES) {
          skipped++;
          continue;
        }
        content = readFileSync(abs);
      } catch {
        continue; // deleted while indexing, or unreadable
      }
      seen.add(path);
      const hash = createHash("sha1").update(content).digest("hex");
      if (known.get(path) === hash) continue;
      const lang = languageFor(path)!;
      const text = content.toString("utf8");
      let extraction: Extraction | undefined = cache?.get(hash, lang);
      if (!extraction) {
        const tree = (await parserFor(lang)).parse(text);
        if (!tree) {
          skipped++;
          continue;
        }
        try {
          extraction = extract(tree);
        } finally {
          tree.delete();
        }
        fresh.push({ hash, lang, extraction });
      }
      ready.push({ info: { path, lang, hash, size: content.length, lines: text.split("\n").length, isTest: isTestPath(path) }, extraction });
    }
    cache?.putMany(fresh);
    if (ready.length) {
      index.db.exec("BEGIN IMMEDIATE");
      try {
        for (const r of ready) index.putFile(r.info, r.extraction);
        index.db.exec("COMMIT");
      } catch (err) {
        index.db.exec("ROLLBACK");
        throw err;
      }
      parsed += ready.length;
    }
    onProgress?.(Math.min(i + BATCH, files.length), files.length);
  }

  let removed = 0;
  for (const path of index.fileHashes().keys()) {
    if (!seen.has(path)) {
      index.removeFile(path);
      removed++;
    }
  }

  const { resolved, total } = parsed || removed ? await index.resolve(readPathAliases(root)) : { resolved: -1, total: -1 };
  index.setMeta("extract_version", String(EXTRACT_VERSION));
  index.setMeta("root", root);
  index.setMeta("indexed_at", String(Date.now()));
  const head = git(root, ["rev-parse", "HEAD"])?.trim();
  if (head) index.setMeta("head", head);
  return { root, files: files.length, parsed, removed, skipped, ms: Date.now() - started, resolved, edges: total };
}
