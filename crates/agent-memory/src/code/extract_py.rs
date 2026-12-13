//! Python: classes, functions, methods, top-level names; imports (absolute as
//! `py:a/b`, relative as `./a`), calls and instantiations, base classes;
//! routes of FastAPI, Flask (with router/blueprint prefixes) and Django
//! `path()`; tests (`test_*`, `Test*` classes); events.

use super::extract::{Extraction, EMIT, LISTEN};
use super::extract_go::{first_line, Out};
use std::collections::HashMap;
use tree_sitter::{Node, Tree};

const HTTP: &[&str] = &[
    "get",
    "post",
    "put",
    "patch",
    "delete",
    "options",
    "head",
    "websocket",
];
const BUILTINS: &[&str] = &[
    "print",
    "len",
    "str",
    "int",
    "float",
    "bool",
    "dict",
    "list",
    "set",
    "tuple",
    "range",
    "isinstance",
    "issubclass",
    "super",
    "getattr",
    "setattr",
    "hasattr",
    "type",
    "enumerate",
    "zip",
    "map",
    "filter",
    "sorted",
    "min",
    "max",
    "sum",
    "any",
    "all",
    "open",
    "repr",
    "iter",
    "next",
    "abs",
    "round",
    "id",
    "format",
    "vars",
];

struct Py<'a> {
    out: Out<'a>,
    /// router variable → prefix (`APIRouter(prefix="/x")`, `Blueprint(…, url_prefix="/x")`)
    prefixes: HashMap<String, String>,
}

fn exported(name: &str) -> bool {
    !name.starts_with('_')
}

/// checkout_complete → checkoutComplete
fn camel(s: &str) -> String {
    let mut out = String::new();
    let mut up = false;
    for c in s.chars() {
        if c == '_' {
            up = !out.is_empty();
        } else if up {
            out.extend(c.to_uppercase());
            up = false;
        } else {
            out.push(c);
        }
    }
    out
}

fn is_pascal(s: &str) -> bool {
    s.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        && s.chars().any(|c| c.is_ascii_lowercase())
}

impl<'a> Py<'a> {
    fn string(&self, n: Option<Node>) -> Option<String> {
        let n = n?;
        if n.kind() != "string" {
            return None;
        }
        let parts = Out::named(n);
        if parts.iter().any(|p| p.kind() == "interpolation") {
            return None;
        }
        Some(
            parts
                .iter()
                .filter(|p| p.kind() == "string_content")
                .map(|p| self.out.text(*p))
                .collect(),
        )
    }

    /// A URL with f-string parts as `{}`.
    fn url_text(&self, n: Node) -> Option<String> {
        if n.kind() != "string" {
            return None;
        }
        Some(
            Out::named(n)
                .iter()
                .map(|p| match p.kind() {
                    "string_content" => self.out.text(*p).to_string(),
                    "interpolation" => "{}".to_string(),
                    _ => String::new(),
                })
                .collect(),
        )
    }

    fn docstring(&self, def: Node) -> String {
        let Some(body) = def.child_by_field_name("body") else {
            return String::new();
        };
        let Some(first) = body
            .named_child(0)
            .filter(|s| s.kind() == "expression_statement")
        else {
            return String::new();
        };
        self.string(first.named_child(0))
            .map(|d| {
                d.lines()
                    .map(str::trim)
                    .collect::<Vec<_>>()
                    .join("\n")
                    .trim()
                    .chars()
                    .take(400)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// `foo` → (foo, None); `a.b.foo` → (foo, Some("a.b")).
    fn callee(&self, f: Node) -> Option<(String, Option<String>)> {
        match f.kind() {
            "identifier" => Some((self.out.text(f).to_string(), None)),
            "attribute" => {
                let attr = f.child_by_field_name("attribute")?;
                let obj = f
                    .child_by_field_name("object")
                    .map(|o| self.out.text(o).to_string());
                Some((self.out.text(attr).to_string(), obj))
            }
            _ => None,
        }
    }

    fn kwarg<'t>(&self, args: &[Node<'t>], key: &str) -> Option<Node<'t>> {
        args.iter()
            .find(|a| {
                a.kind() == "keyword_argument"
                    && a.child_by_field_name("name")
                        .is_some_and(|n| self.out.text(n) == key)
            })
            .and_then(|a| a.child_by_field_name("value"))
    }

