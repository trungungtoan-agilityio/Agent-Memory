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
";

/// JSON like `JSON.stringify(v, null, 2) + "\n"`.
fn pretty<T: serde::Serialize>(v: &T) -> String {
    format!("{}\n", serde_json::to_string_pretty(v).unwrap_or_default())
}

pub struct TeamFiles {
    pub root: PathBuf,
    pub dir: PathBuf,
}

impl TeamFiles {
    pub fn new(root: &Path) -> TeamFiles {
        TeamFiles {
            root: root.to_path_buf(),
            dir: root.join(TEAM_DIR),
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

    /// Write an item and its new steps. A newer item.json on disk is kept.
    pub fn write_item(&self, rec: &ItemRecord) -> std::io::Result<bool> {
        let dir = self.dir.join("history").join(&rec.uid);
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
        let base = self.dir.join("history");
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
    pub fn export_from(&self, h: &History, repo_id: &str, ids: Option<&[i64]>) -> usize {
        let items = match ids {
            Some(ids) => ids.iter().filter_map(|id| h.get(*id)).collect(),
            None => h.all(repo_id),
        };
        items
            .iter()
            .filter(|it| self.write_item(&h.to_record(it)).unwrap_or(false))
            .count()
    }
}
