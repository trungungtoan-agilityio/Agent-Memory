//! What a change can break. A port of `src/code/impact.ts`.

use super::extract::is_test_path;
use super::store::{symbol_from_row, CodeIndex, SymbolRow, SYMBOL_COLS};
use rusqlite::{params, params_from_iter};
use std::collections::{BTreeSet, HashSet};

#[derive(Debug, Clone, serde::Serialize)]
pub struct Place {
    pub path: String,
    pub line: i64,
    pub symbol: String,
    pub kind: String,
    pub depth: usize,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct EventSide {
    pub event: String,
    pub role: String, // emits | listens
    pub others: Vec<Place>,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ImpactReport {
    pub targets: Vec<(String, String, String, i64)>, // qualname, kind, path, line
    pub direct: Vec<Place>,
    pub indirect: Vec<Place>,
    pub events: Vec<EventSide>,
    pub ui: Vec<Place>,
    pub routes: Vec<(String, String, i64)>,
    pub tests: Vec<String>,
    pub files: Vec<String>,
    pub truncated: bool,
}

const MAX_PLACES: usize = 400;

/// Symbols a target names: `Class.method`, a name, or every symbol of a file path.
pub fn resolve_targets(index: &CodeIndex, target: &str) -> Vec<SymbolRow> {
    let path = target.trim_start_matches("./");
    if let Some(file) = index.get_file(path) {
        return index
            .db
            .prepare(&format!("SELECT {SYMBOL_COLS} FROM symbols s JOIN files f ON f.id = s.file_id WHERE s.file_id = ? AND s.kind NOT IN ('test')"))
            .and_then(|mut st| st.query_map([file.id], symbol_from_row)?.collect())
            .unwrap_or_default();
    }
    let named: Vec<SymbolRow> = index
        .symbols_named(target)
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.kind != "test")
        .collect();
    let non_test: Vec<SymbolRow> = named
        .iter()
        .filter(|s| !is_test_path(&s.path))
        .cloned()
        .collect();
    if non_test.is_empty() {
        named
    } else {
        non_test
    }
}

struct Hit {
    file_id: i64,
    path: String,
    line: i64,
    kind: String,
    from_id: Option<i64>,
    from_qual: Option<String>,
    from_kind: Option<String>,
}

pub fn impact_of(index: &CodeIndex, targets: &[SymbolRow], max_depth: usize) -> ImpactReport {
    let db = &index.db;
    let users_of = |id: i64| -> Vec<Hit> {
        db.prepare_cached(
            "SELECT e.file_id, f.path, e.line, e.kind, e.from_symbol_id, s.qualname, s.kind
             FROM edges e JOIN files f ON f.id = e.file_id LEFT JOIN symbols s ON s.id = e.from_symbol_id WHERE e.target_symbol_id = ?",
        )
        .and_then(|mut st| {
            st.query_map([id], |r| Ok(Hit { file_id: r.get(0)?, path: r.get(1)?, line: r.get(2)?, kind: r.get(3)?, from_id: r.get(4)?, from_qual: r.get(5)?, from_kind: r.get(6)? }))?
                .collect()
        })
        .unwrap_or_default()
    };
    let file_importers = |file_id: i64| -> Vec<Hit> {
        db.prepare_cached(
            "SELECT e.file_id, f.path, e.line, e.kind, e.from_symbol_id FROM edges e JOIN files f ON f.id = e.file_id
             WHERE e.kind = 'import' AND e.target_file_id = ? AND e.target IN ('*', 'default')",
        )
        .and_then(|mut st| {
            st.query_map([file_id], |r| Ok(Hit { file_id: r.get(0)?, path: r.get(1)?, line: r.get(2)?, kind: r.get(3)?, from_id: r.get(4)?, from_qual: None, from_kind: None }))?
                .collect()
        })
        .unwrap_or_default()
    };
    let children = |id: i64| -> Vec<i64> {
        db.prepare_cached("SELECT id FROM symbols WHERE parent_id = ?")
            .and_then(|mut st| st.query_map([id], |r| r.get(0))?.collect())
            .unwrap_or_default()
    };

    let target_files: HashSet<i64> = targets.iter().map(|t| t.file_id).collect();
    let mut seen: Vec<i64> = targets.iter().map(|t| t.id).collect();
    let mut seen_set: HashSet<i64> = seen.iter().copied().collect();
    let mut frontier = seen.clone();
    // members of a class are part of it
    for id in frontier.clone() {
        for c in children(id) {
            if seen_set.insert(c) {
                seen.push(c);
                frontier.push(c);
            }
        }
    }
    let inside = seen_set.clone();
    let mut places: Vec<Place> = Vec::new();
    let mut truncated = false;
    let mut depth = 1;
    while depth <= max_depth && !frontier.is_empty() {
        let mut next = Vec::new();
        'outer: for id in &frontier {
            let mut hits = users_of(*id);
            if depth == 1 {
                if let Some(t) = targets.iter().find(|t| t.id == *id && t.kind == "file") {
                    hits.extend(file_importers(t.file_id));
                }
            }
            for h in hits {
                if target_files.contains(&h.file_id) && depth == 1 && h.kind == "import" {
                    continue;
                }
                if h.from_id.is_some_and(|f| inside.contains(&f)) {
                    continue;
                }
                if places.len() >= MAX_PLACES {
                    truncated = true;
                    break 'outer;
                }
                places.push(Place {
                    path: h.path.clone(),
                    line: h.line,
                    symbol: h.from_qual.clone().unwrap_or_else(|| "(file)".into()),
                    kind: h.kind.clone(),
                    depth,
                });
                if let Some(f) = h.from_id {
                    if h.from_kind.as_deref() != Some("test") && seen_set.insert(f) {
                        seen.push(f);
                        next.push(f);
                    }
                }
            }
        }
        frontier = next;
        depth += 1;
    }

