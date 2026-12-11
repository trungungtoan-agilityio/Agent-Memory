import { execFileSync } from "node:child_process";
import { defaultBranch, repoId } from "../code/git.js";
import type { CommitInfo, History } from "./history.js";

/** What a commit subject says it merged: a PR number and/or a branch. */
export function mergedFrom(subject: string): { branch: string | null; pr: number | null } {
  let m = /^Merge pull request #(\d+) from [^/\s]+\/(\S+)/.exec(subject);
  if (m) return { pr: Number(m[1]), branch: m[2]! };
  m = /^Merge (?:remote-tracking )?branch '(?:origin\/)?([^']+)'/.exec(subject);
  if (m) return { pr: null, branch: m[1]! };
  m = /^Merged? (?:in )?(?:branch )?(\S+\/\S+) into /i.exec(subject); // GitLab style
  if (m) return { pr: null, branch: m[1]! };
  m = /\(#(\d+)\)\s*$/.exec(subject); // squash merge on GitHub
  if (m) return { pr: Number(m[1]), branch: null };
  return { pr: null, branch: null };
}

/** Commits on the default branch (first parent) newer than `sinceMs`, oldest first. */
export function readCommits(root: string, sinceMs: number, max = 500): CommitInfo[] {
  const branch = defaultBranch(root) ?? "HEAD";
  let out: string;
  try {
    out = execFileSync(
      "git",
      ["log", branch, "--first-parent", "--diff-merges=first-parent", `--since=@${Math.floor(sinceMs / 1000) + 1}`, `-n${max}`, "--name-only", "--format=%x1e%H%x1f%s%x1f%an%x1f%ct"],
      { cwd: root, encoding: "utf8", stdio: ["ignore", "pipe", "ignore"], maxBuffer: 64 * 1024 * 1024 },
    );
  } catch {
    return [];
  }
  const commits: CommitInfo[] = [];
  for (const rec of out.split("\x1e")) {
    const lines = rec.split("\n").filter((l) => l.trim());
    if (!lines.length) continue;
    const [sha, subject, author, ct] = lines[0]!.split("\x1f");
    if (!sha || !subject) continue;
    const { branch: mergedBranch, pr } = mergedFrom(subject);
    commits.push({ sha, subject, author: author ?? "", at: Number(ct) * 1000, mergedBranch, pr, files: lines.slice(1) });
  }
  return commits.reverse();
}

/** Read new commits of a working tree's default branch into the history (first run: last 90 days). */
export function syncRepo(history: History, root: string): { added: number; merged: number; changed: number[] } {
  const id = repoId(root);
  const since = history.lastCommitAt(id) || Date.now() - 90 * 86_400_000;
  return history.addCommits(id, readCommits(root, since));
}
