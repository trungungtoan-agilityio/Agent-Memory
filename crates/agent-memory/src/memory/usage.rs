//! Tokens the compressor used, per day (`<home>/usage.json`), so a day's
//! spend can be shown (`agent-memory status`) and capped (`dailyTokenLimit`).

use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub fn usage_path(home: &Path) -> PathBuf {
    home.join("usage.json")
}

fn today() -> String {
    super::time::iso(super::store::now_ms())
        .chars()
        .take(10)
        .collect()
}

fn load(path: &Path) -> Value {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| json!({}))
}

/// (input, output, requests) used today.
pub fn used_today(path: &Path) -> (u64, u64, u64) {
    let v = load(path);
    let d = &v[today()];
    (
        d["input"].as_u64().unwrap_or(0),
        d["output"].as_u64().unwrap_or(0),
        d["requests"].as_u64().unwrap_or(0),
    )
}

/// Add the prompt-cache part of one request's input (read from / written to the cache).
pub fn record_cache(path: &Path, read: u64, write: u64) {
    let mut v = load(path);
    let day = today();
    if let Some(d) = v.get_mut(&day).and_then(|d| d.as_object_mut()) {
        let r = d.get("cacheRead").and_then(|x| x.as_u64()).unwrap_or(0);
        let w = d.get("cacheWrite").and_then(|x| x.as_u64()).unwrap_or(0);
        d.insert("cacheRead".into(), json!(r + read));
        d.insert("cacheWrite".into(), json!(w + write));
    }
    let _ = std::fs::write(path, serde_json::to_string_pretty(&v).unwrap_or_default());
}

/// (read from cache, written to cache) today.
pub fn cache_today(path: &Path) -> (u64, u64) {
    let v = load(path);
    let d = &v[today()];
    (
        d["cacheRead"].as_u64().unwrap_or(0),
        d["cacheWrite"].as_u64().unwrap_or(0),
    )
}

/// Add one request's tokens; keeps the last 31 days.
pub fn record(path: &Path, input: u64, output: u64) {
    let mut v = load(path);
    let day = today();
    let (i, o, r) = used_today(path);
    if let Some(m) = v.as_object_mut() {
        let entry = m.entry(day).or_insert_with(|| json!({}));
        if let Some(d) = entry.as_object_mut() {
            d.insert("input".into(), json!(i + input));
            d.insert("output".into(), json!(o + output));
            d.insert("requests".into(), json!(r + 1));
        }
        let mut days: Vec<String> = m.keys().cloned().collect();
        days.sort();
        let drop = days.len().saturating_sub(31);
        for d in days.into_iter().take(drop) {
            m.remove(&d);
        }
    }
    let _ = std::fs::write(path, serde_json::to_string_pretty(&v).unwrap_or_default());
}

#[cfg(test)]
mod tests {
    #[test]
    fn records_per_day() {
        let p = std::env::temp_dir().join(format!("am-usage-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&p);
        super::record(&p, 100, 10);
        super::record(&p, 50, 5);
        assert_eq!(super::used_today(&p), (150, 15, 2));
        super::record_cache(&p, 80, 20);
        super::record(&p, 10, 1);
        assert_eq!(
            super::cache_today(&p),
            (80, 20),
            "a later record keeps the cache counters"
        );
    }
}
