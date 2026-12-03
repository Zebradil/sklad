//! The fixture's definition against a real KB, read-only. Prints
//! counts only, never paths or contents.
//!
//! `KB_ROOT=/path/to/kb cargo test -p sklad-framework --test real_kb -- --ignored --nocapture`

use std::collections::BTreeMap;
use std::path::PathBuf;

use sklad_core::Vault;
use sklad_framework::{Audience, Framework, Role};

#[test]
#[ignore = "reads the real KB at $KB_ROOT"]
fn counts_on_the_real_kb() {
    let Some(kb) = std::env::var_os("KB_ROOT").map(PathBuf::from) else {
        eprintln!("KB_ROOT is not set; skipping");
        return;
    };
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/vault");
    let fw = Framework::load(&fixture).unwrap();

    // Never opened, whatever the definition says.
    let mut exclude = vec![
        "artifacts/".to_owned(),
        ".claude/".to_owned(),
        "*secrets*".to_owned(),
    ];
    exclude.extend(fw.exclude());
    let exclude: Vec<&str> = exclude.iter().map(String::as_str).collect();
    let walk = Vault::walk(&kb, &exclude);

    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    let mut unclassified = 0;
    for doc in &walk.documents {
        match fw.classify(&doc.path) {
            Some(c) => {
                let role = if c.role == Role::Member {
                    " member"
                } else {
                    ""
                };
                let archived = if c.archived { " archived" } else { "" };
                *kinds
                    .entry(format!("{}{role}{archived}", c.kind))
                    .or_default() += 1;
            }
            None => unclassified += 1,
        }
    }
    let mut rules: BTreeMap<String, usize> = BTreeMap::new();
    for v in fw.check(&walk.documents, &walk.files) {
        *rules
            .entry(format!("{} {}", v.severity, v.rule))
            .or_default() += 1;
    }
    let tasks: usize = walk.documents.iter().map(|d| fw.parse_tasks(d).len()).sum();

    println!(
        "files {}, documents {}, walk errors {}",
        walk.files.len(),
        walk.documents.len(),
        walk.errors.len()
    );
    println!("documents per kind:");
    for (k, n) in &kinds {
        println!("  {k}: {n}");
    }
    println!("unclassified markdown (docs included): {unclassified}");
    println!("tasks parsed: {tasks}");
    println!("violations per rule:");
    for (r, n) in &rules {
        println!("  {r}: {n}");
    }
    println!(
        "conventions block: {} bytes",
        fw.conventions(Audience::Agents).len()
    );
}
