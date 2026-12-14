//! Every git working tree the worker serves: one code map each, one parse
//! cache for all, a file watcher each. Re-indexing runs in its own thread with
//! its own connection, so hooks and tools keep answering while it runs.

use crate::code::cache::ParseCache;
use crate::code::git::git_top_level;
use crate::code::indexer::cache_path;
use crate::code::service::CodeService;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const IGNORED: &[&str] = &[
    "node_modules",
    ".git",
    "dist",
    "build",
    "out",
    "coverage",
    ".next",
    ".turbo",
    ".cache",
    "target",
];

/// Folders watched one by one on Linux (each costs an inotify watch).
const MAX_WATCHED_DIRS: usize = 4000;

/// Watch a working tree. On Linux a recursive watch would add one inotify watch per
/// folder, `node_modules` and `.git` included (#33): watch each other folder instead.
/// Elsewhere (FSEvents, ReadDirectoryChangesW) recursion is a single cheap watch.
fn watch_tree(w: &mut RecommendedWatcher, root: &Path) -> notify::Result<usize> {
    if !cfg!(target_os = "linux") {
        w.watch(root, RecursiveMode::Recursive)?;
        return Ok(1);
    }
    let mut stack = vec![root.to_path_buf()];
    let mut n = 0;
    while let Some(dir) = stack.pop() {
        w.watch(&dir, RecursiveMode::NonRecursive)?;
        n += 1;
        if n >= MAX_WATCHED_DIRS {
            break;
        }
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if e.file_type().is_ok_and(|t| t.is_dir())
                    && !name.starts_with('.')
                    && !IGNORED.contains(&name.as_str())
                {
                    stack.push(e.path());
                }
            }
        }
    }
    Ok(n)
}

pub struct Tree {
    pub root: PathBuf,
    pub code: Mutex<CodeService>,
    refreshing: AtomicBool,
    dirty: AtomicBool,
    /// ms since start of the last change seen by the watcher (debounce)
    last_change: AtomicI64,
    last_refresh: Mutex<Option<Instant>>,
    last_used: Mutex<Instant>,
    _watcher: Mutex<Option<RecommendedWatcher>>,
}

pub struct Registry {
    pub home: PathBuf,
    pub max_files: usize,
    watch: bool,
    trees: Mutex<HashMap<PathBuf, Arc<Tree>>>,
    cache: Arc<Mutex<Option<ParseCache>>>,
    started: Instant,
    log: Arc<dyn Fn(&str) + Send + Sync>,
}

