use std::io::{IsTerminal, Read, Write};

const USAGE: &str = "agent-memory (Rust) — persistent memory and a code map for Claude Code

Usage:
  agent-memory hook <event>     hook entry (session-start, prompt, tool, pre-tool, stop, session-end); reads JSON on stdin
  agent-memory index [path]       index the code of a working tree (only changed files, parsed in parallel)
  agent-memory where <words…>     find where code lives (Vietnamese words go through the glossary)
  agent-memory info <name>        a symbol: definition, members, uses, used by
  agent-memory impact <name|path> what a change can break, and tests to run
  agent-memory feature <words…>   the feature these words are about
  agent-memory map                list features
  agent-memory glossary [term = code words, …]
  agent-memory worker            run the worker (Rust) in the foreground
  agent-memory mcp               run the MCP server on stdio
  agent-memory --version
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("hook") => {
            let event = args.get(1).map(String::as_str).unwrap_or("");
            let mut input = String::new();
            if !std::io::stdin().is_terminal() {
                let _ = std::io::stdin().read_to_string(&mut input);
            }
            if let Some(out) = agent_memory::hook::run(event, &input) {
                let _ = std::io::stdout().write_all(out.as_bytes());
            }
            // a hook never fails the session
        }
        Some(cmd @ ("index" | "where" | "info" | "impact" | "feature" | "map" | "glossary")) => {
            if let Err(e) = agent_memory::cli_code::run(cmd, &args[1..]) {
                eprintln!("agent-memory: {e}");
                std::process::exit(1);
            }
        }
        Some("mcp") => {
            if let Err(e) = agent_memory::mcp::run() {
                eprintln!("agent-memory: {e}");
                std::process::exit(1);
            }
        }
        Some("worker") => {
            if let Err(e) = agent_memory::worker::run(None) {
                eprintln!("agent-memory: {e}");
                std::process::exit(1);
            }
        }
        Some("--version") | Some("-V") => println!("agent-memory {}", env!("CARGO_PKG_VERSION")),
        _ => {
            print!("{USAGE}");
            if !matches!(
                args.first().map(String::as_str),
                None | Some("help") | Some("--help")
            ) {
                std::process::exit(1);
            }
        }
    }
}
