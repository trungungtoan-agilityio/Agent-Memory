//! The local worker's HTTP side (127.0.0.1 only): hook events, code tools,
//! the JSON API and the viewer. Same routes as `src/worker/server.ts`.

use super::ingest::{BadPayload, Ingest};
use crate::code::tools::run_code_tool;
use crate::memory::store::{SearchOptions, OBSERVATION_TYPES};
use serde_json::{json, Value};
use std::io::Read;
use std::sync::Arc;
use tiny_http::{Header, Method, Request, Response, Server};

const VIEWER: &str = include_str!("../../../../viewer/index.html");
const MAX_BODY: usize = 5 * 1024 * 1024;

struct HttpError(u16, String);

impl From<BadPayload> for HttpError {
    fn from(b: BadPayload) -> Self {
        HttpError(400, format!("bad payload: {}", b.0))
    }
}

fn query_params(url: &str) -> Vec<(String, String)> {
    let Some((_, q)) = url.split_once('?') else {
        return Vec::new();
    };
    q.split('&')
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (decode(k), decode(v))
        })
        .collect()
}

fn decode(s: &str) -> String {
    let bytes = s.replace('+', " ").into_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(b) = u8::from_str_radix(&String::from_utf8_lossy(&bytes[i + 1..i + 3]), 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn int_param(params: &[(String, String)], key: &str, default: i64, max: i64) -> i64 {
    params
        .iter()
        .find(|(k, _)| k == key)
        .and_then(|(_, v)| v.parse::<i64>().ok())
        .filter(|n| *n > 0)
        .map(|n| n.min(max))
        .unwrap_or(default)
}

fn param<'a>(params: &'a [(String, String)], key: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.is_empty())
}

fn read_json(req: &mut Request) -> Result<Value, HttpError> {
    let mut body = Vec::new();
    req.as_reader()
        .take(MAX_BODY as u64 + 1)
        .read_to_end(&mut body)
        .map_err(|e| HttpError(400, e.to_string()))?;
    if body.len() > MAX_BODY {
        return Err(HttpError(413, "body too large".into()));
    }
    if body.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice(&body).map_err(|_| HttpError(400, "body is not JSON".into()))
}

fn header<'r>(req: &'r Request, name: &str) -> Option<&'r str> {
    req.headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str())
}

/// Who may call (#27): only local hosts; no cross-site page; every route but the
/// health check and the static viewer page needs the token; POST bodies are JSON.
fn check(req: &Request, path: &str, token: Option<&str>) -> Result<(), HttpError> {
    let local = |v: &str| {
        let v = v.trim_start_matches("http://");
        v.starts_with("127.0.0.1:")
            || v.starts_with("localhost:")
            || v == "127.0.0.1"
            || v == "localhost"
    };
    if !header(req, "host").is_some_and(local) {
        return Err(HttpError(403, "bad host".into()));
    }
    if header(req, "origin").is_some_and(|o| !local(o)) {
        return Err(HttpError(403, "cross-origin requests are refused".into()));
    }
    let open = *req.method() == Method::Get && matches!(path, "/health" | "/" | "/index.html");
    if open {
        return Ok(());
    }
    if let Some(t) = token {
        let ok = header(req, crate::auth::HEADER).is_some_and(|h| crate::auth::same(h.trim(), t));
        if !ok {
            return Err(HttpError(401, "missing or wrong token".into()));
        }
    }
    if *req.method() == Method::Post
        && !header(req, "content-type")
            .is_some_and(|c| c.to_ascii_lowercase().starts_with("application/json"))
    {
        return Err(HttpError(415, "JSON only".into()));
    }
    Ok(())
}

