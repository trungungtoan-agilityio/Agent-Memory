//! Checks an edit before Claude makes it (PreToolUse on Edit, MultiEdit,
//! Write). A port of `src/code/guard.ts` with the same messages.

use super::impact::impact_of;
use super::names::split_identifier;
use super::service::CodeService;
use super::store::SymbolRow;
use regex::Regex;
use serde::Deserialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub allow: bool,
    pub message: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct EditInput {
    pub file_path: Option<String>,
    pub old_string: Option<String>,
    pub new_string: Option<String>,
    pub content: Option<String>,
    pub edits: Option<Vec<EditPart>>,
}

#[derive(Debug, Default, Deserialize)]
pub struct EditPart {
    pub old_string: Option<String>,
    pub new_string: Option<String>,
}

fn decl_patterns() -> &'static [Regex] {
    static P: OnceLock<Vec<Regex>> = OnceLock::new();
    P.get_or_init(|| {
        [
            r"(?:^|\n)\s*(?:export\s+(?:default\s+)?)?(?:async\s+)?function\s*\*?\s*([A-Za-z_$][\w$]*)",
            r"(?:^|\n)\s*(?:export\s+)?(?:const|let|var)\s+([A-Za-z_$][\w$]*)\s*(?::[^=]+)?=\s*(?:async\s*)?(?:\([^)]*\)|[A-Za-z_$][\w$]*)\s*(?::[^=]+)?=>",
            r"(?:^|\n)\s*(?:export\s+)?(?:const|let|var)\s+([A-Za-z_$][\w$]*)\s*=\s*(?:async\s*)?function",
            r"(?:^|\n)\s*(?:export\s+(?:default\s+)?)?(?:abstract\s+)?class\s+([A-Za-z_$][\w$]*)",
        ]
        .iter()
        .map(|p| Regex::new(p).expect("pattern"))
        .collect()
    })
}

/// Names a piece of code defines (functions, arrow functions, classes).
pub fn defined_names(code: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for re in decl_patterns() {
        for c in re.captures_iter(code) {
            if let Some(m) = c.get(1) {
                let n = m.as_str().to_string();
                if n.chars().count() > 2 && !out.contains(&n) {
                    out.push(n);
                }
            }
        }
    }
    out
}

