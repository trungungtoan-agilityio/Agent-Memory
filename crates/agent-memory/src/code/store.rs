//! The code index of one working tree (SQLite): files, symbols, edges,
//! features. A port of `src/code/store.ts`.

use super::extract::Extraction;
use super::names::{path_terms, query_words, search_terms};
use super::schema::{migrate, CODE_MIGRATIONS};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Row};
use std::collections::{HashMap, HashSet};
use std::path::Path;

#[derive(Debug, Clone)]
pub struct FileRow {
    pub id: i64,
    pub path: String,
    pub hash: String,
    pub lines: i64,
    pub is_test: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SymbolRow {
    pub id: i64,
    pub file_id: i64,
    pub parent_id: Option<i64>,
    pub name: String,
    pub qualname: String,
    pub kind: String,
    pub exported: bool,
    pub start_line: i64,
    pub end_line: i64,
    pub signature: String,
    pub doc: String,
    pub path: String,
    pub is_test: bool,
    pub score: f64,
}

pub struct FileInfo<'a> {
    pub path: &'a str,
    pub lang: &'a str,
    pub hash: &'a str,
    pub size: usize,
    pub lines: usize,
    pub is_test: bool,
}

#[derive(Default, Clone)]
pub struct WhereOptions {
    pub limit: usize,
    pub kinds: Vec<String>,
    pub include_tests: bool,
    /// Already translated: each term lists alternatives, each a list of words.
    pub terms: Option<Vec<Vec<Vec<String>>>>,
}

/// Names too common to resolve across files by name alone.
const AMBIGUOUS: &[&str] = &[
    "get",
    "set",
    "map",
    "filter",
    "find",
    "push",
    "then",
    "catch",
    "on",
    "emit",
    "call",
    "apply",
    "bind",
    "toString",
    "parse",
    "stringify",
    "log",
    "error",
    "warn",
    "info",
    "debug",
    "run",
    "init",
    "start",
    "stop",
    "close",
    "open",
    "read",
    "write",
    "send",
    "update",
    "create",
    "delete",
    "remove",
    "add",
    "has",
    "keys",
    "values",
    "entries",
    "forEach",
    "reduce",
    "slice",
    "join",
    "split",
    "includes",
    "resolve",
    "reject",
    "next",
    "default",
    "constructor",
    "render",
    "use",
    "handle",
    "execute",
    "load",
];
const RESOLVE_EXTS: &[&str] = &[".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"];

/// What changed in an incremental index: file ids, and names they define(d).
#[derive(Debug, Default)]
pub struct ResolveScope {
    pub files: HashSet<i64>,
    pub names: HashSet<String>,
    /// edges elsewhere that pointed into a changed file (rewriting it cleared them)
    pub edges: HashSet<i64>,
}

pub const SYMBOL_COLS: &str = "s.id, s.file_id, s.parent_id, s.name, s.qualname, s.kind, s.exported, s.start_line, s.end_line, s.signature, s.doc, f.path, f.is_test";

pub fn symbol_from_row(r: &Row) -> rusqlite::Result<SymbolRow> {
    Ok(SymbolRow {
        id: r.get(0)?,
        file_id: r.get(1)?,
        parent_id: r.get(2)?,
        name: r.get(3)?,
        qualname: r.get(4)?,
        kind: r.get(5)?,
        exported: r.get::<_, i64>(6)? == 1,
        start_line: r.get(7)?,
        end_line: r.get(8)?,
        signature: r.get(9)?,
        doc: r.get(10)?,
        path: r.get(11)?,
        is_test: r.get::<_, i64>(12)? == 1,
        score: 0.0,
    })
}

/// Normalize a POSIX path: resolve `.` and `..`, no leading `./`.
pub fn normalize_posix(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for p in path.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(p),
        }
    }
    parts.join("/")
}

