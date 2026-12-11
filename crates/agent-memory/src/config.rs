//! Settings and folders, the same as the TypeScript version reads them:
//! `<home>/settings.json` where home is `AGENT_MEMORY_HOME` or `~/.agent-memory`.

use serde::Deserialize;
use std::path::PathBuf;

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub port: u16,
    pub model: String,
    pub effort: String,
    pub batch_size: usize,
    pub max_tool_chars: usize,
    pub skip_tools: Vec<String>,
    pub context: ContextSettings,
    pub max_attempts: u32,
    /// Extra globs whose content is never stored or sent (added to the built-in list).
    pub never_send: Vec<String>,
    pub guard: GuardSettings,
    pub code_map: CodeMapSettings,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ContextSettings {
    pub summaries: usize,
    pub observations: usize,
    pub token_budget: usize,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GuardSettings {
    /// off | warn | block-once
    pub mode: String,
    pub impact_files: usize,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct CodeMapSettings {
    pub alias_language: String,
    pub context_tokens: usize,
    pub max_files: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            port: 37888,
            model: "claude-opus-5-5".into(),
            effort: "low".into(),
            batch_size: 10,
            max_tool_chars: 6000,
            skip_tools: vec![
                "TodoWrite".into(),
                "ListMcpResourcesTool".into(),
                "mcp__agent-memory__*".into(),
                "mcp__plugin_agent-memory*".into(),
            ],
            context: ContextSettings::default(),
            max_attempts: 3,
            never_send: Vec::new(),
            guard: GuardSettings::default(),
            code_map: CodeMapSettings::default(),
        }
    }
}

impl Default for ContextSettings {
    fn default() -> Self {
        ContextSettings {
            summaries: 5,
            observations: 30,
            token_budget: 4000,
        }
    }
}

impl Default for GuardSettings {
    fn default() -> Self {
        GuardSettings {
            mode: "block-once".into(),
            impact_files: 3,
        }
    }
}

impl Default for CodeMapSettings {
    fn default() -> Self {
        CodeMapSettings {
            alias_language: "Vietnamese".into(),
            context_tokens: 1200,
            max_files: 50_000,
        }
    }
}

/// Folder with the databases, settings and the worker's pid and log.
pub fn home_dir() -> PathBuf {
    if let Some(h) = std::env::var_os("AGENT_MEMORY_HOME") {
        return PathBuf::from(h);
    }
    let base = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .unwrap_or_else(|| ".".into());
    PathBuf::from(base).join(".agent-memory")
}

pub fn ensure_home() -> std::io::Result<PathBuf> {
    let dir = home_dir();
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Settings from `<home>/settings.json`; a missing file gives the defaults,
/// a broken one is an error (as in the TypeScript version).
pub fn load_settings() -> Result<Settings, String> {
    let file = home_dir().join("settings.json");
    let mut settings = match std::fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str::<Settings>(&text)
            .map_err(|e| format!("{} is not valid: {e}", file.display()))?,
        Err(_) => Settings::default(),
    };
    if let Some(port) = std::env::var("AGENT_MEMORY_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
    {
        settings.port = port;
    }
    Ok(settings)
}

/// True when `tool` matches a skip pattern (exact, or a prefix with a trailing `*`).
pub fn is_skipped_tool(tool: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|p| match p.strip_suffix('*') {
        Some(prefix) => tool.starts_with(prefix),
        None => tool == p,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_typescript_version() {
        let s: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(s, Settings::default());
        assert_eq!(s.port, 37888);
        assert_eq!(s.guard.mode, "block-once");
        assert_eq!(s.code_map.context_tokens, 1200);
    }

    #[test]
    fn partial_settings_keep_other_defaults() {
        let s: Settings = serde_json::from_str(
            r#"{"port": 4000, "guard": {"mode": "warn"}, "context": {"tokenBudget": 99}}"#,
        )
        .unwrap();
        assert_eq!(s.port, 4000);
        assert_eq!(s.guard.mode, "warn");
        assert_eq!(s.guard.impact_files, 3);
        assert_eq!(s.context.token_budget, 99);
        assert_eq!(s.context.summaries, 5);
    }

    #[test]
    fn skip_patterns() {
        let p = vec!["TodoWrite".to_string(), "mcp__agent-memory__*".to_string()];
        assert!(is_skipped_tool("TodoWrite", &p));
        assert!(is_skipped_tool("mcp__agent-memory__where_is", &p));
        assert!(!is_skipped_tool("Edit", &p));
    }
}
