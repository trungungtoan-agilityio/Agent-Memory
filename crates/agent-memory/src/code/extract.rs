//! One parsed file → symbols (what it defines) and edges (what it uses).
//! A port of `src/code/extract.ts`; the node kinds are shared by the
//! TypeScript, TSX and JavaScript grammars.

use serde::{Deserialize, Serialize};
use tree_sitter::{Node, Tree};

/// Bump when the output changes: indexes and cached parses are rebuilt.
pub const EXTRACT_VERSION: u32 = 1017;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Symbol {
    pub parent: Option<usize>,
    pub name: String,
    pub qualname: String,
    pub kind: String,
    pub exported: bool,
    pub start: usize,
    pub end: usize,
    pub signature: String,
    pub doc: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Edge {
    pub from: Option<usize>,
    pub kind: String,
    pub target: String,
    pub module: Option<String>,
    pub line: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Extraction {
    pub symbols: Vec<Symbol>,
    pub edges: Vec<Edge>,
}

pub(crate) const EMIT: &[&str] = &[
    "emit",
    "emitAsync",
    "publish",
    "dispatch",
    "trigger",
    "broadcast",
    "fire",
];
pub(crate) const LISTEN: &[&str] = &[
    "on",
    "once",
    "addListener",
    "subscribe",
    "addEventListener",
    "listen",
    "handle",
];
const HTTP: &[&str] = &[
    "get", "post", "put", "patch", "delete", "options", "head", "all",
];
const TEST_FNS: &[&str] = &["describe", "it", "test", "suite", "context"];
const NEST_ROUTE: &[&str] = &[
    "Get", "Post", "Put", "Patch", "Delete", "Options", "Head", "All",
];
const NEST_LISTEN: &[&str] = &[
    "OnEvent",
    "EventPattern",
    "MessagePattern",
    "Subscribe",
    "Process",
];

fn is_router(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "app" | "router" | "server" | "api" | "fastify" | "route" | "routes" | "r"
    )
}

fn is_pascal(s: &str) -> bool {
    let mut c = s.chars();
    matches!(c.next(), Some(f) if f.is_ascii_uppercase()) && c.all(|ch| ch.is_ascii_alphanumeric())
}

fn is_fn_kind(kind: &str) -> bool {
    matches!(kind, "arrow_function" | "function_expression" | "function")
}

fn is_identifier(s: &str) -> bool {
    let mut c = s.chars();
    matches!(c.next(), Some(f) if f.is_ascii_alphabetic() || f == '_' || f == '$')
        && c.all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '$')
}

fn first_line(text: &str, max: usize) -> String {
    let one = text.split('\n').next().unwrap_or("").trim();
    if one.chars().count() > max {
        let cut: String = one.chars().take(max - 1).collect();
        format!("{cut}…")
    } else {
        one.to_string()
    }
}

struct Walker<'a> {
    src: &'a [u8],
    symbols: Vec<Symbol>,
    edges: Vec<Edge>,
    test_titles: Vec<String>,
    class_prefix: Option<String>,
}

