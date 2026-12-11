import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { History, toRecord, type ItemRecord, type StepRecord } from "./history.js";

/**
 * The team's shared memory, committed with the code in `<repo>/.agentmem/`:
 *
 *   glossary.yml                      words people use → words in the code
 *   features.json                     feature names, aliases and summaries (by key)
 *   history/<uid>/item.json           one feature, decision or bug
 *   history/<uid>/steps/<uid>.json    each step on it, one file each
 *
 * One file per item and per step, so work on different branches rarely
 * conflicts: two branches add different files. It travels with the branch
 * and its pull request, and is read back into each person's local database.
 */

export const TEAM_DIR = ".agentmem";

export interface FeatureLabel {
  name: string;
  aliases: string[];
  summary: string;
}

const README = `# .agentmem — shared memory of this repository

Written by [agent-memory](https://github.com/trungungtoan-agilityio/Agent-Memory) and read back on every machine.
Commit these files with your work; review them in pull requests like code.

- \`glossary.yml\`: words people use (Vietnamese, product terms) → words in the code. Edit freely: \`phiếu thu: receipt, payment receipt\`.
- \`features.json\`: names, other names and a one-line summary of each feature of the code map. Edit freely.
- \`history/<id>/item.json\`: a feature, decision or bug; \`history/<id>/steps/*.json\`: its steps. Written by agent-memory.
`;

export class TeamFiles {
  readonly dir: string;

  constructor(readonly root: string) {
    this.dir = join(root, TEAM_DIR);
  }

  /** Team mode is on when the repository has a .agentmem folder. */
  enabled(): boolean {
    return existsSync(this.dir);
  }

  init(): void {
    mkdirSync(join(this.dir, "history"), { recursive: true });
    if (!existsSync(join(this.dir, "README.md"))) writeFileSync(join(this.dir, "README.md"), README);
  }

  // ---- features -----------------------------------------------------------------

  readFeatures(): Record<string, FeatureLabel> {
    const file = join(this.dir, "features.json");
    if (!existsSync(file)) return {};
    try {
      const raw = JSON.parse(readFileSync(file, "utf8")) as Record<string, Partial<FeatureLabel>>;
      const out: Record<string, FeatureLabel> = {};
      for (const [key, v] of Object.entries(raw)) {
        if (!v || typeof v.name !== "string") continue;
        out[key] = { name: v.name, aliases: Array.isArray(v.aliases) ? v.aliases.map(String) : [], summary: String(v.summary ?? "") };
      }
      return out;
    } catch {
      return {}; // a broken file must not stop indexing; fix it by hand
    }
  }

  /** Merge labels into features.json (keys sorted, so diffs stay small). */
  writeFeatures(labels: Record<string, FeatureLabel>): void {
    const merged = { ...this.readFeatures(), ...labels };
    const sorted = Object.fromEntries(Object.keys(merged).sort().map((k) => [k, merged[k]]));
    writeFileSync(join(this.dir, "features.json"), `${JSON.stringify(sorted, null, 2)}\n`);
  }

  // ---- history ------------------------------------------------------------------

  /**
   * Write an item and any steps not written yet. A newer item.json already on
   * disk is kept. Returns false when the item file did not change.
   */
  writeItem(rec: ItemRecord): boolean {
    const dir = join(this.dir, "history", rec.uid);
    mkdirSync(join(dir, "steps"), { recursive: true });
    const { steps, ...item } = rec;
    const file = join(dir, "item.json");
    const body = `${JSON.stringify(item, null, 2)}\n`;
    let same = false;
    if (existsSync(file)) {
      const current = readFileSync(file, "utf8");
      same = current === body;
      // never replace a newer version written by someone else; read it in instead (importInto)
      try {
        const theirs = JSON.parse(current) as { updated_at?: string; version?: number };
        const tv = Number(theirs.version ?? 1);
        const ov = Number(item.version ?? 1);
        const newer = tv > ov || (tv === ov && (Date.parse(theirs.updated_at ?? "") || 0) > Date.parse(item.updated_at));
        if (!same && newer) same = true;
      } catch {
        /* unreadable (e.g. merge conflict markers): ours replaces it */
      }
    }
    if (!same) writeFileSync(file, body);
    for (const s of steps) {
      const stepFile = join(dir, "steps", `${s.uid}.json`);
      if (!existsSync(stepFile)) writeFileSync(stepFile, `${JSON.stringify(s, null, 2)}\n`);
    }
    return !same;
  }

  readItems(): ItemRecord[] {
    const base = join(this.dir, "history");
    if (!existsSync(base)) return [];
    const out: ItemRecord[] = [];
    for (const uid of readdirSync(base)) {
      try {
        const item = JSON.parse(readFileSync(join(base, uid, "item.json"), "utf8")) as Omit<ItemRecord, "steps">;
        const stepsDir = join(base, uid, "steps");
        const steps = existsSync(stepsDir)
          ? readdirSync(stepsDir)
              .filter((f) => f.endsWith(".json"))
              .map((f) => JSON.parse(readFileSync(join(stepsDir, f), "utf8")) as StepRecord)
              .sort((a, b) => a.at.localeCompare(b.at))
          : [];
        out.push({ ...item, uid: item.uid || uid, steps });
      } catch {
        /* skip a broken or half-merged item; the rest still loads */
      }
    }
    return out;
  }

  /** Read every shared item into the local history. */
  importInto(history: History, repoId: string): number {
    let changed = 0;
    for (const rec of this.readItems()) if (history.importRecord(repoId, rec)) changed++;
    return changed;
  }

  /** Write these items (by local id), or every item of the repository. */
  exportFrom(history: History, repoId: string, ids?: number[]): number {
    // forgotten items are written too: that is how a deletion reaches the team
    const items = ids ? ids.map((id) => history.get(id)).filter((i) => i !== undefined) : history.all(repoId);
    let written = 0;
    for (const it of items) if (this.writeItem(toRecord(history, it))) written++;
    return written;
  }
}