    fn module_of(&self, n: Node) -> Option<String> {
        match n.kind() {
            "dotted_name" => Some(format!("py:{}", self.out.text(n).replace('.', "/"))),
            "relative_import" => {
                let parts = Out::named(n);
                let dots = parts
                    .iter()
                    .find(|p| p.kind() == "import_prefix")
                    .map(|p| self.out.text(*p).len())
                    .unwrap_or(1);
                let rest = parts
                    .iter()
                    .find(|p| p.kind() == "dotted_name")
                    .map(|p| self.out.text(*p).replace('.', "/"));
                let up = if dots <= 1 {
                    "./".to_string()
                } else {
                    "../".repeat(dots - 1)
                };
                Some(match rest {
                    Some(r) => format!("{up}{r}"),
                    None => up.trim_end_matches('/').to_string() + "/__init__",
                })
            }
            _ => None,
        }
    }

    fn visit_children(&mut self, n: Node, scope: Option<usize>, in_class: bool) {
        for c in Out::named(n) {
            self.visit(c, scope, in_class);
        }
    }

    fn visit(&mut self, node: Node, scope: Option<usize>, in_class: bool) {
        match node.kind() {
            "import_statement" => {
                for n in Out::named(node) {
                    let m = if n.kind() == "aliased_import" {
                        n.child_by_field_name("name")
                    } else {
                        Some(n)
                    };
                    if let Some(module) = m.and_then(|m| self.module_of(m)) {
                        self.out.edge(None, "import", "*", node, Some(module));
                    }
                }
            }
            "import_from_statement" => {
                let Some(module) = node
                    .child_by_field_name("module_name")
                    .and_then(|m| self.module_of(m))
                else {
                    return;
                };
                let mut c = node.walk();
                let names: Vec<Node> = node.children_by_field_name("name", &mut c).collect();
                if names.is_empty() {
                    self.out
                        .edge(None, "import", "*", node, Some(module.clone()));
                }
                for n in names {
                    let n = if n.kind() == "aliased_import" {
                        n.child_by_field_name("name").unwrap_or(n)
                    } else {
                        n
                    };
                    let name = self
                        .out
                        .text(n)
                        .rsplit('.')
                        .next()
                        .unwrap_or("")
                        .to_string();
                    self.out
                        .edge(None, "import", &name, node, Some(module.clone()));
                }
            }
            "decorated_definition" => {
                let Some(def) = node.child_by_field_name("definition") else {
                    return;
                };
                let decorators: Vec<Node> = Out::named(node)
                    .into_iter()
                    .filter(|d| d.kind() == "decorator")
                    .collect();
                let idx = self.definition(def, node, scope, in_class);
                if let (Some(idx), "function_definition") = (idx, def.kind()) {
                    for d in decorators {
                        self.route_decorator(d, def, idx);
                    }
                }
            }
            "function_definition" | "class_definition" => {
                self.definition(node, node, scope, in_class);
            }
            "expression_statement" if scope.is_none() => {
                // top-level names, and router prefixes
                if let Some(a) = node.named_child(0).filter(|a| a.kind() == "assignment") {
                    let left = a
                        .child_by_field_name("left")
                        .filter(|l| l.kind() == "identifier");
                    if let Some(l) = left {
                        let name = self.out.text(l).to_string();
                        if let Some(r) = a
                            .child_by_field_name("right")
                            .filter(|r| r.kind() == "call")
                        {
                            let args: Vec<Node> = r
                                .child_by_field_name("arguments")
                                .map(Out::named)
                                .unwrap_or_default();
                            let p = self
                                .kwarg(&args, "prefix")
                                .or_else(|| self.kwarg(&args, "url_prefix"));
                            if let Some(p) = self.string(p) {
                                self.prefixes.insert(name.clone(), p);
                            }
                        }
                        let sig = first_line(self.out.text(node));
                        let var = self.out.symbol(
                            None,
                            &name,
                            None,
                            "variable",
                            exported(&name),
                            node,
                            sig,
                            String::new(),
                        );
                        // GraphQL documents in strings: MUTATION = """mutation checkoutComplete(...) { ... }"""
                        let doc = a
                            .child_by_field_name("right")
                            .filter(|r| r.kind() == "string")
                            .and_then(|r| self.url_text(r));
                        if let Some(doc) = doc {
                            let t = doc.trim_start();
                            if ["query", "mutation", "subscription", "fragment", "{"]
                                .iter()
                                .any(|p| t.starts_with(p))
                                && t.contains("{")
                            {
                                for (_, f) in super::api::graphql_fields(t) {
                                    self.out.edge(
                                        Some(var),
                                        "request",
                                        &format!("GQL {f}"),
                                        node,
                                        None,
                                    );
                                }
                            }
                        }
                    }
                }
                self.visit_children(node, scope, in_class);
            }
            "call" => self.call(node, scope, in_class),
            // os.environ["X"]
            "subscript" => {
                let value = node.child_by_field_name("value").map(|v| self.out.text(v));
                if value == Some("os.environ") {
                    if let Some(v) = self.string(node.child_by_field_name("subscript")) {
                        self.out.edge(scope, "env", &v, node, None);
                    }
                }
                self.visit_children(node, scope, in_class);
            }
            _ => self.visit_children(node, scope, in_class),
        }
    }

