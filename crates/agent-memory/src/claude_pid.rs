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

/// Windows: walk up the process tree (ToolHelp snapshot) to a process whose
/// name says claude, else the parent.
#[cfg(windows)]
pub fn claude_pid() -> u32 {
    use std::collections::HashMap;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    let mut procs: HashMap<u32, (u32, String)> = HashMap::new();
    // SAFETY: plain Win32 calls on a snapshot handle we own and close.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return 0;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut e);
        while ok != 0 {
            let len = e
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(e.szExeFile.len());
            procs.insert(
                e.th32ProcessID,
                (
                    e.th32ParentProcessID,
                    String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase(),
                ),
            );
            ok = Process32NextW(snap, &mut e);
        }
        CloseHandle(snap);
    }
    let parent = procs.get(&std::process::id()).map(|p| p.0).unwrap_or(0);
    let mut pid = parent;
    for _ in 0..5 {
        match procs.get(&pid) {
            Some((_, name)) if name.contains("claude") => return pid,
            Some((ppid, _)) if *ppid != 0 && *ppid != pid => pid = *ppid,
            _ => break,
        }
    }
    parent
}

#[cfg(not(any(unix, windows)))]
pub fn claude_pid() -> u32 {
    0
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_a_parent() {
        assert!(super::claude_pid() > 0);
    }
}
