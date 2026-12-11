use std::io::{IsTerminal, Read, Write};

const USAGE: &str = "agent-memory (Rust) — persistent memory and a code map for Claude Code

Usage:
  agent-memory hook <event>     hook entry (session-start, prompt, tool, pre-tool, stop, session-end); reads JSON on stdin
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
