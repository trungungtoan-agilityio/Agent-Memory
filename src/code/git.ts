import { execFileSync } from "node:child_process";
import { realpathSync } from "node:fs";
import { isAbsolute, join } from "node:path";

/** Small git helpers with no heavy imports (used by hooks and the MCP server). */

export function git(cwd: string, args: string[]): string | null {
  try {
    return execFileSync("git", args, { cwd, encoding: "utf8", stdio: ["ignore", "pipe", "ignore"], maxBuffer: 256 * 1024 * 1024 });
  } catch {
    return null;
  }
}

/** The working tree a folder belongs to: its git top level, or the folder itself. */
export function repoRoot(cwd: string): string {
  const top = git(cwd, ["rev-parse", "--show-toplevel"])?.trim();
  return realpathSync(top || cwd);
}

/**
 * Identity of the repository a working tree belongs to: its shared git
 * directory, the same for every worktree of one clone. Falls back to the root.
 */
export function repoKey(root: string): string {
  const common = git(root, ["rev-parse", "--git-common-dir"])?.trim();
  if (!common) return root;
  try {
    return realpathSync(isAbsolute(common) ? common : join(root, common));
  } catch {
    return root;
  }
}

/** The checked-out branch of a working tree, or null (detached, not git). */
export function currentBranch(root: string): string | null {
  const b = git(root, ["rev-parse", "--abbrev-ref", "HEAD"])?.trim();
  return b && b !== "HEAD" ? b : null;
}

/** The git top level holding a folder, or null when it is not inside a git working tree. */
export function gitTopLevel(cwd: string): string | null {
  const top = git(cwd, ["rev-parse", "--show-toplevel"])?.trim();
  if (!top) return null;
  try {
    return realpathSync(top);
  } catch {
    return null;
  }
}

/** The commit checked out, or null. */
export function headCommit(root: string): string | null {
  return git(root, ["rev-parse", "HEAD"])?.trim() || null;
}

/**
 * A stable id for a repository across machines and worktrees: the origin URL
 * without credentials or ".git" (so a team shares it), else the local repo key.
 */
export function repoId(root: string): string {
  const url = git(root, ["remote", "get-url", "origin"])?.trim();
  if (url) {
    return url
      .replace(/^(https?:\/\/)[^@/]+@/, "$1")
      .replace(/^git@([^:]+):/, "https://$1/")
      .replace(/\.git$/, "")
      .toLowerCase();
  }
  return repoKey(root);
}

/** The default branch (from origin/HEAD), else main or master when present. */
export function defaultBranch(root: string): string | null {
  const ref = git(root, ["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"])?.trim();
  if (ref) return ref.replace(/^refs\/remotes\//, "");
  for (const b of ["main", "master"]) if (git(root, ["rev-parse", "--verify", "--quiet", b])) return b;
  return null;
}
