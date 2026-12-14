//! A workspace: the repositories of one product (backend, web, mobile, infra).
//! Search runs over all of them, and the impact of a backend change follows
//! its routes into the web and mobile code that calls them.

use super::api::{route_key, score};
use super::cache::ParseCache;
use super::git::{git_top_level, repo_id};
use super::impact::ImpactReport;
use super::indexer::cache_path;
use super::service::CodeService;
use super::store::{SymbolRow, WhereOptions};
use crate::config::settings_for;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    /// Short name: the repository's last path segment (`shop-api`).
    pub name: String,
    pub root: PathBuf,
}

fn norm(s: &str) -> String {
    let s = s.trim().to_lowercase();
    let s = s.split_once("://").map(|(_, r)| r.to_string()).unwrap_or(s);
    let s = s
        .strip_prefix("git@")
        .map(|r| r.replacen(':', "/", 1))
        .unwrap_or(s);
    s.trim_end_matches('/').trim_end_matches(".git").to_string()
}

fn short(id: &str) -> String {
    norm(id).rsplit('/').next().unwrap_or("").to_string()
}

/// Does `wanted` (`acme/shop-api`, a URL, or `shop-api`) name the repository at `root`?
/// The origin URL from `.git/config` without starting git (#34); git for linked worktrees.
fn origin_of(root: &Path) -> String {
    if let Ok(cfg) = std::fs::read_to_string(root.join(".git").join("config")) {
        let mut in_origin = false;
        for l in cfg.lines() {
            let t = l.trim();
            if t.starts_with('[') {
                in_origin = t == "[remote \"origin\"]";
            } else if in_origin {
                if let Some(u) = t
                    .strip_prefix("url")
                    .map(|r| r.trim_start())
                    .and_then(|r| r.strip_prefix('='))
                {
                    return u.trim().to_string();
                }
            }
        }
        return String::new();
    }
    repo_id(root)
}

