//! Code-map commands of the CLI (same names and output as the TypeScript CLI).

use crate::code::cache::ParseCache;
use crate::code::glossary::Entry;
use crate::code::indexer::cache_path;
use crate::code::service::{format_features, format_hits, format_info, CodeService};
use crate::config::{ensure_home, settings_for, tree_root};

fn open_fresh(cwd: &std::path::Path, quiet: bool) -> Result<CodeService, String> {
    let home = ensure_home().map_err(|e| e.to_string())?;
    let settings = settings_for(tree_root(cwd).as_deref())?;
    let mut code = CodeService::open(cwd, &home)?;
    code.max_files = settings.code_map.max_files;
    let mut cache = ParseCache::open(&cache_path(&home)).map_err(|e| e.to_string())?;
    let report = code.refresh(Some(&mut cache))?;
    if !quiet {
        eprintln!(
            "{}: {} files, {} parsed ({} from cache), {} removed in {} ms",
            report.root, report.files, report.parsed, report.cache_hits, report.removed, report.ms
        );
    }
    Ok(code)
}

pub fn run(cmd: &str, rest: &[String]) -> Result<(), String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let json = rest.iter().any(|a| a == "--json");
    let words = rest
        .iter()
        .filter(|a| *a != "--json")
        .cloned()
        .collect::<Vec<_>>()
        .join(" ");
    match cmd {
        "index" => {
            let dir = rest.first().map(std::path::PathBuf::from).unwrap_or(cwd);
            let code = open_fresh(&dir, false)?;
            let stats = code.index.stats().map_err(|e| e.to_string())?;
            let json: serde_json::Map<String, serde_json::Value> = stats
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.into()))
                .collect();
            println!("{}", serde_json::Value::Object(json));
        }
        "where" => {
            let code = open_fresh(&cwd, true)?;
            let words = words.replace("--workspace", "").trim().to_string();
            let hits = if rest.iter().any(|a| a == "--workspace") {
                crate::code::workspace::where_everywhere(&code, &words, 15, &[], false)
            } else {
                code.where_is(&words, 15, &[], false)
            };
            if json {
                println!("{}", serde_json::to_string(&hits).unwrap_or_default());
            } else {
                println!("{}", format_hits(&hits));
            }
        }
        "info" => println!("{}", format_info(&open_fresh(&cwd, true)?.info(&words, 30))),
        "impact" => {
            let code = open_fresh(&cwd, true)?;
            if let Some(i) = rest.iter().position(|a| a == "--diff") {
                use crate::code::diff;
                let base = rest
                    .get(i + 1)
                    .filter(|b| !b.starts_with("--"))
                    .cloned()
                    .unwrap_or_else(|| diff::default_base(&code.root));
                let changes = diff::changes_since(&code.root, &base)?;
                let report = diff::diff_impact(&code, &base, &changes, 2);
                if json {
                    println!("{}", serde_json::to_string(&report).unwrap_or_default());
                } else {
                    println!("{}", diff::format_markdown(&report));
                }
                return Ok(());
            }
            println!("{}", crate::code::tools::impact_text(&code, &words, 2));
        }
        "workspace" => {
            let ms = crate::code::workspace::members(&cwd);
            if ms.len() == 1 {
                println!("no workspace: list the product's repositories in .agentmem/config.json, e.g. {{ \"workspace\": {{ \"name\": \"shop\", \"repos\": [\"acme/shop-api\", \"acme/shop-mobile\"] }} }}");
            }
            for m in ms {
                println!("{}  {}", m.name, m.root.display());
            }
        }
        "feature" => {
            let found = open_fresh(&cwd, true)?.find_feature(&words, 3);
            if json {
                println!("{}", serde_json::to_string(&found).unwrap_or_default());
            } else {
                println!("{}", format_features(&found));
            }
        }
        "map" => {
            let mut code = open_fresh(&cwd, true)?;
            if rest.iter().any(|a| a == "--label") {
                let settings = settings_for(tree_root(&cwd).as_deref())?;
                let claude = crate::claude::Claude::from_env(&settings.model, &settings.effort)
                    .ok_or(
                        "no Claude credentials: set ANTHROPIC_API_KEY or ANTHROPIC_AUTH_TOKEN",
                    )?;
                let language = settings.code_map.alias_language.clone();
                let label = |b: &[crate::claude::Sketch]| {
                    crate::claude::label(&claude, &language, b).map_err(|e| e.to_string())
                };
                let (labeled, added) =
                    code.label_features(&label, rest.iter().any(|a| a == "--all"))?;
                eprintln!(
                    "labeled {labeled} features, glossary +{added} ({})",
                    code.glossary.file.display()
                );
            }
            println!("{}", code.feature_map(100_000));
        }
        "glossary" => {
            let home = ensure_home().map_err(|e| e.to_string())?;
            let mut code = CodeService::open(&cwd, &home)?;
            if let Some((term, codes)) = words.split_once('=') {
                code.add_glossary(&[Entry {
                    term: term.trim().into(),
                    code: codes
                        .split(',')
                        .map(|w| w.trim().to_string())
                        .filter(|w| !w.is_empty())
                        .collect(),
                }]);
            }
            let all = code.glossary.all();
            println!(
                "{}",
                if all.is_empty() {
                    "(empty)".to_string()
                } else {
                    all.iter()
                        .map(|e| format!("{}: {}", e.term, e.code.join(", ")))
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            );
            eprintln!("file: {}", code.glossary.file.display());
        }
        _ => return Err(format!("unknown command: {cmd}")),
    }
    Ok(())
}
