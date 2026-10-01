use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use kbmcp_domain::entity::{Entity, Kind};
use kbmcp_domain::frontmatter::Frontmatter;
use kbmcp_storage::fs::Root;
use kbmcp_storage::index::Index;
use kbmcp_storage::reindex::{full_reindex, markdown_pages, reindex_subtree};

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/know-mini")
}

#[tokio::test]
async fn full_reindex_counts() {
    let root = Root::new(fixture_path()).unwrap();
    let index = Index::open_in_memory().await.unwrap();

    let stats = full_reindex(&root, &index).await.unwrap();

    assert_eq!(
        stats.entities, 8,
        "expected 8 entities (project, person, area, 2 reference, journal, inbox, template)"
    );
    assert_eq!(
        stats.tasks, 10,
        "expected exactly 10 tasks across all fixture files, got {}",
        stats.tasks
    );
}

#[tokio::test]
async fn entity_lookup() {
    let root = Root::new(fixture_path()).unwrap();
    let index = Index::open_in_memory().await.unwrap();
    full_reindex(&root, &index).await.unwrap();

    let entity = index.get_entity("projects/test-project.md").await.unwrap();
    assert!(entity.is_some(), "test-project.md should be indexed");
    let e = entity.unwrap();
    assert_eq!(e.kind, "project");
    assert_eq!(e.slug, "test-project");
    assert_eq!(e.status.as_deref(), Some("active"));
}

#[tokio::test]
async fn list_by_kind() {
    let root = Root::new(fixture_path()).unwrap();
    let index = Index::open_in_memory().await.unwrap();
    full_reindex(&root, &index).await.unwrap();

    let page = index
        .list_entities(
            Some("project"),
            &kbmcp_storage::index::ListFilters::default(),
            None,
            10,
        )
        .await
        .unwrap();

    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].slug, "test-project");
}

#[tokio::test]
async fn tasks_due_query() {
    let root = Root::new(fixture_path()).unwrap();
    let index = Index::open_in_memory().await.unwrap();
    full_reindex(&root, &index).await.unwrap();

    let tasks = index
        .tasks_due(
            &kbmcp_storage::index::DueRange::Today("2026-06-01".into()),
            100,
            false,
        )
        .await
        .unwrap();

    assert!(!tasks.is_empty(), "should find tasks due on 2026-06-01");
}

#[tokio::test]
async fn tasks_due_include_done() {
    let root = Root::new(fixture_path()).unwrap();
    let index = Index::open_in_memory().await.unwrap();
    full_reindex(&root, &index).await.unwrap();

    let tasks_excl = index
        .tasks_due(
            &kbmcp_storage::index::DueRange::Today("2026-06-01".into()),
            100,
            false,
        )
        .await
        .unwrap();

    let tasks_incl = index
        .tasks_due(
            &kbmcp_storage::index::DueRange::Today("2026-06-01".into()),
            100,
            true,
        )
        .await
        .unwrap();

    assert!(
        tasks_incl.len() > tasks_excl.len(),
        "include_done=true should return more tasks than include_done=false"
    );
    assert!(
        tasks_incl.iter().any(|t| t.done),
        "include_done=true should include done tasks"
    );
    assert!(
        tasks_incl.iter().any(|t| t.cancelled),
        "include_done=true should include cancelled tasks"
    );
    assert!(
        tasks_excl.iter().all(|t| !t.done && !t.cancelled),
        "include_done=false should exclude done and cancelled tasks"
    );
}

#[tokio::test]
async fn search_fts() {
    let root = Root::new(fixture_path()).unwrap();
    let index = Index::open_in_memory().await.unwrap();
    full_reindex(&root, &index).await.unwrap();

    let hits = index
        .search(
            "storage",
            &kbmcp_storage::index::SearchFilters::default(),
            10,
        )
        .await
        .unwrap();

    assert!(!hits.is_empty(), "should find results for 'storage'");
}

/// `full_reindex` is fatal at startup, so one file whose frontmatter YAML has
/// no JSON equivalent must not take the server down with it.
#[tokio::test]
async fn reindex_survives_frontmatter_json_cannot_represent() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("reference")).unwrap();
    std::fs::write(
        dir.path().join("reference/odd.md"),
        "---\ncreated: {{date:YYYY-MM-DD}}\n---\n\n# Odd\n",
    )
    .unwrap();

    let root = Root::new(dir.path().to_path_buf()).unwrap();
    let index = Index::open_in_memory().await.unwrap();
    full_reindex(&root, &index).await.unwrap();

    assert_eq!(index.entity_count().await.unwrap(), 1);
}

