//! Words people use → words in the code (`phiếu thu: receipt`). A port of
//! `src/code/glossary.ts`, reading and writing the same file format.

use super::names::fold_accents;
use indexmap::IndexMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    pub term: String,
    pub code: Vec<String>,
}

pub struct Glossary {
    pub file: PathBuf,
    entries: IndexMap<String, Entry>, // key: folded term
}

fn normalize(text: &str) -> String {
    fold_accents(text)
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

impl Glossary {
    pub fn open(file: PathBuf) -> Glossary {
        let mut g = Glossary {
            file,
            entries: IndexMap::new(),
        };
        g.reload();
        g
    }

    /// The team's `.agentmem/glossary.yml` when the repo has one, else next to the personal index.
    pub fn locate(root: &Path, index_path: &Path) -> PathBuf {
        let team = root.join(".agentmem").join("glossary.yml");
        if team.exists() {
            team
        } else {
            let name = index_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let stem = name.trim_end_matches(".db").trim_end_matches(".rs");
            index_path.with_file_name(format!("{stem}.glossary.yml"))
        }
    }

    pub fn reload(&mut self) {
        self.entries.clear();
        let Ok(text) = std::fs::read_to_string(&self.file) else {
            return;
        };
        for raw in text.lines() {
            let line = match raw.find(" #").or_else(|| raw.find("\t#")) {
                Some(i) => &raw[..i],
                None => raw,
            }
            .trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((term, code)) = line.split_once(':') else {
                continue;
            };
            let term = term.trim().trim_matches(|c| c == '"' || c == '\'');
            let code: Vec<String> = code
                .trim()
                .trim_start_matches('[')
                .trim_end_matches(']')
                .split(',')
                .map(|s| s.trim().trim_matches(|c| c == '"' || c == '\'').to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if !term.is_empty() && !code.is_empty() {
                self.merge(term, &code);
            }
        }
    }

    fn merge(&mut self, term: &str, code: &[String]) -> bool {
        let key = fold_accents(term).trim().to_string();
        match self.entries.get_mut(&key) {
            None => {
                let mut uniq: Vec<String> = Vec::new();
                for c in code {
                    if !uniq.contains(c) {
                        uniq.push(c.clone());
                    }
                }
                self.entries.insert(
                    key,
                    Entry {
                        term: term.to_string(),
                        code: uniq,
                    },
                );
                true
            }
            Some(e) => {
                let before = e.code.len();
                for c in code {
                    if !e.code.contains(c) {
                        e.code.push(c.clone());
                    }
                }
                e.code.len() > before
            }
        }
    }

    pub fn all(&self) -> Vec<Entry> {
        let mut v: Vec<Entry> = self.entries.values().cloned().collect();
        // accent-insensitive order, like localeCompare in the TS version (same file order)
        v.sort_by(|a, b| (fold_accents(&a.term), &a.term).cmp(&(fold_accents(&b.term), &b.term)));
        v
    }

    /// Add or extend entries and save. Returns how many changed.
    pub fn add(&mut self, items: &[Entry]) -> std::io::Result<usize> {
        let mut changed = 0;
        for it in items {
            if !it.term.trim().is_empty()
                && !it.code.is_empty()
                && self.merge(it.term.trim(), &it.code)
            {
                changed += 1;
            }
        }
        if changed > 0 {
            self.save()?;
        }
        Ok(changed)
    }

    pub fn save(&self) -> std::io::Result<()> {
        if let Some(dir) = self.file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let body: Vec<String> = self
            .all()
            .iter()
            .map(|e| format!("{}: {}", e.term, e.code.join(", ")))
            .collect();
        std::fs::write(
            &self.file,
            format!(
                "# agent-memory glossary — words people use: words in the code\n{}\n",
                body.join("\n")
            ),
        )
    }

    /// Entries whose term appears in the text (accents and case ignored, whole words).
    pub fn matches(&self, text: &str) -> Vec<Entry> {
        let hay = format!(" {} ", normalize(text));
        self.entries
            .iter()
            .filter(|(k, _)| hay.contains(&format!(" {} ", normalize(k))))
            .map(|(_, e)| e.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_merges_matches_saves() {
        let dir = std::env::temp_dir().join(format!("am-gloss-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("g.yml");
        std::fs::write(&file, "# comment\nphiếu thu: receipt, payment receipt\nđăng ký học: [enrollment, enroll]  # note\nbroken line\n").unwrap();
        let mut g = Glossary::open(file.clone());
        assert_eq!(
            g.all().iter().map(|e| e.term.as_str()).collect::<Vec<_>>(),
            ["đăng ký học", "phiếu thu"]
        );
        assert_eq!(
            g.matches("tìm PHIEU THU tháng này")[0].code,
            ["receipt", "payment receipt"]
        );
        assert!(g.matches("phiếu").is_empty());
        assert_eq!(
            g.add(&[Entry {
                term: "Phiếu thu".into(),
                code: vec!["receipt".into(), "cash in".into()]
            }])
            .unwrap(),
            1
        );
        assert!(std::fs::read_to_string(&file)
            .unwrap()
            .contains("phiếu thu: receipt, payment receipt, cash in"));
    }
}
