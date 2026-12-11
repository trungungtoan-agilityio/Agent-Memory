import type { CodeIndex, SymbolRow } from "./store.js";

/**
 * What a change can break: everything that reaches the changed code through
 * calls, imports, renders, inheritance, route handlers or events, and the
 * tests that cover any of it.
 */

export interface Place {
  path: string;
  line: number;
  symbol: string; // qualified name of the user, or "(file)"
  kind: string; // how it uses the target: call, import, render, new, extends, handles, listen, emit
  depth: number; // 1 = direct
}

export interface ImpactReport {
  targets: { qualname: string; kind: string; path: string; line: number }[];
  direct: Place[];
  indirect: Place[];
  events: { event: string; role: "emits" | "listens"; others: Place[] }[];
  ui: Place[];
  routes: { route: string; path: string; line: number }[];
  tests: string[];
  files: string[]; // every non-test file affected, targets' files excluded
  truncated: boolean;
}

interface EdgeHit {
  file_id: number;
  path: string;
  is_test: number;
  line: number;
  kind: string;
  from_symbol_id: number | null;
  from_qualname: string | null;
  from_kind: string | null;
}

const MAX_PLACES = 400;

/** Symbols a target names: `Class.method`, a name, or every symbol of a file path. */
export function resolveTargets(index: CodeIndex, target: string): (SymbolRow & { path: string })[] {
  const file = index.getFile(target.replace(/^\.\//, ""));
  if (file) {
    return index.db
      .prepare("SELECT s.*, f.path AS path FROM symbols s JOIN files f ON f.id = s.file_id WHERE s.file_id = ? AND s.kind NOT IN ('test')")
      .all(file.id) as unknown as (SymbolRow & { path: string })[];
  }
  const named = index.symbolsNamed(target).filter((s) => s.kind !== "test");
  const nonTest = named.filter((s) => !/(^|\/)(test|tests|__tests__)\/|\.(test|spec)\./.test(s.path));
  return nonTest.length ? nonTest : named;
}

export function impactOf(index: CodeIndex, targets: (SymbolRow & { path: string })[], maxDepth = 2): ImpactReport {
  const db = index.db;
  const usersOf = db.prepare(
    `SELECT e.file_id, f.path, f.is_test, e.line, e.kind, e.from_symbol_id, s.qualname AS from_qualname, s.kind AS from_kind
     FROM edges e JOIN files f ON f.id = e.file_id LEFT JOIN symbols s ON s.id = e.from_symbol_id
     WHERE e.target_symbol_id = ? AND e.file_id IS NOT NULL`,
  );
  const fileImporters = db.prepare(
    `SELECT e.file_id, f.path, f.is_test, e.line, e.kind, e.from_symbol_id, NULL AS from_qualname, NULL AS from_kind
     FROM edges e JOIN files f ON f.id = e.file_id
     WHERE e.kind = 'import' AND e.target_file_id = ? AND e.target IN ('*', 'default')`,
  );
  const childIds = db.prepare("SELECT id FROM symbols WHERE parent_id = ?");

  const targetIds = new Set(targets.map((t) => t.id));
  const targetFiles = new Set(targets.map((t) => t.file_id));
  const seen = new Set<number>(targetIds);
  const places: Place[] = [];
  let truncated = false;
  let frontier = [...targetIds];
  // members of a class are part of it: their users count too
  for (const id of [...frontier]) {
    for (const c of childIds.all(id) as { id: number }[]) {
      if (seen.has(c.id)) continue;
      seen.add(c.id);
      frontier.push(c.id);
    }
  }

  const inside = new Set(seen); // the targets and their members: their uses of each other are not impact
  for (let depth = 1; depth <= maxDepth && frontier.length; depth++) {
    const next: number[] = [];
    for (const id of frontier) {
      const hits = usersOf.all(id) as unknown as EdgeHit[];
      if (depth === 1) {
        const sym = targets.find((t) => t.id === id);
        if (sym?.kind === "file") hits.push(...(fileImporters.all(sym.file_id) as unknown as EdgeHit[]));
      }
      for (const h of hits) {
        if (targetFiles.has(h.file_id) && depth === 1 && h.kind === "import") continue;
        if (h.from_symbol_id != null && inside.has(h.from_symbol_id)) continue;
        if (places.length >= MAX_PLACES) {
          truncated = true;
          break;
        }
        places.push({ path: h.path, line: h.line, symbol: h.from_qualname ?? "(file)", kind: h.kind, depth });
        if (h.from_symbol_id != null && !seen.has(h.from_symbol_id) && h.from_kind !== "test") {
          seen.add(h.from_symbol_id);
          next.push(h.from_symbol_id);
        }
      }
    }
    frontier = next;
  }

  // events emitted or listened to by the targets (and their members)
  const affected = [...seen];
  const marks = affected.map(() => "?").join(",");
  const ownEvents = affected.length
    ? (db.prepare(`SELECT DISTINCT kind, target FROM edges WHERE kind IN ('emit','listen') AND from_symbol_id IN (${marks})`).all(...affected) as {
        kind: string;
        target: string;
      }[])
    : [];
  const otherSide = db.prepare(
    `SELECT f.path, e.line, COALESCE(s.qualname, '(file)') AS symbol, e.kind FROM edges e JOIN files f ON f.id = e.file_id
     LEFT JOIN symbols s ON s.id = e.from_symbol_id WHERE e.kind = ? AND e.target = ? ORDER BY f.path, e.line LIMIT 50`,
  );
  const events = ownEvents
    .filter((ev) => ev.kind === "emit" || ev.kind === "listen")
    .map((ev) => ({
      event: ev.target,
      role: (ev.kind === "emit" ? "emits" : "listens") as "emits" | "listens",
      others: (otherSide.all(ev.kind === "emit" ? "listen" : "emit", ev.target) as unknown as Omit<Place, "depth">[]).map((p) => ({ ...p, depth: 1 })),
    }));

  // routes whose handler is affected
  const routes = affected.length
    ? (db
        .prepare(
          `SELECT r.name AS route, f.path, r.start_line AS line FROM edges e JOIN symbols r ON r.id = e.from_symbol_id JOIN files f ON f.id = r.file_id
           WHERE e.kind = 'handles' AND e.target_symbol_id IN (${marks})`,
        )
        .all(...affected) as unknown as { route: string; path: string; line: number }[])
    : [];

  places.sort((a, b) => a.depth - b.depth || a.path.localeCompare(b.path) || a.line - b.line);
  const isUi = (p: Place) => p.kind === "render" || /\.(tsx|jsx)$/.test(p.path);
  const isTestPath = (p: string) => /(^|\/)(__tests__|tests?|spec|e2e)\/|\.(test|spec|e2e)\.[cm]?[jt]sx?$/.test(p);
  const nonTest = places.filter((p) => !isTestPath(p.path));
  const affectedFiles = new Set(nonTest.map((p) => p.path));
  for (const t of targets) affectedFiles.delete(t.path);
  for (const ev of events) for (const o of ev.others) if (!isTestPath(o.path)) affectedFiles.add(o.path);

  // tests: test files that use an affected symbol, or import a file that holds one
  const tests = new Set(places.filter((p) => isTestPath(p.path)).map((p) => p.path));
  const fileIds = [...new Set([...targetFiles, ...nonTest.map((p) => index.getFile(p.path)?.id).filter((x): x is number => x != null)])];
  if (fileIds.length) {
    const rows = db
      .prepare(
        `SELECT DISTINCT f.path FROM edges e JOIN files f ON f.id = e.file_id
         WHERE f.is_test = 1 AND e.kind = 'import' AND e.target_file_id IN (${fileIds.map(() => "?").join(",")})`,
      )
      .all(...fileIds) as { path: string }[];
    for (const r of rows) tests.add(r.path);
  }

  return {
    targets: targets.filter((t) => t.kind !== "file" || targets.length === 1).map((t) => ({ qualname: t.qualname, kind: t.kind, path: t.path, line: t.start_line })),
    direct: nonTest.filter((p) => p.depth === 1),
    indirect: nonTest.filter((p) => p.depth > 1),
    events,
    ui: nonTest.filter(isUi),
    routes,
    tests: [...tests].sort(),
    files: [...affectedFiles].sort(),
    truncated,
  };
}

function list(places: Place[], max: number): string {
  const lines = places.slice(0, max).map((p) => `- ${p.path}:${p.line} ${p.kind} in ${p.symbol}`);
  if (places.length > max) lines.push(`- … ${places.length - max} more`);
  return lines.join("\n");
}

export function formatImpact(r: ImpactReport, max = 25): string {
  if (!r.targets.length) return "No such symbol or file in the index.";
  const head = r.targets.length === 1 ? `${r.targets[0]!.qualname} (${r.targets[0]!.path}:${r.targets[0]!.line})` : `${r.targets.length} symbols in ${r.targets[0]!.path}`;
  const out = [
    `## Impact of changing ${head}`,
    `${r.files.length} other files affected · ${r.direct.length} direct uses · ${r.indirect.length} indirect · ${r.tests.length} test files${r.truncated ? " (truncated)" : ""}`,
  ];
  if (r.direct.length) out.push(`Direct uses:\n${list(r.direct, max)}`);
  if (r.indirect.length) out.push(`Indirect (callers of callers):\n${list(r.indirect, Math.ceil(max / 2))}`);
  if (r.routes.length) out.push(`Routes:\n${r.routes.map((x) => `- ${x.route} (${x.path}:${x.line})`).join("\n")}`);
  if (r.ui.length) out.push(`UI:\n${list(r.ui, 10)}`);
  for (const ev of r.events) {
    const other = ev.role === "emits" ? "listened to by" : "emitted by";
    out.push(`Event "${ev.event}" (${ev.role}) — ${other}:\n${ev.others.length ? list(ev.others, 10) : "- nobody in the index"}`);
  }
  out.push(r.tests.length ? `Tests to run:\n${r.tests.map((t) => `- ${t}`).join("\n")}` : "Tests: none found that cover this code.");
  return out.join("\n\n");
}
