import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { foldAccents } from "./names.js";

/**
 * The glossary maps words people use (Vietnamese, product terms) to words in
 * the code: `phiếu thu: receipt, payment receipt`. It is a small text file
 * anyone can edit:
 *
 *   - `<repo>/.agentmem/glossary.yml` when it exists (shared with the team), else
 *   - next to the personal index (`~/.agent-memory/code/<repo>.glossary.yml`).
 *
 * Format: one `term: code words, more words` per line; `#` starts a comment.
 */

export interface GlossaryEntry {
  term: string;
  code: string[];
}

export class Glossary {
  private entries = new Map<string, GlossaryEntry>(); // key: folded term

  constructor(readonly file: string) {
    this.reload();
  }

  static locate(root: string, personalIndexPath: string): string {
    const team = join(root, ".agentmem", "glossary.yml");
    return existsSync(team) ? team : personalIndexPath.replace(/\.db$/, ".glossary.yml");
  }

  reload(): void {
    this.entries.clear();
    if (!existsSync(this.file)) return;
    for (const raw of readFileSync(this.file, "utf8").split("\n")) {
      const line = raw.replace(/\s+#.*$/, "").trim();
      if (!line || line.startsWith("#")) continue;
      const i = line.indexOf(":");
      if (i <= 0) continue;
      const term = line.slice(0, i).trim().replace(/^["']|["']$/g, "");
      const code = line
        .slice(i + 1)
        .replace(/^\s*\[|\]\s*$/g, "")
        .split(",")
        .map((s) => s.trim().replace(/^["']|["']$/g, ""))
        .filter(Boolean);
      if (term && code.length) this.merge(term, code);
    }
  }

  private merge(term: string, code: string[]): boolean {
    const key = foldAccents(term).trim();
    const existing = this.entries.get(key);
    if (!existing) {
      this.entries.set(key, { term, code: [...new Set(code)] });
      return true;
    }
    const before = existing.code.length;
    existing.code = [...new Set([...existing.code, ...code])];
    return existing.code.length > before;
  }

  all(): GlossaryEntry[] {
    return [...this.entries.values()].sort((a, b) => a.term.localeCompare(b.term));
  }

  /** Add or extend entries and save. Returns how many changed. */
  add(items: GlossaryEntry[]): number {
    let changed = 0;
    for (const it of items) if (it.term.trim() && it.code.length && this.merge(it.term.trim(), it.code)) changed++;
    if (changed) this.save();
    return changed;
  }

  save(): void {
    if (!existsSync(dirname(this.file))) mkdirSync(dirname(this.file), { recursive: true });
    const body = this.all()
      .map((e) => `${e.term}: ${e.code.join(", ")}`)
      .join("\n");
    writeFileSync(this.file, `# agent-memory glossary — words people use: words in the code\n${body}\n`);
  }

  /** Entries whose term appears in the text (accents and case ignored, whole words). */
  matches(text: string): GlossaryEntry[] {
    const hay = ` ${foldAccents(text).replace(/[^\p{L}\p{N}]+/gu, " ")} `;
    return [...this.entries.entries()]
      .filter(([key]) => hay.includes(` ${key.replace(/[^\p{L}\p{N}]+/gu, " ").trim()} `))
      .map(([, e]) => e);
  }
}
