//! The TypeScript code-map tests, on the same sample project (tests/shop.json).

use agent_memory::code::cache::ParseCache;
use agent_memory::code::glossary::Entry;
use agent_memory::code::guard::{check_edit, similar_to, EditInput};
use agent_memory::code::impact::{format_impact, impact_of, resolve_targets};
use agent_memory::code::indexer::{index_repo, list_source_files, read_path_aliases};
use agent_memory::code::service::CodeService;
use agent_memory::code::store::CodeIndex;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

static N: AtomicUsize = AtomicUsize::new(0);

/// Write a project to a fresh temp folder; returns (root, home).
fn project(files: &[(String, String)]) -> (PathBuf, PathBuf) {
    let base = std::env::temp_dir().join(format!(
        "am-rs-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let root = base.join("proj");
    for (p, c) in files {
        let abs = root.join(p);
        std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
        std::fs::write(abs, c).unwrap();
    }
    let home = base.join("home");
    std::fs::create_dir_all(&home).unwrap();
    (std::fs::canonicalize(root).unwrap(), home)
}

fn shop() -> Vec<(String, String)> {
    let v: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(include_str!("shop.json")).unwrap();
    v.into_iter()
        .map(|(k, v)| (k, v.as_str().unwrap().to_string()))
        .collect()
}

fn service(files: &[(String, String)]) -> CodeService {
    let (root, home) = project(files);
    let mut code = CodeService::open(&root, &home).unwrap();
    code.refresh(None).unwrap();
    code
}

fn kinds(idx: &CodeIndex, name: &str) -> Vec<String> {
    idx.symbols_named(name)
        .unwrap()
        .into_iter()
        .map(|s| s.kind)
        .collect()
}

#[test]
fn lists_files_and_reads_aliases() {
    let (root, _) = project(&shop());
    let files = list_source_files(&root);
    assert!(files.contains(&"src/ui/ReceiptForm.tsx".to_string()));
    assert!(!files.iter().any(|f| f.contains("node_modules")));
    assert_eq!(
        read_path_aliases(&root),
        vec![("@/*".to_string(), vec!["src/*".to_string()])]
    );
}

#[test]
fn extracts_and_resolves_the_shop() {
    let code = service(&shop());
    let idx = &code.index;
    assert_eq!(idx.stats().unwrap()[0], ("files", 9));
    assert!(kinds(idx, "ReceiptService").contains(&"class".to_string()));
    assert_eq!(kinds(idx, "ReceiptService.createReceipt"), ["method"]);
    assert_eq!(kinds(idx, "ReceiptForm"), ["component"]);
    assert_eq!(kinds(idx, "POST /receipts"), ["route"]);
    assert_eq!(kinds(idx, "GET /receipts/:id"), ["route"]);
    assert_eq!(kinds(idx, "GET /health"), ["route"]);
    let svc = code
        .info("ReceiptService", 30)
        .into_iter()
        .find(|i| i.symbol.kind == "class")
        .unwrap();
    let users: Vec<String> = svc
        .used_by
        .iter()
        .map(|(k, _, p, _)| format!("{p}:{k}"))
        .collect();
    assert!(users.contains(&"src/receipts/receipt.controller.ts:import".to_string()));
    assert!(users.contains(&"test/receipt.service.test.ts:new".to_string()));
    let fmt = &code.info("formatMoney", 30)[0];
    assert!(fmt
        .used_by
        .iter()
        .any(|(_, from, _, _)| from == "ReceiptService.createReceipt"));
    let bus = &code.info("EventBus", 30)[0];
    assert!(bus
        .used_by
        .iter()
        .any(|(k, _, p, _)| p == "src/enrollment/enrollment.ts" && k == "import")); // via @/ alias
    let route = &code.info("POST /receipts", 30)[0];
    assert!(route
        .uses
        .iter()
        .any(|(k, t, _, _)| k == "handles" && t == "ReceiptController.create"));
}

#[test]
fn searches_like_the_typescript_version() {
    let code = service(&shop());
    assert_eq!(
        code.where_is("create receipt", 3, &[], false)[0].qualname,
        "ReceiptService.createReceipt"
    );
    assert!(code
        .where_is("receipt", 20, &[], false)
        .iter()
        .all(|h| !h.path.starts_with("test/")));
    assert!(code
        .where_is("receipt", 20, &[], true)
        .iter()
        .any(|h| h.path.starts_with("test/")));
    assert_eq!(
        code.where_is("money input", 20, &["component".into()], false)[0].name,
        "MoneyInput"
    );
    assert_eq!(
        code.where_is("enroll student", 20, &[], false)[0].name,
        "enrollStudent"
    );
    assert!(code.where_is("   ", 20, &[], false).is_empty());
}

#[test]
fn reindexes_only_changes_and_uses_the_cache() {
    let (root, home) = project(&shop());
    let idx = CodeIndex::open(&home.join("i.db")).unwrap();
    let mut cache = ParseCache::open(&home.join("c.db")).unwrap();
    assert_eq!(
        index_repo(&root, &idx, Some(&mut cache), 50_000)
            .unwrap()
            .parsed,
        9
    );
    assert_eq!(
        index_repo(&root, &idx, Some(&mut cache), 50_000)
            .unwrap()
            .parsed,
        0
    );
    std::fs::write(root.join("src/shared/money.ts"), "export const formatMoney = (n: number) => `${n} VND`;\nexport function parseMoney(s: string) { return Number(s); }\n").unwrap();
    std::fs::remove_file(root.join("src/server.js")).unwrap();
    let r = index_repo(&root, &idx, Some(&mut cache), 50_000).unwrap();
    assert_eq!((r.parsed, r.removed), (1, 1));
    assert_eq!(kinds(&idx, "parseMoney").len(), 1);
    assert!(kinds(&idx, "GET /health").is_empty());
    // a copy indexes from the cache
    let idx2 = CodeIndex::open(&home.join("i2.db")).unwrap();
    let r2 = index_repo(&root, &idx2, Some(&mut cache), 50_000).unwrap();
    assert_eq!((r2.parsed, r2.cache_hits), (8, 8));
    assert!(index_repo(&root, &idx2, None, 3).is_err()); // too many files
}

#[test]
fn features_glossary_and_vietnamese() {
    let mut code = service(&shop());
    let keys: Vec<String> = code.features().into_iter().map(|f| f.key).collect();
    for k in ["receipt", "enrollment", "shared"] {
        assert!(keys.contains(&k.to_string()), "{keys:?}");
    }
    let receipt = code
        .features()
        .into_iter()
        .find(|f| f.key == "receipt")
        .unwrap();
    let d = code.feature_detail(receipt.id, 15).unwrap();
    assert!(d.files.contains(&"src/ui/ReceiptForm.tsx".to_string()));
    assert_eq!(d.tests, ["test/receipt.service.test.ts"]);
    assert_eq!(
        d.events
            .iter()
            .map(|(k, t)| format!("{k} {t}"))
            .collect::<Vec<_>>(),
        ["emit receipt.created", "emit receipt.paid"]
    );

    code.add_glossary(&[
        Entry {
            term: "hóa đơn".into(),
            code: vec!["invoice".into()],
        },
        Entry {
            term: "tạo".into(),
            code: vec!["create".into()],
        },
        Entry {
            term: "phiếu thu".into(),
            code: vec!["receipt".into()],
        },
        Entry {
            term: "ghi danh".into(),
            code: vec!["enroll student".into()],
        },
    ]);
    assert_eq!(
        code.expand("tạo file PDF hóa đơn mới").terms,
        vec![
            vec![vec!["create".to_string()]],
            vec![vec!["file".into()]],
            vec![vec!["pdf".into()]],
            vec![vec!["invoice".into()]]
        ]
    );
    assert_eq!(code.expand("tao phieu thu moi").terms.len(), 2); // typed without accents
    assert_eq!(
        code.where_is("tạo phiếu thu", 5, &[], false)[0].qualname,
        "ReceiptService.createReceipt"
    );
    assert_eq!(
        code.where_is("ghi danh", 5, &[], false)[0].name,
        "enrollStudent"
    );
    assert!(code.where_is("đăng nhập", 5, &[], false).is_empty());
    assert!(code.feature_map(1200).contains("Receipt — "));
}

#[test]
fn team_feature_names_win() {
    let mut files = shop();
    files.push((
        ".agentmem/features.json".into(),
        r#"{"receipt":{"name":"Phiếu thu","aliases":["thu tiền"],"summary":"Thu tiền"}}"#.into(),
    ));
    files.push((
        ".agentmem/glossary.yml".into(),
        "học viên: student\n".into(),
    ));
    let code = service(&files);
    let r = code
        .features()
        .into_iter()
        .find(|f| f.key == "receipt")
        .unwrap();
    assert_eq!(
        (r.name.as_str(), r.aliases.clone()),
        ("Phiếu thu", vec!["thu tiền".to_string()])
    );
    assert!(code.glossary.file.ends_with(".agentmem/glossary.yml"));
    assert_eq!(code.find_feature("thu tiền", 3)[0].feature.key, "receipt");
}

#[test]
fn impact_follows_callers_events_ui_and_tests() {
    let code = service(&shop());
    let idx = &code.index;
    let r = impact_of(idx, &resolve_targets(idx, "formatMoney"), 2);
    assert!(r
        .direct
        .iter()
        .any(|p| p.symbol == "ReceiptService.createReceipt" && p.kind == "call"));
    assert!(r
        .indirect
        .iter()
        .any(|p| p.symbol == "ReceiptController.create"));
    assert_eq!(
        r.routes.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(),
        ["POST /receipts"]
    );
    assert_eq!(r.tests, ["test/receipt.service.test.ts"]);
    assert_eq!(
        r.files,
        [
            "src/receipts/receipt.controller.ts",
            "src/receipts/receipt.service.ts"
        ]
    );
    assert!(format_impact(&r).contains("Tests to run:"));
    let paid = impact_of(idx, &resolve_targets(idx, "ReceiptService.payReceipt"), 2);
    let ev = paid
        .events
        .iter()
        .find(|e| e.event == "receipt.paid")
        .unwrap();
    assert_eq!(
        (ev.role.as_str(), ev.others[0].path.as_str()),
        ("emits", "src/enrollment/enrollment.ts")
    );
    let ui = impact_of(idx, &resolve_targets(idx, "MoneyInput"), 2);
    assert!(ui
        .ui
        .iter()
        .any(|p| p.path == "src/ui/ReceiptForm.tsx" && p.kind == "render"));
    assert!(
        impact_of(idx, &resolve_targets(idx, "src/shared/money.ts"), 2)
            .files
            .contains(&"src/receipts/receipt.service.ts".to_string())
    );
    assert!(format_impact(&impact_of(idx, &[], 2)).contains("No such symbol"));
}

#[test]
fn guard_warns_blocks_once_and_finds_duplicates() {
    let code = service(&shop());
    let root: &Path = &code.root;
    assert!(
        similar_to(&code, "createReceipt", Some("src/billing/new.ts"), 5)
            .iter()
            .any(|h| h.qualname == "ReceiptService.createReceipt")
    );
    assert!(similar_to(&code, "makeInvoice", None, 5).is_empty());

    let edit = EditInput {
        file_path: Some(
            root.join("src/receipts/receipt.service.ts")
                .to_string_lossy()
                .into(),
        ),
        old_string: Some(r#"this.bus.emit("receipt.paid", { id });"#.into()),
        new_string: Some(r#"this.bus.emit("receipt.paid", { id, at: 1 });"#.into()),
        ..Default::default()
    };
    let mut warned = HashSet::new();
    let d = check_edit(
        &code,
        "Edit",
        &edit,
        root,
        "warn",
        3,
        &mut warned,
        vec![],
        vec![],
    )
    .unwrap();
    assert!(d.allow);
    assert!(d.message.contains("ReceiptService.payReceipt"));
    assert!(d.message.contains("receipt.paid (1 listeners)"));

    let write = EditInput {
        file_path: Some("src/billing/receipts.ts".into()),
        content: Some("export function createReceipt(n: number) { return n; }\n".into()),
        ..Default::default()
    };
    let first = check_edit(
        &code,
        "Write",
        &write,
        root,
        "block-once",
        3,
        &mut warned,
        vec![],
        vec![],
    )
    .unwrap();
    assert!(!first.allow);
    assert!(first
        .message
        .contains("ReceiptService.createReceipt (src/receipts/receipt.service.ts:8)"));
    assert!(
        check_edit(
            &code,
            "Write",
            &write,
            root,
            "block-once",
            3,
            &mut warned,
            vec![],
            vec![]
        )
        .unwrap()
        .allow
    );
    assert!(check_edit(
        &code,
        "Write",
        &write,
        root,
        "off",
        3,
        &mut HashSet::new(),
        vec![],
        vec![]
    )
    .is_none());
    let outside = EditInput {
        file_path: Some("/elsewhere/x.ts".into()),
        content: write.content.clone(),
        ..Default::default()
    };
    assert!(check_edit(
        &code,
        "Write",
        &outside,
        root,
        "block-once",
        3,
        &mut HashSet::new(),
        vec![],
        vec![]
    )
    .is_none());
}

#[test]
fn object_member_functions_are_methods() {
    let code = service(&[(
        "src/trpc/routers/customers.ts".into(),
        "export const customersRouter = createTRPCRouter({\n  upsert: protectedProcedure.input(s).mutation(async ({ input }) => save(input)),\n  label: \"x\",\n});\n".into(),
    )]);
    assert_eq!(kinds(&code.index, "customersRouter.upsert"), ["method"]);
    assert!(kinds(&code.index, "customersRouter.label").is_empty());
}
