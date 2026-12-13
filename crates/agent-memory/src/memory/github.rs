//! GitHub pull requests and issues into the history.
//!
//! - A merged pull request marks the items of its branch merged (features) or
//!   fixed (bugs), or records one when the branch has none, and fixes the
//!   issues it closes (`Fixes #12`). Squash merges count: the pull request says
//!   which branch it was.
//! - Issues with the team's bug labels become bug items `#12 <title>`, kept in
//!   step with their state (open, fixed, won't fix).
//!
//! Credentials: `GITHUB_TOKEN` or `GH_TOKEN`, else `gh auth token`. Read only.

use super::history::{History, ItemDraft, Where};
use super::privacy::scrub;
use super::time::parse_iso;
use crate::code::git::repo_id;
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

pub struct GitHub {
    pub api: String,
    token: String,
    pub owner: String,
    pub repo: String,
}

/// `https://github.com/acme/shop.git` → ("acme", "shop").
pub fn owner_repo(id: &str) -> Option<(String, String)> {
    let rest = id.split_once("://").map(|(_, r)| r).unwrap_or(id);
    let mut parts = rest.trim_end_matches(".git").split('/');
    let _host = parts.next()?;
    let owner = parts.next()?.to_string();
    let repo = parts.next()?.to_string();
    (!owner.is_empty() && !repo.is_empty()).then_some((owner, repo))
}

fn token() -> Option<String> {
    for k in ["GITHUB_TOKEN", "GH_TOKEN"] {
        if let Some(t) = std::env::var(k).ok().filter(|t| !t.trim().is_empty()) {
            return Some(t.trim().to_string());
        }
    }
    let out = std::process::Command::new("gh")
        .args(["auth", "token"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let t = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !t.is_empty()).then_some(t)
}

impl GitHub {
    pub fn for_repo(root: &Path) -> Result<GitHub, String> {
        let id = repo_id(root);
        let (owner, repo) =
            owner_repo(&id).ok_or_else(|| format!("{id} is not a GitHub repository"))?;
        let token = token().ok_or(
            "no GitHub credentials: set GITHUB_TOKEN (or GH_TOKEN), or log in with `gh auth login`",
        )?;
        let api =
            std::env::var("GITHUB_API_URL").unwrap_or_else(|_| "https://api.github.com".into());
        Ok(GitHub {
            api: api.trim_end_matches('/').to_string(),
            token,
            owner,
            repo,
        })
    }

    pub fn with(api: &str, token: &str, owner: &str, repo: &str) -> GitHub {
        GitHub {
            api: api.trim_end_matches('/').into(),
            token: token.into(),
            owner: owner.into(),
            repo: repo.into(),
        }
    }

    fn get(&self, path: &str) -> Result<Value, String> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .build()
            .into();
        let url = format!("{}/repos/{}/{}/{}", self.api, self.owner, self.repo, path);
        let mut res = agent
            .get(&url)
            .header("authorization", &format!("Bearer {}", self.token))
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
            .header("user-agent", "agent-memory")
            .call()
            .map_err(|e| format!("GitHub: {e}"))?;
        let status = res.status().as_u16();
        let text = res.body_mut().read_to_string().unwrap_or_default();
        if status != 200 {
            let msg = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v["message"].as_str().map(String::from))
                .unwrap_or(text);
            return Err(format!("GitHub {status}: {msg}"));
        }
        serde_json::from_str(&text).map_err(|e| format!("GitHub: bad JSON: {e}"))
    }
}

#[derive(Debug, Default, serde::Serialize)]
pub struct SyncReport {
    pub pull_requests: usize,
    pub items_merged: usize,
    pub items_recorded: usize,
    pub issues_new: usize,
    pub issues_changed: usize,
    /// item ids that changed (to share in .agentmem)
    pub changed: Vec<i64>,
}

/// Issue numbers a pull request closes: "Fixes #12", "closes #3, resolves #4".
pub fn closing_refs(body: &str) -> Vec<i64> {
    let re = regex::Regex::new(r"(?i)\b(?:fix(?:e[sd])?|close[sd]?|resolve[sd]?)\s*:?\s+#(\d+)")
        .expect("regex");
    let mut out: Vec<i64> = re
        .captures_iter(body)
        .filter_map(|c| c[1].parse().ok())
        .collect();
    out.dedup();
    out
}

/// The ticket a branch names: `feat/ABC-123-x` → ABC-123, `fix/498-retry` → #498.
pub fn ticket_of(branch: &str) -> Option<String> {
    let last = branch.rsplit('/').next().unwrap_or(branch);
    let re = regex::Regex::new(r"^([A-Z][A-Z0-9]+-\d+|\d+)").expect("regex");
    let m = re.captures(last)?.get(1)?.as_str().to_string();
    Some(if m.chars().all(|c| c.is_ascii_digit()) {
        format!("#{m}")
    } else {
        m
    })
}

