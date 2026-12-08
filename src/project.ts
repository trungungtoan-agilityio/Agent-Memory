import { existsSync } from "node:fs";
import { basename, dirname, resolve } from "node:path";

/**
 * The project a folder belongs to: the name of the nearest folder holding a
 * `.git`, or the folder's own name. `RECALL_MEM_PROJECT` overrides it.
 */
export function projectFor(cwd: string): string {
  if (process.env.RECALL_MEM_PROJECT) return process.env.RECALL_MEM_PROJECT;
  let dir = resolve(cwd);
  for (;;) {
    if (existsSync(resolve(dir, ".git"))) return basename(dir) || dir;
    const parent = dirname(dir);
    if (parent === dir) break;
    dir = parent;
  }
  return basename(resolve(cwd)) || "root";
}
