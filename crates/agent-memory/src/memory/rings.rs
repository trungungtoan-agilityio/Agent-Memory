//! Plan v5 step 5: the session-start context by rings, behind `context.rings`
//! (off by default; `build_context` stays the default).
//!
//! Picking only by "the work at hand" would lose the context of related work,
//! so the budget is shared between rings, each with a cap:
//!
//! - ring 0, always: pinned memory and open work (open work at most 20% of the budget);
//! - ring 1, this work: the last sessions on the current branch, items and
//!   observations made on it or in the features it touches (at most 40% of what is left);
//! - ring 2, related: decisions, bugs and notes of the features next to those in
//!   the code map (imports, calls, events, API calls, tests in either direction;
//!   at most 25% of what is left, plus what ring 1 did not use);
//! - ring 3, recent: the newest sessions and observations, like the default
//!   context. It gets the rest, so at least 35% of what is left after ring 0.
//!
//! Nothing is shown twice. With no branch work and no code map, rings 1 and 2
//! are empty and the context is the recent one.

use super::context::{
    context_header, estimate_tokens, render_item, render_observation, render_summary,
};
use super::history::{item_from, Item, DONE};
use super::store::{observation_from, summary_from, Observation, Store, Summary};
use crate::code::diff::default_base;
use crate::code::git::git;
use crate::code::service::CodeService;
use crate::config::ContextSettings;
use rusqlite::types::Value;
use rusqlite::Row;
use std::collections::HashSet;
use std::path::Path;

/// Share of the whole budget open work may take.
pub const OPEN_SHARE: f64 = 0.20;
/// Share of what is left after ring 0 that ring 1 (this work) may take.
pub const THIS_WORK_SHARE: f64 = 0.40;
/// Share of what is left after ring 0 that ring 2 (related) may take, plus what ring 1 left.
pub const RELATED_SHARE: f64 = 0.25;
/// Features of the current work at most (ring 1).
pub const MAX_WORK_FEATURES: usize = 5;

/// What the current work is about.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct Focus {
    /// The work branch; `None` on a default branch (it would mean "everything").
    pub branch: Option<String>,
    /// Features of the work (ring 1).
    pub features: Vec<String>,
    /// Features next to them in the code map (ring 2).
    pub related: Vec<String>,
}

impl Focus {
    pub fn is_empty(&self) -> bool {
        self.branch.is_none() && self.features.is_empty() && self.related.is_empty()
    }
}

/// One thing a context shows, for `context --compare`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Picked {
    /// 0 pinned/open, 1 this work, 2 related, 3 recent
    pub ring: u8,
    pub kind: &'static str,
    pub id: i64,
    pub feature: Option<String>,
    pub branch: Option<String>,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Selection {
    pub text: String,
    pub tokens: usize,
    pub picked: Vec<Picked>,
}

/// main, master, trunk, develop, dev and a detached HEAD are not "a work".
pub fn is_default_branch(branch: &str) -> bool {
    matches!(
        branch,
        "main" | "master" | "trunk" | "develop" | "development" | "dev" | "HEAD" | ""
    )
}

pub fn work_branch(branch: Option<String>) -> Option<String> {
    branch.filter(|b| !is_default_branch(b))
}

fn before_ms(before: Option<i64>) -> i64 {
    before.unwrap_or(i64::MAX)
}

fn rows<T>(
    store: &Store,
    sql: &str,
    args: Vec<Value>,
    f: impl FnMut(&Row) -> rusqlite::Result<T>,
) -> Vec<T> {
    store
        .db
        .prepare(sql)
        .and_then(|mut st| st.query_map(rusqlite::params_from_iter(args), f)?.collect())
        .unwrap_or_default()
}

fn obs_with_branch(r: &Row) -> rusqlite::Result<(Observation, Option<String>)> {
    Ok((observation_from(r)?, r.get("branch")?))
}

fn in_list(column: &str, n: usize) -> String {
    if n == 0 {
        "0".into()
    } else {
        format!("{column} IN ({})", vec!["?"; n].join(","))
    }
}