    let marks = vec!["?"; seen.len()].join(",");
    let own_events: Vec<(String, String)> = if seen.is_empty() {
        Vec::new()
    } else {
        db.prepare(&format!("SELECT DISTINCT kind, target FROM edges WHERE kind IN ('emit','listen') AND from_symbol_id IN ({marks})"))
            .and_then(|mut st| st.query_map(params_from_iter(seen.iter()), |r| Ok((r.get(0)?, r.get(1)?)))?.collect())
            .unwrap_or_default()
    };
    let events: Vec<EventSide> = own_events
        .into_iter()
        .map(|(kind, target)| {
            let other_kind = if kind == "emit" { "listen" } else { "emit" };
            let others = db
                .prepare_cached(
                    "SELECT f.path, e.line, COALESCE(s.qualname, '(file)'), e.kind FROM edges e JOIN files f ON f.id = e.file_id
                     LEFT JOIN symbols s ON s.id = e.from_symbol_id WHERE e.kind = ? AND e.target = ? ORDER BY f.path, e.line LIMIT 50",
                )
                .and_then(|mut st| st.query_map(params![other_kind, target], |r| Ok(Place { path: r.get(0)?, line: r.get(1)?, symbol: r.get(2)?, kind: r.get(3)?, depth: 1 }))?.collect())
                .unwrap_or_default();
            EventSide { event: target, role: if kind == "emit" { "emits".into() } else { "listens".into() }, others }
        })
        .collect();
    let routes: Vec<(String, String, i64)> = if seen.is_empty() {
        Vec::new()
    } else {
        db.prepare(&format!(
            "SELECT r.name, f.path, r.start_line FROM edges e JOIN symbols r ON r.id = e.from_symbol_id JOIN files f ON f.id = r.file_id
             WHERE e.kind = 'handles' AND e.target_symbol_id IN ({marks})
             UNION
             SELECT r.name, f.path, r.start_line FROM symbols r JOIN files f ON f.id = r.file_id
             WHERE r.kind = 'route' AND r.id IN ({marks})"
        ))
        .and_then(|mut st| st.query_map(params_from_iter(seen.iter().chain(seen.iter())), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect())
        .unwrap_or_default()
    };

    places.sort_by(|a, b| {
        a.depth
            .cmp(&b.depth)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.line.cmp(&b.line))
    });
    let non_test: Vec<Place> = places
        .iter()
        .filter(|p| !is_test_path(&p.path))
        .cloned()
        .collect();
    let mut files: BTreeSet<String> = non_test.iter().map(|p| p.path.clone()).collect();
    for t in targets {
        files.remove(&t.path);
    }
    for ev in &events {
        for o in &ev.others {
            if !is_test_path(&o.path) {
                files.insert(o.path.clone());
            }
        }
    }
    let mut tests: BTreeSet<String> = places
        .iter()
        .filter(|p| is_test_path(&p.path))
        .map(|p| p.path.clone())
        .collect();
    let mut file_ids: Vec<i64> = target_files.iter().copied().collect();
    for p in &non_test {
        if let Some(f) = index.get_file(&p.path) {
            if !file_ids.contains(&f.id) {
                file_ids.push(f.id);
            }
        }
    }
    if !file_ids.is_empty() {
        let sql = format!(
            "SELECT DISTINCT f.path FROM edges e JOIN files f ON f.id = e.file_id WHERE f.is_test = 1 AND e.kind = 'import' AND e.target_file_id IN ({})",
            vec!["?"; file_ids.len()].join(",")
        );
        let rows: Vec<String> = db
            .prepare(&sql)
            .and_then(|mut st| {
                st.query_map(params_from_iter(file_ids.iter()), |r| r.get(0))?
                    .collect()
            })
            .unwrap_or_default();
        tests.extend(rows);
    }
    let is_ui =
        |p: &Place| p.kind == "render" || p.path.ends_with(".tsx") || p.path.ends_with(".jsx");
    ImpactReport {
        targets: targets
            .iter()
            .filter(|t| t.kind != "file" || targets.len() == 1)
            .map(|t| {
                (
                    t.qualname.clone(),
                    t.kind.clone(),
                    t.path.clone(),
                    t.start_line,
                )
            })
            .collect(),
        direct: non_test.iter().filter(|p| p.depth == 1).cloned().collect(),
        indirect: non_test.iter().filter(|p| p.depth > 1).cloned().collect(),
        ui: non_test.iter().filter(|p| is_ui(p)).cloned().collect(),
        events,
        routes,
        tests: tests.into_iter().collect(),
        files: files.into_iter().collect(),
        truncated,
    }
}