async fn search_slugs(query: &str) -> Vec<String> {
    let root = Root::new(fixture_path()).unwrap();
    let index = Index::open_in_memory().await.unwrap();
    full_reindex(&root, &index).await.unwrap();
    index
        .search(query, &kbmcp_storage::index::SearchFilters::default(), 10)
        .await
        .unwrap()
        .into_iter()
        .map(|h| h.slug)
        .collect()
}

/// The porter tokenizer stems both sides: the fixture says "automated tests",
/// a caller asking about "automate testing" should still land on it.
#[tokio::test]
async fn search_matches_stemmed_words() {
    let hits = search_slugs("automate").await;
    assert!(hits.contains(&"test-project".to_owned()), "{hits:?}");
}

/// All terms are required first; only when that finds nothing does the widened
/// prefix-OR retry run. Without it a single bad guess returns an empty page.
#[tokio::test]
async fn search_falls_back_when_one_term_is_absent() {
    assert!(
        search_slugs("ownership lifetimes")
            .await
            .contains(&"books/rust-book".to_owned()),
        "both-terms-present query should match on its own"
    );

    let hits = search_slugs("ownership lifetimes nonexistentword").await;
    assert!(
        hits.contains(&"books/rust-book".to_owned()),
        "the absent term should not sink the query: {hits:?}"
    );
}

/// The fallback matches prefixes, so a half-typed term still resolves.
#[tokio::test]
async fn search_falls_back_to_prefix_match() {
    let hits = search_slugs("ownersh").await;
    assert!(hits.contains(&"books/rust-book".to_owned()), "{hits:?}");
}

/// A precise query must not be diluted by the fallback's looser matches.
#[tokio::test]
async fn search_prefers_the_all_terms_result() {
    let hits = search_slugs("rust ownership").await;
    assert_eq!(
        hits,
        vec!["books/rust-book".to_owned()],
        "the AND match alone should be returned"
    );
}

#[tokio::test]
async fn upsert_entity() {
    let root = Root::new(fixture_path()).unwrap();
    let index = Index::open_in_memory().await.unwrap();

    let count_before = index.entity_count().await.unwrap();
    assert_eq!(count_before, 0, "index should start empty");

    full_reindex(&root, &index).await.unwrap();

    let count_after = index.entity_count().await.unwrap();
    assert!(count_after > 0, "upsert_entity should populate the index");
}

#[tokio::test]
async fn delete_entity() {
    let root = Root::new(fixture_path()).unwrap();
    let index = Index::open_in_memory().await.unwrap();
    full_reindex(&root, &index).await.unwrap();

    let count_before = index.entity_count().await.unwrap();
    index
        .delete_entity("inbox/2026-05-14-quick-idea.md")
        .await
        .unwrap();
    let count_after = index.entity_count().await.unwrap();

    assert_eq!(count_after, count_before - 1);
}

#[tokio::test]
async fn delete_entities_under_removes_subtree() {
    let root = Root::new(fixture_path()).unwrap();
    let index = Index::open_in_memory().await.unwrap();
    full_reindex(&root, &index).await.unwrap();

    let count_before = index.entity_count().await.unwrap();

    // journal/ has exactly one fixture file: journal/2026/05/2026-05-14.md
    let deleted = index.delete_entities_under("journal").await.unwrap();
    assert_eq!(deleted, 1, "one journal entry should be removed");

    let count_after = index.entity_count().await.unwrap();
    assert_eq!(count_after, count_before - 1);

    // The journal entry is gone
    assert!(
        index
            .get_entity("journal/2026/05/2026-05-14.md")
            .await
            .unwrap()
            .is_none(),
        "journal entry should be deleted"
    );

    // Sibling prefixes are unaffected
    assert!(
        index
            .get_entity("projects/test-project.md")
            .await
            .unwrap()
            .is_some(),
        "projects entry should still exist"
    );

    // Tasks associated with the journal entry must be gone (CASCADE).
    // The journal fixture has 2 task lines; total goes from 10 to 8.
    let task_count_after = index.task_count().await.unwrap();
    assert_eq!(
        task_count_after, 8,
        "journal's 2 tasks should be cascade-deleted"
    );

    // FTS rows must be gone: "foundations" only appears in the journal body.
    let hits = index
        .search(
            "foundations",
            &kbmcp_storage::index::SearchFilters::default(),
            10,
        )
        .await
        .unwrap();
    assert!(
        hits.is_empty(),
        "FTS rows for the deleted journal should be gone"
    );
}

