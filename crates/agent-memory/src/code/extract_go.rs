//! Go: functions, methods (as `Type.Method`), structs, interfaces, types,
//! top-level consts and vars; imports (by package path), calls, composite
//! literals, embedded types; routes of net/http, gin, echo, chi, fiber and
//! gorilla/mux (with `Group` prefixes); tests (`TestX`, `t.Run`); events.

use super::extract::{Edge, Extraction, Symbol, EMIT, LISTEN};
use std::collections::HashMap;
use tree_sitter::{Node, Tree};

const ROUTE_METHODS: &[&str] = &[
    "GET",
    "POST",
    "PUT",
    "PATCH",
    "DELETE",
    "OPTIONS",
    "HEAD",
    "Any",
    "Get",
    "Post",
    "Put",
    "Patch",
    "Delete",
    "Options",
    "Head",
    "All",
    "Handle",
    "HandleFunc",
    "Methods",
];
const BUILTINS: &[&str] = &[
    "make", "len", "cap", "append", "copy", "delete", "new", "panic", "recover", "print",
    "println", "close", "min", "max", "clear", "string", "int", "int64", "float64", "byte", "rune",
    "error",
];

pub(crate) struct Out<'a> {
    pub src: &'a [u8],
    pub symbols: Vec<Symbol>,
    pub edges: Vec<Edge>,
}

