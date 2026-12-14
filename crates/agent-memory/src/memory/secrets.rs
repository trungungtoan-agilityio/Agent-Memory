//! Secrets are removed before anything is stored, so nothing secret is ever
//! sent to the Claude API either. Known token formats, private keys,
//! passwords in connection strings, and `name = value` pairs whose name says
//! secret are replaced by `[secret]`. Files that hold secrets (`.env`, keys)
//! are never read into memory at all (see `never_send`).

use regex::Regex;
use std::sync::OnceLock;

pub const SECRET: &str = "[secret]";

struct Rule {
    re: Regex,
    /// Capture group to replace; 0 = the whole match.
    group: usize,
    /// A name=value guess: only values that look like secrets (not code).
    guess: bool,
}

/// A value from a `name = value` pair looks like a secret, not like code:
/// it has a digit or base64-ish punctuation, and is not a call or a member.
fn looks_secret(v: &str, next: Option<char>) -> bool {
    if matches!(next, Some('(') | Some('.') | Some('[')) {
        return false;
    }
    let has_digit = v.chars().any(|c| c.is_ascii_digit());
    let has_mark = v
        .chars()
        .any(|c| matches!(c, '-' | '_' | '+' | '/' | '=' | '!' | '@' | '#' | '%' | '*'));
    let identifier_like = v.chars().all(|c| c.is_ascii_alphabetic() || c == '_');
    (has_digit || has_mark) && !identifier_like || (v.len() >= 24 && !identifier_like)
}

