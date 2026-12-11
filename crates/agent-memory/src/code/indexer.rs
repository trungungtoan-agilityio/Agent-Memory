//! Bring the index of a working tree up to date: list source files, hash
//! them, parse the changed ones **in parallel**, store, resolve edges.

use super::cache::ParseCache;
use super::extract::{extract_for, is_test_path, Extraction, EXTRACT_VERSION};
use super::git::git;
use super::languages::{language_for, Lang};
use super::store::{CodeIndex, FileInfo};
use rayon::prelude::*;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const MAX_FILE_BYTES: u64 = 1024 * 1024;
const SKIP_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    "dist",
    "build",
    "out",
    "coverage",
    ".next",
    ".nuxt",
    ".turbo",
    ".cache",
    "vendor",
    "venv",
    ".venv",
    "__pycache__",
    "site-packages",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
    "migrations",
];

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Where the index of a working tree lives: `<home>/code/<name>-<sha1(root)[..10]>.db`.
pub fn index_path(root: &Path, home: &Path) -> PathBuf {
    let dir = home.join("code");
    let _ = std::fs::create_dir_all(&dir);
    let id = sha1_smol::Sha1::from(root.to_string_lossy().as_bytes())
        .digest()
        .to_string();
    let name: String = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    dir.join(format!("{name}-{}.db", &id[..10]))
}

pub fn cache_path(home: &Path) -> PathBuf {
    let dir = home.join("code");
    let _ = std::fs::create_dir_all(&dir);
    dir.join("parse-cache.db")
}

/// Source files of a working tree: tracked and untracked-but-not-ignored.
pub fn list_source_files(root: &Path) -> Vec<String> {
    let mut files: Vec<String> = match git(
        root,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    ) {
        Some(out) => out
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect(),
        None => {
            let mut v = Vec::new();
            walk(root, root, &mut v);
            v
        }
    };
    files.retain(|f| language_for(f).is_some() && !f.split('/').any(|p| SKIP_DIRS.contains(&p)));
    files.sort();
    files.dedup();
    files
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let path = e.path();
        match e.file_type() {
            Ok(t) if t.is_dir() => {
                if !SKIP_DIRS.contains(&name.as_str()) && !name.starts_with('.') {
                    walk(root, &path, out);
                }
            }
            Ok(t) if t.is_file() => {
                if let Ok(rel) = path.strip_prefix(root) {
                    out.push(rel.to_string_lossy().replace('\\', "/"));
                }
            }
            _ => {}
        }
    }
}

/// `compilerOptions.paths` from tsconfig/jsconfig, made relative to the root.
pub fn read_path_aliases(root: &Path) -> Vec<(String, Vec<String>)> {
    for name in ["tsconfig.json", "jsconfig.json"] {
        let Ok(text) = std::fs::read_to_string(root.join(name)) else {
            continue;
        };
        let cleaned = strip_json_comments(&text);
        let Ok(cfg) = serde_json::from_str::<serde_json::Value>(&cleaned) else {
            return Vec::new();
        };
        let opts = &cfg["compilerOptions"];
        let base = opts["baseUrl"]
            .as_str()
            .unwrap_or(".")
            .trim_start_matches("./")
            .trim_start_matches('.')
            .to_string();
        let mut out = Vec::new();
        if let Some(paths) = opts["paths"].as_object() {
            for (k, v) in paths {
                let targets = v
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|t| t.as_str())
                            .map(|t| {
                                if base.is_empty() {
                                    t.to_string()
                                } else {
                                    format!("{base}/{t}")
                                }
                            })
                            .map(|t| t.trim_start_matches("./").to_string())
                            .collect()
                    })
                    .unwrap_or_default();
                out.push((k.clone(), targets));
            }
        }
        return out;
    }
    Vec::new()
}

