import { basename, resolve } from "node:path";
import { gitTopLevel, repoId } from "./code/git.js";

/**
 * The project a folder belongs to. In a git working tree it is the
 * repository id (origin URL, else the shared git dir), so every clone and
 * worktree of one repository shares its memory and two repositories with
 * the same folder name do not mix. Elsewhere it is the folder's name.
 * `AGENT_MEMORY_PROJECT` overrides it.
 */
export function projectFor(cwd: string): string {
  if (process.env.AGENT_MEMORY_PROJECT) return process.env.AGENT_MEMORY_PROJECT;
  const root = gitTopLevel(cwd);
  if (root) return repoId(root);
  return basename(resolve(cwd)) || "root";
}

/** A short name for showing a project: `owner/repo` of a URL, else the name. */
export function projectLabel(project: string): string {
  const m = /([^/:]+\/[^/]+?)(?:\.git)?$/.exec(project);
  return project.includes("/") && m ? m[1]! : project;
}
