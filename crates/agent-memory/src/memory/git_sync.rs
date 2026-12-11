//! New default-branch commits into the history. A port of `git-sync.ts`.

use super::history::{CommitInfo, History};
use crate::code::git::{git, repo_id};
use std::path::Path;

/// What a commit subject says it merged: a PR number and/or a branch.
pub fn merged_from(subject: &str) -> (Option<String>, Option<i64>) {
    if let Some(rest) = subject.strip_prefix("Merge pull request #") {
        let (num, tail) = rest.split_once(' ').unwrap_or((rest, ""));
        if let (Ok(pr), Some(from)) = (num.parse::<i64>(), tail.strip_prefix("from ")) {
            let branch = from
                .split_whitespace()
                .next()
                .unwrap_or("")
                .split_once('/')
                .map(|(_, b)| b.to_string());
            if branch.is_some() {
                return (branch, Some(pr));
            }
        }
    }
    for p in ["Merge branch '", "Merge remote-tracking branch '"] {
        if let Some(rest) = subject.strip_prefix(p) {
            if let Some((b, _)) = rest.split_once('\'') {
                return (
                    Some(b.strip_prefix("origin/").unwrap_or(b).to_string()),
                    None,
                );
            }
        }
    }
    // GitLab style: "Merge branch x/y into main" / "Merged in x/y into main"
    let lower = subject.to_lowercase();
    if lower.starts_with("merge") && lower.contains(" into ") {
        if let Some(word) = subject
            .split_whitespace()
            .skip(1)
            .find(|w| w.contains('/') && !w.starts_with('\''))
        {
            return (Some(word.to_string()), None);
        }
    }
    // squash merge on GitHub: "Subject (#123)"
    if let Some(open) = subject
        .trim_end()
        .strip_suffix(')')
        .and_then(|s| s.rfind("(#").map(|i| &s[i + 2..]))
    {
        if let Ok(pr) = open.parse::<i64>() {
            return (None, Some(pr));
        }
    }
    (None, None)
}

pub fn default_branch(root: &Path) -> Option<String> {
    if let Some(r) = git(
        root,
        &["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"],
    ) {
        return Some(r.trim().trim_start_matches("refs/remotes/").to_string());
    }
    ["main", "master"]
        .iter()
        .find(|b| git(root, &["rev-parse", "--verify", "--quiet", b]).is_some())
        .map(|b| b.to_string())
}

/// First-parent commits of the default branch newer than `since_ms`, oldest first.
pub fn read_commits(root: &Path, since_ms: i64, max: usize) -> Vec<CommitInfo> {
    let branch = default_branch(root).unwrap_or_else(|| "HEAD".into());
    let since = format!("--since=@{}", since_ms / 1000 + 1);
    let n = format!("-n{max}");
    let Some(out) = git(
        root,
        &[
            "log",
            &branch,
            "--first-parent",
            "--diff-merges=first-parent",
            &since,
            &n,
            "--name-only",
            "--format=%x1e%H%x1f%s%x1f%an%x1f%ct",
        ],
    ) else {
        return Vec::new();
    };
    let mut commits: Vec<CommitInfo> = out
        .split('\u{1e}')
        .filter_map(|rec| {
            let lines: Vec<&str> = rec.lines().filter(|l| !l.trim().is_empty()).collect();
            let mut f = lines.first()?.split('\u{1f}');
            let (sha, subject, author, ct) = (
                f.next()?,
                f.next()?,
                f.next().unwrap_or(""),
                f.next().unwrap_or("0"),
            );
            let (merged_branch, pr) = merged_from(subject);
            Some(CommitInfo {
                sha: sha.into(),
                subject: subject.into(),
                author: author.into(),
                at: ct.parse::<i64>().unwrap_or(0) * 1000,
                merged_branch,
                pr,
                files: lines[1..].iter().map(|s| s.to_string()).collect(),
            })
        })
        .collect();
    commits.reverse();
    commits
}

/// Read new commits (first run: last 90 days). Returns (added, merged, changed item ids).
pub fn sync_repo(h: &History, root: &Path, now: i64) -> (usize, usize, Vec<i64>) {
    let id = repo_id(root);
    let last = h.last_commit_at(&id);
    let since = if last > 0 {
        last
    } else {
        now - 90 * 86_400_000
    };
    h.add_commits(&id, &read_commits(root, since, 500), now)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_merge_subjects() {
        assert_eq!(
            merged_from("Merge pull request #12 from acme/feat/receipts-pdf"),
            (Some("feat/receipts-pdf".into()), Some(12))
        );
        assert_eq!(
            merged_from("Merge branch 'fix/42-rounding'"),
            (Some("fix/42-rounding".into()), None)
        );
        assert_eq!(
            merged_from("Add receipt PDF export (#13)"),
            (None, Some(13))
        );
        assert_eq!(merged_from("plain commit"), (None, None));
    }
}
