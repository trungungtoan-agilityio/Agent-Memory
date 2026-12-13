//! GitHub pull requests and issues into the history, against a fake API.

use agent_memory::memory::github::{sync, GitHub};
use agent_memory::memory::history::{History, ItemDraft, Where};
use agent_memory::memory::store::Store;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

type Routes = Arc<Mutex<Vec<(String, Value)>>>;

/// Answers GET requests whose path contains a key; records the paths and auth headers.
fn fake_github(routes: Routes) -> (String, Arc<Mutex<Vec<String>>>) {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for req in server.incoming_requests() {
            let auth = req
                .headers()
                .iter()
                .find(|h| h.field.equiv("authorization"))
                .map(|h| h.value.to_string())
                .unwrap_or_default();
            log.lock().unwrap().push(format!("{} {auth}", req.url()));
            let body = routes
                .lock()
                .unwrap()
                .iter()
                .find(|(k, _)| req.url().contains(k.as_str()))
                .map(|(_, v)| v.clone())
                .unwrap_or(json!([]));
            let _ = req.respond(tiny_http::Response::from_string(body.to_string()));
        }
    });
    (format!("http://127.0.0.1:{port}"), seen)
}

fn pr(n: i64, branch: &str, merged: bool, updated: &str, body: &str) -> Value {
    json!({ "number": n, "title": format!("PR {n}"), "html_url": format!("https://github.com/acme/shop/pull/{n}"),
            "head": { "ref": branch }, "merged_at": if merged { json!("2026-12-01T10:00:00Z") } else { Value::Null },
            "merge_commit_sha": "abc123", "updated_at": updated, "body": body, "labels": [] })
}

#[test]
fn merged_pull_requests_and_bug_issues_become_history() {
    let dir = std::env::temp_dir().join(format!("am-gh-{}", std::process::id()));
    let root = dir.join("shop");
    std::fs::create_dir_all(&root).unwrap();
    for args in [
        vec!["init", "-q"],
        vec![
            "remote",
            "add",
            "origin",
            "https://github.com/acme/shop.git",
        ],
    ] {
        assert!(std::process::Command::new("git")
            .args(&args)
            .current_dir(&root)
            .status()
            .unwrap()
            .success());
    }
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let store = Store::open(&home.join("m.db")).unwrap();
    let h = History::new(&store.db);
    let repo = agent_memory::code::git::repo_id(&root);
    let feature = h
        .create(
            &repo,
            &ItemDraft {
                kind: "feature".into(),
                title: "Receipt PDF".into(),
                status: "in_progress".into(),
                summary: String::new(),
                feature: None,
                details: json!({}),
                files: vec![],
            },
            &Where {
                branch: Some("feat/ABC-7-receipts-pdf".into()),
                ..Default::default()
            },
            1,
        )
        .unwrap();

    let routes: Routes = Arc::new(Mutex::new(vec![
        ("/pulls".into(), json!([
            pr(14, "feat/abandoned", false, "2026-12-03T00:00:00Z", ""),
            pr(13, "fix/rounding", true, "2026-12-02T00:00:00Z", "Round per line.\n\nDetails with token ghp_abcdefghijklmnopqrstuvwxyz0123456789AB"),
            pr(12, "feat/ABC-7-receipts-pdf", true, "2026-12-01T00:00:00Z", "Export receipts as PDF. Fixes #8"),
        ])),
        ("/issues".into(), json!([
            { "number": 8, "title": "PDF total wrong", "state": "open", "state_reason": null, "updated_at": "2026-12-01T00:00:00Z", "created_at": "2026-11-01T00:00:00Z", "html_url": "https://github.com/acme/shop/issues/8", "body": "Total is off by 1đ." },
            { "number": 9, "title": "Dark mode", "state": "closed", "state_reason": "not_planned", "updated_at": "2026-12-01T00:00:00Z", "created_at": "2026-11-01T00:00:00Z", "html_url": "x", "body": "" },
            { "number": 15, "title": "A PR", "pull_request": {}, "state": "open", "updated_at": "2026-12-01T00:00:00Z" }
        ])),
    ]));
    let (api, seen) = fake_github(routes.clone());
    let gh = GitHub::with(&api, "t0k", "acme", "shop");
    let r = sync(&h, &root, &gh, &home, &["bug".to_string()], 100).unwrap();
    assert_eq!(
        (
            r.pull_requests,
            r.items_merged,
            r.items_recorded,
            r.issues_new
        ),
        (2, 1, 1, 2)
    );
    assert!(seen
        .lock()
        .unwrap()
        .iter()
        .all(|s| s.ends_with("Bearer t0k")));
    // the branch's feature is merged, with the PR and the ticket in its steps
    let f = h.get(feature).unwrap();
    assert_eq!(f.status, "merged");
    assert!(h
        .steps(feature)
        .iter()
        .any(|s| s.note.contains("[PR #12] merged") && s.note.contains("ticket ABC-7")));
    // a fix branch with no item becomes a fixed bug; secrets in the body are scrubbed
    let all = h.all(&repo);
    let fix = all.iter().find(|i| i.title == "PR 13").unwrap();
    assert_eq!(
        (fix.kind.as_str(), fix.status.as_str(), fix.summary.as_str()),
        ("bug", "fixed", "Round per line.")
    );
    assert!(!format!("{all:?}").contains("ghp_"));
    // issues: open and won't-fix bugs; pull requests listed as issues are skipped
    let i8 = all
        .iter()
        .find(|i| i.title == "#8 PDF total wrong")
        .unwrap();
    assert_eq!(i8.status, "open");
    assert_eq!(i8.details["symptom"], "Total is off by 1đ.");
    assert_eq!(
        all.iter()
            .find(|i| i.title == "#9 Dark mode")
            .unwrap()
            .status,
        "wontfix"
    );
    assert!(!all.iter().any(|i| i.title.contains("A PR")));

    // later: the issue is closed; nothing is recorded twice
    routes.lock().unwrap()[1].1 = json!([{ "number": 8, "title": "PDF total wrong", "state": "closed", "state_reason": "completed", "updated_at": "2026-12-05T00:00:00Z", "created_at": "2026-11-01T00:00:00Z", "html_url": "x", "body": "" }]);
    let again = sync(&h, &root, &gh, &home, &["bug".to_string()], 200).unwrap();
    assert_eq!(
        (again.pull_requests, again.issues_new, again.issues_changed),
        (0, 0, 1)
    );
    assert_eq!(h.all(&repo).len(), all.len());
    let i8 = h
        .all(&repo)
        .into_iter()
        .find(|i| i.title.starts_with("#8 "))
        .unwrap();
    assert_eq!(i8.status, "fixed");
    assert!(seen
        .lock()
        .unwrap()
        .iter()
        .any(|s| s.contains("since=2026-12-01T00:00:00Z")));
}
