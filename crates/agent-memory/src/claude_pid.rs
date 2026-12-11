//! The process id of the Claude Code instance that started this process.
//! Hooks and the MCP server are both its children (hooks sometimes through a
//! shell), so this id ties MCP calls to the session the hooks reported.

#[cfg(target_os = "linux")]
pub fn claude_pid() -> u32 {
    let parent = parent_of(std::process::id()).unwrap_or(0);
    let mut pid = parent;
    for _ in 0..5 {
        if pid <= 1 {
            break;
        }
        let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        if String::from_utf8_lossy(&cmd)
            .to_lowercase()
            .contains("claude")
        {
            return pid;
        }
        match parent_of(pid) {
            Some(p) if p > 0 => pid = p,
            _ => break,
        }
    }
    parent
}

#[cfg(target_os = "linux")]
fn parent_of(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // "pid (comm) state ppid ..." — comm may hold spaces or parentheses
    let after = &stat[stat.rfind(')')? + 2..];
    after.split_whitespace().nth(1)?.parse().ok()
}

#[cfg(all(unix, not(target_os = "linux")))]
pub fn claude_pid() -> u32 {
    std::os::unix::process::parent_id()
}

#[cfg(not(unix))]
pub fn claude_pid() -> u32 {
    0
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg(unix)]
    fn finds_a_parent() {
        assert!(super::claude_pid() > 0);
    }
}
