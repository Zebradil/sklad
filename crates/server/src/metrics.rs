//! Prometheus metrics registry + Prometheus HTTP exporter on a separate
//! localhost-only listener (choice B from sub-plan 08).
//!
//! Metric naming follows the `kbmcp_*` prefix. Labels are bounded — only
//! `tool`, `outcome`, `category`, `kind`, `tier`, `reason` are used. User-
//! supplied values (paths, slugs) are NEVER label values, with one deliberate
//! exception: `kbmcp_share_views_total` carries the vault `path`, and is only
//! incremented once that path has resolved to a real Markdown file inside the
//! KB — so its cardinality is bounded by KB size, not by client input.

use std::net::SocketAddr;

use metrics_exporter_prometheus::{Matcher, PrometheusBuilder};

/// Install the Prometheus exporter on `listen`. Spawns the exporter on the
/// global recorder; returns `Err` if the listener bind failed.
pub fn install(listen: SocketAddr) -> anyhow::Result<()> {
    let builder = PrometheusBuilder::new()
        .with_http_listener(listen)
        // 1ms .. 10s histogram buckets — matches `kbmcp_request_duration_seconds`.
        .set_buckets_for_metric(
            Matcher::Full("kbmcp_request_duration_seconds".to_owned()),
            &[
                0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
            ],
        )?;
    builder.install()?;

    // Register descriptions up-front so /metrics output is self-documenting
    // even before any samples land.
    describe();

    Ok(())
}

fn describe() {
    use metrics::{describe_counter, describe_gauge, describe_histogram};

    describe_counter!(
        "kbmcp_requests_total",
        "Total MCP tool calls processed, by outcome label."
    );
    describe_histogram!(
        "kbmcp_request_duration_seconds",
        "MCP tool call wall-clock latency, by tool label."
    );
    describe_counter!(
        "kbmcp_tool_calls_total",
        "Per-tool call counter, labelled by outcome."
    );
    describe_counter!(
        "kbmcp_write_conflicts_total",
        "Write pipeline conflict count, labelled by tool."
    );
    describe_counter!(
        "kbmcp_policy_hits_total",
        "Policy engine block hits, labelled by category."
    );
    describe_gauge!(
        "kbmcp_index_entities",
        "Number of entities indexed (sampled periodically)."
    );
    describe_gauge!(
        "kbmcp_index_tasks",
        "Number of tasks indexed (sampled periodically)."
    );
    describe_counter!(
        "kbmcp_watcher_events_total",
        "Filesystem watcher events processed, labelled by kind."
    );
    describe_gauge!(
        "kbmcp_git_repo_size_bytes",
        "Size of the KB .git directory in bytes (sampled hourly)."
    );
    describe_counter!(
        "kbmcp_share_views_total",
        "Successful web page views, labelled by tier (owner/share) and vault path."
    );
    describe_counter!(
        "kbmcp_share_lookup_failures_total",
        "Failed /s/<id> lookups by internal reason; externally all are the same 404."
    );
}
