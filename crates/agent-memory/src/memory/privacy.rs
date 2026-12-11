//! Privacy filters applied before anything is stored. A port of `privacy.ts`.

use regex::Regex;
use std::sync::OnceLock;

pub const REDACTED: &str = "[private]";

fn patterns() -> &'static (Regex, Regex) {
    static P: OnceLock<(Regex, Regex)> = OnceLock::new();
    P.get_or_init(|| {
        (
            Regex::new(r"(?is)<private>.*?</private>").unwrap(),
            Regex::new(r"(?is)<private>.*$").unwrap(),
        )
    })
}

/// What is stored: `<private>` parts removed, secrets redacted.
pub fn scrub(text: &str) -> String {
    super::secrets::redact(&strip_private(text))
}

pub fn strip_private(text: &str) -> String {
    let (block, unclosed) = patterns();
    let a = block.replace_all(text, REDACTED);
    unclosed.replace(&a, REDACTED).into_owned()
}

/// Cut to `max` UTF-16 units like the TS version (`text.length`).
pub fn truncate(text: &str, max: usize) -> String {
    let len = text.encode_utf16().count();
    if len <= max {
        return text.to_string();
    }
    let keep = max.saturating_sub(40);
    let mut units = 0;
    let mut cut = 0;
    for (i, c) in text.char_indices() {
        if units + c.len_utf16() > keep {
            break;
        }
        units += c.len_utf16();
        cut = i + c.len_utf8();
    }
    format!("{}\n…[cut {} chars]", &text[..cut], len - units)
}

/// Any tool input or output as a cleaned, bounded string.
pub fn clean_value(v: &serde_json::Value, max: usize) -> String {
    let text = match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    };
    truncate(&scrub(&text), max)
}

pub fn is_fully_private(text: &str) -> bool {
    strip_private(text).replace(REDACTED, "").trim().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_the_typescript_version() {
        assert_eq!(
            strip_private("key <private>sk-123</private> ok"),
            "key [private] ok"
        );
        assert_eq!(
            strip_private("a <PRIVATE>x\ny</Private> b"),
            "a [private] b"
        );
        assert_eq!(
            strip_private("visible <private> secret forever"),
            "visible [private]"
        );
        assert!(is_fully_private("<private>all of it</private>"));
        assert!(!is_fully_private("hi <private>x</private>"));
        assert!(truncate(&"x".repeat(500), 100).len() < 140);
        assert_eq!(
            clean_value(&serde_json::json!({"a": "<private>s</private>"}), 1000),
            r#"{"a":"[private]"}"#
        );
    }
}
