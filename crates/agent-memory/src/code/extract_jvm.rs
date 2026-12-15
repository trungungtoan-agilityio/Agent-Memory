//! Java and Kotlin (plan v5): classes, interfaces, enums, objects; methods as
//! `Class.method`; top-level Kotlin functions; imports by package path
//! (`jvm:com/acme/money/Money`, `*` for a package). Spring and JAX-RS routes,
//! Ktor routing; Retrofit interfaces and Ktor/Spring clients as requests;
//! JUnit tests; Compose `@Composable` functions as components with the
//! widgets they call as renders.

use super::extract::{Extraction, EMIT, LISTEN};
use super::extract_go::{first_line, Out};
use tree_sitter::{Node, Tree};

const HTTP_ANN: &[(&str, &str)] = &[
    ("GetMapping", "GET"),
    ("PostMapping", "POST"),
    ("PutMapping", "PUT"),
    ("PatchMapping", "PATCH"),
    ("DeleteMapping", "DELETE"),
    ("RequestMapping", "ANY"),
    ("GET", "GET"),
    ("POST", "POST"),
    ("PUT", "PUT"),
    ("PATCH", "PATCH"),
    ("DELETE", "DELETE"),
    ("HEAD", "HEAD"),
];
const TEST_ANN: &[&str] = &["Test", "ParameterizedTest", "RepeatedTest", "TestFactory"];
const KTOR_VERBS: &[&str] = &["get", "post", "put", "patch", "delete", "head", "options"];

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

/// An annotation's name and its first string argument (`value = "…"`, `path = "…"` too).
struct Ann {
    name: String,
    arg: Option<String>,
    method: Option<String>,
}

struct Jvm<'a> {
    out: Out<'a>,
    kotlin: bool,
    /// Ktor `route("/x") { … }` prefixes
    prefixes: Vec<String>,
    in_composable: bool,
}

