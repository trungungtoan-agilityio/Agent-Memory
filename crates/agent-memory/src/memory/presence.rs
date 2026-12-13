//! Who is working on what, across machines: each machine keeps one JSON file
//! on the branch `agentmem/presence` of the repository's remote (written with
//! git plumbing, so the working tree and the current branch are never touched)
//! and reads everyone else's. Opt-in: `"presence": { "enabled": true }`.

use super::store::{Store, WorkTouch};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

pub const BRANCH: &str = "agentmem/presence";
const LOCAL_REF: &str = "refs/agentmem/presence";
/// Entries older than this are ignored by readers and dropped by writers.
pub const STALE_MS: i64 = 2 * 3_600_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Work {
    pub path: String,
    pub kind: String, // edit | claim
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub branch: Option<String>,
    pub at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Presence {
    /// stable per machine and clone
    pub id: String,
    pub who: String,
    pub updated_at: i64,
    pub work: Vec<Work>,
}

fn git(root: &Path, args: &[&str], input: Option<&[u8]>) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.args(args)
        .current_dir(root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "agent-memory")
        .env("GIT_AUTHOR_EMAIL", "agent-memory@localhost")
        .env("GIT_COMMITTER_NAME", "agent-memory")
        .env("GIT_COMMITTER_EMAIL", "agent-memory@localhost")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    if let (Some(data), Some(mut stdin)) = (input, child.stdin.take()) {
        stdin.write_all(data).map_err(|e| e.to_string())?;
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(format!(
            "git {}: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// This machine's id for the repository: a hash of host, home and clone path.
pub fn machine_id(root: &Path) -> String {
    let host = std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_default();
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_default();
    let raw = format!("{host}|{home}|{}", root.display());
    sha1_smol::Sha1::from(raw.as_bytes()).digest().to_string()[..12].to_string()
}

/// `git config user.name`, else the machine id.
pub fn who(root: &Path, id: &str) -> String {
    git(root, &["config", "user.name"], None)
        .ok()
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| id.to_string())
}

/// This machine's active work in the repository, from the local sessions.
pub fn local_work(store: &Store, repo_key: &str, now: i64) -> Vec<Work> {
    let rows: Vec<WorkTouch> = store.active_work(repo_key, STALE_MS, now);
    let mut out: Vec<Work> = Vec::new();
    for r in rows {
        if out.iter().any(|w| w.path == r.path && w.kind == r.kind) {
            continue;
        }
        out.push(Work {
            path: r.path,
            kind: r.kind,
            note: r.note,
            branch: r.branch,
            at: r.at,
        });
    }
    out.truncate(100);
    out
}

/// Bring the remote presence branch into the local ref (no error when it does not exist yet).
pub fn fetch(root: &Path) -> Result<(), String> {
    match git(
        root,
        &[
            "fetch",
            "-q",
            "--no-tags",
            "origin",
            &format!("+refs/heads/{BRANCH}:{LOCAL_REF}"),
        ],
        None,
    ) {
        Ok(_) => Ok(()),
        Err(e) if e.contains("couldn't find remote ref") || e.contains("not our ref") => Ok(()),
        Err(e) => Err(e),
    }
}

fn read_ref(root: &Path) -> Vec<(String, String)> {
    // (file name, blob sha)
    git(root, &["ls-tree", LOCAL_REF], None)
        .map(|t| {
            t.lines()
                .filter_map(|l| {
                    let (meta, name) = l.split_once('\t')?;
                    Some((
                        name.to_string(),
                        meta.split_whitespace().nth(2)?.to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Everyone's presence from the local ref (call `fetch` first for fresh data).
pub fn read(root: &Path, now: i64) -> Vec<Presence> {
    read_ref(root)
        .into_iter()
        .filter(|(n, _)| n.ends_with(".json"))
        .filter_map(|(_, sha)| git(root, &["cat-file", "blob", &sha], None).ok())
        .filter_map(|t| serde_json::from_str::<Presence>(&t).ok())
        .map(|mut p| {
            p.work
                .retain(|w| w.kind == "claim" || now - w.at < STALE_MS);
            p
        })
        .filter(|p| now - p.updated_at < 24 * 3_600_000)
        .collect()
}

/// Write this machine's file onto the presence branch and push it, retrying
/// when someone else pushed in between.
pub fn publish(root: &Path, me: &Presence, now: i64) -> Result<(), String> {
    let mine = format!("{}.json", me.id);
    let body = serde_json::to_string_pretty(me).map_err(|e| e.to_string())?;
    for attempt in 0..3 {
        fetch(root)?;
        let parent = git(root, &["rev-parse", "--verify", "--quiet", LOCAL_REF], None).ok();
        let blob = git(
            root,
            &["hash-object", "-w", "--stdin"],
            Some(body.as_bytes()),
        )?;
        let mut lines: Vec<String> = Vec::new();
        for (name, sha) in read_ref(root) {
            if name == mine {
                continue;
            }
            // drop files nobody updated for a day
            let keep = git(root, &["cat-file", "blob", &sha], None)
                .ok()
                .and_then(|t| serde_json::from_str::<Presence>(&t).ok())
                .is_some_and(|p| now - p.updated_at < 24 * 3_600_000);
            if keep {
                lines.push(format!("100644 blob {sha}\t{name}"));
            }
        }
        lines.push(format!("100644 blob {blob}\t{mine}"));
        lines.sort_by(|a, b| a.split('\t').nth(1).cmp(&b.split('\t').nth(1)));
        let tree = git(
            root,
            &["mktree"],
            Some((lines.join("\n") + "\n").as_bytes()),
        )?;
        let msg = format!("presence {}", me.id);
        let commit = match &parent {
            Some(p) => git(root, &["commit-tree", &tree, "-p", p, "-m", &msg], None)?,
            None => git(root, &["commit-tree", &tree, "-m", &msg], None)?,
        };
        match git(
            root,
            &[
                "push",
                "-q",
                "origin",
                &format!("{commit}:refs/heads/{BRANCH}"),
            ],
            None,
        ) {
            Ok(_) => {
                git(root, &["update-ref", LOCAL_REF, &commit], None)?;
                return Ok(());
            }
            Err(e)
                if attempt < 2
                    && (e.contains("rejected")
                        || e.contains("non-fast-forward")
                        || e.contains("fetch first")) =>
            {
                continue
            }
            Err(e) => return Err(e),
        }
    }
    Err("presence: could not push after 3 tries".into())
}

/// Other machines' entries for one file (for the edit guard).
pub fn others_on<'a>(
    all: &'a [Presence],
    my_id: &str,
    path: &str,
) -> Vec<(&'a Presence, &'a Work)> {
    all.iter()
        .filter(|p| p.id != my_id)
        .flat_map(|p| {
            p.work
                .iter()
                .filter(move |w| w.path == path)
                .map(move |w| (p, w))
        })
        .collect()
}

pub fn format(all: &[Presence], my_id: &str, now: i64) -> String {
    let others: Vec<&Presence> = all
        .iter()
        .filter(|p| p.id != my_id && !p.work.is_empty())
        .collect();
    if others.is_empty() {
        return String::new();
    }
    let mut s = String::from("\n# Other machines (agentmem/presence)\n");
    for p in others {
        s.push_str(&format!(
            "## {} — updated {} min ago\n",
            p.who,
            ((now - p.updated_at) / 60_000).max(0)
        ));
        for w in p.work.iter().take(20) {
            s.push_str(&format!(
                "- {} {} (branch {}){}\n",
                if w.kind == "claim" {
                    "claimed"
                } else {
                    "edited"
                },
                w.path,
                w.branch.as_deref().unwrap_or("?"),
                w.note
                    .as_ref()
                    .map(|n| format!(" — {n}"))
                    .unwrap_or_default()
            ));
        }
    }
    s
}
