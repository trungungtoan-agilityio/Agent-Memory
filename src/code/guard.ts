import { existsSync, readFileSync } from "node:fs";
import { isAbsolute, relative, resolve, sep } from "node:path";
import { impactOf } from "./impact.js";
import { splitIdentifier } from "./names.js";
import type { CodeService } from "./service.js";
import type { SymbolHit, SymbolRow } from "./store.js";

/**
 * Checks an edit before Claude makes it (PreToolUse on Edit, MultiEdit,
 * Write): does it change code used in many places, or define something that
 * already exists elsewhere? The answer goes back to Claude as a warning, or
 * (mode "block-once") as a refusal the first time so it must look first.
 */

export interface GuardSettings {
  mode: "off" | "warn" | "block-once";
  /** Warn when a changed symbol is used from at least this many other files. */
  impactFiles: number;
}

export interface GuardDecision {
  decision: "allow" | "deny";
  message: string;
}

const DECL = [
  /(?:^|\n)\s*(?:export\s+(?:default\s+)?)?(?:async\s+)?function\s*\*?\s*([A-Za-z_$][\w$]*)/g,
  /(?:^|\n)\s*(?:export\s+)?(?:const|let|var)\s+([A-Za-z_$][\w$]*)\s*(?::[^=]+)?=\s*(?:async\s*)?(?:\([^)]*\)|[A-Za-z_$][\w$]*)\s*(?::[^=]+)?=>/g,
  /(?:^|\n)\s*(?:export\s+)?(?:const|let|var)\s+([A-Za-z_$][\w$]*)\s*=\s*(?:async\s*)?function/g,
  /(?:^|\n)\s*(?:export\s+(?:default\s+)?)?(?:abstract\s+)?class\s+([A-Za-z_$][\w$]*)/g,
];

/** Names that a piece of code defines (functions, arrow functions, classes). */
export function definedNames(code: string): string[] {
  const names = new Set<string>();
  for (const re of DECL) for (const m of code.matchAll(re)) if (m[1] && m[1].length > 2) names.add(m[1]);
  return [...names];
}

/** Existing definitions in other files whose name has (nearly) the same words. */
export function similarTo(code: CodeService, name: string, excludePath?: string, limit = 5): SymbolHit[] {
  const words = splitIdentifier(name);
  if (!words.length) return [];
  const hits = code.whereIs(words.join(" "), { kinds: ["function", "class", "component", "method"], limit: 30 });
  return hits
    .filter((h) => h.path !== excludePath && h.name !== "constructor")
    .filter((h) => {
      const other = splitIdentifier(h.name);
      const common = other.filter((w) => words.includes(w)).length;
      return common / Math.max(words.length, other.length) >= 0.6 || (common >= 2 && common === Math.min(words.length, other.length));
    })
    .slice(0, limit);
}

interface EditInput {
  file_path?: string;
  old_string?: string;
  new_string?: string;
  content?: string;
  edits?: { old_string?: string; new_string?: string }[];
}

function lineOf(text: string, index: number): number {
  return text.slice(0, index).split("\n").length;
}

/** Symbols whose lines overlap the text being replaced. */
function touchedSymbols(code: CodeService, fileId: number, current: string, olds: string[]): SymbolRow[] {
  const out = new Map<number, SymbolRow>();
  for (const old of olds) {
    if (!old) continue;
    const at = current.indexOf(old);
    if (at < 0) continue;
    const start = lineOf(current, at);
    const end = start + old.split("\n").length - 1;
    const rows = code.index.db
      .prepare(
        `SELECT * FROM symbols WHERE file_id = ? AND kind NOT IN ('file','test','route')
         AND start_line <= ? AND end_line >= ? ORDER BY (end_line - start_line)`,
      )
      .all(fileId, end, start) as unknown as SymbolRow[];
    // innermost symbol containing the edit, plus any defined inside it
    const inner = rows[0];
    if (inner) out.set(inner.id, inner);
    for (const r of rows) if (r.start_line >= start && r.end_line <= end) out.set(r.id, r);
  }
  return [...out.values()];
}

export function checkEdit(
  code: CodeService,
  toolName: string,
  input: EditInput,
  cwd: string,
  settings: GuardSettings,
  alreadyWarned: Set<string>,
  /** Notes from outside the code map (e.g. another session edits this file). */
  extra: { notes: string[]; keys: string[] } = { notes: [], keys: [] },
): GuardDecision | null {
  if (settings.mode === "off" || !input.file_path) return null;
  const abs = isAbsolute(input.file_path) ? input.file_path : resolve(cwd, input.file_path);
  const rel = relative(code.root, abs).split(sep).join("/");
  if (rel.startsWith("..")) return null;

  const current = existsSync(abs) ? readFileSync(abs, "utf8") : "";
  const file = code.isIndexed() ? code.index.getFile(rel) : undefined;
  const olds = toolName === "MultiEdit" ? (input.edits ?? []).map((e) => e.old_string ?? "") : [input.old_string ?? ""];
  const news = toolName === "Write" ? [input.content ?? ""] : toolName === "MultiEdit" ? (input.edits ?? []).map((e) => e.new_string ?? "") : [input.new_string ?? ""];

  const notes: string[] = [...extra.notes];
  const keys: string[] = [...extra.keys];

  // 1. changing code used elsewhere
  if (file && toolName !== "Write") {
    for (const sym of touchedSymbols(code, file.id, current, olds)) {
      const r = impactOf(code.index, [{ ...sym, path: rel }], 1);
      const listeners = r.events.filter((e) => e.others.length);
      if (r.files.length >= settings.impactFiles || listeners.length || r.routes.length) {
        const parts = [`${r.files.length} other files use it`];
        if (r.routes.length) parts.push(`routes: ${r.routes.map((x) => x.route).join(", ")}`);
        if (listeners.length) parts.push(`events: ${listeners.map((e) => `${e.event} (${e.others.length} ${e.role === "emits" ? "listeners" : "emitters"})`).join(", ")}`);
        if (r.tests.length) parts.push(`tests: ${r.tests.slice(0, 5).join(", ")}`);
        notes.push(`- ${sym.qualname} (${rel}:${sym.start_line}) — ${parts.join("; ")}. Check with the impact tool before changing its behaviour or signature.`);
        keys.push(`impact:${sym.qualname}`);
      }
    }
  }

  // 2. defining something that already exists
  const before = new Set(definedNames(current));
  for (const name of code.isIndexed() ? news.flatMap(definedNames) : []) {
    if (before.has(name)) continue;
    const similar = similarTo(code, name, rel);
    if (similar.length) {
      notes.push(
        `- New ${name} looks like existing code: ${similar
          .slice(0, 3)
          .map((s) => `${s.qualname} (${s.path}:${s.start_line})`)
          .join(", ")}. Reuse or extend it instead of duplicating, unless it truly differs.`,
      );
      keys.push(`dup:${name}`);
    }
  }

  if (!notes.length) return null;
  const key = `${rel}|${keys.sort().join(",")}`;
  const message = `agent-memory check before editing ${rel}:\n${notes.join("\n")}`;
  if (settings.mode === "block-once" && !alreadyWarned.has(key)) {
    alreadyWarned.add(key);
    return { decision: "deny", message: `${message}\nLook at these first. If the edit is still right, make the same edit again and it will go through.` };
  }
  return { decision: "allow", message };
}
