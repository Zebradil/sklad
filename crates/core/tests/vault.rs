use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;
use sklad_core::{Document, Error, LinkKind, Resolved, Unresolved, Vault, Walk, resolve};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/vault")
}

fn doc<'a>(walk: &'a Walk, path: &str) -> &'a Document {
    walk.documents
        .iter()
        .find(|d| d.path == path)
        .unwrap_or_else(|| panic!("{path} not walked"))
}

#[test]
fn walks_markdown_in_path_order_skipping_hidden_and_excluded() {
    let walk = Vault::walk(&fixture(), &["drafts/"]);
    assert!(walk.errors.is_empty(), "{:?}", walk.errors);
    let paths: Vec<&str> = walk.documents.iter().map(|d| d.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "archive/beta.md",
            "broken.md",
            "index.md",
            "notes/alpha.md",
            "notes/beta.md",
            "projects/widget/index.md",
        ]
    );
    assert!(
        Vault::walk(&fixture(), &[])
            .index()
            .contains("drafts/wip.md")
    );
}

#[test]
fn walk_lists_every_file() {
    let walk = Vault::walk(&fixture(), &["drafts/"]);
    assert_eq!(
        walk.files,
        [
            "archive/beta.md",
            "broken.md",
            "index.md",
            "notes/alpha.md",
            "notes/beta.md",
            "notes/readme.txt",
            "projects/widget/index.md",
        ]
    );
}

#[test]
fn links_reach_other_files_and_directories_and_report_broken_images() {
    let walk = Vault::walk(&fixture(), &[]);
    let index = walk.index();
    let beta = doc(&walk, "notes/beta.md");
    let got: Vec<_> = beta
        .links
        .iter()
        .map(|l| (l.embed, resolve(&beta.path, l, &index)))
        .collect();
    let ok = |path: &str| {
        Ok(Resolved {
            path: path.to_owned(),
            anchor: None,
        })
    };
    assert_eq!(
        got,
        [
            (false, ok("notes/readme.txt")),
            (false, ok("notes")),
            (
                true,
                Err(Unresolved::NotFound("notes/chart.png".to_owned()))
            ),
        ]
    );
}

#[test]
fn only_the_vaults_own_gitignore_files_apply() {
    let outer = Path::new(env!("CARGO_TARGET_TMPDIR")).join("core-walk-outer");
    let _ = fs::remove_dir_all(&outer);
    for (path, content) in [
        (".gitignore", "*.md\n"),
        ("vault/.git/info/exclude", "c.md\n"),
        ("vault/.ignore", "b.md\n"),
        ("vault/a.md", "a\n"),
        ("vault/b.md", "b\n"),
        ("vault/c.md", "c\n"),
    ] {
        let file = outer.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }
    let walk = Vault::walk(&outer.join("vault"), &[]);
    let paths: Vec<&str> = walk.documents.iter().map(|d| d.path.as_str()).collect();
    assert_eq!(paths, ["a.md", "b.md", "c.md"]);
}

#[test]
fn documents_carry_frontmatter_title_and_sections() {
    let walk = Vault::walk(&fixture(), &[]);
    let home = doc(&walk, "index.md");
    assert_eq!(
        serde_json::Value::Object(home.frontmatter.clone()),
        json!({"title": "Home", "tags": ["demo", "fixture"], "created": "2026-01-15"})
    );

    let alpha = doc(&walk, "notes/alpha.md");
    let anchors: Vec<_> = alpha.sections.iter().map(|s| s.anchor.as_deref()).collect();
    assert_eq!(
        anchors,
        [
            Some("alpha"),
            Some("setup"),
            Some("setup-1"),
            Some("details")
        ]
    );
    assert_eq!(alpha.sections[3].trail, ["Alpha", "Setup", "Details"]);
    assert!(alpha.sections[1].plain().contains("make install"));

    let beta = doc(&walk, "notes/beta.md");
    assert_eq!(beta.title, "beta");
    assert_eq!(beta.sections[0].trail, Vec::<String>::new());
    assert_eq!(beta.sections[0].plain(), "Text before any heading.");
    assert_eq!(beta.checkboxes[0].section, 1);

    let broken = doc(&walk, "broken.md");
    assert_eq!(broken.frontmatter_error.as_ref().map(|e| e.line), Some(3));
    assert_eq!(broken.title, "Broken frontmatter");
}

#[test]
fn resolves_every_link_in_the_home_page() {
    let walk = Vault::walk(&fixture(), &[]);
    let index = walk.index();
    let home = doc(&walk, "index.md");
    let ok = |path: &str, anchor: Option<&str>| {
        Ok(Resolved {
            path: path.to_owned(),
            anchor: anchor.map(str::to_owned),
        })
    };
    let got: Vec<_> = home
        .links
        .iter()
        .map(|l| (l.kind, l.line, resolve(&home.path, l, &index)))
        .collect();
    assert_eq!(
        got,
        [
            (LinkKind::RootRelative, 9, ok("notes/alpha.md", None)),
            (
                LinkKind::FileRelative,
                9,
                ok("notes/beta.md", Some("details"))
            ),
            (LinkKind::Wiki, 10, ok("projects/widget/index.md", None)),
            (
                LinkKind::Wiki,
                10,
                Err(Unresolved::Ambiguous(vec![
                    "archive/beta.md".to_owned(),
                    "notes/beta.md".to_owned()
                ]))
            ),
            (LinkKind::Wiki, 11, ok("notes/alpha.md", Some("Setup"))),
            (
                LinkKind::RootRelative,
                11,
                Err(Unresolved::NotFound("notes/missing.md".to_owned()))
            ),
            (LinkKind::FileRelative, 12, Err(Unresolved::EscapesRoot)),
            (LinkKind::External, 12, Err(Unresolved::External)),
        ]
    );

    let widget = doc(&walk, "projects/widget/index.md");
    let target = resolve(&widget.path, &widget.links[0], &index).unwrap();
    let alpha = doc(&walk, &target.path);
    let anchor = target.anchor.as_deref().unwrap_or_default();
    assert_eq!(alpha.section_for_anchor(anchor), Some(2));
}