impl<'a> Walker<'a> {
    fn text(&self, n: Node) -> &'a str {
        n.utf8_text(self.src).unwrap_or("")
    }

    fn string_value(&self, n: Option<Node>) -> Option<String> {
        let n = n?;
        let t = self.text(n);
        match n.kind() {
            "string" if t.len() >= 2 => Some(t[1..t.len() - 1].to_string()),
            "template_string" if t.len() >= 2 && !t.contains("${") => {
                Some(t[1..t.len() - 1].to_string())
            }
            _ => None,
        }
    }

    fn signature_of(&self, n: Node) -> String {
        let text = match n.child_by_field_name("body") {
            Some(body) => &self.src[n.start_byte()..body.start_byte()],
            None => &self.src[n.start_byte()..n.end_byte()],
        };
        let text = String::from_utf8_lossy(text);
        first_line(&text.split_whitespace().collect::<Vec<_>>().join(" "), 200)
    }

    fn doc_of(&self, n: Node) -> String {
        let target = match n.parent() {
            Some(p) if p.kind() == "export_statement" => p,
            _ => n,
        };
        let Some(prev) = target.prev_named_sibling() else {
            return String::new();
        };
        if prev.kind() != "comment"
            || target
                .start_position()
                .row
                .saturating_sub(prev.end_position().row)
                > 1
        {
            return String::new();
        }
        let raw = self.text(prev);
        let raw = raw
            .strip_prefix("/**")
            .or_else(|| raw.strip_prefix("/*"))
            .unwrap_or(raw);
        let raw = raw.strip_suffix("*/").unwrap_or(raw);
        let cleaned: Vec<String> = raw
            .lines()
            .map(|l| {
                let t = l.trim_start();
                let t = t
                    .strip_prefix('*')
                    .or_else(|| t.strip_prefix("//"))
                    .unwrap_or(t);
                t.strip_prefix(' ').unwrap_or(t).to_string()
            })
            .collect();
        cleaned.join("\n").trim().chars().take(400).collect()
    }

    fn contains_jsx(n: Node) -> bool {
        let mut cursor = n.walk();
        let mut stack = vec![n];
        while let Some(x) = stack.pop() {
            if matches!(
                x.kind(),
                "jsx_element" | "jsx_self_closing_element" | "jsx_fragment"
            ) {
                return true;
            }
            for c in x.named_children(&mut cursor) {
                stack.push(c);
            }
        }
        false
    }

    /// `foo()` → (foo, None); `a.b.foo()` → (foo, Some("a.b")).
    fn callee(&self, f: Node) -> Option<(String, Option<String>)> {
        match f.kind() {
            // `await api<T>(x)`: the grammar puts the await inside the callee (plan v5)
            "await_expression" | "non_null_expression" | "parenthesized_expression" => {
                f.named_child(0).and_then(|x| self.callee(x))
            }
            "identifier" => Some((self.text(f).to_string(), None)),
            "member_expression" => {
                let prop = f.child_by_field_name("property")?;
                let obj = f
                    .child_by_field_name("object")
                    .map(|o| self.text(o).to_string());
                Some((self.text(prop).to_string(), obj))
            }
            _ => None,
        }
    }

    fn pairs<'t>(obj: Node<'t>) -> Vec<Node<'t>> {
        let mut c = obj.walk();
        obj.named_children(&mut c).collect()
    }

    fn key_text(&self, pair: Node) -> Option<String> {
        let k = pair
            .child_by_field_name("key")
            .or_else(|| pair.child_by_field_name("name"))?;
        Some(self.text(k).trim_matches(['"', '\'', '`']).to_string())
    }

    /// API contracts: tRPC routers and client calls, OpenAPI `createRoute`,
    /// GraphQL documents. True when the call was fully handled here.
    fn contracts(
        &mut self,
        node: Node,
        name: &str,
        object: &Option<String>,
        args: &[Node],
        scope: Option<usize>,
    ) -> bool {
        // const invoiceRouter = createTRPCRouter({ paymentStatus: protectedProcedure.query(…), items: itemsRouter })
        if matches!(
            name,
            "createTRPCRouter" | "router" | "createRouter" | "mergeRouters"
        ) && object.as_deref().is_none_or(|o| o == "t")
        {
            let var = node
                .parent()
                .filter(|p| p.kind() == "variable_declarator")
                .and_then(|p| p.child_by_field_name("name"))
                .map(|n| self.text(n).to_string());
            if let (Some(var), Some(obj)) = (var, args.first().filter(|a| a.kind() == "object")) {
                for pair in Self::pairs(*obj) {
                    let (Some(key), Some(value)) =
                        (self.key_text(pair), pair.child_by_field_name("value"))
                    else {
                        self.visit(pair, scope);
                        continue;
                    };
                    let vt = self.text(value);
                    if value.kind() == "identifier" {
                        self.add_edge(None, "mount", vt, pair, Some(format!("{var}.{key}")));
                    } else if [".query(", ".mutation(", ".subscription("]
                        .iter()
                        .any(|m| vt.contains(m))
                    {
                        let sig = first_line(vt, 120);
                        let route = self.add_symbol(
                            None,
                            &format!("RPC {var}.{key}"),
                            None,
                            "route",
                            false,
                            pair,
                            pair,
                            sig,
                            String::new(),
                        );
                        self.visit(value, Some(route));
                    } else {
                        self.visit(value, scope);
                    }
                }
                // the factory itself is called here too
                self.add_edge(scope, "call", name, node, None);
                return true;
            }
        }
        // OpenAPI (Hono, zod-openapi): createRoute({ method: "get", path: "/invoices/{id}" })
        if name == "createRoute" {
            if let Some(obj) = args.first().filter(|a| a.kind() == "object") {
                let mut method = None;
                let mut path = None;
                for p in Self::pairs(*obj) {
                    match self.key_text(p).as_deref() {
                        Some("method") => {
                            method = self.string_value(p.child_by_field_name("value"))
                        }
                        Some("path") => path = self.string_value(p.child_by_field_name("value")),
                        _ => {}
                    }
                }
                if let (Some(m), Some(p)) = (method, path) {
                    let sig = first_line(self.text(node), 120);
                    self.add_symbol(
                        None,
                        &format!("{} {p}", m.to_uppercase()),
                        None,
                        "route",
                        false,
                        node,
                        node,
                        sig,
                        String::new(),
                    );
                }
            }
            return false;
        }
        // GraphQL documents: gql`query { receipts { id } }`, graphql(`…`)
        if matches!(name, "gql" | "graphql") && object.is_none() {
            // gql`…` keeps the template as `arguments`; graphql("…") has it as the first argument
            let tagged = node
                .child_by_field_name("arguments")
                .filter(|a| a.kind() == "template_string");
            if let Some(doc) = tagged
                .or_else(|| args.first().copied())
                .filter(|a| matches!(a.kind(), "template_string" | "string"))
            {
                for (_, field) in super::api::graphql_fields(self.text(doc)) {
                    self.add_edge(scope, "request", &format!("GQL {field}"), node, None);
                }
            }
            return true;
        }
        // tRPC clients: trpc.invoice.paymentStatus.queryOptions(), api.post.create.useMutation()
        const TRPC_CALLS: &[&str] = &[
            "useQuery",
            "useSuspenseQuery",
            "useInfiniteQuery",
            "useSuspenseInfiniteQuery",
            "useMutation",
            "useSubscription",
            "query",
            "mutate",
            "queryOptions",
            "mutationOptions",
            "infiniteQueryOptions",
            "subscriptionOptions",
            "queryKey",
            "queryFilter",
            "prefetch",
            "fetch",
            "invalidate",
            "setData",
            "getData",
        ];
        if TRPC_CALLS.contains(&name) {
            if let Some(o) = object {
                let segs: Vec<&str> = o.split('.').collect();
                if segs.len() >= 3
                    && matches!(
                        segs[0],
                        "trpc" | "api" | "client" | "caller" | "utils" | "trpcClient"
                    )
                    && segs.iter().all(|s| is_identifier(s))
                {
                    self.add_edge(
                        scope,
                        "request",
                        &format!("RPC {}", segs[1..].join(".")),
                        node,
                        None,
                    );
                }
            }
        }
        false
    }

    /// Apollo-style resolvers: { Query: { receipts: … }, Mutation: { payReceipt(…) { … } } }.
    fn graphql_resolvers(&mut self, pair: Node) -> bool {
        let Some(key) = self.key_text(pair) else {
            return false;
        };
        if !matches!(key.as_str(), "Query" | "Mutation" | "Subscription") {
            return false;
        }
        let Some(value) = pair
            .child_by_field_name("value")
            .filter(|v| v.kind() == "object")
        else {
            return false;
        };
        for p in Self::pairs(value) {
            let Some(field) = self.key_text(p) else {
                continue;
            };
            let sig = first_line(self.text(p), 120);
            let route = self.add_symbol(
                None,
                &format!("GQL {field}"),
                None,
                "route",
                false,
                p,
                p,
                sig,
                String::new(),
            );
            let body = p.child_by_field_name("value").unwrap_or(p);
            if body.kind() == "identifier" || body.kind() == "member_expression" {
                let h = self.text(body).rsplit('.').next().unwrap_or("").to_string();
                self.add_edge(Some(route), "handles", &h, body, None);
            } else {
                self.visit(body, Some(route));
            }
        }
        true
    }

    /// A URL argument with substitutions as `{}`: "…", `…${x}…`, "a" + x.
    fn url_text(&self, n: Node) -> Option<String> {
        match n.kind() {
            "string" => self.string_value(Some(n)),
            "template_string" => {
                let mut out = String::new();
                let mut c = n.walk();
                for part in n.children(&mut c) {
                    match part.kind() {
                        "string_fragment" => out.push_str(self.text(part)),
                        "template_substitution" => out.push_str("{}"),
                        _ => {}
                    }
                }
                Some(out)
            }
            "binary_expression" => {
                let l = n.child_by_field_name("left")?;
                let r = n.child_by_field_name("right")?;
                let side = |x: Node| self.url_text(x).unwrap_or_else(|| "{}".into());
                Some(side(l) + &side(r))
            }
            _ => None,
        }
    }

    /// `METHOD /path` of an HTTP request made here, if this call is one.
    fn request(&self, name: &str, object: &Option<String>, args: &[Node]) -> Option<String> {
        let url = args.first().and_then(|a| self.url_text(*a))?;
        let path = super::api::clean_url(&url)?;
        let global = object
            .as_deref()
            .is_none_or(|o| matches!(o, "window" | "globalThis" | "self"));
        let method = if global
            && matches!(name, "fetch" | "$fetch" | "ofetch" | "useFetch" | "useSWR")
        {
            let mut m = "GET".to_string();
            if let Some(opts) = args.get(1).filter(|o| o.kind() == "object") {
                let mut c = opts.walk();
                for p in opts.named_children(&mut c) {
                    if p.kind() == "pair"
                        && p.child_by_field_name("key")
                            .is_some_and(|k| self.text(k).trim_matches(['"', '\'']) == "method")
                    {
                        if let Some(v) = self.string_value(p.child_by_field_name("value")) {
                            m = v.to_uppercase();
                        }
                    }
                }
            }
            m
        } else if object.is_some() && matches!(name, "get" | "post" | "put" | "patch" | "delete") {
            name.to_uppercase()
        } else if (name == "goto" && object.is_some())
            || (name == "visit" && object.as_deref() == Some("cy"))
        {
            // E2E navigation: page.goto("/receipts"), cy.visit("/receipts")
            "PAGE".to_string()
        } else if matches!(name, "push" | "replace" | "navigate" | "prefetch")
            && object
                .as_deref()
                .is_some_and(|o| o == "router" || o.ends_with(".router") || o == "navigation")
        {
            // app navigation: router.push("/receipts")
            "PAGE".to_string()
        } else {
            return None;
        };
        Some(format!("{method} {path}"))
    }

    /// `data-testid="pay"` (and data-test, data-cy, testID, nativeID) declares a test id;
    /// `<Link href="/receipts">` navigates to a page.
    fn jsx_attribute(&mut self, node: Node, scope: Option<usize>) {
        let mut c = node.walk();
        let parts: Vec<Node> = node.named_children(&mut c).collect();
        let (Some(name), Some(value)) = (parts.first(), parts.get(1)) else {
            return;
        };
        let Some(v) = self.string_value(Some(*value)) else {
            return;
        };
        match self.text(*name) {
            "data-testid" | "data-test" | "data-cy" | "data-test-id" | "testID" | "nativeID" => {
                self.add_edge(scope, "testid", &v, node, None)
            }
            "href" | "to" if v.starts_with('/') => {
                if let Some(p) = super::api::clean_url(&v) {
                    self.add_edge(scope, "request", &format!("PAGE {p}"), node, None)
                }
            }
            _ => {}
        }
    }

    /// The test id a test selects: getByTestId("pay"), cy.get('[data-cy="pay"]'), by.id("pay").
    fn selected_testid(
        &self,
        name: &str,
        object: &Option<String>,
        first: &Option<String>,
    ) -> Option<String> {
        let first = first.as_ref()?;
        if name.contains("ByTestId")
            || name.contains("ByTestID")
            || (name == "id" && object.as_deref() == Some("by"))
        {
            return Some(first.clone());
        }
        if matches!(
            name,
            "get" | "find" | "locator" | "$" | "$$" | "querySelector" | "querySelectorAll"
        ) {
            for attr in ["data-testid", "data-test", "data-cy", "data-test-id"] {
                if let Some(rest) = first.split(&format!("[{attr}=")).nth(1) {
                    let v: String = rest
                        .trim_start_matches(['"', '\''])
                        .chars()
                        .take_while(|c| !matches!(c, '"' | '\'' | ']'))
                        .collect();
                    if !v.is_empty() {
                        return Some(v);
                    }
                }
            }
        }
        None
    }

    fn decorator_call(&self, d: Node) -> Option<(String, Option<String>)> {
        let expr = d.named_child(0)?;
        if expr.kind() == "call_expression" {
            let name = expr
                .child_by_field_name("function")
                .map(|f| self.text(f).to_string())
                .unwrap_or_default();
            let arg = self.string_value(
                expr.child_by_field_name("arguments")
                    .and_then(|a| a.named_child(0)),
            );
            Some((name, arg))
        } else {
            Some((self.text(expr).to_string(), None))
        }
    }

    fn decorators_before(n: Node) -> Vec<Node> {
        let mut out = Vec::new();
        let mut cursor = n.walk();
        out.extend(n.children(&mut cursor).filter(|c| c.kind() == "decorator"));
        let mut prev = n.prev_named_sibling();
        while let Some(p) = prev {
            if p.kind() != "decorator" {
                break;
            }
            out.push(p);
            prev = p.prev_named_sibling();
        }
        if let Some(parent) = n.parent().filter(|p| p.kind() == "export_statement") {
            let mut c2 = parent.walk();
            out.extend(parent.children(&mut c2).filter(|c| c.kind() == "decorator"));
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn add_symbol(
        &mut self,
        parent: Option<usize>,
        name: &str,
        qualname: Option<String>,
        kind: &str,
        exported: bool,
        n: Node,
        end: Node,
        signature: String,
        doc: String,
    ) -> usize {
        let qual = qualname.unwrap_or_else(|| match parent {
            Some(p) => format!("{}.{}", self.symbols[p].qualname, name),
            None => name.to_string(),
        });
        self.symbols.push(Symbol {
            parent,
            name: name.to_string(),
            qualname: qual,
            kind: kind.to_string(),
            exported,
            start: n.start_position().row + 1,
            end: end.end_position().row + 1,
            signature,
            doc,
        });
        self.symbols.len() - 1
    }

    fn add_edge(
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

    fn visit_children(&mut self, n: Node, scope: Option<usize>) {
        let mut cursor = n.walk();
        let children: Vec<Node> = n.named_children(&mut cursor).collect();
        for c in children {
            self.visit(c, scope);
        }
    }

    fn visit(&mut self, node: Node, scope: Option<usize>) {
        if node.kind() == "pair" && self.graphql_resolvers(node) {
            return;
        }
        // environment variables: process.env.DATABASE_URL, import.meta.env.VITE_API, process.env["X"]
        if matches!(node.kind(), "member_expression" | "subscript_expression") {
            if let Some(obj) = node.child_by_field_name("object") {
                if matches!(
                    self.text(obj),
                    "process.env" | "import.meta.env" | "Bun.env"
                ) {
                    let name = node
                        .child_by_field_name("property")
                        .map(|p| self.text(p).to_string())
                        .or_else(|| self.string_value(node.child_by_field_name("index")));
                    if let Some(n) = name {
                        self.add_edge(scope, "env", &n, node, None);
                    }
                }
            }
        }
        if node.kind() == "jsx_attribute" {
            self.jsx_attribute(node, scope);
        }
        let mut next = scope;
        let exported = node
            .parent()
            .is_some_and(|p| p.kind() == "export_statement");
        match node.kind() {
            "import_statement" => {
                let Some(source) = self.string_value(node.child_by_field_name("source")) else {
                    return;
                };
                let mut cursor = node.walk();
                let clause = node
                    .children(&mut cursor)
                    .find(|c| c.kind() == "import_clause");
                match clause {
                    None => self.add_edge(None, "import", "*", node, Some(source)),
                    Some(clause) => {
                        let mut c2 = clause.walk();
                        let parts: Vec<Node> = clause.named_children(&mut c2).collect();
                        for c in parts {
                            match c.kind() {
                                "identifier" => self.add_edge(
                                    None,
                                    "import",
                                    "default",
                                    node,
                                    Some(source.clone()),
                                ),
                                "namespace_import" => {
                                    self.add_edge(None, "import", "*", node, Some(source.clone()))
                                }
                                "named_imports" => {
                                    let mut c3 = c.walk();
                                    let specs: Vec<Node> = c.named_children(&mut c3).collect();
                                    for spec in specs {
                                        if let Some(name) = spec.child_by_field_name("name") {
                                            let name = self.text(name).to_string();
                                            self.add_edge(
                                                None,
                                                "import",
                                                &name,
                                                node,
                                                Some(source.clone()),
                                            );
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                return;
            }
            "export_statement" => {
                if let Some(source) = self.string_value(node.child_by_field_name("source")) {
                    self.add_edge(None, "import", "*", node, Some(source)); // re-export
                    return;
                }
            }
            "function_declaration" | "generator_function_declaration" => {
                if let Some(name) = node
                    .child_by_field_name("name")
                    .map(|n| self.text(n).to_string())
                {
                    let kind = if is_pascal(&name) && Self::contains_jsx(node) {
                        "component"
                    } else {
                        "function"
                    };
                    let (sig, doc) = (self.signature_of(node), self.doc_of(node));
                    next = Some(
                        self.add_symbol(scope, &name, None, kind, exported, node, node, sig, doc),
                    );
                }
            }
            "class_declaration" | "abstract_class_declaration" | "class" => {
                let Some(name) = node
                    .child_by_field_name("name")
                    .map(|n| self.text(n).to_string())
                else {
                    self.visit_children(node, scope);
                    return;
                };
                let (sig, doc) = (self.signature_of(node), self.doc_of(node));
                let idx =
                    self.add_symbol(scope, &name, None, "class", exported, node, node, sig, doc);
                let mut cursor = node.walk();
                let heritage = node
                    .children(&mut cursor)
                    .find(|c| c.kind() == "class_heritage");
                if let Some(heritage) = heritage {
                    let mut stack = vec![heritage];
                    let mut c2 = heritage.walk();
                    while let Some(x) = stack.pop() {
                        if matches!(x.kind(), "identifier" | "type_identifier")
                            && x.parent().is_none_or(|p| p.kind() != "type_arguments")
                        {
                            let t = self.text(x).to_string();
                            self.add_edge(Some(idx), "extends", &t, x, None);
                        }
                        for c in x.named_children(&mut c2) {
                            stack.push(c);
                        }
                    }
                }
                let prev = self.class_prefix.take();
                for d in Self::decorators_before(node) {
                    if let Some((name, arg)) = self.decorator_call(d) {
                        if name == "Controller" {
                            self.class_prefix = Some(arg.unwrap_or_default());
                        }
                    }
                }
                self.visit_children(node, Some(idx));
                self.class_prefix = prev;
                return;
            }
            "method_definition" | "public_field_definition" => {
                let name_node = node
                    .child_by_field_name("name")
                    .or_else(|| node.child_by_field_name("property"));
                let value = node.child_by_field_name("value");
                let fn_field = value
                    .is_some_and(|v| v.kind().contains("function") || v.kind() == "arrow_function");
                if node.kind() == "method_definition" || fn_field {
                    if let Some(name) = name_node.map(|n| self.text(n).to_string()) {
                        let (sig, doc) = (self.signature_of(node), self.doc_of(node));
                        let idx = self
                            .add_symbol(scope, &name, None, "method", false, node, node, sig, doc);
                        next = Some(idx);
                        for d in Self::decorators_before(node) {
                            let Some((dname, arg)) = self.decorator_call(d) else {
                                continue;
                            };
                            if NEST_ROUTE.contains(&dname.as_str()) {
                                let parts: Vec<String> = [
                                    self.class_prefix.clone().unwrap_or_default(),
                                    arg.unwrap_or_default(),
                                ]
                                .into_iter()
                                .filter(|s| !s.is_empty())
                                .collect();
                                let mut path = format!("/{}", parts.join("/"));
                                while path.contains("//") {
                                    path = path.replace("//", "/");
                                }
                                let route_name = format!("{} {}", dname.to_uppercase(), path);
                                let sig = first_line(self.text(d), 200);
                                let route = self.add_symbol(
                                    None,
                                    &route_name,
                                    None,
                                    "route",
                                    false,
                                    d,
                                    node,
                                    sig,
                                    String::new(),
                                );
                                let handler = self.symbols[idx].qualname.clone();
                                self.add_edge(Some(route), "handles", &handler, d, None);
                            } else if NEST_LISTEN.contains(&dname.as_str()) {
                                if let Some(ev) = arg {
                                    self.add_edge(Some(idx), "listen", &ev, d, None);
                                }
                            }
                        }
                    }
                }
            }
            "interface_declaration" | "type_alias_declaration" | "enum_declaration" => {
                if let Some(name) = node
                    .child_by_field_name("name")
                    .map(|n| self.text(n).to_string())
                {
                    let kind = match node.kind() {
                        "interface_declaration" => "interface",
                        "enum_declaration" => "enum",
                        _ => "type",
                    };
                    let (sig, doc) = (first_line(self.text(node), 200), self.doc_of(node));
                    self.add_symbol(scope, &name, None, kind, exported, node, node, sig, doc);
                }
                if node.kind() == "interface_declaration" {
                    let mut cursor = node.walk();
                    let ext = node
                        .children(&mut cursor)
                        .find(|c| c.kind() == "extends_type_clause");
                    if let Some(ext) = ext {
                        let mut stack = vec![ext];
                        let mut c2 = ext.walk();
                        while let Some(x) = stack.pop() {
                            if x.kind() == "type_identifier" {
                                let t = self.text(x).to_string();
                                self.add_edge(scope, "extends", &t, x, None);
                            }
                            for c in x.named_children(&mut c2) {
                                stack.push(c);
                            }
                        }
                    }
                }
                return;
            }
            "variable_declarator" => {
                let name = node.child_by_field_name("name");
                let value = node.child_by_field_name("value");
                if let Some(name) = name.filter(|n| n.kind() == "identifier") {
                    let name_text = self.text(name).to_string();
                    let decl = node.parent();
                    let decl_exported = decl
                        .and_then(|d| d.parent())
                        .is_some_and(|p| p.kind() == "export_statement");
                    let top_level = decl
                        .and_then(|d| d.parent())
                        .is_some_and(|p| p.kind() == "program")
                        || decl_exported;
                    let fn_like = value.is_some_and(|v| is_fn_kind(v.kind()));
                    let wrapped = value.is_some_and(|v| {
                        v.kind() == "call_expression"
                            && v.child_by_field_name("arguments").is_some_and(|a| {
                                let mut c = a.walk();
                                let any = a.named_children(&mut c).any(|x| {
                                    x.kind().contains("function") || x.kind() == "arrow_function"
                                });
                                any
                            })
                    });
                    let doc_node = decl.unwrap_or(node);
                    if fn_like || (wrapped && is_pascal(&name_text)) {
                        let v = value.unwrap();
                        let kind = if is_pascal(&name_text) && Self::contains_jsx(v) {
                            "component"
                        } else {
                            "function"
                        };
                        let sig = self.signature_of(if v.kind() == "call_expression" {
                            node
                        } else {
                            v
                        });
                        let doc = self.doc_of(doc_node);
                        next = Some(self.add_symbol(
                            scope,
                            &name_text,
                            None,
                            kind,
                            decl_exported,
                            node,
                            node,
                            sig,
                            doc,
                        ));
                    } else if top_level && scope.is_none() {
                        // `export const customersRouter = createTRPCRouter({ ... })`: members nest under it;
                        // `const createCaller = createCallerFactory(router)`: calls to it resolve (plan v5)
                        let sig = first_line(self.text(node), 200);
                        let doc = self.doc_of(doc_node);
                        next = Some(self.add_symbol(
                            None,
                            &name_text,
                            None,
                            "variable",
                            decl_exported,
                            node,
                            node,
                            sig,
                            doc,
                        ));
                    }
                    if let Some(v) = value.filter(|v| v.kind() == "call_expression") {
                        if v.child_by_field_name("function")
                            .is_some_and(|f| self.text(f) == "require")
                        {
                            if let Some(m) = self.string_value(
                                v.child_by_field_name("arguments")
                                    .and_then(|a| a.named_child(0)),
                            ) {
                                self.add_edge(None, "import", "default", node, Some(m));
                            }
                        }
                    }
                }
            }
            "pair" => {
                let key = node.child_by_field_name("key");
                let value = node.child_by_field_name("value");
                let name = match key {
                    Some(k) if k.kind() == "string" => self.string_value(Some(k)),
                    Some(k) if k.kind() == "property_identifier" => Some(self.text(k).to_string()),
                    _ => None,
                };
                let fn_value = value.is_some_and(|v| {
                    is_fn_kind(v.kind())
                        || (v.kind() == "call_expression"
                            && v.child_by_field_name("arguments").is_some_and(|a| {
                                let mut c = a.walk();
                                let any = a.named_children(&mut c).any(|x| is_fn_kind(x.kind()));
                                any
                            }))
                });
                if let Some(name) = name.filter(|n| fn_value && is_identifier(n)) {
                    let sig = first_line(self.text(node), 160);
                    let doc = self.doc_of(node);
                    next = Some(
                        self.add_symbol(scope, &name, None, "method", false, node, node, sig, doc),
                    );
                }
            }
            "call_expression" => {
                let args: Vec<Node> = node
                    .child_by_field_name("arguments")
                    .map(|a| {
                        let mut c = a.walk();
                        a.named_children(&mut c).collect()
                    })
                    .unwrap_or_default();
                if let Some((name, object)) = node
                    .child_by_field_name("function")
                    .and_then(|f| self.callee(f))
                {
                    if self.contracts(node, &name, &object, &args, scope) {
                        return;
                    }
                    let first = self.string_value(args.first().copied());
                    // tests: describe("…", …), it.only("…", …)
                    let test_fn = match &object {
                        Some(o) if TEST_FNS.contains(&o.as_str()) => o.clone(),
                        _ => name.clone(),
                    };
                    let object_ok = object
                        .as_ref()
                        .is_none_or(|o| TEST_FNS.contains(&o.as_str()));
                    if TEST_FNS.contains(&test_fn.as_str()) && object_ok {
                        if let Some(title) = first.clone() {
                            self.test_titles.push(title.clone());
                            let qual = self.test_titles.join(" > ");
                            let sig = first_line(self.text(node), 120);
                            let idx = self.add_symbol(
                                scope,
                                &title,
                                Some(qual),
                                "test",
                                false,
                                node,
                                node,
                                sig,
                                String::new(),
                            );
                            for a in args.iter().skip(1) {
                                self.visit(*a, Some(idx));
                            }
                            self.test_titles.pop();
                            return;
                        }
                    }
                    // routes: app.get("/x", handler)
                    if let (Some(obj), Some(path)) = (&object, &first) {
                        let last = obj.rsplit('.').next().unwrap_or(obj);
                        // a route registers a handler; `api.post("/x", body)` from a client does not
                        let handler_like = args.len() >= 2
                            && args.last().is_some_and(|h| {
                                is_fn_kind(h.kind())
                                    || (last != "api"
                                        && matches!(h.kind(), "identifier" | "member_expression"))
                            });
                        if is_router(last)
                            && HTTP.contains(&name.as_str())
                            && path.starts_with('/')
                            && handler_like
                        {
                            let route_name = format!("{} {}", name.to_uppercase(), path);
                            let sig = first_line(self.text(node), 120);
                            let route = self.add_symbol(
                                None,
                                &route_name,
                                None,
                                "route",
                                false,
                                node,
                                node,
                                sig,
                                String::new(),
                            );
                            if let Some(h) = args
                                .last()
                                .filter(|h| matches!(h.kind(), "identifier" | "member_expression"))
                            {
                                let hn = self
                                    .callee(*h)
                                    .map(|c| c.0)
                                    .unwrap_or_else(|| self.text(*h).to_string());
                                self.add_edge(Some(route), "handles", &hn, *h, None);
                            }
                            for a in args.iter().skip(1) {
                                self.visit(*a, Some(route));
                            }
                            return;
                        }
                    }
                    // requests: fetch("/api/x", { method: "POST" }), axios.post(`${base}/x/${id}`)
                    if let Some(req) = self.request(&name, &object, &args) {
                        self.add_edge(scope, "request", &req, node, None);
                    }
                    // Cypress: cy.request("POST", "/api/x"), cy.intercept("GET", "/api/x")
                    if matches!(name.as_str(), "request" | "intercept")
                        && object.as_deref() == Some("cy")
                        && args.len() >= 2
                    {
                        let m = self
                            .string_value(args.first().copied())
                            .filter(|m| m.chars().all(|c| c.is_ascii_alphabetic()));
                        let u = self
                            .url_text(args[1])
                            .and_then(|u| super::api::clean_url(&u));
                        if let (Some(m), Some(u)) = (m, u) {
                            self.add_edge(
                                scope,
                                "request",
                                &format!("{} {u}", m.to_uppercase()),
                                node,
                                None,
                            );
                        }
                    }
                    if let Some(id) = self.selected_testid(&name, &object, &first) {
                        self.add_edge(scope, "selects", &id, node, None);
                    }
                    // events
                    if object.is_some()
                        && (EMIT.contains(&name.as_str()) || LISTEN.contains(&name.as_str()))
                    {
                        let mut event = first.clone();
                        if event.is_none() {
                            if let Some(obj) = args.first().filter(|a| a.kind() == "object") {
                                let mut c = obj.walk();
                                let pairs: Vec<Node> = obj.named_children(&mut c).collect();
                                for p in pairs {
                                    if p.kind() == "pair"
                                        && p.child_by_field_name("key")
                                            .is_some_and(|k| self.text(k) == "type")
                                    {
                                        event = self.string_value(p.child_by_field_name("value"));
                                        break;
                                    }
                                }
                            }
                        }
                        if let Some(ev) = event {
                            let kind = if EMIT.contains(&name.as_str()) {
                                "emit"
                            } else {
                                "listen"
                            };
                            self.add_edge(scope, kind, &ev, node, None);
                        }
                    }
                    if name != "require" {
                        self.add_edge(scope, "call", &name, node, None);
                    }
                }
            }
            "new_expression" => {
                if let Some((name, _)) = node
                    .child_by_field_name("constructor")
                    .and_then(|c| self.callee(c))
                {
                    self.add_edge(scope, "new", &name, node, None);
                }
            }
            "jsx_opening_element" | "jsx_self_closing_element" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let full = self.text(n);
                    let last = full.rsplit('.').next().unwrap_or("").to_string();
                    if is_pascal(&last) {
                        self.add_edge(scope, "render", &last, node, None);
                    }
                }
            }
            _ => {}
        }
        self.visit_children(node, next);
    }
}

pub fn extract(tree: &Tree, src: &[u8]) -> Extraction {
    let mut w = Walker {
        src,
        symbols: Vec::new(),
        edges: Vec::new(),
        test_titles: Vec::new(),
        class_prefix: None,
    };
    w.visit(tree.root_node(), None);
    Extraction {
        symbols: w.symbols,
        edges: w.edges,
    }
}

/// The extractor for a language.
pub fn extract_for(lang: super::languages::Lang, tree: &Tree, src: &[u8]) -> Extraction {
    use super::languages::Lang;
    match lang {
        Lang::Go => super::extract_go::extract_go(tree, src),
        Lang::Python => super::extract_py::extract_py(tree, src),
        Lang::Dart => super::extract_dart::extract_dart(tree, src),
        Lang::Java => super::extract_jvm::extract_jvm(tree, src, false),
        Lang::Kotlin => super::extract_jvm::extract_jvm(tree, src, true),
        Lang::Swift => {
            super::extract_more::extract_more(super::extract_more::More::Swift, tree, src)
        }
        Lang::Php => super::extract_more::extract_more(super::extract_more::More::Php, tree, src),
        Lang::CSharp => {
            super::extract_more::extract_more(super::extract_more::More::CSharp, tree, src)
        }
        Lang::Ruby => super::extract_more::extract_more(super::extract_more::More::Ruby, tree, src),
        _ => extract(tree, src),
    }
}

/// True for files that hold tests.
pub fn is_test_path(path: &str) -> bool {
    let dirs = path.split('/').collect::<Vec<_>>();
    let in_test_dir = dirs[..dirs.len().saturating_sub(1)]
        .iter()
        .any(|d| matches!(*d, "__tests__" | "test" | "tests" | "spec" | "e2e"));
    let file = dirs.last().copied().unwrap_or("");
    let test_file = [".test.", ".spec.", ".e2e."].iter().any(|m| {
        file.find(m).is_some_and(|i| {
            let ext = &file[i + m.len()..];
            matches!(
                ext,
                "ts" | "tsx" | "js" | "jsx" | "mts" | "cts" | "mjs" | "cjs"
            )
        })
    });
    let go_or_py = file.ends_with("_test.go")
        || file.ends_with("_test.dart")
        || ([".java", ".kt"].iter().any(|e| file.ends_with(e))
            && (file.contains("Test.") || file.contains("Tests.") || file.contains("Spec.")))
        || [".swift", ".cs", ".php"]
            .iter()
            .any(|e| file.ends_with(&format!("Test{e}")) || file.ends_with(&format!("Tests{e}")))
        || file.ends_with("_spec.rb")
        || file.ends_with("_test.rb")
        || dirs.contains(&"spec")
        || dirs.contains(&"Tests")
        || path.contains("/src/test/")
        || path.contains("/src/androidTest/")
        || dirs.contains(&"integration_test")
        || (file.ends_with(".py")
            && (file.starts_with("test_") || file.ends_with("_test.py") || file == "conftest.py"));
    in_test_dir || test_file || go_or_py
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code::languages::Lang;

    fn parse(src: &str, lang: Lang) -> Extraction {
        let mut p = tree_sitter::Parser::new();
        p.set_language(&lang.grammar()).unwrap();
        let tree = p.parse(src, None).unwrap();
        extract(&tree, src.as_bytes())
    }

    fn kinds(x: &Extraction, qual: &str) -> Vec<String> {
        x.symbols
            .iter()
            .filter(|s| s.qualname == qual)
            .map(|s| s.kind.clone())
            .collect()
    }

    #[test]
    fn classes_methods_events_and_nest_routes() {
        let x = parse(
            r#"
import { EventBus } from "@/shared/bus";
/** Creates receipts. */
@Controller("receipts")
export class ReceiptController extends Base<T> {
  @Post()
  create(body) { this.bus.emit("receipt.created", body); return new Receipt(); }
  @Get(":id")
  show(id) {}
  @OnEvent("receipt.paid")
  onPaid() {}
}
"#,
            Lang::TypeScript,
        );
        assert_eq!(kinds(&x, "ReceiptController"), ["class"]);
        assert_eq!(kinds(&x, "ReceiptController.create"), ["method"]);
        assert_eq!(kinds(&x, "POST /receipts"), ["route"]);
        assert_eq!(kinds(&x, "GET /receipts/:id"), ["route"]);
        let has = |k: &str, t: &str| x.edges.iter().any(|e| e.kind == k && e.target == t);
        assert!(has("import", "EventBus"));
        assert!(has("extends", "Base"));
        assert!(!has("extends", "T"));
        assert!(has("emit", "receipt.created"));
        assert!(has("listen", "receipt.paid"));
        assert!(has("new", "Receipt"));
        assert!(has("handles", "ReceiptController.create"));
        assert!(x.symbols.iter().any(|s| s.qualname == "ReceiptController"
            && s.exported
            && s.doc == "Creates receipts."));
    }

    #[test]
    fn components_tests_express_routes_and_object_members() {
        let x = parse(
            r#"
const express = require("express");
app.get("/health", healthHandler);
export const MoneyInput = (p) => <input value={p.value} />;
export function ReceiptForm() { return <form><MoneyInput /></form>; }
describe("ReceiptService", () => { it("creates a receipt", () => { create(); }); });
export const customersRouter = createTRPCRouter({
  upsert: protectedProcedure.input(s).mutation(async ({ input }) => save(input)),
  label: "not a function",
});
store.dispatch({ type: "cart/added" });
"#,
            Lang::Tsx,
        );
        assert_eq!(kinds(&x, "MoneyInput"), ["component"]);
        assert_eq!(kinds(&x, "ReceiptForm"), ["component"]);
        assert_eq!(kinds(&x, "GET /health"), ["route"]);
        assert_eq!(kinds(&x, "ReceiptService > creates a receipt"), ["test"]);
        assert_eq!(kinds(&x, "RPC customersRouter.upsert"), ["route"]);
        assert!(kinds(&x, "RPC customersRouter.label").is_empty());
        assert!(kinds(&x, "customersRouter.label").is_empty());
        let has = |k: &str, t: &str| x.edges.iter().any(|e| e.kind == k && e.target == t);
        assert!(has("import", "default"));
        assert!(has("render", "MoneyInput"));
        assert!(has("handles", "healthHandler"));
        assert!(has("emit", "cart/added"));
    }

    #[test]
    fn test_paths() {
        assert!(is_test_path("test/receipt.service.test.ts"));
        assert!(is_test_path("src/__tests__/a.ts"));
        assert!(is_test_path("src/a.spec.tsx"));
        assert!(!is_test_path("src/testing/a.ts"));
        assert!(!is_test_path("src/test.ts"));
    }
}

#[cfg(test)]
mod request_tests {
    use super::*;
    use crate::code::languages::Lang;

    #[test]
    fn client_calls_are_requests_and_registrations_are_routes() {
        let src = r#"
router.post("/receipts", createReceipt);
app.get("/health", (req, res) => res.send("ok"));
api.post("/receipts", body);
const r = await fetch(`${BASE}/receipts/${id}?x=1`, { method: "DELETE" });
this.http.get<Receipt[]>("/api/receipts");
cache.get("receipts");
"#;
        let mut p = tree_sitter::Parser::new();
        p.set_language(&Lang::TypeScript.grammar()).unwrap();
        let x = extract(&p.parse(src, None).unwrap(), src.as_bytes());
        let routes: Vec<&str> = x
            .symbols
            .iter()
            .filter(|s| s.kind == "route")
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(routes, ["POST /receipts", "GET /health"]);
        let reqs: Vec<&str> = x
            .edges
            .iter()
            .filter(|e| e.kind == "request")
            .map(|e| e.target.as_str())
            .collect();
        assert_eq!(
            reqs,
            ["POST /receipts", "DELETE /receipts/{}", "GET /api/receipts"]
        );
    }
}

#[cfg(test)]
mod call_link_tests {
    use super::*;
    use crate::code::languages::Lang;

    #[test]
    fn awaited_generic_calls_and_private_constants() {
        let src = r#"
const createCaller = createCallerFactory(appRouter);
export const appRouter = createTRPCRouter({ health: publicProcedure.query(() => "ok") });
async function api<T>(m: string) { return null as T; }
export async function run() {
  const { data } = await api<any>("POST");
  const caller = createCaller(ctx);
  const x = (await load<Foo>())!;
}
"#;
        let mut p = tree_sitter::Parser::new();
        p.set_language(&Lang::TypeScript.grammar()).unwrap();
        let x = extract(&p.parse(src, None).unwrap(), src.as_bytes());
        let cc = x
            .symbols
            .iter()
            .find(|s| s.name == "createCaller")
            .expect("a symbol for a private constant");
        assert!(!cc.exported);
        let calls: Vec<&str> = x
            .edges
            .iter()
            .filter(|e| e.kind == "call")
            .map(|e| e.target.as_str())
            .collect();
        for c in [
            "api",
            "createCaller",
            "load",
            "createTRPCRouter",
            "createCallerFactory",
        ] {
            assert!(calls.contains(&c), "{c}: {calls:?}");
        }
    }
}
