//! Words of identifiers, paths and requests: `getReceiptByID` → get receipt
//! by id; Vietnamese text loses its accents for matching.

use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;

/// Split an identifier or a path into lowercase words.
pub fn split_identifier(name: &str) -> Vec<String> {
    let chars: Vec<char> = name.chars().collect();
    let mut spaced = String::with_capacity(name.len() + 8);
    for (i, &c) in chars.iter().enumerate() {
        if i > 0 && c.is_uppercase() {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
            // fooBar → foo Bar; HTTPServer → HTTP Server
            if prev.is_lowercase() || prev.is_ascii_digit() || (prev.is_uppercase() && next_lower) {
                spaced.push(' ');
            }
        }
        spaced.push(c);
    }
    spaced
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .collect()
}

/// Lowercase without accents; đ becomes d.
pub fn fold_accents(text: &str) -> String {
    text.nfd()
        .filter(|c| !is_combining_mark(*c))
        .map(|c| match c {
            'đ' => 'd',
            'Đ' => 'D',
            _ => c,
        })
        .collect::<String>()
        .to_lowercase()
}

/// Words of a request: identifiers split, accents removed, no duplicates.
pub fn query_words(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in text.split_whitespace() {
        for w in split_identifier(t) {
            let f = fold_accents(&w);
            if !out.contains(&f) {
                out.push(f);
            }
        }
    }
    out
}

/// Searchable text for names: each name lowercased plus its words.
pub fn search_terms(names: &[&str]) -> String {
    let mut words: Vec<String> = Vec::new();
    for n in names.iter().filter(|n| !n.is_empty()) {
        let lower = n.to_lowercase();
        if !words.contains(&lower) {
            words.push(lower);
        }
        for w in split_identifier(n) {
            if !words.contains(&w) {
                words.push(w);
            }
        }
    }
    words.join(" ")
}

const PATH_STOP: &[&str] = &[
    "src",
    "lib",
    "index",
    "ts",
    "tsx",
    "js",
    "jsx",
    "mjs",
    "cjs",
    "app",
    "components",
    "utils",
];

/// Words of a file path without the usual noise folders.
pub fn path_terms(path: &str) -> String {
    split_identifier(path)
        .into_iter()
        .filter(|w| !PATH_STOP.contains(&w.as_str()))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_like_the_typescript_version() {
        assert_eq!(
            split_identifier("getReceiptByID"),
            ["get", "receipt", "by", "id"]
        );
        assert_eq!(split_identifier("HTTPServer_v2"), ["http", "server", "v2"]);
        assert_eq!(
            split_identifier("src/ui/ReceiptForm.tsx"),
            ["src", "ui", "receipt", "form", "tsx"]
        );
    }

    #[test]
    fn folds_vietnamese() {
        assert_eq!(fold_accents("Phiếu thu Đăng ký"), "phieu thu dang ky");
        assert_eq!(
            query_words("đăng ký createUser"),
            ["dang", "ky", "create", "user"]
        );
    }

    #[test]
    fn terms() {
        assert_eq!(
            search_terms(&["ReceiptService", "ReceiptService.createReceipt"]),
            "receiptservice receipt service receiptservice.createreceipt create"
        );
        assert_eq!(
            path_terms("src/receipts/receipt.service.ts"),
            "receipts receipt service"
        );
    }
}