/// Remove // and /* */ comments (outside strings) and trailing commas.
fn strip_json_comments(s: &str) -> String {
    let b: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let (mut i, mut in_str) = (0, false);
    while i < b.len() {
        let c = b[i];
        if in_str {
            out.push(c);
            if c == '\\' && i + 1 < b.len() {
                out.push(b[i + 1]);
                i += 1;
            } else if c == '"' {
                in_str = false;
            }
        } else if c == '"' {
            in_str = true;
            out.push(c);
        } else if c == '/' && b.get(i + 1) == Some(&'/') {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
            continue;
        } else if c == '/' && b.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == '*' && b[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            continue;
        } else {
            out.push(c);
        }
        i += 1;
    }
    // trailing commas before } or ]
    let mut cleaned = String::with_capacity(out.len());
    let chars: Vec<char> = out.chars().collect();
    for (k, &c) in chars.iter().enumerate() {
        if c == ',' {
            let next = chars[k + 1..].iter().find(|x| !x.is_whitespace());
            if matches!(next, Some('}') | Some(']')) {
                continue;
            }
        }
        cleaned.push(c);
    }
    cleaned
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct IndexReport {
    pub root: String,
    pub files: usize,
    pub parsed: usize,
    pub removed: usize,
    pub skipped: usize,
    pub ms: u128,
    pub resolved: usize,
    pub edges: usize,
    pub cache_hits: usize,
}

thread_local! {
    static PARSERS: std::cell::RefCell<Vec<(Lang, tree_sitter::Parser)>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn parse_one(lang: Lang, text: &[u8]) -> Option<Extraction> {
    PARSERS.with(|cell| {
        let mut parsers = cell.borrow_mut();
        if !parsers.iter().any(|(l, _)| *l == lang) {
            let mut p = tree_sitter::Parser::new();
            p.set_language(&lang.grammar()).ok()?;
            parsers.push((lang, p));
        }
        let parser = &mut parsers.iter_mut().find(|(l, _)| *l == lang)?.1;
        let tree = parser.parse(text, None)?;
        Some(extract_for(lang, &tree, text))
    })
}

fn pool() -> &'static rayon::ThreadPool {
    static POOL: std::sync::OnceLock<rayon::ThreadPool> = std::sync::OnceLock::new();
    // deep syntax trees recurse: give the workers a large stack
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .stack_size(64 * 1024 * 1024)
            .build()
            .expect("thread pool")
    })
}

