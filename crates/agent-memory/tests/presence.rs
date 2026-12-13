//! Presence across machines through a shared remote (a bare repository here).

use agent_memory::memory::presence::{
    fetch, format, others_on, publish, read, Presence, Work, STALE_MS,
};
use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn work(path: &str, kind: &str, at: i64) -> Work {
    Work {
        path: path.into(),
        kind: kind.into(),
        note: None,
        branch: Some("feat/x".into()),
        at,
    }
}

#[test]
fn two_machines_see_each_other_without_touching_their_checkouts() {
    let base = std::env::temp_dir().join(format!("am-presence-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    git(&base, &["init", "-q", "--bare", "origin.git"]);
    git(&base, &["clone", "-q", "origin.git", "seed"]);
    let seed = base.join("seed");
    std::fs::write(seed.join("a.ts"), "export const a = 1;\n").unwrap();
    git(&seed, &["add", "-A"]);
    git(&seed, &["commit", "-qm", "init"]);
    git(&seed, &["push", "-q", "origin", "HEAD:main"]);
    git(&base, &["clone", "-q", "-b", "main", "origin.git", "alice"]);
    git(&base, &["clone", "-q", "-b", "main", "origin.git", "bob"]);
    let (alice, bob) = (base.join("alice"), base.join("bob"));
    git(&bob, &["checkout", "-q", "-b", "feat/bob"]);
    std::fs::write(bob.join("wip.ts"), "uncommitted\n").unwrap();

    let now = 10 * STALE_MS;
    let a = Presence {
        id: "aaaa".into(),
        who: "Alice".into(),
        updated_at: now,
        work: vec![work("src/receipt.ts", "edit", now - 60_000)],
    };
    publish(&alice, &a, now).unwrap();
    // Bob has not fetched; publishing builds on Alice's commit instead of overwriting it
    let b = Presence {
        id: "bbbb".into(),
        who: "Bob".into(),
        updated_at: now,
        work: vec![
            work("src/receipt.ts", "claim", now - 3 * STALE_MS),
            work("src/old.ts", "edit", now - 3 * STALE_MS),
        ],
    };
    publish(&bob, &b, now).unwrap();
    fetch(&alice).unwrap();
    let seen = read(&alice, now);
    assert_eq!(seen.len(), 2);
    let bob_seen = seen.iter().find(|p| p.who == "Bob").unwrap();
    assert_eq!(
        bob_seen.work.len(),
        1,
        "a stale edit is dropped, a claim is kept"
    );
    let hits = others_on(&seen, "aaaa", "src/receipt.ts");
    assert_eq!(hits.len(), 1);
    assert_eq!(
        (hits[0].0.who.as_str(), hits[0].1.kind.as_str()),
        ("Bob", "claim")
    );
    assert!(format(&seen, "aaaa", now).contains("## Bob"));
    assert!(!format(&seen, "aaaa", now).contains("## Alice"));
    // Alice updates her file: one file per machine, Bob's stays
    publish(
        &alice,
        &Presence {
            work: vec![],
            ..a.clone()
        },
        now + 1000,
    )
    .unwrap();
    fetch(&bob).unwrap();
    let names = git(&bob, &["ls-tree", "--name-only", "refs/agentmem/presence"]);
    assert_eq!(
        names.lines().collect::<Vec<_>>(),
        ["aaaa.json", "bbbb.json"]
    );
    // checkouts untouched
    assert_eq!(git(&bob, &["branch", "--show-current"]), "feat/bob");
    assert!(git(&bob, &["status", "--porcelain"]).contains("?? wip.ts"));
    assert_eq!(git(&alice, &["branch", "--show-current"]), "main");
    assert!(git(&alice, &["status", "--porcelain"]).is_empty());
    assert!(git(
        &base.join("origin.git"),
        &["branch", "--list", "agentmem/presence"]
    )
    .contains("agentmem/presence"));
}
