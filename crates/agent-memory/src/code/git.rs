//! Small git helpers (shell out to git, like the TypeScript version).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The git top level holding a folder, or None outside a git working tree.
pub fn git_top_level(cwd: &Path) -> Option<PathBuf> {
    let top = git(cwd, &["rev-parse", "--show-toplevel"])?;
    std::fs::canonicalize(top.trim()).ok()
}

/// The working tree a folder belongs to: its git top level, or the folder itself.
pub fn repo_root(cwd: &Path) -> PathBuf {
    git_top_level(cwd)
        .unwrap_or_else(|| std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf()))
}

/// Same for every worktree of one clone: its shared git directory.
pub fn repo_key(root: &Path) -> PathBuf {
    match git(root, &["rev-parse", "--git-common-dir"]) {
        Some(common) => {
            let p = PathBuf::from(common.trim());
            let abs = if p.is_absolute() { p } else { root.join(p) };
            std::fs::canonicalize(abs).unwrap_or_else(|_| root.to_path_buf())
        }
        None => root.to_path_buf(),
    }
}

/// The origin URL without credentials or ".git", lowercased; else the repo key.
pub fn repo_id(root: &Path) -> String {
    if let Some(url) = git(root, &["remote", "get-url", "origin"]) {
        let mut u = url.trim().to_string();
        if let Some(rest) = u.strip_prefix("git@") {
            if let Some((host, path)) = rest.split_once(':') {
                u = format!("https://{host}/{path}");
            }
        }
        for scheme in ["https://", "http://"] {
            if let Some(rest) = u.strip_prefix(scheme) {
                if let Some((creds, host_path)) = rest.split_once('@') {
                    if !creds.contains('/') {
                        u = format!("{scheme}{host_path}");
                    }
                }
            }
        }
        return u.trim_end_matches(".git").to_lowercase();
    }
    repo_key(root).to_string_lossy().into_owned()
}

pub fn current_branch(root: &Path) -> Option<String> {
    let b = git(root, &["rev-parse", "--abbrev-ref", "HEAD"])?
        .trim()
        .to_string();
    (b != "HEAD" && !b.is_empty()).then_some(b)
}

pub fn head_commit(root: &Path) -> Option<String> {
    git(root, &["rev-parse", "HEAD"])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}
