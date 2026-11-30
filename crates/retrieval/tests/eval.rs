//! Read-only checks against a real KB, run on demand (plan 13 section 8):
//!
//! ```sh
//! KB_ROOT=~/kb cargo test --release -p kbmcp-retrieval --test eval -- --ignored --nocapture
//! ```
//!
//! The walk always skips `artifacts/` and `*secrets*/` directories;
//! `KB_EXCLUDE` adds comma-separated gitignore-style globs. The eval set is
//! `$KB_ROOT/.kb/eval/retrieval.toml`, or the file `KB_EVAL` names; it lives
//! with the KB because it holds private paths, so the output shows only
//! query ids and ranks.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use kbmcp_core::{Document, Vault, VaultIndex};
use kbmcp_retrieval::{Index, SearchQuery};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EvalSet {
    query: Vec<Query>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    id: String,
    /// E (exact terms), P (paraphrase) or T (typo).
    #[serde(rename = "type", default)]
    kind: String,
    text: String,
    /// Acceptable targets; any one counts.
    expect: Vec<Target>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    path: String,
    /// A case-insensitive substring of the hit's heading trail; absent means
    /// any section of `path`.
    heading: Option<String>,
}

fn kb() -> Option<(PathBuf, Vec<Document>, VaultIndex)> {
    let Some(root) = std::env::var_os("KB_ROOT").map(PathBuf::from) else {
        eprintln!("KB_ROOT is not set; skipping");
        return None;
    };
    let extra = std::env::var("KB_EXCLUDE").unwrap_or_default();
    let exclude: Vec<&str> = ["artifacts/", "*secrets*/"]
        .into_iter()
        .chain(extra.split(',').filter(|s| !s.is_empty()))
        .collect();
    let walk = Vault::walk(&root, &exclude);
    if !walk.errors.is_empty() {
        eprintln!("walk: {} unreadable entries", walk.errors.len());
    }
    let files = walk.index();
    Some((root, walk.documents, files))
}

fn percentile(sorted: &[Duration], p: usize) -> Duration {
    sorted[(sorted.len() * p / 100).min(sorted.len() - 1)]
}

#[test]
#[ignore = "needs KB_ROOT"]
fn build_on_real_kb_stays_under_the_persist_trigger() {
    let Some((_, docs, files)) = kb() else {
        return;
    };
    let mut times: Vec<Duration> = (0..30)
        .map(|_| {
            let docs = docs.clone();
            let started = Instant::now();
            let index = Index::build(docs, &files);
            let elapsed = started.elapsed();
            std::hint::black_box(index);
            elapsed
        })
        .collect();
    times.sort();
    let stats = Index::build(docs, &files).stats();
    let (p50, p95) = (percentile(&times, 50), percentile(&times, 95));
    println!(
        "build over {} docs, {} sections, {} terms, {} links ({} unresolved): p50 {p50:?}, p95 {p95:?}",
        stats.docs, stats.sections, stats.terms, stats.links, stats.unresolved
    );
    // Plan 13 decision 2: persist the index once build p50 passes 150 ms.
    assert!(p50 < Duration::from_millis(150), "p50 {p50:?}");
}

#[test]
#[ignore = "needs KB_ROOT and an eval set"]
fn retrieval_eval() {
    let Some((root, docs, files)) = kb() else {
        return;
    };
    let path = std::env::var_os("KB_EVAL")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join(".kb/eval/retrieval.toml"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("eval set {}: {e}", path.display()));
    let set: EvalSet = toml::from_str(&text).expect("eval set parses");
    let index = Index::build(docs, &files);

    let n = set.query.len() as f64;
    let (mut doc_r5, mut doc_mrr, mut sec_h1, mut sec_h5, mut sec_mrr) = (0.0, 0.0, 0.0, 0.0, 0.0);
    println!("id   type  doc  sec");
    for q in &set.query {
        let hits = index
            .search(&SearchQuery {
                text: q.text.clone(),
                ..SearchQuery::default()
            })
            .expect("search runs");
        let mut files: Vec<&str> = Vec::new();
        for h in &hits {
            if !files.contains(&h.path.as_str()) {
                files.push(&h.path);
            }
        }
        let doc_rank = files
            .iter()
            .position(|p| q.expect.iter().any(|t| t.path == *p))
            .map(|i| i + 1);
        let sec_rank = hits
            .iter()
            .position(|h| {
                let trail = h.heading.join(" > ").to_lowercase();
                q.expect.iter().any(|t| {
                    t.path == h.path
                        && t.heading
                            .as_ref()
                            .is_none_or(|s| trail.contains(&s.to_lowercase()))
                })
            })
            .map(|i| i + 1);
        let rr = |rank: Option<usize>| rank.map_or(0.0, |r| 1.0 / r as f64);
        doc_r5 += f64::from(u8::from(doc_rank.is_some_and(|r| r <= 5)));
        doc_mrr += rr(doc_rank);
        sec_h1 += f64::from(u8::from(sec_rank == Some(1)));
        sec_h5 += f64::from(u8::from(sec_rank.is_some_and(|r| r <= 5)));
        sec_mrr += rr(sec_rank);
        let show = |r: Option<usize>| r.map_or("—".to_owned(), |r| r.to_string());
        println!(
            "{:<4} {:<5} {:<4} {}",
            q.id,
            q.kind,
            show(doc_rank),
            show(sec_rank)
        );
    }
    println!(
        "queries {n}: doc R@5 {:.2}, doc MRR@10 {:.2}, sec Hit@1 {:.2}, sec Hit@5 {:.2}, sec MRR@10 {:.2}",
        doc_r5 / n,
        doc_mrr / n,
        sec_h1 / n,
        sec_h5 / n,
        sec_mrr / n
    );
}
