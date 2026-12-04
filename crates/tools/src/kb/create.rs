//! `kb_create` — `sklad new` as one commit: a unit of any kind, or a
//! standalone template, at the path the definition gives (plan 12 §4).

use std::collections::BTreeMap;
use std::path::PathBuf;

use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;
use sklad_framework::{NewError, NewOptions, Severity};
use sklad_storage::write::{Mutation, WriteRequest};

use crate::write::{WriteCtx, WriteResult, map_write_error};

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// A kind (see `kb_kinds`) or a standalone template.
    ///
    /// Typed as a plain string; the server lists the allowed values from the
    /// KB's definition when it lists its tools.
    pub kind: String,
    pub title: String,
    /// Path placeholders: `slug` (default: from the title), `path` (the
    /// directory prefix of a `{path}` pattern, e.g. `linux`), and any other
    /// placeholder the kind's pattern names.
    #[serde(default)]
    pub bind: BTreeMap<String, String>,
    /// Frontmatter fields to set, checked against the kind's schema, e.g.
    /// `{"tags": ["x"]}`.
    #[serde(default)]
    pub set: BTreeMap<String, serde_json::Value>,
    /// Where a standalone template goes; must classify under the definition.
    #[serde(default)]
    pub path: Option<String>,
    /// Markdown appended below the rendered template, in the same commit. A
    /// result that fails the KB's error-level checks is refused.
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
}

pub async fn run(
    ctx: &WriteCtx,
    identity: sklad_auth::TokenIdentity,
    args: Args,
) -> Result<CallToolResult, ErrorData> {
    let title = args.title.trim();
    if title.is_empty() {
        return Err(crate::error::invalid_args("title", "must not be empty"));
    }
    if let Some((k, _)) = args
        .bind
        .iter()
        .find(|(_, v)| v.split('/').any(|seg| seg == ".." || seg == "."))
    {
        return Err(crate::error::invalid_args(
            "bind",
            &format!("`{k}` must not contain `.` or `..` segments"),
        ));
    }
    let s = ctx.kb.snapshot();
    let opts = NewOptions {
        now: crate::write::now_in(&ctx.journal_tz),
        bind: args.bind,
        set: args.set.into_iter().collect(),
        path: args
            .path
            .map(|p| p.trim().trim_start_matches('/').to_owned()),
    };
    let file = crate::write::new_unit(&s, args.kind.trim(), title, &opts)?;
    if file.existing {
        // A `unique` kind (one per day, say) already has this unit.
        return Err(crate::error::invalid_args(
            "kind",
            &format!(
                "{} already exists; read it with kb_read and change it with kb_edit",
                file.path
            ),
        ));
    }
    let content = match args
        .body
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty())
    {
        Some(body) => format!("{}\n\n{body}\n", file.content.trim_end()),
        None => file.content,
    };
    if !file.path.ends_with(".md") {
        return Err(crate::error::invalid_args(
            "path",
            "only markdown files can be created",
        ));
    }
    // As `sklad new` does (plan 12 §4 step 6): errors refuse, the rest is
    // reported.
    let (errors, violations): (Vec<_>, Vec<_>) = crate::write::check(&s, &file.path, &content)
        .into_iter()
        .partition(|v| v.severity == Severity::Error);
    if !errors.is_empty() {
        return Err(crate::write::new_error(NewError::Invalid(errors)));
    }

    let req = WriteRequest {
        path: PathBuf::from(&file.path),
        mutation: Mutation::Create(content),
        expected_sha: None,
        dry_run: args.dry_run,
        tool_name: "kb_create",
        summary: format!("create {} {title}", args.kind.trim()),
        identity,
    };
    let outcome = ctx.pipeline.execute(req).await.map_err(map_write_error)?;
    let mut result = WriteResult::from_outcome(&outcome, args.dry_run);
    result.violations = violations;
    result.into_tool_result()
}
