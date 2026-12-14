//! Dart and Flutter: classes (widgets as `component`), mixins, enums,
//! extensions, methods, top-level functions; imports (`package:` and
//! relative), calls, widget builds as `render`, other `PascalCase(...)` as
//! `new`; `GoRoute(path: …)` screens; requests through dio/http; tests
//! (`group`, `test`, `testWidgets`, `blocTest`); events.

use super::extract::{Extraction, EMIT, LISTEN};
use super::extract_go::{first_line, Out};
use tree_sitter::{Node, Tree};

const WIDGET_BASES: &[&str] = &[
    "StatelessWidget",
    "StatefulWidget",
    "State",
    "HookWidget",
    "HookConsumerWidget",
    "ConsumerWidget",
    "ConsumerStatefulWidget",
    "ConsumerState",
    "StatefulHookWidget",
    "GetView",
    "GetWidget",
];
const TESTS: &[&str] = &[
    "group",
    "test",
    "testWidgets",
    "blocTest",
    "patrolTest",
    "testGoldens",
];
const HTTP: &[&str] = &["get", "post", "put", "patch", "delete"];

struct Dart<'a> {
    out: Out<'a>,
    tests: Vec<String>,
    /// inside a widget class: PascalCase calls are renders
    in_widget: bool,
}

fn exported(name: &str) -> bool {
    !name.starts_with('_')
}

fn is_pascal(s: &str) -> bool {
    s.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        && s.chars().any(|c| c.is_ascii_lowercase())
}

impl<'a> Dart<'a> {
    /// A string literal; substitutions become `{}` when `allow_subst`, else None.
    fn string(&self, n: Option<Node>, allow_subst: bool) -> Option<String> {
        let n = n?;
        if n.kind() != "string_literal" {
            return None;
        }
        let mut out = String::new();
        let mut stack = vec![n];
        let mut parts = Vec::new();
        while let Some(x) = stack.pop() {
            let kids = Out::named(x);
            if kids.is_empty() || x.kind() == "template_substitution" {
                parts.push(x);
            } else {
                stack.extend(kids.into_iter().rev());
            }
        }
        for p in parts {
            if p.kind() == "template_substitution" {
                if !allow_subst {
                    return None;
                }
                out.push_str("{}");
            } else if p.kind().starts_with("template_chars") || p.kind().starts_with("escape") {
                out.push_str(self.out.text(p));
            }
        }
        Some(out)
    }

    /// `/// …` lines (or a `/** */` block) right above `n`.
    fn doc(&self, n: Node) -> String {
        let Some(p) = n.prev_named_sibling() else {
            return String::new();
        };
        if !matches!(p.kind(), "documentation_comment" | "comment")
            || !self.out.text(p).starts_with("///") && !self.out.text(p).starts_with("/**")
        {
            return String::new();
        }
        self.out
            .text(p)
            .lines()
            .map(|l| {
                l.trim()
                    .trim_start_matches("///")
                    .trim_start_matches("/**")
                    .trim_start_matches('*')
                    .trim_end_matches("*/")
                    .trim()
            })
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
            .chars()
            .take(400)
            .collect()
    }

    fn type_name(&self, t: Node) -> Option<String> {
        let id = if t.kind() == "type_identifier" {
            t
        } else {
            Out::named(t)
                .into_iter()
                .find(|c| c.kind() == "type_identifier")?
        };
        Some(self.out.text(id).to_string())
    }

    /// `foo` → (foo, None); `a.b.foo` → (foo, Some("a.b")).
    fn callee(&self, f: Node) -> Option<(String, Option<String>)> {
        match f.kind() {
            "identifier" => Some((self.out.text(f).to_string(), None)),
            "member_expression" => {
                let p = f.child_by_field_name("property")?;
                let o = f
                    .child_by_field_name("object")
                    .map(|o| self.out.text(o).to_string());
                Some((self.out.text(p).to_string(), o))
            }
            _ => None,
        }
    }

