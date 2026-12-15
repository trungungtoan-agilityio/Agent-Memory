//! Swift, PHP, C# and Ruby (plan v5): types, methods (`Type.method`), functions,
//! calls, `new`; routes of Laravel, ASP.NET (controllers and minimal APIs) and
//! Rails; requests (URLSession/Alamofire, Laravel Http/Guzzle, HttpClient,
//! Faraday/HTTParty); tests (XCTest/Swift Testing, PHPUnit, xUnit/NUnit/MSTest,
//! RSpec/Minitest); SwiftUI views as components.

use super::extract::{Extraction, EMIT, LISTEN};
use super::extract_go::{first_line, Out};
use tree_sitter::{Node, Tree};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum More {
    Swift,
    Php,
    CSharp,
    Ruby,
}

fn is_pascal(s: &str) -> bool {
    s.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        && s.chars().any(|c| c.is_ascii_lowercase())
}

fn join_path(prefix: &str, path: &str) -> String {
    let p = format!(
        "{}/{}",
        prefix.trim_end_matches('/'),
        path.trim_start_matches('/')
    );
    let p = if p.starts_with('/') {
        p
    } else {
        format!("/{p}")
    };
    if p.len() > 1 {
        p.trim_end_matches('/').to_string()
    } else {
        p
    }
}

const VERBS: &[&str] = &["get", "post", "put", "patch", "delete"];

struct W<'a> {
    out: Out<'a>,
    lang: More,
    in_view: bool,
    test_class: bool,
    /// class-level route prefix (ASP.NET [Route])
    prefix: String,
    class_name: String,
    tests: Vec<String>,
    /// ASP.NET route groups: `var api = app.MapGroup("api/catalog")`
    groups: std::collections::HashMap<String, String>,
}

