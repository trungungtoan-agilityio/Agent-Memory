//! Files grouped into features ("receipt", "enrollment", …) from their paths,
//! without a model. A port of `src/code/features.ts` (same rules, same keys).

use super::names::split_identifier;
use super::store::CodeIndex;
use indexmap::{IndexMap, IndexSet};
use rusqlite::params;

const GENERIC: &[&str] = &[
    "components",
    "component",
    "pages",
    "page",
    "views",
    "view",
    "screens",
    "screen",
    "ui",
    "hooks",
    "services",
    "service",
    "controllers",
    "controller",
    "models",
    "model",
    "entities",
    "entity",
    "dto",
    "dtos",
    "routes",
    "route",
    "router",
    "routers",
    "api",
    "apis",
    "store",
    "stores",
    "redux",
    "slices",
    "slice",
    "utils",
    "util",
    "helpers",
    "helper",
    "lib",
    "libs",
    "shared",
    "common",
    "core",
    "types",
    "typings",
    "interfaces",
    "constants",
    "config",
    "configs",
    "styles",
    "assets",
    "test",
    "tests",
    "__tests__",
    "spec",
    "specs",
    "mocks",
    "__mocks__",
    "fixtures",
    "modules",
    "module",
    "features",
    "feature",
    "domain",
    "domains",
    "containers",
    "layouts",
    "layout",
    "middleware",
    "middlewares",
    "schemas",
    "schema",
    "repositories",
    "repository",
    "providers",
    "actions",
    "reducers",
    "selectors",
    "i18n",
    "locales",
    "src",
    "app",
    "source",
    "client",
    "server",
    "frontend",
    "backend",
    "web",
    "public",
    "scripts",
    "packages",
    "package",
    "internal",
    "infra",
    "infrastructure",
    "adapters",
    "handlers",
    "handler",
    "jobs",
    "workers",
    "events",
    "listeners",
    "subscribers",
    "guards",
    "pipes",
    "interceptors",
    "decorators",
    "filters",
    "validators",
    "migrations",
    "seeds",
    "e2e",
    "integration",
    "unit",
];
const CONTAINERS: &[&str] = &[
    "modules", "module", "features", "feature", "domain", "domains", "apps", "packages", "samples",
    "sample", "examples", "example", "demos", "demo",
];
const STEM_STOP: &[&str] = &[
    "use", "get", "set", "create", "make", "with", "and", "for", "the", "new", "base", "default",
    "main",
];
const ROOT_DIRS: &[&str] = &[
    "src", "app", "lib", "source", "client", "server", "frontend", "backend", "web",
];

/// Bump when grouping rules change, so existing indexes regroup.
pub const FEATURES_VERSION: &str = "3";

pub fn singular(word: &str) -> String {
    let n = word.chars().count();
    if n > 4 && word.ends_with("ies") {
        return format!("{}y", &word[..word.len() - 3]);
    }
    if n > 4
        && ["ses", "xes", "ches", "shes"]
            .iter()
            .any(|e| word.ends_with(e))
    {
        return word[..word.len() - 2].to_string();
    }
    if n > 3 && word.ends_with('s') && !word.ends_with("ss") && !word.ends_with("us") {
        return word[..word.len() - 1].to_string();
    }
    word.to_string()
}

fn norm_key(segment: &str) -> String {
    split_identifier(segment)
        .iter()
        .map(|w| singular(w))
        .collect::<Vec<_>>()
        .join("-")
}

fn is_version_dir(d: &str) -> bool {
    let d = d.strip_prefix('v').unwrap_or(d);
    !d.is_empty() && d.chars().all(|c| c.is_ascii_digit())
}

fn strip_number_prefix(d: &str) -> &str {
    let digits = d.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits > 0 && matches!(d[digits..].chars().next(), Some('-') | Some('_')) {
        &d[digits + 1..]
    } else {
        d
    }
}