fn names(wanted: &str, root: &Path) -> bool {
    let w = norm(wanted);
    if !w.contains('/') {
        let folder = root
            .file_name()
            .map(|f| f.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        return folder == w;
    }
    let id = norm(&origin_of(root));
    let folder = root
        .file_name()
        .map(|f| f.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    // owner/name or a URL: the remote must end with it; a bare name: the folder's name
    // only (`api` must not match every repository called .../api, #34)
    if w.contains('/') {
        id == w || id.ends_with(&format!("/{w}"))
    } else {
        folder == w
    }
}

/// Git working trees among `dirs` and their direct sub-folders.
fn candidates(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for d in dirs {
        let Ok(rd) = std::fs::read_dir(d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.join(".git").exists() {
                out.push(p);
            }
        }
    }
    out
}

/// The workspace of the repository at `root`: itself first, then each listed
/// repository found next to it or in the person's `workspace.paths`.
/// Cached for a minute (#34): search and impact ask more than once per call.
pub fn members(root: &Path) -> Vec<Member> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    type Members = Mutex<HashMap<PathBuf, (Instant, Vec<Member>)>>;
    static CACHE: OnceLock<Members> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some((at, m)) = cache.lock().ok().and_then(|c| c.get(root).cloned()) {
        if at.elapsed() < Duration::from_secs(60) {
            return m;
        }
    }
    let m = members_uncached(root);
    if let Ok(mut c) = cache.lock() {
        c.insert(root.to_path_buf(), (Instant::now(), m.clone()));
    }
    m
}

fn members_uncached(root: &Path) -> Vec<Member> {
    let root = git_top_level(root).unwrap_or_else(|| root.to_path_buf());
    let me = Member {
        name: short(&repo_id(&root)),
        root: root.clone(),
    };
    let Ok(settings) = settings_for(Some(&root)) else {
        return vec![me];
    };
    let ws = settings.workspace;
    if ws.repos.is_empty() && ws.paths.is_empty() {
        return vec![me];
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let expand = |p: &str| -> PathBuf {
        let p = p
            .strip_prefix("~/")
            .map(|r| home.join(r))
            .unwrap_or_else(|| PathBuf::from(p));
        if p.is_absolute() {
            p
        } else {
            root.join(p)
        }
    };
    let given: Vec<PathBuf> = ws.paths.iter().map(|p| expand(p)).collect();
    let mut search: Vec<PathBuf> = root
        .parent()
        .map(|p| vec![p.to_path_buf()])
        .unwrap_or_default();
    search.extend(given.iter().cloned());
    let mut pool: Vec<PathBuf> = given
        .iter()
        .filter(|p| p.join(".git").exists())
        .cloned()
        .collect();
    pool.extend(candidates(&search));
    let mut out = vec![me];
    for p in pool {
        let Ok(p) = std::fs::canonicalize(&p) else {
            continue;
        };
        if out.iter().any(|m| m.root == p) {
            continue;
        }
        // listed by the team, or a clone the person pointed to
        let listed = ws.repos.iter().any(|w| names(w, &p));
        let pointed = given
            .iter()
            .any(|g| std::fs::canonicalize(g).ok().as_ref() == Some(&p));
        if listed || pointed {
            out.push(Member {
                name: short(&repo_id(&p)),
                root: p,
            });
        }
    }
    out
}

/// The other members' code maps, brought up to date (incrementally).
pub fn open_others(code: &CodeService) -> Vec<(Member, CodeService)> {
    let mut cache = ParseCache::open(&cache_path(&code.home)).ok();
    members(&code.root)
        .into_iter()
        .skip(1)
        .filter_map(|m| {
            let mut other = CodeService::open(&m.root, &code.home).ok()?;
            other.max_files = code.max_files;
            other.refresh(cache.as_mut()).ok()?;
            Some((m, other))
        })
        .collect()
}

/// `where_is` over every repository of the workspace; paths of other
/// repositories are shown as `<repo>:<path>`. Words are translated with this
/// repository's glossary and feature names, then each repository's own.
pub fn where_everywhere(
    code: &CodeService,
    query: &str,
    limit: usize,
    kinds: &[String],
    include_tests: bool,
) -> Vec<SymbolRow> {
    let all = code.where_is(query, limit, kinds, include_tests);
    let terms = code.expand(query).terms;
    let mut others_hits: Vec<Vec<SymbolRow>> = Vec::new();
    for (m, other) in open_others(code) {
        let mut mine = Vec::new();
        let mut hits = other.where_is(query, limit, kinds, include_tests);
        if !terms.is_empty() {
            let opts = WhereOptions {
                limit,
                kinds: kinds.to_vec(),
                include_tests,
                terms: Some(terms.clone()),
            };
            for h in other.index.where_is(query, &opts).unwrap_or_default() {
                if !hits.iter().any(|x| x.id == h.id) {
                    hits.push(h);
                }
            }
        }
        for mut h in hits {
            h.path = format!("{}:{}", m.name, h.path);
            mine.push(h);
        }
        others_hits.push(mine);
    }
    // scores of different indexes do not compare (#34): take results by rank,
    // in turn from each repository, this one first
    let mut lists: Vec<Vec<SymbolRow>> = vec![all];
    lists.extend(others_hits);
    let mut merged = Vec::new();
    let mut rank = 0;
    while merged.len() < limit && lists.iter().any(|l| rank < l.len()) {
        for l in &lists {
            if let Some(h) = l.get(rank) {
                if merged.len() < limit {
                    merged.push(h.clone());
                }
            }
        }
        rank += 1;
    }
    merged
}

/// A request in another repository that calls one of the routes a change reaches.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Caller {
    pub repo: String,
    pub path: String,
    pub line: i64,
    pub symbol: String,
    pub request: String,
    pub route: String,
    pub is_test: bool,
}

/// Requests in the other repositories that reach `routes` (route names such as `POST /receipts/:id`).
pub fn callers_elsewhere(others: &[(Member, CodeService)], routes: &[String]) -> Vec<Caller> {
    let keys: Vec<(String, (String, String))> = routes
        .iter()
        .filter_map(|r| route_key(r).map(|k| (r.clone(), k)))
        .collect();
    if keys.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (m, other) in others {
        let rows: Vec<(String, i64, String, String, bool)> = other
            .index
            .db
            .prepare(
                "SELECT f.path, e.line, COALESCE(s.qualname, '(file)'), e.target, f.is_test FROM edges e JOIN files f ON f.id = e.file_id LEFT JOIN symbols s ON s.id = e.from_symbol_id WHERE e.kind = 'request'",
            )
            .and_then(|mut st| st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get::<_, i64>(4)? == 1)))?.collect())
            .unwrap_or_default();
        for (path, line, symbol, target, is_test) in rows {
            let Some(req) = route_key(&target) else {
                continue;
            };
            let best = keys
                .iter()
                .map(|(name, k)| (score(k, &req), name))
                .filter(|(s, _)| *s > 0)
                .max_by_key(|(s, _)| *s);
            if let Some((_, route)) = best {
                out.push(Caller {
                    repo: m.name.clone(),
                    path,
                    line,
                    symbol,
                    request: target,
                    route: route.clone(),
                    is_test,
                });
            }
        }
    }
    out.sort_by(|a, b| (&a.repo, &a.path, a.line).cmp(&(&b.repo, &b.path, b.line)));
    out
}

/// The routes an impact reaches: those it lists, and targets that are routes.
pub fn routes_of(r: &ImpactReport) -> Vec<String> {
    let mut out: Vec<String> = r.routes.iter().map(|x| x.0.clone()).collect();
    for t in &r.targets {
        if t.1 == "route" && !out.contains(&t.0) {
            out.push(t.0.clone());
        }
    }
    out
}

pub fn format_callers(callers: &[Caller]) -> String {
    if callers.is_empty() {
        return String::new();
    }
    let mut s = String::from("\nOther repositories of the workspace calling these routes:\n");
    for c in callers.iter().filter(|c| !c.is_test).take(40) {
        s.push_str(&format!(
            "- {}:{}:{} {} in {} → {}\n",
            c.repo, c.path, c.line, c.request, c.symbol, c.route
        ));
    }
    let tests: Vec<String> = {
        let mut t: Vec<String> = callers
            .iter()
            .filter(|c| c.is_test)
            .map(|c| format!("{}:{}", c.repo, c.path))
            .collect();
        t.dedup();
        t
    };
    if !tests.is_empty() {
        s.push_str("Tests in other repositories to run:\n");
        for t in tests {
            s.push_str(&format!("- {t}\n"));
        }
    }
    s
}
