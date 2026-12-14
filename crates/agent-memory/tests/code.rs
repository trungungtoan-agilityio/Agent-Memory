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
    // a tRPC procedure is a route now (P1.6); a plain value is nothing
    assert_eq!(kinds(&code.index, "RPC customersRouter.upsert"), ["route"]);
    assert!(kinds(&code.index, "customersRouter.label").is_empty());
}

fn polyglot() -> Vec<(String, String)> {
    [
        ("backend/go.mod", "module github.com/acme/api\n\ngo 1.22\n"),
        (
            "backend/internal/receipt/service.go",
            "package receipt\n\n// CreateReceipt stores a receipt.\nfunc CreateReceipt(in Input) (*Receipt, error) {\n\tr := &Receipt{Total: Total(in.Items)}\n\tbus.Publish(\"receipt.created\", r)\n\treturn r, nil\n}\n",
        ),
        (
            "backend/internal/receipt/total.go",
            "package receipt\n\nfunc Total(items []Item) int64 { return 0 }\n\ntype Receipt struct{ Total int64 }\n",
        ),
        (
            "backend/internal/receipt/service_test.go",
            "package receipt\n\nimport \"testing\"\n\nfunc TestCreateReceipt(t *testing.T) { CreateReceipt(Input{}) }\n",
        ),
        (
            "backend/cmd/api/main.go",
            "package main\n\nimport (\n\t\"net/http\"\n\t\"github.com/acme/api/internal/receipt\"\n)\n\nfunc createHandler(w http.ResponseWriter, r *http.Request) { receipt.CreateReceipt(receipt.Input{}) }\n\nfunc main() {\n\thttp.HandleFunc(\"POST /receipts\", createHandler)\n}\n",
        ),
        (
            "worker/app/services/receipt.py",
            "from app.core.money import round_vnd\n\n\nclass ReceiptPrinter:\n    \"\"\"Prints receipts.\"\"\"\n\n    def print_receipt(self, receipt):\n        return round_vnd(receipt.total)\n",
        ),
        ("worker/app/core/__init__.py", ""),
        ("worker/app/core/money.py", "def round_vnd(x):\n    return int(x)\n"),
        (
            "worker/app/api.py",
            "from fastapi import APIRouter\nfrom .services.receipt import ReceiptPrinter\n\nrouter = APIRouter(prefix=\"/print\")\n\n\n@router.post(\"/receipts\")\ndef print_one(id: int):\n    return ReceiptPrinter().print_receipt(id)\n",
        ),
        (
            "worker/tests/test_money.py",
            "from app.core.money import round_vnd\n\n\ndef test_round():\n    assert round_vnd(1.2) == 1\n",
        ),
        ("worker/app/models_pb2.py", "class Generated: pass\n"),
    ]
    .iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect()
}

#[test]
fn go_and_python_are_indexed_and_linked() {
    let code = service(&polyglot());
    let idx = &code.index;
    assert_eq!(
        idx.stats().unwrap()[0],
        ("files", 9),
        "generated files are skipped"
    );
    assert_eq!(kinds(idx, "CreateReceipt"), ["function"]);
    assert_eq!(kinds(idx, "Receipt"), ["class"]);
    assert_eq!(kinds(idx, "POST /receipts"), ["route"]);
    assert_eq!(kinds(idx, "POST /print/receipts"), ["route"]);
    assert_eq!(kinds(idx, "ReceiptPrinter.print_receipt"), ["method"]);
    // a Go call into another package resolves through go.mod's module path
    let create = &code.info("CreateReceipt", 30)[0];
    let users: Vec<String> = create
        .used_by
        .iter()
        .map(|(k, f, p, _)| format!("{p}:{k}:{f}"))
        .collect();
    assert!(
        users
            .iter()
            .any(|u| u.starts_with("backend/cmd/api/main.go:call:createHandler")),
        "{users:?}"
    );
    assert!(
        users
            .iter()
            .any(|u| u.starts_with("backend/internal/receipt/service_test.go:call")),
        "{users:?}"
    );
    // same package, other file
    let total = &code.info("Total", 30)[0];
    assert!(total
        .used_by
        .iter()
        .any(|(k, f, _, _)| k == "call" && f == "CreateReceipt"));
    // Python: absolute import from a sub-root (worker/), and a relative one
    let round = &code.info("round_vnd", 30)[0];
    assert!(round
        .used_by
        .iter()
        .any(|(k, _, p, _)| k == "import" && p == "worker/app/services/receipt.py"));
    let printer = &code.info("ReceiptPrinter", 30)[0];
    assert!(printer
        .used_by
        .iter()
        .any(|(k, _, p, _)| k == "import" && p == "worker/app/api.py"));
    // impact: route and tests
    let r = impact_of(idx, &resolve_targets(idx, "Total"), 3);
    assert!(
        r.routes.iter().any(|x| x.0 == "POST /receipts"),
        "{:?}",
        r.routes
    );
    assert!(
        r.tests
            .contains(&"backend/internal/receipt/service_test.go".to_string()),
        "{:?}",
        r.tests
    );
    let r = impact_of(idx, &resolve_targets(idx, "round_vnd"), 3);
    assert!(
        r.tests.contains(&"worker/tests/test_money.py".to_string()),
        "{:?}",
        r.tests
    );
    assert!(
        r.routes.iter().any(|x| x.0 == "POST /print/receipts"),
        "{:?}",
        r.routes
    );
    // search finds Go and Python by plain words
    assert_eq!(
        code.where_is("create receipt", 3, &[], false)[0].name,
        "CreateReceipt"
    );
    assert!(code
        .where_is("print receipt", 5, &[], false)
        .iter()
        .any(|h| h.path == "worker/app/services/receipt.py"));
}

