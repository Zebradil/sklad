use std::path::Path;

use kbmcp_core::{Filter, LinkKind, Resolved, Unresolved, Vault};
use kbmcp_retrieval::{Direction, Error, InLink, Index, Neighbour, SearchQuery, SortKey};
use serde_json::json;

fn index() -> Index {
    let walk = Vault::walk(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/vault"),
        &[],
    );
    assert!(walk.errors.is_empty(), "{:?}", walk.errors);
    let files = walk.index();
    Index::build(walk.documents, &files)
}

fn filter(json: serde_json::Value) -> Filter {
    serde_json::from_value(json).unwrap()
}

fn search(index: &Index, text: &str) -> Vec<(String, Vec<String>)> {
    let query = SearchQuery {
        text: text.to_owned(),
        ..SearchQuery::default()
    };
    index
        .search(&query)
        .unwrap()
        .into_iter()
        .map(|h| (h.path, h.heading))
        .collect()
}

#[test]
fn search_returns_sections_with_lines_and_snippets() {
    let index = index();
    let hits = index
        .search(&SearchQuery {
            text: "watering".to_owned(),
            ..SearchQuery::default()
        })
        .unwrap();
    let top = &hits[0];
    assert_eq!(top.path, "notes/tomatoes.md");
    assert_eq!(top.title, "Tomatoes");
    assert_eq!(top.heading, ["Watering schedule"]);
    assert_eq!(top.anchor.as_deref(), Some("watering-schedule"));
    assert_eq!(top.lines, (12, 15));
    assert!(top.snippet.starts_with("Water deeply"), "{}", top.snippet);
    assert_eq!(hits[1].path, "archive/old-tools.md");
    assert!(top.score > hits[1].score);
}

#[test]
fn typos_are_expanded_and_terms_are_optional() {
    let index = index();
    assert_eq!(
        search(&index, "waterng schedle")[0],
        (
            "notes/tomatoes.md".to_owned(),
            vec!["Watering schedule".to_owned()]
        )
    );
    let paths: Vec<String> = search(&index, "pruning compost")
        .into_iter()
        .map(|(p, _)| p)
        .collect();
    assert!(paths.contains(&"notes/tomatoes.md".to_owned()), "{paths:?}");
    assert!(paths.contains(&"notes/compost.md".to_owned()), "{paths:?}");
}

#[test]
fn link_targets_are_not_indexed() {
    let index = index();
    assert!(search(&index, "index").is_empty());
    assert!(search(&index, "md").is_empty());
    assert_eq!(search(&index, "home")[0].0, "notes/compost.md");
}

#[test]
fn search_applies_the_filter_before_the_limit() {
    let index = index();
    let hits = index
        .search(&SearchQuery {
            text: "watering".to_owned(),
            filter: filter(json!({"not_path": ["notes/**"]})),
            limit: 1,
            ..SearchQuery::default()
        })
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, "archive/old-tools.md");

    let err = index
        .search(&SearchQuery {
            text: "x".to_owned(),
            filter: filter(json!({"path": ["[x"]})),
            ..SearchQuery::default()
        })
        .unwrap_err();
    assert!(matches!(err, Error::Glob { .. }), "{err}");
}

#[test]
fn query_filters_and_sorts_documents() {
    let index = index();
    let paths = |f: serde_json::Value, sort: Option<SortKey>| -> Vec<String> {
        index
            .query(&filter(f), sort.as_ref(), None)
            .unwrap()
            .into_iter()
            .map(|d| d.path)
            .collect()
    };
    let by = |key: &str, desc: bool| {
        Some(SortKey {
            key: key.to_owned(),
            desc,
        })
    };
    let active = json!({
        "path": ["notes/*"],
        "where": [{"key": "status", "op": "in", "value": ["active", "paused"]}]
    });
    assert_eq!(
        paths(active.clone(), by("rows", true)),
        ["notes/peppers.md", "notes/tomatoes.md"]
    );
    assert_eq!(
        paths(active, by("rows", false)),
        ["notes/tomatoes.md", "notes/peppers.md"]
    );
    assert_eq!(
        paths(
            json!({"where": [{"key": "status", "op": "nin", "value": ["done"]}]}),
            None
        ),
        [
            "index.md",
            "notes/compost.md",
            "notes/peppers.md",
            "notes/tomatoes.md"
        ]
    );
    assert_eq!(
        paths(json!({}), by("planted", false)),
        [
            "notes/tomatoes.md",
            "notes/peppers.md",
            "archive/old-tools.md",
            "index.md",
            "notes/compost.md"
        ]
    );
    let rows = index.query(&Filter::default(), None, Some(2)).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].title, "Old tools");
    assert_eq!(rows[0].frontmatter["status"], json!("done"));
}