/// Existing definitions in other files whose name has (nearly) the same words.
pub fn similar_to(
    code: &CodeService,
    name: &str,
    exclude: Option<&str>,
    limit: usize,
) -> Vec<SymbolRow> {
    let words = split_identifier(name);
    if words.is_empty() {
        return Vec::new();
    }
    let kinds: Vec<String> = ["function", "class", "component", "method"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    code.where_is(&words.join(" "), 30, &kinds, false)
        .into_iter()
        .filter(|h| Some(h.path.as_str()) != exclude && h.name != "constructor")
        .filter(|h| {
            let other = split_identifier(&h.name);
            let common = other.iter().filter(|w| words.contains(w)).count();
            common as f64 / words.len().max(other.len()) as f64 >= 0.6
                || (common >= 2 && common == words.len().min(other.len()))
        })
        .take(limit)
        .collect()
}

fn line_of(text: &str, byte: usize) -> i64 {
    text[..byte].matches('\n').count() as i64 + 1
}

fn touched_symbols(
    code: &CodeService,
    file_id: i64,
    current: &str,
    olds: &[String],
) -> Vec<SymbolRow> {
    let mut out: Vec<SymbolRow> = Vec::new();
    for old in olds.iter().filter(|o| !o.is_empty()) {
        let Some(at) = current.find(old.as_str()) else {
            continue;
        };
        let start = line_of(current, at);
        let end = start + old.matches('\n').count() as i64;
        let rows: Vec<SymbolRow> = code
            .index
            .db
            .prepare(&format!(
                "SELECT {} FROM symbols s JOIN files f ON f.id = s.file_id WHERE s.file_id = ? AND s.kind NOT IN ('file','test','route')
                 AND s.start_line <= ? AND s.end_line >= ? ORDER BY (s.end_line - s.start_line)",
                super::store::SYMBOL_COLS
            ))
            .and_then(|mut st| st.query_map(rusqlite::params![file_id, end, start], super::store::symbol_from_row)?.collect())
            .unwrap_or_default();
        let mut add = |s: &SymbolRow| {
            if !out.iter().any(|o| o.id == s.id) {
                out.push(s.clone());
            }
        };
        if let Some(inner) = rows.first() {
            add(inner);
        }
        for r in &rows {
            if r.start_line >= start && r.end_line <= end {
                add(r);
            }
        }
    }
    out
}

pub fn relative_in_root(root: &Path, cwd: &Path, file: &str) -> Option<String> {
    let p = PathBuf::from(file);
    let abs = if p.is_absolute() { p } else { cwd.join(p) };
    let norm = super::store::normalize_posix(&abs.to_string_lossy().replace('\\', "/"));
    let root_s = super::store::normalize_posix(&root.to_string_lossy().replace('\\', "/"));
    norm.strip_prefix(&format!("{root_s}/")).map(String::from)
}

#[allow(clippy::too_many_arguments)]
pub fn check_edit(
    code: &CodeService,
    tool: &str,
    input: &EditInput,
    cwd: &Path,
    mode: &str,
    impact_files: usize,
    already_warned: &mut HashSet<String>,
    extra_notes: Vec<String>,
    extra_keys: Vec<String>,
) -> Option<Decision> {
    if mode == "off" {
        return None;
    }
    let file_path = input.file_path.as_deref()?;
    let rel = relative_in_root(&code.root, cwd, file_path)?;
    let abs = code.root.join(&rel);
    let current = std::fs::read_to_string(&abs).unwrap_or_default();
    let indexed = code.is_indexed();
    let file = if indexed {
        code.index.get_file(&rel)
    } else {
        None
    };
    let olds: Vec<String> = if tool == "MultiEdit" {
        input
            .edits
            .iter()
            .flatten()
            .map(|e| e.old_string.clone().unwrap_or_default())
            .collect()
    } else {
        vec![input.old_string.clone().unwrap_or_default()]
    };
    let news: Vec<String> = match tool {
        "Write" => vec![input.content.clone().unwrap_or_default()],
        "MultiEdit" => input
            .edits
            .iter()
            .flatten()
            .map(|e| e.new_string.clone().unwrap_or_default())
            .collect(),
        _ => vec![input.new_string.clone().unwrap_or_default()],
    };
    let mut notes = extra_notes;
    let mut keys = extra_keys;

    // 1. changing code used elsewhere
    if let (Some(file), true) = (&file, tool != "Write") {
        for sym in touched_symbols(code, file.id, &current, &olds) {
            let r = impact_of(&code.index, std::slice::from_ref(&sym), 1);
            let listeners: Vec<_> = r.events.iter().filter(|e| !e.others.is_empty()).collect();
            if r.files.len() >= impact_files || !listeners.is_empty() || !r.routes.is_empty() {
                let mut parts = vec![format!("{} other files use it", r.files.len())];
                if !r.routes.is_empty() {
                    parts.push(format!(
                        "routes: {}",
                        r.routes
                            .iter()
                            .map(|x| x.0.clone())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
                if !listeners.is_empty() {
                    parts.push(format!(
                        "events: {}",
                        listeners
                            .iter()
                            .map(|e| format!(
                                "{} ({} {})",
                                e.event,
                                e.others.len(),
                                if e.role == "emits" {
                                    "listeners"
                                } else {
                                    "emitters"
                                }
                            ))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
                if !r.tests.is_empty() {
                    parts.push(format!(
                        "tests: {}",
                        r.tests
                            .iter()
                            .take(5)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
                notes.push(format!(
                    "- {} ({}:{}) — {}. Check with the impact tool before changing its behaviour or signature.",
                    sym.qualname,
                    rel,
                    sym.start_line,
                    parts.join("; ")
                ));
                keys.push(format!("impact:{}", sym.qualname));
            }
        }
    }

    // 2. defining something that already exists
    if indexed {
        let before: HashSet<String> = defined_names(&current).into_iter().collect();
        for name in news.iter().flat_map(|n| defined_names(n)) {
            if before.contains(&name) {
                continue;
            }
            let similar = similar_to(code, &name, Some(&rel), 5);
            if !similar.is_empty() {
                notes.push(format!(
                    "- New {} looks like existing code: {}. Reuse or extend it instead of duplicating, unless it truly differs.",
                    name,
                    similar.iter().take(3).map(|s| format!("{} ({}:{})", s.qualname, s.path, s.start_line)).collect::<Vec<_>>().join(", ")
                ));
                keys.push(format!("dup:{name}"));
            }
        }
    }

    if notes.is_empty() {
        return None;
    }
    keys.sort();
    let key = format!("{}|{}", rel, keys.join(","));
    let message = format!(
        "agent-memory check before editing {}:\n{}",
        rel,
        notes.join("\n")
    );
    if mode == "block-once" && already_warned.insert(key) {
        return Some(Decision { allow: false, message: format!("{message}\nLook at these first. If the edit is still right, make the same edit again and it will go through.") });
    }
    Some(Decision {
        allow: true,
        message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_defined_names() {
        assert_eq!(
            defined_names("export async function createInvoice(a) {}\nconst sumLines = (x: number[]) => 0;\nexport default class InvoiceService {}\nlet z = 1;\nconst fmt = function () {};"),
            ["createInvoice", "sumLines", "fmt", "InvoiceService"]
        );
    }
}
