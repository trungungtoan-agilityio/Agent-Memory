//! `impact --diff`: what a branch or pull request changes, and everything that
//! can break because of it, as text or as a pull-request comment.

use super::git::git;
use super::impact::{impact_of, ImpactReport, Place};
use super::service::CodeService;
use super::store::{symbol_from_row, SymbolRow, SYMBOL_COLS};
use super::workspace::{callers_elsewhere, members, open_others, routes_of, Caller};
use std::collections::BTreeSet;
use std::path::Path;

/// Marks the comment agent-memory keeps up to date on a pull request.
pub const MARKER: &str = "<!-- agent-memory:impact -->";

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct FileChange {
    pub path: String,
    /// changed line ranges in the new version (a deletion shows as the line after it)
    pub lines: Vec<(i64, i64)>,
    pub deleted: bool,
}

/// Parse `git diff -U0` output.
pub fn parse_diff(text: &str) -> Vec<FileChange> {
    let mut out: Vec<FileChange> = Vec::new();
    let mut old_path = String::new();
    for line in text.lines() {
        // git ends a path that has a space with a tab (#34)
        let line = if line.starts_with("--- ") || line.starts_with("+++ ") {
            line.trim_end_matches('\t')
        } else {
            line
        };
        if let Some(p) = line.strip_prefix("--- ") {
            old_path = p.strip_prefix("a/").unwrap_or(p).to_string();
        } else if let Some(p) = line.strip_prefix("+++ ") {
            let (path, deleted) = if p == "/dev/null" {
                (old_path.clone(), true)
            } else {
                (p.strip_prefix("b/").unwrap_or(p).to_string(), false)
            };
            out.push(FileChange {
                path,
                lines: Vec::new(),
                deleted,
            });
        } else if let Some(h) = line.strip_prefix("@@ ") {
            // @@ -a,b +c,d @@
            let Some(new) = h.split(' ').find(|p| p.starts_with('+')) else {
                continue;
            };
            let (start, count) = match new[1..].split_once(',') {
                Some((s, c)) => (s.parse::<i64>().unwrap_or(1), c.parse::<i64>().unwrap_or(1)),
                None => (new[1..].parse::<i64>().unwrap_or(1), 1),
            };
            if let Some(f) = out.last_mut() {
                f.lines
                    .push((start.max(1), (start + count - 1).max(start.max(1))));
            }
        }
    }
    out
}

/// The commit to compare with: the merge base of `base` and HEAD.
pub fn changes_since(root: &Path, base: &str) -> Result<Vec<FileChange>, String> {
    let mb = git(root, &["merge-base", base, "HEAD"])
        .map(|s| s.trim().to_string())
        .ok_or_else(|| {
            format!("no common history with {base} (fetch it first, e.g. git fetch origin {base})")
        })?;
    // against the working tree, so uncommitted edits count too
    let text = git(
        root,
        &[
            // paths with spaces or non-ASCII letters as they are, not quoted (#34)
            "-c",
            "core.quotePath=false",
            "diff",
            "-U0",
            "--no-color",
            "--no-ext-diff",
            "--no-renames",
            &mb,
        ],
    )
    .ok_or("git diff failed")?;
    Ok(parse_diff(&text))
}

/// The default branch to compare with: origin/HEAD, else origin/main, main, origin/master, master.
pub fn default_base(root: &Path) -> String {
    if let Some(h) = git(
        root,
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ],
    ) {
        return h.trim().to_string();
    }
    for b in ["origin/main", "main", "origin/master", "master"] {
        if git(root, &["rev-parse", "--verify", "--quiet", b]).is_some() {
            return b.to_string();
        }
    }
    "HEAD~1".into()
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct DiffReport {
    pub base: String,
    /// changed file → the innermost symbols its changed lines fall in
    pub changed: Vec<(String, Vec<String>)>,
    pub deleted: Vec<String>,
    pub impact: ImpactReport,
    pub features: Vec<(String, usize)>,
    pub tests: Vec<String>,
    pub elsewhere: Vec<Caller>,
}