#[test]
fn links_lists_out_in_and_neighbours() {
    let index = index();
    let out = index.links("index.md", Direction::Out, 1).unwrap();
    assert!(out.inbound.is_empty());
    let got: Vec<(usize, LinkKind, bool, Result<Resolved, Unresolved>)> = out
        .out
        .iter()
        .map(|l| (l.line, l.kind, l.embed, l.target.clone()))
        .collect();
    let ok = |path: &str, anchor: Option<&str>| {
        Ok(Resolved {
            path: path.to_owned(),
            anchor: anchor.map(str::to_owned),
        })
    };
    assert_eq!(
        got,
        [
            (
                3,
                LinkKind::FileRelative,
                false,
                ok("notes/tomatoes.md", None)
            ),
            (3, LinkKind::Wiki, false, ok("notes/peppers.md", None)),
            (4, LinkKind::FileRelative, true, ok("img/plan.png", None)),
            (8, LinkKind::External, false, Err(Unresolved::External)),
            (
                9,
                LinkKind::FileRelative,
                false,
                Err(Unresolved::NotFound("notes/missing.md".to_owned()))
            ),
            (
                10,
                LinkKind::RootRelative,
                false,
                ok("notes/compost.md", Some("turning-the-pile"))
            ),
        ]
    );

    let peppers = index.links("notes/peppers.md", Direction::In, 1).unwrap();
    assert!(peppers.out.is_empty());
    assert_eq!(
        peppers.inbound,
        [
            InLink {
                path: "index.md".to_owned(),
                title: "Garden Handbook".to_owned(),
                heading: vec![],
                line: 3,
                anchor: None,
                embed: false,
            },
            InLink {
                path: "notes/tomatoes.md".to_owned(),
                title: "Tomatoes".to_owned(),
                heading: vec!["Pruning suckers".to_owned()],
                line: 18,
                anchor: Some("Staking".to_owned()),
                embed: false,
            },
        ]
    );

    let n = |path: &str, distance| Neighbour {
        path: path.to_owned(),
        distance,
    };
    let both = index
        .links("notes/tomatoes.md", Direction::Both, 2)
        .unwrap();
    assert_eq!(
        both.neighbours,
        [
            n("index.md", 1),
            n("notes/peppers.md", 1),
            n("notes/compost.md", 2)
        ]
    );
    let only_out = index.links("notes/tomatoes.md", Direction::Out, 9).unwrap();
    assert_eq!(
        only_out.neighbours,
        [
            n("index.md", 1),
            n("notes/peppers.md", 1),
            n("notes/compost.md", 2)
        ]
    );
    assert_eq!(
        index
            .links("notes/compost.md", Direction::In, 3)
            .unwrap()
            .neighbours,
        [n("index.md", 1), n("notes/tomatoes.md", 2)]
    );
    assert_eq!(
        index.links("nope.md", Direction::Both, 1).unwrap_err(),
        Error::NotFound("nope.md".to_owned())
    );
}

#[test]
fn related_fuses_graph_and_shared_list_values() {
    let index = index();
    let related = index.related("notes/tomatoes.md", 10).unwrap();
    let got: Vec<(&str, Vec<&str>)> = related
        .iter()
        .map(|r| {
            (
                r.path.as_str(),
                r.reasons.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("notes/peppers.md", vec!["link:1", "shared:tags=vegetables"]),
            ("archive/old-tools.md", vec!["shared:tags=summer"]),
            ("index.md", vec!["link:1"]),
            ("notes/compost.md", vec!["link:2"]),
        ]
    );
    assert_eq!(index.related("notes/tomatoes.md", 1).unwrap().len(), 1);
}

#[test]
fn stats_count_documents_sections_and_links() {
    let stats = index().stats();
    assert_eq!(
        (stats.docs, stats.sections, stats.links, stats.unresolved),
        (5, 10, 9, 1)
    );
    assert!(stats.terms > 20);
}

#[test]
fn builds_are_deterministic() {
    let (a, b) = (index(), index());
    for text in ["watering", "the pile", "peppers heat staking"] {
        let query = SearchQuery {
            text: text.to_owned(),
            per_doc: None,
            ..SearchQuery::default()
        };
        assert_eq!(a.search(&query).unwrap(), b.search(&query).unwrap());
    }
}

#[test]
fn results_serialize_for_json_output() {
    let index = index();
    let links = index.links("index.md", Direction::Both, 1).unwrap();
    let json = serde_json::to_value(&links).unwrap();
    assert_eq!(
        json["out"][2],
        json!({
            "line": 4, "kind": "file_relative", "raw": "img/plan.png", "text": "the plan",
            "embed": true, "target": {"resolved": {"path": "img/plan.png", "anchor": null}}
        })
    );
    assert_eq!(
        json["out"][4]["target"],
        json!({"unresolved": "nothing at notes/missing.md"})
    );
    assert_eq!(json["in"][0]["title"], json!("Compost"));
    assert_eq!(json["neighbours"][0]["distance"], json!(1));

    let hits = index
        .search(&SearchQuery {
            text: "watering".to_owned(),
            ..SearchQuery::default()
        })
        .unwrap();
    let hit = serde_json::to_value(&hits[0]).unwrap();
    assert_eq!(hit["lines"], json!([12, 15]));
    assert_eq!(hit["heading"], json!(["Watering schedule"]));
    let related = serde_json::to_value(index.related("notes/tomatoes.md", 1).unwrap()).unwrap();
    assert_eq!(related[0]["reasons"][0], json!("link:1"));
    let rows =
        serde_json::to_value(index.query(&Filter::default(), None, Some(1)).unwrap()).unwrap();
    assert_eq!(rows[0]["frontmatter"]["status"], json!("done"));
}

#[test]
fn documents_are_kept_sorted_and_found_by_path() {
    let index = index();
    let docs = index.documents();
    assert_eq!(docs.len(), index.stats().docs);
    assert!(docs.windows(2).all(|w| w[0].path < w[1].path));
    let first = &docs[0].path;
    assert_eq!(index.document(first).map(|d| &d.path), Some(first));
    assert!(index.document("no/such.md").is_none());
}