fn dirname(path: &str) -> &str {
    path.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

pub struct CodeIndex {
    pub db: Connection,
}

impl CodeIndex {
    pub fn open(path: &Path) -> rusqlite::Result<CodeIndex> {
        let db = Connection::open(path)?;
        db.execute_batch("PRAGMA busy_timeout = 60000; PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL;")?;
        migrate(&db, CODE_MIGRATIONS)?;
        Ok(CodeIndex { db })
    }

    pub fn get_meta(&self, key: &str) -> Option<String> {
        self.db
            .query_row("SELECT value FROM meta WHERE key = ?", [key], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
    }

    pub fn set_meta(&self, key: &str, value: &str) -> rusqlite::Result<()> {
        self.db.execute("INSERT INTO meta (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value", [key, value])?;
        Ok(())
    }

    /// (mtime ms, size) of each file as last read.
    pub fn file_stats(&self) -> HashMap<String, (i64, i64)> {
        self.db
            .prepare("SELECT path, mtime, size FROM file_stats")
            .and_then(|mut st| {
                st.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Record what was read; forget files no longer indexed.
    pub fn set_file_stats(&self, stats: &[(String, i64, i64)]) -> rusqlite::Result<()> {
        self.db.execute_batch("BEGIN IMMEDIATE")?;
        let r = (|| {
            let mut st = self.db.prepare_cached(
                "INSERT OR REPLACE INTO file_stats (path, mtime, size) VALUES (?, ?, ?)",
            )?;
            for (p, m, s) in stats {
                st.execute(params![p, m, s])?;
            }
            self.db.execute(
                "DELETE FROM file_stats WHERE path NOT IN (SELECT path FROM files)",
                [],
            )?;
            Ok(())
        })();
        match r {
            Ok(()) => self.db.execute_batch("COMMIT"),
            Err(e) => {
                let _ = self.db.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    pub fn file_hashes(&self) -> rusqlite::Result<HashMap<String, String>> {
        let mut st = self.db.prepare("SELECT path, hash FROM files")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect()
    }

    pub fn get_file(&self, path: &str) -> Option<FileRow> {
        self.db
            .query_row(
                "SELECT id, path, hash, lines, is_test FROM files WHERE path = ?",
                [path],
                |r| {
                    Ok(FileRow {
                        id: r.get(0)?,
                        path: r.get(1)?,
                        hash: r.get(2)?,
                        lines: r.get(3)?,
                        is_test: r.get::<_, i64>(4)? == 1,
                    })
                },
            )
            .optional()
            .ok()
            .flatten()
    }

    pub fn remove_file(&self, path: &str) -> rusqlite::Result<()> {
        let Some(file) = self.get_file(path) else {
            return Ok(());
        };
        self.db.execute(
            "DELETE FROM symbols_fts WHERE rowid IN (SELECT id FROM symbols WHERE file_id = ?)",
            [file.id],
        )?;
        self.db.execute("UPDATE edges SET target_file_id = NULL, target_symbol_id = NULL WHERE target_file_id = ?", [file.id])?;
        self.db
            .execute("DELETE FROM files WHERE id = ?", [file.id])?;
        Ok(())
    }

    /// Replace everything known about one file. Call inside a transaction.
    pub fn put_file(&self, info: &FileInfo, x: &Extraction, now: i64) -> rusqlite::Result<i64> {
        self.remove_file(info.path)?;
        self.db.execute(
            "INSERT INTO files (path, lang, hash, size, lines, is_test, indexed_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![info.path, info.lang, info.hash, info.size as i64, info.lines as i64, info.is_test as i64, now],
        )?;
        let file_id = self.db.last_insert_rowid();
        let mut ins_sym = self.db.prepare_cached(
            "INSERT INTO symbols (file_id, parent_id, name, qualname, kind, exported, start_line, end_line, signature, doc) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )?;
        let mut ins_fts = self.db.prepare_cached(
            "INSERT INTO symbols_fts (rowid, terms, path, doc) VALUES (?, ?, ?, ?)",
        )?;
        let p_terms = path_terms(info.path);
        let base = info.path.rsplit('/').next().unwrap_or(info.path);
        let stem = base.rsplit_once('.').map(|(s, _)| s).unwrap_or(base);
        ins_sym.execute(params![
            file_id,
            None::<i64>,
            base,
            info.path,
            "file",
            0,
            1,
            info.lines.max(1) as i64,
            info.path,
            ""
        ])?;
        ins_fts.execute(params![
            self.db.last_insert_rowid(),
            search_terms(&[stem]),
            p_terms,
            ""
        ])?;
        let mut ids: Vec<i64> = Vec::with_capacity(x.symbols.len());
        for s in &x.symbols {
            let parent = s.parent.and_then(|p| ids.get(p).copied());
            ins_sym.execute(params![
                file_id,
                parent,
                s.name,
                s.qualname,
                s.kind,
                s.exported as i64,
                s.start as i64,
                s.end as i64,
                s.signature,
                s.doc
            ])?;
            let id = self.db.last_insert_rowid();
            ids.push(id);
            ins_fts.execute(params![
                id,
                search_terms(&[&s.name, &s.qualname]),
                p_terms,
                s.doc
            ])?;
        }
        let mut ins_edge = self.db.prepare_cached("INSERT INTO edges (file_id, from_symbol_id, kind, target, module, line) VALUES (?, ?, ?, ?, ?, ?)")?;
        for e in &x.edges {
            let from = e.from.and_then(|f| ids.get(f).copied());
            ins_edge.execute(params![
                file_id,
                from,
                e.kind,
                e.target,
                e.module,
                e.line as i64
            ])?;
        }
        Ok(file_id)
    }

    /// Link edges to the files and symbols they point at: imports by module
    /// path, calls by name (same file, then imported files, then a unique
    /// definition anywhere).
    /// Edges (of other files) pointing into a file.
    pub fn edges_into(&self, path: &str) -> Vec<i64> {
        self.db
            .prepare("SELECT e.id FROM edges e JOIN files f ON f.id = e.target_file_id WHERE f.path = ? AND e.file_id != f.id")
            .and_then(|mut st| st.query_map([path], |r| r.get(0))?.collect())
            .unwrap_or_default()
    }

    /// Names defined in a file now (to know what a change touches).
    pub fn symbol_names_of(&self, path: &str) -> Vec<String> {
        self.db
            .prepare(
                "SELECT s.name FROM symbols s JOIN files f ON f.id = s.file_id WHERE f.path = ?",
            )
            .and_then(|mut st| st.query_map([path], |r| r.get(0))?.collect())
            .unwrap_or_default()
    }

    pub fn resolve(&self, aliases: &[(String, Vec<String>)]) -> rusqlite::Result<(usize, usize)> {
        self.resolve_in(aliases, None)
    }

    /// Resolve edges; with a scope only those a change can affect (plan v5): the
    /// edges of the changed files and the edges, anywhere, that name what those
    /// files define (before and after the change). Imports of the other files are
    /// read as they were resolved.
    pub fn resolve_in(
        &self,
        aliases: &[(String, Vec<String>)],
        scope: Option<&ResolveScope>,
    ) -> rusqlite::Result<(usize, usize)> {
        let files: Vec<(i64, String)> = {
            let mut st = self.db.prepare("SELECT id, path FROM files")?;
            let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let by_path: HashMap<&str, i64> = files.iter().map(|(id, p)| (p.as_str(), *id)).collect();
        let path_of: HashMap<i64, &str> = files.iter().map(|(id, p)| (*id, p.as_str())).collect();
        struct Sym {
            id: i64,
            file_id: i64,
            is_test: bool,
        }
        let mut by_name: HashMap<String, Vec<Sym>> = HashMap::new();
        {
            let mut st = self.db.prepare(
                "SELECT s.id, s.file_id, s.name, f.is_test FROM symbols s JOIN files f ON f.id = s.file_id WHERE s.kind NOT IN ('file','test','route')",
            )?;
            let mut rows = st.query([])?;
            while let Some(r) = rows.next()? {
                by_name.entry(r.get(2)?).or_default().push(Sym {
                    id: r.get(0)?,
                    file_id: r.get(1)?,
                    is_test: r.get::<_, i64>(3)? == 1,
                });
            }
        }
        let resolve_module = |from: &str, spec: &str| -> Option<i64> {
            let mut bases: Vec<String> = Vec::new();
            if spec.starts_with('.') {
                bases.push(normalize_posix(&format!("{}/{}", dirname(from), spec)));
            } else if let Some(rest) = spec.strip_prefix('/') {
                bases.push(normalize_posix(rest));
            } else {
                for (prefix, targets) in aliases {
                    let p = prefix.trim_end_matches('*');
                    if let Some(rest) = spec.strip_prefix(p) {
                        for t in targets {
                            bases.push(normalize_posix(&format!(
                                "{}{}",
                                t.trim_end_matches('*'),
                                rest
                            )));
                        }
                    }
                }
            }
            for base in bases {
                let stripped = ["mjs", "cjs", "js"]
                    .iter()
                    .find_map(|e| base.strip_suffix(&format!(".{e}")))
                    .unwrap_or(&base)
                    .to_string();
                if let Some(id) = by_path.get(base.as_str()) {
                    return Some(*id);
                }
                for ext in RESOLVE_EXTS {
                    if let Some(id) = by_path.get(format!("{stripped}{ext}").as_str()) {
                        return Some(*id);
                    }
                }
                for ext in RESOLVE_EXTS {
                    if let Some(id) = by_path.get(format!("{stripped}/index{ext}").as_str()) {
                        return Some(*id);
                    }
                }
            }
            None
        };
        // Go and Python: every path suffix → files (Python) or package folders (Go)
        let mut py_suffix: HashMap<String, Vec<(usize, i64)>> = HashMap::new();
        let mut go_dirs: HashMap<String, Vec<i64>> = HashMap::new();
        for (id, p) in &files {
            if p.ends_with(".py") || p.ends_with(".pyi") || p.ends_with(".dart") {
                let segs: Vec<&str> = p.split('/').collect();
                for k in 0..segs.len() {
                    py_suffix
                        .entry(segs[k..].join("/"))
                        .or_default()
                        .push((segs.len(), *id));
                }
            } else if p.ends_with(".go") && !p.ends_with("_test.go") {
                go_dirs.entry(dirname(p).to_string()).or_default().push(*id);
            }
        }
        // Java/Kotlin: files and package folders by path suffix (jvm:com/acme/money/Money)
        let mut jvm_files: HashMap<String, Vec<(usize, i64)>> = HashMap::new();
        let mut jvm_dirs: HashMap<String, Vec<i64>> = HashMap::new();
        for (id, p) in &files {
            if let Some(stem) = p.strip_suffix(".java").or_else(|| p.strip_suffix(".kt")) {
                let segs: Vec<&str> = stem.split('/').collect();
                for k in 0..segs.len() {
                    jvm_files
                        .entry(segs[k..].join("/"))
                        .or_default()
                        .push((segs.len(), *id));
                }
                let d = dirname(p);
                let dsegs: Vec<&str> = d.split('/').filter(|x| !x.is_empty()).collect();
                for k in 0..dsegs.len() {
                    jvm_dirs.entry(dsegs[k..].join("/")).or_default().push(*id);
                }
            }
        }
        // PHP (PSR-4: App\Models\Receipt → app/Models/Receipt.php) and Ruby: lower-case path suffixes
        let mut lc_suffix: HashMap<String, Vec<(usize, i64)>> = HashMap::new();
        for (id, p) in &files {
            if p.ends_with(".php") || p.ends_with(".rb") {
                let segs: Vec<&str> = p.split('/').collect();
                for k in 0..segs.len() {
                    lc_suffix
                        .entry(segs[k..].join("/").to_lowercase())
                        .or_default()
                        .push((segs.len(), *id));
                }
            }
        }
        let mut go_suffix: HashMap<String, Vec<(usize, String)>> = HashMap::new();
        for dir in go_dirs.keys() {
            let segs: Vec<&str> = dir.split('/').filter(|x| !x.is_empty()).collect();
            for k in 0..segs.len() {
                go_suffix
                    .entry(segs[k..].join("/"))
                    .or_default()
                    .push((segs.len(), dir.clone()));
            }
        }
        let shortest = |v: Option<&Vec<(usize, i64)>>| v.and_then(|v| v.iter().min().map(|x| x.1));
        let py_module = |base: &str| -> Option<i64> {
            shortest(py_suffix.get(&format!("{base}.py")))
                .or_else(|| shortest(py_suffix.get(&format!("{base}.pyi"))))
                .or_else(|| shortest(py_suffix.get(&format!("{base}/__init__.py"))))
        };
        // all files a module spec stands for (a Go package is a folder)
        let resolve_any =
            |from: &str, spec: &str, target: &str| -> Vec<i64> {
                if from.ends_with(".go") {
                    let segs: Vec<&str> = spec.split('/').collect();
                    for k in 0..segs.len() {
                        let suffix = segs[k..].join("/");
                        // a bare one-word suffix (`fmt`) only matches a folder of that exact path
                        let dirs: Vec<&String> = go_suffix
                            .get(&suffix)
                            .map(|v| {
                                let mut v: Vec<&(usize, String)> = v.iter().collect();
                                v.sort();
                                v.into_iter().map(|x| &x.1).collect::<Vec<_>>()
                            })
                            .unwrap_or_default()
                            .into_iter()
                            .filter(|d| segs.len() - k >= 2 || d.as_str() == suffix)
                            .collect();
                        if let Some(d) = dirs.first() {
                            return go_dirs.get(d.as_str()).cloned().unwrap_or_default();
                        }
                    }
                    return Vec::new();
                }
                if let Some(ns) = spec.strip_prefix("php:") {
                    // the longest suffix of the namespace path that names a file (the first segment is often renamed)
                    let segs: Vec<&str> = ns.split('/').collect();
                    for k in 0..segs.len().saturating_sub(1).max(1) {
                        let key = format!("{}.php", segs[k..].join("/")).to_lowercase();
                        if let Some(&(_, id)) = lc_suffix.get(&key).and_then(|v| v.iter().min()) {
                            return vec![id];
                        }
                    }
                    return Vec::new();
                }
                if from.ends_with(".rb") {
                    let key = match spec.strip_prefix("rb:") {
                        Some(m) => format!("{m}.rb"),
                        None => format!(
                            "{}.rb",
                            normalize_posix(&format!("{}/{}", dirname(from), spec))
                        ),
                    };
                    let key = key.trim_end_matches(".rb.rb").to_lowercase();
                    let key = if key.ends_with(".rb") {
                        key
                    } else {
                        format!("{key}.rb")
                    };
                    return lc_suffix
                        .get(&key)
                        .and_then(|v| v.iter().min())
                        .map(|x| x.1)
                        .into_iter()
                        .collect();
                }
                if let Some(spec) = spec.strip_prefix("jvm:") {
                    // a package (.*), or a class file; a Kotlin class may live in a file named otherwise: its package folder
                    if let Some(pkg) = spec.strip_suffix("/*") {
                        return jvm_dirs.get(pkg).cloned().unwrap_or_default();
                    }
                    // the class file, or the file of the class a member or nested class belongs to
                    let mut s = spec;
                    for _ in 0..3 {
                        if let Some(&(_, id)) = jvm_files.get(s).and_then(|v| v.iter().min()) {
                            return vec![id];
                        }
                        match s.rsplit_once('/') {
                            Some((up, last))
                                if last.chars().next().is_some_and(|c| c.is_ascii_uppercase()) =>
                            {
                                s = up
                            }
                            _ => break,
                        }
                    }
                    // the package: the segments before the first class name, or all but a
                    // top-level function's name (`…/feature/navigateToFoo`)
                    let segs: Vec<&str> = spec.split('/').collect();
                    let cut = segs
                        .iter()
                        .position(|s| s.chars().next().is_some_and(|c| c.is_ascii_uppercase()))
                        .unwrap_or(segs.len().saturating_sub(1));
                    return jvm_dirs
                        .get(&segs[..cut].join("/"))
                        .cloned()
                        .unwrap_or_default();
                }
                if from.ends_with(".dart") {
                    // package:shop/services/x.dart → <package>/lib/services/x.dart
                    if let Some(rest) = spec.strip_prefix("package:") {
                        let path = rest.split_once('/').map(|(_, p)| p).unwrap_or(rest);
                        return shortest(py_suffix.get(&format!("lib/{path}")))
                            .into_iter()
                            .collect();
                    }
                    let base = normalize_posix(&format!("{}/{}", dirname(from), spec));
                    return by_path.get(base.as_str()).copied().into_iter().collect();
                }
                if from.ends_with(".py") || from.ends_with(".pyi") {
                    let base = match spec.strip_prefix("py:") {
                        Some(abs) => abs.to_string(),
                        None => normalize_posix(&format!("{}/{}", dirname(from), spec)),
                    };
                    let base = base.strip_suffix("/__init__").unwrap_or(&base).to_string();
                    let mut out: Vec<i64> = Vec::new();
                    if spec.starts_with("py:") {
                        out.extend(py_module(&base));
                    } else {
                        out.extend(by_path.get(format!("{base}.py").as_str()).copied().or_else(
                            || by_path.get(format!("{base}/__init__.py").as_str()).copied(),
                        ));
                    }
                    // `from app.services import receipt`: a submodule
                    if target != "*" {
                        let sub = format!("{base}/{target}");
                        let hit = if spec.starts_with("py:") {
                            py_module(&sub)
                        } else {
                            by_path.get(format!("{sub}.py").as_str()).copied()
                        };
                        out.extend(hit);
                    }
                    return out;
                }
                resolve_module(from, spec).into_iter().collect()
            };
        let edges: Vec<(i64, i64, String, String, Option<String>)> = {
            let mut st = self.db.prepare("SELECT id, file_id, kind, target, module FROM edges WHERE kind NOT IN ('emit','listen')")?;
            let rows = st.query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?;
            let all: Vec<(i64, i64, String, String, Option<String>)> =
                rows.collect::<rusqlite::Result<_>>()?;
            match scope {
                None => all,
                Some(sc) => all
                    .into_iter()
                    .filter(|(id, file_id, kind, target, _)| {
                        sc.files.contains(file_id)
                            || sc.edges.contains(id)
                            || matches!(
                                kind.as_str(),
                                "request" | "selects" | "env" | "defines" | "uses" | "mount"
                            )
                            || (kind != "import"
                                && sc
                                    .names
                                    .contains(target.rsplit('.').next().unwrap_or(target)))
                    })
                    .collect(),
            }
        };
        let mut imports_of: HashMap<i64, HashSet<i64>> = HashMap::new();
        if let Some(sc) = scope {
            // the other files' imports, as resolved before (a Go import stands for its whole package)
            let mut st = self.db.prepare("SELECT file_id, target_file_id FROM edges WHERE kind = 'import' AND target_file_id IS NOT NULL")?;
            let rows: Vec<(i64, i64)> = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for (f, t) in rows {
                if sc.files.contains(&f) {
                    continue;
                }
                let set = imports_of.entry(f).or_default();
                set.insert(t);
                if let Some(p) = path_of.get(&t).filter(|p| p.ends_with(".go")) {
                    if let Some(pkg) = go_dirs.get(dirname(p)) {
                        set.extend(pkg.iter().copied());
                    }
                }
            }
        }
        let mut resolved = 0;
        self.db.execute_batch("BEGIN IMMEDIATE")?;
        let result = (|| -> rusqlite::Result<()> {
            let mut update = self.db.prepare(
                "UPDATE edges SET target_file_id = ?, target_symbol_id = ? WHERE id = ?",
            )?;
            for (id, file_id, kind, target, module) in &edges {
                let (Some(module), true) = (module, kind == "import") else {
                    continue;
                };
                let fids = path_of
                    .get(file_id)
                    .map(|p| resolve_any(p, module, target))
                    .unwrap_or_default();
                let mut sid = None;
                let mut fid = fids.first().copied();
                if !fids.is_empty() {
                    imports_of
                        .entry(*file_id)
                        .or_default()
                        .extend(fids.iter().copied());
                    if target != "*" && target != "default" {
                        if let Some(s) = by_name
                            .get(target)
                            .and_then(|v| v.iter().find(|s| fids.contains(&s.file_id)))
                        {
                            sid = Some(s.id);
                            fid = Some(s.file_id);
                        }
                    }
                    resolved += 1;
                }
                update.execute(params![fid, sid, id])?;
            }
            // requests meet routes by method and path (best match; ties: the first)
            // tRPC: `items: itemsRouter` inside appRouter mounts itemsRouter at "items"
            let mounts: HashMap<String, (String, String)> = {
                let mut st = self.db.prepare(
                    "SELECT target, module FROM edges WHERE kind = 'mount' AND module IS NOT NULL",
                )?;
                let rows =
                    st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
                rows.filter_map(|r| r.ok())
                    .filter_map(|(child, at)| {
                        at.split_once('.')
                            .map(|(p, k)| (child, (p.to_string(), k.to_string())))
                    })
                    .collect()
            };
            let rpc_path = |var: &str, key: &str| -> String {
                let mut parts = vec![key.to_string()];
                let mut cur = var.to_string();
                for _ in 0..16 {
                    match mounts.get(&cur) {
                        Some((parent, k)) => {
                            parts.push(k.clone());
                            cur = parent.clone();
                        }
                        None => break,
                    }
                }
                parts.reverse();
                parts.join(".")
            };
            let routes: Vec<(i64, i64, (String, String))> = {
                let mut st = self
                    .db
                    .prepare("SELECT id, file_id, name FROM symbols WHERE kind = 'route'")?;
                let rows = st.query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })?;
                rows.filter_map(|r| r.ok())
                    .filter_map(|(id, f, n)| {
                        let n = match n.strip_prefix("RPC ").and_then(|p| p.split_once('.')) {
                            Some((var, key)) => format!("RPC {}", rpc_path(var, key)),
                            None => n,
                        };
                        super::api::route_key(&n).map(|k| (id, f, k))
                    })
                    .collect()
            };
            // environment variables meet where they are defined (.env examples first)
            let envs: HashMap<String, (i64, i64)> = {
                let mut st = self.db.prepare(
                    "SELECT s.name, s.file_id, s.id FROM symbols s JOIN files f ON f.id = s.file_id WHERE s.kind = 'env'
                     ORDER BY CASE WHEN f.path LIKE '%.env%' THEN 0 ELSE 1 END, f.path, s.start_line",
                )?;
                let rows = st.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                })?;
                let mut m = HashMap::new();
                for (n, f, s) in rows.flatten() {
                    m.entry(n).or_insert((f, s));
                }
                m
            };
            for (id, file_id, kind, target, _) in &edges {
                match kind.as_str() {
                    "env" | "defines" => {
                        let hit = envs.get(target);
                        if hit.is_some() {
                            resolved += 1;
                        }
                        update.execute(params![hit.map(|h| h.0), hit.map(|h| h.1), id])?;
                    }
                    // exact names: var.db_password, aws_db_instance.main, module.network
                    "uses" => {
                        let hit = by_name.get(target).and_then(|c| {
                            c.iter()
                                .find(|s| s.file_id == *file_id)
                                .or_else(|| c.iter().find(|s| !s.is_test))
                        });
                        if hit.is_some() {
                            resolved += 1;
                        }
                        update.execute(params![hit.map(|h| h.file_id), hit.map(|h| h.id), id])?;
                    }
                    _ => {}
                }
            }
            // test selectors meet the code that declares the test id (outside tests)
            let testids: HashMap<String, (i64, Option<i64>)> = {
                let mut st = self.db.prepare(
                    // a key written in a Flutter build() belongs to the widget
                    "SELECT e.target, e.file_id, CASE WHEN s.name = 'build' AND s.parent_id IS NOT NULL THEN s.parent_id ELSE e.from_symbol_id END
                     FROM edges e JOIN files f ON f.id = e.file_id LEFT JOIN symbols s ON s.id = e.from_symbol_id
                     WHERE e.kind = 'testid' AND f.is_test = 0 ORDER BY e.id",
                )?;
                let rows = st.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                    ))
                })?;
                let mut m = HashMap::new();
                for (t, f, s) in rows.flatten() {
                    m.entry(t).or_insert((f, s));
                }
                m
            };
            for (id, _, kind, target, _) in &edges {
                if kind != "selects" {
                    continue;
                }
                let hit = testids.get(target);
                if hit.is_some() {
                    resolved += 1;
                }
                update.execute(params![hit.map(|h| h.0), hit.and_then(|h| h.1), id])?;
            }
            for (id, _, kind, target, _) in &edges {
                if kind != "request" {
                    continue;
                }
                let hit = super::api::route_key(target).and_then(|req| {
                    routes
                        .iter()
                        .map(|r| (super::api::score(&r.2, &req), r))
                        .filter(|(s, _)| *s > 0)
                        .max_by_key(|(s, r)| (*s, -r.0))
                        .map(|(_, r)| r)
                });
                if hit.is_some() {
                    resolved += 1;
                }
                update.execute(params![hit.map(|h| h.1), hit.map(|h| h.0), id])?;
            }
            for (id, file_id, kind, target, _) in &edges {
                if matches!(
                    kind.as_str(),
                    "import" | "request" | "testid" | "selects" | "env" | "defines" | "uses"
                ) {
                    continue;
                }
                let name = target.rsplit('.').next().unwrap_or(target);
                let mut hit: Option<&Sym> = None;
                if let Some(c) = by_name.get(name) {
                    hit = c.iter().find(|s| s.file_id == *file_id).or_else(|| {
                        c.iter().find(|s| {
                            imports_of
                                .get(file_id)
                                .is_some_and(|set| set.contains(&s.file_id))
                        })
                    });
                    if hit.is_none() && !AMBIGUOUS.contains(&name) && name.chars().count() >= 3 {
                        let non_test: Vec<&Sym> = c.iter().filter(|s| !s.is_test).collect();
                        if non_test.len() == 1 {
                            hit = Some(non_test[0]);
                        }
                    }
                }
                if hit.is_some() {
                    resolved += 1;
                }
                update.execute(params![hit.map(|h| h.file_id), hit.map(|h| h.id), id])?;
            }
            Ok(())
        })();
        match result {
            Ok(()) => self.db.execute_batch("COMMIT")?,
            Err(e) => {
                let _ = self.db.execute_batch("ROLLBACK");
                return Err(e);
            }
        }
        Ok((resolved, edges.len()))
    }

    /// Find where something lives; see `store.ts` `whereIs` for the scoring.
    pub fn where_is(&self, query: &str, opts: &WhereOptions) -> rusqlite::Result<Vec<SymbolRow>> {
        let limit = if opts.limit == 0 { 20 } else { opts.limit };
        let terms: Vec<Vec<Vec<String>>> = opts
            .terms
            .clone()
            .unwrap_or_else(|| {
                query_words(query)
                    .into_iter()
                    .map(|w| vec![vec![w]])
                    .collect()
            })
            .into_iter()
            .filter(|t| t.iter().any(|a| !a.is_empty()))
            .collect();
        let mut all: Vec<String> = Vec::new();
        for w in terms.iter().flatten().flatten() {
            if (w.chars().count() > 1 || w.chars().any(|c| c.is_ascii_digit())) && !all.contains(w)
            {
                all.push(w.clone());
            }
        }
        if all.is_empty() {
            return Ok(Vec::new());
        }
        let fts = all
            .iter()
            .map(|w| format!("\"{}\"*", w.replace('"', "")))
            .collect::<Vec<_>>()
            .join(" OR ");
        let kind_filter = if opts.kinds.is_empty() {
            String::new()
        } else {
            format!("AND s.kind IN ({})", vec!["?"; opts.kinds.len()].join(","))
        };
        let test_filter = if opts.include_tests {
            ""
        } else {
            "AND f.is_test = 0"
        };
        let sql = format!(
            "SELECT {SYMBOL_COLS}, bm25(symbols_fts, 8.0, 2.0, 1.0) AS rank, symbols_fts.terms, symbols_fts.path
             FROM symbols_fts JOIN symbols s ON s.id = symbols_fts.rowid JOIN files f ON f.id = s.file_id
             WHERE symbols_fts MATCH ? {kind_filter} {test_filter} ORDER BY rank LIMIT ?"
        );
        let mut args: Vec<rusqlite::types::Value> = vec![fts.into()];
        args.extend(
            opts.kinds
                .iter()
                .map(|k| rusqlite::types::Value::from(k.clone())),
        );
        args.push(((limit * 10) as i64).into());
        let mut st = self.db.prepare(&sql)?;
        let rows = st.query_map(params_from_iter(args), |r| {
            Ok((
                symbol_from_row(r)?,
                r.get::<_, f64>(13)?,
                r.get::<_, String>(14)?,
                r.get::<_, String>(15)?,
            ))
        })?;
        let has = |hay: &[&str], w: &str| hay.iter().any(|t| t.starts_with(w));
        let term_score = |hay: &[&str], term: &Vec<Vec<String>>| {
            term.iter()
                .map(|alt| {
                    if alt.is_empty() {
                        0.0
                    } else {
                        alt.iter().filter(|w| has(hay, w)).count() as f64 / alt.len() as f64
                    }
                })
                .fold(0.0, f64::max)
        };
        let avg = |hay: &[&str]| {
            terms.iter().map(|t| term_score(hay, t)).sum::<f64>() / terms.len() as f64
        };
        let mut out: Vec<SymbolRow> = Vec::new();
        for row in rows {
            let (mut s, rank, names, path) = row?;
            let name_words: Vec<&str> = names.split(' ').collect();
            let mut both = name_words.clone();
            both.extend(path.split(' '));
            let coverage = avg(&both);
            let name_cov = avg(&name_words);
            let name_hit = if name_cov >= 0.999 {
                1.0
            } else {
                0.6 * name_cov
            };
            let kind_boost = match s.kind.as_str() {
                "file" => 0.1,
                "class" | "component" | "route" => 0.4,
                _ => 0.2,
            };
            s.score =
                coverage * 3.0 + name_hit * 2.0 + if s.exported { 0.5 } else { 0.0 } + kind_boost
                    - rank * 0.05;
            out.push(s);
        }
        out.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        out.truncate(limit);
        Ok(out)
    }

    pub fn symbol(&self, id: i64) -> Option<SymbolRow> {
        self.db
            .query_row(&format!("SELECT {SYMBOL_COLS} FROM symbols s JOIN files f ON f.id = s.file_id WHERE s.id = ?"), [id], symbol_from_row)
            .optional()
            .ok()
            .flatten()
    }

    /// Symbols with this exact name or qualified name.
    pub fn symbols_named(&self, name: &str) -> rusqlite::Result<Vec<SymbolRow>> {
        let mut st = self.db.prepare(&format!(
            "SELECT {SYMBOL_COLS} FROM symbols s JOIN files f ON f.id = s.file_id WHERE (s.name = ?1 OR s.qualname = ?1) AND s.kind != 'file' ORDER BY f.is_test, s.exported DESC"
        ))?;
        let rows = st.query_map([name], symbol_from_row)?;
        rows.collect()
    }

    pub fn stats(&self) -> rusqlite::Result<Vec<(&'static str, i64)>> {
        let q = |sql: &str| self.db.query_row(sql, [], |r| r.get::<_, i64>(0));
        Ok(vec![
            ("files", q("SELECT COUNT(*) FROM files")?),
            (
                "symbols",
                q("SELECT COUNT(*) FROM symbols WHERE kind != 'file'")?,
            ),
            ("edges", q("SELECT COUNT(*) FROM edges")?),
            (
                "resolvedEdges",
                q("SELECT COUNT(*) FROM edges WHERE target_file_id IS NOT NULL")?,
            ),
            (
                "routes",
                q("SELECT COUNT(*) FROM symbols WHERE kind = 'route'")?,
            ),
            (
                "tests",
                q("SELECT COUNT(*) FROM symbols WHERE kind = 'test'")?,
            ),
            (
                "events",
                q("SELECT COUNT(DISTINCT target) FROM edges WHERE kind IN ('emit','listen')")?,
            ),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_paths() {
        assert_eq!(normalize_posix("src/a/../b/./c.ts"), "src/b/c.ts");
        assert_eq!(normalize_posix("./x"), "x");
    }
}