    /// A class or function; `outer` is the decorated wrapper, if any.
    fn definition(
        &mut self,
        def: Node,
        outer: Node,
        scope: Option<usize>,
        in_class: bool,
    ) -> Option<usize> {
        let name = self.out.text(def.child_by_field_name("name")?).to_string();
        let doc = self.docstring(def);
        let sig = self.out.signature(def, "body");
        if def.kind() == "class_definition" {
            let kind = "class";
            let idx = self
                .out
                .symbol(scope, &name, None, kind, exported(&name), outer, sig, doc);
            if let Some(sup) = def.child_by_field_name("superclasses") {
                for b in Out::named(sup) {
                    if let Some((base, _)) = self.callee(b) {
                        if base != "object" {
                            self.out.edge(Some(idx), "extends", &base, b, None);
                        }
                    }
                }
            }
            let gql = matches!(name.as_str(), "Query" | "Mutation" | "Subscription")
                || ["Queries", "Mutations", "Subscriptions"]
                    .iter()
                    .any(|s| name.ends_with(s));
            let mut fields: Vec<(String, usize)> = Vec::new();
            if let (true, Some(body)) = (gql, def.child_by_field_name("body")) {
                // graphene: checkout_complete = CheckoutComplete.Field(); receipts = graphene.List(Receipt)
                for st in Out::named(body) {
                    let Some(a) = st.named_child(0).filter(|a| {
                        st.kind() == "expression_statement" && a.kind() == "assignment"
                    }) else {
                        continue;
                    };
                    let (Some(l), Some(r)) = (
                        a.child_by_field_name("left")
                            .filter(|l| l.kind() == "identifier"),
                        a.child_by_field_name("right"),
                    ) else {
                        continue;
                    };
                    if r.kind() != "call" {
                        continue;
                    }
                    let field = self.out.text(l).to_string();
                    let sig = first_line(self.out.text(st));
                    let route = self.out.symbol(
                        None,
                        &format!("GQL {}", camel(&field)),
                        None,
                        "route",
                        false,
                        st,
                        sig,
                        String::new(),
                    );
                    if let Some(f) = r
                        .child_by_field_name("function")
                        .filter(|f| f.kind() == "attribute")
                    {
                        let obj = f
                            .child_by_field_name("object")
                            .map(|o| self.out.text(o).to_string())
                            .unwrap_or_default();
                        if is_pascal(&obj) {
                            self.out.edge(Some(route), "handles", &obj, f, None);
                        }
                    }
                    fields.push((field, route));
                }
            }
            if let Some(body) = def.child_by_field_name("body") {
                self.visit_children(body, Some(idx), true);
            }
            if gql {
                // resolve_<field> methods, and strawberry's @strawberry.field / .mutation methods
                let methods: Vec<String> = self
                    .out
                    .symbols
                    .iter()
                    .filter(|s| s.parent == Some(idx) && s.kind == "method")
                    .map(|s| s.name.clone())
                    .collect();
                for m in methods {
                    if let Some(f) = m.strip_prefix("resolve_") {
                        if let Some((_, route)) = fields.iter().find(|(x, _)| x == f) {
                            self.out.edge(Some(*route), "handles", &m, outer, None);
                        }
                    }
                }
            }
            return Some(idx);
        }
        let test_class =
            in_class && scope.is_some_and(|p| self.out.symbols[p].name.starts_with("Test"));
        let kind = if name.starts_with("test") && (!in_class || test_class) {
            "test"
        } else if in_class {
            "method"
        } else {
            "function"
        };
        let qual = if kind == "test" {
            Some(match scope {
                Some(p) => format!("{} > {name}", self.out.symbols[p].qualname),
                None => name.clone(),
            })
        } else {
            None
        };
        let idx = self
            .out
            .symbol(scope, &name, qual, kind, exported(&name), outer, sig, doc);
        if let Some(body) = def.child_by_field_name("body") {
            self.visit_children(body, Some(idx), false);
        }
        Some(idx)
    }

