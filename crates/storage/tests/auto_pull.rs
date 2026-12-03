//! Integration tests for the auto-pull path (`WritePipeline::pull_once`).
//!
//! These drive the real `git` CLI against file-path "remotes": a bare repo
//! plus a working clone owned by the pipeline, and a second clone standing in
//! for an out-of-band writer. They assert the `PullOutcome` plus the on-disk /
//! index side effects for fast-forward, rebase, divergence, and conflict.

use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

use sklad_storage::fs::Root;
use sklad_storage::git::Repo;
use sklad_storage::kb::Kb;
use sklad_storage::write::{AutoPullConfig, PullOutcome, PullStrategy, WritePipeline};
use tempfile::TempDir;

/// Run `git <args>` in `dir`, asserting success.
fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn write(dir: &Path, rel: &str, content: &str) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn kb(root: &std::path::Path) -> Arc<Kb> {
    std::fs::create_dir_all(root.join(".kb")).unwrap();
    std::fs::write(
        root.join(".kb/framework.toml"),
        "version = 1\n[vault]\ntemplates = \"tpl\"\n[archive]\nprefix = \"archive/\"\n[policy]\ninclude = [\"projects/*.md\"]\n",
    )
    .unwrap();
    Arc::new(Kb::load(root).unwrap())
}

fn entity_doc(body: &str) -> String {
    format!("---\nstatus: active\n---\n\n# Doc\n\n{body}\n")
}

/// A bare remote, a pipeline-owned working clone, and a second clone used to
/// push out-of-band ("external") commits to the remote.
struct Fixture {
    _tmp: TempDir,
    work: std::path::PathBuf,
    external: std::path::PathBuf,
    kb: Arc<Kb>,
    pipeline: WritePipeline,
}

async fn setup(strategy: PullStrategy) -> Fixture {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path();
    let bare = base.join("remote.git");
    let work = base.join("work");
    let external = base.join("external");

    git(
        base,
        &["init", "--bare", "-b", "main", bare.to_str().unwrap()],
    );

    // Working clone owned by the pipeline.
    git(
        base,
        &["clone", bare.to_str().unwrap(), work.to_str().unwrap()],
    );
    git(&work, &["config", "user.name", "pipeline"]);
    git(&work, &["config", "user.email", "pipeline@example.com"]);
    write(&work, "projects/seed.md", &entity_doc("seed"));
    let kb = kb(&work);
    git(&work, &["add", "."]);
    git(&work, &["commit", "-m", "seed"]);
    git(&work, &["push", "origin", "main"]);

    // External clone (the out-of-band writer).
    git(
        base,
        &["clone", bare.to_str().unwrap(), external.to_str().unwrap()],
    );
    git(&external, &["config", "user.name", "external"]);
    git(&external, &["config", "user.email", "external@example.com"]);

    let root = Root::new(work.clone()).unwrap();
    let repo = Arc::new(Mutex::new(Repo::open(root.path()).unwrap()));

    let pipeline = WritePipeline::new(
        root,
        repo,
        Arc::clone(&kb),
        "kb-mcp".to_owned(),
        "noreply@example.com".to_owned(),
    )
    .with_auto_pull(AutoPullConfig {
        remote: "origin".to_owned(),
        branch: "main".to_owned(),
        strategy,
        git_ssh_command: None,
    });

    Fixture {
        _tmp: tmp,
        work,
        external,
        kb,
        pipeline,
    }
}

/// External writer commits `rel` and pushes it to the remote.
fn external_push(fx: &Fixture, rel: &str, body: &str, msg: &str) {
    write(&fx.external, rel, &entity_doc(body));
    git(&fx.external, &["add", "."]);
    git(&fx.external, &["commit", "-m", msg]);
    git(&fx.external, &["push", "origin", "main"]);
}

/// No local divergence + a fresh remote commit fast-forwards cleanly, lands
/// the file on disk, and reindexes it.
#[tokio::test]
async fn rebase_fast_forwards_remote_update() {
    let fx = setup(PullStrategy::Rebase).await;
    external_push(&fx, "projects/remote.md", "from remote", "remote add");

    let outcome = fx.pipeline.pull_once().await;
    assert_eq!(outcome, PullOutcome::Updated);

    assert!(
        fx.work.join("projects/remote.md").exists(),
        "remote file should be checked out into the working copy"
    );
    assert!(
        fx.kb.snapshot().doc("projects/remote.md").is_some(),
        "pulled file should be reindexed"
    );
}

