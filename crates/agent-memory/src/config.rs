//! Settings and folders, the same as the TypeScript version reads them:
//! `<home>/settings.json` where home is `AGENT_MEMORY_HOME` or `~/.agent-memory`.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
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
    /// Compression tokens a day (input + output); 0 = no limit.
    pub daily_token_limit: u64,
    /// Days raw tool input/output and prompts are kept once compressed (#30); 0 = delete at once.
    pub raw_retention_days: i64,
    /// Lots of ended sessions go through Message Batches (half the price; plan v5).
    pub batch_api: bool,
    /// Extra globs whose content is never stored or sent (added to the built-in list).
    pub never_send: Vec<String>,
    pub guard: GuardSettings,
    pub code_map: CodeMapSettings,
    pub workspace: WorkspaceSettings,
    pub github: GithubSettings,
    pub presence: PresenceSettings,
}

/// Share who works on what with the team through the branch `agentmem/presence` (pushes to origin).
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct PresenceSettings {
    pub enabled: bool,
}

/// GitHub pull requests and issues (`agent-memory github sync`).
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GithubSettings {
    /// Issues with these labels become bug items.
    pub bug_labels: Vec<String>,
    /// Sync at session start (at most every 5 minutes per repository).
    pub auto_sync: bool,
}

impl Default for GithubSettings {
    fn default() -> Self {
        GithubSettings {
            bug_labels: vec!["bug".into()],
            auto_sync: false,
        }
    }
}

/// Repositories of one product. The team lists them (`repos`: `acme/shop-api`,
/// a URL, or a folder name); each person may add where their clones are (`paths`).
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct WorkspaceSettings {
    pub name: String,
    pub repos: Vec<String>,
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ContextSettings {
    pub summaries: usize,
    pub observations: usize,
    pub token_budget: usize,
    /// Plan v5 step 5, off by default: pick by rings (this work, related features, recent)
    /// instead of only the most recent.
    pub rings: bool,
    /// How many neighbour features of the code map make the "related" ring.
    pub related_features: usize,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GuardSettings {
    /// off | warn | block-once
    pub mode: String,
    pub impact_files: usize,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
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
            // compression is summarising: the small model does it at a fraction of the cost (#28)
            model: "claude-haiku-5-5".into(),
            effort: "low".into(),
            batch_size: 10,
            max_tool_chars: 6000,
            skip_tools: vec![
                "TodoWrite".into(),
                // reading and searching are many calls of little value to remember (#28)
                "Read".into(),
                "Grep".into(),
                "Glob".into(),
                "LS".into(),
                "ListMcpResourcesTool".into(),
                "mcp__agent-memory__*".into(),
                "mcp__plugin_agent-memory*".into(),
            ],
            context: ContextSettings::default(),
            max_attempts: 3,
            daily_token_limit: 2_000_000,
            raw_retention_days: 7,
            batch_api: true,
            never_send: Vec::new(),
            guard: GuardSettings::default(),
            code_map: CodeMapSettings::default(),
            workspace: WorkspaceSettings::default(),
            github: GithubSettings::default(),
            presence: PresenceSettings::default(),
        }
    }
}

impl Default for ContextSettings {
    fn default() -> Self {
        ContextSettings {
            summaries: 5,
            observations: 30,
            token_budget: 4000,
            rings: false,
            related_features: 3,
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

/// Deep-merge `over` into `base`: objects key by key; the lists `neverSend` and
/// `skipTools` add up (a person cannot drop the team's rules); other values replace.
pub fn merge_json(base: &mut serde_json::Value, over: &serde_json::Value) {
    use serde_json::Value;
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                match b.get_mut(k) {
                    Some(Value::Array(existing))
                        if (k == "neverSend" || k == "skipTools") && v.is_array() =>
                    {
                        for item in v.as_array().into_iter().flatten() {
                            if !existing.contains(item) {
                                existing.push(item.clone());
                            }
                        }
                    }
                    Some(slot) if slot.is_object() && v.is_object() => merge_json(slot, v),
                    _ => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (b, o) => *b = o.clone(),
    }
}

/// The team's settings of a repository: `<root>/.agentmem/config.json`.
pub fn team_config(root: &std::path::Path) -> Result<Option<serde_json::Value>, String> {
    let file = root.join(".agentmem").join("config.json");
    match std::fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|e| format!("{} is not valid: {e}", file.display())),
        Err(_) => Ok(None),
    }
}

/// The person's own settings as written (`<home>/settings.json`), or `{}`.
pub fn personal_config() -> Result<serde_json::Value, String> {
    let file = home_dir().join("settings.json");
    match std::fs::read_to_string(&file) {
        Ok(text) => {
            serde_json::from_str(&text).map_err(|e| format!("{} is not valid: {e}", file.display()))
        }
        Err(_) => Ok(serde_json::json!({})),
    }
}

/// The root of the working tree holding `cwd` (the nearest folder with a
/// `.git` entry), found without running git.
pub fn tree_root(cwd: &std::path::Path) -> Option<PathBuf> {
    let abs = std::fs::canonicalize(cwd).ok()?;
    abs.ancestors()
        .find(|d| d.join(".git").exists())
        .map(|d| d.to_path_buf())
}

/// `base` with the team's settings laid over it, then the person's own
/// settings again (the person wins; `neverSend` and `skipTools` add up).
/// A team cannot set the port.
pub fn with_team(
    base: &Settings,
    team: &serde_json::Value,
    personal: &serde_json::Value,
) -> Settings {
    let mut team = team.clone();
    if let Some(o) = team.as_object_mut() {
        o.remove("port");
    }
    let Ok(mut v) = serde_json::to_value(base) else {
        return base.clone();
    };
    merge_json(&mut v, &team);
    merge_json(&mut v, personal);
    serde_json::from_value(v).unwrap_or_else(|_| base.clone())
}

/// Settings for work in a repository: defaults, the team's
/// `.agentmem/config.json`, then the person's settings.
pub fn settings_for(root: Option<&std::path::Path>) -> Result<Settings, String> {
    let base = load_settings()?;
    match root.map(team_config).transpose()?.flatten() {
        Some(team) => Ok(with_team(&base, &team, &personal_config()?)),
        None => Ok(base),
    }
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

#[cfg(test)]
mod team_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn merge_adds_safety_lists_and_replaces_the_rest() {
        let mut base = json!({ "neverSend": ["a"], "guard": { "mode": "block-once", "impactFiles": 3 }, "model": "x" });
        merge_json(
            &mut base,
            &json!({ "neverSend": ["b", "a"], "guard": { "mode": "warn" }, "model": "y" }),
        );
        assert_eq!(
            base,
            json!({ "neverSend": ["a", "b"], "guard": { "mode": "warn", "impactFiles": 3 }, "model": "y" })
        );
    }

    #[test]
    fn a_broken_team_value_keeps_the_base() {
        let base = Settings::default();
        let s = with_team(&base, &json!({ "batchSize": "many" }), &json!({}));
        assert_eq!(s, base);
    }
}