/// The feature key a path suggests from its folders, or None if all are generic.
pub fn folder_key(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.split('/').collect();
    let dirs = &parts[..parts.len().saturating_sub(1)];
    let mut i = 0;
    while i < dirs.len() {
        let d = dirs[i].to_lowercase();
        if d == "packages" || d == "apps" {
            i += 2; // the package name is a fallback only
            continue;
        }
        if GENERIC.contains(&d.as_str())
            || d.starts_with('.')
            || is_version_dir(&d)
            || d.starts_with('(')
            || CONTAINERS.contains(&d.as_str())
        {
            i += 1;
            continue;
        }
        if i > 0 && CONTAINERS.contains(&dirs[i - 1].to_lowercase().as_str()) {
            return Some(norm_key(strip_number_prefix(dirs[i])));
        }
        return Some(norm_key(dirs[i]));
    }
    None
}

fn stem_words(path: &str) -> Vec<String> {
    let base = path.rsplit('/').next().unwrap_or(path);
    let stem = base.split('.').next().unwrap_or("");
    split_identifier(stem)
        .iter()
        .map(|w| singular(w))
        .filter(|w| {
            !GENERIC.contains(&w.as_str())
                && !STEM_STOP.contains(&w.as_str())
                && w.chars().count() > 2
                && w != "index"
        })
        .collect()
}

fn package_name(path: &str) -> Option<String> {
    let mut it = path.split('/');
    let first = it.next()?;
    if first != "packages" && first != "apps" {
        return None;
    }
    let name = it.next()?;
    it.next()?; // must have something below
    Some(norm_key(name))
}

fn fallback_key(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').collect();
    let dirs: Vec<&str> = parts[..parts.len().saturating_sub(1)]
        .iter()
        .copied()
        .filter(|d| !ROOT_DIRS.contains(&d.to_lowercase().as_str()) && !d.starts_with('.'))
        .collect();
    match dirs.last() {
        Some(d) => {
            let k = norm_key(d);
            if k.is_empty() {
                "root".into()
            } else {
                k
            }
        }
        None => "root".into(),
    }
}

/// Assign every file to a feature key (insertion-ordered, like the TS Map).
pub fn group_files(paths: &[String]) -> IndexMap<String, Vec<String>> {
    let mut by_folder: IndexMap<&str, String> = IndexMap::new();
    let mut domains: IndexMap<String, f64> = IndexMap::new();
    for p in paths {
        if let Some(k) = folder_key(p) {
            *domains.entry(k.clone()).or_default() += 1.0;
            for w in k.split('-') {
                *domains.entry(w.to_string()).or_default() += 0.5;
            }
            by_folder.insert(p, k);
        }
    }
    let mut stem_count: IndexMap<String, usize> = IndexMap::new();
    for p in paths.iter().filter(|p| !by_folder.contains_key(p.as_str())) {
        let uniq: IndexSet<String> = stem_words(p).into_iter().collect();
        for w in uniq {
            *stem_count.entry(w).or_default() += 1;
        }
    }
    let mut groups: IndexMap<String, Vec<String>> = IndexMap::new();
    for p in paths {
        if let Some(k) = by_folder.get(p.as_str()) {
            groups.entry(k.clone()).or_default().push(p.clone());
            continue;
        }
        let words = stem_words(p);
        let known = words
            .iter()
            .find(|w| domains.contains_key(w.as_str()))
            .or_else(|| {
                words
                    .iter()
                    .find(|w| stem_count.get(w.as_str()).copied().unwrap_or(0) >= 2)
            });
        if let Some(known) = known {
            let matched = domains
                .keys()
                .find(|k| *k == known || k.split('-').next() == Some(known.as_str()))
                .cloned();
            groups
                .entry(matched.unwrap_or_else(|| known.clone()))
                .or_default()
                .push(p.clone());
            continue;
        }
        groups
            .entry(package_name(p).unwrap_or_else(|| fallback_key(p)))
            .or_default()
            .push(p.clone());
    }
    groups
}

