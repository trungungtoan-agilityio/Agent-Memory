//! The local worker's guard (#27): a random token made when the worker starts,
//! kept in `<home>/worker.token` (readable by the user only), sent by hooks,
//! MCP and the CLI in a header. Pages in a browser cannot read the file, so they
//! cannot write events or read memory.

use std::path::{Path, PathBuf};

pub const HEADER: &str = "x-agent-memory-token";

pub fn token_path(home: &Path) -> PathBuf {
    home.join("worker.token")
}

/// 32 random bytes as hex.
pub fn new_token() -> String {
    let mut bytes = [0u8; 32];
    #[cfg(unix)]
    let filled = {
        use std::io::Read;
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut bytes))
            .is_ok()
    };
    #[cfg(not(unix))]
    let filled = false;
    if !filled {
        // RandomState is seeded from the OS (BCryptGenRandom on Windows)
        use std::hash::{BuildHasher, Hasher};
        for chunk in bytes.chunks_mut(8) {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u128(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0),
            );
            h.write_u32(std::process::id());
            chunk.copy_from_slice(&h.finish().to_le_bytes()[..chunk.len()]);
        }
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Write the token so only this user can read it.
pub fn write_token(home: &Path, token: &str) -> std::io::Result<()> {
    let path = token_path(home);
    let _ = std::fs::remove_file(&path);
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        f.write_all(token.as_bytes())
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&path, token)
    }
}

/// The running worker's token (`AGENT_MEMORY_TOKEN`, else the file in the data folder).
pub fn read_token() -> Option<String> {
    if let Some(t) = std::env::var("AGENT_MEMORY_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
    {
        return Some(t);
    }
    std::fs::read_to_string(token_path(&crate::config::home_dir()))
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

/// Equal without leaking where they differ.
pub fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

/// Claude Code's transcripts folder: `$CLAUDE_CONFIG_DIR/projects` or `~/.claude/projects`.
pub fn transcripts_dir() -> Option<PathBuf> {
    let base = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(|h| PathBuf::from(h).join(".claude"))
        })?;
    Some(base.join("projects"))
}

/// Only Claude Code's own `.jsonl` transcripts may be read from a path a hook sends.
pub fn transcript_allowed(path: &str, dir: Option<&Path>) -> bool {
    let Some(dir) = dir.and_then(|d| std::fs::canonicalize(d).ok()) else {
        return false;
    };
    let Ok(p) = std::fs::canonicalize(path) else {
        return false;
    };
    p.starts_with(&dir) && p.extension().is_some_and(|e| e == "jsonl")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_and_transcripts() {
        let (a, b) = (new_token(), new_token());
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        assert!(same(&a, &a) && !same(&a, &b) && !same(&a, "x"));
        let dir = std::env::temp_dir().join(format!("am-auth-{}", std::process::id()));
        let projects = dir.join("projects/p");
        std::fs::create_dir_all(&projects).unwrap();
        std::fs::write(projects.join("s.jsonl"), "{}").unwrap();
        std::fs::write(dir.join("secret.txt"), "x").unwrap();
        let root = Some(dir.join("projects"));
        assert!(transcript_allowed(
            projects.join("s.jsonl").to_str().unwrap(),
            root.as_deref()
        ));
        assert!(!transcript_allowed(
            dir.join("secret.txt").to_str().unwrap(),
            root.as_deref()
        ));
        assert!(!transcript_allowed(
            &format!("{}/../../secret.txt", projects.display()),
            root.as_deref()
        ));
        assert!(!transcript_allowed("/etc/passwd", root.as_deref()));
        write_token(&dir, "t").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(token_path(&dir))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }
}
