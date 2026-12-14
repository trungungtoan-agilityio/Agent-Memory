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

/// Add one request's tokens; keeps the last 31 days.
pub fn record(path: &Path, input: u64, output: u64) {
    let mut v = load(path);
    let day = today();
    let (i, o, r) = used_today(path);
    if let Some(m) = v.as_object_mut() {
        m.insert(
            day,
            json!({ "input": i + input, "output": o + output, "requests": r + 1 }),
        );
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
    }
}
