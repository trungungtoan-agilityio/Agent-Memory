//! Features, decisions and bugs written by a person (CLI) or asked for by an
//! agent (MCP `record`), not guessed by the compressor. Text is scrubbed of
//! secrets; with `.agentmem/` the item is shared at once.

use super::history::{statuses, valid_status, History, Item, ItemDraft, Where, ITEM_KINDS};
use super::privacy::scrub;
use super::team::{By, TeamFiles};
use crate::code::git::{current_branch, repo_id};
use serde_json::{Map, Value};
use std::path::Path;

/// The detail fields each kind keeps.
pub fn detail_keys(kind: &str) -> &'static [&'static str] {
    match kind {
        "decision" => &["context", "decision", "reasons", "alternatives"],
        "bug" => &["symptom", "cause", "fix", "test"],
        _ => &[],
    }
}

#[derive(Debug, Clone, Default)]
pub struct NewItem {
    pub kind: String,
    pub title: String,
    pub status: Option<String>,
    pub summary: String,
    pub feature: Option<String>,
    pub details: Map<String, Value>,
    pub files: Vec<String>,
}

pub enum Recorded {
    Created(Item),
    /// An item of the same kind and title exists; nothing was written.
    Duplicate(Item),
}

fn norm(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// An item of this repository by `#id`, id, uid, or exact title (live items only for titles).
pub fn find(h: &History, repo: &str, target: &str) -> Option<Item> {
    let t = target.trim();
    if let Ok(id) = t.trim_start_matches('#').parse::<i64>() {
        if let Some(it) = h.get(id).filter(|it| it.repo_id == repo) {
            return Some(it);
        }
    }
    if let Some(it) = h.by_uid(t).filter(|it| it.repo_id == repo) {
        return Some(it);
    }
    let want = norm(t);
    h.all(repo)
        .into_iter()
        .rev()
        .find(|it| it.deleted_at.is_none() && norm(&it.title) == want)
}

fn share(h: &History, root: &Path, by: By, id: i64) {
    let team = TeamFiles::new(root);
    if team.enabled() {
        team.export_from(h, &repo_id(root), Some(&[id]), by);
    }
}

fn place(root: &Path, session: Option<&str>) -> Where {
    Where {
        session_id: session.map(String::from),
        branch: current_branch(root),
        commit: None,
    }
}

/// Record a new item in the repository at `root` (`by` decides where it is shared). `force` records it even
/// when one with the same kind and title exists.
pub fn create(
    h: &History,
    root: &Path,
    by: By,
    n: &NewItem,
    session: Option<&str>,
    force: bool,
    now: i64,
) -> Result<Recorded, String> {
    if !ITEM_KINDS.contains(&n.kind.as_str()) {
        return Err(format!("kind must be one of {}", ITEM_KINDS.join(", ")));
    }
    let title = scrub(n.title.trim());
    if title.is_empty() {
        return Err("a title is required".into());
    }
    if let Some(s) = n.status.as_deref() {
        if !statuses(&n.kind).contains(&s) {
            return Err(format!(
                "status of a {} is one of {}",
                n.kind,
                statuses(&n.kind).join(", ")
            ));
        }
    }
    let repo = repo_id(root);
    if !force {
        let want = norm(&title);
        if let Some(it) = h
            .all(&repo)
            .into_iter()
            .find(|it| it.deleted_at.is_none() && it.kind == n.kind && norm(&it.title) == want)
        {
            return Ok(Recorded::Duplicate(it));
        }
    }
    let keys = detail_keys(&n.kind);
    let mut details = Map::new();
    for k in keys {
        if let Some(v) = n.details.get(*k).and_then(|v| v.as_str()) {
            if !v.trim().is_empty() {
                details.insert(k.to_string(), Value::String(scrub(v.trim())));
            }
        }
    }
    if let Some(k) = n.details.keys().find(|k| !keys.contains(&k.as_str())) {
        return Err(format!(
            "a {} has no field {k} (fields: {})",
            n.kind,
            if keys.is_empty() {
                "none; use the summary".to_string()
            } else {
                keys.join(", ")
            }
        ));
    }
    let draft = ItemDraft {
        kind: n.kind.clone(),
        title,
        status: valid_status(&n.kind, n.status.as_deref().unwrap_or("")),
        summary: scrub(n.summary.trim()),
        feature: n.feature.clone().filter(|f| !f.is_empty()),
        details: Value::Object(details),
        files: n.files.clone(),
    };
    let id = h
        .create(&repo, &draft, &place(root, session), now)
        .map_err(|e| e.to_string())?;
    share(h, root, by, id);
    Ok(Recorded::Created(h.get(id).ok_or("item vanished")?))
}

/// A step on an existing item: a new status and/or a note, and files.
#[allow(clippy::too_many_arguments)]
pub fn update(
    h: &History,
    root: &Path,
    by: By,
    target: &str,
    status: Option<&str>,
    note: &str,
    files: &[String],
    session: Option<&str>,
    now: i64,
) -> Result<Item, String> {
    let repo = repo_id(root);
    let it =
        find(h, &repo, target).ok_or_else(|| format!("no item {target} in this repository"))?;
    if let Some(s) = status {
        if !statuses(&it.kind).contains(&s) {
            return Err(format!(
                "status of a {} is one of {}",
                it.kind,
                statuses(&it.kind).join(", ")
            ));
        }
    }
    if status.is_none() && note.trim().is_empty() && files.is_empty() {
        return Err("nothing to change: give a status, a note or files".into());
    }
    let note = scrub(note.trim());
    let note = if note.is_empty() {
        status.map(|s| format!("status: {s}")).unwrap_or_default()
    } else {
        note
    };
    h.update(
        it.id,
        status,
        &note,
        files,
        None,
        &place(root, session),
        now,
    )
    .map_err(|e| e.to_string())?;
    share(h, root, by, it.id);
    h.get(it.id).ok_or_else(|| "item vanished".into())
}