#[tokio::test]
async fn delete_entities_under_glob_escaping() {
    // Verify that a directory prefix containing `[` is handled correctly:
    // an entity stored under a bracketed prefix is deleted while siblings survive.
    let root = Root::new(fixture_path()).unwrap();
    let index = Index::open_in_memory().await.unwrap();
    full_reindex(&root, &index).await.unwrap();

    // Upsert a synthetic entity inside a bracketed directory (path has `[` in dir component).
    let bracketed_path = "inbox/[2026]/note.md";
    let synthetic = Entity {
        path: PathBuf::from(bracketed_path),
        kind: Kind::Inbox,
        slug: "[2026]/note".to_owned(),
        frontmatter: Frontmatter::default(),
        body: String::new(),
        mtime: SystemTime::UNIX_EPOCH,
        blob_sha: "0000000000000000000000000000000000000000".to_owned(),
    };
    index.upsert_entity(&synthetic, &[]).await.unwrap();

    let count_before = index.entity_count().await.unwrap();

    // Delete the bracketed prefix — should remove exactly the synthetic entity.
    let deleted = index.delete_entities_under("inbox/[2026]").await.unwrap();
    assert_eq!(deleted, 1, "should delete exactly the bracketed entity");

    // The bracketed entity is gone.
    assert!(
        index.get_entity(bracketed_path).await.unwrap().is_none(),
        "bracketed entity should be deleted"
    );

    // A sibling under a different prefix survives.
    assert!(
        index
            .get_entity("projects/test-project.md")
            .await
            .unwrap()
            .is_some(),
        "sibling entry should still exist"
    );

    let count_after = index.entity_count().await.unwrap();
    assert_eq!(count_after, count_before - 1);
}

const PROJECT_MD: &str = "---\nstatus: active\ntags: [rust]\nstarted: 2026-05-14\n---\n\n# Foo\n";

/// reindex_subtree must reparse a file only when its on-disk mtime differs from
/// the indexed row. Unchanged files (the common case under a spurious directory
/// event) are skipped, which is what keeps phantom watcher events cheap.
#[tokio::test]
async fn reindex_subtree_skips_unchanged_files() {
    let tmp = tempfile::tempdir().unwrap();
    let kb = tmp.path();
    std::fs::create_dir(kb.join("projects")).unwrap();
    let file = kb.join("projects/foo.md");
    std::fs::write(&file, PROJECT_MD).unwrap();

    let root = Root::new(kb.to_path_buf()).unwrap();
    let index = Index::open_in_memory().await.unwrap();

    // First pass indexes the new file.
    let n1 = reindex_subtree(&root, &index, root.path()).await.unwrap();
    assert_eq!(n1, 1, "first reindex should index the new file");
    assert!(
        index
            .entity_mtime("projects/foo.md")
            .await
            .unwrap()
            .is_some(),
        "file should now be indexed with an mtime"
    );

    // Second pass with no on-disk change must skip the reparse.
    let n2 = reindex_subtree(&root, &index, root.path()).await.unwrap();
    assert_eq!(n2, 0, "unchanged file must be skipped, not reparsed");

    // Bump the file's mtime to a distinct, later second so the guard sees a
    // genuine change (set_modified avoids a >1s sleep and same-second flakiness).
    let stored = index
        .entity_mtime("projects/foo.md")
        .await
        .unwrap()
        .unwrap();
    let bumped = SystemTime::UNIX_EPOCH + Duration::from_secs(stored as u64 + 10);
    let f = std::fs::OpenOptions::new().write(true).open(&file).unwrap();
    f.set_modified(bumped).unwrap();
    drop(f);

    let n3 = reindex_subtree(&root, &index, root.path()).await.unwrap();
    assert_eq!(n3, 1, "a changed mtime must trigger a reparse");
}

/// entity_mtime returns the stored second for an indexed path and None otherwise.
#[tokio::test]
async fn entity_mtime_lookup() {
    let root = Root::new(fixture_path()).unwrap();
    let index = Index::open_in_memory().await.unwrap();
    full_reindex(&root, &index).await.unwrap();

    assert!(
        index
            .entity_mtime("projects/test-project.md")
            .await
            .unwrap()
            .is_some(),
        "indexed entity should report an mtime"
    );
    assert!(
        index
            .entity_mtime("projects/does-not-exist.md")
            .await
            .unwrap()
            .is_none(),
        "missing path should report no mtime"
    );
}

