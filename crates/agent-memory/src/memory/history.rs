//! Features, decisions and bugs with their steps, per repository. A port of
//! `src/history/history.ts`; records written to `.agentmem/` have the same
//! fields, order and formatting as the TypeScript ones.

use super::store::to_fts_query;
use super::time::{iso, parse_iso};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

pub const ITEM_KINDS: &[&str] = &["feature", "decision", "bug"];
pub(crate) const DONE: &[&str] = &["merged", "abandoned", "superseded", "fixed", "wontfix"];

pub fn statuses(kind: &str) -> &'static [&'static str] {
    match kind {
        "feature" => &["in_progress", "in_review", "merged", "abandoned"],
        "decision" => &["accepted", "superseded"],
        _ => &["open", "fixing", "fixed", "wontfix"],
    }
}

pub fn valid_status(kind: &str, status: &str) -> String {
    let s = statuses(kind);
    if s.contains(&status) {
        status.to_string()
    } else {
        s[0].to_string()
    }
}

/// Sortable unique id: time in base 36, then 10 random hex digits.
pub fn new_uid(now: i64) -> String {
    let mut n = now.max(0) as u64;
    let mut b36 = Vec::new();
    loop {
        b36.push(std::char::from_digit((n % 36) as u32, 36).unwrap());
        n /= 36;
        if n == 0 {
            break;
        }
    }
    let t: String = b36.into_iter().rev().collect();
    let random = {
        use std::hash::{BuildHasher, Hasher};
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_i64(now);
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
        );
        h.finish()
    };
    format!("{:0>9}{:010x}", t, random & 0xff_ffff_ffff)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Details {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasons: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alternatives: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symptom: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ItemDraft {
    pub kind: String,
    pub title: String,
    pub status: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub feature: Option<String>,
    /// Kept as raw JSON so key order matches what the compressor wrote.
    #[serde(default)]
    pub details: serde_json::Value,
    #[serde(default)]
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    pub id: i64,
    pub uid: String,
    pub repo_id: String,
    pub kind: String,
    pub title: String,
    pub status: String,
    pub feature: Option<String>,
    pub summary: String,
    pub details: serde_json::Value,
    pub files: Vec<String>,
    pub branch: Option<String>,
    pub commits: Vec<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub version: i64,
    pub pinned: bool,
    pub used_at: Option<i64>,
    pub deleted_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Step {
    pub uid: String,
    pub at: i64,
    pub status: Option<String>,
    pub note: String,
    pub branch: Option<String>,
    pub commit_sha: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Where {
    pub session_id: Option<String>,
    pub branch: Option<String>,
    pub commit: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CommitInfo {
    pub sha: String,
    pub subject: String,
    pub author: String,
    pub at: i64,
    pub merged_branch: Option<String>,
    pub pr: Option<i64>,
    pub files: Vec<String>,
}

/// An item as stored in `.agentmem/history/<uid>/item.json` (field order matters).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ItemRecord {
    pub uid: String,
    pub kind: String,
    pub title: String,
    pub status: String,
    #[serde(default)]
    pub feature: Option<String>,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub details: serde_json::Value,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub commits: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<i64>,
    #[serde(default)]
    pub deleted_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing)]
    pub steps: Vec<StepRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StepRecord {
    pub uid: String,
    pub at: String,
    pub status: Option<String>,
    #[serde(default)]
    pub note: String,
    pub branch: Option<String>,
    pub commit: Option<String>,
}

fn json_list(v: Option<String>) -> Vec<String> {
    v.and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub(crate) fn item_from(r: &Row) -> rusqlite::Result<Item> {
    Ok(Item {
        id: r.get("id")?,
        uid: r.get::<_, Option<String>>("uid")?.unwrap_or_default(),
        repo_id: r.get("repo_id")?,
        kind: r.get("kind")?,
        title: r.get("title")?,
        status: r.get("status")?,
        feature: r.get("feature")?,
        summary: r.get("summary")?,
        details: r
            .get::<_, String>("details")
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(serde_json::json!({})),
        files: json_list(r.get("files")?),
        branch: r.get("branch")?,
        commits: json_list(r.get("commits")?),
        created_at: r.get("created_at")?,
        updated_at: r.get("updated_at")?,
        version: r.get("version")?,
        pinned: r.get::<_, i64>("pinned")? == 1,
        used_at: r.get("used_at")?,
        deleted_at: r.get("deleted_at")?,
    })
}

pub struct History<'a> {
    pub db: &'a Connection,
}

impl<'a> History<'a> {
    pub fn new(db: &'a Connection) -> History<'a> {
        History { db }
    }

    fn event(
        &self,
        item: i64,
        status: Option<&str>,
        note: &str,
        w: &Where,
        now: i64,
        uid: Option<&str>,
    ) -> rusqlite::Result<()> {
        let uid = uid.map(String::from).unwrap_or_else(|| new_uid(now));
        self.db.execute(
            "INSERT OR IGNORE INTO item_events (item_id, at, status, note, session_id, branch, commit_sha, uid) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            params![item, now, status, note, w.session_id, w.branch, w.commit, uid],
        )?;
        Ok(())
    }

    pub fn create(
        &self,
        repo_id: &str,
        d: &ItemDraft,
        w: &Where,
        now: i64,
    ) -> rusqlite::Result<i64> {
        let status = valid_status(&d.kind, &d.status);
        let commits: Vec<&String> = w.commit.iter().collect();
        let details = if d.details.is_object() {
            d.details.to_string()
        } else {
            "{}".into()
        };
        self.db.execute(
            "INSERT INTO items (repo_id, kind, title, status, feature, summary, details, files, branch, commits, created_at, updated_at, uid)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                repo_id,
                d.kind,
                d.title,
                status,
                d.feature,
                d.summary,
                details,
                serde_json::to_string(&d.files).unwrap_or_default(),
                w.branch,
                serde_json::to_string(&commits).unwrap_or_default(),
                now,
                now,
                new_uid(now)
            ],
        )?;
        let id = self.db.last_insert_rowid();
        self.event(
            id,
            Some(&status),
            if d.summary.is_empty() {
                "created"
            } else {
                &d.summary
            },
            w,
            now,
            None,
        )?;
        Ok(id)
    }

    pub fn get(&self, id: i64) -> Option<Item> {
        self.db
            .query_row("SELECT * FROM items WHERE id = ?", [id], item_from)
            .optional()
            .ok()
            .flatten()
    }

    pub fn by_uid(&self, uid: &str) -> Option<Item> {
        self.db
            .query_row("SELECT * FROM items WHERE uid = ?", [uid], item_from)
            .optional()
            .ok()
            .flatten()
    }

    /// A step: status change and/or note; merges files and commits; version +1.
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &self,
        id: i64,
        status: Option<&str>,
        note: &str,
        files: &[String],
        feature: Option<&str>,
        w: &Where,
        now: i64,
    ) -> rusqlite::Result<bool> {
        let Some(item) = self.get(id) else {
            return Ok(false);
        };
        let new_status = match status {
            Some(s) if !s.is_empty() => valid_status(&item.kind, s),
            _ => item.status.clone(),
        };
        let mut all_files = item.files.clone();
        for f in files {
            if !all_files.contains(f) {
                all_files.push(f.clone());
            }
        }
        let mut commits = item.commits.clone();
        if let Some(c) = &w.commit {
            if !commits.contains(c) {
                commits.push(c.clone());
            }
        }
        self.db.execute(
            "UPDATE items SET status = ?, files = ?, commits = ?, feature = COALESCE(feature, ?), branch = COALESCE(branch, ?), updated_at = ?, version = version + 1 WHERE id = ?",
            params![new_status, serde_json::to_string(&all_files).unwrap_or_default(), serde_json::to_string(&commits).unwrap_or_default(), feature, w.branch, now, id],
        )?;
        let changed = (new_status != item.status).then_some(new_status.as_str());
        self.event(id, changed, note, w, now, None)?;
        Ok(true)
    }

    fn query(&self, sql: &str, args: Vec<rusqlite::types::Value>) -> Vec<Item> {
        self.db
            .prepare(sql)
            .and_then(|mut st| st.query_map(params_from_iter(args), item_from)?.collect())
            .unwrap_or_default()
    }

    /// Items in progress plus accepted decisions: what the compressor may update.
    pub fn open(&self, repo_id: &str, limit: i64) -> Vec<Item> {
        let mut args: Vec<rusqlite::types::Value> = vec![repo_id.to_string().into()];
        args.extend(
            DONE.iter()
                .map(|d| rusqlite::types::Value::from(d.to_string())),
        );
        args.push(limit.into());
        self.query(
            &format!(
                "SELECT * FROM items WHERE repo_id = ? AND deleted_at IS NULL AND (status NOT IN ({}) OR (kind = 'decision' AND status = 'accepted')) ORDER BY updated_at DESC LIMIT ?",
                vec!["?"; DONE.len()].join(",")
            ),
            args,
        )
    }

    pub fn all(&self, repo_id: &str) -> Vec<Item> {
        self.query(
            "SELECT * FROM items WHERE repo_id = ? ORDER BY id",
            vec![repo_id.to_string().into()],
        )
    }

    pub fn pinned(&self, repo_id: &str) -> Vec<Item> {
        self.query("SELECT * FROM items WHERE repo_id = ? AND pinned = 1 AND deleted_at IS NULL ORDER BY updated_at DESC", vec![repo_id.to_string().into()])
    }

    pub fn list(
        &self,
        repo_id: &str,
        kind: Option<&str>,
        status: Option<&str>,
        feature: Option<&str>,
        query: Option<&str>,
        limit: i64,
    ) -> Vec<Item> {
        let mut wh = vec![
            "i.repo_id = ?".to_string(),
            "i.deleted_at IS NULL".to_string(),
        ];
        let mut args: Vec<rusqlite::types::Value> = vec![repo_id.to_string().into()];
        for (col, v) in [("kind", kind), ("status", status), ("feature", feature)] {
            if let Some(v) = v.filter(|v| !v.is_empty()) {
                wh.push(format!("i.{col} = ?"));
                args.push(v.to_string().into());
            }
        }
        let fts = query.map(to_fts_query).unwrap_or_default();
        let sql = if fts.is_empty() {
            format!(
                "SELECT i.* FROM items i WHERE {} ORDER BY i.updated_at DESC LIMIT ?",
                wh.join(" AND ")
            )
        } else {
            args.insert(0, fts.into());
            format!("SELECT i.* FROM items_fts f JOIN items i ON i.id = f.rowid WHERE items_fts MATCH ? AND {} ORDER BY bm25(items_fts) LIMIT ?", wh.join(" AND "))
        };
        args.push(limit.into());
        self.query(&sql, args)
    }

    pub fn steps(&self, item: i64) -> Vec<Step> {
        self.db
            .prepare_cached("SELECT uid, at, status, note, branch, commit_sha FROM item_events WHERE item_id = ? ORDER BY at, id")
            .and_then(|mut st| {
                st.query_map([item], |r| {
                    Ok(Step { uid: r.get::<_, Option<String>>(0)?.unwrap_or_default(), at: r.get(1)?, status: r.get(2)?, note: r.get(3)?, branch: r.get(4)?, commit_sha: r.get(5)? })
                })?
                .collect()
            })
            .unwrap_or_default()
    }

    /// Bring in an item shared by someone else: higher version wins (same version:
    /// the later update); steps are merged by their ids.
    pub fn import_record(&self, repo_id: &str, rec: &ItemRecord) -> rusqlite::Result<bool> {
        if rec.uid.is_empty() || rec.title.is_empty() || !ITEM_KINDS.contains(&rec.kind.as_str()) {
            return Ok(false);
        }
        let updated = parse_iso(&rec.updated_at).unwrap_or_else(super::store::now_ms);
        let created = parse_iso(&rec.created_at).unwrap_or(updated);
        let version = rec.version.unwrap_or(1);
        let deleted = rec.deleted_at.as_deref().and_then(parse_iso);
        let details = if rec.details.is_object() {
            rec.details.to_string()
        } else {
            "{}".into()
        };
        let status = valid_status(&rec.kind, &rec.status);
        let files = serde_json::to_string(&rec.files).unwrap_or_default();
        let commits = serde_json::to_string(&rec.commits).unwrap_or_default();
        let mut changed = false;
        let item = match self.by_uid(&rec.uid) {
            None => {
                self.db.execute(
                    "INSERT INTO items (repo_id, kind, title, status, feature, summary, details, files, branch, commits, version, deleted_at, created_at, updated_at, uid)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    params![repo_id, rec.kind, rec.title, status, rec.feature, rec.summary, details, files, rec.branch, commits, version, deleted, created, updated, rec.uid],
                )?;
                changed = true;
                self.by_uid(&rec.uid).expect("just inserted")
            }
            Some(item) => {
                if version > item.version || (version == item.version && updated > item.updated_at)
                {
                    self.db.execute(
                        "UPDATE items SET title = ?, status = ?, feature = ?, summary = ?, details = ?, files = ?, branch = ?, commits = ?, version = ?, deleted_at = ?, updated_at = ? WHERE id = ?",
                        params![rec.title, status, rec.feature, rec.summary, details, files, rec.branch, commits, version, deleted, updated, item.id],
                    )?;
                    changed = true;
                }
                item
            }
        };
        for s in &rec.steps {
            if s.uid.is_empty() {
                continue;
            }
            let exists: bool = self
                .db
                .query_row("SELECT 1 FROM item_events WHERE uid = ?", [&s.uid], |_| {
                    Ok(true)
                })
                .optional()?
                .unwrap_or(false);
            if exists {
                continue;
            }
            let w = Where {
                session_id: None,
                branch: s.branch.clone(),
                commit: s.commit.clone(),
            };
            self.event(
                item.id,
                s.status.as_deref(),
                &s.note,
                &w,
                parse_iso(&s.at).unwrap_or(updated),
                Some(&s.uid),
            )?;
            changed = true;
        }
        Ok(changed)
    }

    pub fn to_record(&self, it: &Item) -> ItemRecord {
        ItemRecord {
            uid: it.uid.clone(),
            kind: it.kind.clone(),
            title: it.title.clone(),
            status: it.status.clone(),
            feature: it.feature.clone(),
            summary: it.summary.clone(),
            details: it.details.clone(),
            files: it.files.clone(),
            branch: it.branch.clone(),
            commits: it.commits.clone(),
            version: Some(it.version),
            deleted_at: Some(it.deleted_at.map(iso)).flatten(),
            created_at: iso(it.created_at),
            updated_at: iso(it.updated_at),
            steps: self
                .steps(it.id)
                .into_iter()
                .map(|s| StepRecord {
                    uid: s.uid,
                    at: iso(s.at),
                    status: s.status,
                    note: s.note,
                    branch: s.branch,
                    commit: s.commit_sha,
                })
                .collect(),
        }
    }

    // ---- git ---------------------------------------------------------------------

    pub fn last_commit_at(&self, repo_id: &str) -> i64 {
        self.db
            .query_row(
                "SELECT COALESCE(MAX(at), 0) FROM commits WHERE repo_id = ?",
                [repo_id],
                |r| r.get(0),
            )
            .unwrap_or(0)
    }

    /// Store new default-branch commits; a merge naming a branch closes its items.
    pub fn add_commits(
        &self,
        repo_id: &str,
        commits: &[CommitInfo],
        now: i64,
    ) -> rusqlite::Result<(usize, usize, Vec<i64>)> {
        let (mut added, mut merged, mut changed) = (0, 0, Vec::new());
        for c in commits {
            let n = self.db.execute(
                "INSERT OR IGNORE INTO commits (repo_id, sha, subject, author, at, merged_branch, pr, files) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                params![repo_id, c.sha, c.subject, c.author, c.at, c.merged_branch, c.pr, serde_json::to_string(&c.files).unwrap_or_default()],
            )?;
            if n == 0 {
                continue;
            }
            added += 1;
            let Some(branch) = &c.merged_branch else {
                continue;
            };
            let items = self.query(
                "SELECT * FROM items WHERE repo_id = ? AND branch = ? AND deleted_at IS NULL AND status IN ('in_progress','in_review','open','fixing')",
                vec![repo_id.to_string().into(), branch.clone().into()],
            );
            for it in items {
                let status = match it.kind.as_str() {
                    "feature" => "merged".to_string(),
                    "bug" => "fixed".to_string(),
                    _ => it.status.clone(),
                };
                let note = format!(
                    "merged: {}{}",
                    c.subject,
                    c.pr.map(|p| format!(" (#{p})")).unwrap_or_default()
                );
                self.update(
                    it.id,
                    Some(&status),
                    &note,
                    &[],
                    None,
                    &Where {
                        commit: Some(c.sha.clone()),
                        ..Default::default()
                    },
                    now,
                )?;
                merged += 1;
                changed.push(it.id);
            }
        }
        Ok((added, merged, changed))
    }
}

// ---- text (identical to the TypeScript formatters) -----------------------------

fn day(ms: i64) -> String {
    iso(ms)[..10].to_string()
}

fn detail_lines(it: &Item) -> Vec<String> {
    let get = |k: &str| {
        it.details
            .get(k)
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .filter(|s| !s.trim().is_empty())
    };
    let pairs: Vec<(&str, &str)> = match it.kind.as_str() {
        "decision" => vec![
            ("Context", "context"),
            ("Decision", "decision"),
            ("Why", "reasons"),
            ("Alternatives", "alternatives"),
        ],
        "bug" => vec![
            ("Symptom", "symptom"),
            ("Cause", "cause"),
            ("Fix", "fix"),
            ("Test", "test"),
        ],
        _ => vec![("Context", "context")],
    };
    pairs
        .into_iter()
        .filter_map(|(label, key)| get(key).map(|v| format!("{label}: {v}")))
        .collect()
}

pub fn format_items(items: &[Item], history: Option<&History>, with_steps: bool) -> String {
    if items.is_empty() {
        return "No history yet.".into();
    }
    items
        .iter()
        .map(|it| {
            let mut meta: Vec<String> = Vec::new();
            if let Some(f) = &it.feature {
                meta.push(format!("feature {f}"));
            }
            if let Some(b) = &it.branch {
                meta.push(format!("branch {b}"));
            }
            if !it.commits.is_empty() {
                meta.push(format!(
                    "commits {}",
                    it.commits
                        .iter()
                        .map(|c| c.chars().take(7).collect::<String>())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            meta.push(format!("updated {}", day(it.updated_at)));
            let mut out = vec![
                format!("## #{} [{}, {}] {}", it.id, it.kind, it.status, it.title),
                meta.join(" · "),
            ];
            if !it.summary.is_empty() {
                out.push(it.summary.clone());
            }
            out.extend(detail_lines(it));
            if !it.files.is_empty() {
                out.push(format!(
                    "Files: {}",
                    it.files
                        .iter()
                        .take(10)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            if let (true, Some(h)) = (with_steps, history) {
                let steps = h.steps(it.id);
                if !steps.is_empty() {
                    out.push(format!(
                        "Steps:\n{}",
                        steps
                            .iter()
                            .map(|s| format!(
                                "- {}{} {}{}",
                                day(s.at),
                                s.status
                                    .as_ref()
                                    .map(|x| format!(" → {x}"))
                                    .unwrap_or_default(),
                                s.note,
                                s.commit_sha
                                    .as_ref()
                                    .map(|c| format!(
                                        " ({})",
                                        c.chars().take(7).collect::<String>()
                                    ))
                                    .unwrap_or_default()
                            ))
                            .collect::<Vec<_>>()
                            .join("\n")
                    ));
                }
            }
            out.join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub fn export_markdown(h: &History, repo_id: &str) -> Vec<(&'static str, String)> {
    let doc = |kind: &str, title: &str| {
        let items = h.list(repo_id, Some(kind), None, None, None, 10_000);
        let body = format_items(&items, Some(h), true)
            .lines()
            .map(|l| {
                if let Some(r) = l.strip_prefix("## ") {
                    format!("### {r}")
                } else {
                    l.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        format!("# {title}\n\n_Generated by agent-memory from {repo_id}. Do not edit by hand._\n\n{body}\n")
    };
    vec![
        ("FEATURES.md", doc("feature", "Features")),
        ("DECISIONS.md", doc("decision", "Decisions")),
        ("BUGS.md", doc("bug", "Bugs")),
    ]
}