/// Features of the work on a branch, as memory knows it: items and observations
/// made on it, the most recent first.
pub fn branch_features(
    store: &Store,
    project: &str,
    branch: &str,
    before: Option<i64>,
) -> Vec<String> {
    let found: Vec<String> = rows(
        store,
        "SELECT feature FROM (
           SELECT feature, created_at AS at FROM observations
             WHERE project = ?1 AND branch = ?2 AND feature IS NOT NULL AND deleted_at IS NULL AND created_at < ?3
           UNION ALL
           SELECT feature, updated_at AS at FROM items
             WHERE repo_id = ?1 AND branch = ?2 AND feature IS NOT NULL AND deleted_at IS NULL AND created_at < ?3
         ) ORDER BY at DESC LIMIT 200",
        vec![
            project.to_string().into(),
            branch.to_string().into(),
            before_ms(before).into(),
        ],
        |r| r.get(0),
    );
    let mut out: Vec<String> = Vec::new();
    for f in found {
        if !out.contains(&f) {
            out.push(f);
        }
    }
    out
}

/// Files the branch changes: committed since the default branch, uncommitted
/// edits and new files. Repository-relative, at most 500.
pub fn changed_files(root: &Path) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let base = default_base(root);
    if let Some(mb) = git(root, &["merge-base", &base, "HEAD"]) {
        if let Some(t) = git(
            root,
            &[
                "-c",
                "core.quotePath=false",
                "diff",
                "--name-only",
                "--no-renames",
                mb.trim(),
            ],
        ) {
            out.extend(t.lines().map(str::to_string));
        }
    }
    if let Some(t) = git(
        root,
        &[
            "-c",
            "core.quotePath=false",
            "ls-files",
            "--others",
            "--exclude-standard",
        ],
    ) {
        out.extend(t.lines().map(str::to_string));
    }
    let mut seen = HashSet::new();
    out.retain(|p| !p.is_empty() && seen.insert(p.clone()));
    out.truncate(500);
    out
}

/// The focus from what is known: the branch, the features memory has for it,
/// and, with a code map, the features of the changed files and their neighbours.
pub fn make_focus(
    branch: Option<String>,
    from_memory: Vec<String>,
    code: Option<&CodeService>,
    changed: &[String],
    related: usize,
) -> Focus {
    let branch = work_branch(branch);
    let mut features: Vec<String> = Vec::new();
    let code = code.filter(|c| c.is_indexed());
    if let Some(c) = code {
        features.extend(c.features_of(changed));
    }
    for f in from_memory {
        if !features.contains(&f) {
            features.push(f);
        }
    }
    features.truncate(MAX_WORK_FEATURES);
    let related = code
        .map(|c| c.neighbor_features(&features, related))
        .unwrap_or_default();
    Focus {
        branch,
        features,
        related,
    }
}