    fn named_arg<'t>(&self, args: &[Node<'t>], label: &str) -> Option<Node<'t>> {
        args.iter()
            .find(|a| {
                a.kind() == "named_argument"
                    && a.named_child(0)
                        .is_some_and(|l| self.out.text(l).trim_end_matches(':').trim() == label)
            })
            .and_then(|a| a.named_child(1))
    }

    fn visit_children(&mut self, n: Node, scope: Option<usize>) {
        for c in Out::named(n) {
            self.visit(c, scope);
        }
    }

    fn visit(&mut self, node: Node, scope: Option<usize>) {
        match node.kind() {
            "import_specification" | "library_export" => {
                let uri = Out::named(node)
                    .into_iter()
                    .find(|c| c.kind() == "configurable_uri" || c.kind() == "uri")
                    .and_then(|u| {
                        let mut stack = vec![u];
                        while let Some(x) = stack.pop() {
                            if x.kind() == "string_literal" {
                                return self.string(Some(x), false);
                            }
                            stack.extend(Out::named(x));
                        }
                        None
                    });
                if let Some(uri) = uri.filter(|u| !u.starts_with("dart:")) {
                    let module = if uri.starts_with("package:") || uri.starts_with('.') {
                        uri
                    } else {
                        format!("./{uri}")
                    };
                    self.out.edge(None, "import", "*", node, Some(module));
                }
            }
            "library_import" | "import_or_export" => self.visit_children(node, scope),
            "class_declaration"
            | "mixin_declaration"
            | "enum_declaration"
            | "extension_declaration" => self.class(node, scope),
            "function_declaration" => {
                let sig = node.child_by_field_name("signature");
                let Some(name) = sig
                    .and_then(|s| s.child_by_field_name("name"))
                    .map(|n| self.out.text(n).to_string())
                else {
                    return;
                };
                let s = first_line(
                    &sig.map(|s| self.out.text(s))
                        .unwrap_or("")
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" "),
                );
                let doc = self.doc(node);
                let idx =
                    self.out
                        .symbol(None, &name, None, "function", exported(&name), node, s, doc);
                if let Some(b) = node.child_by_field_name("body") {
                    self.visit(b, Some(idx));
                }
            }
            "method_declaration" | "declaration" if scope.is_some() => {
                let sig = Out::named(node).into_iter().find(|c| {
                    matches!(
                        c.kind(),
                        "method_signature"
                            | "function_signature"
                            | "getter_signature"
                            | "setter_signature"
                    )
                });
                let name = sig.and_then(|s| {
                    let f = if s.kind() == "method_signature" {
                        s.named_child(0)?
                    } else {
                        s
                    };
                    f.child_by_field_name("name")
                        .or_else(|| Out::named(f).into_iter().find(|c| c.kind() == "identifier"))
                });
                if let (Some(sig), Some(name)) = (sig, name) {
                    let name = self.out.text(name).to_string();
                    let text = first_line(
                        &self
                            .out
                            .text(sig)
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" "),
                    );
                    let doc = self.doc(node.parent().unwrap_or(node));
                    let idx = self.out.symbol(
                        scope,
                        &name,
                        None,
                        "method",
                        exported(&name),
                        node,
                        text,
                        doc,
                    );
                    if let Some(b) = node.child_by_field_name("body") {
                        self.visit(b, Some(idx));
                    }
                } else {
                    self.visit_children(node, scope);
                }
            }
            "call_expression" => self.call(node, scope),
            "const_object_expression" | "new_expression" => {
                if let Some(t) = node
                    .child_by_field_name("type")
                    .and_then(|t| self.type_name(t))
                {
                    let kind = if self.in_widget { "render" } else { "new" };
                    self.out.edge(scope, kind, &t, node, None);
                    if matches!(t.as_str(), "Key" | "ValueKey") {
                        let k = node
                            .child_by_field_name("arguments")
                            .and_then(|a| a.named_child(0));
                        if let Some(k) = self.string(k, false) {
                            self.out.edge(scope, "testid", &k, node, None);
                        }
                    }
                }
                if let Some(a) = node.child_by_field_name("arguments") {
                    self.visit(a, scope);
                }
            }
            "static_final_declaration" | "initialized_identifier" if scope.is_none() => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = self.out.text(n).to_string();
                    let sig = first_line(self.out.text(node));
                    let doc = self.doc(node.parent().and_then(|p| p.parent()).unwrap_or(node));
                    self.out.symbol(
                        None,
                        &name,
                        None,
                        "variable",
                        exported(&name),
                        node,
                        sig,
                        doc,
                    );
                }
                self.visit_children(node, scope);
            }
            _ => self.visit_children(node, scope),
        }
    }

    fn class(&mut self, node: Node, scope: Option<usize>) {
        let Some(name) = node
            .child_by_field_name("name")
            .map(|n| self.out.text(n).to_string())
        else {
            self.visit_children(node, scope);
            return;
        };
        let mut bases: Vec<(String, Node)> = Vec::new();
        if let Some(sup) = node.child_by_field_name("superclass") {
            let mut stack = vec![sup];
            while let Some(x) = stack.pop() {
                if x.kind() == "type" {
                    if let Some(t) = self.type_name(x) {
                        bases.push((t, x));
                    }
                } else {
                    stack.extend(Out::named(x));
                }
            }
        }
        if let Some(ifs) = node.child_by_field_name("interfaces") {
            for t in Out::named(ifs) {
                if let Some(n) = self.type_name(t) {
                    bases.push((n, t));
                }
            }
        }
        let widget = bases
            .iter()
            .any(|(b, _)| WIDGET_BASES.contains(&b.as_str()));
        let kind = match node.kind() {
            "enum_declaration" => "enum",
            _ if widget => "component",
            _ => "class",
        };
        let text = self.out.text(node);
        let first = first_line(
            text.lines()
                .find(|l| !l.trim_start().starts_with('@'))
                .unwrap_or(text),
        );
        let sig = first.trim_end_matches('{').trim().to_string();
        let doc = self.doc(node);
        let idx = self
            .out
            .symbol(scope, &name, None, kind, exported(&name), node, sig, doc);
        for (b, n) in &bases {
            self.out.edge(Some(idx), "extends", b, *n, None);
        }
        let was = self.in_widget;
        self.in_widget = widget;
        if let Some(body) = node.child_by_field_name("body") {
            for m in Out::named(body) {
                for c in Out::named(m) {
                    self.visit(c, Some(idx));
                }
            }
        }
        self.in_widget = was;
    }

    fn call(&mut self, node: Node, scope: Option<usize>) {
        let args: Vec<Node> = node
            .child_by_field_name("arguments")
            .map(Out::named)
            .unwrap_or_default();
        let Some((name, obj)) = node
            .child_by_field_name("function")
            .and_then(|f| self.callee(f))
        else {
            self.visit_children(node, scope);
            return;
        };
        let first = self.string(args.first().copied(), false);
        // environment: String.fromEnvironment('API_URL'), dotenv.get('X')
        let env_call = (obj.as_deref() == Some("String")
            || obj.as_deref() == Some("bool")
            || obj.as_deref() == Some("int"))
            && name == "fromEnvironment"
            || (obj.as_deref() == Some("dotenv") && name == "get");
        if let (true, Some(v)) = (env_call, first.clone()) {
            self.out.edge(scope, "env", &v, node, None);
        }
        // keys: Key('pay') in a widget declares a test id; find.byKey(Key('pay')) selects it
        if obj.is_none() && matches!(name.as_str(), "Key" | "ValueKey") {
            if let Some(k) = self.string(args.first().copied(), false) {
                self.out.edge(scope, "testid", &k, node, None);
            }
        }
        if name == "byKey" && obj.as_deref() == Some("find") {
            let inner = args.first().and_then(|a| match a.kind() {
                "call_expression" => a
                    .child_by_field_name("arguments")
                    .and_then(|x| x.named_child(0)),
                "const_object_expression" | "new_expression" => a
                    .child_by_field_name("arguments")
                    .and_then(|x| x.named_child(0)),
                _ => None,
            });
            if let Some(k) = self.string(inner, false) {
                self.out.edge(scope, "selects", &k, node, None);
            }
        }
        // tests
        if obj.is_none() && TESTS.contains(&name.as_str()) {
            if let Some(title) = first.clone() {
                self.tests.push(title.clone());
                let qual = self.tests.join(" > ");
                let sig = first_line(self.out.text(node));
                let idx = self.out.symbol(
                    scope,
                    &title,
                    Some(qual),
                    "test",
                    false,
                    node,
                    sig,
                    String::new(),
                );
                for a in args.iter().skip(1) {
                    self.visit(*a, Some(idx));
                }
                self.tests.pop();
                return;
            }
        }
        // screens: GoRoute(path: '/receipts', builder: (c, s) => const ReceiptScreen())
        if name == "GoRoute" {
            if let Some(p) = self.string(self.named_arg(&args, "path"), true) {
                let path = if p.starts_with('/') {
                    p
                } else {
                    format!("/{p}")
                };
                let sig = first_line(self.out.text(node));
                let route = self.out.symbol(
                    None,
                    &format!("PAGE {path}"),
                    None,
                    "route",
                    false,
                    node,
                    sig,
                    String::new(),
                );
                let builder = self
                    .named_arg(&args, "builder")
                    .or_else(|| self.named_arg(&args, "pageBuilder"));
                if let Some(b) = builder {
                    let mut stack = vec![b];
                    while let Some(x) = stack.pop() {
                        let widget = match x.kind() {
                            "call_expression" => x
                                .child_by_field_name("function")
                                .and_then(|f| self.callee(f))
                                .filter(|(w, o)| o.is_none() && is_pascal(w))
                                .map(|(w, _)| w),
                            "const_object_expression" | "new_expression" => x
                                .child_by_field_name("type")
                                .and_then(|t| self.type_name(t)),
                            _ => None,
                        };
                        if let Some(w) = widget {
                            self.out.edge(Some(route), "handles", &w, x, None);
                            break;
                        }
                        stack.extend(Out::named(x).into_iter().rev());
                    }
                }
                for a in &args {
                    self.visit(*a, Some(route));
                }
                return;
            }
        }
        // requests: dio.post('/api/x/$id'), http.get(Uri.parse('$base/x'))
        if obj.is_some() && HTTP.contains(&name.as_str()) {
            let url = args.first().and_then(|a| {
                if a.kind() == "call_expression" {
                    a.child_by_field_name("arguments")
                        .and_then(|x| x.named_child(0))
                        .and_then(|s| self.string(Some(s), true))
                } else {
                    self.string(Some(*a), true)
                }
            });
            if let Some(path) = url.and_then(|u| super::api::clean_url(&u)) {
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
        let kind = if is_pascal(&name) && obj.is_none() {
            if self.in_widget {
                "render"
            } else {
                "new"
            }
        } else {
            "call"
        };
        self.out.edge(scope, kind, &name, node, None);
        if let Some(f) = node.child_by_field_name("function") {
            if let Some(o) = f.child_by_field_name("object") {
                self.visit(o, scope);
            }
        }
        for a in args {
            self.visit(a, scope);
        }
    }
}

pub fn extract_dart(tree: &Tree, src: &[u8]) -> Extraction {
    let mut d = Dart {
        out: Out {
            src,
            symbols: Vec::new(),
            edges: Vec::new(),
        },
        tests: Vec::new(),
        in_widget: false,
    };
    d.visit(tree.root_node(), None);
    d.out.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flutter_widgets_routes_requests_and_tests() {
        let src = r#"import 'package:shop/services/receipt_service.dart';
import '../models/receipt.dart';
import 'dart:async';

/// Shows receipts.
class ReceiptScreen extends StatelessWidget {
  final ReceiptService service;
  const ReceiptScreen({super.key, required this.service});

  @override
  Widget build(BuildContext context) {
    return ReceiptCard(total: formatMoney(1));
  }

  Future<void> pay(String id) async {
    await dio.post('/api/v1/receipts/$id/pay');
    final r = await http.get(Uri.parse('$baseUrl/receipts'));
    bus.fire('receipt.paid');
  }
}

class ReceiptRepo with Cache implements Repo {
  Receipt load() => Receipt();
}

String formatMoney(int v) => '$v đ';

final router = GoRouter(routes: [
  GoRoute(path: '/receipts', builder: (context, state) => const ReceiptScreen()),
]);

void main() {
  group('receipt', () {
    testWidgets('shows total', (tester) async {
      await tester.pumpWidget(ReceiptScreen(service: s));
    });
  });
}
"#;
        let mut p = tree_sitter::Parser::new();
        p.set_language(&tree_sitter_dart::LANGUAGE.into()).unwrap();
        let x = extract_dart(&p.parse(src, None).unwrap(), src.as_bytes());
        let find = |q: &str| x.symbols.iter().find(|s| s.qualname == q);
        let screen = find("ReceiptScreen").unwrap();
        assert_eq!(
            (screen.kind.as_str(), screen.doc.as_str()),
            ("component", "Shows receipts.")
        );
        assert_eq!(find("ReceiptScreen.build").unwrap().kind, "method");
        assert_eq!(find("ReceiptScreen.pay").unwrap().kind, "method");
        assert_eq!(find("ReceiptRepo").unwrap().kind, "class");
        assert_eq!(find("ReceiptRepo.load").unwrap().kind, "method");
        assert_eq!(find("formatMoney").unwrap().kind, "function");
        assert_eq!(find("PAGE /receipts").unwrap().kind, "route");
        assert_eq!(find("receipt > shows total").unwrap().kind, "test");
        let has = |k: &str, t: &str| x.edges.iter().any(|e| e.kind == k && e.target == t);
        let module = |m: &str| {
            x.edges
                .iter()
                .any(|e| e.kind == "import" && e.module.as_deref() == Some(m))
        };
        assert!(
            module("package:shop/services/receipt_service.dart")
                && module("../models/receipt.dart")
        );
        assert!(!x
            .edges
            .iter()
            .any(|e| e.module.as_deref().is_some_and(|m| m.starts_with("dart:"))));
        assert!(
            has("extends", "StatelessWidget") && has("extends", "Cache") && has("extends", "Repo")
        );
        assert!(has("render", "ReceiptCard"), "a widget built in build()");
        assert!(has("new", "Receipt"));
        assert!(has("call", "formatMoney"));
        assert!(has("request", "POST /api/v1/receipts/{}/pay") && has("request", "GET /receipts"));
        assert!(has("emit", "receipt.paid"));
        assert!(has("handles", "ReceiptScreen"));
        assert_eq!(find("router").unwrap().kind, "variable");
    }
}