// Helpers for CapturedDesc tests — synthetic entities with known captured dates.
fn make_captured_entity(path: &str, captured: Option<&str>) -> Entity {
    Entity {
        path: PathBuf::from(path),
        kind: Kind::Reference,
        slug: path.trim_end_matches(".md").to_owned(),
        frontmatter: Frontmatter {
            captured: captured.map(str::to_owned),
            ..Frontmatter::default()
        },
        body: String::new(),
        mtime: SystemTime::UNIX_EPOCH,
        blob_sha: "0000000000000000000000000000000000000000".to_owned(),
    }
}

#[tokio::test]
async fn captured_desc_ordering() {
    let index = Index::open_in_memory().await.unwrap();

    // Insert three entities: two with captured dates (newest first), one without.
    let newer = make_captured_entity("reference/newer.md", Some("2026-03-01"));
    let older = make_captured_entity("reference/older.md", Some("2026-01-01"));
    let no_cap = make_captured_entity("reference/no-cap.md", None);

    index.upsert_entity(&newer, &[]).await.unwrap();
    index.upsert_entity(&older, &[]).await.unwrap();
    index.upsert_entity(&no_cap, &[]).await.unwrap();

    let filters = kbmcp_storage::index::ListFilters {
        sort_by: kbmcp_storage::index::SortBy::CapturedDesc,
        ..Default::default()
    };
    let page = index.list_entities(None, &filters, None, 10).await.unwrap();

    let paths: Vec<&str> = page.items.iter().map(|i| i.path.as_str()).collect();
    assert_eq!(
        paths,
        vec![
            "reference/newer.md",
            "reference/older.md",
            "reference/no-cap.md"
        ],
        "captured DESC ordering: newer date first, NULL last"
    );
    assert!(
        page.next_cursor.is_none(),
        "single page, no cursor expected"
    );
}

#[tokio::test]
async fn captured_desc_cursor_pagination() {
    let index = Index::open_in_memory().await.unwrap();

    // Five entities: 2 with captured dates, 3 without.
    // Order: e1(2026-03), e2(2026-01), e3(null-a), e4(null-b), e5(null-c)
    let e1 = make_captured_entity("reference/c-2026-03.md", Some("2026-03-01"));
    let e2 = make_captured_entity("reference/c-2026-01.md", Some("2026-01-01"));
    let e3 = make_captured_entity("reference/c-null-a.md", None);
    let e4 = make_captured_entity("reference/c-null-b.md", None);
    let e5 = make_captured_entity("reference/c-null-c.md", None);

    for e in [&e1, &e2, &e3, &e4, &e5] {
        index.upsert_entity(e, &[]).await.unwrap();
    }

    let filters = kbmcp_storage::index::ListFilters {
        sort_by: kbmcp_storage::index::SortBy::CapturedDesc,
        ..Default::default()
    };

    // Page 1: limit=2 → e1, e2; cursor points past e2 (Some value).
    let page1 = index.list_entities(None, &filters, None, 2).await.unwrap();
    assert_eq!(page1.items.len(), 2);
    assert_eq!(page1.items[0].path, "reference/c-2026-03.md");
    assert_eq!(page1.items[1].path, "reference/c-2026-01.md");
    let cursor1 = page1.next_cursor.expect("page 1 should have a cursor");
    assert!(
        cursor1.starts_with('V'),
        "non-null cursor must use V prefix"
    );

    // Page 2: limit=2 → e3, e4; cursor points past e4 (NULL, crossing the NULL boundary).
    let page2 = index
        .list_entities(None, &filters, Some(&cursor1), 2)
        .await
        .unwrap();
    assert_eq!(page2.items.len(), 2);
    assert_eq!(page2.items[0].path, "reference/c-null-a.md");
    assert_eq!(page2.items[1].path, "reference/c-null-b.md");
    let cursor2 = page2.next_cursor.expect("page 2 should have a cursor");
    assert!(cursor2.starts_with("N|"), "null cursor must use N| prefix");

    // Page 3: e5 only, no further cursor.
    let page3 = index
        .list_entities(None, &filters, Some(&cursor2), 2)
        .await
        .unwrap();
    assert_eq!(page3.items.len(), 1);
    assert_eq!(page3.items[0].path, "reference/c-null-c.md");
    assert!(page3.next_cursor.is_none());
}

#[test]
fn markdown_pages_lists_sorted_vault_paths() {
    let pages = markdown_pages(&fixture_path());

    assert_eq!(pages.len(), 8, "{pages:?}");
    assert!(pages.is_sorted(), "{pages:?}");
    assert_eq!(pages[0], "areas/health.md");
    assert!(pages.contains(&"journal/2026/05/2026-05-14.md".to_owned()));
}
