//! Claude's own words from a Claude Code transcript (JSONL), only what was
//! added since `offset` and only whole lines. A port of `transcript.ts`.

use std::io::{Read, Seek, SeekFrom};

pub fn read_assistant_text(path: &str, offset: u64, max_bytes: u64) -> (Vec<String>, u64) {
    let Ok(meta) = std::fs::metadata(path) else {
        return (Vec::new(), offset);
    };
    let size = meta.len();
    let offset = if size < offset { 0 } else { offset }; // replaced
    if size == offset {
        return (Vec::new(), offset);
    }
    let start = offset.max(size.saturating_sub(max_bytes));
    let mut buf = Vec::new();
    if let Ok(mut f) = std::fs::File::open(path) {
        if f.seek(SeekFrom::Start(start)).is_err()
            || f.take(size - start).read_to_end(&mut buf).is_err()
        {
            return (Vec::new(), offset);
        }
    }
    let Some(last_nl) = buf.iter().rposition(|&b| b == b'\n') else {
        return (Vec::new(), offset);
    };
    let text = String::from_utf8_lossy(&buf[..last_nl]);
    let mut lines: Vec<&str> = text.split('\n').collect();
    if start > offset && !lines.is_empty() {
        lines.remove(0); // first line may be cut
    }
    let mut texts = Vec::new();
    for line in lines.into_iter().filter(|l| !l.trim().is_empty()) {
        let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if entry["type"] != "assistant" {
            continue;
        }
        let Some(content) = entry["message"]["content"].as_array() else {
            continue;
        };
        let said: Vec<String> = content
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect();
        let said = said.join("\n");
        if said.encode_utf16().count() >= 40 {
            texts.push(said);
        }
    }
    (texts, start + last_nl as u64 + 1)
}