fn innermost(code: &CodeService, path: &str, lines: &[(i64, i64)]) -> Vec<SymbolRow> {
    // every symbol the hunk touches, innermost ones only: a hunk across two
    // functions changes both (#34); one inside a method changes the method, not its class
    let sql = format!(
        "SELECT {SYMBOL_COLS} FROM symbols s JOIN files f ON f.id = s.file_id WHERE f.path = ? AND s.start_line <= ? AND s.end_line >= ? AND s.kind != 'file' ORDER BY s.start_line"
    );
    let mut out: Vec<SymbolRow> = Vec::new();
    for (a, b) in lines {
        let touched: Vec<SymbolRow> = code
            .index
            .db
            .prepare_cached(&sql)
            .and_then(|mut st| {
                st.query_map(rusqlite::params![path, b, a], symbol_from_row)?
                    .collect()
            })
            .unwrap_or_default();
        let inner: Vec<SymbolRow> = touched
            .iter()
            .filter(|s| {
                !touched.iter().any(|t| {
                    t.id != s.id
                        && t.start_line >= s.start_line
                        && t.end_line <= s.end_line
                        && (t.start_line, t.end_line) != (s.start_line, s.end_line)
                })
            })
            .cloned()
            .collect();
        match inner.is_empty() {
            false => {
                for s in inner {
                    if !out.iter().any(|o| o.id == s.id) {
                        out.push(s);
                    }
                }
            }
            true => {
                // imports or top-level code: the file itself
                let file = code
                    .index
                    .db
                    .prepare_cached(&format!("SELECT {SYMBOL_COLS} FROM symbols s JOIN files f ON f.id = s.file_id WHERE f.path = ? AND s.kind = 'file'"))
                    .and_then(|mut st| st.query_row([path], symbol_from_row))
                    .ok();
                if let Some(f) = file.filter(|f| !out.iter().any(|o| o.id == f.id)) {
                    out.push(f);
                }
            }
        }
    }
    out
}

fn features_of(code: &CodeService, paths: &BTreeSet<String>) -> Vec<(String, usize)> {
    if paths.is_empty() {
        return Vec::new();
    }
    let sql = format!(
        "SELECT ft.name, COUNT(*) FROM features ft JOIN feature_files ff ON ff.feature_id = ft.id JOIN files f ON f.id = ff.file_id WHERE f.path IN ({}) GROUP BY ft.id ORDER BY COUNT(*) DESC, ft.name",
        vec!["?"; paths.len()].join(",")
    );
    code.index
        .db
        .prepare(&sql)
        .and_then(|mut st| {
            st.query_map(rusqlite::params_from_iter(paths.iter()), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize))
            })?
            .collect()
        })
        .unwrap_or_default()
}

/// Impact of everything changed since `base` (the code map must be fresh).
pub fn diff_impact(
    code: &CodeService,
    base: &str,
    changes: &[FileChange],
    depth: usize,
) -> DiffReport {
    let mut targets: Vec<SymbolRow> = Vec::new();
    let mut changed = Vec::new();
    let mut deleted = Vec::new();
    let mut tests: BTreeSet<String> = BTreeSet::new();
    for c in changes {
        if c.deleted {
            deleted.push(c.path.clone());
            continue;
        }
        if code.index.get_file(&c.path).is_none() {
            continue; // not code the map knows (docs, config, other languages)
        }
        if super::extract::is_test_path(&c.path) {
            tests.insert(c.path.clone());
        }
        let syms = innermost(code, &c.path, &c.lines);
        changed.push((
            c.path.clone(),
            syms.iter()
                .map(|s| {
                    if s.kind == "file" {
                        "(top level)".to_string()
                    } else {
                        s.qualname.clone()
                    }
                })
                .collect(),
        ));
        targets.extend(syms);
    }
    // callers often go through an interface (Go, TS, Dart): its method of the same name changes too
    let mut via: Vec<SymbolRow> = Vec::new();
    for t in targets.iter().filter(|t| t.kind == "method") {
        let sql = format!("SELECT {SYMBOL_COLS} FROM symbols s JOIN files f ON f.id = s.file_id JOIN symbols p ON p.id = s.parent_id WHERE s.name = ? AND s.kind = 'method' AND p.kind = 'interface'");
        let found: Vec<SymbolRow> = code
            .index
            .db
            .prepare_cached(&sql)
            .and_then(|mut st| st.query_map([&t.name], symbol_from_row)?.collect())
            .unwrap_or_default();
        if found.len() <= 3 {
            via.extend(
                found
                    .into_iter()
                    .filter(|f| !targets.iter().any(|t| t.id == f.id)),
            );
        }
    }
    targets.extend(via);
    let impact = impact_of(&code.index, &targets, depth);
    tests.extend(impact.tests.iter().cloned());
    let mut paths: BTreeSet<String> = changed.iter().map(|(p, _)| p.clone()).collect();
    paths.extend(impact.files.iter().cloned());
    let features = features_of(code, &paths);
    let routes = routes_of(&impact);
    let elsewhere = if !routes.is_empty() && members(&code.root).len() > 1 {
        callers_elsewhere(&open_others(code), &routes)
    } else {
        Vec::new()
    };
    DiffReport {
        base: base.to_string(),
        changed,
        deleted,
        impact,
        features,
        tests: tests.into_iter().collect(),
        elsewhere,
    }
}

fn places(list: &[&Place], max: usize) -> String {
    let mut s: Vec<String> = list
        .iter()
        .take(max)
        .map(|p| format!("- `{}` {}:{} ({})", p.symbol, p.path, p.line, p.kind))
        .collect();
    if list.len() > max {
        s.push(format!("- … and {} more", list.len() - max));
    }
    s.join("\n")
}

