use std::io::{IsTerminal, Read, Write};

const USAGE: &str = "agent-memory — persistent memory and a code map for Claude Code

Usage:
  agent-memory hook <event>              hook entry (session-start, prompt, tool, pre-tool, stop, session-end); JSON on stdin
  agent-memory mcp                       the MCP server on stdio
  agent-memory worker                    run the worker in the foreground
  agent-memory start | stop | status     manage the background worker
  agent-memory context [path] [--rings|--recent] [--json]   what a new session in this folder would get
  agent-memory context --compare [path] [--sessions N] [--json]   recent vs rings, replayed on past sessions
  agent-memory search <words…>           search observations of the current project
  agent-memory index [path]              index the code of a working tree (only changed files, in parallel)
  agent-memory where <words…> [--workspace] [--json]   find where code lives (Vietnamese words go through the glossary)
  agent-memory workspace                 the repositories of this product (workspace in .agentmem/config.json)
  agent-memory info <name>               a symbol: definition, members, uses, used by
  agent-memory impact <name|path>        what a change can break, and the tests to run
  agent-memory impact --diff [base] [--json]   the same for everything changed since base (default origin/HEAD), as Markdown for a PR
  agent-memory feature <words…> [--json] the feature these words are about
  agent-memory map [--label] [--all]     list features; --label names them with Claude (+ glossary)
  agent-memory glossary [term = code words, …]
  agent-memory history [feature|decision|bug] [words…]
  agent-memory record <feature|decision|bug> <title…> [--status s] [--summary text] [--feature key]
                     [--files a,b] [--context|--decision|--reasons|--alternatives text] [--symptom|--cause|--fix|--test text] [--force]
  agent-memory decide <title…> [--decision …]   same as: record decision
  agent-memory bug <title…> [--symptom …]       same as: record bug
  agent-memory update <id|uid|title> [--status s] [--note text] [--files a,b]
  agent-memory sync                      read new commits of the default branch (merged features, fixed bugs)
  agent-memory export [dir]              write FEATURES.md, DECISIONS.md, BUGS.md (default <repo>/.agentmem/docs)
  agent-memory forget|restore|pin|unpin <observation|item> <id>
  agent-memory purge [--days N] [--all]  delete raw tool I/O and prompts older than N days (default rawRetentionDays)
  agent-memory review [accept|reject <id…|all>]   items agents proposed in .agentmem/inbox (team.review on)
  agent-memory presence [show|push]     who works on what on other machines (branch agentmem/presence)
  agent-memory github sync              merged pull requests and bug issues into the history (GITHUB_TOKEN or gh)
  agent-memory team init|sync            share glossary, feature names and history in <repo>/.agentmem
  agent-memory --version
";

fn fail(e: String) -> ! {
    eprintln!("agent-memory: {e}");
    std::process::exit(1);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or(&[]);
    match args.first().map(String::as_str) {
        Some("hook") => {
            let event = rest.first().map(String::as_str).unwrap_or("");
            let mut input = String::new();
            if !std::io::stdin().is_terminal() {
                let _ = std::io::stdin().read_to_string(&mut input);
            }
            if let Some(out) = agent_memory::hook::run(event, &input) {
                let _ = std::io::stdout().write_all(out.as_bytes());
            }
            // a hook never fails the session
        }
        Some("mcp") => agent_memory::mcp::run().unwrap_or_else(|e| fail(e)),
        Some("worker") => {
            // the compressor needs Claude credentials; without them events are queued
            let compressor = agent_memory::config::load_settings()
                .ok()
                .and_then(|s| {
                    let mut c = agent_memory::claude::Claude::from_env(&s.model, &s.effort)?;
                    c.usage_file = Some(agent_memory::memory::usage::usage_path(
                        &agent_memory::config::home_dir(),
                    ));
                    c.daily_limit = s.daily_token_limit;
                    Some(c)
                })
                .map(|c| {
                    std::sync::Arc::new(agent_memory::claude::ClaudeCompressor(c))
                        as std::sync::Arc<dyn agent_memory::worker::compressor::Compressor>
                });
            agent_memory::worker::run(compressor).unwrap_or_else(|e| fail(e))
        }
        Some(
            cmd @ ("index" | "where" | "info" | "impact" | "feature" | "map" | "glossary"
            | "workspace"),
        ) => agent_memory::cli_code::run(cmd, rest).unwrap_or_else(|e| fail(e)),
        Some(
            cmd @ ("start" | "stop" | "status" | "context" | "search" | "history" | "sync"
            | "export" | "forget" | "restore" | "pin" | "unpin" | "team" | "record"
            | "decide" | "bug" | "update" | "review" | "github" | "presence" | "purge"),
        ) => agent_memory::cli_memory::run(cmd, rest).unwrap_or_else(|e| fail(e)),
        Some("--version") | Some("-V") => println!("agent-memory {}", env!("CARGO_PKG_VERSION")),
        other => {
            print!("{USAGE}");
            if !matches!(other, None | Some("help") | Some("--help")) {
                std::process::exit(1);
            }
        }
    }
}
