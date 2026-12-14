//! DevOps files, read line by line (no grammar needed): environment
//! variables and where they are defined, Dockerfiles, docker compose,
//! Kubernetes manifests, GitHub Actions workflows, Terraform, OpenAPI specs.
//!
//! Symbols: `env` (a variable a file defines), `service` (compose),
//! `resource` (Kubernetes, Terraform), `job` (CI), `variable`/`module`
//! (Terraform), `route` (OpenAPI paths). Edges: `env` (a variable used),
//! `uses` (an image, a secret, a module, a Terraform reference), `import`
//! (a Terraform module source).

use super::extract::{Edge, Extraction, Symbol};
use regex::Regex;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Infra {
    DotEnv,
    Dockerfile,
    Yaml,
    Terraform,
}

struct Out {
    x: Extraction,
}

impl Out {
    fn sym(&mut self, name: &str, kind: &str, line: usize, end: usize, sig: &str) -> usize {
        self.x.symbols.push(Symbol {
            parent: None,
            name: name.into(),
            qualname: name.into(),
            kind: kind.into(),
            exported: true,
            start: line,
            end: end.max(line),
            signature: sig.trim().chars().take(200).collect(),
            doc: String::new(),
        });
        self.x.symbols.len() - 1
    }
    fn edge(
        &mut self,
        from: Option<usize>,
        kind: &str,
        target: &str,
        line: usize,
        module: Option<String>,
    ) {
        if !target.is_empty() {
            self.x.edges.push(Edge {
                from,
                kind: kind.into(),
                target: target.into(),
                module,
                line,
            });
        }
    }
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("regex"))
}

/// `${VAR}`, `$VAR`, `${{ secrets.VAR }}`, `${{ vars.VAR }}`, `${{ env.VAR }}`.
fn env_refs(line: &str) -> Vec<String> {
    static A: OnceLock<Regex> = OnceLock::new();
    static B: OnceLock<Regex> = OnceLock::new();
    let mut out: Vec<String> = re(
        &A,
        r"\$\{\{\s*(?:secrets|vars|env)\.([A-Za-z_][A-Za-z0-9_]*)\s*\}\}",
    )
    .captures_iter(line)
    .map(|c| c[1].to_string())
    .collect();
    let without_gha = re(
        &A,
        r"\$\{\{\s*(?:secrets|vars|env)\.([A-Za-z_][A-Za-z0-9_]*)\s*\}\}",
    )
    .replace_all(line, "");
    out.extend(
        re(&B, r"\$\{?([A-Z][A-Z0-9_]{2,})")
            .captures_iter(&without_gha)
            .map(|c| c[1].to_string()),
    );
    out.dedup();
    out
}

fn indent(l: &str) -> usize {
    l.len() - l.trim_start().len()
}

fn key_of(l: &str) -> Option<&str> {
    let t = l.trim_start().trim_start_matches("- ");
    let (k, _) = t.split_once(':')?;
    let k = k.trim().trim_matches(['"', '\'']);
    (!k.is_empty() && !k.contains(' ') && !k.starts_with('#')).then_some(k)
}

fn value_of(l: &str) -> &str {
    l.split_once(':')
        .map(|(_, v)| v.trim().trim_matches(['"', '\'']))
        .unwrap_or("")
}

fn dotenv(o: &mut Out, text: &str) {
    for (i, l) in text.lines().enumerate() {
        let t = l.trim().trim_start_matches("export ").trim();
        if t.starts_with('#') {
            continue;
        }
        if let Some((k, _)) = t.split_once('=') {
            let k = k.trim();
            if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                // the name only: example files may still hold real values
                o.sym(k, "env", i + 1, i + 1, &format!("{k}="));
            }
        }
    }
}

