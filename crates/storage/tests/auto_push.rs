//! Integration tests for the auto-push result reported on `WriteOutcome::pushed`,
//! driving the real `git` CLI against a bare file-path remote.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use kbmcp_auth::TokenIdentity;
use kbmcp_auth::scope::{Scope, Scopes};
use kbmcp_storage::fs::Root;
use kbmcp_storage::git::Repo;
use kbmcp_storage::kb::Kb;
use kbmcp_storage::write::{AutoPushConfig, Mutation, WritePipeline, WriteRequest};
use tempfile::TempDir;

const SEED: &str = "---\nstatus: active\n---\n\n# Doc\n\nseed\n";

fn git(dir: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A bare remote and a pipeline-owned clone with auto-push enabled.
async fn setup() -> (TempDir, PathBuf, PathBuf, WritePipeline) {
    let tmp = TempDir::new().unwrap();
    let bare = tmp.path().join("remote.git");
    let work = tmp.path().join("work");
    git(
        tmp.path(),
        &["init", "--bare", "-b", "main", bare.to_str().unwrap()],
    );
    git(
        tmp.path(),
        &["clone", bare.to_str().unwrap(), work.to_str().unwrap()],
    );
    git(&work, &["config", "user.name", "pipeline"]);
    git(&work, &["config", "user.email", "pipeline@example.com"]);
    std::fs::create_dir_all(work.join("projects")).unwrap();
    std::fs::write(work.join("projects/doc.md"), SEED).unwrap();
    let kb = kb(&work);
    git(&work, &["add", "."]);
    git(&work, &["commit", "-m", "seed"]);
    git(&work, &["push", "origin", "main"]);

    let root = Root::new(work.clone()).unwrap();
    let repo = Arc::new(Mutex::new(Repo::open(root.path()).unwrap()));
    let pipeline = WritePipeline::new(
        root,
        repo,
        kb,
        "kb-mcp".to_owned(),
        "noreply@example.com".to_owned(),
    )
    .with_auto_push(AutoPushConfig {
        remote: "origin".to_owned(),
        branch: "main".to_owned(),
        git_ssh_command: None,
    });
    (tmp, bare, work, pipeline)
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

fn replace_seed(body: &str) -> WriteRequest<'static> {
    WriteRequest {
        path: PathBuf::from("projects/doc.md"),
        mutation: Mutation::ReplaceContent(body.to_owned()),
        expected_sha: Some(Repo::compute_blob_sha(SEED.as_bytes()).unwrap()),
        dry_run: false,
        tool_name: "kb.test_write",
        summary: "edit".into(),
        identity: TokenIdentity {
            token_id: "abcd1234".to_owned(),
            token_name: "test".to_owned(),
            scopes: Scopes::new(vec![Scope::KbWrite]),
        },
    }
}

#[tokio::test]
async fn write_reports_successful_push() {
    let (_tmp, bare, _work, pipeline) = setup().await;
    let out = pipeline
        .execute(replace_seed(
            "---\nstatus: active\n---\n\n# Doc\n\nedited\n",
        ))
        .await
        .unwrap();

    assert_eq!(out.pushed, Some(true));
    assert_eq!(
        git(&bare, &["rev-parse", "main"]),
        out.commit_sha.unwrap(),
        "the remote should hold the new commit when the write returns"
    );
}

#[tokio::test]
async fn write_reports_failed_push_but_still_commits() {
    let (tmp, _bare, work, pipeline) = setup().await;
    let missing = tmp.path().join("missing.git");
    git(
        &work,
        &["remote", "set-url", "origin", missing.to_str().unwrap()],
    );

    let out = pipeline
        .execute(replace_seed(
            "---\nstatus: active\n---\n\n# Doc\n\nedited\n",
        ))
        .await
        .unwrap();

    assert_eq!(out.pushed, Some(false));
    assert_eq!(git(&work, &["rev-parse", "HEAD"]), out.commit_sha.unwrap());
}