/// Already at the remote tip → no HEAD move, no error.
#[tokio::test]
async fn up_to_date_is_noop() {
    let fx = setup(PullStrategy::Rebase).await;
    let outcome = fx.pipeline.pull_once().await;
    assert_eq!(outcome, PullOutcome::UpToDate);
}

/// Local commit on file A, remote commit on file B → rebase replays the local
/// commit on top of the remote tip; both files survive.
#[tokio::test]
async fn rebase_replays_local_over_nonconflicting_remote() {
    let fx = setup(PullStrategy::Rebase).await;

    // Local-only commit (not pushed).
    write(&fx.work, "projects/local.md", &entity_doc("local"));
    git(&fx.work, &["add", "."]);
    git(&fx.work, &["commit", "-m", "local add"]);

    external_push(&fx, "projects/remote.md", "from remote", "remote add");

    let outcome = fx.pipeline.pull_once().await;
    assert_eq!(outcome, PullOutcome::Updated);

    assert!(
        fx.work.join("projects/local.md").exists(),
        "local file kept"
    );
    assert!(
        fx.work.join("projects/remote.md").exists(),
        "remote file pulled"
    );
    // Local commit now sits on top of the remote tip → remote is an ancestor.
    git(
        &fx.work,
        &["merge-base", "--is-ancestor", "origin/main", "HEAD"],
    );
}

/// The deployed container has no git identity. Rebase must still replay local
/// commits, committing them as the pipeline's own identity. A blank local
/// identity stands in for "none", overriding any global config on the host.
#[tokio::test]
async fn rebase_succeeds_without_git_identity() {
    let fx = setup(PullStrategy::Rebase).await;

    write(&fx.work, "projects/local.md", &entity_doc("local"));
    git(&fx.work, &["add", "."]);
    git(&fx.work, &["commit", "-m", "local add"]);
    git(&fx.work, &["config", "user.name", ""]);
    git(&fx.work, &["config", "user.email", ""]);

    external_push(&fx, "projects/remote.md", "from remote", "remote add");

    assert_eq!(fx.pipeline.pull_once().await, PullOutcome::Updated);
    let out = Command::new("git")
        .current_dir(&fx.work)
        .args(["log", "-1", "--format=%cn <%ce>"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "kb-mcp <noreply@example.com>"
    );
}

/// Both sides edit the same file differently → rebase conflicts, aborts
/// cleanly, leaves the working tree free of conflict markers, and preserves
/// the local commit. Reported as `Diverged`.
#[tokio::test]
async fn rebase_conflict_aborts_clean() {
    let fx = setup(PullStrategy::Rebase).await;

    write(&fx.work, "projects/clash.md", &entity_doc("local version"));
    git(&fx.work, &["add", "."]);
    git(&fx.work, &["commit", "-m", "local clash"]);

    external_push(&fx, "projects/clash.md", "remote version", "remote clash");

    let outcome = fx.pipeline.pull_once().await;
    assert_eq!(outcome, PullOutcome::Diverged);

    let content = std::fs::read_to_string(fx.work.join("projects/clash.md")).unwrap();
    assert!(
        !content.contains("<<<<<<<") && !content.contains(">>>>>>>"),
        "aborted rebase must not leave conflict markers: {content:?}"
    );
    assert!(content.contains("local version"), "local commit preserved");
    // No rebase state left behind.
    assert!(!fx.work.join(".git/rebase-merge").exists());
    assert!(!fx.work.join(".git/rebase-apply").exists());
}

/// ff-only refuses to integrate once local and remote have diverged.
#[tokio::test]
async fn ff_only_refuses_divergence() {
    let fx = setup(PullStrategy::FfOnly).await;

    write(&fx.work, "projects/local.md", &entity_doc("local"));
    git(&fx.work, &["add", "."]);
    git(&fx.work, &["commit", "-m", "local add"]);

    external_push(&fx, "projects/remote.md", "from remote", "remote add");

    let outcome = fx.pipeline.pull_once().await;
    assert_eq!(outcome, PullOutcome::Diverged);
    assert!(
        !fx.work.join("projects/remote.md").exists(),
        "ff-only must not pull when diverged"
    );
}

/// ff-only fast-forwards when local has not diverged.
#[tokio::test]
async fn ff_only_fast_forwards() {
    let fx = setup(PullStrategy::FfOnly).await;
    external_push(&fx, "projects/remote.md", "from remote", "remote add");

    let outcome = fx.pipeline.pull_once().await;
    assert_eq!(outcome, PullOutcome::Updated);
    assert!(fx.work.join("projects/remote.md").exists());
}