fn first_paragraph(body: &str, max: usize) -> String {
    let p = body
        .split("\n\n")
        .map(str::trim)
        .find(|p| !p.is_empty() && !p.starts_with("<!--"))
        .unwrap_or("");
    let p = scrub(p);
    if p.chars().count() > max {
        p.chars().take(max - 1).collect::<String>() + "…"
    } else {
        p
    }
}

fn state_file(home: &Path) -> std::path::PathBuf {
    home.join("github-sync.json")
}

fn load_state(home: &Path) -> Value {
    std::fs::read_to_string(state_file(home))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| json!({}))
}

fn save_state(home: &Path, v: &Value) {
    let _ = std::fs::write(
        state_file(home),
        serde_json::to_string_pretty(v).unwrap_or_default(),
    );
}

fn seen(h: &History, repo: &str, marker: &str) -> bool {
    h.db.query_row(
        "SELECT 1 FROM item_events e JOIN items i ON i.id = e.item_id WHERE i.repo_id = ? AND e.note LIKE ? LIMIT 1",
        rusqlite::params![repo, format!("%{marker}%")],
        |_| Ok(()),
    )
    .is_ok()
}

fn issue_item(h: &History, repo: &str, n: i64) -> Option<(i64, String)> {
    h.db.query_row(
        "SELECT id, status FROM items WHERE repo_id = ? AND kind = 'bug' AND deleted_at IS NULL AND title LIKE ? ORDER BY id LIMIT 1",
        rusqlite::params![repo, format!("#{n} %")],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .ok()
}

/// Bring merged pull requests and labelled issues into the history of the repository at `root`.
pub fn sync(
    h: &History,
    root: &Path,
    gh: &GitHub,
    home: &Path,
    bug_labels: &[String],
    now: i64,
) -> Result<SyncReport, String> {
    let repo = repo_id(root);
    let mut state = load_state(home);
    let mut r = SyncReport::default();
    let since_prs = state[&repo]["prs"].as_str().map(String::from);
    let since_issues = state[&repo]["issues"].as_str().map(String::from);
    let mut newest_pr = since_prs.clone();

    // pull requests, newest update first, until older than the last sync (at most 3 pages)
    'pages: for page in 1..=3 {
        let list = gh.get(&format!(
            "pulls?state=closed&sort=updated&direction=desc&per_page=50&page={page}"
        ))?;
        let Some(prs) = list.as_array() else { break };
        if prs.is_empty() {
            break;
        }
        for pr in prs {
            let updated = pr["updated_at"].as_str().unwrap_or("").to_string();
            if since_prs.as_deref().is_some_and(|s| updated.as_str() <= s) {
                break 'pages;
            }
            if newest_pr.as_deref().is_none_or(|n| updated.as_str() > n) {
                newest_pr = Some(updated.clone());
            }
            if pr["merged_at"].is_null() {
                continue;
            }
            let n = pr["number"].as_i64().unwrap_or(0);
            let marker = format!("[PR #{n}]");
            if seen(h, &repo, &marker) {
                continue;
            }
            r.pull_requests += 1;
            let branch = pr["head"]["ref"].as_str().unwrap_or("").to_string();
            let title = scrub(pr["title"].as_str().unwrap_or(""));
            let url = pr["html_url"].as_str().unwrap_or("");
            let body = pr["body"].as_str().unwrap_or("");
            let at = pr["merged_at"].as_str().and_then(parse_iso).unwrap_or(now);
            let w = Where {
                session_id: None,
                branch: Some(branch.clone()),
                commit: pr["merge_commit_sha"].as_str().map(String::from),
            };
            let ticket = ticket_of(&branch)
                .map(|t| format!(", ticket {t}"))
                .unwrap_or_default();
            let note = format!("{marker} merged: {title} ({url}{ticket})");
            let items: Vec<(i64, String)> = h
                .db
                .prepare("SELECT id, kind FROM items WHERE repo_id = ? AND branch = ? AND deleted_at IS NULL")
                .and_then(|mut st| st.query_map(rusqlite::params![repo, branch], |x| Ok((x.get(0)?, x.get(1)?)))?.collect())
                .unwrap_or_default();
            if items.is_empty() {
                let labels: Vec<&str> = pr["labels"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|l| l["name"].as_str()).collect())
                    .unwrap_or_default();
                let bug = ["fix/", "bugfix/", "hotfix/"]
                    .iter()
                    .any(|p| branch.starts_with(p))
                    || labels.iter().any(|l| bug_labels.iter().any(|b| b == l));
                let d = ItemDraft {
                    kind: if bug { "bug" } else { "feature" }.into(),
                    title: title.clone(),
                    status: if bug { "fixed" } else { "merged" }.into(),
                    summary: first_paragraph(body, 400),
                    feature: None,
                    details: json!({}),
                    files: Vec::new(),
                };
                let id = h.create(&repo, &d, &w, at).map_err(|e| e.to_string())?;
                h.update(id, None, &note, &[], None, &w, at)
                    .map_err(|e| e.to_string())?;
                r.items_recorded += 1;
                r.changed.push(id);
            } else {
                for (id, kind) in items {
                    let status = match kind.as_str() {
                        "feature" => Some("merged"),
                        "bug" => Some("fixed"),
                        _ => None,
                    };
                    h.update(id, status, &note, &[], None, &w, at)
                        .map_err(|e| e.to_string())?;
                    r.items_merged += 1;
                    r.changed.push(id);
                }
            }
            for k in closing_refs(body) {
                if let Some((id, status)) = issue_item(h, &repo, k) {
                    if status != "fixed" {
                        h.update(
                            id,
                            Some("fixed"),
                            &format!("{marker} fixes #{k}"),
                            &[],
                            None,
                            &w,
                            at,
                        )
                        .map_err(|e| e.to_string())?;
                        r.changed.push(id);
                    }
                }
            }
        }
    }

    // issues with a bug label (each label on its own: GitHub ANDs a list)
    let mut newest_issue = since_issues.clone();
    for label in bug_labels {
        let mut path = format!(
            "issues?state=all&labels={}&sort=updated&direction=asc&per_page=100",
            label.replace(' ', "%20")
        );
        if let Some(s) = &since_issues {
            path.push_str(&format!("&since={s}"));
        }
        let list = gh.get(&path)?;
        for issue in list.as_array().into_iter().flatten() {
            if issue.get("pull_request").is_some() {
                continue;
            }
            let updated = issue["updated_at"].as_str().unwrap_or("").to_string();
            if newest_issue.as_deref().is_none_or(|n| updated.as_str() > n) {
                newest_issue = Some(updated);
            }
            let n = issue["number"].as_i64().unwrap_or(0);
            let status = match (issue["state"].as_str(), issue["state_reason"].as_str()) {
                (Some("open"), _) => "open",
                (_, Some("not_planned")) => "wontfix",
                _ => "fixed",
            };
            let url = issue["html_url"].as_str().unwrap_or("");
            let w = Where::default();
            match issue_item(h, &repo, n) {
                Some((id, old)) => {
                    if old != status {
                        h.update(
                            id,
                            Some(status),
                            &format!("[issue #{n}] {status} on GitHub"),
                            &[],
                            None,
                            &w,
                            now,
                        )
                        .map_err(|e| e.to_string())?;
                        r.issues_changed += 1;
                        r.changed.push(id);
                    }
                }
                None => {
                    let body = issue["body"].as_str().unwrap_or("");
                    let symptom = first_paragraph(body, 800);
                    let d = ItemDraft {
                        kind: "bug".into(),
                        title: format!("#{n} {}", scrub(issue["title"].as_str().unwrap_or(""))),
                        status: status.into(),
                        summary: url.to_string(),
                        feature: None,
                        details: if symptom.is_empty() {
                            json!({})
                        } else {
                            json!({ "symptom": symptom })
                        },
                        files: Vec::new(),
                    };
                    let at = issue["created_at"]
                        .as_str()
                        .and_then(parse_iso)
                        .unwrap_or(now);
                    let id = h.create(&repo, &d, &w, at).map_err(|e| e.to_string())?;
                    r.issues_new += 1;
                    r.changed.push(id);
                }
            }
        }
    }

    let entry = json!({ "prs": newest_pr, "issues": newest_issue });
    if let Some(o) = state.as_object_mut() {
        o.insert(repo, entry);
    }
    save_state(home, &state);
    r.changed.sort();
    r.changed.dedup();
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs_tickets_and_names() {
        assert_eq!(
            closing_refs("Fixes #12. Also closes #3 and resolves: #4; see #9"),
            [12, 3, 4]
        );
        assert_eq!(ticket_of("feat/ABC-123-receipts"), Some("ABC-123".into()));
        assert_eq!(ticket_of("fix/498-webhook-retry"), Some("#498".into()));
        assert_eq!(ticket_of("main"), None);
        assert_eq!(
            owner_repo("https://github.com/acme/shop.git"),
            Some(("acme".into(), "shop".into()))
        );
    }
}