impl<'a> Out<'a> {
    pub fn text(&self, n: Node) -> &'a str {
        n.utf8_text(self.src).unwrap_or("")
    }

    /// Up to the body, whitespace collapsed, one line of at most 200 characters.
    pub fn signature(&self, n: Node, body_field: &str) -> String {
        let end = n
            .child_by_field_name(body_field)
            .map(|b| b.start_byte())
            .unwrap_or(n.end_byte());
        let t = String::from_utf8_lossy(&self.src[n.start_byte()..end]);
        let one = t.split_whitespace().collect::<Vec<_>>().join(" ");
        let one = one.trim_end_matches([':', '{', ' ']).to_string();
        if one.chars().count() > 200 {
            one.chars().take(199).collect::<String>() + "…"
        } else {
            one
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn symbol(
        &mut self,
        parent: Option<usize>,
        name: &str,
        qual: Option<String>,
        kind: &str,
        exported: bool,
        n: Node,
        signature: String,
        doc: String,
    ) -> usize {
        let qualname = qual.unwrap_or_else(|| match parent {
            Some(p) => format!("{}.{}", self.symbols[p].qualname, name),
            None => name.to_string(),
        });
        self.symbols.push(Symbol {
            parent,
            name: name.to_string(),
            qualname,
            kind: kind.to_string(),
            exported,
            start: n.start_position().row + 1,
            end: n.end_position().row + 1,
            signature,
            doc,
        });
        self.symbols.len() - 1
    }

    pub fn edge(
        &mut self,
        from: Option<usize>,
        kind: &str,
        target: &str,
        n: Node,
        module: Option<String>,
    ) {
        if !target.is_empty() {
            self.edges.push(Edge {
                from,
                kind: kind.into(),
                target: target.into(),
                module,
                line: n.start_position().row + 1,
            });
        }
    }

    pub fn named(n: Node<'_>) -> Vec<Node<'_>> {
        let mut c = n.walk();
        n.named_children(&mut c).collect()
    }

    pub fn finish(self) -> Extraction {
        Extraction {
            symbols: self.symbols,
            edges: self.edges,
        }
    }
}

fn exported(name: &str) -> bool {
    name.chars().next().is_some_and(|c| c.is_uppercase())
}

struct Go<'a> {
    out: Out<'a>,
    /// variable → path prefix (`v1 := r.Group("/api/v1")`)
    groups: HashMap<String, String>,
    tests: Vec<String>,
}

impl<'a> Go<'a> {
    fn string(&self, n: Option<Node>) -> Option<String> {
        let n = n?;
        let t = self.out.text(n);
        match n.kind() {
            "interpreted_string_literal" | "raw_string_literal" if t.len() >= 2 => {
                Some(t[1..t.len() - 1].to_string())
            }
            _ => None,
        }
    }

    /// `// …` lines right above `n`.
    fn doc(&self, n: Node) -> String {
        let mut lines = Vec::new();
        let mut at = n;
        while let Some(p) = at.prev_named_sibling() {
            if p.kind() != "comment"
                || at.start_position().row.saturating_sub(p.end_position().row) > 1
            {
                break;
            }
            let t = self.out.text(p);
            lines.push(t.trim_start_matches("//").trim().to_string());
            at = p;
        }
        lines.reverse();
        lines.join("\n").chars().take(400).collect()
    }

    /// `foo` → (foo, None); `a.b.Foo` → (Foo, Some("a.b")).
    fn callee(&self, f: Node) -> Option<(String, Option<String>)> {
        match f.kind() {
            "identifier" => Some((self.out.text(f).to_string(), None)),
            "selector_expression" => {
                let field = f.child_by_field_name("field")?;
                let operand = f
                    .child_by_field_name("operand")
                    .map(|o| self.out.text(o).to_string());
                Some((self.out.text(field).to_string(), operand))
            }
            "generic_type" | "index_expression" => f.named_child(0).and_then(|x| self.callee(x)),
            _ => None,
        }
    }

    fn type_name(&self, t: Node) -> Option<String> {
        match t.kind() {
            "type_identifier" => Some(self.out.text(t).to_string()),
            "pointer_type" | "generic_type" => t.named_child(0).and_then(|x| self.type_name(x)),
            "qualified_type" => t
                .child_by_field_name("name")
                .map(|n| self.out.text(n).to_string()),
            _ => None,
        }
    }

    fn prefix_of(&self, operand: &Option<String>) -> String {
        operand
            .as_ref()
            .and_then(|o| self.groups.get(o.rsplit('.').next().unwrap_or(o)))
            .cloned()
            .unwrap_or_default()
    }

    fn visit_children(&mut self, n: Node, scope: Option<usize>) {
        for c in Out::named(n) {
            self.visit(c, scope);
        }
    }

    fn visit(&mut self, node: Node, scope: Option<usize>) {
        match node.kind() {
            "import_spec" => {
                if let Some(path) = self.string(node.child_by_field_name("path")) {
                    self.out.edge(None, "import", "*", node, Some(path));
                }
            }
            "function_declaration" => {
                let Some(name) = node
                    .child_by_field_name("name")
                    .map(|n| self.out.text(n).to_string())
                else {
                    return;
                };
                let params = node
                    .child_by_field_name("parameters")
                    .map(|p| self.out.text(p))
                    .unwrap_or("");
                let is_test = ["Test", "Benchmark", "Fuzz"]
                    .iter()
                    .any(|p| name.starts_with(p))
                    && params.contains("testing.");
                let sig = self.out.signature(node, "body");
                let doc = self.doc(node);
                let kind = if is_test { "test" } else { "function" };
                let idx = self
                    .out
                    .symbol(None, &name, None, kind, exported(&name), node, sig, doc);
                if is_test {
                    self.tests.push(name.clone());
                }
                if let Some(b) = node.child_by_field_name("body") {
                    self.visit(b, Some(idx));
                }
                if is_test {
                    self.tests.pop();
                }
            }
            "method_declaration" => {
                let Some(name) = node
                    .child_by_field_name("name")
                    .map(|n| self.out.text(n).to_string())
                else {
                    return;
                };
                let recv = node
                    .child_by_field_name("receiver")
                    .and_then(|r| Out::named(r).into_iter().next())
                    .and_then(|p| p.child_by_field_name("type"))
                    .and_then(|t| self.type_name(t))
                    .unwrap_or_default();
                let qual = if recv.is_empty() {
                    name.clone()
                } else {
                    format!("{recv}.{name}")
                };
                let sig = self.out.signature(node, "body");
                let doc = self.doc(node);
                let idx = self.out.symbol(
                    None,
                    &name,
                    Some(qual),
                    "method",
                    exported(&name),
                    node,
                    sig.clone(),
                    doc,
                );
                // gqlgen: func (r *queryResolver) Receipts(ctx) … is the GraphQL field "receipts"
                let r = recv.to_lowercase();
                if ["queryresolver", "mutationresolver", "subscriptionresolver"]
                    .iter()
                    .any(|k| r.ends_with(k))
                {
                    let route = self.out.symbol(
                        None,
                        &format!("GQL {}", lower_first(&name)),
                        None,
                        "route",
                        false,
                        node,
                        sig,
                        String::new(),
                    );
                    self.out.edge(Some(route), "handles", &name, node, None);
                }
                if let Some(b) = node.child_by_field_name("body") {
                    self.visit(b, Some(idx));
                }
            }
            "type_spec" | "type_alias" => {
                let Some(name) = node
                    .child_by_field_name("name")
                    .map(|n| self.out.text(n).to_string())
                else {
                    return;
                };
                let ty = node.child_by_field_name("type");
                let kind = match ty.map(|t| t.kind()) {
                    Some("struct_type") => "class",
                    Some("interface_type") => "interface",
                    _ => "type",
                };
                let decl = node
                    .parent()
                    .filter(|p| p.kind() == "type_declaration")
                    .unwrap_or(node);
                let doc = self.doc(decl);
                let first = self
                    .out
                    .text(node)
                    .lines()
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let sig = format!("type {}", first.trim_end_matches('{').trim());
                let idx = self
                    .out
                    .symbol(None, &name, None, kind, exported(&name), node, sig, doc);
                let Some(ty) = ty else { return };
                match ty.kind() {
                    "struct_type" => {
                        // embedded fields: `type Admin struct { User }`
                        for list in Out::named(ty) {
                            for f in Out::named(list) {
                                if f.kind() == "field_declaration"
                                    && f.child_by_field_name("name").is_none()
                                {
                                    if let Some(t) = f
                                        .child_by_field_name("type")
                                        .and_then(|t| self.type_name(t))
                                    {
                                        self.out.edge(Some(idx), "extends", &t, f, None);
                                    }
                                }
                            }
                        }
                    }
                    "interface_type" => {
                        for m in Out::named(ty) {
                            match m.kind() {
                                "method_elem" | "method_spec" => {
                                    if let Some(n) = m.child_by_field_name("name") {
                                        let mname = self.out.text(n).to_string();
                                        let sig = first_line(self.out.text(m));
                                        self.out.symbol(
                                            Some(idx),
                                            &mname,
                                            None,
                                            "method",
                                            exported(&mname),
                                            m,
                                            sig,
                                            String::new(),
                                        );
                                    }
                                }
                                "type_elem" | "constraint_elem" => {
                                    for t in Out::named(m) {
                                        if let Some(t) = self.type_name(t) {
                                            self.out.edge(Some(idx), "extends", &t, m, None);
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
            "const_spec" | "var_spec" if scope.is_none() => {
                let sig = first_line(self.out.text(node));
                let names: Vec<Node> = {
                    let mut c = node.walk();
                    node.children_by_field_name("name", &mut c).collect()
                };
                for n in names {
                    let name = self.out.text(n).to_string();
                    if name != "_" {
                        let doc = self.doc(node.parent().unwrap_or(node));
                        self.out.symbol(
                            None,
                            &name,
                            None,
                            "variable",
                            exported(&name),
                            node,
                            sig.clone(),
                            doc,
                        );
                    }
                }
                if let Some(v) = node.child_by_field_name("value") {
                    self.visit(v, scope);
                }
            }
            "short_var_declaration" | "assignment_statement" => {
                // route groups: v1 := r.Group("/api/v1")
                let left = node
                    .child_by_field_name("left")
                    .and_then(|l| l.named_child(0));
                let right = node
                    .child_by_field_name("right")
                    .and_then(|r| r.named_child(0));
                if let (Some(l), Some(r)) = (left, right) {
                    if r.kind() == "call_expression" {
                        if let Some((name, operand)) = r
                            .child_by_field_name("function")
                            .and_then(|f| self.callee(f))
                        {
                            let first = r
                                .child_by_field_name("arguments")
                                .and_then(|a| a.named_child(0));
                            if matches!(
                                name.as_str(),
                                "Group" | "PathPrefix" | "Route" | "Subrouter"
                            ) {
                                if let Some(p) = self.string(first) {
                                    let full = format!("{}{}", self.prefix_of(&operand), p);
                                    self.groups.insert(self.out.text(l).to_string(), full);
                                }
                            }
                        }
                    }
                }
                self.visit_children(node, scope);
            }
            "call_expression" => self.call(node, scope),
            "composite_literal" => {
                if let Some(t) = node
                    .child_by_field_name("type")
                    .and_then(|t| self.type_name(t))
                {
                    self.out.edge(scope, "new", &t, node, None);
                }
                if let Some(b) = node.child_by_field_name("body") {
                    self.visit(b, scope);
                }
            }
            "func_literal" => {
                if let Some(b) = node.child_by_field_name("body") {
                    self.visit(b, scope);
                }
            }
            _ => self.visit_children(node, scope),
        }
    }

    fn call(&mut self, node: Node, scope: Option<usize>) {
        let args: Vec<Node> = node
            .child_by_field_name("arguments")
            .map(Out::named)
            .unwrap_or_default();
        let Some((name, operand)) = node
            .child_by_field_name("function")
            .and_then(|f| self.callee(f))
        else {
            self.visit_children(node, scope);
            return;
        };
        let first = self.string(args.first().copied());
        // subtests: t.Run("name", func(t *testing.T) { … })
        if name == "Run" && !self.tests.is_empty() {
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
        // routes: r.GET("/x", h), http.HandleFunc("POST /x", h), mux.HandleFunc("/x", h).Methods("POST")
        // environment variables: os.Getenv("DATABASE_URL"), os.LookupEnv(…)
        if matches!(name.as_str(), "Getenv" | "LookupEnv") && operand.as_deref() == Some("os") {
            if let Some(v) = first.clone() {
                self.out.edge(scope, "env", &v, node, None);
            }
        }
        // requests: http.Get(url), http.NewRequest("POST", url, body), client.R().Post("/x")
        let url_at = |i: usize| -> Option<String> {
            let a = args.get(i)?;
            let raw = match a.kind() {
                "interpreted_string_literal" | "raw_string_literal" => self.string(Some(*a))?,
                "binary_expression" => {
                    let t = self.out.text(*a);
                    t.split('+')
                        .map(|p| {
                            let p = p.trim();
                            if p.starts_with('"') && p.ends_with('"') && p.len() >= 2 {
                                p[1..p.len() - 1].to_string()
                            } else {
                                "{}".to_string()
                            }
                        })
                        .collect()
                }
                "call_expression" if self.out.text(*a).starts_with("fmt.Sprintf") => {
                    let f = a
                        .child_by_field_name("arguments")
                        .and_then(|x| x.named_child(0));
                    self.string(f)?
                        .replace("%s", "{}")
                        .replace("%d", "{}")
                        .replace("%v", "{}")
                }
                _ => return None,
            };
            super::api::clean_url(&raw)
        };
        let request = match name.as_str() {
            "NewRequest" | "NewRequestWithContext" => {
                let (mi, ui) = if name == "NewRequest" { (0, 1) } else { (1, 2) };
                let m = args.get(mi).and_then(|a| {
                    let t = self.out.text(*a);
                    t.strip_prefix("http.Method")
                        .map(|m| m.to_uppercase())
                        .or_else(|| self.string(Some(*a)))
                });
                m.zip(url_at(ui))
            }
            // one argument: http.Get(url), resty's R().Get("/x"); http.Post(url, "application/json", body).
            // Two with a handler is a route: chi's r.Get("/x", h).
            "Get" | "Post" | "Put" | "Patch" | "Delete" | "Head" if operand.is_some() => {
                let post3 = name == "Post"
                    && args.len() == 3
                    && args
                        .get(1)
                        .is_some_and(|a| a.kind() == "interpreted_string_literal");
                if args.len() == 1 || post3 {
                    url_at(0).map(|u| (name.to_uppercase(), u))
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some((m, u)) = &request {
            self.out
                .edge(scope, "request", &format!("{m} {u}"), node, None);
        }
        if ROUTE_METHODS.contains(&name.as_str())
            && operand.is_some()
            && request.is_none()
            && args.len() >= 2
        {
            if let Some(path) = first
                .clone()
                .filter(|p| p.starts_with('/') || p.contains(" /"))
            {
                let (method, path) = match path.split_once(' ') {
                    Some((m, p)) if m.chars().all(|c| c.is_ascii_uppercase()) => {
                        (m.to_string(), p.to_string())
                    }
                    _ => (
                        match name.as_str() {
                            "Handle" | "HandleFunc" | "Any" | "All" => "ANY".to_string(),
                            n => n.to_uppercase(),
                        },
                        path,
                    ),
                };
                let full = format!("{}{}", self.prefix_of(&operand), path).replace("//", "/");
                let route_name = format!("{method} {full}");
                let sig = first_line(self.out.text(node));
                let route = self.out.symbol(
                    None,
                    &route_name,
                    None,
                    "route",
                    false,
                    node,
                    sig,
                    String::new(),
                );
                // the handler, or the handlers inside a wrapper: Wrap(deps, api.HandleX, mw...)
                let handlers: Vec<Node> = match args.last() {
                    Some(h) if matches!(h.kind(), "identifier" | "selector_expression") => vec![*h],
                    Some(h) if h.kind() == "call_expression" => h
                        .child_by_field_name("arguments")
                        .map(Out::named)
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|a| {
                            a.kind() == "selector_expression"
                                || (a.kind() == "identifier" && exported(self.out.text(*a)))
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                for h in handlers {
                    if let Some((hn, _)) = self.callee(h) {
                        self.out.edge(Some(route), "handles", &hn, h, None);
                    }
                }
                for a in args.iter().skip(1) {
                    self.visit(*a, Some(route));
                }
                return;
            }
        }
        // events: bus.Publish("receipt.created", …)
        let lower = lower_first(&name);
        if operand.is_some() && (EMIT.contains(&lower.as_str()) || LISTEN.contains(&lower.as_str()))
        {
            if let Some(ev) = first.clone() {
                let kind = if EMIT.contains(&lower.as_str()) {
                    "emit"
                } else {
                    "listen"
                };
                self.out.edge(scope, kind, &ev, node, None);
            }
        }
        if !(operand.is_none() && BUILTINS.contains(&name.as_str())) {
            self.out.edge(scope, "call", &name, node, None);
        }
        if let Some(f) = node.child_by_field_name("function") {
            if f.kind() == "selector_expression" {
                if let Some(o) = f.child_by_field_name("operand") {
                    self.visit(o, scope);
                }
            }
        }
        for a in args {
            self.visit(a, scope);
        }
    }
}

fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_lowercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

pub(crate) fn first_line(t: &str) -> String {
    let one = t.lines().next().unwrap_or("").trim();
    if one.chars().count() > 120 {
        one.chars().take(119).collect::<String>() + "…"
    } else {
        one.to_string()
    }
}

pub fn extract_go(tree: &Tree, src: &[u8]) -> Extraction {
    let mut g = Go {
        out: Out {
            src,
            symbols: Vec::new(),
            edges: Vec::new(),
        },
        groups: HashMap::new(),
        tests: Vec::new(),
    };
    g.visit(tree.root_node(), None);
    // methods belong to their type when it is declared earlier in the same file
    // (a parent must come before its members)
    let types: HashMap<String, usize> = g
        .out
        .symbols
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            s.parent.is_none() && matches!(s.kind.as_str(), "class" | "type" | "interface")
        })
        .map(|(i, s)| (s.name.clone(), i))
        .collect();
    for (i, s) in g.out.symbols.iter_mut().enumerate() {
        if s.kind == "method" && s.parent.is_none() {
            if let Some((t, _)) = s.qualname.split_once('.') {
                s.parent = types.get(t).copied().filter(|&p| p < i);
            }
        }
    }
    g.out.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> Extraction {
        let mut p = tree_sitter::Parser::new();
        p.set_language(&tree_sitter_go::LANGUAGE.into()).unwrap();
        extract_go(&p.parse(src, None).unwrap(), src.as_bytes())
    }

    #[test]
    fn go_symbols_routes_tests_and_edges() {
        let x = parse(
            r#"package receipt

import (
	"fmt"
	rc "github.com/acme/api/internal/receipt"
)

// Service creates receipts.
type Service struct {
	Base
	repo Repo
}
type Repo interface{ Save(r Receipt) error }

// Create makes one.
func (s *Service) Create(in Input) (*Receipt, error) {
	s.bus.Publish("receipt.created", in)
	fmt.Println(len(in.Items))
	return rc.New(in), nil
}

func Register(r *gin.Engine, h *Handler) {
	v1 := r.Group("/api/v1")
	admin := v1.Group("/admin")
	v1.POST("/receipts", h.Create)
	admin.DELETE("/receipts/:id", h.Delete)
	http.HandleFunc("POST /hooks", hook)
	m.HandleFunc("/health", health)
	s.mux.HandleFunc("PUT /api/v1/bookmarks/{id}", ToHTTPHandler(deps, api_v1.HandleUpdateBookmark, mw...))
}

const MaxItems = 3
var errNotFound = errors.New("not found")

func TestCreate(t *testing.T) {
	t.Run("rejects empty", func(t *testing.T) { _ = Receipt{} })
}
"#,
        );
        let find = |q: &str| x.symbols.iter().find(|s| s.qualname == q);
        let svc = find("Service").unwrap();
        assert_eq!(
            (svc.kind.as_str(), svc.exported, svc.doc.as_str()),
            ("class", true, "Service creates receipts.")
        );
        assert_eq!(find("Repo").unwrap().kind, "interface");
        assert_eq!(find("Repo.Save").unwrap().kind, "method");
        let create = find("Service.Create").unwrap();
        assert_eq!(create.kind, "method");
        assert_eq!(create.doc, "Create makes one.");
        assert_eq!(
            create.signature,
            "func (s *Service) Create(in Input) (*Receipt, error)"
        );
        assert_eq!(x.symbols[create.parent.unwrap()].qualname, "Service");
        assert_eq!(find("MaxItems").unwrap().kind, "variable");
        assert!(!find("errNotFound").unwrap().exported);
        for r in [
            "POST /api/v1/receipts",
            "DELETE /api/v1/admin/receipts/:id",
            "POST /hooks",
            "ANY /health",
        ] {
            assert_eq!(find(r).map(|s| s.kind.as_str()), Some("route"), "{r}");
        }
        assert_eq!(find("TestCreate").unwrap().kind, "test");
        assert_eq!(find("TestCreate > rejects empty").unwrap().kind, "test");
        let has = |k: &str, t: &str| x.edges.iter().any(|e| e.kind == k && e.target == t);
        assert!(x.edges.iter().any(|e| e.kind == "import"
            && e.module.as_deref() == Some("github.com/acme/api/internal/receipt")));
        assert!(has("extends", "Base"));
        assert!(has("emit", "receipt.created"));
        assert!(has("call", "New") && has("call", "Println"));
        assert!(!has("call", "len"));
        assert!(has("handles", "Create") && has("handles", "hook"));
        assert!(has("handles", "HandleUpdateBookmark") && !has("handles", "deps"));
        assert!(has("new", "Receipt"));
    }
}