#[test]
fn web_requests_meet_backend_routes() {
    let files: Vec<(String, String)> = [
        ("web/next.config.mjs", "export default {};\n"),
        (
            "web/src/app/receipts/page.tsx",
            "import { ReceiptList } from \"@/components/ReceiptList\";\nexport default function ReceiptsPage() { return <ReceiptList />; }\n",
        ),
        (
            "web/src/app/api/upload/route.ts",
            "export async function POST(req: Request) { return Response.json({}); }\n",
        ),
        (
            "web/src/lib/api.ts",
            "const API = process.env.NEXT_PUBLIC_API_URL;\nexport async function payReceipt(id: string) {\n  return fetch(`${API}/api/v1/receipts/${id}/pay`, { method: \"POST\" });\n}\nexport const listReceipts = () => axios.get(API + \"/api/v1/receipts\");\nexport const upload = (f: Blob) => fetch(\"/api/upload\", { method: \"POST\", body: f });\n",
        ),
        (
            "api/internal/http/routes.go",
            "package http\n\nfunc Register(r *gin.Engine, h *Handler) {\n\tv1 := r.Group(\"/api/v1\")\n\tv1.POST(\"/receipts/:id/pay\", h.PayReceipt)\n\tv1.GET(\"/receipts\", h.ListReceipts)\n}\n\nfunc (h *Handler) PayReceipt(c *gin.Context) { h.svc.MarkPaid(c.Param(\"id\")) }\nfunc (h *Handler) ListReceipts(c *gin.Context) {}\n",
        ),
        (
            "api/internal/receipt/service.go",
            "package receipt\n\nfunc (s *Service) MarkPaid(id string) error { return nil }\n",
        ),
        (
            "qa/tests/test_receipts_api.py",
            "def test_pay(client):\n    r = client.post(f\"/api/v1/receipts/{RID}/pay\")\n    assert r.status_code == 200\n",
        ),
    ]
    .iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect();
    let code = service(&files);
    let idx = &code.index;
    assert_eq!(kinds(idx, "PAGE /receipts"), ["route"]);
    assert_eq!(kinds(idx, "POST /api/upload"), ["route"]);
    // the Go route is called from the web app and from the Python API test
    let pay = &code.info("POST /api/v1/receipts/:id/pay", 30)[0];
    let callers: Vec<String> = pay
        .used_by
        .iter()
        .map(|(k, f, p, _)| format!("{p}:{k}:{f}"))
        .collect();
    assert!(
        callers
            .iter()
            .any(|c| c.starts_with("web/src/lib/api.ts:request:payReceipt")),
        "{callers:?}"
    );
    assert!(
        callers
            .iter()
            .any(|c| c.starts_with("qa/tests/test_receipts_api.py:request")),
        "{callers:?}"
    );
    let list = &code.info("GET /api/v1/receipts", 30)[0];
    assert!(list
        .used_by
        .iter()
        .any(|(k, f, _, _)| k == "request" && f == "listReceipts"));
    let upload = &code.info("POST /api/upload", 30)[0];
    assert!(upload
        .used_by
        .iter()
        .any(|(k, f, _, _)| k == "request" && f == "upload"));
    // changing the service reaches the route, the web caller and the API test
    let r = impact_of(idx, &resolve_targets(idx, "MarkPaid"), 4);
    let text = format_impact(&r);
    assert!(
        r.routes
            .iter()
            .any(|x| x.0 == "POST /api/v1/receipts/:id/pay"),
        "{text}"
    );
    assert!(
        r.files.contains(&"web/src/lib/api.ts".to_string()),
        "{text}"
    );
    assert!(
        r.tests
            .contains(&"qa/tests/test_receipts_api.py".to_string()),
        "{text}"
    );
}

