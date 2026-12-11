import { basename } from "node:path";
import { splitIdentifier } from "./names.js";
import type { CodeIndex } from "./store.js";

/**
 * Groups files into features ("receipts", "enrollment", …) from their paths,
 * without any model: folder names first, then file-name words for projects
 * organised by layer (components/, services/, …). Claude can later give each
 * feature a proper name and Vietnamese aliases (labeler.ts).
 */

/** Folders that say what kind of code is inside, not which feature. */
const GENERIC = new Set(
  (
    "components component pages page views view screens screen ui hooks services service controllers controller " +
    "models model entities entity dto dtos routes route router routers api apis store stores redux slices slice " +
    "utils util helpers helper lib libs shared common core types typings interfaces constants config configs " +
    "styles assets test tests __tests__ spec specs mocks __mocks__ fixtures modules module features feature domain " +
    "domains containers layouts layout middleware middlewares schemas schema repositories repository providers " +
    "actions reducers selectors i18n locales src app source client server frontend backend web public scripts " +
    "packages package internal infra infrastructure adapters handlers handler jobs workers events listeners " +
    "subscribers guards pipes interceptors decorators filters validators migrations seeds e2e integration unit"
  ).split(" "),
);

/** Folders whose children are features. */
const CONTAINERS = new Set([
  "modules", "module", "features", "feature", "domain", "domains", "apps", "packages",
  "samples", "sample", "examples", "example", "demos", "demo",
]);

/** File-name words that never name a feature ("useReceipt" → receipt). */
const STEM_STOP = new Set(["use", "get", "set", "create", "make", "with", "and", "for", "the", "new", "base", "default", "main"]);

/** Bump when grouping rules change, so existing indexes regroup. */
export const FEATURES_VERSION = "3";

export function singular(word: string): string {
  if (word.length > 4 && word.endsWith("ies")) return `${word.slice(0, -3)}y`;
  if (word.length > 4 && /(ses|xes|ches|shes)$/.test(word)) return word.slice(0, -2);
  if (word.length > 3 && word.endsWith("s") && !word.endsWith("ss") && !word.endsWith("us")) return word.slice(0, -1);
  return word;
}

function normKey(segment: string): string {
  return splitIdentifier(segment).map(singular).join("-");
}

/** The feature key a path suggests from its folders, or null if all folders are generic. */
export function folderKey(path: string): string | null {
  const dirs = path.split("/").slice(0, -1);
  for (let i = 0; i < dirs.length; i++) {
    const d = dirs[i]!.toLowerCase();
    if (d === "packages" || d === "apps") {
      i++; // the package name is a fallback only (see stemKey)
      continue;
    }
    if (GENERIC.has(d) || d.startsWith(".") || /^v?\d+$/.test(d) || d.startsWith("(")) continue;
    if (CONTAINERS.has(d)) continue;
    if (i > 0 && CONTAINERS.has(dirs[i - 1]!.toLowerCase())) return normKey(dirs[i]!.replace(/^\d+[-_]/, ""));
    return normKey(dirs[i]!);
  }
  return null;
}

function stemWords(path: string): string[] {
  const stem = basename(path).split(".")[0] ?? "";
  return splitIdentifier(stem).map(singular).filter((w) => !GENERIC.has(w) && !STEM_STOP.has(w) && w.length > 2 && w !== "index");
}

function packageName(path: string): string | null {
  const m = /^(?:packages|apps)\/([^/]+)\//.exec(path);
  return m ? normKey(m[1]!) : null;
}

const ROOT_DIRS = new Set(["src", "app", "lib", "source", "client", "server", "frontend", "backend", "web"]);

/** For files that name no feature: their innermost meaningful folder ("shared", "utils"), else "root". */
function fallbackKey(path: string): string {
  const dirs = path.split("/").slice(0, -1).filter((d) => !ROOT_DIRS.has(d.toLowerCase()) && !d.startsWith("."));
  return dirs.length ? normKey(dirs[dirs.length - 1]!) || "root" : "root";
}

/** Assign every file to a feature key. */
export function groupFiles(paths: string[]): Map<string, string[]> {
  const byFolder = new Map<string, string>();
  const domains = new Map<string, number>();
  for (const p of paths) {
    const k = folderKey(p);
    if (k) {
      byFolder.set(p, k);
      domains.set(k, (domains.get(k) ?? 0) + 1);
      for (const w of k.split("-")) domains.set(w, (domains.get(w) ?? 0) + 0.5);
    }
  }
  // Stem words that recur across files are domains too (layer-organised projects).
  const stemCount = new Map<string, number>();
  for (const p of paths) if (!byFolder.has(p)) for (const w of new Set(stemWords(p))) stemCount.set(w, (stemCount.get(w) ?? 0) + 1);

  const groups = new Map<string, string[]>();
  const add = (k: string, p: string) => {
    const list = groups.get(k) ?? [];
    list.push(p);
    groups.set(k, list);
  };
  for (const p of paths) {
    const folder = byFolder.get(p);
    if (folder) {
      add(folder, p);
      continue;
    }
    const words = stemWords(p);
    const known = words.find((w) => domains.has(w)) ?? words.find((w) => (stemCount.get(w) ?? 0) >= 2);
    if (known) {
      // prefer an existing folder key that starts with the word ("receipt" → "receipt")
      const folderMatch = [...domains.keys()].find((k) => k === known || k.split("-")[0] === known);
      add(folderMatch ?? known, p);
      continue;
    }
    add(packageName(p) ?? fallbackKey(p), p);
  }
  return groups;
}

export function titleOf(key: string): string {
  return key
    .split("-")
    .map((w) => w.charAt(0).toUpperCase() + w.slice(1))
    .join(" ");
}

/** Recompute feature membership; names and aliases from earlier labelling are kept. */
export function rebuildFeatures(
  index: CodeIndex,
  labels: Record<string, { name: string; aliases: string[]; summary: string }> = {},
): { features: number } {
  const files = index.db.prepare("SELECT id, path FROM files").all() as unknown as { id: number; path: string }[];
  const idOf = new Map(files.map((f) => [f.path, f.id]));
  const groups = groupFiles(files.map((f) => f.path));
  const db = index.db;
  db.exec("BEGIN IMMEDIATE");
  try {
    db.exec("DELETE FROM feature_files");
    const upsert = db.prepare(
      "INSERT INTO features (key, name) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET key = excluded.key RETURNING id",
    );
    const link = db.prepare("INSERT OR IGNORE INTO feature_files (feature_id, file_id) VALUES (?, ?)");
    for (const [key, paths] of groups) {
      const { id } = upsert.get(key, titleOf(key)) as { id: number };
      for (const p of paths) link.run(id, idOf.get(p)!);
    }
    db.exec("DELETE FROM features WHERE id NOT IN (SELECT DISTINCT feature_id FROM feature_files)");
    index.setMeta("features_version", FEATURES_VERSION);
    // names the team agreed on (.agentmem/features.json) win over generated ones
    const label = db.prepare("UPDATE features SET name = ?, aliases = ?, summary = ?, labeled_at = COALESCE(labeled_at, ?) WHERE key = ?");
    for (const [key, l] of Object.entries(labels)) label.run(l.name, JSON.stringify(l.aliases), l.summary, Date.now(), key);
    db.exec("COMMIT");
  } catch (err) {
    db.exec("ROLLBACK");
    throw err;
  }
  return { features: groups.size };
}
