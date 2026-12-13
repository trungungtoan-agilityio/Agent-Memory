//! HTTP routes and the requests that call them: one key per route so a
//! `fetch("/api/receipts/" + id)` in the web app meets `POST /receipts/:id`
//! in Nest, `/receipts/{id}` in FastAPI or `[id]/route.ts` in Next.js.

use super::extract::{Edge, Extraction, Symbol};

pub const METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "HEAD"];

/// A URL as written in code (substitutions already `{}`) → its path, or None
/// when it is not a URL path (`"users"`, `"./x"`).
pub fn clean_url(raw: &str) -> Option<String> {
    let mut s = raw.trim().to_string();
    if let Some(i) = s.find("://") {
        // https://api.example.com/v1/x → /v1/x
        let rest = &s[i + 3..];
        s = rest
            .find('/')
            .map(|j| rest[j..].to_string())
            .unwrap_or_else(|| "/".into());
    }
    // ${API_URL}/receipts → /receipts
    while let Some(rest) = s.strip_prefix("{}") {
        s = rest.to_string();
    }
    let s = s.split(['?', '#']).next().unwrap_or("").to_string();
    if !s.starts_with('/') || s.len() > 300 {
        return None;
    }
    Some(s)
}

fn param(seg: &str) -> bool {
    seg.starts_with(':')
        || (seg.starts_with('{') && seg.ends_with('}'))
        || (seg.starts_with('[') && seg.ends_with(']'))
        || (seg.starts_with('<') && seg.ends_with('>'))
        || seg.starts_with("(?P<")
        || seg == "*"
        || seg == "{}"
        // literal ids in tests and examples: /receipts/42, /users/3f2b…-…
        || (!seg.is_empty() && seg.chars().all(|c| c.is_ascii_digit()))
        || (seg.len() >= 16 && seg.chars().all(|c| c.is_ascii_hexdigit() || c == '-') && seg.chars().any(|c| c.is_ascii_digit()))
}

/// `/receipts/:id/` → `/receipts/{}`; regex anchors and empty segments dropped.
pub fn path_key(path: &str) -> String {
    let p = path.trim_start_matches('^').trim_end_matches('$');
    let segs: Vec<String> = p
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| {
            if param(s) || s.contains("{}") {
                "{}".to_string()
            } else {
                s.to_lowercase()
            }
        })
        .collect();
    format!("/{}", segs.join("/"))
}

/// `POST /receipts/:id` → ("POST", "/receipts/{}"); `RPC invoice.list` →
/// ("RPC", "/invoice/list"); `GQL checkout_complete` → ("GQL", "/checkoutcomplete").
pub fn route_key(name: &str) -> Option<(String, String)> {
    let (m, p) = name.split_once(' ')?;
    match m {
        "RPC" => return Some((m.into(), format!("/{}", p.replace('.', "/").to_lowercase()))),
        "GQL" => return Some((m.into(), format!("/{}", p.replace('_', "").to_lowercase()))),
        _ => {}
    }
    if !p.starts_with('/') {
        return None;
    }
    Some((m.to_string(), path_key(p)))
}

/// How well a request meets a route: 2 same path, 1 one path ends with the
/// other (a base URL or `/api` prefix on one side), 0 no match.
pub fn score(route: &(String, String), request: &(String, String)) -> u8 {
    // RPC, GraphQL and screens only meet their own kind; HTTP methods meet ANY
    let contract = |m: &str| matches!(m, "RPC" | "GQL" | "PAGE");
    let method_ok = route.0 == request.0
        || (!contract(&route.0)
            && !contract(&request.0)
            && (matches!(route.0.as_str(), "ANY" | "ALL") || request.0 == "ANY"));
    if !method_ok {
        return 0;
    }
    if route.1 == request.1 {
        return 2;
    }
    let (a, b) = (&route.1, &request.1);
    let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    if short.matches('/').count() >= 2 && long.ends_with(short.as_str()) {
        return 1;
    }
    0
}