/// Markdown for a pull-request comment (starts with [`MARKER`]).
pub fn format_markdown(r: &DiffReport) -> String {
    let i = &r.impact;
    let n_syms: usize = r.changed.iter().map(|(_, s)| s.len()).sum();
    let mut out = vec![
        MARKER.to_string(),
        "## agent-memory: impact of this change".to_string(),
    ];
    if r.changed.is_empty() && r.deleted.is_empty() {
        out.push(format!("No indexed code changed since `{}`.", r.base));
        return out.join("\n\n");
    }
    let feats = if r.features.is_empty() {
        "—".to_string()
    } else {
        r.features
            .iter()
            .take(8)
            .map(|(n, _)| n.clone())
            .collect::<Vec<_>>()
            .join(", ")
    };
    out.push(format!(
        "Compared with `{}`: **{}** files and **{}** symbols changed · **{}** other files affected · **{}** test files to run · features: {}",
        r.base,
        r.changed.len(),
        n_syms,
        i.files.len(),
        r.tests.len(),
        feats
    ));
    let mut changed = String::from("### Changed\n");
    for (p, syms) in r.changed.iter().take(30) {
        changed.push_str(&format!(
            "- {p}: {}\n",
            syms.iter()
                .map(|s| format!("`{s}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    for p in r.deleted.iter().take(30) {
        changed.push_str(&format!("- {p}: **deleted**\n"));
    }
    out.push(changed.trim_end().to_string());
    if !i.routes.is_empty() {
        out.push(format!(
            "### Routes and screens\n{}",
            i.routes
                .iter()
                .map(|(n, p, l)| format!("- `{n}` ({p}:{l})"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    if !i.ui.is_empty() {
        out.push(format!(
            "### UI that shows it\n{}",
            places(&i.ui.iter().collect::<Vec<_>>(), 15)
        ));
    }
    let uses: Vec<&Place> = i
        .direct
        .iter()
        .chain(i.indirect.iter())
        .filter(|p| !r.changed.iter().any(|(c, _)| c == &p.path))
        .collect();
    if !uses.is_empty() {
        out.push(format!("### Code that uses it\n{}", places(&uses, 25)));
    }
    for ev in &i.events {
        if !ev.others.is_empty() {
            let other = if ev.role == "emits" {
                "listened to by"
            } else {
                "emitted by"
            };
            out.push(format!(
                "### Event `{}` ({}) — {other}\n{}",
                ev.event,
                ev.role,
                places(&ev.others.iter().collect::<Vec<_>>(), 10)
            ));
        }
    }
    if !r.elsewhere.is_empty() {
        let lines: Vec<String> = r
            .elsewhere
            .iter()
            .filter(|c| !c.is_test)
            .take(25)
            .map(|c| {
                format!(
                    "- {}: {}:{} `{}` in `{}` → `{}`",
                    c.repo, c.path, c.line, c.request, c.symbol, c.route
                )
            })
            .collect();
        if !lines.is_empty() {
            out.push(format!(
                "### Other repositories calling the changed routes\n{}",
                lines.join("\n")
            ));
        }
    }
    let mut tests: Vec<String> = r.tests.iter().map(|t| format!("- [ ] {t}")).collect();
    let mut seen = BTreeSet::new();
    for c in r.elsewhere.iter().filter(|c| c.is_test) {
        if seen.insert(format!("{}:{}", c.repo, c.path)) {
            tests.push(format!("- [ ] {}: {}", c.repo, c.path));
        }
    }
    if tests.len() > 60 {
        let more = tests.len() - 60;
        tests.truncate(60);
        tests.push(format!("- … and {more} more"));
    }
    out.push(if tests.is_empty() {
        "### Tests to run\nNone found that cover this code: consider adding one.".to_string()
    } else {
        format!("### Tests to run\n{}", tests.join("\n"))
    });
    out.push("<sub>Generated by agent-memory from the code map; links are found by name and route, so check anything surprising.</sub>".into());
    fit_comment(out.join("\n\n"))
}

/// GitHub refuses comments over 65,536 characters (#34): cut, keeping the marker.
pub fn fit_comment(text: String) -> String {
    const MAX: usize = 60_000;
    if text.chars().count() <= MAX {
        return text;
    }
    let mut cut: String = text.chars().take(MAX).collect();
    if let Some(i) = cut.rfind('\n') {
        cut.truncate(i);
    }
    cut.push_str(
        "\n\n… (cut: the full report is in the job summary or `agent-memory impact --diff`)",
    );
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hunks() {
        let d = "diff --git a/src/a.ts b/src/a.ts\n--- a/src/a.ts\n+++ b/src/a.ts\n@@ -3,0 +4,2 @@ x\n+a\n+b\n@@ -10 +12 @@\n-c\n+d\ndiff --git a/old.go b/old.go\n--- a/old.go\n+++ /dev/null\n@@ -1,5 +0,0 @@\n";
        let c = parse_diff(d);
        assert_eq!(
            c[0],
            FileChange {
                path: "src/a.ts".into(),
                lines: vec![(4, 5), (12, 12)],
                deleted: false
            }
        );
        assert_eq!((c[1].path.as_str(), c[1].deleted), ("old.go", true));
    }
}