fn handle(
    ingest: &Arc<Ingest>,
    req: &mut Request,
    token: Option<&str>,
) -> Result<(String, &'static str), HttpError> {
    let url = req.url().to_string();
    let path = url.split('?').next().unwrap_or("/").to_string();
    check(req, &path, token)?;
    let params = query_params(&url);
    let method = req.method().clone();
    let ok = |v: Value| Ok((v.to_string(), "application/json"));
    match (&method, path.as_str()) {
        (Method::Get, "/" | "/index.html") => Ok((VIEWER.to_string(), "text/html")),
        (Method::Get, "/health") => ok(
            json!({ "ok": true, "pid": std::process::id(), "impl": "rust", "compressing": ingest.compressing }),
        ),
        (Method::Post, "/events/session-start") => ok(ingest.session_start(&read_json(req)?)?),
        (Method::Post, "/events/prompt") => ok(ingest.prompt(&read_json(req)?)?),
        (Method::Post, "/events/tool") => ok(ingest.tool(&read_json(req)?)?),
        (Method::Post, "/events/pre-tool") => ok(ingest.pre_tool(&read_json(req)?)?),
        (Method::Post, "/events/stop") => ok(ingest.stop(&read_json(req)?)?),
        (Method::Post, "/events/session-end") => ok(ingest.session_end(&read_json(req)?)?),
        (Method::Post, "/api/process") => {
            ingest.processor.kick();
            ok(json!({ "started": true }))
        }
        (Method::Post, "/code/tool") => {
            let body = read_json(req)?;
            let (Some(cwd), Some(name)) = (body["cwd"].as_str(), body["name"].as_str()) else {
                return Err(HttpError(400, "cwd and name are required".into()));
            };
            let registry = ingest
                .registry
                .as_ref()
                .ok_or_else(|| HttpError(404, "no code map".into()))?;
            let tree = registry
                .get(std::path::Path::new(cwd))
                .ok_or_else(|| HttpError(404, "no working tree at cwd".into()))?;
            if name != "glossary" {
                registry.ensure_fresh(&tree, true);
            }
            let root = tree.root.clone();
            let history = |_c: &crate::code::service::CodeService, keys: &[String]| {
                ingest.history_text(&root, keys)
            };
            let mut code = tree.code.lock().unwrap();
            let text = run_code_tool(&mut code, name, &body["args"], Some(&history))
                .map_err(|e| HttpError(500, e))?;
            ok(json!({ "text": text }))
        }
        (Method::Get, "/api/stats") => {
            let s = ingest.store.lock().unwrap();
            ok(Value::Object(
                s.stats()
                    .into_iter()
                    .map(|(k, v)| (k.to_string(), v.into()))
                    .collect(),
            ))
        }
        (Method::Get, "/api/projects") => {
            let s = ingest.store.lock().unwrap();
            ok(Value::Array(
                s.list_projects()
                    .into_iter()
                    .map(|(p, n, o)| json!({ "project": p, "sessions": n, "observations": o }))
                    .collect(),
            ))
        }
        (Method::Get, "/api/sessions") => {
            let s = ingest.store.lock().unwrap();
            ok(serde_json::to_value(s.list_sessions(
                param(&params, "project"),
                int_param(&params, "limit", 50, 500),
            ))
            .unwrap_or_default())
        }
        (Method::Get, "/api/observations") => {
            let kind = param(&params, "type");
            if kind.is_some_and(|k| !OBSERVATION_TYPES.contains(&k)) {
                return Err(HttpError(400, "unknown type".into()));
            }
            let s = ingest.store.lock().unwrap();
            let o = SearchOptions {
                query: param(&params, "q"),
                project: param(&params, "project"),
                kind,
                limit: int_param(&params, "limit", 50, 500) as usize,
            };
            ok(serde_json::to_value(s.search_observations(&o)).unwrap_or_default())
        }
        (Method::Get, "/api/summaries") => {
            let s = ingest.store.lock().unwrap();
            let limit = int_param(&params, "limit", 20, 500);
            let list = match param(&params, "q") {
                Some(q) => s.search_summaries(q, param(&params, "project"), limit),
                None => s.recent_summaries(param(&params, "project"), limit),
            };
            ok(serde_json::to_value(list).unwrap_or_default())
        }
        (Method::Get, p) if p.starts_with("/api/sessions/") => {
            let id = decode(&p["/api/sessions/".len()..]);
            let s = ingest.store.lock().unwrap();
            let session = s
                .get_session(&id)
                .ok_or_else(|| HttpError(404, "no such session".into()))?;
            let summaries: Vec<_> = s
                .recent_summaries(Some(&session.project), 50)
                .into_iter()
                .filter(|x| x.session_id == id)
                .collect();
            ok(
                json!({ "session": session, "prompts": s.prompts_for(&id), "observations": s.observations_for_session(&id), "summaries": summaries }),
            )
        }
        _ => Err(HttpError(404, "not found".into())),
    }
}

fn respond(req: Request, status: u16, body: String, content_type: &str) {
    let header = Header::from_bytes("content-type", format!("{content_type}; charset=utf-8"))
        .expect("header");
    let no_store = Header::from_bytes("cache-control", "no-store").expect("header");
    let _ = req.respond(
        Response::from_string(body)
            .with_status_code(status)
            .with_header(header)
            .with_header(no_store),
    );
}

/// Serve until the process ends, with a few threads. With a token, every call
/// but the health check and the viewer page must carry it.
pub fn serve(server: Server, ingest: Arc<Ingest>, threads: usize, token: Option<String>) {
    let server = Arc::new(server);
    let handles: Vec<_> = (0..threads)
        .map(|i| {
            let (server, ingest, token) = (server.clone(), ingest.clone(), token.clone());
            std::thread::Builder::new()
                .name(format!("http-{i}"))
                .stack_size(64 * 1024 * 1024)
                .spawn(move || {
                    for mut req in server.incoming_requests() {
                        match handle(&ingest, &mut req, token.as_deref()) {
                            Ok((body, ct)) => respond(req, 200, body, ct),
                            Err(HttpError(code, msg)) => respond(
                                req,
                                code,
                                json!({ "error": msg }).to_string(),
                                "application/json",
                            ),
                        }
                    }
                })
                .expect("http thread")
        })
        .collect();
    for h in handles {
        let _ = h.join();
    }
}
