import { existsSync } from "node:fs";
import { basename, dirname, resolve } from "node:path";

/**
 * The project a folder belongs to: the name of the nearest folder holding a
 * `.git`, or the folder's own name. `AGENT_MEMORY_PROJECT` overrides it.
 */
export function projectFor(cwd: string): string {
  if (process.env.AGENT_MEMORY_PROJECT) return process.env.AGENT_MEMORY_PROJECT;
  let dir = resolve(cwd);
  for (;;) {
    if (existsSync(resolve(dir, ".git"))) return basename(dir) || dir;
    const parent = dirname(dir);
    if (parent === dir) break;
    dir = parent;
  }
  return basename(resolve(cwd)) || "root";
}
