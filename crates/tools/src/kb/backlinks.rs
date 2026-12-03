//! `kb_backlinks` — the documents whose links resolve to a target, in any of
//! the three link styles, from the index's link graph (plan 13 §9).

use std::sync::Arc;

use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sklad_core::{Link, resolve};
use sklad_retrieval::Direction;
use sklad_storage::kb::Kb;

use crate::error;

const DEFAULT_LIMIT: u32 = 50;
const MAX_LIMIT: u32 = 200;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// What to find references to: a vault path (`projects/foo.md`, `.md`
    /// optional), a unique file name (`foo`), or a unique note title,
    /// matched case-insensitively.
    pub target: String,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct BacklinkHit {
    pub path: String,
    pub kind: String,
    pub slug: String,
    pub title: String,
    /// Each link from this document to the target.
    pub links: Vec<LinkRef>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct LinkRef {
    pub line: usize,
    /// Heading trail of the section holding the link.
    pub heading: Vec<String>,
    /// The anchor the link points at in the target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor: Option<String>,
    /// An image or `![[embed]]`.
    pub embed: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct BacklinksResult {
    pub target: Option<String>,
    pub items: Vec<BacklinkHit>,
}

pub async fn run(kb: &Arc<Kb>, args: Args) -> Result<CallToolResult, ErrorData> {
    let target = args.target.trim();
    if target.is_empty() {
        return Err(error::invalid_args("target", "must not be empty"));
    }
    let limit = args.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as usize;
    let s = kb.snapshot();

    // Resolved as a wikilink (by path, then by unique file name), else as a
    // unique note title.
    let by_title = || {
        let mut hits = s
            .docs()
            .iter()
            .filter(|d| d.title.eq_ignore_ascii_case(target));
        match (hits.next(), hits.next()) {
            (Some(d), None) => Some(d.path.clone()),
            _ => None,
        }
    };
    let Some(resolved) = resolve("", &Link::wiki(target), &s.vault)
        .ok()
        .map(|r| r.path)
        .or_else(by_title)
    else {
        let empty = BacklinksResult {
            target: None,
            items: Vec::new(),
        };
        return Ok(CallToolResult::structured(
            serde_json::to_value(&empty).map_err(error::internal)?,
        ));
    };

    let mut items: Vec<BacklinkHit> = Vec::new();
    if s.doc(&resolved).is_some() {
        let graph = s
            .index
            .links(&resolved, Direction::In, 1)
            .map_err(error::internal)?;
        for l in graph.inbound {
            let r = LinkRef {
                line: l.line,
                heading: l.heading,
                anchor: l.anchor,
                embed: l.embed,
            };
            match items.iter().position(|i| i.path == l.path) {
                Some(i) => items[i].links.push(r),
                None if items.len() < limit => {
                    let (kind, slug) = crate::kb::kind_slug(&s, &l.path);
                    items.push(BacklinkHit {
                        path: l.path,
                        kind,
                        slug,
                        title: l.title,
                        links: vec![r],
                    });
                }
                None => {}
            }
        }
    }

    let result = BacklinksResult {
        target: Some(resolved),
        items,
    };
    let value = serde_json::to_value(&result).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}