fn dockerfile(o: &mut Out, text: &str) {
    for (i, l) in text.lines().enumerate() {
        let t = l.trim();
        let (cmd, rest) = t.split_once(char::is_whitespace).unwrap_or((t, ""));
        match cmd.to_ascii_uppercase().as_str() {
            "FROM" => {
                let image = rest
                    .split_whitespace()
                    .find(|w| !w.starts_with("--"))
                    .unwrap_or("");
                o.edge(None, "uses", image, i + 1, None);
            }
            "ENV" | "ARG" => {
                let first = rest.split_whitespace().next().unwrap_or("");
                let name = first.split('=').next().unwrap_or("");
                if !name.is_empty() {
                    o.sym(
                        name,
                        "env",
                        i + 1,
                        i + 1,
                        &format!("{} {name}", cmd.to_ascii_uppercase()),
                    );
                }
            }
            _ => {}
        }
        for v in env_refs(t) {
            o.edge(None, "env", &v, i + 1, None);
        }
    }
}

fn yaml(o: &mut Out, text: &str) {
    let lines: Vec<&str> = text.lines().collect();
    let top: Vec<(usize, &str)> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| indent(l) == 0)
        .filter_map(|(i, l)| key_of(l).map(|k| (i, k)))
        .collect();
    let has = |k: &str| top.iter().any(|(_, t)| *t == k);
    let end_of = |start: usize, ind: usize| -> usize {
        let mut e = start;
        for (j, l) in lines.iter().enumerate().skip(start + 1) {
            if !l.trim().is_empty() && indent(l) <= ind && !l.trim_start().starts_with('#') {
                break;
            }
            e = j;
        }
        e + 1
    };
    // children of a top-level key (2 spaces or the first indent seen)
    let children = |key: &str| -> Vec<(usize, String, usize)> {
        let Some(&(at, _)) = top.iter().find(|(_, k)| *k == key) else {
            return Vec::new();
        };
        let end = end_of(at, 0);
        let mut ind = None;
        let mut out = Vec::new();
        for (j, l) in lines.iter().enumerate().take(end).skip(at + 1) {
            if l.trim().is_empty() || l.trim_start().starts_with('#') {
                continue;
            }
            let d = indent(l);
            let first = *ind.get_or_insert(d);
            if d == first {
                if let Some(k) = key_of(l) {
                    out.push((j, k.to_string(), end_of(j, d)));
                }
            }
        }
        out
    };
    // OpenAPI: paths → routes
    if has("openapi") || has("swagger") {
        for (j, path, end) in children("paths") {
            let d = indent(lines[j]);
            for (k, l) in lines.iter().enumerate().take(end).skip(j + 1) {
                if let Some(m) = key_of(l) {
                    let m = m.to_ascii_lowercase();
                    if indent(l) > d
                        && ["get", "post", "put", "patch", "delete", "head", "options"]
                            .contains(&m.as_str())
                    {
                        o.sym(
                            &format!("{} {path}", m.to_uppercase()),
                            "route",
                            k + 1,
                            k + 1,
                            &format!("OpenAPI {} {path}", m.to_uppercase()),
                        );
                    }
                }
            }
        }
        return;
    }
    // compose services, CI jobs
    let mut scopes: Vec<(usize, usize, usize)> = Vec::new(); // (symbol, start line, end line)
    if has("services") {
        for (j, name, end) in children("services") {
            let s = o.sym(&name, "service", j + 1, end, &format!("service {name}"));
            scopes.push((s, j, end));
        }
    }
    if has("jobs") {
        for (j, name, end) in children("jobs") {
            let s = o.sym(&name, "job", j + 1, end, &format!("job {name}"));
            scopes.push((s, j, end));
        }
    }
    // Kubernetes: one resource per document
    let mut doc_start = 0;
    for (i, l) in lines
        .iter()
        .enumerate()
        .chain(std::iter::once((lines.len(), &"---")))
    {
        if l.trim() == "---" || i == lines.len() {
            let doc = &lines[doc_start..i];
            let kind = doc
                .iter()
                .find(|l| indent(l) == 0 && key_of(l) == Some("kind"))
                .map(|l| value_of(l).to_string());
            let api = doc
                .iter()
                .any(|l| indent(l) == 0 && key_of(l) == Some("apiVersion"));
            let name = doc
                .iter()
                .position(|l| indent(l) == 0 && key_of(l) == Some("metadata"))
                .and_then(|m| {
                    doc.iter()
                        .skip(m + 1)
                        .take_while(|l| l.trim().is_empty() || indent(l) > 0)
                        .find(|l| key_of(l) == Some("name"))
                        .map(|l| value_of(l).to_string())
                });
            if let (true, Some(kind), Some(name)) = (api, kind, name) {
                let s = o.sym(
                    &format!("{kind}/{name}"),
                    "resource",
                    doc_start + 1,
                    i,
                    &format!("{kind} {name}"),
                );
                scopes.push((s, doc_start, i));
            }
            doc_start = i + 1;
        }
    }
    let scope_at = |line: usize| {
        scopes
            .iter()
            .filter(|(_, s, e)| line >= *s && line < *e)
            .min_by_key(|(_, s, e)| e - s)
            .map(|(i, _, _)| *i)
    };
    // env definitions and uses, images, secrets
    let mut env_block: Option<usize> = None;
    for (i, l) in lines.iter().enumerate() {
        let t = l.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let d = indent(l);
        if let Some(b) = env_block {
            if d <= b && !t.starts_with("- ") || d < b {
                env_block = None;
            }
        }
        let key = key_of(l);
        if matches!(key, Some("env") | Some("environment")) && value_of(l).is_empty() {
            env_block = Some(d);
            continue;
        }
        let from = scope_at(i);
        if let Some(b) = env_block {
            if d > b || (t.starts_with("- ") && d >= b) {
                // `- NAME=value`, `NAME: value`, k8s `- name: NAME`
                let item = t.trim_start_matches("- ");
                let name = if let Some(v) = item.strip_prefix("name:") {
                    Some(v.trim().trim_matches(['"', '\'']).to_string())
                } else if let Some((k, _)) = item.split_once('=') {
                    Some(k.trim().to_string())
                } else if !item.starts_with("value") && !item.starts_with("valueFrom") {
                    key.filter(|k| {
                        k.chars()
                            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                            && k.chars().any(|c| c.is_ascii_uppercase())
                    })
                    .map(String::from)
                } else {
                    None
                };
                if let Some(n) = name.filter(|n| {
                    !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                }) {
                    let s = o.sym(&n, "env", i + 1, i + 1, t);
                    if let Some(f) = from {
                        o.x.edges.push(Edge {
                            from: Some(f),
                            kind: "defines".into(),
                            target: n.clone(),
                            module: None,
                            line: i + 1,
                        });
                        let _ = s;
                    }
                }
            }
        }
        match key {
            Some("image") => o.edge(from, "uses", value_of(l), i + 1, None),
            Some("uses") if !value_of(l).is_empty() => {
                o.edge(from, "uses", value_of(l), i + 1, None)
            }
            _ => {}
        }
        if t.contains("secretKeyRef")
            || t.contains("configMapKeyRef")
            || t.contains("secretRef")
            || t.contains("configMapRef")
        {
            if let Some(n) = lines
                .iter()
                .skip(i + 1)
                .take(3)
                .find(|x| key_of(x) == Some("name"))
            {
                o.edge(from, "uses", value_of(n), i + 1, None);
            }
        }
        for v in env_refs(t) {
            o.edge(from, "env", &v, i + 1, None);
        }
    }
}