#[test]
fn checkbox_items_keep_raw_markers_and_nesting() {
    let walk = Vault::walk(&fixture(), &[]);
    let widget = doc(&walk, "projects/widget/index.md");
    let got: Vec<_> = widget
        .checkboxes
        .iter()
        .map(|c| (c.marker, c.text.as_str(), c.line, c.depth, c.section))
        .collect();
    assert_eq!(
        got,
        [
            (' ', "design the API", 5, 0, 1),
            ('x', "sketch types", 6, 1, 1),
            ('-', "drop the old prototype", 7, 1, 1),
            ('/', "write docs", 8, 0, 1),
            (' ', "ordered step", 9, 0, 1),
        ]
    );
}

#[test]
fn honors_gitignore_and_collects_per_file_errors() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("core-walk-gitignore");
    let _ = fs::remove_dir_all(&root);
    for (path, content) in [
        (".gitignore", b"ignored/\n/local.md\n".as_slice()),
        ("keep.md", b"# Keep\n"),
        ("sub/ok.md", b"ok\n"),
        ("sub/local.md", b"only the root one is ignored\n"),
        ("local.md", b"ignored\n"),
        ("ignored/x.md", b"ignored\n"),
        (".git/x.md", b"git internals\n"),
        ("bad.md", b"# Bad\n\xff\xfe\n"),
    ] {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }

    let walk = Vault::walk(&root, &["{unclosed"]);
    let paths: Vec<&str> = walk.documents.iter().map(|d| d.path.as_str()).collect();
    assert_eq!(paths, ["keep.md", "sub/local.md", "sub/ok.md"]);
    assert_eq!(walk.errors.len(), 2, "{:?}", walk.errors);
    assert!(walk.errors.iter().any(|e| matches!(e, Error::Walk(_))));
    assert!(
        walk.errors
            .iter()
            .any(|e| matches!(e, Error::Utf8 { path, line: 2 } if path == "bad.md"))
    );
}

/// Read-only smoke test over a real vault: `KB_ROOT=/path cargo test -p
/// sklad-core -- --ignored`. Prints counts only.
#[test]
#[ignore = "needs KB_ROOT"]
fn parses_the_vault_at_kb_root() {
    let root = std::env::var_os("KB_ROOT").expect("KB_ROOT is set");
    let walk = Vault::walk(Path::new(&root), &["artifacts/", "*secrets*"]);
    let index = walk.index();
    let docs = &walk.documents;
    let links: Vec<_> = docs
        .iter()
        .flat_map(|d| d.links.iter().map(move |l| (d, l)))
        .collect();
    let count = |kind| links.iter().filter(|(_, l)| l.kind == kind).count();
    let internal: Vec<_> = links
        .iter()
        .filter(|(_, l)| l.kind != LinkKind::External)
        .map(|(d, l)| resolve(&d.path, l, &index))
        .collect();
    let failed =
        |f: fn(&Unresolved) -> bool| internal.iter().filter(|r| r.as_ref().is_err_and(f)).count();
    println!("documents: {}", docs.len());
    println!("errors: {}", walk.errors.len());
    println!(
        "frontmatter errors: {}",
        docs.iter()
            .filter(|d| d.frontmatter_error.is_some())
            .count()
    );
    println!(
        "sections: {}",
        docs.iter().map(|d| d.sections.len()).sum::<usize>()
    );
    println!(
        "links: {} (root-relative {}, file-relative {}, wiki {}, external {})",
        links.len(),
        count(LinkKind::RootRelative),
        count(LinkKind::FileRelative),
        count(LinkKind::Wiki),
        count(LinkKind::External)
    );
    println!(
        "internal links resolved: {}, not found {}, ambiguous {}, escaping {}",
        internal.iter().filter(|r| r.is_ok()).count(),
        failed(|u| matches!(u, Unresolved::NotFound(_))),
        failed(|u| matches!(u, Unresolved::Ambiguous(_))),
        failed(|u| matches!(u, Unresolved::EscapesRoot)),
    );
    println!(
        "checkboxes: {}",
        docs.iter().map(|d| d.checkboxes.len()).sum::<usize>()
    );
    assert!(!docs.is_empty());
    assert_eq!(walk.errors.len(), 0, "some files failed to parse");
    for d in docs {
        assert!(!d.sections.is_empty());
        assert!(
            d.sections
                .iter()
                .all(|s| d.raw.get(s.bytes.clone()).is_some())
        );
    }
}