fn list(places: &[Place], max: usize) -> String {
    let mut lines: Vec<String> = places
        .iter()
        .take(max)
        .map(|p| format!("- {}:{} {} in {}", p.path, p.line, p.kind, p.symbol))
        .collect();
    if places.len() > max {
        lines.push(format!("- … {} more", places.len() - max));
    }
    lines.join("\n")
}

pub fn format_impact(r: &ImpactReport) -> String {
    let max = 25;
    if r.targets.is_empty() {
        return "No such symbol or file in the index.".into();
    }
    let head = if r.targets.len() == 1 {
        format!("{} ({}:{})", r.targets[0].0, r.targets[0].2, r.targets[0].3)
    } else {
        format!("{} symbols in {}", r.targets.len(), r.targets[0].2)
    };
    let mut out = vec![
        format!("## Impact of changing {head}"),
        format!(
            "{} other files affected · {} direct uses · {} indirect · {} test files{}",
            r.files.len(),
            r.direct.len(),
            r.indirect.len(),
            r.tests.len(),
            if r.truncated { " (truncated)" } else { "" }
        ),
    ];
    if !r.direct.is_empty() {
        out.push(format!("Direct uses:\n{}", list(&r.direct, max)));
    }
    if !r.indirect.is_empty() {
        out.push(format!(
            "Indirect (callers of callers):\n{}",
            list(&r.indirect, max.div_ceil(2))
        ));
    }
    if !r.routes.is_empty() {
        out.push(format!(
            "Routes:\n{}",
            r.routes
                .iter()
                .map(|(n, p, l)| format!("- {n} ({p}:{l})"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    if !r.ui.is_empty() {
        out.push(format!("UI:\n{}", list(&r.ui, 10)));
    }
    for ev in &r.events {
        let other = if ev.role == "emits" {
            "listened to by"
        } else {
            "emitted by"
        };
        out.push(format!(
            "Event \"{}\" ({}) — {}:\n{}",
            ev.event,
            ev.role,
            other,
            if ev.others.is_empty() {
                "- nobody in the index".into()
            } else {
                list(&ev.others, 10)
            }
        ));
    }
    out.push(if r.tests.is_empty() {
        "Tests: none found that cover this code.".into()
    } else {
        format!(
            "Tests to run:\n{}",
            r.tests
                .iter()
                .map(|t| format!("- {t}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    });
    out.join("\n\n")
}