    /// `@router.post("/x")`, `@app.route("/x", methods=["POST"])`.
    fn route_decorator(&mut self, d: Node, def: Node, handler: usize) {
        // strawberry: @strawberry.field / .mutation on a method of Query, Mutation, …
        let dt = self.out.text(d).trim_start_matches('@').trim();
        if [
            "strawberry.field",
            "strawberry.mutation",
            "strawberry.subscription",
        ]
        .iter()
        .any(|p| dt.starts_with(p))
        {
            let in_gql = self.out.symbols[handler].parent.is_some_and(|p| {
                let c = &self.out.symbols[p].name;
                matches!(c.as_str(), "Query" | "Mutation" | "Subscription")
                    || ["Queries", "Mutations", "Subscriptions"]
                        .iter()
                        .any(|s| c.ends_with(s))
            });
            if in_gql {
                let m = self.out.symbols[handler].name.clone();
                let sig = first_line(dt);
                let route = self.out.symbol(
                    None,
                    &format!("GQL {}", camel(&m)),
                    None,
                    "route",
                    false,
                    def,
                    sig,
                    String::new(),
                );
                self.out.edge(Some(route), "handles", &m, d, None);
            }
            return;
        }
        let Some(call) = d.named_child(0).filter(|c| c.kind() == "call") else {
            return;
        };
        let Some((name, Some(obj))) = call
            .child_by_field_name("function")
            .and_then(|f| self.callee(f))
        else {
            return;
        };
        let args: Vec<Node> = call
            .child_by_field_name("arguments")
            .map(Out::named)
            .unwrap_or_default();
        let Some(path) = self
            .string(args.first().copied())
            .or_else(|| self.string(self.kwarg(&args, "path")))
        else {
            return;
        };
        // a URL path, not `@mock.patch("pkg.mod.name")`
        if !(path.starts_with('/') || path.is_empty()) || obj.ends_with("mock") {
            return;
        }
        let methods: Vec<String> = if HTTP.contains(&name.as_str()) {
            vec![if name == "websocket" {
                "WS".into()
            } else {
                name.to_uppercase()
            }]
        } else if matches!(name.as_str(), "route" | "api_route" | "add_api_route") {
            let listed: Vec<String> = self
                .kwarg(&args, "methods")
                .map(Out::named)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|m| self.string(Some(m)))
                .map(|m| m.to_uppercase())
                .collect();
            if listed.is_empty() {
                vec!["GET".into()]
            } else {
                listed
            }
        } else {
            return;
        };
        let last = obj.rsplit('.').next().unwrap_or(&obj).to_string();
        let prefix = self.prefixes.get(&last).cloned().unwrap_or_default();
        let full = format!("{prefix}{path}").replace("//", "/");
        let fname = self.out.symbols[handler].name.clone();
        for m in methods {
            let sig = first_line(self.out.text(d));
            let route = self.out.symbol(
                None,
                &format!("{m} {full}"),
                None,
                "route",
                false,
                def,
                sig,
                String::new(),
            );
            self.out.edge(Some(route), "handles", &fname, d, None);
        }
    }

    fn call(&mut self, node: Node, scope: Option<usize>, in_class: bool) {
        let args: Vec<Node> = node
            .child_by_field_name("arguments")
            .map(Out::named)
            .unwrap_or_default();
        if let Some((name, obj)) = node
            .child_by_field_name("function")
            .and_then(|f| self.callee(f))
        {
            let first = self.string(args.first().copied());
            // environment variables: os.getenv("X"), os.environ.get("X")
            let env_call = (name == "getenv" && obj.as_deref() == Some("os"))
                || (name == "get" && obj.as_deref() == Some("os.environ"));
            if let (true, Some(v)) = (env_call, first.clone()) {
                self.out.edge(scope, "env", &v, node, None);
            }
            // Django: path("receipts/", views.create_receipt)
            if obj.is_none() && matches!(name.as_str(), "path" | "re_path" | "url") {
                if let (Some(p), Some(h)) = (first.clone(), args.get(1)) {
                    if let Some((hn, _)) = self.callee(*h) {
                        let full =
                            format!("/{}", p.trim_start_matches('^').trim_start_matches('/'));
                        let sig = first_line(self.out.text(node));
                        let route = self.out.symbol(
                            None,
                            &format!("ANY {full}"),
                            None,
                            "route",
                            false,
                            node,
                            sig,
                            String::new(),
                        );
                        self.out.edge(Some(route), "handles", &hn, *h, None);
                    }
                }
            }
            // E2E (Playwright for Python): page.goto(f"{base}/receipts"), page.get_by_test_id("pay")
            if obj.is_some() && name == "goto" {
                if let Some(path) = args
                    .first()
                    .and_then(|a| self.url_text(*a))
                    .and_then(|u| super::api::clean_url(&u))
                {
                    self.out
                        .edge(scope, "request", &format!("PAGE {path}"), node, None);
                }
            }
            if name == "get_by_test_id" {
                if let Some(id) = first.clone() {
                    self.out.edge(scope, "selects", &id, node, None);
                }
            }
            // requests: requests.post(f"{BASE}/receipts/{id}"), client.get("/api/v1/items") in tests
            if obj.is_some() && matches!(name.as_str(), "get" | "post" | "put" | "patch" | "delete")
            {
                if let Some(path) = args
                    .first()
                    .and_then(|a| self.url_text(*a))
                    .and_then(|u| super::api::clean_url(&u))
                {
                    self.out.edge(
                        scope,
                        "request",
                        &format!("{} {path}", name.to_uppercase()),
                        node,
                        None,
                    );
                }
            }
            if obj.is_some() && (EMIT.contains(&name.as_str()) || LISTEN.contains(&name.as_str())) {
                if let Some(ev) = first.clone() {
                    let kind = if EMIT.contains(&name.as_str()) {
                        "emit"
                    } else {
                        "listen"
                    };
                    self.out.edge(scope, kind, &ev, node, None);
                }
            }
            if !(obj.is_none() && BUILTINS.contains(&name.as_str())) {
                let kind = if is_pascal(&name) { "new" } else { "call" };
                self.out.edge(scope, kind, &name, node, None);
            }
        }
        if let Some(f) = node.child_by_field_name("function") {
            if f.kind() == "attribute" {
                if let Some(o) = f.child_by_field_name("object") {
                    self.visit(o, scope, in_class);
                }
            }
        }
        for a in args {
            self.visit(a, scope, in_class);
        }
    }
}

