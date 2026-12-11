//! The code-map tools as plain functions: name + arguments in, text out.
//! Same names, arguments and text as `src/code/tools.ts`.

use super::glossary::Entry;
use super::guard::similar_to;
use super::impact::{format_impact, impact_of, resolve_targets};
use super::service::{format_features, format_hits, format_info, CodeService};
use serde_json::Value;

pub const CODE_TOOLS: &[&str] = &[
    "where_is",
    "symbol_info",
    "find_feature",
    "feature_map",
    "glossary",
    "impact",
    "similar_code",
];

/// History of these features as text (the worker passes the memory database).
pub type HistoryFn<'a> = &'a dyn Fn(&CodeService, &[String]) -> String;

fn s<'a>(args: &'a Value, k: &str) -> &'a str {
    args.get(k).and_then(|v| v.as_str()).unwrap_or("")
}

fn n(args: &Value, k: &str, d: usize) -> usize {
    args.get(k)
        .and_then(|v| v.as_u64())
        .map(|v| v as usize)
        .unwrap_or(d)
}

pub fn run_code_tool(
    code: &mut CodeService,
    name: &str,
    args: &Value,
    history: Option<HistoryFn>,
) -> Result<String, String> {
    code.glossary.reload(); // the team or another session may have added words
    Ok(match name {
        "where_is" => {
            let kinds: Vec<String> = args
                .get("kinds")
                .and_then(|k| k.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let include_tests = args
                .get("include_tests")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let everywhere = args
                .get("workspace")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if everywhere {
                format_hits(&super::workspace::where_everywhere(
                    code,
                    s(args, "query"),
                    n(args, "limit", 15),
                    &kinds,
                    include_tests,
                ))
            } else {
                format_hits(&code.where_is(
                    s(args, "query"),
                    n(args, "limit", 15),
                    &kinds,
                    include_tests,
                ))
            }
        }
        "symbol_info" => format_info(&code.info(s(args, "name"), 30)),
        "find_feature" => {
            let found = code.find_feature(s(args, "query"), n(args, "limit", 3));
            let text = format_features(&found);
            let past = match (found.is_empty(), history) {
                (false, Some(h)) => h(
                    code,
                    &found
                        .iter()
                        .map(|f| f.feature.key.clone())
                        .collect::<Vec<_>>(),
                ),
                _ => String::new(),
            };
            if past.is_empty() {
                text
            } else {
                format!("{text}\n\n# History of these features\n{past}")
            }
        }
        "feature_map" => {
            let m = code.feature_map(4000);
            if m.is_empty() {
                "No features yet.".into()
            } else {
                m
            }
        }
        "glossary" => {
            let add: Vec<Entry> = args
                .get("add")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            let added = if add.is_empty() {
                0
            } else {
                code.add_glossary(&add)
            };
            let term = s(args, "term");
            let list = if term.is_empty() {
                code.glossary.all()
            } else {
                code.glossary.matches(term)
            };
            let body = if list.is_empty() {
                "No entries.".to_string()
            } else {
                list.iter()
                    .map(|e| format!("{}: {}", e.term, e.code.join(", ")))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            if add.is_empty() {
                body
            } else {
                format!("Added or extended {added}.\n{body}")
            }
        }
        "impact" => match args.get("diff").and_then(|v| v.as_str()) {
            Some(base) => {
                let base = if base.is_empty() {
                    super::diff::default_base(&code.root)
                } else {
                    base.to_string()
                };
                let changes = super::diff::changes_since(&code.root, &base)?;
                super::diff::format_markdown(&super::diff::diff_impact(
                    code,
                    &base,
                    &changes,
                    n(args, "depth", 2),
                ))
            }
            None => impact_text(code, s(args, "target"), n(args, "depth", 2)),
        },
        "similar_code" => {
            let hits = similar_to(code, s(args, "name"), None, 10);
            if hits.is_empty() {
                "Nothing similar found.".into()
            } else {
                format_hits(&hits)
            }
        }
        _ => return Err(format!("unknown code tool: {name}")),
    })
}

/// The impact report, plus callers of the reached routes in the workspace's other repositories.
pub fn impact_text(code: &CodeService, target: &str, depth: usize) -> String {
    let r = impact_of(&code.index, &resolve_targets(&code.index, target), depth);
    let mut text = format_impact(&r);
    let routes = super::workspace::routes_of(&r);
    if !routes.is_empty() && super::workspace::members(&code.root).len() > 1 {
        let others = super::workspace::open_others(code);
        text.push_str(&super::workspace::format_callers(
            &super::workspace::callers_elsewhere(&others, &routes),
        ));
    }
    text
}
