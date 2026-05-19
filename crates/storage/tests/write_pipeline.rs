use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use kbmcp_auth::TokenIdentity;
use kbmcp_auth::scope::{Scope, Scopes};
use kbmcp_domain::policy::PolicyConfig;
use kbmcp_storage::fs::Root;
use kbmcp_storage::git::Repo;
use kbmcp_storage::index::Index;
use kbmcp_storage::write::{Mutation, WriteError, WritePipeline, WriteRequest};
use tempfile::TempDir;

struct Harness {
    _tmp: TempDir,
    root_dir: PathBuf,
    pipeline: WritePipeline,
}

async fn setup() -> Harness {
    let tmp = TempDir::new().unwrap();
    let root_dir = tmp.path().to_path_buf();
    std::fs::create_dir_all(root_dir.join("projects")).unwrap();
    std::fs::create_dir_all(root_dir.join("templates")).unwrap();
    std::fs::write(
        root_dir.join("projects/test.md"),
        "---\nstatus: active\n---\n\n# Test\n\nbody\n",
    )
    .unwrap();

    let root = Root::new(root_dir.clone()).unwrap();
    let raw_repo = Repo::open_or_init(root.path()).unwrap();
    // Seed initial commit so HEAD exists.
    {
        let sig = git2::Signature::now("test", "test@example.com").unwrap();
        raw_repo
            .commit_change(std::path::Path::new("projects/test.md"), "init", &sig)
            .unwrap();
    }
    let repo = Arc::new(Mutex::new(raw_repo));

    let index = Index::open_in_memory().await.unwrap();
    let pipeline = WritePipeline::new(
        root,
        repo,
        index,
        PolicyConfig::default(),
        "kb-mcp".to_owned(),
        "noreply@example.com".to_owned(),
    );
    Harness {
        _tmp: tmp,
        root_dir,
        pipeline,
    }
}

fn identity() -> TokenIdentity {
    TokenIdentity {
        token_id: "abcd1234".to_owned(),
        token_name: "test".to_owned(),
        scopes: Scopes::new(vec![Scope::KbWrite]),
    }
}

fn current_sha(content: &str) -> String {
    Repo::compute_blob_sha(content.as_bytes()).unwrap()
}

#[tokio::test]
async fn happy_path_replace_writes_and_commits() {
    let h = setup().await;
    let path = PathBuf::from("projects/test.md");
    let current = std::fs::read_to_string(h.root_dir.join(&path)).unwrap();
    let sha = current_sha(&current);

    let new_body = format!("{current}\n## Update\n");
    let req = WriteRequest {
        path: path.clone(),
        mutation: Mutation::ReplaceContent(new_body.clone()),
        expected_sha: Some(sha),
        dry_run: false,
        tool_name: "kb.test_write",
        summary: "add Update section".into(),
        identity: identity(),
    };
    let outcome = h.pipeline.execute(req).await.unwrap();
    assert!(outcome.commit_sha.is_some());

    let on_disk = std::fs::read_to_string(h.root_dir.join(&path)).unwrap();
    assert_eq!(on_disk, new_body);
}

#[tokio::test]
async fn dry_run_does_not_persist() {
    let h = setup().await;
    let path = PathBuf::from("projects/test.md");
    let current = std::fs::read_to_string(h.root_dir.join(&path)).unwrap();
    let sha = current_sha(&current);

    let req = WriteRequest {
        path: path.clone(),
        mutation: Mutation::ReplaceContent("different\n".into()),
        expected_sha: Some(sha),
        dry_run: true,
        tool_name: "kb.test_write",
        summary: "dry".into(),
        identity: identity(),
    };
    let outcome = h.pipeline.execute(req).await.unwrap();
    assert!(outcome.commit_sha.is_none());
    assert!(outcome.diff.contains("--- a/projects/test.md"));

    let on_disk = std::fs::read_to_string(h.root_dir.join(&path)).unwrap();
    assert_eq!(on_disk, current, "dry-run must not mutate the file");
}

#[tokio::test]
async fn templates_path_is_denied() {
    let h = setup().await;
    let req = WriteRequest {
        path: PathBuf::from("templates/forbidden.md"),
        mutation: Mutation::Create("hi\n".into()),
        expected_sha: None,
        dry_run: false,
        tool_name: "kb.test_write",
        summary: "create".into(),
        identity: identity(),
    };
    let err = h.pipeline.execute(req).await.unwrap_err();
    assert!(matches!(err, WriteError::PathDenied(_)), "got {err:?}");
}

