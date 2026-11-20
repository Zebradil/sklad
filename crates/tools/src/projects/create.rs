use std::collections::HashMap;
use std::path::PathBuf;

use jiff::Timestamp;
use kbmcp_domain::slug::slugify;
use kbmcp_storage::write::{Mutation, WriteRequest};
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::date::validate_iso_date;
use crate::error;
use crate::write::id::nanoid12;
use crate::write::task_edit::new_line;
use crate::write::{WriteCtx, WriteResult, map_write_error};

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskSpec {
    pub text: String,
    #[serde(default)]
    pub due: Option<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    pub title: String,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub goal: Option<String>,
    #[serde(default)]
    pub initial_tasks: Vec<TaskSpec>,
    #[serde(default)]
    pub dry_run: bool,
}

pub async fn run(
    ctx: &WriteCtx,
    identity: kbmcp_auth::TokenIdentity,
    args: Args,
) -> Result<CallToolResult, ErrorData> {
    if args.title.trim().is_empty() {
        return Err(error::invalid_args("title", "must not be empty"));
    }
    let slug = match args.slug.clone() {
        Some(s) => {
            let s = s.trim().to_owned();
            if s.is_empty() {
                return Err(error::invalid_args("slug", "must not be empty"));
            }
            s
        }
        None => slugify(&args.title),
    };
    let (path, is_folder) = crate::write::entry_path(ctx.root.path(), "projects", &slug);
    if is_folder {
        return Err(error::invalid_args(
            "slug",
            &format!("projects/{slug}/ already exists as a folder"),
        ));
    }

    let today = Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .strftime("%Y-%m-%d")
        .to_string();

    let mut tasks_section = String::new();
    for (i, t) in args.initial_tasks.iter().enumerate() {
        if t.text.trim().is_empty() {
            return Err(error::invalid_args(
                &format!("initial_tasks[{i}].text"),
                "must not be empty",
            ));
        }
        if let Some(d) = &t.due {
            validate_iso_date(d)
                .map_err(|m| error::invalid_args(&format!("initial_tasks[{i}].due"), m))?;
        }
        let id = nanoid12().map_err(error::internal)?;
        let line = new_line(
            t.text.trim(),
            t.due.as_deref(),
            None,
            None,
            None,
            None,
            &[],
            &id,
        );
        tasks_section.push_str(&line);
        tasks_section.push('\n');
    }

    let mut vars: HashMap<&str, String> = HashMap::new();
    vars.insert("title", args.title.clone());
    vars.insert("slug", slug.clone());
    vars.insert("today", today.clone());
    vars.insert("tags", crate::write::format_tags(&args.tags));
    vars.insert("goal", args.goal.clone().unwrap_or_default());
    vars.insert("initial_tasks", tasks_section.clone());

    let raw_template = ctx.templates.get("project").unwrap_or_default();
    let body = ctx
        .templates
        .render("project", &vars)
        .unwrap_or_else(|_| default_project_body(&args, &slug, &today, &tasks_section));
    let body = crate::write::ensure_tags(&body, &args.tags);
    // A template with the placeholder already routes the argument in; forcing
    // the section on top of it would write the value twice.
    let goal = match crate::write::has_placeholder(&raw_template, "goal") {
        true => "",
        false => vars["goal"].as_str(),
    };
    let tasks = match crate::write::has_placeholder(&raw_template, "initial_tasks") {
        true => "",
        false => tasks_section.as_str(),
    };
    let body = crate::write::ensure_section(&body, &["Goal", "Goals"], goal);
    let body = crate::write::ensure_section(&body, &["Tasks"], tasks);

    if !args.dry_run {
        let parent = ctx.root.path().join("projects");
        tokio::fs::create_dir_all(&parent)
            .await
            .map_err(error::internal)?;
    }

    let req = WriteRequest {
        path: PathBuf::from(&path),
        mutation: Mutation::Create(body),
        expected_sha: None,
        dry_run: args.dry_run,
        tool_name: "projects_create",
        summary: format!("create project {slug}"),
        identity,
    };

    let outcome = ctx.pipeline.execute(req).await.map_err(map_write_error)?;
    let result = WriteResult::from_outcome(&outcome, args.dry_run);
    let value = serde_json::to_value(&result).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}

fn default_project_body(args: &Args, slug: &str, today: &str, tasks_section: &str) -> String {
    let goal = args.goal.clone().unwrap_or_default();
    let tags = crate::write::format_tags(&args.tags);
    let mut body = String::new();
    body.push_str("---\n");
    body.push_str("status: active\n");
    body.push_str(&format!("tags: {tags}\n"));
    body.push_str(&format!("started: {today}\n"));
    body.push_str("---\n\n");
    body.push_str(&format!("# {}\n\n", args.title));
    body.push_str(&format!("> slug: {slug}\n\n"));
    if !goal.is_empty() {
        body.push_str("## Goal\n\n");
        body.push_str(&goal);
        body.push_str("\n\n");
    }
    body.push_str("## Tasks\n\n");
    if !tasks_section.is_empty() {
        body.push_str(tasks_section);
        body.push('\n');
    }
    body.push_str("## Notes\n");
    body
}
