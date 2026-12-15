//! Languages the code index understands: TypeScript, TSX, JavaScript, Go, Python, Dart,
//! and DevOps files read without a grammar (.env examples, Dockerfiles, infra YAML, Terraform).

use tree_sitter::Language;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    TypeScript,
    Tsx,
    JavaScript,
    Go,
    Python,
    Dart,
    Java,
    Kotlin,
    Swift,
    Php,
    CSharp,
    Ruby,
    DotEnv,
    Dockerfile,
    Yaml,
    Terraform,
}

impl Lang {
    pub fn name(self) -> &'static str {
        match self {
            Lang::TypeScript => "typescript",
            Lang::Tsx => "tsx",
            Lang::JavaScript => "javascript",
            Lang::Go => "go",
            Lang::Python => "python",
            Lang::Dart => "dart",
            Lang::Java => "java",
            Lang::Kotlin => "kotlin",
            Lang::Swift => "swift",
            Lang::Php => "php",
            Lang::CSharp => "csharp",
            Lang::Ruby => "ruby",
            Lang::DotEnv => "dotenv",
            Lang::Dockerfile => "dockerfile",
            Lang::Yaml => "yaml",
            Lang::Terraform => "terraform",
        }
    }

    /// The line-based reader of a DevOps file, if this is one.
    pub fn infra(self) -> Option<super::extract_infra::Infra> {
        use super::extract_infra::Infra;
        match self {
            Lang::DotEnv => Some(Infra::DotEnv),
            Lang::Dockerfile => Some(Infra::Dockerfile),
            Lang::Yaml => Some(Infra::Yaml),
            Lang::Terraform => Some(Infra::Terraform),
            _ => None,
        }
    }

    /// The tree-sitter grammar (DevOps files have none and never ask for one).
    pub fn grammar(self) -> Language {
        match self {
            Lang::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Lang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
            Lang::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
            Lang::Go => tree_sitter_go::LANGUAGE.into(),
            Lang::Python => tree_sitter_python::LANGUAGE.into(),
            Lang::Dart => tree_sitter_dart::LANGUAGE.into(),
            Lang::Java => tree_sitter_java::LANGUAGE.into(),
            Lang::Kotlin => tree_sitter_kotlin_ng::LANGUAGE.into(),
            Lang::Swift => tree_sitter_swift::LANGUAGE.into(),
            Lang::Php => tree_sitter_php::LANGUAGE_PHP.into(),
            Lang::CSharp => tree_sitter_c_sharp::LANGUAGE.into(),
            Lang::Ruby => tree_sitter_ruby::LANGUAGE.into(),
            Lang::DotEnv | Lang::Dockerfile | Lang::Yaml | Lang::Terraform => {
                unreachable!("{} files are read without a grammar", self.name())
            }
        }
    }
}

pub fn language_for(path: &str) -> Option<Lang> {
    if let Some(i) = super::extract_infra::infra_for(path) {
        use super::extract_infra::Infra;
        return Some(match i {
            Infra::DotEnv => Lang::DotEnv,
            Infra::Dockerfile => Lang::Dockerfile,
            Infra::Yaml => Lang::Yaml,
            Infra::Terraform => Lang::Terraform,
        });
    }
    // declarations, bundles and generated code
    const SKIP: &[&str] = &[
        ".d.ts",
        ".min.js",
        ".pb.go",
        "_pb2.py",
        "_pb2_grpc.py",
        "_gen.go",
        ".gen.go",
        ".g.dart",
        ".freezed.dart",
        ".mocks.dart",
        ".gr.dart",
        ".config.dart",
        ".pb.dart",
        ".pbenum.dart",
        ".pbjson.dart",
        ".pbserver.dart",
    ];
    let file = path.rsplit('/').next().unwrap_or(path);
    // Flutter gen-l10n output: lib/l10n/app_localizations_vi.dart, l10n_pt_BR.dart
    if let Some(stem) = file.strip_suffix(".dart") {
        let dir = path.rsplit('/').nth(1).unwrap_or("");
        let locale = stem.rsplit_once('_').is_some_and(|(rest, last)| {
            let two = |s: &str| s.len() == 2 || s.len() == 3;
            (two(last) && last.chars().all(|c| c.is_ascii_lowercase()))
                || (last.len() == 2
                    && last.chars().all(|c| c.is_ascii_uppercase())
                    && rest.rsplit_once('_').is_some_and(|(_, l)| two(l)))
        });
        if locale
            && matches!(
                dir,
                "l10n" | "i18n" | "localization" | "localizations" | "generated"
            )
        {
            return None;
        }
    }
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
        "dart" => Some(Lang::Dart),
        "java" => Some(Lang::Java),
        "kt" | "kts" => Some(Lang::Kotlin),
        "swift" => Some(Lang::Swift),
        "php" => Some(Lang::Php),
        "cs" => Some(Lang::CSharp),
        "rb" | "rake" => Some(Lang::Ruby),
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
        assert_eq!(language_for("lib/receipt.dart"), Some(Lang::Dart));
        assert_eq!(language_for("lib/receipt.freezed.dart"), None);
        assert_eq!(language_for("lib/l10n/l10n_vi.dart"), None);
        assert_eq!(language_for("lib/l10n/app_localizations_pt_BR.dart"), None);
        assert_eq!(language_for("lib/l10n/l10n.dart"), Some(Lang::Dart));
        assert_eq!(language_for("lib/screens/game_tab.dart"), Some(Lang::Dart));
    }
}