impl<'a> W<'a> {
    fn text(&self, n: Node) -> &'a str {
        self.out.text(n)
    }

    /// A string node's text; interpolations become `{}` (None when `plain` and there are any).
    fn string(&self, n: Option<Node>, plain: bool) -> Option<String> {
        let n = n?;
        let k = n.kind();
        if !(k.contains("string") || k == "line_string_literal")
            || k.contains("content")
            || k == "string_fragment"
        {
            return None;
        }
        let mut out = String::new();
        let mut stack = vec![n];
        let mut leaves = Vec::new();
        while let Some(x) = stack.pop() {
            let kids = Out::named(x);
            let interp = x.kind().contains("interpolat");
            if interp || kids.is_empty() {
                leaves.push(x);
            } else {
                stack.extend(kids.into_iter().rev());
            }
        }
        for l in leaves {
            let k = l.kind();
            if k.contains("interpolat") {
                if plain {
                    return None;
                }
                out.push_str("{}");
            } else if k.contains("content")
                || k.contains("text")
                || k == "string_fragment"
                || k == "escape_sequence"
            {
                out.push_str(self.text(l));
            }
        }
        Some(out)
    }

    fn first_string(&self, n: Option<Node>, plain: bool) -> Option<String> {
        let mut stack = vec![n?];
        while let Some(x) = stack.pop() {
            if let Some(s) = self.string(Some(x), plain) {
                return Some(s);
            }
            stack.extend(Out::named(x).into_iter().rev());
        }
        None
    }

    fn doc(&self, n: Node) -> String {
        let mut lines = Vec::new();
        let mut at = n;
        while let Some(p) = at.prev_named_sibling() {
            if !p.kind().contains("comment")
                || at.start_position().row.saturating_sub(p.end_position().row) > 1
            {
                break;
            }
            let t = self.text(p);
            if !(t.starts_with("///") || t.starts_with("/**") || t.starts_with('#')) {
                break;
            }
            lines.push(t);
            at = p;
        }
        lines.reverse();
        let raw = lines.join("\n");
        let cleaned: Vec<String> = raw
            .lines()
            .map(|l| {
                l.trim()
                    .trim_start_matches("///")
                    .trim_start_matches("/**")
                    .trim_end_matches("*/")
                    .trim_start_matches('*')
                    .trim_start_matches('#')
                    .replace("<summary>", "")
                    .replace("</summary>", "")
                    .trim()
                    .to_string()
            })
            .filter(|l| !l.is_empty() && !l.starts_with('@'))
            .collect();
        cleaned.join("\n").chars().take(400).collect()
    }

    fn visit_children(&mut self, n: Node, scope: Option<usize>) {
        for c in Out::named(n) {
            self.visit(c, scope);
        }
    }

    fn type_kind(&self, node: Node) -> Option<&'static str> {
        let mut c = node.walk();
        let kw: Vec<String> = node
            .children(&mut c)
            .filter(|x| !x.is_named())
            .map(|x| self.text(x).to_string())
            .collect();
        Some(match node.kind() {
            "protocol_declaration" | "interface_declaration" => "interface",
            "enum_declaration" => "enum",
            "trait_declaration" | "module" => "class",
            "class_declaration" if kw.iter().any(|k| k == "enum") => "enum",
            "class_declaration" if kw.iter().any(|k| k == "extension") => return None,
            _ => "class",
        })
    }

    fn visit(&mut self, node: Node, scope: Option<usize>) {
        match (self.lang, node.kind()) {
            // ---- imports
            (More::Php, "namespace_use_clause") => {
                let path = self
                    .text(node)
                    .split(" as ")
                    .next()
                    .unwrap_or("")
                    .trim()
                    .trim_start_matches('\\')
                    .to_string();
                let target = path.rsplit('\\').next().unwrap_or("*").to_string();
                self.out.edge(
                    None,
                    "import",
                    &target,
                    node,
                    Some(format!("php:{}", path.replace('\\', "/"))),
                );
            }
            (More::CSharp, "using_directive") => {
                let path = Out::named(node)
                    .last()
                    .map(|n| self.text(*n).to_string())
                    .unwrap_or_default();
                self.out.edge(
                    None,
                    "import",
                    "*",
                    node,
                    Some(format!("cs:{}", path.replace('.', "/"))),
                );
            }
            (More::Swift, "import_declaration") => {
                let m = Out::named(node)
                    .first()
                    .map(|n| self.text(*n).to_string())
                    .unwrap_or_default();
                self.out
                    .edge(None, "import", "*", node, Some(format!("swift:{m}")));
            }
            // ---- types
            (More::Swift, "class_declaration" | "protocol_declaration")
            | (
                More::Php,
                "class_declaration"
                | "interface_declaration"
                | "trait_declaration"
                | "enum_declaration",
            )
            | (
                More::CSharp,
                "class_declaration"
                | "interface_declaration"
                | "struct_declaration"
                | "record_declaration"
                | "enum_declaration",
            )
            | (More::Ruby, "class" | "module") => self.type_decl(node, scope),
            // ---- functions
            (More::Swift, "function_declaration" | "init_declaration")
            | (More::Php, "method_declaration" | "function_definition")
            | (
                More::CSharp,
                "method_declaration" | "constructor_declaration" | "local_function_statement",
            )
            | (More::Ruby, "method" | "singleton_method") => self.function(node, scope),
            // SwiftUI: `var body: some View { … }` builds the view
            (More::Swift, "property_declaration") => self.visit_children(node, scope),
            // ---- calls
            (More::Swift, "call_expression") => self.swift_call(node, scope),
            (
                More::Php,
                "member_call_expression"
                | "function_call_expression"
                | "scoped_call_expression"
                | "nullsafe_member_call_expression",
            ) => self.php_call(node, scope),
            (More::CSharp, "invocation_expression") => self.cs_call(node, scope),
            (More::CSharp, "variable_declarator") => {
                // a route group: `var api = app.MapGroup("api/catalog")` (prefix of its parent group too)
                let name = node
                    .child_by_field_name("name")
                    .or_else(|| node.named_child(0))
                    .map(|n| self.text(n).to_string());
                let mut stack = vec![node];
                let mut found = None;
                while let Some(x) = stack.pop() {
                    if x.kind() == "invocation_expression" {
                        if let Some(f) = x
                            .child_by_field_name("function")
                            .filter(|f| f.kind() == "member_access_expression")
                        {
                            if f.child_by_field_name("name")
                                .is_some_and(|n| self.text(n) == "MapGroup")
                            {
                                let parent = f
                                    .child_by_field_name("expression")
                                    .map(|e| self.text(e).to_string())
                                    .unwrap_or_default();
                                let path = self
                                    .first_string(x.child_by_field_name("arguments"), true)
                                    .unwrap_or_default();
                                let base = self.groups.get(&parent).cloned().unwrap_or_default();
                                found = Some(join_path(&base, &path));
                                break;
                            }
                        }
                    }
                    stack.extend(Out::named(x));
                }
                if let (Some(n), Some(p)) = (name, found) {
                    self.groups.insert(n, p);
                }
                self.visit_children(node, scope);
            }
            (More::Ruby, "call") => self.ruby_call(node, scope),
            (More::Php, "object_creation_expression")
            | (More::CSharp, "object_creation_expression") => {
                let t = node.child_by_field_name("type").or_else(|| {
                    Out::named(node)
                        .into_iter()
                        .find(|c| matches!(c.kind(), "name" | "qualified_name" | "identifier"))
                });
                if let Some(t) = t {
                    let name = self
                        .text(t)
                        .split('<')
                        .next()
                        .unwrap_or("")
                        .rsplit(['\\', '.'])
                        .next()
                        .unwrap_or("")
                        .to_string();
                    self.out.edge(scope, "new", &name, node, None);
                }
                self.visit_children(node, scope);
            }
            _ => self.visit_children(node, scope),
        }
    }

    fn type_decl(&mut self, node: Node, scope: Option<usize>) {
        let name = node
            .child_by_field_name("name")
            .or_else(|| {
                Out::named(node).into_iter().find(|c| {
                    matches!(
                        c.kind(),
                        "type_identifier" | "identifier" | "constant" | "name" | "user_type"
                    )
                })
            })
            .map(|n| self.text(n).to_string())
            .unwrap_or_default();
        let mut bases: Vec<(String, Node)> = Vec::new();
        let base_kinds = [
            "inheritance_specifier",
            "base_clause",
            "class_interface_clause",
            "base_list",
            "superclass",
        ];
        let mut stack: Vec<Node> = Out::named(node)
            .into_iter()
            .filter(|c| base_kinds.contains(&c.kind()))
            .collect();
        while let Some(x) = stack.pop() {
            match x.kind() {
                "type_identifier" | "name" | "identifier" | "constant" | "qualified_name"
                | "generic_name" => {
                    let b = self
                        .text(x)
                        .split('<')
                        .next()
                        .unwrap_or("")
                        .rsplit(['\\', '.', ':'])
                        .next()
                        .unwrap_or("")
                        .to_string();
                    bases.push((b, x));
                }
                "argument_list" | "type_argument_list" => {}
                _ => stack.extend(Out::named(x)),
            }
        }
        let attrs = self.attributes(node);
        let Some(kind) = self.type_kind(node) else {
            // a Swift extension: its methods belong to the extended type
            let saved = std::mem::replace(&mut self.class_name, name.clone());
            if let Some(b) = node.child_by_field_name("body") {
                self.visit_children(b, scope);
            }
            self.class_name = saved;
            return;
        };
        let view = self.lang == More::Swift && bases.iter().any(|(b, _)| b == "View");
        let kind = if view { "component" } else { kind };
        let test_class = name.ends_with("Test")
            || name.ends_with("Tests")
            || bases
                .iter()
                .any(|(b, _)| matches!(b.as_str(), "XCTestCase" | "TestCase"));
        let exported = !self.text(node).trim_start().starts_with("private")
            && !self.text(node).trim_start().starts_with("fileprivate");
        let sig = first_line(
            self.text(node)
                .lines()
                .find(|l| {
                    let t = l.trim_start();
                    !t.starts_with('@') && !t.starts_with('[')
                })
                .unwrap_or(""),
        );
        let doc = self.doc(node);
        let idx = self
            .out
            .symbol(scope, &name, None, kind, exported, node, sig, doc);
        for (b, n) in &bases {
            self.out.edge(Some(idx), "extends", b, *n, None);
        }
        let prefix = attrs
            .iter()
            .find(|(a, _)| a == "Route" || a == "RoutePrefix")
            .and_then(|(_, p)| p.clone())
            .map(|p| {
                p.replace(
                    "[controller]",
                    &name.trim_end_matches("Controller").to_lowercase(),
                )
            })
            .unwrap_or_default();
        let saved = (
            std::mem::replace(&mut self.in_view, view),
            std::mem::replace(&mut self.test_class, test_class),
            std::mem::replace(&mut self.prefix, prefix),
            std::mem::replace(&mut self.class_name, name.clone()),
        );
        let body = node.child_by_field_name("body").or_else(|| {
            Out::named(node).into_iter().find(|c| {
                matches!(
                    c.kind(),
                    "class_body"
                        | "declaration_list"
                        | "body_statement"
                        | "protocol_body"
                        | "enum_class_body"
                )
            })
        });
        if let Some(b) = body {
            self.visit_children(b, Some(idx));
        }
        self.in_view = saved.0;
        self.test_class = saved.1;
        self.prefix = saved.2;
        self.class_name = saved.3;
    }

    /// C# `[Attr("x")]`, PHP `#[Attr]`, Swift `@Attr`: (name, first string).
    fn attributes(&self, n: Node) -> Vec<(String, Option<String>)> {
        let mut out = Vec::new();
        for c in Out::named(n) {
            match c.kind() {
                "attribute_list" | "attribute_group" | "modifiers" | "attribute" => {
                    let mut stack = vec![c];
                    while let Some(x) = stack.pop() {
                        if x.kind() == "attribute" {
                            let name = x
                                .child_by_field_name("name")
                                .or_else(|| {
                                    Out::named(x).into_iter().find(|k| {
                                        matches!(
                                            k.kind(),
                                            "identifier" | "name" | "user_type" | "qualified_name"
                                        )
                                    })
                                })
                                .map(|k| {
                                    self.text(k)
                                        .trim_start_matches('@')
                                        .rsplit(['.', '\\'])
                                        .next()
                                        .unwrap_or("")
                                        .to_string()
                                })
                                .unwrap_or_default();
                            out.push((name, self.first_string(Some(x), true)));
                        } else {
                            stack.extend(Out::named(x));
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }

    fn function(&mut self, node: Node, scope: Option<usize>) {
        let name = node
            .child_by_field_name("name")
            .or_else(|| {
                Out::named(node)
                    .into_iter()
                    .find(|c| matches!(c.kind(), "simple_identifier" | "identifier" | "name"))
            })
            .map(|n| self.text(n).to_string())
            .unwrap_or_else(|| {
                if node.kind() == "init_declaration" {
                    "init".into()
                } else {
                    String::new()
                }
            });
        if name.is_empty() {
            self.visit_children(node, scope);
            return;
        }
        let attrs = self.attributes(node);
        let in_type = scope.is_some_and(|p| {
            matches!(
                self.out.symbols[p].kind.as_str(),
                "class" | "interface" | "enum" | "component"
            )
        });
        let doc = self.doc(node);
        let t = self.text(node);
        let test_attr = attrs.iter().any(|(a, _)| {
            matches!(
                a.as_str(),
                "Fact" | "Theory" | "Test" | "TestMethod" | "TestCase"
            )
        }) || doc.contains("@test")
            || (self.lang == More::Swift && t.trim_start().starts_with("@Test"));
        let is_test = test_attr
            || (self.test_class && (name.starts_with("test") || name.starts_with("test_")));
        let kind = if is_test {
            "test"
        } else if in_type || !self.class_name.is_empty() && scope.is_none() {
            "method"
        } else {
            "function"
        };
        let qual = if scope.is_none() && !self.class_name.is_empty() && kind != "function" {
            Some(format!("{}.{name}", self.class_name))
        } else {
            None
        };
        let exported = !t.trim_start().starts_with("private")
            && !t.trim_start().starts_with("fileprivate")
            && !name.starts_with('_');
        let body = node.child_by_field_name("body").or_else(|| {
            Out::named(node).into_iter().find(|c| {
                matches!(
                    c.kind(),
                    "function_body" | "block" | "compound_statement" | "body_statement"
                )
            })
        });
        let sig = {
            let end = body.map(|b| b.start_byte()).unwrap_or(node.end_byte());
            let s = String::from_utf8_lossy(&self.out.src[node.start_byte()..end]).to_string();
            let s: String = s
                .lines()
                .filter(|l| {
                    let x = l.trim_start();
                    !x.starts_with('[') && !x.starts_with("#[") && !x.starts_with('@')
                })
                .collect::<Vec<_>>()
                .join(" ");
            first_line(&s.split_whitespace().collect::<Vec<_>>().join(" "))
        };
        let idx = self
            .out
            .symbol(scope, &name, qual, kind, exported, node, sig, doc);
        // ASP.NET: [HttpGet("x")] on an action, under the controller's [Route]
        for (a, arg) in &attrs {
            let verb = match a.as_str() {
                "HttpGet" => "GET",
                "HttpPost" => "POST",
                "HttpPut" => "PUT",
                "HttpPatch" => "PATCH",
                "HttpDelete" => "DELETE",
                _ => continue,
            };
            let full = join_path(&self.prefix, &arg.clone().unwrap_or_default());
            let sig = first_line(self.text(node).lines().next().unwrap_or(""));
            let route = self.out.symbol(
                None,
                &format!("{verb} {full}"),
                None,
                "route",
                false,
                node,
                sig,
                String::new(),
            );
            self.out.edge(Some(route), "handles", &name, node, None);
        }
        if let Some(b) = body {
            self.visit(b, Some(idx));
        }
    }

    fn render_or_new(&mut self, scope: Option<usize>, name: &str, node: Node) {
        let kind = if self.in_view { "render" } else { "new" };
        self.out.edge(scope, kind, name, node, None);
    }

    fn call_common(
        &mut self,
        scope: Option<usize>,
        name: &str,
        object: Option<&str>,
        first: Option<String>,
        node: Node,
    ) {
        if object.is_some() && (EMIT.contains(&name) || LISTEN.contains(&name)) {
            if let Some(ev) = first {
                let kind = if EMIT.contains(&name) {
                    "emit"
                } else {
                    "listen"
                };
                self.out.edge(scope, kind, &ev, node, None);
            }
        }
        self.out.edge(scope, "call", name, node, None);
    }

    fn request(&mut self, scope: Option<usize>, verb: &str, url: Option<String>, node: Node) {
        if let Some(p) = url.and_then(|u| super::api::clean_url(&u)) {
            self.out
                .edge(scope, "request", &format!("{verb} {p}"), node, None);
        }
    }

    fn swift_call(&mut self, node: Node, scope: Option<usize>) {
        let kids = Out::named(node);
        let Some(f) = kids.first().copied() else {
            return;
        };
        let suffix = kids.iter().find(|k| k.kind() == "call_suffix").copied();
        let (name, object) = match f.kind() {
            "simple_identifier" => (self.text(f).to_string(), None),
            "navigation_expression" => {
                let s = f
                    .child_by_field_name("suffix")
                    .and_then(|s| s.child_by_field_name("suffix"))
                    .map(|s| self.text(s).to_string())
                    .unwrap_or_default();
                let o = f
                    .child_by_field_name("target")
                    .map(|t| self.text(t).to_string());
                (s, o)
            }
            _ => (String::new(), None),
        };
        // tests of Swift Testing / Quick
        let first = self.first_string(suffix, false);
        if name == "URL" || (object.as_deref() == Some("AF") && name == "request") {
            let verb = suffix
                .map(|s| self.text(s))
                .and_then(|t| {
                    ["get", "post", "put", "patch", "delete"]
                        .iter()
                        .find(|v| t.contains(&format!(".{v}")))
                        .map(|v| v.to_uppercase())
                })
                .unwrap_or_else(|| {
                    if name == "URL" {
                        "ANY".into()
                    } else {
                        "GET".into()
                    }
                });
            self.request(scope, &verb, first.clone(), node);
        }
        if !name.is_empty() {
            if object.is_none() && is_pascal(&name) {
                self.render_or_new(scope, &name, node);
            } else {
                self.call_common(scope, &name, object.as_deref(), first, node);
            }
        }
        self.visit_children(node, scope);
    }

    fn php_call(&mut self, node: Node, scope: Option<usize>) {
        let name = node
            .child_by_field_name("name")
            .or_else(|| node.child_by_field_name("function"))
            .map(|n| self.text(n).rsplit('\\').next().unwrap_or("").to_string())
            .unwrap_or_default();
        let object = node
            .child_by_field_name("object")
            .or_else(|| node.child_by_field_name("scope"))
            .map(|o| self.text(o).to_string());
        let args: Vec<Node> = node
            .child_by_field_name("arguments")
            .map(Out::named)
            .unwrap_or_default();
        let first = args.first().and_then(|a| self.first_string(Some(*a), true));
        // Laravel: Route::post('/x', [Controller::class, 'method']) or 'Controller@method'
        if object.as_deref() == Some("Route") {
            let verbs: &[&str] = &["get", "post", "put", "patch", "delete", "any", "options"];
            if let (true, Some(path)) = (verbs.contains(&name.as_str()), first.clone()) {
                let full = join_path("", &path);
                let sig = first_line(self.text(node));
                let route = self.out.symbol(
                    None,
                    &format!(
                        "{} {full}",
                        if name == "any" {
                            "ANY".into()
                        } else {
                            name.to_uppercase()
                        }
                    ),
                    None,
                    "route",
                    false,
                    node,
                    sig,
                    String::new(),
                );
                let h = args
                    .get(1)
                    .map(|a| self.text(*a).to_string())
                    .unwrap_or_default();
                let method = if let Some((_, m)) = h.split_once('@') {
                    m.trim_matches(['\'', '"']).to_string()
                } else {
                    let strs: Vec<String> = args
                        .get(1)
                        .map(|a| {
                            let mut v = Vec::new();
                            let mut st = vec![*a];
                            while let Some(x) = st.pop() {
                                if let Some(s) = self.string(Some(x), true) {
                                    v.push(s);
                                } else {
                                    st.extend(Out::named(x));
                                }
                            }
                            v
                        })
                        .unwrap_or_default();
                    strs.last().cloned().unwrap_or_else(|| "__invoke".into())
                };
                self.out.edge(Some(route), "handles", &method, node, None);
                return;
            }
            if name == "resource" || name == "apiResource" {
                if let Some(p) = first.clone() {
                    let base = join_path("", &p);
                    for (verb, path, action) in [
                        ("GET", base.clone(), "index"),
                        ("POST", base.clone(), "store"),
                        ("GET", format!("{base}/{{id}}"), "show"),
                        ("PUT", format!("{base}/{{id}}"), "update"),
                        ("DELETE", format!("{base}/{{id}}"), "destroy"),
                    ] {
                        let route = self.out.symbol(
                            None,
                            &format!("{verb} {path}"),
                            None,
                            "route",
                            false,
                            node,
                            first_line(self.text(node)),
                            String::new(),
                        );
                        self.out.edge(Some(route), "handles", action, node, None);
                    }
                    return;
                }
            }
        }
        // Laravel Http::post(url) / Guzzle $client->get(url)
        if VERBS.contains(&name.as_str()) && object.is_some() {
            self.request(scope, &name.to_uppercase(), first.clone(), node);
        }
        if !name.is_empty() {
            self.call_common(scope, &name, object.as_deref(), first, node);
        }
        self.visit_children(node, scope);
    }

    fn cs_call(&mut self, node: Node, scope: Option<usize>) {
        let f = node.child_by_field_name("function");
        let (name, object) = match f.map(|f| f.kind()) {
            Some("member_access_expression") => {
                let f = f.unwrap();
                (
                    f.child_by_field_name("name")
                        .map(|n| self.text(n).to_string())
                        .unwrap_or_default(),
                    f.child_by_field_name("expression")
                        .map(|e| self.text(e).to_string()),
                )
            }
            Some(_) => (
                self.text(f.unwrap())
                    .split('<')
                    .next()
                    .unwrap_or("")
                    .to_string(),
                None,
            ),
            None => (String::new(), None),
        };
        let args: Vec<Node> = node
            .child_by_field_name("arguments")
            .map(Out::named)
            .unwrap_or_default();
        let first = args
            .first()
            .and_then(|a| self.first_string(Some(*a), true))
            .or_else(|| {
                args.first()
                    .and_then(|a| self.first_string(Some(*a), false))
            });
        // minimal APIs: app.MapGet("/x", handler)
        let verb = match name.as_str() {
            "MapGet" => Some("GET"),
            "MapPost" => Some("POST"),
            "MapPut" => Some("PUT"),
            "MapPatch" => Some("PATCH"),
            "MapDelete" => Some("DELETE"),
            _ => None,
        };
        if let (Some(v), Some(p)) = (verb, first.clone()) {
            let base = object
                .as_ref()
                .and_then(|o| self.groups.get(o))
                .cloned()
                .unwrap_or_default();
            let full = join_path(&base, &p);
            let sig = first_line(self.text(node));
            let route = self.out.symbol(
                None,
                &format!("{v} {full}"),
                None,
                "route",
                false,
                node,
                sig,
                String::new(),
            );
            if let Some(h) = args.get(1).filter(|a| {
                a.named_child(0)
                    .is_some_and(|x| matches!(x.kind(), "identifier" | "member_access_expression"))
            }) {
                let hn = self.text(*h).rsplit('.').next().unwrap_or("").to_string();
                self.out.edge(Some(route), "handles", &hn, node, None);
            }
            for a in args.iter().skip(1) {
                self.visit(*a, Some(route));
            }
            return;
        }
        // HttpClient: GetAsync, PostAsJsonAsync, GetFromJsonAsync …
        let lower = name.to_lowercase();
        if let Some(v) = VERBS
            .iter()
            .find(|v| lower.starts_with(*v) && lower.ends_with("async"))
        {
            self.request(scope, &v.to_uppercase(), first.clone(), node);
        }
        if !name.is_empty() {
            self.call_common(scope, &name, object.as_deref(), first, node);
        }
        self.visit_children(node, scope);
    }

    fn ruby_call(&mut self, node: Node, scope: Option<usize>) {
        let name = node
            .child_by_field_name("method")
            .map(|n| self.text(n).to_string())
            .unwrap_or_default();
        let receiver = node.child_by_field_name("receiver");
        let object = receiver.map(|r| self.text(r).to_string());
        let args = node.child_by_field_name("arguments");
        let arg_nodes: Vec<Node> = args.map(Out::named).unwrap_or_default();
        let first = arg_nodes.first().and_then(|a| self.string(Some(*a), true));
        let block = node.child_by_field_name("block");
        // require 'x' / require_relative 'x'
        if object.is_none() && (name == "require" || name == "require_relative") {
            if let Some(m) = first.clone() {
                let module = if name == "require_relative" {
                    format!("./{}", m.trim_start_matches("./"))
                } else {
                    format!("rb:{m}")
                };
                self.out.edge(None, "import", "*", node, Some(module));
            }
            return;
        }
        // RSpec / Minitest: describe/context/it/test "…" do … end
        if matches!(
            name.as_str(),
            "describe" | "context" | "it" | "specify" | "test" | "feature" | "scenario"
        ) && block.is_some()
        {
            let title = first
                .clone()
                .or_else(|| arg_nodes.first().map(|a| self.text(*a).to_string()));
            if let Some(t) = title {
                self.tests.push(t.clone());
                let qual = self.tests.join(" > ");
                let idx = self.out.symbol(
                    scope,
                    &t,
                    Some(qual),
                    "test",
                    false,
                    node,
                    first_line(self.text(node)),
                    String::new(),
                );
                if let Some(b) = block {
                    self.visit(b, Some(idx));
                }
                self.tests.pop();
                return;
            }
        }
        // Rails routes: post "/x", to: "receipts#pay"; resources :invoices
        if object.is_none() && (VERBS.contains(&name.as_str()) || name == "match") {
            if let Some(path) = first.clone() {
                let to = arg_nodes
                    .iter()
                    .find(|a| {
                        a.kind() == "pair"
                            && a.child_by_field_name("key").is_some_and(|k| {
                                self.text(k).trim_end_matches(':').trim_start_matches(':') == "to"
                            })
                    })
                    .and_then(|p| self.string(p.child_by_field_name("value"), true));
                let looks_like_route = to.is_some() || path.starts_with('/');
                if looks_like_route {
                    let verb = if name == "match" {
                        "ANY".to_string()
                    } else {
                        name.to_uppercase()
                    };
                    let route = self.out.symbol(
                        None,
                        &format!("{verb} {}", join_path("", &path)),
                        None,
                        "route",
                        false,
                        node,
                        first_line(self.text(node)),
                        String::new(),
                    );
                    if let Some(action) = to
                        .as_ref()
                        .and_then(|t| t.split_once('#'))
                        .map(|(_, a)| a.to_string())
                    {
                        self.out.edge(Some(route), "handles", &action, node, None);
                    }
                    return;
                }
            }
        }
        if object.is_none() && (name == "resources" || name == "resource") {
            if let Some(sym) = arg_nodes
                .first()
                .map(|a| self.text(*a).trim_start_matches(':').to_string())
            {
                let base = format!("/{sym}");
                for (verb, path, action) in [
                    ("GET", base.clone(), "index"),
                    ("POST", base.clone(), "create"),
                    ("GET", format!("{base}/:id"), "show"),
                    ("PATCH", format!("{base}/:id"), "update"),
                    ("DELETE", format!("{base}/:id"), "destroy"),
                ] {
                    let route = self.out.symbol(
                        None,
                        &format!("{verb} {path}"),
                        None,
                        "route",
                        false,
                        node,
                        first_line(self.text(node)),
                        String::new(),
                    );
                    self.out.edge(Some(route), "handles", action, node, None);
                }
            }
            if let Some(b) = block {
                self.visit(b, scope);
            }
            return;
        }
        // Faraday/HTTParty/RestClient: client.get("/x")
        if VERBS.contains(&name.as_str()) && object.is_some() {
            self.request(scope, &name.to_uppercase(), first.clone(), node);
        }
        if name == "new" {
            if let Some(o) = object
                .as_deref()
                .filter(|o| is_pascal(o.rsplit("::").next().unwrap_or(o)))
            {
                self.out
                    .edge(scope, "new", o.rsplit("::").next().unwrap_or(o), node, None);
            }
        } else if !name.is_empty() {
            self.call_common(scope, &name, object.as_deref(), first, node);
        }
        self.visit_children(node, scope);
    }
}

pub fn extract_more(lang: More, tree: &Tree, src: &[u8]) -> Extraction {
    let mut w = W {
        out: Out {
            src,
            symbols: Vec::new(),
            edges: Vec::new(),
        },
        lang,
        in_view: false,
        test_class: false,
        prefix: String::new(),
        class_name: String::new(),
        tests: Vec::new(),
        groups: std::collections::HashMap::new(),
    };
    w.visit(tree.root_node(), None);
    w.out.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(lang: More, src: &str) -> Extraction {
        let l: tree_sitter::Language = match lang {
            More::Swift => tree_sitter_swift::LANGUAGE.into(),
            More::Php => tree_sitter_php::LANGUAGE_PHP.into(),
            More::CSharp => tree_sitter_c_sharp::LANGUAGE.into(),
            More::Ruby => tree_sitter_ruby::LANGUAGE.into(),
        };
        let mut p = tree_sitter::Parser::new();
        p.set_language(&l).unwrap();
        extract_more(lang, &p.parse(src, None).unwrap(), src.as_bytes())
    }

    fn kinds(x: &Extraction) -> Vec<String> {
        x.symbols
            .iter()
            .map(|s| format!("{} {}", s.kind, s.qualname))
            .collect()
    }

    fn has(x: &Extraction, k: &str, t: &str) -> bool {
        x.edges.iter().any(|e| e.kind == k && e.target == t)
    }

    #[test]
    fn swift() {
        let x = parse(
            More::Swift,
            r#"import Foundation
/// Shows receipts.
struct ReceiptView: View {
  var body: some View { MoneyText(value: 1) }
}
final class ReceiptService: Service {
  func pay(id: String) async throws -> Receipt {
    let url = URL(string: "\(baseURL)/api/v1/receipts/\(id)/pay")!
    return try await client.send(Receipt.self)
  }
}
extension ReceiptService { func refund() { bus.emit("receipt.refunded") } }
final class ReceiptTests: XCTestCase { func testPays() { _ = ReceiptService() } }
"#,
        );
        let k = kinds(&x);
        for want in [
            "component ReceiptView",
            "class ReceiptService",
            "method ReceiptService.pay",
            "method ReceiptService.refund",
            "test ReceiptTests.testPays",
        ] {
            assert!(k.contains(&want.to_string()), "{want}: {k:?}");
        }
        assert_eq!(
            x.symbols
                .iter()
                .find(|s| s.name == "ReceiptView")
                .unwrap()
                .doc,
            "Shows receipts."
        );
        assert!(
            has(&x, "render", "MoneyText")
                && has(&x, "extends", "Service")
                && has(&x, "call", "send")
                && has(&x, "new", "ReceiptService")
        );
        assert!(
            has(&x, "request", "ANY /api/v1/receipts/{}/pay")
                && has(&x, "emit", "receipt.refunded")
        );
    }

    #[test]
    fn php_laravel() {
        let x = parse(
            More::Php,
            r#"<?php
namespace App\Http\Controllers;
use App\Models\Receipt;
/** Receipts. */
class ReceiptController extends Controller {
  public function pay(int $id) { Http::post('https://pay.acme.vn/v1/charges'); return $this->service->pay($id); }
}
Route::post('/receipts/{id}/pay', [ReceiptController::class, 'pay']);
Route::get('/health', 'HealthController@show');
Route::resource('invoices', InvoiceController::class);
class ReceiptTest extends TestCase { public function test_pays() { new Receipt(); } }
"#,
        );
        let k = kinds(&x);
        for want in [
            "class ReceiptController",
            "method ReceiptController.pay",
            "route POST /receipts/{id}/pay",
            "route GET /health",
            "route DELETE /invoices/{id}",
            "test ReceiptTest.test_pays",
        ] {
            assert!(k.contains(&want.to_string()), "{want}: {k:?}");
        }
        assert!(
            has(&x, "handles", "pay")
                && has(&x, "handles", "show")
                && has(&x, "handles", "destroy")
        );
        assert!(
            has(&x, "extends", "Controller")
                && has(&x, "new", "Receipt")
                && has(&x, "request", "POST /v1/charges")
        );
        assert!(x
            .edges
            .iter()
            .any(|e| e.kind == "import" && e.module.as_deref() == Some("php:App/Models/Receipt")));
    }

    #[test]
    fn csharp_aspnet() {
        let x = parse(
            More::CSharp,
            r#"using Acme.Money;
namespace Acme.Receipts;
/// <summary>Receipts.</summary>
[ApiController]
[Route("api/[controller]")]
public class ReceiptsController : ControllerBase {
  [HttpPost("{id}/pay")]
  public async Task<IActionResult> Pay(int id) { await _http.GetAsync("/api/v1/rates"); _service.Pay(id); return Ok(new Receipt()); }
}
app.MapGet("/health", Health.Check);
var api = app.MapGroup("api/catalog");
var v1 = api.MapGroup("v1");
v1.MapPost("/items", CreateItem);
public class ReceiptTests { [Fact] public void Pays() { } }
"#,
        );
        let k = kinds(&x);
        for want in [
            "class ReceiptsController",
            "method ReceiptsController.Pay",
            "route POST /api/receipts/{id}/pay",
            "route GET /health",
            "route POST /api/catalog/v1/items",
            "test ReceiptTests.Pays",
        ] {
            assert!(k.contains(&want.to_string()), "{want}: {k:?}");
        }
        assert_eq!(
            x.symbols
                .iter()
                .find(|s| s.name == "ReceiptsController")
                .unwrap()
                .doc,
            "Receipts."
        );
        assert!(
            has(&x, "handles", "Pay")
                && has(&x, "handles", "Check")
                && has(&x, "extends", "ControllerBase")
        );
        assert!(
            has(&x, "new", "Receipt")
                && has(&x, "call", "Pay")
                && has(&x, "request", "GET /api/v1/rates")
        );
    }

    #[test]
    fn ruby_rails_rspec() {
        let x = parse(
            More::Ruby,
            r#"require "money"
require_relative "../lib/totals"
# Receipts.
class ReceiptsController < ApplicationController
  def pay
    ReceiptService.new.pay(params[:id])
    Faraday.new.post("/api/v1/charges")
  end
end
Rails.application.routes.draw do
  post "/receipts/:id/pay", to: "receipts#pay"
  resources :invoices
end
RSpec.describe ReceiptService do
  it "pays once" do
    expect(subject.pay(1)).to be_truthy
  end
end
"#,
        );
        let k = kinds(&x);
        for want in [
            "class ReceiptsController",
            "method ReceiptsController.pay",
            "route POST /receipts/:id/pay",
            "route GET /invoices/:id",
            "test ReceiptService > pays once",
        ] {
            assert!(k.contains(&want.to_string()), "{want}: {k:?}");
        }
        assert!(
            has(&x, "handles", "pay")
                && has(&x, "handles", "show")
                && has(&x, "extends", "ApplicationController")
        );
        assert!(
            has(&x, "new", "ReceiptService")
                && has(&x, "call", "pay")
                && has(&x, "request", "POST /api/v1/charges")
        );
        assert!(x
            .edges
            .iter()
            .any(|e| e.kind == "import" && e.module.as_deref() == Some("rb:money")));
        assert!(x
            .edges
            .iter()
            .any(|e| e.kind == "import" && e.module.as_deref() == Some("./../lib/totals")));
    }
}