/// Root fields of the operations in a GraphQL document (fragments skipped):
/// `query R { receipts { id } me { name } }` → [("query", "receipts"), ("query", "me")].
pub fn graphql_fields(doc: &str) -> Vec<(String, String)> {
    // tokens: punctuation and words; comments dropped
    let mut toks: Vec<String> = Vec::new();
    let mut word = String::new();
    for line in doc.lines() {
        for c in line.split('#').next().unwrap_or("").chars() {
            if c.is_alphanumeric() || c == '_' || c == '.' || c == '$' {
                word.push(c);
            } else {
                if !word.is_empty() {
                    toks.push(std::mem::take(&mut word));
                }
                if "{}():".contains(c) {
                    toks.push(c.to_string());
                }
            }
        }
        if !word.is_empty() {
            toks.push(std::mem::take(&mut word));
        }
    }
    let mut out = Vec::new();
    let (mut depth, mut paren) = (0usize, 0usize);
    let mut header: Vec<String> = Vec::new();
    let mut op = String::from("query");
    let mut skip = false;
    let mut i = 0;
    while i < toks.len() {
        let t = toks[i].as_str();
        if paren > 0 {
            match t {
                "(" => paren += 1,
                ")" => paren -= 1,
                _ => {}
            }
            i += 1;
            continue;
        }
        match t {
            "(" => paren = 1,
            "{" => {
                if depth == 0 {
                    skip = header.first().is_some_and(|h| h == "fragment");
                    op = header.first().cloned().unwrap_or_else(|| "query".into());
                    header.clear();
                }
                depth += 1;
            }
            "}" => depth = depth.saturating_sub(1),
            ":" => {}
            w if depth == 0 => header.push(w.to_string()),
            w if depth == 1 && !skip => {
                if w.starts_with("...") || w == "on" {
                    // a spread: skip its name
                    if w == "..." || w == "on" {
                        i += 1;
                    }
                } else if toks.get(i + 1).map(String::as_str) == Some(":") {
                    // alias: the field follows
                    if let Some(f) = toks.get(i + 2) {
                        out.push((op.clone(), f.clone()));
                    }
                    i += 2;
                } else {
                    out.push((op.clone(), w.to_string()));
                }
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// Next.js routes from where a file lives (App Router `page`/`route` files,
/// Pages Router files), for a file under a folder with `next.config.*`.
pub fn next_routes(path: &str, next_roots: &[String], x: &mut Extraction) {
    let Some(root) = next_roots
        .iter()
        .filter(|r| r.is_empty() || path.starts_with(&format!("{r}/")))
        .max_by_key(|r| r.len())
    else {
        return;
    };
    let rel = if root.is_empty() {
        path
    } else {
        &path[root.len() + 1..]
    };
    let rel = rel.strip_prefix("src/").unwrap_or(rel);
    let Some((stem, ext)) = rel.rsplit_once('.') else {
        return;
    };
    if !matches!(ext, "ts" | "tsx" | "js" | "jsx") {
        return;
    }
    let url = |segs: &[&str]| -> String {
        let kept: Vec<&str> = segs
            .iter()
            .filter(|s| !(s.starts_with('(') && s.ends_with(')')) && !s.starts_with('@'))
            .copied()
            .collect();
        format!("/{}", kept.join("/"))
    };
    let end = x.symbols.iter().map(|s| s.end).max().unwrap_or(1);
    let add = |name: String, handler: Option<String>, x: &mut Extraction| {
        x.symbols.push(Symbol {
            parent: None,
            name: name.clone(),
            qualname: name,
            kind: "route".into(),
            exported: false,
            start: 1,
            end,
            signature: format!("Next.js: {path}"),
            doc: String::new(),
        });
        if let Some(h) = handler {
            x.edges.push(Edge {
                from: Some(x.symbols.len() - 1),
                kind: "handles".into(),
                target: h,
                module: None,
                line: 1,
            });
        }
    };
    let segs: Vec<&str> = stem.split('/').collect();
    if let Some(app) = segs.strip_prefix(&["app"]) {
        let (file, dirs) = app.split_last().unwrap_or((&"", &[]));
        match *file {
            "page" => {
                let main = x
                    .symbols
                    .iter()
                    .find(|s| {
                        s.parent.is_none()
                            && s.exported
                            && matches!(s.kind.as_str(), "component" | "function")
                    })
                    .map(|s| s.name.clone());
                add(format!("PAGE {}", url(dirs)), main, x);
            }
            "route" => {
                let handlers: Vec<String> = x
                    .symbols
                    .iter()
                    .filter(|s| s.parent.is_none() && METHODS.contains(&s.name.as_str()))
                    .map(|s| s.name.clone())
                    .collect();
                for m in handlers {
                    add(format!("{m} {}", url(dirs)), Some(m), x);
                }
            }
            _ => {}
        }
    } else if let Some(pages) = segs.strip_prefix(&["pages"]) {
        let Some((file, dirs)) = pages.split_last() else {
            return;
        };
        if file.starts_with('_') {
            return;
        }
        let mut parts: Vec<&str> = dirs.to_vec();
        if *file != "index" {
            parts.push(file);
        }
        let main = x
            .symbols
            .iter()
            .find(|s| {
                s.parent.is_none()
                    && s.exported
                    && matches!(s.kind.as_str(), "component" | "function")
            })
            .map(|s| s.name.clone());
        let kind = if parts.first() == Some(&"api") {
            "ANY"
        } else {
            "PAGE"
        };
        add(format!("{kind} {}", url(&parts)), main, x);
    }
}

/// Folders holding a `next.config.*`, from the list of files ("" for the root).
pub fn next_roots(files: &[String]) -> Vec<String> {
    files
        .iter()
        .filter_map(|f| {
            let (dir, name) = f.rsplit_once('/').unwrap_or(("", f));
            name.starts_with("next.config.").then(|| dir.to_string())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_scores() {
        assert_eq!(
            clean_url("{}/receipts/{}?x=1").as_deref(),
            Some("/receipts/{}")
        );
        assert_eq!(
            clean_url("https://api.acme.vn/v1/receipts").as_deref(),
            Some("/v1/receipts")
        );
        assert_eq!(clean_url("receipts"), None);
        assert_eq!(path_key("/receipts/:id/"), "/receipts/{}");
        assert_eq!(path_key("/receipts/{id}/pay"), "/receipts/{}/pay");
        assert_eq!(path_key("/app/[slug]/x"), "/app/{}/x");
        assert_eq!(path_key("/receipts/42/pay"), "/receipts/{}/pay");
        assert_eq!(path_key("/u/3f2b9c1e-7d4a-4b8e-9f00-1a2b3c4d5e6f"), "/u/{}");
        assert_eq!(path_key("/v2/receipts"), "/v2/receipts");
        assert_eq!(path_key("^plugins/(?P<plugin_id>[a-z]+)/$"), "/plugins/{}");
        let r = route_key("POST /api/v1/receipts/:id").unwrap();
        assert_eq!(score(&r, &("POST".into(), "/api/v1/receipts/{}".into())), 2);
        assert_eq!(score(&r, &("POST".into(), "/receipts/{}".into())), 1);
        assert_eq!(score(&r, &("GET".into(), "/api/v1/receipts/{}".into())), 0);
        assert_eq!(
            score(&r, &("POST".into(), "/{}".into())),
            0,
            "one segment is too little"
        );
    }

    #[test]
    fn graphql_documents_and_contract_keys() {
        let doc = "`query Receipts($id: ID!) { receipts(first: 10) { id total } me { ...User } }
fragment User on User { name }
mutation { pay: payReceipt(id: 1) { ok } }`";
        let f: Vec<String> = graphql_fields(doc)
            .into_iter()
            .map(|(o, f)| format!("{o} {f}"))
            .collect();
        assert_eq!(f, ["query receipts", "query me", "mutation payReceipt"]);
        assert_eq!(
            route_key("RPC invoice.paymentStatus").unwrap().1,
            "/invoice/paymentstatus"
        );
        assert_eq!(
            route_key("GQL checkout_complete"),
            route_key("GQL checkoutComplete")
        );
        let gql = route_key("GQL receipts").unwrap();
        assert_eq!(score(&gql, &route_key("GQL receipts").unwrap()), 2);
        assert_eq!(
            score(&("ANY".into(), "/receipts".into()), &gql),
            0,
            "a contract never meets an HTTP route"
        );
        assert_eq!(
            score(
                &("PAGE".into(), "/receipts".into()),
                &("PAGE".into(), "/receipts".into())
            ),
            2
        );
    }

    #[test]
    fn next_app_and_pages_routes() {
        let roots = next_roots(&["apps/web/next.config.mjs".to_string()]);
        let mut x = Extraction::default();
        x.symbols.push(Symbol {
            parent: None,
            name: "POST".into(),
            qualname: "POST".into(),
            kind: "function".into(),
            exported: true,
            start: 1,
            end: 9,
            signature: String::new(),
            doc: String::new(),
        });
        next_routes(
            "apps/web/src/app/(dashboard)/api/receipts/[id]/route.ts",
            &roots,
            &mut x,
        );
        assert!(x
            .symbols
            .iter()
            .any(|s| s.name == "POST /api/receipts/[id]" && s.kind == "route"));
        assert!(x
            .edges
            .iter()
            .any(|e| e.kind == "handles" && e.target == "POST"));
        let mut p = Extraction::default();
        next_routes("apps/web/src/app/receipts/page.tsx", &roots, &mut p);
        assert!(p.symbols.iter().any(|s| s.name == "PAGE /receipts"));
        let mut q = Extraction::default();
        next_routes("apps/web/pages/api/hello.ts", &roots, &mut q);
        assert!(q.symbols.iter().any(|s| s.name == "ANY /api/hello"));
        let mut none = Extraction::default();
        next_routes("backend/app/page.tsx", &roots, &mut none);
        assert!(none.symbols.is_empty(), "not under a Next.js project");
    }
}
