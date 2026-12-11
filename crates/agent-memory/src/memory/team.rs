//! The team's shared memory in `<repo>/.agentmem/`. A port of
//! `src/history/team.ts` writing byte-identical files.

use super::history::{History, ItemRecord, StepRecord};
use crate::code::features::Label;
use indexmap::IndexMap;
use std::path::{Path, PathBuf};

pub const TEAM_DIR: &str = ".agentmem";

const README: &str = "# .agentmem — shared memory of this repository

Written by [agent-memory](https://github.com/trungungtoan-agilityio/Agent-Memory) and read back on every machine.
Commit these files with your work; review them in pull requests like code.

- `glossary.yml`: words people use (Vietnamese, product terms) → words in the code. Edit freely: `phiếu thu: receipt, payment receipt`.
- `features.json`: names, other names and a one-line summary of each feature of the code map. Edit freely.
- `history/<id>/item.json`: a feature, decision or bug; `history/<id>/steps/*.json`: its steps. Written by agent-memory.
- `inbox/<id>/…`: items the agents wrote while `team.review` is true in `config.json`. Nobody else reads them until accepted: `agent-memory review`, `review accept <id>|all`, `review reject <id>`.
- `config.json`: the team's settings (optional).
";

/// JSON like `JSON.stringify(v, null, 2) + "\n"`.
fn pretty<T: serde::Serialize>(v: &T) -> String {
    format!("{}\n", serde_json::to_string_pretty(v).unwrap_or_default())
}

pub struct TeamFiles {
    pub root: PathBuf,
    pub dir: PathBuf,
    /// Items written by agents wait in `inbox/` until a person accepts them.
    pub review: bool,
    /// Longest text kept in a shared field (summary, a detail, a step note).
    pub max_text: usize,
}

/// Who asked for a write: a person's command goes straight to `history/`;
/// an agent's goes to `inbox/` when the team reviews.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    Person,
    Agent,
}

/// One item waiting in the inbox.
#[derive(Debug, Clone)]
pub struct Pending {
    pub record: ItemRecord,
    /// Already in `history/` (this is a newer version), or a new item.
    pub update: bool,
    /// A live shared item of the same kind and title, if any (a likely duplicate).
    pub same_as: Option<String>,
}

fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn norm(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

impl TeamFiles {
    pub fn new(root: &Path) -> TeamFiles {
        let dir = root.join(TEAM_DIR);
        let config: serde_json::Value = std::fs::read_to_string(dir.join("config.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        TeamFiles {
            root: root.to_path_buf(),
            review: config["team"]["review"].as_bool().unwrap_or(false),
            max_text: config["team"]["maxText"].as_u64().unwrap_or(4000).max(200) as usize,
            dir,
        }
    }

    pub fn enabled(&self) -> bool {
        self.dir.exists()
    }

    pub fn init(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(self.dir.join("history"))?;
        let readme = self.dir.join("README.md");
        if !readme.exists() {
            std::fs::write(readme, README)?;
        }
        Ok(())
    }

    pub fn read_features(&self) -> IndexMap<String, Label> {
        std::fs::read_to_string(self.dir.join("features.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    /// Merge labels into features.json, keys sorted (small diffs).
    pub fn write_features(&self, labels: &IndexMap<String, Label>) -> std::io::Result<()> {
        let mut merged = self.read_features();
        for (k, v) in labels {
            merged.insert(k.clone(), v.clone());
        }
        merged.sort_keys();
        std::fs::write(self.dir.join("features.json"), pretty(&merged))
    }

    /// Long text cut to `max_text`; a title to 200 characters.
    fn bounded(&self, rec: &ItemRecord) -> ItemRecord {
        let mut r = rec.clone();
        r.title = cut(&r.title, 200);
        r.summary = cut(&r.summary, self.max_text);
        if let Some(o) = r.details.as_object_mut() {
            for v in o.values_mut() {
                if let Some(t) = v.as_str() {
                    *v = serde_json::Value::String(cut(t, self.max_text));
                }
            }
        }
        for st in &mut r.steps {
            st.note = cut(&st.note, self.max_text);
        }
        r
    }

    /// Write an item and its new steps to `history/`. A newer item.json on disk is kept.
    pub fn write_item(&self, rec: &ItemRecord) -> std::io::Result<bool> {
        let ok = self.write_in("history", rec)?;
        // accepted: drop what waited in the inbox
        let _ = std::fs::remove_dir_all(self.dir.join("inbox").join(&rec.uid));
        Ok(ok)
    }

    /// Write an item where `by` puts it.
    pub fn write_by(&self, rec: &ItemRecord, by: By) -> std::io::Result<bool> {
        if by == By::Agent && self.review {
            let shared = self.dir.join("history").join(&rec.uid).join("item.json");
            let same =
                std::fs::read_to_string(shared).is_ok_and(|t| t == pretty(&self.bounded(rec)));
            if same {
                return Ok(false); // nothing new to review
            }
            self.write_in("inbox", rec)
        } else {
            self.write_item(rec)
        }
    }

    fn write_in(&self, folder: &str, rec: &ItemRecord) -> std::io::Result<bool> {
        let rec = &self.bounded(rec);
        let dir = self.dir.join(folder).join(&rec.uid);
        std::fs::create_dir_all(dir.join("steps"))?;
        let file = dir.join("item.json");
        let body = pretty(rec);
        let mut same = false;
        if let Ok(current) = std::fs::read_to_string(&file) {
            same = current == body;
            if !same {
                if let Ok(theirs) = serde_json::from_str::<serde_json::Value>(&current) {
                    let tv = theirs["version"].as_i64().unwrap_or(1);
                    let ov = rec.version.unwrap_or(1);
                    let t_at = theirs["updated_at"]
                        .as_str()
                        .and_then(super::time::parse_iso)
                        .unwrap_or(0);
                    let o_at = super::time::parse_iso(&rec.updated_at).unwrap_or(0);
                    if tv > ov || (tv == ov && t_at > o_at) {
                        same = true; // theirs is newer: read it in instead
                    }
                }
            }
        }
        if !same {
            std::fs::write(&file, body)?;
        }
        for s in &rec.steps {
            let f = dir.join("steps").join(format!("{}.json", s.uid));
            if !f.exists() {
                std::fs::write(f, pretty(s))?;
            }
        }
        Ok(!same)
    }

    pub fn read_items(&self) -> Vec<ItemRecord> {
        self.read_in("history")
    }

    /// What waits in the inbox, oldest first.
    pub fn pending(&self) -> Vec<Pending> {
        let shared = self.read_items();
        let mut out: Vec<Pending> = self
            .read_in("inbox")
            .into_iter()
            .map(|record| {
                let update = shared.iter().any(|h| h.uid == record.uid);
                let same_as = shared
                    .iter()
                    .find(|h| {
                        h.uid != record.uid
                            && h.deleted_at.is_none()
                            && h.kind == record.kind
                            && norm(&h.title) == norm(&record.title)
                    })
                    .map(|h| h.uid.clone());
                Pending {
                    record,
                    update,
                    same_as,
                }
            })
            .collect();
        out.sort_by(|a, b| a.record.created_at.cmp(&b.record.created_at));
        out
    }

    /// Move an inbox item into `history/` (a newer shared version is kept).
    pub fn accept(&self, uid: &str) -> std::io::Result<bool> {
        let Some(rec) = self.read_in("inbox").into_iter().find(|r| r.uid == uid) else {
            return Ok(false);
        };
        self.write_item(&rec)?;
        Ok(true)
    }

    /// Drop an inbox item. Returns false when there was none.
    pub fn reject(&self, uid: &str) -> std::io::Result<bool> {
        let dir = self.dir.join("inbox").join(uid);
        if uid.is_empty() || uid.contains(['/', '\\', '.']) || !dir.is_dir() {
            return Ok(false);
        }
        std::fs::remove_dir_all(dir)?;
        Ok(true)
    }

    fn read_in(&self, folder: &str) -> Vec<ItemRecord> {
        let base = self.dir.join(folder);
        let Ok(entries) = std::fs::read_dir(&base) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for e in entries.flatten() {
            let uid = e.file_name().to_string_lossy().into_owned();
            let Ok(text) = std::fs::read_to_string(e.path().join("item.json")) else {
                continue;
            };
            let Ok(mut rec) = serde_json::from_str::<ItemRecord>(&text) else {
                continue;
            }; // broken or half-merged
            if rec.uid.is_empty() {
                rec.uid = uid;
            }
            let mut steps: Vec<StepRecord> = std::fs::read_dir(e.path().join("steps"))
                .map(|d| {
                    d.flatten()
                        .filter(|f| f.file_name().to_string_lossy().ends_with(".json"))
                        .filter_map(|f| std::fs::read_to_string(f.path()).ok())
                        .filter_map(|t| serde_json::from_str(&t).ok())
                        .collect()
                })
                .unwrap_or_default();
            steps.sort_by(|a, b| a.at.cmp(&b.at));
            rec.steps = steps;
            out.push(rec);
        }
        out
    }

    pub fn import_into(&self, h: &History, repo_id: &str) -> usize {
        self.read_items()
            .iter()
            .filter(|r| h.import_record(repo_id, r).unwrap_or(false))
            .count()
    }

    /// Write these items (by local id), or every item of the repository (forgotten ones too).
    pub fn export_from(&self, h: &History, repo_id: &str, ids: Option<&[i64]>, by: By) -> usize {
        let items = match ids {
            Some(ids) => ids.iter().filter_map(|id| h.get(*id)).collect(),
            None => h.all(repo_id),
        };
        items
            .iter()
            .filter(|it| self.write_by(&h.to_record(it), by).unwrap_or(false))
            .count()
    }
}