pub fn extract_py(tree: &Tree, src: &[u8]) -> Extraction {
    let mut p = Py {
        out: Out {
            src,
            symbols: Vec::new(),
            edges: Vec::new(),
        },
        prefixes: HashMap::new(),
    };
    p.visit(tree.root_node(), None, false);
    p.out.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> Extraction {
        let mut p = tree_sitter::Parser::new();
        p.set_language(&tree_sitter_python::LANGUAGE.into())
            .unwrap();
        extract_py(&p.parse(src, None).unwrap(), src.as_bytes())
    }

    #[test]
    fn python_symbols_routes_tests_and_edges() {
        let x = parse(
            r#"from .models import Receipt
from ..core import db
from app.services.receipt import create_receipt as cr
import os, app.events
router = APIRouter(prefix="/receipts")
bp = Blueprint("pay", __name__, url_prefix="/pay")

class ReceiptService(BaseService, metaclass=Meta):
    """Creates receipts.

    More text."""
    def create(self, data):
        bus.emit("receipt.created", data)
        return Receipt(**data)

    def _check(self):
        pass

@router.post("/{id}/pay")
async def pay(id: int):
    return cr(id)

@bp.route("/refund", methods=["POST", "PUT"])
@mock.patch("app.payments.charge")
@patch("app.payments.refund")
def refund():
    print("x")

urlpatterns = [path("receipts/", views.create_receipt), path("api/", include("x.urls"))]

class TestPay:
    def test_ok(self):
        assert pay(1)

def test_refund():
    refund()
"#,
        );
        let find = |q: &str| x.symbols.iter().find(|s| s.qualname == q);
        let svc = find("ReceiptService").unwrap();
        assert_eq!(
            (svc.kind.as_str(), svc.doc.as_str()),
            ("class", "Creates receipts.\n\nMore text.")
        );
        assert_eq!(find("ReceiptService.create").unwrap().kind, "method");
        assert!(!find("ReceiptService._check").unwrap().exported);
        assert_eq!(find("pay").unwrap().kind, "function");
        assert_eq!(find("pay").unwrap().signature, "async def pay(id: int)");
        for r in [
            "POST /receipts/{id}/pay",
            "POST /pay/refund",
            "PUT /pay/refund",
            "ANY /receipts/",
        ] {
            assert_eq!(find(r).map(|s| s.kind.as_str()), Some("route"), "{r}");
        }
        assert!(find("ANY /api/").is_none(), "include() is not a handler");
        assert!(
            !x.symbols.iter().any(|s| s.name.starts_with("PATCH")),
            "mock.patch is not a route"
        );
        assert_eq!(find("TestPay > test_ok").unwrap().kind, "test");
        assert_eq!(find("test_refund").unwrap().kind, "test");
        assert_eq!(find("router").unwrap().kind, "variable");
        let has = |k: &str, t: &str| x.edges.iter().any(|e| e.kind == k && e.target == t);
        let module = |t: &str, m: &str| {
            x.edges
                .iter()
                .any(|e| e.kind == "import" && e.target == t && e.module.as_deref() == Some(m))
        };
        assert!(module("Receipt", "./models"));
        assert!(module("db", "../core"));
        assert!(module("create_receipt", "py:app/services/receipt"));
        assert!(module("*", "py:app/events"));
        assert!(has("extends", "BaseService") && !has("extends", "Meta"));
        assert!(has("emit", "receipt.created"));
        assert!(has("new", "Receipt"));
        assert!(has("call", "cr") && !has("call", "print"));
        assert!(
            has("handles", "pay") && has("handles", "refund") && has("handles", "create_receipt")
        );
    }

    #[test]
    fn graphql_documents_in_strings() {
        let mut q = tree_sitter::Parser::new();
        q.set_language(&tree_sitter_python::LANGUAGE.into())
            .unwrap();
        let g = r#"MUTATION = """
mutation checkoutComplete($id: ID!) {
  checkoutComplete(id: $id) { order { id } }
}
"""
NOT_GQL = "query string"
"#;
        let y = extract_py(&q.parse(g, None).unwrap(), g.as_bytes());
        let reqs: Vec<&str> = y
            .edges
            .iter()
            .filter(|e| e.kind == "request")
            .map(|e| e.target.as_str())
            .collect();
        assert_eq!(reqs, ["GQL checkoutComplete"]);
    }
}