#[tokio::test]
async fn policy_blocks_openai_key() {
    let h = setup().await;
    let path = PathBuf::from("projects/test.md");
    let current = std::fs::read_to_string(h.root_dir.join(&path)).unwrap();
    let sha = current_sha(&current);
    let bad = format!("{current}\nleak: sk-abcdefghijklmnopqrstuvwxyz0123\n");
    let req = WriteRequest {
        path: path.clone(),
        mutation: Mutation::ReplaceContent(bad),
        expected_sha: Some(sha),
        dry_run: false,
        tool_name: "kb.test_write",
        summary: "leak".into(),
        identity: identity(),
    };
    let err = h.pipeline.execute(req).await.unwrap_err();
    assert!(
        matches!(err, WriteError::PolicyViolation { .. }),
        "got {err:?}"
    );

    let on_disk = std::fs::read_to_string(h.root_dir.join(&path)).unwrap();
    assert_eq!(on_disk, current, "policy hit must not reach disk");
}

#[tokio::test]
async fn stale_expected_sha_yields_conflict() {
    let h = setup().await;
    let path = PathBuf::from("projects/test.md");
    let stale_sha = "0".repeat(40);
    let req = WriteRequest {
        path: path.clone(),
        mutation: Mutation::ReplaceContent("whatever\n".into()),
        expected_sha: Some(stale_sha),
        dry_run: false,
        tool_name: "kb.test_write",
        summary: "stale".into(),
        identity: identity(),
    };
    let err = h.pipeline.execute(req).await.unwrap_err();
    assert!(matches!(err, WriteError::Conflict { .. }), "got {err:?}");
}

#[tokio::test]
async fn concurrent_writes_one_conflicts() {
    // Both writers start with the same expected_sha. The flock serializes
    // them, so exactly one acquires first, commits, and the other then
    // observes a post-commit sha that no longer matches its expected_sha —
    // yielding exactly one success and one Conflict on every iteration.
    for _ in 0..20 {
        let h = setup().await;
        let path = PathBuf::from("projects/test.md");
        let current = std::fs::read_to_string(h.root_dir.join(&path)).unwrap();
        let sha = current_sha(&current);

        let p1 = h.pipeline.clone();
        let p2 = h.pipeline.clone();
        let sha1 = sha.clone();
        let sha2 = sha.clone();
        let path1 = path.clone();
        let path2 = path.clone();
        let id1 = identity();
        let id2 = identity();

        let h1 = tokio::spawn(async move {
            p1.execute(WriteRequest {
                path: path1,
                mutation: Mutation::ReplaceContent("# A\n".into()),
                expected_sha: Some(sha1),
                dry_run: false,
                tool_name: "kb.test_write",
                summary: "A".into(),
                identity: id1,
            })
            .await
        });
        let h2 = tokio::spawn(async move {
            p2.execute(WriteRequest {
                path: path2,
                mutation: Mutation::ReplaceContent("# B\n".into()),
                expected_sha: Some(sha2),
                dry_run: false,
                tool_name: "kb.test_write",
                summary: "B".into(),
                identity: id2,
            })
            .await
        });
        let (r1, r2) = (h1.await.unwrap(), h2.await.unwrap());
        let ok_count = [&r1, &r2].iter().filter(|r| r.is_ok()).count();
        let conflict_count = [&r1, &r2]
            .iter()
            .filter(|r| matches!(r, Err(WriteError::Conflict { .. })))
            .count();
        // Exactly one must succeed (both have the same expected_sha, only one
        // can match the post-commit sha of its peer).
        assert_eq!(ok_count, 1, "expected exactly one success: {r1:?} / {r2:?}");
        assert_eq!(conflict_count, 1, "expected one conflict: {r1:?} / {r2:?}");
    }
}