fn terraform(o: &mut Out, text: &str) {
    static BLOCK: OnceLock<Regex> = OnceLock::new();
    static REF: OnceLock<Regex> = OnceLock::new();
    let block = re(
        &BLOCK,
        r#"^(resource|data|module|variable|output|locals|provider)\s*(?:"([^"]+)")?\s*(?:"([^"]+)")?\s*\{"#,
    );
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let t = lines[i].trim();
        let Some(c) = block.captures(t) else {
            i += 1;
            continue;
        };
        // the block's end: braces balanced
        let mut depth = 0i32;
        let mut end = i;
        for (j, l) in lines.iter().enumerate().skip(i) {
            depth += l.matches('{').count() as i32 - l.matches('}').count() as i32;
            end = j;
            if depth <= 0 {
                break;
            }
        }
        let kind = &c[1];
        let a = c.get(2).map(|m| m.as_str()).unwrap_or("");
        let b = c.get(3).map(|m| m.as_str()).unwrap_or("");
        let (name, skind) = match kind {
            "resource" => (format!("{a}.{b}"), "resource"),
            "data" => (format!("data.{a}.{b}"), "resource"),
            "module" => (format!("module.{a}"), "module"),
            "variable" => (format!("var.{a}"), "variable"),
            "output" => (format!("output.{a}"), "variable"),
            _ => {
                i = end + 1;
                continue;
            }
        };
        let s = o.sym(&name, skind, i + 1, end + 1, t.trim_end_matches('{'));
        for (j, l) in lines.iter().enumerate().take(end + 1).skip(i + 1) {
            let lt = l.trim();
            if kind == "module" && lt.starts_with("source") {
                let src = value_of(&lt.replacen('=', ":", 1)).to_string();
                if src.starts_with('.') {
                    o.edge(Some(s), "import", "*", j + 1, Some(src));
                } else {
                    o.edge(Some(s), "uses", &src, j + 1, None);
                }
            }
            for r in re(&REF, r"\b(var|module|data|local)\.([A-Za-z0-9_-]+)(?:\.([A-Za-z0-9_-]+))?|\b([a-z][a-z0-9]*_[a-z0-9_]+)\.([A-Za-z0-9_-]+)\.").captures_iter(lt) {
                let target = match (r.get(1), r.get(4)) {
                    (Some(k), _) if k.as_str() == "data" => format!("data.{}.{}", &r[2], r.get(3).map(|m| m.as_str()).unwrap_or("")),
                    (Some(k), _) if k.as_str() == "local" => continue,
                    (Some(k), _) => format!("{}.{}", k.as_str(), &r[2]),
                    (None, Some(t)) => format!("{}.{}", t.as_str(), &r[5]),
                    _ => continue,
                };
                o.edge(Some(s), "uses", &target, j + 1, None);
            }
            for v in env_refs(lt) {
                o.edge(Some(s), "env", &v, j + 1, None);
            }
        }
        i = end + 1;
    }
}