impl<'a> Jvm<'a> {
    fn text(&self, n: Node) -> &'a str {
        self.out.text(n)
    }

    /// The text of a string literal without interpolation (Java `string_literal`, Kotlin `string_literal`).
    fn string(&self, n: Option<Node>) -> Option<String> {
        let n = n?;
        if n.kind() != "string_literal" {
            return None;
        }
        let parts = Out::named(n);
        if parts
            .iter()
            .any(|p| p.kind().contains("interpolat") || p.kind() == "string_template_expression")
        {
            return None;
        }
        Some(parts.iter().map(|p| self.text(*p)).collect())
    }

    /// The first string inside a node (arguments of an annotation or a call).
    fn first_string(&self, n: Node) -> Option<String> {
        let mut stack = vec![n];
        while let Some(x) = stack.pop() {
            if x.kind() == "string_literal" {
                return self.string(Some(x));
            }
            let kids = Out::named(x);
            stack.extend(kids.into_iter().rev());
        }
        None
    }

    /// The `/** … */` right before a declaration (annotations sit inside it, in `modifiers`).
    fn doc(&self, n: Node) -> String {
        let Some(p) = n
            .prev_named_sibling()
            .filter(|p| p.kind().contains("comment"))
        else {
            return String::new();
        };
        let t = self.text(p);
        if !t.starts_with("/**") {
            return String::new();
        }
        t.trim_start_matches("/**")
            .trim_end_matches("*/")
            .lines()
            .map(|l| l.trim().trim_start_matches('*').trim())
            .filter(|l| !l.is_empty() && !l.starts_with('@'))
            .collect::<Vec<_>>()
            .join("\n")
            .chars()
            .take(400)
            .collect()
    }

    fn annotations(&self, n: Node) -> Vec<Ann> {
        let mut out = Vec::new();
        let mods: Vec<Node> = Out::named(n)
            .into_iter()
            .filter(|c| c.kind() == "modifiers" || c.kind() == "parameter_modifiers")
            .collect();
        for m in mods {
            for a in Out::named(m) {
                if !matches!(a.kind(), "annotation" | "marker_annotation") {
                    continue;
                }
                // Java: name field; Kotlin: user_type or constructor_invocation > user_type
                let name = a
                    .child_by_field_name("name")
                    .map(|x| self.text(x).to_string())
                    .or_else(|| {
                        let mut stack = vec![a];
                        while let Some(x) = stack.pop() {
                            if x.kind() == "user_type" {
                                return Some(
                                    self.text(x).rsplit('.').next().unwrap_or("").to_string(),
                                );
                            }
                            stack.extend(Out::named(x));
                        }
                        None
                    })
                    .unwrap_or_default();
                let name = name.rsplit('.').next().unwrap_or(&name).to_string();
                let t = self.text(a);
                let method = ["GET", "POST", "PUT", "PATCH", "DELETE"]
                    .iter()
                    .find(|m| t.contains(&format!("RequestMethod.{m}")))
                    .map(|m| m.to_string());
                out.push(Ann {
                    name,
                    arg: self.first_string(a),
                    method,
                });
            }
        }
        out
    }

    fn name_of(&self, n: Node) -> Option<String> {
        n.child_by_field_name("name")
            .or_else(|| {
                Out::named(n).into_iter().find(|c| {
                    matches!(
                        c.kind(),
                        "identifier" | "type_identifier" | "simple_identifier"
                    )
                })
            })
            .map(|x| self.text(x).to_string())
    }

    fn visit_children(&mut self, n: Node, scope: Option<usize>) {
        for c in Out::named(n) {
            self.visit(c, scope);
        }
    }

    fn visit(&mut self, node: Node, scope: Option<usize>) {
        match node.kind() {
            "import_declaration" | "import" => {
                let t = self.text(node);
                let path = t
                    .trim_start_matches("import")
                    .trim()
                    .trim_start_matches("static ")
                    .trim_end_matches(';')
                    .split(" as ")
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if !path.is_empty() {
                    let (module, target) = match path.strip_suffix(".*") {
                        Some(pkg) => (format!("jvm:{}/*", pkg.replace('.', "/")), "*".to_string()),
                        None => (
                            format!("jvm:{}", path.replace('.', "/")),
                            path.rsplit('.').next().unwrap_or("*").to_string(),
                        ),
                    };
                    self.out.edge(None, "import", &target, node, Some(module));
                }
            }
            "class_declaration"
            | "interface_declaration"
            | "enum_declaration"
            | "record_declaration"
            | "object_declaration"
            | "annotation_type_declaration" => self.class(node, scope),
            "method_declaration" | "constructor_declaration" | "function_declaration" => {
                self.function(node, scope)
            }
            "method_invocation" => self.java_call(node, scope),
            "call_expression" if self.kotlin => self.kotlin_call(node, scope),
            "object_creation_expression" => {
                if let Some(t) = node.child_by_field_name("type") {
                    let name = self
                        .text(t)
                        .split('<')
                        .next()
                        .unwrap_or("")
                        .rsplit('.')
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

    fn class(&mut self, node: Node, scope: Option<usize>) {
        let Some(name) = self.name_of(node) else {
            self.visit_children(node, scope);
            return;
        };
        let interface = node.kind() == "interface_declaration"
            || (self.kotlin && {
                let mut c = node.walk();
                let x = node.children(&mut c).any(|c| c.kind() == "interface");
                x
            });
        let kind = match node.kind() {
            "enum_declaration" => "enum",
            _ if interface => "interface",
            _ => "class",
        };
        let anns = self.annotations(node);
        let exported = !self.text(node).trim_start().starts_with("private");
        let sig = first_line(
            self.text(node)
                .lines()
                .find(|l| !l.trim_start().starts_with('@'))
                .unwrap_or(""),
        );
        let doc = self.doc(node);
        let idx = self
            .out
            .symbol(scope, &name, None, kind, exported, node, sig, doc);
        // bases: Java superclass/interfaces, Kotlin delegation specifiers
        let mut stack: Vec<Node> = Out::named(node)
            .into_iter()
            .filter(|c| {
                matches!(
                    c.kind(),
                    "superclass"
                        | "super_interfaces"
                        | "extends_interfaces"
                        | "delegation_specifiers"
                )
            })
            .collect();
        while let Some(x) = stack.pop() {
            match x.kind() {
                "type_identifier" | "user_type" => {
                    let b = self
                        .text(x)
                        .split('<')
                        .next()
                        .unwrap_or("")
                        .rsplit('.')
                        .next()
                        .unwrap_or("")
                        .to_string();
                    self.out.edge(Some(idx), "extends", &b, x, None);
                }
                "value_arguments" => {}
                _ => stack.extend(Out::named(x)),
            }
        }
        // a Spring controller's prefix
        let prefix = anns
            .iter()
            .find(|a| a.name == "RequestMapping" || a.name == "Path")
            .and_then(|a| a.arg.clone())
            .unwrap_or_default();
        let saved = std::mem::replace(&mut self.prefixes, vec![prefix]);
        if let Some(body) = node.child_by_field_name("body").or_else(|| {
            Out::named(node).into_iter().find(|c| {
                matches!(
                    c.kind(),
                    "class_body" | "enum_class_body" | "interface_body" | "enum_body"
                )
            })
        }) {
            self.visit_children(body, Some(idx));
        }
        self.prefixes = saved;
        let _ = interface;
    }

    fn function(&mut self, node: Node, scope: Option<usize>) {
        let Some(name) = self.name_of(node) else {
            self.visit_children(node, scope);
            return;
        };
        let anns = self.annotations(node);
        let in_class = scope.is_some_and(|p| {
            matches!(
                self.out.symbols[p].kind.as_str(),
                "class" | "interface" | "enum" | "component"
            )
        });
        let composable = anns.iter().any(|a| a.name == "Composable");
        let is_test = anns.iter().any(|a| TEST_ANN.contains(&a.name.as_str()));
        let kind = if is_test {
            "test"
        } else if composable && is_pascal(&name) {
            "component"
        } else if in_class {
            "method"
        } else {
            "function"
        };
        let t = self.text(node);
        let exported = !t.trim_start().starts_with("private");
        let sig = {
            let body = node.child_by_field_name("body").or_else(|| {
                Out::named(node)
                    .into_iter()
                    .find(|c| matches!(c.kind(), "function_body" | "block" | "constructor_body"))
            });
            let end = body.map(|b| b.start_byte()).unwrap_or(node.end_byte());
            let s = String::from_utf8_lossy(&self.out.src[node.start_byte()..end]).to_string();
            let s: String = s
                .lines()
                .filter(|l| !l.trim_start().starts_with('@'))
                .collect::<Vec<_>>()
                .join(" ");
            first_line(&s.split_whitespace().collect::<Vec<_>>().join(" "))
        };
        let doc = self.doc(node);
        let idx = self
            .out
            .symbol(scope, &name, None, kind, exported, node, sig, doc);
        // routes (Spring, JAX-RS) and Retrofit requests (methods of an interface)
        let interface = scope.is_some_and(|p| self.out.symbols[p].kind == "interface");
        let jaxrs_path = anns
            .iter()
            .find(|a| a.name == "Path")
            .and_then(|a| a.arg.clone());
        for a in &anns {
            let Some(&(_, verb)) = HTTP_ANN.iter().find(|(n, _)| *n == a.name) else {
                continue;
            };
            let verb = a.method.clone().unwrap_or_else(|| verb.to_string());
            let path = a
                .arg
                .clone()
                .or_else(|| jaxrs_path.clone())
                .unwrap_or_default();
            if interface {
                // Retrofit: the app calls this
                if let Some(p) = super::api::clean_url(&join_path("", &path)) {
                    self.out
                        .edge(Some(idx), "request", &format!("{verb} {p}"), node, None);
                }
            } else {
                let prefix = self.prefixes.first().cloned().unwrap_or_default();
                let full = join_path(&prefix, &path);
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
        }
        let was = self.in_composable;
        self.in_composable = composable;
        if let Some(b) = node.child_by_field_name("body").or_else(|| {
            Out::named(node)
                .into_iter()
                .find(|c| matches!(c.kind(), "function_body" | "block" | "constructor_body"))
        }) {
            self.visit(b, Some(idx));
        }
        self.in_composable = was;
    }

    fn java_call(&mut self, node: Node, scope: Option<usize>) {
        let name = node
            .child_by_field_name("name")
            .map(|n| self.text(n).to_string())
            .unwrap_or_default();
        let object = node
            .child_by_field_name("object")
            .map(|o| self.text(o).to_string());
        let args = node.child_by_field_name("arguments");
        let first = args
            .and_then(|a| a.named_child(0))
            .and_then(|s| self.string(Some(s)));
        self.common_call(node, scope, &name, object.as_deref(), first);
        self.visit_children(node, scope);
    }

    fn kotlin_call(&mut self, node: Node, scope: Option<usize>) {
        let kids = Out::named(node);
        let Some(f) = kids.first().copied() else {
            return;
        };
        let (name, object) = match f.kind() {
            "identifier" | "simple_identifier" => (self.text(f).to_string(), None),
            "navigation_expression" => {
                let parts = Out::named(f);
                let last = parts
                    .last()
                    .map(|p| self.text(*p).to_string())
                    .unwrap_or_default();
                let obj = parts.first().map(|p| self.text(*p).to_string());
                (last, obj)
            }
            "call_expression" => {
                // `get("/x") { … }`: the inner call carries the name and the path
                (String::new(), None)
            }
            _ => (String::new(), None),
        };
        let args = kids.iter().find(|k| k.kind() == "value_arguments").copied();
        let lambda = kids
            .iter()
            .find(|k| k.kind() == "annotated_lambda")
            .copied();
        let first = args
            .and_then(|a| a.named_child(0))
            .and_then(|v| self.first_string(v));
        // Ktor: `get("/x") { … }` is a call of the call `get("/x")` with a lambda
        if f.kind() == "call_expression" && lambda.is_some() {
            let inner = Out::named(f);
            let iname = inner
                .first()
                .map(|x| self.text(*x).to_string())
                .unwrap_or_default();
            let ipath = inner
                .iter()
                .find(|k| k.kind() == "value_arguments")
                .and_then(|a| a.named_child(0))
                .and_then(|v| self.first_string(v));
            if let Some(path) =
                ipath.filter(|p| p.starts_with('/') || p.is_empty() || !p.contains("://"))
            {
                let prefix = self.prefixes.join("");
                if KTOR_VERBS.contains(&iname.as_str()) {
                    let full = join_path(&prefix, &path);
                    let sig = first_line(self.text(node));
                    let route = self.out.symbol(
                        None,
                        &format!("{} {full}", iname.to_uppercase()),
                        None,
                        "route",
                        false,
                        node,
                        sig,
                        String::new(),
                    );
                    if let Some(l) = lambda {
                        self.visit(l, Some(route));
                    }
                    return;
                }
                if iname == "route" {
                    self.prefixes.push(path.trim_end_matches('/').to_string());
                    if let Some(l) = lambda {
                        self.visit(l, scope);
                    }
                    self.prefixes.pop();
                    return;
                }
            }
        }
        if !name.is_empty() {
            self.common_call(node, scope, &name, object.as_deref(), first);
        }
        self.visit_children(node, scope);
    }

    fn common_call(
        &mut self,
        node: Node,
        scope: Option<usize>,
        name: &str,
        object: Option<&str>,
        first: Option<String>,
    ) {
        // requests: RestTemplate/WebClient/Ktor client with a URL
        let lower = name.to_lowercase();
        let verb = ["get", "post", "put", "patch", "delete"]
            .iter()
            .find(|v| {
                lower == **v
                    || lower.starts_with(&format!("{v}for"))
                    || lower == format!("{v}entity")
            })
            .map(|v| v.to_uppercase());
        if let (Some(v), Some(_), Some(u)) = (verb, object, first.as_ref()) {
            if let Some(p) = super::api::clean_url(u) {
                self.out
                    .edge(scope, "request", &format!("{v} {p}"), node, None);
            }
        }
        if object.is_some()
            && (EMIT.contains(&name) || LISTEN.contains(&name) || name == "publishEvent")
        {
            if let Some(ev) = first.clone() {
                let kind = if LISTEN.contains(&name) {
                    "listen"
                } else {
                    "emit"
                };
                self.out.edge(scope, kind, &ev, node, None);
            }
        }
        let kind = if object.is_none() && is_pascal(name) {
            if self.in_composable {
                "render"
            } else {
                "new"
            }
        } else {
            "call"
        };
        self.out.edge(scope, kind, name, node, None);
    }
}

pub fn extract_jvm(tree: &Tree, src: &[u8], kotlin: bool) -> Extraction {
    let mut j = Jvm {
        out: Out {
            src,
            symbols: Vec::new(),
            edges: Vec::new(),
        },
        kotlin,
        prefixes: Vec::new(),
        in_composable: false,
    };
    j.visit(tree.root_node(), None);
    j.out.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str, kotlin: bool) -> Extraction {
        let lang: tree_sitter::Language = if kotlin {
            tree_sitter_kotlin_ng::LANGUAGE.into()
        } else {
            tree_sitter_java::LANGUAGE.into()
        };
        let mut p = tree_sitter::Parser::new();
        p.set_language(&lang).unwrap();
        extract_jvm(&p.parse(src, None).unwrap(), src.as_bytes(), kotlin)
    }

    #[test]
    fn java_spring_retrofit_junit() {
        let x = parse(
            r#"package com.acme.receipt;
import com.acme.money.Money;
import com.acme.util.*;
/** Receipts API. */
@RestController
@RequestMapping("/api/receipts")
public class ReceiptController extends BaseController implements Api {
  @PostMapping("/{id}/pay")
  public Receipt pay(@PathVariable Long id) { return service.pay(id); }
  @RequestMapping(value = "/list", method = RequestMethod.GET)
  public List<Receipt> list() { return restTemplate.getForObject("https://api.acme.vn/v1/receipts", List.class); }
  @Test void paysOnce() { new Receipt(); }
}
public interface ReceiptClient {
  @GET("api/v1/receipts/{id}")
  Call<Receipt> get(@Path("id") String id);
}
"#,
            false,
        );
        let find = |q: &str| {
            x.symbols
                .iter()
                .find(|s| s.qualname == q)
                .map(|s| s.kind.as_str())
        };
        assert_eq!(find("ReceiptController"), Some("class"));
        assert_eq!(find("ReceiptController.pay"), Some("method"));
        assert_eq!(find("ReceiptController.paysOnce"), Some("test"));
        assert_eq!(find("POST /api/receipts/{id}/pay"), Some("route"));
        assert_eq!(find("GET /api/receipts/list"), Some("route"));
        assert_eq!(find("ReceiptClient"), Some("interface"));
        let has = |k: &str, t: &str| x.edges.iter().any(|e| e.kind == k && e.target == t);
        assert!(has("handles", "pay") && has("extends", "BaseController") && has("extends", "Api"));
        assert!(has("call", "pay") && has("new", "Receipt"));
        assert!(has("request", "GET /api/v1/receipts/{id}"), "Retrofit");
        assert!(has("request", "GET /v1/receipts"), "RestTemplate");
        assert!(x.edges.iter().any(|e| e.kind == "import"
            && e.module.as_deref() == Some("jvm:com/acme/money/Money")
            && e.target == "Money"));
        assert!(x
            .edges
            .iter()
            .any(|e| e.kind == "import" && e.module.as_deref() == Some("jvm:com/acme/util/*")));
        assert_eq!(
            x.symbols
                .iter()
                .find(|s| s.name == "ReceiptController")
                .unwrap()
                .doc,
            "Receipts API."
        );
    }

    #[test]
    fn kotlin_viewmodel_retrofit_ktor_compose() {
        let x = parse(
            r#"package com.acme.receipt
import com.acme.money.Money
class ReceiptViewModel(private val api: ReceiptApi) : ViewModel() {
  fun pay(id: String) { api.pay(id); bus.emit("receipt.paid") }
}
interface ReceiptApi {
  @POST("api/v1/receipts/{id}/pay")
  suspend fun pay(@Path("id") id: String): Receipt
}
fun Application.routes() {
  routing {
    route("/api/v1") {
      get("/health") { call.respond("ok") }
      post("/receipts/{id}/pay") { service.markPaid(call.parameters["id"]) }
    }
  }
}
@Composable fun ReceiptScreen() { MoneyText(1) }
class ReceiptTest { @Test fun paysOnce() { ReceiptViewModel(fake).pay("1") } }
"#,
            true,
        );
        let find = |q: &str| {
            x.symbols
                .iter()
                .find(|s| s.qualname == q)
                .map(|s| s.kind.as_str())
        };
        assert_eq!(find("ReceiptViewModel"), Some("class"));
        assert_eq!(find("ReceiptViewModel.pay"), Some("method"));
        assert_eq!(find("ReceiptApi"), Some("interface"));
        assert_eq!(find("routes"), Some("function"));
        assert_eq!(find("ReceiptScreen"), Some("component"));
        assert_eq!(find("ReceiptTest.paysOnce"), Some("test"));
        assert_eq!(find("GET /api/v1/health"), Some("route"));
        assert_eq!(find("POST /api/v1/receipts/{id}/pay"), Some("route"));
        let has = |k: &str, t: &str| x.edges.iter().any(|e| e.kind == k && e.target == t);
        assert!(has("extends", "ViewModel"));
        assert!(
            has("request", "POST /api/v1/receipts/{id}/pay"),
            "Retrofit in Kotlin"
        );
        assert!(has("emit", "receipt.paid"));
        assert!(has("call", "markPaid"));
        assert!(has("render", "MoneyText"));
        assert!(has("new", "ReceiptViewModel"));
    }
}