fn rules() -> &'static [Rule] {
    static R: OnceLock<Vec<Rule>> = OnceLock::new();
    R.get_or_init(|| {
        let r = |p: &str, group: usize| Rule { re: Regex::new(p).expect("secret pattern"), group, guess: false };
        let g = |p: &str, group: usize| Rule { re: Regex::new(p).expect("secret pattern"), group, guess: true };
        vec![
            // private keys (PEM)
            r(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----", 0),
            r(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*$", 0),
            // provider tokens
            r(r"\bsk-ant-[A-Za-z0-9_\-]{20,}", 0),
            r(r"\bsk-(?:proj-)?[A-Za-z0-9_\-]{32,}", 0),
            r(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b", 0),
            r(r"\bgh[pousr]_[A-Za-z0-9]{30,}\b", 0),
            r(r"\bgithub_pat_[A-Za-z0-9_]{40,}\b", 0),
            r(r"\bglpat-[A-Za-z0-9_\-]{20,}\b", 0),
            r(r"\b(?:sk|rk|pk)_(?:live|test)_[A-Za-z0-9]{16,}\b", 0),
            r(r"\bxox[abprs]-[A-Za-z0-9\-]{10,}\b", 0),
            r(r"\bAIza[0-9A-Za-z_\-]{35}\b", 0),
            r(r"\bnpm_[A-Za-z0-9]{36}\b", 0),
            r(r"\bSG\.[A-Za-z0-9_\-]{16,}\.[A-Za-z0-9_\-]{16,}\b", 0),
            // JSON Web Tokens
            r(r"\beyJ[A-Za-z0-9_\-]{8,}\.eyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}", 0),
            // passwords in URLs: scheme://user:PASSWORD@host
            r(r"(?i)\b[a-z][a-z0-9+.\-]*://[^\s:/@]+:([^\s@/]{3,})@", 1),
            // Authorization headers
            r(r"(?i)\bauthorization\s*[:=]\s*(?:bearer|basic|token)\s+([A-Za-z0-9._~+/=\-]{8,})", 1),
            // NAME=value where the name says secret (.env lines, YAML, JSON, CLI flags)
            g(
                r#"(?i)\b[A-Z0-9_.\-]*(?:password|passwd|pwd|secret|token|api[_\-]?key|access[_\-]?key|private[_\-]?key|client[_\-]?secret|credentials?)[A-Z0-9_.\-]*["']?\s*[:=]\s*["']?([^\s"',;}{)(]{6,})"#,
                1,
            ),
            r(r"(?i)--(?:password|passwd|token|secret|api-key)[= ]+([^\s$]{4,})", 1),
        ]
    })
}

/// Replace secrets with `[secret]`.
pub fn redact(text: &str) -> String {
    let mut out = text.to_string();
    for rule in rules() {
        if !rule.re.is_match(&out) {
            continue;
        }
        let mut result = String::with_capacity(out.len());
        let mut last = 0;
        for caps in rule.re.captures_iter(&out) {
            let Some(m) = caps.get(rule.group) else {
                continue;
            };
            // keep placeholders and obvious non-secrets as they are
            let v = m.as_str();
            if rule.group > 0
                && (v == SECRET
                    || v.starts_with('$')
                    || v.starts_with("${")
                    || v.starts_with("process.env")
                    || v.starts_with("os.")
                    || v.eq_ignore_ascii_case("null")
                    || v.eq_ignore_ascii_case("undefined"))
            {
                continue;
            }
            if rule.guess && !looks_secret(v, out[m.end()..].chars().next()) {
                continue;
            }
            result.push_str(&out[last..m.start()]);
            result.push_str(SECRET);
            last = m.end();
        }
        result.push_str(&out[last..]);
        out = result;
    }
    out
}

/// Paths whose content is never stored or sent (glob, `**` crosses folders).
pub const NEVER_SEND: &[&str] = &[
    "**/.env",
    "**/.env.*",
    "**/*.pem",
    "**/*.key",
    "**/*.p12",
    "**/*.pfx",
    "**/id_rsa*",
    "**/id_ed25519*",
    "**/secrets/**",
    "**/.secrets/**",
    "**/credentials*.json",
    "**/service-account*.json",
    "**/.npmrc",
    "**/.netrc",
    "**/terraform.tfstate*",
];

/// Example files are fine to read.
fn is_example(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    name.ends_with(".example")
        || name.ends_with(".sample")
        || name.ends_with(".template")
        || name.contains(".example.")
}

/// Lines of search output that come from a secret file (`.env:3:DB_PASSWORD=…`,
/// as `grep -r` and `rg` print them) are withheld (#30).
pub fn strip_secret_file_lines(text: &str, extra: &[String]) -> String {
    if !text.contains(':') {
        return text.to_string();
    }
    text.split('\n')
        .map(|l| match l.split_once(':') {
            Some((path, _))
                if !path.is_empty() && !path.contains(' ') && never_send(path, extra) =>
            {
                format!("[line from {path} withheld: secret file]")
            }
            _ => l.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn never_send(path: &str, extra: &[String]) -> bool {
    let p = path.replace('\\', "/");
    if is_example(&p) {
        return false;
    }
    NEVER_SEND
        .iter()
        .map(|s| s.to_string())
        .chain(extra.iter().cloned())
        .any(|g| glob_match(&g, &p))
}

/// Minimal glob: `*` (not `/`), `?`, `**` (any folders). A pattern without `/`
/// matches the file name anywhere.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pattern = if pattern.contains('/') {
        pattern.to_string()
    } else {
        format!("**/{pattern}")
    };
    let path = path.trim_start_matches("./");
    fn m(p: &[u8], s: &[u8]) -> bool {
        if p.is_empty() {
            return s.is_empty();
        }
        if p.starts_with(b"**/") {
            // zero folders, or skip one folder and try again
            if m(&p[3..], s) {
                return true;
            }
            return s
                .iter()
                .position(|&c| c == b'/')
                .is_some_and(|i| m(p, &s[i + 1..]));
        }
        if p.starts_with(b"**") {
            return (0..=s.len()).any(|i| m(&p[2..], &s[i..]));
        }
        match p[0] {
            b'*' => (0..=s.len())
                .take_while(|&i| i == 0 || s[i - 1] != b'/')
                .any(|i| m(&p[1..], &s[i..])),
            b'?' => !s.is_empty() && s[0] != b'/' && m(&p[1..], &s[1..]),
            c => !s.is_empty() && s[0] == c && m(&p[1..], &s[1..]),
        }
    }
    // an absolute path matches when any suffix of it does
    let pb = pattern.as_bytes();
    let sb = path.as_bytes();
    if m(pb, sb) {
        return true;
    }
    sb.iter()
        .enumerate()
        .filter(|(_, &c)| c == b'/')
        .any(|(i, _)| m(pb, &sb[i + 1..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_known_secrets() {
        let cases = [
            (
                "key sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789",
                "key [secret]",
            ),
            ("AWS AKIAIOSFODNN7EXAMPLE here", "AWS [secret] here"),
            (
                "token ghp_abcdefghijklmnopqrstuvwxyz0123456789AB",
                "token [secret]",
            ),
            ("stripe sk_live_51HxABCDEFGHIJKLMNOP", "stripe [secret]"),
            (
                "DATABASE_URL=postgres://app:s3cr3tP4ss@db:5432/x",
                "DATABASE_URL=postgres://app:[secret]@db:5432/x",
            ),
            ("JWT_SECRET=supersecretvalue123", "JWT_SECRET=[secret]"),
            (
                "\"apiKey\": \"abcd1234efgh5678\"",
                "\"apiKey\": \"[secret]\"",
            ),
            (
                "psql --password=hunter22 -h x",
                "psql --password=[secret] -h x",
            ),
            (
                "Authorization: Bearer abc.def.ghijklmnop",
                "Authorization: Bearer [secret]",
            ),
        ];
        for (input, want) in cases {
            assert_eq!(redact(input), want, "{input}");
        }
        let pem = "a\n-----BEGIN RSA PRIVATE KEY-----\nMIIabc\n-----END RSA PRIVATE KEY-----\nb";
        assert_eq!(redact(pem), "a\n[secret]\nb");
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U";
        assert_eq!(redact(jwt), "[secret]");
    }

    #[test]
    fn leaves_code_alone() {
        for s in [
            "const token = getToken();",
            "password: process.env.DB_PASSWORD",
            "api_key = os.environ['API_KEY']",
            "secret: ${{ secrets.DEPLOY_KEY }}",
            "func ValidatePassword(p string) bool",
            "skip the tokenizer",
        ] {
            assert_eq!(redact(s), s, "{s}");
        }
    }

    #[test]
    fn never_sends_secret_files() {
        assert!(never_send("/repo/.env", &[]));
        assert!(never_send("apps/api/.env.production", &[]));
        assert!(never_send("C:\\work\\certs\\server.pem", &[]));
        assert!(never_send("infra/secrets/db.yaml", &[]));
        assert!(!never_send("apps/api/.env.example", &[]));
        assert!(!never_send("src/env.ts", &[]));
        assert!(never_send("config/prod.yaml", &["config/prod.*".into()]));
        assert!(glob_match("src/**/*.go", "src/a/b/c.go"));
        assert!(!glob_match("src/*.go", "src/a/c.go"));
    }
}
