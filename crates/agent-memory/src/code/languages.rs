//! Languages the code index understands: TypeScript, TSX, JavaScript.

use tree_sitter::Language;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    TypeScript,
    Tsx,
    JavaScript,
}

impl Lang {
    pub fn name(self) -> &'static str {
        match self {
            Lang::TypeScript => "typescript",
            Lang::Tsx => "tsx",
            Lang::JavaScript => "javascript",
        }
    }

    pub fn grammar(self) -> Language {
        match self {
            Lang::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Lang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
            Lang::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        }
    }
}

pub fn language_for(path: &str) -> Option<Lang> {
    if path.ends_with(".d.ts") || path.ends_with(".min.js") {
        return None;
    }
    let ext = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())?;
    match ext.as_str() {
        "ts" | "mts" | "cts" => Some(Lang::TypeScript),
        "tsx" => Some(Lang::Tsx),
        "js" | "jsx" | "mjs" | "cjs" => Some(Lang::JavaScript),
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
    }
}