#[test]
fn flutter_app_is_indexed_and_linked() {
    let files: Vec<(String, String)> = [
        ("mobile/pubspec.yaml", "name: shop\n"),
        (
            "mobile/lib/widgets/money_text.dart",
            "import 'package:flutter/material.dart';\n\nclass MoneyText extends StatelessWidget {\n  const MoneyText(this.value, {super.key});\n  final int value;\n  @override\n  Widget build(BuildContext context) => Text(formatVnd(value));\n}\n\nString formatVnd(int v) => '$v đ';\n",
        ),
        (
            "mobile/lib/screens/receipt_screen.dart",
            "import 'package:flutter/material.dart';\nimport 'package:shop/widgets/money_text.dart';\nimport '../api/receipt_api.dart';\n\nclass ReceiptScreen extends StatelessWidget {\n  const ReceiptScreen({super.key});\n  @override\n  Widget build(BuildContext context) => const MoneyText(1000);\n}\n",
        ),
        (
            "mobile/lib/api/receipt_api.dart",
            "class ReceiptApi {\n  Future<void> pay(String id) => dio.post('/api/v1/receipts/$id/pay');\n}\n",
        ),
        (
            "mobile/lib/widgets/money_text.g.dart",
            "// GENERATED CODE - DO NOT MODIFY BY HAND\npart of 'money_text.dart';\n",
        ),
        (
            "mobile/test/money_text_test.dart",
            "import 'package:shop/widgets/money_text.dart';\n\nvoid main() {\n  testWidgets('shows đ', (t) async { await t.pumpWidget(const MoneyText(1)); });\n}\n",
        ),
        (
            "api/routes.go",
            "package api\n\nfunc Register(r *gin.Engine) {\n\tr.POST(\"/api/v1/receipts/:id/pay\", payReceipt)\n}\n\nfunc payReceipt(c *gin.Context) {}\n",
        ),
    ]
    .iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect();
    let code = service(&files);
    let idx = &code.index;
    assert_eq!(
        idx.stats().unwrap()[0],
        ("files", 5),
        "generated .g.dart is skipped"
    );
    assert_eq!(kinds(idx, "MoneyText"), ["component"]);
    let money = &code.info("MoneyText", 30)[0];
    let users: Vec<String> = money
        .used_by
        .iter()
        .map(|(k, f, p, _)| format!("{p}:{k}:{f}"))
        .collect();
    assert!(
        users
            .iter()
            .any(|u| u
                .starts_with("mobile/lib/screens/receipt_screen.dart:render:ReceiptScreen.build")),
        "{users:?}"
    );
    let r = impact_of(idx, &resolve_targets(idx, "MoneyText"), 2);
    assert!(
        r.ui.iter()
            .any(|p| p.path == "mobile/lib/screens/receipt_screen.dart"),
        "{}",
        format_impact(&r)
    );
    assert!(
        r.tests
            .contains(&"mobile/test/money_text_test.dart".to_string()),
        "{}",
        format_impact(&r)
    );
    // the app's request meets the Go route
    let pay = &code.info("POST /api/v1/receipts/:id/pay", 30)[0];
    assert!(pay
        .used_by
        .iter()
        .any(|(k, f, _, _)| k == "request" && f == "ReceiptApi.pay"));
}

fn git_repo(dir: &Path, origin: &str, files: &[(&str, &str)]) {
    for (p, c) in files {
        let abs = dir.join(p);
        std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
        std::fs::write(abs, c).unwrap();
    }
    for args in [vec!["init", "-q"], vec!["remote", "add", "origin", origin]] {
        let ok = std::process::Command::new("git")
            .args(&args)
            .current_dir(dir)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }
}