/// Re-index what changed. Only files whose content hash changed are parsed again.
pub fn index_repo(
    root: &Path,
    index: &CodeIndex,
    cache: Option<&mut ParseCache>,
    max_files: usize,
) -> Result<IndexReport, String> {
    let started = Instant::now();
    let files = list_source_files(root);
    if files.len() > max_files {
        return Err(format!(
            "{} has {} source files, more than codeMap.maxFiles ({max_files}); not indexed",
            root.display(),
            files.len()
        ));
    }
    let same_extractor =
        index.get_meta("extract_version").as_deref() == Some(&EXTRACT_VERSION.to_string());
    let known = if same_extractor {
        index.file_hashes().map_err(|e| e.to_string())?
    } else {
        Default::default()
    };

    // read and hash in parallel
    struct Changed {
        path: String,
        lang: Lang,
        hash: String,
        text: Vec<u8>,
    }
    let read: Vec<(String, Option<Changed>, bool)> = pool().install(|| {
        files
            .par_iter()
            .map(|path| {
                let abs = root.join(path);
                match std::fs::metadata(&abs) {
                    Ok(m) if m.len() > MAX_FILE_BYTES => return (path.clone(), None, true),
                    Err(_) => return (path.clone(), None, false),
                    _ => {}
                }
                let Ok(text) = std::fs::read(&abs) else {
                    return (path.clone(), None, false);
                };
                let hash = sha1_smol::Sha1::from(&text).digest().to_string();
                if known.get(path) == Some(&hash) {
                    return (path.clone(), None, false);
                }
                let lang = language_for(path).expect("listed files have a language");
                (
                    path.clone(),
                    Some(Changed {
                        path: path.clone(),
                        lang,
                        hash,
                        text,
                    }),
                    false,
                )
            })
            .collect()
    });
    let skipped = read.iter().filter(|(_, _, s)| *s).count();
    let seen: HashSet<String> = read
        .iter()
        .filter(|(_, _, s)| !s)
        .map(|(p, _, _)| p.clone())
        .collect();
    let changed: Vec<Changed> = read.into_iter().filter_map(|(_, c, _)| c).collect();

    // cached parses first, then parse the rest in parallel
    let mut cache = cache;
    let mut ready: Vec<(usize, Extraction)> = Vec::new();
    let mut todo: Vec<usize> = Vec::new();
    for (i, c) in changed.iter().enumerate() {
        match cache
            .as_deref_mut()
            .and_then(|k| k.get(&c.hash, c.lang.name()))
        {
            Some(x) => ready.push((i, x)),
            None => todo.push(i),
        }
    }
    let hits = ready.len();
    let parsed_now: Vec<(usize, Option<Extraction>)> = pool().install(|| {
        todo.par_iter()
            .map(|&i| (i, parse_one(changed[i].lang, &changed[i].text)))
            .collect()
    });
    let now = now_ms();
    let mut fresh = Vec::new();
    let mut parse_failed = 0;
    for (i, x) in parsed_now {
        match x {
            Some(x) => {
                fresh.push((
                    changed[i].hash.clone(),
                    changed[i].lang.name().to_string(),
                    x.clone(),
                ));
                ready.push((i, x));
            }
            None => parse_failed += 1,
        }
    }
    if let Some(c) = cache.as_deref() {
        c.put_many(&fresh, now).map_err(|e| e.to_string())?;
    }

    // routes that come from where a file lives (Next.js), not from its text
    let next = super::api::next_roots(&files);
    if !next.is_empty() {
        for (i, x) in ready.iter_mut() {
            super::api::next_routes(&changed[*i].path, &next, x);
        }
    }

    // write in batches (short write transactions: other processes may read)
    ready.sort_by_key(|(i, _)| *i);
    for chunk in ready.chunks(500) {
        index
            .db
            .execute_batch("BEGIN IMMEDIATE")
            .map_err(|e| e.to_string())?;
        for (i, x) in chunk {
            let c = &changed[*i];
            let lines = c.text.iter().filter(|&&b| b == b'\n').count() + 1;
            let info = FileInfo {
                path: &c.path,
                lang: c.lang.name(),
                hash: &c.hash,
                size: c.text.len(),
                lines,
                is_test: is_test_path(&c.path),
            };
            if let Err(e) = index.put_file(&info, x, now) {
                let _ = index.db.execute_batch("ROLLBACK");
                return Err(e.to_string());
            }
        }
        index
            .db
            .execute_batch("COMMIT")
            .map_err(|e| e.to_string())?;
    }

    let mut removed = 0;
    for path in index.file_hashes().map_err(|e| e.to_string())?.keys() {
        if !seen.contains(path) {
            index.remove_file(path).map_err(|e| e.to_string())?;
            removed += 1;
        }
    }
    let parsed = ready.len();
    let (resolved, edges) = if parsed > 0 || removed > 0 {
        index
            .resolve(&read_path_aliases(root))
            .map_err(|e| e.to_string())?
    } else {
        (0, 0)
    };
    let set = |k: &str, v: &str| index.set_meta(k, v).map_err(|e| e.to_string());
    set("extract_version", &EXTRACT_VERSION.to_string())?;
    set("root", &root.to_string_lossy())?;
    set("indexed_at", &now_ms().to_string())?;
    if let Some(head) = git(root, &["rev-parse", "HEAD"]) {
        set("head", head.trim())?;
    }
    Ok(IndexReport {
        root: root.to_string_lossy().into_owned(),
        files: files.len(),
        parsed,
        removed,
        skipped: skipped + parse_failed,
        ms: started.elapsed().as_millis(),
        resolved,
        edges,
        cache_hits: hits,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_comments_and_trailing_commas() {
        let s = strip_json_comments("{ // c\n \"a\": \"//not\", /* x */ \"b\": [1,2,], }");
        let v: serde_json::Value = serde_json::from_str(&s).unwrap();
        assert_eq!(v["a"], "//not");
        assert_eq!(v["b"][1], 2);
    }
}
