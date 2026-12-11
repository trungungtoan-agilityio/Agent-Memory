//! Languages the code index understands: TypeScript, TSX, JavaScript, Go, Python.

use tree_sitter::Language;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    TypeScript,
    Tsx,
    JavaScript,
    Go,
    Python,
}

impl Lang {
    pub fn name(self) -> &'static str {
        match self {
            Lang::TypeScript => "typescript",
            Lang::Tsx => "tsx",
            Lang::JavaScript => "javascript",
            Lang::Go => "go",
            Lang::Python => "python",
        }
    }

    pub fn grammar(self) -> Language {
        match self {
            Lang::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Lang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
            Lang::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
            Lang::Go => tree_sitter_go::LANGUAGE.into(),
            Lang::Python => tree_sitter_python::LANGUAGE.into(),
        }
    }
}

pub fn language_for(path: &str) -> Option<Lang> {
    // declarations, bundles and generated code
    const SKIP: &[&str] = &[
        ".d.ts",
        ".min.js",
        ".pb.go",
        "_pb2.py",
        "_pb2_grpc.py",
        "_gen.go",
        ".gen.go",
    ];
    let file = path.rsplit('/').next().unwrap_or(path);
    if SKIP.iter().any(|s| file.ends_with(s))
        || file.starts_with("zz_generated")
        || file.starts_with("mock_")
    {
        return None;
    }
    let ext = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())?;
    match ext.as_str() {
        "ts" | "mts" | "cts" => Some(Lang::TypeScript),
        "tsx" => Some(Lang::Tsx),
        "js" | "jsx" | "mjs" | "cjs" => Some(Lang::JavaScript),
        "go" => Some(Lang::Go),
        "py" | "pyi" => Some(Lang::Python),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_by_extension() {
        assert_eq!(language_for("a/b.tsx"), Some(Lang::Tsx));
        assert_eq!(language_for("a/b.MTS"), Some(Lang::TypeScript));
        assert_eq!(language_for("a/b.d.ts"), None);
        assert_eq!(language_for("a/b.min.js"), None);
        assert_eq!(language_for("README.md"), None);
        assert_eq!(language_for("api/receipt.go"), Some(Lang::Go));
        assert_eq!(language_for("api/receipt.pb.go"), None);
        assert_eq!(language_for("app/models.py"), Some(Lang::Python));
        assert_eq!(language_for("app/x_pb2.py"), None);
    }
}