struct Builder {
    total: usize,
    used: usize,
    parts: Vec<String>,
    picked: Vec<Picked>,
    shown: HashSet<(&'static str, i64)>,
}

struct Line {
    text: String,
    pick: Picked,
}

impl Builder {
    /// Adds the title and lines while they fit in the budget and `cap` more tokens.
    /// Returns the tokens it used.
    fn section(&mut self, title: &str, lines: Vec<Line>, cap: usize) -> usize {
        let lines: Vec<Line> = lines
            .into_iter()
            .filter(|l| !self.shown.contains(&(l.pick.kind, l.pick.id)))
            .collect();
        let start = self.used;
        let limit = self.total.min(start.saturating_add(cap));
        let fits = |used: usize, text: &str| used + estimate_tokens(text) < limit;
        if lines.is_empty() || !fits(self.used, title) {
            return 0;
        }
        self.used += estimate_tokens(title) + 1;
        self.parts.push(title.to_string());
        for l in lines {
            if self.shown.contains(&(l.pick.kind, l.pick.id)) {
                continue;
            }
            if !fits(self.used, &l.text) {
                break;
            }
            self.used += estimate_tokens(&l.text) + 1;
            self.parts.push(l.text);
            self.shown.insert((l.pick.kind, l.pick.id));
            self.picked.push(l.pick);
        }
        self.used - start
    }
}

fn obs_line(ring: u8, o: &Observation, branch: Option<String>) -> Line {
    Line {
        text: render_observation(o),
        pick: Picked {
            ring,
            kind: "observation",
            id: o.id,
            feature: o.feature.clone(),
            branch,
        },
    }
}

fn item_line(ring: u8, i: &Item) -> Line {
    Line {
        text: render_item(i),
        pick: Picked {
            ring,
            kind: "item",
            id: i.id,
            feature: i.feature.clone(),
            branch: i.branch.clone(),
        },
    }
}

fn summary_line(ring: u8, s: &Summary, branch: Option<String>) -> Line {
    Line {
        text: render_summary(s),
        pick: Picked {
            ring,
            kind: "summary",
            id: s.id,
            feature: None,
            branch,
        },
    }
}

fn summary_with_branch(r: &Row) -> rusqlite::Result<(Summary, Option<String>)> {
    Ok((summary_from(r)?, r.get("session_branch")?))
}

/// The memory context; `focus: None` is the default (recent) context, the same
/// text as `build_context`. `before` builds it as it was at that time (ms), for
/// `context --compare`.
pub fn select(
    store: &Store,
    project: &str,
    opts: &ContextSettings,
    focus: Option<&Focus>,
    before: Option<i64>,
) -> Selection {
    let p = || Value::from(project.to_string());
    let b = || Value::from(before_ms(before));
    let pinned_items: Vec<Item> = rows(
        store,
        "SELECT * FROM items WHERE repo_id = ? AND pinned = 1 AND deleted_at IS NULL AND created_at < ? ORDER BY updated_at DESC",
        vec![p(), b()],
        item_from,
    );
    let pinned_obs: Vec<(Observation, Option<String>)> = rows(
        store,
        "SELECT * FROM observations WHERE project = ? AND pinned = 1 AND deleted_at IS NULL AND created_at < ? ORDER BY created_at DESC",
        vec![p(), b()],
        obs_with_branch,
    );
    let mut open_args = vec![p(), b()];
    open_args.extend(DONE.iter().map(|d| Value::from(d.to_string())));
    let mut open: Vec<Item> = rows(
        store,
        &format!(
            "SELECT * FROM items WHERE repo_id = ? AND deleted_at IS NULL AND created_at < ? AND (status NOT IN ({}) OR (kind = 'decision' AND status = 'accepted')) ORDER BY updated_at DESC LIMIT 20",
            vec!["?"; DONE.len()].join(",")
        ),
        open_args,
        item_from,
    )
    .into_iter()
    .filter(|i| i.kind != "decision" && !i.pinned)
    .collect();
    let summaries: Vec<(Summary, Option<String>)> = rows(
        store,
        "SELECT su.*, se.branch AS session_branch FROM summaries su LEFT JOIN sessions se ON se.id = su.session_id
         WHERE su.project = ? AND su.created_at < ? ORDER BY su.created_at DESC, su.id DESC LIMIT ?",
        vec![p(), b(), (opts.summaries as i64).into()],
        summary_with_branch,
    );
    let observations: Vec<(Observation, Option<String>)> = rows(
        store,
        "SELECT * FROM observations WHERE project = ? AND deleted_at IS NULL AND created_at < ? ORDER BY created_at DESC, id DESC LIMIT ?",
        vec![p(), b(), (opts.observations as i64).into()],
        obs_with_branch,
    )
    .into_iter()
    .filter(|(o, _)| !pinned_obs.iter().any(|(p, _)| p.id == o.id))
    .collect();
    let focus = focus.filter(|f| !f.is_empty());

    // ring 1 and 2 come from the focus
    let mut work_summaries: Vec<(Summary, Option<String>)> = Vec::new();
    let mut work_items: Vec<Item> = Vec::new();
    let mut work_obs: Vec<(Observation, Option<String>)> = Vec::new();
    let mut near_items: Vec<Item> = Vec::new();
    let mut near_obs: Vec<(Observation, Option<String>)> = Vec::new();
    if let Some(f) = focus {
        let branch = f.branch.clone().unwrap_or_default();
        if f.branch.is_some() {
            work_summaries = rows(
                store,
                "SELECT su.*, se.branch AS session_branch FROM summaries su JOIN sessions se ON se.id = su.session_id
                 WHERE su.project = ? AND se.branch = ? AND su.created_at < ? ORDER BY su.created_at DESC, su.id DESC LIMIT 2",
                vec![p(), branch.clone().into(), b()],
                summary_with_branch,
            );
        }
        let mut args = vec![p(), b(), branch.clone().into()];
        args.extend(f.features.iter().map(|x| Value::from(x.clone())));
        // open work first, then the newest
        work_items = rows(
            store,
            &format!(
                "SELECT * FROM items WHERE repo_id = ? AND deleted_at IS NULL AND created_at < ? AND (branch = ? OR {})
                 ORDER BY CASE WHEN status IN ('merged','abandoned','superseded','fixed','wontfix') THEN 1 ELSE 0 END, updated_at DESC LIMIT 15",
                in_list("feature", f.features.len())
            ),
            args.clone(),
            item_from,
        );
        work_obs = rows(
            store,
            &format!(
                "SELECT * FROM observations WHERE project = ? AND deleted_at IS NULL AND created_at < ? AND (branch = ? OR {})
                 ORDER BY created_at DESC, id DESC LIMIT 20",
                in_list("feature", f.features.len())
            ),
            args,
            obs_with_branch,
        );
        if !f.related.is_empty() {
            let mut args = vec![p(), b()];
            args.extend(f.related.iter().map(|x| Value::from(x.clone())));
            // decisions and bugs say most about a neighbour
            near_items = rows(
                store,
                &format!(
                    "SELECT * FROM items WHERE repo_id = ? AND deleted_at IS NULL AND created_at < ? AND {}
                     ORDER BY CASE kind WHEN 'decision' THEN 0 WHEN 'bug' THEN 1 ELSE 2 END,
                              CASE WHEN status IN ('superseded','abandoned') THEN 1 ELSE 0 END, updated_at DESC LIMIT 10",
                    in_list("feature", f.related.len())
                ),
                args.clone(),
                item_from,
            );
            near_obs = rows(
                store,
                &format!(
                    "SELECT * FROM observations WHERE project = ? AND deleted_at IS NULL AND created_at < ? AND {}
                     ORDER BY CASE type WHEN 'decision' THEN 0 WHEN 'bugfix' THEN 1 ELSE 2 END, created_at DESC, id DESC LIMIT 10",
                    in_list("feature", f.related.len())
                ),
                args,
                obs_with_branch,
            );
        }
        // open work of this work first
        let mine = |i: &Item| {
            i.feature.as_ref().is_some_and(|x| f.features.contains(x))
                || (f.branch.is_some() && i.branch == f.branch)
        };
        open.sort_by_key(|i| !mine(i));
    }

    if pinned_obs.is_empty()
        && pinned_items.is_empty()
        && open.is_empty()
        && summaries.is_empty()
        && observations.is_empty()
        && work_summaries.is_empty()
        && work_items.is_empty()
        && work_obs.is_empty()
        && near_items.is_empty()
        && near_obs.is_empty()
    {
        return Selection::default();
    }
    let header = context_header(project);
    let mut out = Builder {
        total: opts.token_budget,
        used: estimate_tokens(&header),
        parts: vec![header],
        picked: Vec::new(),
        shown: HashSet::new(),
    };
    let all = usize::MAX;
    let pinned: Vec<Line> = pinned_items
        .iter()
        .map(|i| item_line(0, i))
        .chain(pinned_obs.into_iter().map(|(o, br)| obs_line(0, &o, br)))
        .collect();
    out.section("## Pinned", pinned, all);
    let open_cap = if focus.is_some() {
        (opts.token_budget as f64 * OPEN_SHARE) as usize
    } else {
        all
    };
    out.section(
        "## Open work",
        open.iter().map(|i| item_line(0, i)).collect(),
        open_cap,
    );
    if let Some(f) = focus {
        let rest = opts.token_budget.saturating_sub(out.used);
        let this_cap = (rest as f64 * THIS_WORK_SHARE) as usize;
        let mut title = String::from("## This work");
        let mut about: Vec<String> = Vec::new();
        if let Some(b) = &f.branch {
            about.push(format!("branch {b}"));
        }
        if !f.features.is_empty() {
            about.push(format!("features {}", f.features.join(", ")));
        }
        if !about.is_empty() {
            title.push_str(&format!(" ({})", about.join("; ")));
        }
        let lines: Vec<Line> = work_summaries
            .iter()
            .map(|(s, br)| summary_line(1, s, br.clone()))
            .chain(work_items.iter().map(|i| item_line(1, i)))
            .chain(work_obs.into_iter().map(|(o, br)| obs_line(1, &o, br)))
            .collect();
        let used = out.section(&title, lines, this_cap);
        let near_cap = (rest as f64 * RELATED_SHARE) as usize + this_cap.saturating_sub(used);
        let lines: Vec<Line> = near_items
            .iter()
            .map(|i| item_line(2, i))
            .chain(near_obs.into_iter().map(|(o, br)| obs_line(2, &o, br)))
            .collect();
        out.section(
            &format!("## Related features ({})", f.related.join(", ")),
            lines,
            near_cap,
        );
    }
    let ring = 3;
    out.section(
        "## Recent sessions",
        summaries
            .iter()
            .map(|(s, br)| summary_line(ring, s, br.clone()))
            .collect(),
        all,
    );
    out.section(
        "## Recent observations (newest first)",
        observations
            .into_iter()
            .map(|(o, br)| obs_line(ring, &o, br))
            .collect(),
        all,
    );
    let text = out.parts.join("\n");
    Selection {
        tokens: estimate_tokens(&text),
        text,
        picked: out.picked,
    }
}

/// How one context did for one past session.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Score {
    pub tokens: usize,
    /// lines of memory shown
    pub lines: usize,
    /// of them, about what the session then worked on (its features or its branch)
    pub relevant: usize,
    /// features the session worked on that the context showed something about
    pub features_hit: usize,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct CompareRow {
    pub session: String,
    pub started_at: i64,
    pub branch: Option<String>,
    /// features of the observations the session made
    pub worked_on: Vec<String>,
    pub focus: Focus,
    pub recent: Score,
    pub rings: Score,
}

fn score(sel: &Selection, worked_on: &[String], branch: Option<&String>) -> Score {
    let relevant = sel
        .picked
        .iter()
        .filter(|p| {
            p.feature.as_ref().is_some_and(|f| worked_on.contains(f))
                || (branch.is_some() && p.branch.as_ref() == branch)
        })
        .count();
    let hit: HashSet<&String> = sel
        .picked
        .iter()
        .filter_map(|p| p.feature.as_ref())
        .filter(|f| worked_on.contains(f))
        .collect();
    Score {
        tokens: sel.tokens,
        lines: sel.picked.len(),
        relevant,
        features_hit: hit.len(),
    }
}

/// Replays the start of the last `sessions` sessions that made observations:
/// what each context would have shown then (memory made before the session
/// only), against what the session then worked on. The changed files of the
/// time are not known, so the focus is the branch and its memory, and today's
/// code map for neighbours: rings are rated a little low for new branches.
pub fn compare(
    store: &Store,
    project: &str,
    opts: &ContextSettings,
    sessions: usize,
    code: Option<&CodeService>,
) -> Vec<CompareRow> {
    let mut out = Vec::new();
    for s in store.list_sessions(Some(project), 1000) {
        if out.len() >= sessions {
            break;
        }
        let mut worked_on: Vec<String> = Vec::new();
        for o in store.observations_for_session(&s.id) {
            if let Some(f) = o.feature {
                if !worked_on.contains(&f) {
                    worked_on.push(f);
                }
            }
        }
        let branch = work_branch(s.branch.clone());
        if worked_on.is_empty() && branch.is_none() {
            continue;
        }
        let at = Some(s.started_at);
        let from_memory = branch
            .as_deref()
            .map(|b| branch_features(store, project, b, at))
            .unwrap_or_default();
        let focus = make_focus(
            branch.clone(),
            from_memory,
            code,
            &[],
            opts.related_features,
        );
        let recent = select(store, project, opts, None, at);
        let rings = select(store, project, opts, Some(&focus), at);
        out.push(CompareRow {
            session: s.id.clone(),
            started_at: s.started_at,
            recent: score(&recent, &worked_on, branch.as_ref()),
            rings: score(&rings, &worked_on, branch.as_ref()),
            branch,
            worked_on,
            focus,
        });
    }
    out
}

/// `context --compare` as text.
pub fn format_compare(rows: &[CompareRow]) -> String {
    if rows.is_empty() {
        return "(no past session with observations to compare)".into();
    }
    let mut lines = vec![
        "Session start context: recent (default) vs rings, replayed on past sessions.".to_string(),
        "relevant = lines about the features or branch the session then worked on; features = how many of those features the context showed.".to_string(),
        String::new(),
        "| session | branch | worked on | recent: tokens, relevant/lines, features | rings: tokens, relevant/lines, features |".to_string(),
        "|---|---|---|---|---|".to_string(),
    ];
    let (mut rr, mut rl, mut rf, mut gr, mut gl, mut gf, mut wf) = (0, 0, 0, 0, 0, 0, 0);
    for r in rows {
        let n = r.worked_on.len();
        wf += n;
        rr += r.recent.relevant;
        rl += r.recent.lines;
        rf += r.recent.features_hit;
        gr += r.rings.relevant;
        gl += r.rings.lines;
        gf += r.rings.features_hit;
        lines.push(format!(
            "| {} {} | {} | {} | {}, {}/{}, {}/{} | {}, {}/{}, {}/{} |",
            &super::time::iso(r.started_at)[..10],
            r.session.chars().take(8).collect::<String>(),
            r.branch.as_deref().unwrap_or("-"),
            if r.worked_on.is_empty() {
                "-".to_string()
            } else {
                r.worked_on.join(", ")
            },
            r.recent.tokens,
            r.recent.relevant,
            r.recent.lines,
            r.recent.features_hit,
            n,
            r.rings.tokens,
            r.rings.relevant,
            r.rings.lines,
            r.rings.features_hit,
            n,
        ));
    }
    let pct = |a: usize, b: usize| (a * 100).checked_div(b).unwrap_or(0);
    lines.push(String::new());
    lines.push(format!(
        "Total over {} sessions: recent {}/{} lines relevant ({}%), {}/{} features shown; rings {}/{} lines relevant ({}%), {}/{} features shown.",
        rows.len(),
        rr,
        rl,
        pct(rr, rl),
        rf,
        wf,
        gr,
        gl,
        pct(gr, gl),
        gf,
        wf
    ));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::context::build_context;
    use crate::memory::history::{History, ItemDraft, Where};
    use crate::memory::store::{ObservationDraft, SummaryDraft};

    const P: &str = "https://github.com/acme/shop";

    fn store() -> Store {
        let d = std::env::temp_dir().join(format!(
            "am-rings-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        Store::open(&d.join("m.db")).unwrap()
    }

    /// A session on `branch` at `at` with one observation per file; the
    /// feature of a file is its first folder.
    fn session(s: &Store, id: &str, branch: &str, at: i64, notes: &[(&str, &str, &str)]) {
        s.upsert_session(id, P, "/shop", at).unwrap();
        s.set_session_place(id, None, Some("/shop"), Some(branch), Some(P))
            .unwrap();
        let drafts: Vec<ObservationDraft> = notes
            .iter()
            .map(|(kind, title, file)| ObservationDraft {
                kind: kind.to_string(),
                title: title.to_string(),
                narrative: String::new(),
                facts: vec![],
                concepts: vec![],
                files: vec![file.to_string()],
            })
            .collect();
        for (i, d) in drafts.iter().enumerate() {
            s.add_observations(
                id,
                P,
                std::slice::from_ref(d),
                at + 1 + i as i64,
                Some(branch),
                None,
                &|f: &[String]| {
                    f.first()
                        .and_then(|p| p.split('/').next())
                        .map(String::from)
                },
            )
            .unwrap();
        }
    }

    fn summary(s: &Store, id: &str, at: i64, request: &str) {
        s.add_summary(
            id,
            P,
            &SummaryDraft {
                request: request.into(),
                investigated: String::new(),
                learned: String::new(),
                completed: String::new(),
                next_steps: "finish it".into(),
            },
            at,
        )
        .unwrap();
    }

    fn item(
        s: &Store,
        kind: &str,
        status: &str,
        title: &str,
        feature: &str,
        branch: &str,
        at: i64,
    ) -> i64 {
        History::new(&s.db)
            .create(
                P,
                &ItemDraft {
                    kind: kind.into(),
                    title: title.into(),
                    status: status.into(),
                    summary: String::new(),
                    feature: Some(feature.into()),
                    details: serde_json::json!({}),
                    files: vec![],
                },
                &Where {
                    branch: Some(branch.into()),
                    ..Where::default()
                },
                at,
            )
            .unwrap()
    }

    /// Older work on feat/receipts, a decision in the neighbour "shared", then
    /// a lot of newer billing work on another branch.
    fn history() -> Store {
        let s = store();
        session(
            &s,
            "r1",
            "feat/receipts",
            1_000,
            &[
                (
                    "feature",
                    "Receipt numbering per shop",
                    "receipts/number.ts",
                ),
                ("bugfix", "Receipt total rounding", "receipts/total.ts"),
            ],
        );
        summary(&s, "r1", 1_100, "Number receipts per shop");
        item(
            &s,
            "decision",
            "accepted",
            "Money is kept in minor units",
            "shared",
            "main",
            1_200,
        );
        item(
            &s,
            "bug",
            "fixed",
            "Receipt PDF cuts long names",
            "receipts",
            "feat/receipts",
            1_300,
        );
        for k in 0..6 {
            let notes: Vec<(String, String)> = (0..8)
                .map(|j| {
                    (
                        format!("Billing change {k}-{j}"),
                        format!("billing/f{j}.ts"),
                    )
                })
                .collect();
            let refs: Vec<(&str, &str, &str)> = notes
                .iter()
                .map(|(t, f)| ("change", t.as_str(), f.as_str()))
                .collect();
            session(
                &s,
                &format!("b{k}"),
                "feat/billing",
                10_000 + k * 1_000,
                &refs,
            );
            summary(
                &s,
                &format!("b{k}"),
                10_500 + k * 1_000,
                &format!("Billing step {k}"),
            );
        }
        s
    }

    fn opts() -> ContextSettings {
        ContextSettings {
            token_budget: 900,
            ..ContextSettings::default()
        }
    }

    #[test]
    fn without_focus_it_is_the_default_context() {
        let s = history();
        s.set_pinned(crate::memory::store::MemoryKind::Observation, 2, true);
        s.set_pinned(crate::memory::store::MemoryKind::Item, 2, true);
        item(
            &s,
            "feature",
            "in_progress",
            "Enrollment form",
            "enrollment",
            "feat/enroll",
            20_000,
        );
        for budget in [4000, 900, 300, 60] {
            let o = ContextSettings {
                token_budget: budget,
                ..ContextSettings::default()
            };
            assert_eq!(
                select(&s, P, &o, None, None).text,
                build_context(&s, P, &o),
                "budget {budget}"
            );
            let empty = Focus::default();
            assert_eq!(
                select(&s, P, &o, Some(&empty), None).text,
                build_context(&s, P, &o)
            );
        }
        assert_eq!(select(&store(), P, &opts(), None, None).text, "");
    }

    #[test]
    fn rings_keep_this_work_related_and_recent() {
        let s = history();
        let focus = Focus {
            branch: Some("feat/receipts".into()),
            features: branch_features(&s, P, "feat/receipts", None),
            related: vec!["shared".into()],
        };
        assert_eq!(focus.features, vec!["receipts".to_string()]);
        let recent = select(&s, P, &opts(), None, None);
        assert!(
            !recent.text.contains("Receipt numbering"),
            "{}",
            recent.text
        );
        let rings = select(&s, P, &opts(), Some(&focus), None);
        let t = &rings.text;
        assert!(
            t.contains("## This work (branch feat/receipts; features receipts)"),
            "{t}"
        );
        assert!(
            t.contains("Number receipts per shop → next: finish it"),
            "{t}"
        );
        assert!(
            t.contains("Receipt numbering per shop") && t.contains("Receipt total rounding"),
            "{t}"
        );
        assert!(t.contains("Receipt PDF cuts long names"), "{t}");
        assert!(t.contains("## Related features (shared)\n- item #1 [decision, accepted] Money is kept in minor units"), "{t}");
        // recent work is still there
        assert!(
            t.contains("## Recent sessions\n- ") && t.contains("Billing step 5"),
            "{t}"
        );
        assert!(
            t.contains("## Recent observations (newest first)") && t.contains("Billing change 5-7"),
            "{t}"
        );
        assert!(
            rings.tokens <= opts().token_budget + 1,
            "{} tokens",
            rings.tokens
        );
        // nothing twice
        let mut seen = HashSet::new();
        assert!(rings.picked.iter().all(|p| seen.insert((p.kind, p.id))));
        // the recent ring keeps at least its share
        let recent_lines = rings.picked.iter().filter(|p| p.ring == 3).count();
        assert!(recent_lines >= 5, "{recent_lines} recent lines");
    }

    #[test]
    fn default_branches_are_not_a_work() {
        assert_eq!(work_branch(Some("main".into())), None);
        assert_eq!(work_branch(Some("HEAD".into())), None);
        assert_eq!(work_branch(None), None);
        assert_eq!(
            work_branch(Some("fix/12-x".into())).as_deref(),
            Some("fix/12-x")
        );
        let f = make_focus(Some("master".into()), vec![], None, &["a.ts".into()], 3);
        assert!(f.is_empty());
        let f = make_focus(
            Some("feat/x".into()),
            (0..9).map(|i| format!("f{i}")).collect(),
            None,
            &[],
            3,
        );
        assert_eq!(f.features.len(), MAX_WORK_FEATURES);
        assert!(f.related.is_empty());
    }

    #[test]
    fn before_replays_the_past() {
        let s = history();
        // at 5 000 only the receipts work existed
        let then = select(&s, P, &opts(), None, Some(5_000));
        assert!(
            then.text.contains("Receipt numbering") && !then.text.contains("Billing"),
            "{}",
            then.text
        );
        assert_eq!(
            branch_features(&s, P, "feat/receipts", Some(1_000)),
            Vec::<String>::new()
        );
    }

    #[test]
    fn compare_rates_both_contexts_on_past_sessions() {
        let s = history();
        // a later session back on feat/receipts
        session(
            &s,
            "r2",
            "feat/receipts",
            30_000,
            &[(
                "change",
                "Receipt numbering resets yearly",
                "receipts/number.ts",
            )],
        );
        let rows = compare(&s, P, &opts(), 3, None);
        assert_eq!(rows.len(), 3);
        let r2 = &rows[0];
        assert_eq!(r2.session, "r2");
        assert_eq!(r2.worked_on, vec!["receipts".to_string()]);
        assert_eq!(r2.focus.features, vec!["receipts".to_string()]);
        assert_eq!(r2.recent.features_hit, 0);
        assert_eq!(r2.rings.features_hit, 1);
        assert!(r2.rings.relevant >= 4 && r2.recent.relevant == 0, "{r2:?}");
        let text = format_compare(&rows);
        assert!(text.contains("| feat/receipts | receipts |"), "{text}");
        assert!(text.contains("Total over 3 sessions"), "{text}");
    }
}