impl Registry {
    pub fn new(
        home: &Path,
        max_files: usize,
        watch: bool,
        log: Arc<dyn Fn(&str) + Send + Sync>,
    ) -> Arc<Registry> {
        let cache = ParseCache::open(&cache_path(home)).ok();
        let r = Arc::new(Registry {
            home: home.to_path_buf(),
            max_files,
            watch,
            trees: Mutex::new(HashMap::new()),
            cache: Arc::new(Mutex::new(cache)),
            started: Instant::now(),
            log,
        });
        let weak = Arc::downgrade(&r);
        std::thread::Builder::new()
            .name("registry-sweep".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_millis(500));
                let Some(reg) = weak.upgrade() else { return };
                reg.sweep();
            })
            .expect("sweep thread");
        r
    }

    fn now(&self) -> i64 {
        self.started.elapsed().as_millis() as i64
    }

    /// The tree holding `cwd`; None outside a git working tree (a home or temp
    /// folder is never indexed). Opening it starts a refresh in the background.
    pub fn get(self: &Arc<Self>, cwd: &Path) -> Option<Arc<Tree>> {
        let root = git_top_level(cwd)?;
        let mut trees = self.trees.lock().ok()?;
        if let Some(t) = trees.get(&root) {
            *t.last_used.lock().unwrap() = Instant::now();
            return Some(t.clone());
        }
        let mut code = CodeService::open(&root, &self.home).ok()?;
        code.max_files = self.max_files;
        let tree = Arc::new(Tree {
            root: root.clone(),
            code: Mutex::new(code),
            refreshing: AtomicBool::new(false),
            dirty: AtomicBool::new(true),
            last_change: AtomicI64::new(0),
            last_refresh: Mutex::new(None),
            last_used: Mutex::new(Instant::now()),
            _watcher: Mutex::new(None),
        });
        if self.watch {
            let weak = Arc::downgrade(&tree);
            let reg = Arc::downgrade(self);
            let w = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
                let (Ok(ev), Some(t), Some(r)) = (res, weak.upgrade(), reg.upgrade()) else {
                    return;
                };
                let relevant = ev.paths.iter().any(|p| {
                    !p.components()
                        .any(|c| IGNORED.contains(&c.as_os_str().to_string_lossy().as_ref()))
                });
                if relevant {
                    t.dirty.store(true, Ordering::SeqCst);
                    t.last_change.store(r.now(), Ordering::SeqCst);
                }
            });
            match w {
                Ok(mut w) => match watch_tree(&mut w, &root) {
                    Ok(n) => {
                        if n >= MAX_WATCHED_DIRS {
                            (self.log)(&format!("watch {}: more than {MAX_WATCHED_DIRS} folders; the rest is checked on refresh", root.display()));
                        }
                        *tree._watcher.lock().unwrap() = Some(w)
                    }
                    Err(e) => (self.log)(&format!("watch {}: {e}", root.display())),
                },
                Err(e) => (self.log)(&format!("watch {}: {e}", root.display())),
            }
        }
        trees.insert(root, tree.clone());
        drop(trees);
        self.refresh(&tree, false);
        Some(tree)
    }

    pub fn list(&self) -> Vec<PathBuf> {
        self.trees
            .lock()
            .map(|t| t.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Re-index if dirty or older than 30 s; `wait` blocks until done.
    pub fn ensure_fresh(&self, tree: &Arc<Tree>, wait: bool) {
        let stale = tree
            .last_refresh
            .lock()
            .unwrap()
            .is_none_or(|t| t.elapsed() > Duration::from_secs(30));
        if stale || tree.dirty.load(Ordering::SeqCst) {
            self.refresh(tree, wait);
        } else if wait {
            self.wait_idle(tree);
        }
    }

    fn wait_idle(&self, tree: &Tree) {
        while tree.refreshing.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn refresh(&self, tree: &Arc<Tree>, wait: bool) {
        if tree.refreshing.swap(true, Ordering::SeqCst) {
            if wait {
                self.wait_idle(tree);
            }
            return;
        }
        tree.dirty.store(false, Ordering::SeqCst);
        let (t, home, max, cache, log) = (
            tree.clone(),
            self.home.clone(),
            self.max_files,
            self.cache.clone(),
            self.log.clone(),
        );
        let job = move || {
            let result = CodeService::open(&t.root, &home).and_then(|mut code| {
                code.max_files = max;
                let mut guard = cache.lock().unwrap();
                code.refresh(guard.as_mut())
            });
            match result {
                Ok(r) if r.parsed > 0 || r.removed > 0 => log(&format!(
                    "index {}: {} parsed ({} cached), {} removed in {} ms",
                    r.root, r.parsed, r.cache_hits, r.removed, r.ms
                )),
                Ok(_) => {}
                Err(e) => log(&format!("index {}: {e}", t.root.display())),
            }
            *t.last_refresh.lock().unwrap() = Some(Instant::now());
            t.refreshing.store(false, Ordering::SeqCst);
        };
        if wait {
            job();
        } else {
            let _ = std::thread::Builder::new()
                .name("index".into())
                .stack_size(64 * 1024 * 1024)
                .spawn(job);
        }
    }

    /// Debounced re-index after changes; close trees unused for 30 minutes.
    fn sweep(&self) {
        let now = self.now();
        let trees: Vec<Arc<Tree>> = self
            .trees
            .lock()
            .map(|t| t.values().cloned().collect())
            .unwrap_or_default();
        for t in &trees {
            if t.dirty.load(Ordering::SeqCst)
                && !t.refreshing.load(Ordering::SeqCst)
                && now - t.last_change.load(Ordering::SeqCst) >= 1500
                && t.last_refresh.lock().unwrap().is_some()
            {
                self.refresh(t, false);
            }
        }
        if let Ok(mut map) = self.trees.lock() {
            map.retain(|_, t| {
                t.refreshing.load(Ordering::SeqCst)
                    || t.last_used.lock().unwrap().elapsed() < Duration::from_secs(30 * 60)
            });
        }
    }
}