#[tokio::test]
async fn create_and_delete() {
    let h = setup().await;
    let path = PathBuf::from("projects/new.md");

    let create = WriteRequest {
        path: path.clone(),
        mutation: Mutation::Create("# New\n".into()),
        expected_sha: None,
        dry_run: false,
        tool_name: "kb.test_create",
        summary: "create".into(),
        identity: identity(),
    };
    let out = h.pipeline.execute(create).await.unwrap();
    assert!(out.commit_sha.is_some());
    assert!(h.root_dir.join(&path).exists());

    let del = WriteRequest {
        path: path.clone(),
        mutation: Mutation::Delete,
        expected_sha: None,
        dry_run: false,
        tool_name: "kb.test_delete",
        summary: "delete".into(),
        identity: identity(),
    };
    h.pipeline.execute(del).await.unwrap();
    assert!(!h.root_dir.join(&path).exists());
}

#[tokio::test]
async fn create_rejects_existing_path() {
    let h = setup().await;
    let req = WriteRequest {
        path: PathBuf::from("projects/test.md"),
        mutation: Mutation::Create("x".into()),
        expected_sha: None,
        dry_run: false,
        tool_name: "kb.test_create",
        summary: "create".into(),
        identity: identity(),
    };
    let err = h.pipeline.execute(req).await.unwrap_err();
    assert!(matches!(err, WriteError::PathDenied(_)), "got {err:?}");
}

#[tokio::test]
async fn apply_mutation_transforms_content() {
    let h = setup().await;
    let path = PathBuf::from("projects/test.md");
    let current = std::fs::read_to_string(h.root_dir.join(&path)).unwrap();
    let sha = current_sha(&current);

    let req = WriteRequest {
        path: path.clone(),
        mutation: Mutation::Apply(Box::new(|s: &str| Ok(format!("{s}\n## Applied\n")))),
        expected_sha: Some(sha),
        dry_run: false,
        tool_name: "kb.test_apply",
        summary: "append section via Apply".into(),
        identity: identity(),
    };
    let outcome = h.pipeline.execute(req).await.unwrap();
    assert!(outcome.commit_sha.is_some());

    let on_disk = std::fs::read_to_string(h.root_dir.join(&path)).unwrap();
    assert!(on_disk.ends_with("\n## Applied\n"), "got: {on_disk:?}");
}

#[tokio::test]
async fn apply_mutation_stale_sha_yields_conflict() {
    let h = setup().await;
    let path = PathBuf::from("projects/test.md");
    let stale_sha = "0".repeat(40);

    let req = WriteRequest {
        path: path.clone(),
        mutation: Mutation::Apply(Box::new(|s: &str| Ok(s.to_owned()))),
        expected_sha: Some(stale_sha),
        dry_run: false,
        tool_name: "kb.test_apply",
        summary: "apply with stale sha".into(),
        identity: identity(),
    };
    let err = h.pipeline.execute(req).await.unwrap_err();
    assert!(matches!(err, WriteError::Conflict { .. }), "got {err:?}");
}

#[tokio::test]
async fn apply_mutation_fn_error_yields_mutation_error() {
    let h = setup().await;
    let path = PathBuf::from("projects/test.md");

    let req = WriteRequest {
        path: path.clone(),
        mutation: Mutation::Apply(Box::new(|_: &str| {
            Err(kbmcp_storage::write::MutationError("bad patch".into()))
        })),
        expected_sha: None,
        dry_run: false,
        tool_name: "kb.test_apply",
        summary: "apply that fails".into(),
        identity: identity(),
    };
    let err = h.pipeline.execute(req).await.unwrap_err();
    assert!(matches!(err, WriteError::Mutation(_)), "got {err:?}");
}

#[tokio::test]
async fn apply_mutation_policy_violation_blocked() {
    let h = setup().await;
    let path = PathBuf::from("projects/test.md");
    let current = std::fs::read_to_string(h.root_dir.join(&path)).unwrap();

    let req = WriteRequest {
        path: path.clone(),
        mutation: Mutation::Apply(Box::new(move |s: &str| {
            Ok(format!("{s}\nleak: sk-abcdefghijklmnopqrstuvwxyz0123\n"))
        })),
        expected_sha: None,
        dry_run: false,
        tool_name: "kb.test_apply",
        summary: "apply with secret".into(),
        identity: identity(),
    };
    let err = h.pipeline.execute(req).await.unwrap_err();
    assert!(
        matches!(err, WriteError::PolicyViolation { .. }),
        "got {err:?}"
    );

    let on_disk = std::fs::read_to_string(h.root_dir.join(&path)).unwrap();
    assert_eq!(on_disk, current, "policy hit must not reach disk");
}