pub fn title_of(key: &str) -> String {
    key.split('-')
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize, PartialEq)]
pub struct Label {
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub summary: String,
}

/// Recompute membership; names and aliases from labelling are kept, team labels win.
pub fn rebuild_features(
    index: &CodeIndex,
    labels: &IndexMap<String, Label>,
    now: i64,
) -> rusqlite::Result<usize> {
    let files: Vec<(i64, String)> = {
        let mut st = index.db.prepare("SELECT id, path FROM files")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let id_of: std::collections::HashMap<&str, i64> =
        files.iter().map(|(id, p)| (p.as_str(), *id)).collect();
    let paths: Vec<String> = files.iter().map(|(_, p)| p.clone()).collect();
    let groups = group_files(&paths);
    let db = &index.db;
    db.execute_batch("BEGIN IMMEDIATE")?;
    let r = (|| -> rusqlite::Result<()> {
        db.execute_batch("DELETE FROM feature_files")?;
        let mut upsert = db.prepare("INSERT INTO features (key, name) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET key = excluded.key RETURNING id")?;
        let mut link =
            db.prepare("INSERT OR IGNORE INTO feature_files (feature_id, file_id) VALUES (?, ?)")?;
        for (key, ps) in &groups {
            let id: i64 = upsert.query_row(params![key, title_of(key)], |r| r.get(0))?;
            for p in ps {
                link.execute(params![id, id_of[p.as_str()]])?;
            }
        }
        db.execute_batch(
            "DELETE FROM features WHERE id NOT IN (SELECT DISTINCT feature_id FROM feature_files)",
        )?;
        db.execute("INSERT INTO meta (key, value) VALUES ('features_version', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value", [FEATURES_VERSION])?;
        let mut label = db.prepare("UPDATE features SET name = ?, aliases = ?, summary = ?, labeled_at = COALESCE(labeled_at, ?) WHERE key = ?")?;
        for (key, l) in labels {
            label.execute(params![
                l.name,
                serde_json::to_string(&l.aliases).unwrap_or_default(),
                l.summary,
                now,
                key
            ])?;
        }
        Ok(())
    })();
    match r {
        Ok(()) => db.execute_batch("COMMIT")?,
        Err(e) => {
            let _ = db.execute_batch("ROLLBACK");
            return Err(e);
        }
    }
    Ok(groups.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_keys_as_typescript() {
        assert_eq!(singular("receipts"), "receipt");
        assert_eq!(singular("categories"), "category");
        assert_eq!(singular("status"), "status");
        assert_eq!(
            folder_key("src/receipts/receipt.service.ts").as_deref(),
            Some("receipt")
        );
        assert_eq!(folder_key("src/components/ui/Button.tsx"), None);
        assert_eq!(
            folder_key("src/modules/student-enrollments/x.ts").as_deref(),
            Some("student-enrollment")
        );
        assert_eq!(
            folder_key("sample/01-cats-app/src/cats.ts").as_deref(),
            Some("cat-app")
        );
    }

    #[test]
    fn layer_organised_files_join_their_domain() {
        let paths: Vec<String> = [
            "src/receipts/receipt.service.ts",
            "src/components/ReceiptForm.tsx",
            "src/hooks/useReceipt.ts",
            "src/services/invoice.service.ts",
            "src/controllers/invoice.controller.ts",
            "src/utils/date.ts",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let g = group_files(&paths);
        let mut r = g["receipt"].clone();
        r.sort();
        assert_eq!(
            r,
            [
                "src/components/ReceiptForm.tsx",
                "src/hooks/useReceipt.ts",
                "src/receipts/receipt.service.ts"
            ]
        );
        assert_eq!(g["invoice"].len(), 2);
        assert_eq!(title_of("bank-coverage"), "Bank Coverage");
    }
}