#[test]
fn a_workspace_spans_backend_web_and_mobile() {
    let base = std::env::temp_dir().join(format!(
        "am-ws-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let home = base.join("home");
    std::fs::create_dir_all(&home).unwrap();
    git_repo(
        &base.join("api"),
        "git@github.com:acme/shop-api.git",
        &[
            (".agentmem/config.json", r#"{ "workspace": { "name": "shop", "repos": ["acme/shop-web", "https://github.com/acme/shop-mobile"] } }"#),
            (".agentmem/glossary.yml", "phiếu thu: receipt\n"),
            ("routes.go", "package api\n\nfunc Register(r *gin.Engine) {\n\tr.POST(\"/api/v1/receipts/:id/pay\", payReceipt)\n}\n\nfunc payReceipt(c *gin.Context) { MarkPaid(c.Param(\"id\")) }\n\nfunc MarkPaid(id string) error { return nil }\n"),
        ],
    );
    git_repo(
        &base.join("shop-web"),
        "https://github.com/acme/shop-web.git",
        &[
            ("src/receipts/pay.ts", "export const payReceipt = (id: string) => fetch(`${API}/api/v1/receipts/${id}/pay`, { method: \"POST\" });\nexport function ReceiptTotal() { return null; }\n"),
            ("e2e/pay.spec.ts", "test('pays', async ({ request }) => { await request.post('/api/v1/receipts/1/pay'); });\n"),
        ],
    );
    git_repo(
        &base.join("mobile"),
        "https://github.com/acme/shop-mobile",
        &[("lib/receipt_api.dart", "class ReceiptApi {\n  Future<void> pay(String id) => dio.post('/api/v1/receipts/$id/pay');\n}\n")],
    );
    git_repo(
        &base.join("other"),
        "https://github.com/acme/blog",
        &[("src/receipt.ts", "export const receiptOfBlog = 1;\n")],
    );

    let root = std::fs::canonicalize(base.join("api")).unwrap();
    let names: Vec<String> = agent_memory::code::workspace::members(&root)
        .into_iter()
        .map(|m| m.name)
        .collect();
    assert!(
        names.contains(&"shop-web".to_string()) && names.contains(&"shop-mobile".to_string()),
        "{names:?}"
    );
    assert_eq!(
        names.len(),
        3,
        "{names:?}: the unrelated repository is not a member"
    );
    assert_eq!(names[0], "shop-api");

    let mut code = CodeService::open(&root, &home).unwrap();
    code.refresh(None).unwrap();
    // a backend change reaches the web and mobile code that calls its route, and the e2e test
    let text = agent_memory::code::tools::impact_text(&code, "MarkPaid", 3);
    assert!(
        text.contains("shop-web:src/receipts/pay.ts:1 POST /api/v1/receipts/{}/pay in payReceipt"),
        "{text}"
    );
    assert!(
        text.contains("shop-mobile:lib/receipt_api.dart:2"),
        "{text}"
    );
    assert!(
        text.contains("Tests in other repositories to run:\n- shop-web:e2e/pay.spec.ts"),
        "{text}"
    );
    // search everywhere, with this repository's glossary
    let hits = agent_memory::code::workspace::where_everywhere(&code, "phiếu thu", 10, &[], false);
    let paths: Vec<&str> = hits.iter().map(|h| h.path.as_str()).collect();
    assert!(paths.contains(&"shop-web:src/receipts/pay.ts"), "{paths:?}");
    assert!(
        paths.contains(&"shop-mobile:lib/receipt_api.dart"),
        "{paths:?}"
    );
    assert!(!paths.iter().any(|p| p.starts_with("blog:")));
}

#[test]
fn impact_of_a_branch_diff() {
    use agent_memory::code::diff::{changes_since, diff_impact, format_markdown, MARKER};
    let (root, home) = project(&shop());
    let g = |args: &[&str]| {
        let ok = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .current_dir(&root)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    };
    g(&["init", "-q", "-b", "main"]);
    g(&["add", "-A"]);
    g(&["commit", "-qm", "base"]);
    g(&["checkout", "-q", "-b", "feat/round"]);
    // a committed change inside formatMoney, an uncommitted one, a deleted file
    let money = root.join("src/shared/money.ts");
    let text = std::fs::read_to_string(&money).unwrap();
    std::fs::write(&money, text.replace("toFixed(2)", "toFixed(0)")).unwrap();
    g(&["commit", "-qam", "round"]);
    std::fs::remove_file(root.join("src/ui/MoneyInput.tsx")).unwrap();

    let mut code = CodeService::open(&root, &home).unwrap();
    code.refresh(None).unwrap();
    let changes = changes_since(&root, "main").unwrap();
    assert!(changes
        .iter()
        .any(|c| c.path == "src/shared/money.ts" && !c.deleted));
    assert!(changes
        .iter()
        .any(|c| c.path == "src/ui/MoneyInput.tsx" && c.deleted));
    let r = diff_impact(&code, "main", &changes, 2);
    assert_eq!(r.changed[0].0, "src/shared/money.ts");
    assert!(
        r.changed[0].1.iter().any(|s| s == "formatMoney"),
        "{:?}",
        r.changed
    );
    assert!(r.impact.routes.iter().any(|x| x.0 == "POST /receipts"));
    assert!(
        r.tests
            .contains(&"test/receipt.service.test.ts".to_string()),
        "{:?}",
        r.tests
    );
    let md = format_markdown(&r);
    assert!(md.starts_with(MARKER));
    assert!(md.contains("src/ui/MoneyInput.tsx: **deleted**"), "{md}");
    assert!(md.contains("- [ ] test/receipt.service.test.ts"), "{md}");
    assert!(md.contains("`ReceiptService.createReceipt`"), "{md}");
    // nothing changed
    let none = diff_impact(&code, "HEAD", &[], 2);
    assert!(format_markdown(&none).contains("No indexed code changed"));
}

#[test]
fn api_contracts_trpc_openapi_graphql() {
    let files: Vec<(String, String)> = [
        (
            "api/src/trpc/routers/invoice.ts",
            "import { getInvoices } from \"../../db/invoices\";\nexport const invoiceRouter = createTRPCRouter({\n  list: protectedProcedure.query(async ({ ctx }) => getInvoices(ctx.db)),\n  paymentStatus: protectedProcedure.input(z.object({})).mutation(async () => markPaid()),\n});\n",
        ),
        (
            "api/src/trpc/routers/_app.ts",
            "import { invoiceRouter } from \"./invoice\";\nexport const appRouter = createTRPCRouter({ invoice: invoiceRouter });\n",
        ),
        ("api/src/db/invoices.ts", "export function getInvoices(db: Db) { return db.select(); }\nexport function markPaid() {}\n"),
        (
            "api/src/rest/teams.ts",
            "export const listTeams = createRoute({ method: \"get\", path: \"/teams/{id}\", summary: \"Teams\" });\napp.openapi(listTeams, handler);\n",
        ),
        (
            "api/src/graphql/resolvers.ts",
            "export const resolvers = {\n  Query: { receipts: listReceipts },\n  Mutation: { payReceipt(_p, args) { return pay(args.id); } },\n};\n",
        ),
        (
            "web/src/invoices.tsx",
            "export function Invoices() {\n  const { data } = useQuery(trpc.invoice.list.queryOptions());\n  const pay = useMutation(trpc.invoice.paymentStatus.mutationOptions());\n  return null;\n}\n",
        ),
        (
            "web/src/receipts.ts",
            "const Q = gql`query R { receipts(first: 5) { id } }`;\nexport const PAY = gql`mutation P($id: ID!) { payReceipt(id: $id) { ok } }`;\nexport const teams = () => fetch(`${API}/teams/${id}`);\n",
        ),
        (
            "shop/graphql/checkout.py",
            "import graphene\n\nclass CheckoutMutations(graphene.ObjectType):\n    checkout_complete = CheckoutComplete.Field()\n\nclass Query(graphene.ObjectType):\n    orders = graphene.List(Order)\n\n    def resolve_orders(self, info):\n        return []\n\n@strawberry.type\nclass Mutation:\n    @strawberry.mutation\n    def refund_order(self, id: int) -> bool:\n        return True\n",
        ),
        ("shop/graphql/mutations.py", "class CheckoutComplete(BaseMutation):\n    pass\n"),
        ("svc/graph/schema.resolvers.go", "package graph\n\nfunc (r *queryResolver) Shipments(ctx context.Context) ([]*Shipment, error) { return nil, nil }\n"),
        (
            "mobile/lib/queries.ts",
            "export const C = gql`mutation { checkoutComplete(id: 1) { ok } orders { id } shipments { id } refundOrder(id: 2) }`;\n",
        ),
    ]
    .iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect();
    let code = service(&files);
    let idx = &code.index;
    let callers = |route: &str| -> Vec<String> {
        code.info(route, 30)
            .first()
            .map(|i| {
                i.used_by
                    .iter()
                    .filter(|u| u.0 == "request")
                    .map(|u| format!("{}:{}", u.2, u.1))
                    .collect()
            })
            .unwrap_or_default()
    };
    // tRPC: mounted at appRouter.invoice
    assert_eq!(kinds(idx, "RPC invoiceRouter.list"), ["route"]);
    assert_eq!(
        callers("RPC invoiceRouter.list"),
        ["web/src/invoices.tsx:Invoices"]
    );
    assert_eq!(
        callers("RPC invoiceRouter.paymentStatus"),
        ["web/src/invoices.tsx:Invoices"]
    );
    // changing the query behind it reaches the page
    let r = impact_of(idx, &resolve_targets(idx, "getInvoices"), 3);
    assert!(r.routes.iter().any(|x| x.0 == "RPC invoiceRouter.list"));
    assert!(
        r.files.contains(&"web/src/invoices.tsx".to_string()),
        "{}",
        format_impact(&r)
    );
    // OpenAPI createRoute
    assert_eq!(callers("GET /teams/{id}"), ["web/src/receipts.ts:teams"]);
    // GraphQL: Apollo resolvers, graphene fields and resolve_*, strawberry, gqlgen
    // `const Q = gql\`…\``: a private constant has a symbol now (plan v5, step 6)
    assert_eq!(callers("GQL receipts"), ["web/src/receipts.ts:Q"]);
    assert_eq!(callers("GQL payReceipt"), ["web/src/receipts.ts:PAY"]);
    for (route, handler) in [
        ("GQL checkoutComplete", "CheckoutComplete"),
        ("GQL orders", "resolve_orders"),
        ("GQL refundOrder", "refund_order"),
        ("GQL shipments", "Shipments"),
    ] {
        let info = &code.info(route, 30)[0];
        assert!(
            info.uses
                .iter()
                .any(|u| u.0 == "handles" && u.1 == handler && u.2.is_some()),
            "{route}: {:?}",
            info.uses
        );
        assert!(
            info.used_by
                .iter()
                .any(|u| u.0 == "request" && u.2 == "mobile/lib/queries.ts"),
            "{route}: {:?}",
            info.used_by
        );
    }
}

#[test]
fn e2e_tests_map_to_pages_components_and_features() {
    let files: Vec<(String, String)> = [
        ("web/next.config.js", "module.exports = {};\n"),
        ("web/src/app/receipts/page.tsx", "import { PayButton } from \"../../receipts/PayButton\";\nexport default function ReceiptsPage() { return <PayButton />; }\n"),
        ("web/src/receipts/PayButton.tsx", "export function PayButton() { return <button data-testid=\"pay-receipt\">Pay</button>; }\n"),
        ("web/src/nav/Menu.tsx", "export function Menu() { return <Link href=\"/receipts\">Receipts</Link>; }\n"),
        (
            "web/e2e/receipts.spec.ts",
            "test('pays a receipt', async ({ page }) => {\n  await page.goto('/receipts');\n  await page.getByTestId('pay-receipt').click();\n});\n",
        ),
        (
            "web/cypress/e2e/pay.cy.ts",
            "it('pays', () => {\n  cy.visit('/receipts');\n  cy.get('[data-testid=\"pay-receipt\"]').click();\n  cy.intercept('POST', '/api/receipts/*/pay');\n});\n",
        ),
        (
            "mobile/lib/pay_button.dart",
            "class PayButton extends StatelessWidget {\n  @override\n  Widget build(BuildContext context) => ElevatedButton(key: const Key('pay'), onPressed: null, child: Text('Pay'));\n}\n",
        ),
        (
            "mobile/integration_test/pay_test.dart",
            "void main() {\n  testWidgets('pays', (t) async {\n    await t.tap(find.byKey(const Key('pay')));\n  });\n}\n",
        ),
    ]
    .iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect();
    let code = service(&files);
    let idx = &code.index;
    // the page is visited by both E2E suites and linked from the menu
    let page = &code.info("PAGE /receipts", 30)[0];
    let visitors: Vec<&str> = page
        .used_by
        .iter()
        .filter(|u| u.0 == "request")
        .map(|u| u.2.as_str())
        .collect();
    for f in [
        "web/e2e/receipts.spec.ts",
        "web/cypress/e2e/pay.cy.ts",
        "web/src/nav/Menu.tsx",
    ] {
        assert!(visitors.contains(&f), "{f}: {visitors:?}");
    }
    // selectors reach the component that declares the test id
    let button = &code.info("PayButton", 30);
    let web_btn = button
        .iter()
        .find(|i| i.symbol.path.ends_with(".tsx"))
        .unwrap();
    let selectors: Vec<&str> = web_btn
        .used_by
        .iter()
        .filter(|u| u.0 == "selects")
        .map(|u| u.2.as_str())
        .collect();
    assert_eq!(
        selectors,
        ["web/cypress/e2e/pay.cy.ts", "web/e2e/receipts.spec.ts"]
    );
    let dart_btn = button
        .iter()
        .find(|i| i.symbol.path.ends_with(".dart"))
        .unwrap();
    assert!(dart_btn
        .used_by
        .iter()
        .any(|u| u.0 == "selects" && u.2 == "mobile/integration_test/pay_test.dart"));
    // changing the button lists the E2E tests to run
    let r = impact_of(
        idx,
        &resolve_targets(idx, "web/src/receipts/PayButton.tsx"),
        2,
    );
    assert!(
        r.tests.contains(&"web/e2e/receipts.spec.ts".to_string())
            && r.tests.contains(&"web/cypress/e2e/pay.cy.ts".to_string()),
        "{}",
        format_impact(&r)
    );
    // and the feature lists them as its tests
    let f = code.find_feature("receipts", 3);
    let receipts = f
        .iter()
        .find(|d| d.files.iter().any(|p| p.ends_with("PayButton.tsx")))
        .expect("receipts feature");
    assert!(
        receipts
            .tests
            .contains(&"web/e2e/receipts.spec.ts".to_string()),
        "{:?}",
        receipts.tests
    );
}

#[test]
fn environment_variables_link_code_and_infra() {
    let files: Vec<(String, String)> = [
        (".env.example", "DATABASE_URL=\nSTRIPE_KEY=\n"),
        (".env", "DATABASE_URL=postgres://real:secret@prod/db\n"),
        ("docker-compose.yml", "services:\n  api:\n    image: shop/api\n    environment:\n      DATABASE_URL: ${DATABASE_URL}\n  worker:\n    image: shop/worker\n"),
        ("k8s/api.yaml", "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: api\nspec:\n  template:\n    spec:\n      containers:\n        - name: api\n          env:\n            - name: DATABASE_URL\n              valueFrom:\n                secretKeyRef:\n                  name: db\n"),
        ("infra/main.tf", "variable \"db_password\" {}\nresource \"aws_db_instance\" \"main\" {\n  password = var.db_password\n}\n"),
        ("web/src/db.ts", "export const db = connect(process.env.DATABASE_URL);\nexport const stripe = new Stripe(process.env[\"STRIPE_KEY\"]);\n"),
        ("api/db.go", "package api\n\nimport \"os\"\n\nfunc Open() { connect(os.Getenv(\"DATABASE_URL\")) }\n"),
        ("worker/db.py", "import os\n\nURL = os.environ[\"DATABASE_URL\"]\nKEY = os.getenv(\"STRIPE_KEY\")\n"),
        ("mobile/lib/env.dart", "const api = String.fromEnvironment('API_URL');\n"),
    ]
    .iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect();
    let code = service(&files);
    let idx = &code.index;
    let files_indexed: Vec<String> = list_source_files(&code.root);
    assert!(
        !files_indexed.contains(&".env".to_string()),
        "the real .env is never read"
    );
    assert!(files_indexed.contains(&".env.example".to_string()));
    // DATABASE_URL: defined in .env.example, compose and k8s; read from TS, Go and Python
    let defs = code.info("DATABASE_URL", 30);
    assert_eq!(
        defs.len(),
        3,
        "{:?}",
        defs.iter().map(|d| &d.symbol.path).collect::<Vec<_>>()
    );
    let users: Vec<String> = defs
        .iter()
        .flat_map(|d| d.used_by.iter().map(|u| format!("{}:{}", u.2, u.0)))
        .collect();
    for u in [
        "web/src/db.ts:env",
        "api/db.go:env",
        "worker/db.py:env",
        "docker-compose.yml:defines",
        "docker-compose.yml:env",
        "k8s/api.yaml:defines",
    ] {
        assert!(users.contains(&u.to_string()), "{u}: {users:?}");
    }
    let r = impact_of(idx, &resolve_targets(idx, "DATABASE_URL"), 2);
    for f in ["web/src/db.ts", "api/db.go", "worker/db.py"] {
        assert!(
            r.files.contains(&f.to_string()) || r.direct.iter().any(|p| p.path == f),
            "{f}: {}",
            format_impact(&r)
        );
    }
    // infra symbols and Terraform references
    assert!(kinds(idx, "api").contains(&"service".to_string()));
    assert_eq!(kinds(idx, "Deployment/api"), ["resource"]);
    let var = &code.info("var.db_password", 30)[0];
    assert!(
        var.used_by
            .iter()
            .any(|u| u.0 == "uses" && u.1 == "aws_db_instance.main"),
        "{:?}",
        var.used_by
    );
    // nothing from the real .env leaked into the index
    let dump = format!("{:?}", code.where_is("postgres secret prod", 20, &[], true));
    assert!(!dump.contains("secret@prod"));
}

#[test]
fn unchanged_files_are_not_read_again() {
    let (root, home) = project(&shop());
    let mut code = CodeService::open(&root, &home).unwrap();
    let first = code.refresh(None).unwrap();
    assert_eq!(first.read, first.files);
    let again = code.refresh(None).unwrap();
    assert_eq!(
        (again.read, again.parsed),
        (0, 0),
        "same size and mtime: not read (#33)"
    );
    std::thread::sleep(std::time::Duration::from_millis(20));
    let f = root.join("src/shared/money.ts");
    let text = std::fs::read_to_string(&f).unwrap();
    std::fs::write(&f, text.replace("toFixed(2)", "toFixed(3)")).unwrap();
    let changed = code.refresh(None).unwrap();
    assert_eq!((changed.read, changed.parsed), (1, 1));
}

#[test]
fn diff_counts_every_function_in_a_hunk_and_unicode_paths() {
    use agent_memory::code::diff::{changes_since, diff_impact, fit_comment, MARKER};
    let files: Vec<(String, String)> = vec![
        (
            "src/a.ts".into(),
            "export function one() {\n  return 1;\n}\nexport function two() {\n  return 2;\n}\n"
                .into(),
        ),
        (
            "src/phiếu thu.ts".into(),
            "export function inPhieu() {\n  return 0;\n}\n".into(),
        ),
    ];
    let (root, home) = project(&files);
    let g = |args: &[&str]| {
        assert!(std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .current_dir(&root)
            .status()
            .unwrap()
            .success())
    };
    g(&["init", "-q", "-b", "main"]);
    g(&["add", "-A"]);
    g(&["commit", "-qm", "base"]);
    // one hunk over the end of one() and the start of two()
    std::fs::write(
        root.join("src/a.ts"),
        "export function one() {\n  return 10;\n}\nexport function two() {\n  return 20;\n}\n",
    )
    .unwrap();
    let t = std::fs::read_to_string(root.join("src/a.ts")).unwrap();
    std::fs::write(
        root.join("src/a.ts"),
        t.replace(
            "return 10;\n}\nexport function two() {\n  return 20;",
            "return 11;\n} // one\nexport function two() { // two\n  return 21;",
        ),
    )
    .unwrap();
    std::fs::write(
        root.join("src/phiếu thu.ts"),
        "export function inPhieu() {\n  return 5;\n}\n",
    )
    .unwrap();
    let mut code = CodeService::open(&root, &home).unwrap();
    code.refresh(None).unwrap();
    let changes = changes_since(&root, "main").unwrap();
    assert!(
        changes.iter().any(|c| c.path == "src/phiếu thu.ts"),
        "{changes:?}"
    );
    let r = diff_impact(&code, "main", &changes, 2);
    let a = r.changed.iter().find(|(p, _)| p == "src/a.ts").unwrap();
    assert!(
        a.1.contains(&"one".to_string()) && a.1.contains(&"two".to_string()),
        "{:?}",
        a.1
    );
    assert!(r
        .changed
        .iter()
        .any(|(p, s)| p == "src/phiếu thu.ts" && s.contains(&"inPhieu".to_string())));
    // comments stay under GitHub's limit
    let long = format!("{MARKER}\n{}", "- x\n".repeat(30_000));
    let fit = fit_comment(long);
    assert!(fit.chars().count() <= 60_200 && fit.starts_with(MARKER) && fit.contains("(cut:"));
}

#[test]
fn a_bare_workspace_name_matches_the_folder_only() {
    let base = std::env::temp_dir().join(format!(
        "am-ws2-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    git_repo(
        &base.join("web"),
        "https://github.com/acme/web",
        &[
            (
                ".agentmem/config.json",
                r#"{ "workspace": { "repos": ["api"] } }"#,
            ),
            ("a.ts", "export const a = 1;\n"),
        ],
    );
    git_repo(
        &base.join("api"),
        "https://github.com/acme/backend",
        &[("b.go", "package b\n")],
    );
    git_repo(
        &base.join("other"),
        "https://github.com/someone/api",
        &[("c.go", "package c\n")],
    );
    let root = std::fs::canonicalize(base.join("web")).unwrap();
    let roots: Vec<String> = agent_memory::code::workspace::members(&root)
        .into_iter()
        .map(|m| m.root.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        roots,
        ["web", "api"],
        "the folder named api, not the repo whose remote ends in /api"
    );
}

fn edge_snapshot(code: &CodeService) -> Vec<String> {
    let mut st = code
        .index
        .db
        .prepare(
            "SELECT f.path, e.line, e.kind, e.target, COALESCE(tf.path, ''), COALESCE(ts.qualname, '') FROM edges e JOIN files f ON f.id = e.file_id
             LEFT JOIN files tf ON tf.id = e.target_file_id LEFT JOIN symbols ts ON ts.id = e.target_symbol_id ORDER BY 1, 2, 3, 4",
        )
        .unwrap();
    st.query_map([], |r| {
        Ok(format!(
            "{}:{} {} {} -> {} {}",
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?
        ))
    })
    .unwrap()
    .map(|r| r.unwrap())
    .collect()
}

#[test]
fn incremental_resolve_matches_a_full_one() {
    let mut files = shop();
    files.extend(polyglot());
    let (root, home) = project(&files);
    let mut code = CodeService::open(&root, &home).unwrap();
    code.refresh(None).unwrap();
    // changes without adding or removing files: a rename, a new call, a body edit, a Go and a Python file
    let edit = |p: &str, from: &str, to: &str| {
        let f = root.join(p);
        let t = std::fs::read_to_string(&f).unwrap();
        assert!(t.contains(from), "{p}: {from}");
        std::fs::write(&f, t.replace(from, to)).unwrap();
    };
    std::thread::sleep(std::time::Duration::from_millis(20));
    edit("src/shared/money.ts", "formatMoney", "formatAmount");
    edit(
        "backend/internal/receipt/total.go",
        "func Total(",
        "func Sum(",
    );
    edit(
        "worker/app/core/money.py",
        "return int(x)",
        "return round(x)",
    );
    code.refresh(None).unwrap();
    let incremental = edge_snapshot(&code);
    // the same index resolved from scratch
    code.index
        .resolve(&agent_memory::code::indexer::read_path_aliases(&root))
        .unwrap();
    let full = edge_snapshot(&code);
    let diff: Vec<_> = incremental
        .iter()
        .zip(full.iter())
        .filter(|(a, b)| a != b)
        .take(5)
        .collect();
    assert_eq!(incremental.len(), full.len());
    assert!(diff.is_empty(), "{diff:?}");
    // and the renamed function is what its callers now link to
    // callers of the old name no longer link to a symbol
    assert!(
        full.iter()
            .filter(|e| e.contains(" call formatMoney -> "))
            .all(|e| e.ends_with(" ")),
        "{full:?}"
    );
    assert!(!full.iter().any(|e| e.ends_with(" formatMoney")));
}