/// Extract an infra file of this kind.
pub fn extract_infra(kind: Infra, text: &[u8]) -> Extraction {
    let text = String::from_utf8_lossy(text);
    let mut o = Out {
        x: Extraction::default(),
    };
    match kind {
        Infra::DotEnv => dotenv(&mut o, &text),
        Infra::Dockerfile => dockerfile(&mut o, &text),
        Infra::Yaml => yaml(&mut o, &text),
        Infra::Terraform => terraform(&mut o, &text),
    }
    o.x
}

/// Which infra file a path is, if any (only YAML that looks like infra or an API spec).
pub fn infra_for(path: &str) -> Option<Infra> {
    let file = path.rsplit('/').next().unwrap_or(path);
    let lower = file.to_ascii_lowercase();
    // examples only (.env.example, .env-template, .env.local.sample, example.env); never a real .env
    let example = ["example", "sample", "template", "defaults", "dist"]
        .iter()
        .any(|s| lower.contains(s));
    if example
        && (lower.starts_with(".env") || lower.ends_with(".env") || lower.starts_with("env."))
    {
        return Some(Infra::DotEnv);
    }
    if lower == "dockerfile"
        || lower.starts_with("dockerfile.")
        || lower.ends_with(".dockerfile")
        || lower == "containerfile"
    {
        return Some(Infra::Dockerfile);
    }
    if lower.ends_with(".tf") {
        return Some(Infra::Terraform);
    }
    if lower.ends_with(".yml") || lower.ends_with(".yaml") {
        let dirs: Vec<&str> = path.split('/').collect();
        let in_dir = |names: &[&str]| {
            dirs[..dirs.len() - 1]
                .iter()
                .any(|d| names.contains(&d.to_ascii_lowercase().as_str()))
        };
        let infra_dir = in_dir(&[
            "k8s",
            "kubernetes",
            "helm",
            "charts",
            "deploy",
            "deployment",
            "deployments",
            "manifests",
            "infra",
            "ops",
            ".circleci",
            "kustomize",
            "argocd",
        ]);
        let workflow = path.contains(".github/workflows/");
        let named = lower.contains("compose")
            || lower.starts_with("openapi")
            || lower.starts_with("swagger")
            || matches!(
                lower.as_str(),
                ".gitlab-ci.yml"
                    | "bitbucket-pipelines.yml"
                    | "azure-pipelines.yml"
                    | "cloudbuild.yaml"
                    | "app.yaml"
                    | "serverless.yml"
            );
        if infra_dir || workflow || named {
            return Some(Infra::Yaml);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(x: &Extraction, kind: &str) -> Vec<String> {
        x.symbols
            .iter()
            .filter(|s| s.kind == kind)
            .map(|s| s.name.clone())
            .collect()
    }
    fn edges(x: &Extraction, kind: &str) -> Vec<String> {
        x.edges
            .iter()
            .filter(|e| e.kind == kind)
            .map(|e| e.target.clone())
            .collect()
    }

    #[test]
    fn picks_infra_files() {
        assert_eq!(infra_for("apps/api/.env.example"), Some(Infra::DotEnv));
        assert_eq!(infra_for("apps/api/.env"), None, "never the real .env");
        assert_eq!(infra_for("apps/api/.env.local"), None);
        assert_eq!(infra_for("apps/api/.env-template"), Some(Infra::DotEnv));
        assert_eq!(infra_for("apps/web/.env-example"), Some(Infra::DotEnv));
        assert_eq!(infra_for("example.env"), Some(Infra::DotEnv));
        assert_eq!(infra_for("Dockerfile"), Some(Infra::Dockerfile));
        assert_eq!(infra_for("docker/api.Dockerfile"), Some(Infra::Dockerfile));
        assert_eq!(infra_for("infra/main.tf"), Some(Infra::Terraform));
        assert_eq!(infra_for(".github/workflows/ci.yml"), Some(Infra::Yaml));
        assert_eq!(infra_for("docker-compose.yml"), Some(Infra::Yaml));
        assert_eq!(infra_for("k8s/api/deployment.yaml"), Some(Infra::Yaml));
        assert_eq!(infra_for("docs/openapi.yaml"), Some(Infra::Yaml));
        assert_eq!(infra_for("locales/vi.yml"), None);
    }

    #[test]
    fn dotenv_docker_compose_k8s_actions_terraform_openapi() {
        let e = extract_infra(
            Infra::DotEnv,
            b"# db\nDATABASE_URL=postgres://u:p@h/db\nexport REDIS_URL=\n",
        );
        assert_eq!(names(&e, "env"), ["DATABASE_URL", "REDIS_URL"]);
        assert!(
            !format!("{e:?}").contains("postgres://"),
            "values are never kept"
        );

        let d = extract_infra(Infra::Dockerfile, b"FROM --platform=linux/amd64 node:20-alpine AS build\nARG NPM_TOKEN\nENV PORT=3000 NODE_ENV=production\nRUN echo $SENTRY_DSN\n");
        assert_eq!(names(&d, "env"), ["NPM_TOKEN", "PORT"]);
        assert_eq!(edges(&d, "uses"), ["node:20-alpine"]);
        assert_eq!(edges(&d, "env"), ["SENTRY_DSN"]);

        let c = extract_infra(Infra::Yaml, b"services:\n  api:\n    image: shop/api:1\n    environment:\n      - DATABASE_URL=postgres://db\n      REDIS_URL: redis://r\n  db:\n    image: postgres:16\n    environment:\n      POSTGRES_PASSWORD: ${DB_PASSWORD}\n");
        assert_eq!(names(&c, "service"), ["api", "db"]);
        assert_eq!(
            names(&c, "env"),
            ["DATABASE_URL", "REDIS_URL", "POSTGRES_PASSWORD"]
        );
        assert_eq!(edges(&c, "uses"), ["shop/api:1", "postgres:16"]);
        assert_eq!(edges(&c, "env"), ["DB_PASSWORD"]);
        let def = c
            .edges
            .iter()
            .find(|e| e.kind == "defines" && e.target == "REDIS_URL")
            .unwrap();
        assert_eq!(c.symbols[def.from.unwrap()].name, "api");

        let k = extract_infra(Infra::Yaml, b"apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: api\nspec:\n  template:\n    spec:\n      containers:\n        - name: api\n          image: ghcr.io/acme/api:1\n          env:\n            - name: DATABASE_URL\n              valueFrom:\n                secretKeyRef:\n                  name: db-secret\n                  key: url\n---\napiVersion: v1\nkind: Service\nmetadata:\n  name: api\n");
        assert_eq!(names(&k, "resource"), ["Deployment/api", "Service/api"]);
        assert_eq!(names(&k, "env"), ["DATABASE_URL"]);
        assert!(edges(&k, "uses").contains(&"db-secret".to_string()));

        let g = extract_infra(Infra::Yaml, b"on: push\njobs:\n  deploy:\n    runs-on: ubuntu-latest\n    env:\n      API_URL: ${{ vars.API_URL }}\n    steps:\n      - uses: actions/checkout@v4\n      - run: deploy --token ${{ secrets.DEPLOY_TOKEN }}\n");
        assert_eq!(names(&g, "job"), ["deploy"]);
        assert_eq!(names(&g, "env"), ["API_URL"]);
        assert!(
            edges(&g, "env").contains(&"DEPLOY_TOKEN".to_string())
                && edges(&g, "env").contains(&"API_URL".to_string())
        );
        assert_eq!(edges(&g, "uses"), ["actions/checkout@v4"]);

        let t = extract_infra(Infra::Terraform, b"variable \"db_password\" {\n  type = string\n}\nmodule \"network\" {\n  source = \"./modules/network\"\n}\nresource \"aws_db_instance\" \"main\" {\n  password = var.db_password\n  subnet_ids = module.network.private_subnets\n}\nresource \"aws_ecs_service\" \"api\" {\n  depends_on = [aws_db_instance.main]\n  db = aws_db_instance.main.address\n}\n");
        assert_eq!(
            names(&t, "resource"),
            ["aws_db_instance.main", "aws_ecs_service.api"]
        );
        assert_eq!(names(&t, "variable"), ["var.db_password"]);
        assert_eq!(names(&t, "module"), ["module.network"]);
        let uses = edges(&t, "uses");
        assert!(
            uses.contains(&"var.db_password".to_string())
                && uses.contains(&"module.network".to_string())
                && uses.contains(&"aws_db_instance.main".to_string()),
            "{uses:?}"
        );
        assert!(t
            .edges
            .iter()
            .any(|e| e.kind == "import" && e.module.as_deref() == Some("./modules/network")));

        let s = extract_infra(Infra::Yaml, b"openapi: 3.0.0\npaths:\n  /receipts/{id}:\n    get:\n      summary: x\n    delete:\n      summary: y\n  /receipts:\n    post: {}\n");
        assert_eq!(
            names(&s, "route"),
            [
                "GET /receipts/{id}",
                "DELETE /receipts/{id}",
                "POST /receipts"
            ]
        );
    }
}
