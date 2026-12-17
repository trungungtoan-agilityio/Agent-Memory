//! The code map of one working tree: index, features, glossary, search.
//! A port of `src/code/service.ts` (same queries, same text output).

use super::cache::ParseCache;
use super::features::{rebuild_features, Label, FEATURES_VERSION};
use super::git::{repo_key, repo_root};
use super::glossary::{Entry, Glossary};
use super::indexer::{index_path, index_repo, now_ms, IndexReport};
use super::names::{fold_accents, query_words, split_identifier};
use super::store::{symbol_from_row, CodeIndex, SymbolRow, WhereOptions, SYMBOL_COLS};
use indexmap::IndexMap;
use rusqlite::params;
use std::path::{Path, PathBuf};

/// Vietnamese words typed without accents that never name code.
const VI_FILLER: &[&str] = &[
    "va", "voi", "cua", "cho", "cac", "nhung", "duoc", "moi", "nay", "do", "khi", "de", "trong",
    "ra", "len", "vao", "lai", "thi", "la", "co", "khong", "mot", "hai", "nao", "gi", "dang", "da",
    "se",
];

#[derive(Debug, Clone, serde::Serialize)]
pub struct FeatureRow {
    pub id: i64,
    pub key: String,
    pub name: String,
    pub aliases: Vec<String>,
    pub summary: String,
    pub labeled_at: Option<i64>,
    pub files: i64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Entrypoint {
    pub qualname: String,
    pub kind: String,
    pub path: String,
    pub start_line: i64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct FeatureDetail {
    pub feature: FeatureRow,
    pub files: Vec<String>,
    pub tests: Vec<String>,
    pub entries: Vec<Entrypoint>,
    pub events: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct Member {
    pub name: String,
    pub kind: String,
    pub start_line: i64,
}

#[derive(Debug, Clone)]
pub struct SymbolInfo {
    pub symbol: SymbolRow,
    pub members: Vec<Member>,
    pub uses: Vec<(String, String, Option<String>, i64)>,
    pub used_by: Vec<(String, String, String, i64)>,
}

pub struct Translation {
    pub terms: Vec<Vec<Vec<String>>>,
    pub features: Vec<FeatureRow>,
}

pub struct CodeService {
    pub root: PathBuf,
    pub repo: PathBuf,
    pub index: CodeIndex,
    pub glossary: Glossary,
    pub max_files: usize,
    /// agent-memory's data folder (indexes of the other repositories live there too)
    pub home: PathBuf,
}

fn fold_phrase(t: &str) -> String {
    fold_accents(t)
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

impl CodeService {
    pub fn open(cwd: &Path, home: &Path) -> Result<CodeService, String> {
        let root = repo_root(cwd);
        let path = index_path(&root, home);
        let index = CodeIndex::open(&path).map_err(|e| e.to_string())?;
        let glossary = Glossary::open(Glossary::locate(&root, &path));
        Ok(CodeService {
            repo: repo_key(&root),
            root,
            index,
            glossary,
            max_files: 50_000,
            home: home.to_path_buf(),
        })
    }

    pub fn is_indexed(&self) -> bool {
        self.index.get_meta("indexed_at").is_some()
    }

    /// Team feature names from `.agentmem/features.json` (they win).
    pub fn team_labels(&self) -> IndexMap<String, Label> {
        let file = self.root.join(".agentmem").join("features.json");
        std::fs::read_to_string(file)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    /// Index what changed, regroup features when needed, reload the glossary.
    pub fn refresh(&mut self, cache: Option<&mut ParseCache>) -> Result<IndexReport, String> {
        let report = index_repo(&self.root, &self.index, cache, self.max_files)?;
        let labels = self.team_labels();
        let labels_json = serde_json::to_string(&labels).unwrap_or_default();
        let stale = self.index.get_meta("features_version").as_deref() != Some(FEATURES_VERSION);
        let labels_changed = self.index.get_meta("team_labels").as_deref() != Some(&labels_json);
        if report.parsed > 0 || report.removed > 0 || stale || labels_changed {
            rebuild_features(&self.index, &labels, now_ms()).map_err(|e| e.to_string())?;
            self.index
                .set_meta("team_labels", &labels_json)
                .map_err(|e| e.to_string())?;
        }
        self.glossary.reload();
        Ok(report)
    }

    pub fn features(&self) -> Vec<FeatureRow> {
        let Ok(mut st) = self.index.db.prepare(
            "SELECT f.id, f.key, f.name, f.aliases, f.summary, f.labeled_at, COUNT(ff.file_id) AS files
             FROM features f LEFT JOIN feature_files ff ON ff.feature_id = f.id GROUP BY f.id ORDER BY files DESC, f.key",
        ) else {
            return Vec::new();
        };
        let rows = st.query_map([], |r| {
            Ok(FeatureRow {
                id: r.get(0)?,
                key: r.get(1)?,
                name: r.get(2)?,
                aliases: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(),
                summary: r.get(4)?,
                labeled_at: r.get(5)?,
                files: r.get(6)?,
            })
        });
        rows.map(|it| it.flatten().collect()).unwrap_or_default()
    }

    /// Glossary and alias phrases → terms (longest first); English words kept,
    /// Vietnamese words (accented, or filler) dropped.
    pub fn expand(&self, query: &str) -> Translation {
        let original: Vec<&str> = query
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .filter(|s| !s.is_empty())
            .collect();
        let tokens: Vec<String> = original.iter().map(|t| fold_phrase(t)).collect();
        struct Phrase {
            words: Vec<String>,
            alts: Vec<Vec<String>>,
            feature: Option<FeatureRow>,
        }
        let mut phrases: Vec<Phrase> = Vec::new();
        for e in self.glossary.all() {
            phrases.push(Phrase {
                words: fold_phrase(&e.term).split(' ').map(String::from).collect(),
                alts: e.code.iter().map(|c| query_words(c)).collect(),
                feature: None,
            });
        }
        for f in self.features() {
            for a in &f.aliases {
                let words: Vec<String> = fold_phrase(a)
                    .split(' ')
                    .filter(|w| !w.is_empty())
                    .map(String::from)
                    .collect();
                if words.concat().chars().count() > 1 {
                    phrases.push(Phrase {
                        words,
                        alts: vec![f.key.split('-').map(String::from).collect()],
                        feature: Some(f.clone()),
                    });
                }
            }
        }
        phrases.sort_by_key(|p| std::cmp::Reverse(p.words.len()));
        let mut terms: Vec<Vec<Vec<String>>> = Vec::new();
        let mut features: IndexMap<i64, FeatureRow> = IndexMap::new();
        let mut i = 0;
        while i < tokens.len() {
            let hit = phrases.iter().find(|p| {
                p.words
                    .iter()
                    .enumerate()
                    .all(|(k, w)| tokens.get(i + k) == Some(w))
            });
            if let Some(hit) = hit {
                let same: Vec<&Phrase> = phrases.iter().filter(|p| p.words == hit.words).collect();
                terms.push(same.iter().flat_map(|p| p.alts.clone()).collect());
                for p in &same {
                    if let Some(f) = &p.feature {
                        features.insert(f.id, f.clone());
                    }
                }
                i += hit.words.len();
                continue;
            }
            let raw = original[i];
            let vietnamese = !raw.is_ascii() || VI_FILLER.contains(&tokens[i].as_str());
            if !vietnamese {
                let words = split_identifier(raw);
                if !words.is_empty() {
                    terms.push(vec![words]);
                }
            }
            i += 1;
        }
        Translation {
            terms,
            features: features.into_values().collect(),
        }
    }

    /// Find code by words; hits inside a feature named by an alias rank higher.
    pub fn where_is(
        &self,
        query: &str,
        limit: usize,
        kinds: &[String],
        include_tests: bool,
    ) -> Vec<SymbolRow> {
        let t = self.expand(query);
        if t.terms.is_empty() {
            return Vec::new();
        }
        let opts = WhereOptions {
            limit: limit * 2,
            kinds: kinds.to_vec(),
            include_tests,
            terms: Some(t.terms),
        };
        let mut hits = self.index.where_is(query, &opts).unwrap_or_default();
        if !t.features.is_empty() {
            let ids: Vec<i64> = t.features.iter().map(|f| f.id).collect();
            let sql = format!(
                "SELECT file_id FROM feature_files WHERE feature_id IN ({})",
                vec!["?"; ids.len()].join(",")
            );
            let in_feature: std::collections::HashSet<i64> = self
                .index
                .db
                .prepare(&sql)
                .and_then(|mut st| {
                    st.query_map(rusqlite::params_from_iter(ids), |r| r.get(0))?
                        .collect()
                })
                .unwrap_or_default();
            for h in hits.iter_mut() {
                if in_feature.contains(&h.file_id) {
                    h.score += 1.5;
                }
            }
            hits.sort_by(|a, b| {
                b.score
                    .partial_cmp(&a.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        }
        hits.truncate(limit);
        hits
    }

    /// Definition, members, what it uses and what uses it (direct only).
    pub fn info(&self, name: &str, limit: i64) -> Vec<SymbolInfo> {
        let defs = self.index.symbols_named(name).unwrap_or_default();
        let db = &self.index.db;
        defs.into_iter()
            .take(5)
            .map(|symbol| {
                let members = db
                    .prepare("SELECT name, kind, start_line FROM symbols WHERE parent_id = ? ORDER BY start_line LIMIT ?")
                    .and_then(|mut st| st.query_map(params![symbol.id, limit], |r| Ok(Member { name: r.get(0)?, kind: r.get(1)?, start_line: r.get(2)? }))?.collect())
                    .unwrap_or_default();
                let uses = db
                    .prepare(
                        "SELECT e.kind, e.target, f.path, e.line FROM edges e LEFT JOIN files f ON f.id = e.target_file_id
                         WHERE e.from_symbol_id = ? AND e.kind != 'import' ORDER BY e.line LIMIT ?",
                    )
                    .and_then(|mut st| st.query_map(params![symbol.id, limit], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect())
                    .unwrap_or_default();
                let used_by = db
                    .prepare(
                        "SELECT e.kind, COALESCE(s.qualname, '(file)'), f.path, e.line
                         FROM edges e JOIN files f ON f.id = e.file_id LEFT JOIN symbols s ON s.id = e.from_symbol_id
                         WHERE e.target_symbol_id = ? ORDER BY f.is_test, f.path, e.line LIMIT ?",
                    )
                    .and_then(|mut st| st.query_map(params![symbol.id, limit], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect())
                    .unwrap_or_default();
                SymbolInfo { symbol, members, uses, used_by }
            })
            .collect()
    }

    pub fn feature_detail(&self, feature_id: i64, limit: usize) -> Option<FeatureDetail> {
        let feature = self.features().into_iter().find(|f| f.id == feature_id)?;
        let db = &self.index.db;
        let files: Vec<(String, bool)> = db
            .prepare(
                "SELECT fi.path, fi.is_test, (SELECT COUNT(*) FROM edges e WHERE e.target_file_id = fi.id AND e.file_id != fi.id) AS inbound
                 FROM feature_files ff JOIN files fi ON fi.id = ff.file_id WHERE ff.feature_id = ? ORDER BY fi.is_test, inbound DESC, fi.path",
            )
            .and_then(|mut st| st.query_map([feature_id], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? == 1)))?.collect())
            .unwrap_or_default();
        let entries = db
            .prepare(
                "SELECT s.qualname, s.kind, fi.path, s.start_line FROM symbols s JOIN files fi ON fi.id = s.file_id
                 JOIN feature_files ff ON ff.file_id = fi.id
                 WHERE ff.feature_id = ? AND fi.is_test = 0 AND (s.kind IN ('route','component','class') OR (s.exported = 1 AND s.kind = 'function'))
                 ORDER BY CASE s.kind WHEN 'route' THEN 0 WHEN 'class' THEN 1 WHEN 'component' THEN 2 ELSE 3 END, fi.path, s.start_line LIMIT ?",
            )
            .and_then(|mut st| {
                st.query_map(params![feature_id, (limit * 2) as i64], |r| Ok(Entrypoint { qualname: r.get(0)?, kind: r.get(1)?, path: r.get(2)?, start_line: r.get(3)? }))?
                    .collect()
            })
            .unwrap_or_default();
        let events = db
            .prepare(
                "SELECT DISTINCT e.kind, e.target FROM edges e JOIN feature_files ff ON ff.file_id = e.file_id
                 WHERE ff.feature_id = ? AND e.kind IN ('emit','listen') ORDER BY e.target",
            )
            .and_then(|mut st| st.query_map([feature_id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect())
            .unwrap_or_default();
        // tests elsewhere (e2e/, API tests, other folders) that import, call, visit or select this feature's code
        let reaching: Vec<String> = db
            .prepare(
                "SELECT DISTINCT tf.path FROM edges e JOIN files tf ON tf.id = e.file_id JOIN feature_files ff ON ff.file_id = e.target_file_id
                 WHERE ff.feature_id = ? AND tf.is_test = 1 ORDER BY tf.path",
            )
            .and_then(|mut st| st.query_map([feature_id], |r| r.get(0))?.collect())
            .unwrap_or_default();
        let mut tests: Vec<String> = files
            .iter()
            .filter(|(_, t)| *t)
            .map(|(p, _)| p.clone())
            .collect();
        for t in reaching {
            if !tests.contains(&t) {
                tests.push(t);
            }
        }
        tests.truncate(limit.max(10));
        Some(FeatureDetail {
            feature,
            files: files
                .iter()
                .filter(|(_, t)| !t)
                .take(limit)
                .map(|(p, _)| p.clone())
                .collect(),
            tests,
            entries,
            events,
        })
    }

    /// Features matching the words, best first: by alias, then by code hits.
    pub fn find_feature(&self, query: &str, limit: usize) -> Vec<FeatureDetail> {
        let named = self.expand(query).features;
        let mut scores: IndexMap<i64, f64> = IndexMap::new();
        for f in named {
            *scores.entry(f.id).or_default() += 10.0;
        }
        let hits = self.where_is(query, 40, &[], false);
        for h in hits {
            let fid: Option<i64> = self
                .index
                .db
                .query_row(
                    "SELECT feature_id FROM feature_files WHERE file_id = ?",
                    [h.file_id],
                    |r| r.get(0),
                )
                .ok();
            if let Some(fid) = fid {
                *scores.entry(fid).or_default() += h.score.max(0.0);
            }
        }
        let mut ranked: Vec<(i64, f64)> = scores.into_iter().collect();
        ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        ranked
            .into_iter()
            .take(limit)
            .filter_map(|(id, _)| self.feature_detail(id, 15))
            .collect()
    }

    /// One line per feature, biggest first, within a rough token budget.
    pub fn feature_map(&self, token_budget: usize) -> String {
        let features = self.features();
        let mut lines: Vec<String> = Vec::new();
        let mut used = 0;
        for f in &features {
            let aliases = if f.aliases.is_empty() {
                String::new()
            } else {
                format!(
                    " ({})",
                    f.aliases
                        .iter()
                        .take(3)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            let line = format!("- {}{} — {} files [{}]", f.name, aliases, f.files, f.key);
            used += line.encode_utf16().count().div_ceil(4);
            if used > token_budget {
                lines.push(format!(
                    "- … {} more (use find with mode feature)",
                    features.len() - lines.len()
                ));
                break;
            }
            lines.push(line);
        }
        lines.join("\n")
    }

    /// The feature most of these files belong to.
    pub fn feature_of(&self, files: &[String]) -> Option<String> {
        self.features_of(files).into_iter().next()
    }

    /// Every feature these files belong to, the one with most files first.
    pub fn features_of(&self, files: &[String]) -> Vec<String> {
        let mut count: IndexMap<String, usize> = IndexMap::new();
        let root = format!("{}/", self.root.to_string_lossy());
        for p in files {
            let rel = p.strip_prefix(&root).unwrap_or(p.trim_start_matches("./"));
            let key: Option<String> = self
                .index
                .db
                .query_row(
                    "SELECT f.key FROM feature_files ff JOIN features f ON f.id = ff.feature_id JOIN files fi ON fi.id = ff.file_id WHERE fi.path = ?",
                    [rel],
                    |r| r.get(0),
                )
                .ok();
            if let Some(k) = key {
                *count.entry(k).or_default() += 1;
            }
        }
        let mut v: Vec<(String, usize)> = count.into_iter().collect();
        v.sort_by_key(|x| std::cmp::Reverse(x.1));
        v.into_iter().map(|(k, _)| k).collect()
    }

    /// Features linked to these ones in the code map (imports, calls, renders,
    /// events, API calls, tests, in either direction), most links first.
    pub fn neighbor_features(&self, keys: &[String], limit: usize) -> Vec<String> {
        if keys.is_empty() || limit == 0 {
            return Vec::new();
        }
        let marks = vec!["?"; keys.len()].join(",");
        let sql = format!(
            "WITH mine AS (SELECT ff.file_id FROM feature_files ff JOIN features f ON f.id = ff.feature_id WHERE f.key IN ({marks})),
                  links AS (
                    SELECT e.target_file_id AS other FROM edges e WHERE e.file_id IN (SELECT file_id FROM mine) AND e.target_file_id IS NOT NULL
                    UNION ALL
                    SELECT e.file_id AS other FROM edges e WHERE e.target_file_id IN (SELECT file_id FROM mine)
                  )
             SELECT f.key, COUNT(*) AS n FROM links l JOIN feature_files ff ON ff.file_id = l.other JOIN features f ON f.id = ff.feature_id
             WHERE f.key NOT IN ({marks}) GROUP BY f.key ORDER BY n DESC, f.key LIMIT ?"
        );
        let mut args: Vec<rusqlite::types::Value> = keys.iter().map(|k| k.clone().into()).collect();
        args.extend(keys.iter().map(|k| rusqlite::types::Value::from(k.clone())));
        args.push((limit as i64).into());
        self.index
            .db
            .prepare(&sql)
            .and_then(|mut st| {
                st.query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(0))?
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn add_glossary(&mut self, items: &[Entry]) -> usize {
        self.glossary.add(items).unwrap_or(0)
    }

    pub fn symbol(&self, id: i64) -> Option<SymbolRow> {
        self.index.db.query_row(&format!("SELECT {SYMBOL_COLS} FROM symbols s JOIN files f ON f.id = s.file_id WHERE s.id = ?"), [id], symbol_from_row).ok()
    }
}

// ---- text (identical to the TypeScript formatters) -----------------------------

pub fn format_hits(hits: &[SymbolRow]) -> String {
    if hits.is_empty() {
        return "Nothing found.".into();
    }
    hits.iter()
        .map(|h| {
            let sig = if h.kind == "file" {
                String::new()
            } else {
                format!("  — {}", h.signature)
            };
            format!(
                "{}:{}  [{}{}] {}{}",
                h.path,
                h.start_line,
                h.kind,
                if h.exported { ", exported" } else { "" },
                h.qualname,
                sig
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn format_info(items: &[SymbolInfo]) -> String {
    if items.is_empty() {
        return "No symbol with that name.".into();
    }
    items
        .iter()
        .map(|i| {
            let s = &i.symbol;
            let mut out = vec![
                format!(
                    "## {} [{}] {}:{}-{}",
                    s.qualname, s.kind, s.path, s.start_line, s.end_line
                ),
                s.signature.clone(),
            ];
            if !s.doc.is_empty() {
                out.push(s.doc.clone());
            }
            if !i.members.is_empty() {
                out.push(format!(
                    "Members:\n{}",
                    i.members
                        .iter()
                        .map(|m| format!("- {} [{}] :{}", m.name, m.kind, m.start_line))
                        .collect::<Vec<_>>()
                        .join("\n")
                ));
            }
            if !i.uses.is_empty() {
                out.push(format!(
                    "Uses:\n{}",
                    i.uses
                        .iter()
                        .map(|(k, t, p, l)| format!(
                            "- {k} {t}{} :{l}",
                            p.as_ref().map(|p| format!(" ({p})")).unwrap_or_default()
                        ))
                        .collect::<Vec<_>>()
                        .join("\n")
                ));
            }
            out.push(if i.used_by.is_empty() {
                "Used by: nothing found in the index.".into()
            } else {
                format!(
                    "Used by ({}{}):\n{}",
                    i.used_by.len(),
                    if i.used_by.len() >= 30 { "+" } else { "" },
                    i.used_by
                        .iter()
                        .map(|(k, f, p, l)| format!("- {p}:{l} {k} from {f}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                )
            });
            out.join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub fn format_features(items: &[FeatureDetail]) -> String {
    if items.is_empty() {
        return "No matching feature.".into();
    }
    items
        .iter()
        .map(|d| {
            let f = &d.feature;
            let mut out = vec![format!("## {} [{}] — {} files", f.name, f.key, f.files)];
            if !f.aliases.is_empty() {
                out.push(format!("Also called: {}", f.aliases.join(", ")));
            }
            if !f.summary.is_empty() {
                out.push(f.summary.clone());
            }
            if !d.entries.is_empty() {
                out.push(format!(
                    "Entry points:\n{}",
                    d.entries
                        .iter()
                        .take(12)
                        .map(|e| format!(
                            "- {}:{} [{}] {}",
                            e.path, e.start_line, e.kind, e.qualname
                        ))
                        .collect::<Vec<_>>()
                        .join("\n")
                ));
            }
            out.push(format!(
                "Files:\n{}",
                d.files
                    .iter()
                    .map(|p| format!("- {p}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
            if !d.tests.is_empty() {
                out.push(format!(
                    "Tests:\n{}",
                    d.tests
                        .iter()
                        .map(|p| format!("- {p}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                ));
            }
            if !d.events.is_empty() {
                out.push(format!(
                    "Events: {}",
                    d.events
                        .iter()
                        .map(|(k, t)| format!("{k} {t}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            out.join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

// ---- labelling (feature names, Vietnamese aliases, glossary) ---------------------

/// Labels for a batch of feature sketches: (key, label) pairs and glossary entries.
pub type LabelFn<'a> =
    &'a dyn Fn(&[crate::claude::Sketch]) -> Result<(Vec<(String, Label)>, Vec<Entry>), String>;

impl CodeService {
    /// What the labeler sees of each feature: unlabeled ones only unless `all`.
    pub fn sketches(&self, all: bool) -> Vec<crate::claude::Sketch> {
        let db = &self.index.db;
        let col = |sql: &str, id: i64| -> Vec<String> {
            db.prepare(sql)
                .and_then(|mut st| st.query_map([id], |r| r.get(0))?.collect())
                .unwrap_or_default()
        };
        self.features()
            .into_iter()
            .filter(|f| all || f.labeled_at.is_none())
            .map(|f| crate::claude::Sketch {
                paths: col("SELECT fi.path FROM feature_files ff JOIN files fi ON fi.id = ff.file_id WHERE ff.feature_id = ? ORDER BY fi.is_test, fi.path LIMIT 12", f.id),
                symbols: col(
                    "SELECT DISTINCT s.name FROM symbols s JOIN feature_files ff ON ff.file_id = s.file_id JOIN files fi ON fi.id = s.file_id
                     WHERE ff.feature_id = ? AND fi.is_test = 0 AND s.kind IN ('class','component','function','method','interface','type')
                     ORDER BY s.exported DESC, s.kind LIMIT 20",
                    f.id,
                ),
                routes: col("SELECT s.name FROM symbols s JOIN feature_files ff ON ff.file_id = s.file_id WHERE ff.feature_id = ? AND s.kind = 'route' LIMIT 10", f.id),
                events: col("SELECT DISTINCT e.target FROM edges e JOIN feature_files ff ON ff.file_id = e.file_id WHERE ff.feature_id = ? AND e.kind IN ('emit','listen') LIMIT 10", f.id),
                key: f.key,
            })
            .collect()
    }

    /// Name features in batches of 20 and grow the glossary; team files when enabled.
    pub fn label_features(&mut self, label: LabelFn, all: bool) -> Result<(usize, usize), String> {
        let sketches = self.sketches(all);
        let (mut labeled, mut added) = (0, 0);
        for batch in sketches.chunks(20) {
            let (features, glossary) = label(batch)?;
            for (key, l) in &features {
                self.index
                    .db
                    .execute(
                        "UPDATE features SET name = ?, aliases = ?, summary = ?, labeled_at = ? WHERE key = ?",
                        params![l.name, serde_json::to_string(&l.aliases).unwrap_or_default(), l.summary, now_ms(), key],
                    )
                    .map_err(|e| e.to_string())?;
                labeled += 1;
            }
            let team = crate::memory::team::TeamFiles::new(&self.root);
            if team.enabled() && !features.is_empty() {
                team.write_features(&features.iter().cloned().collect())
                    .map_err(|e| e.to_string())?;
            }
            added += self.add_glossary(&glossary);
        }
        Ok((labeled, added))
    }
}
