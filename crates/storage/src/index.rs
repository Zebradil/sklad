use std::path::Path;
use std::time::UNIX_EPOCH;

use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};

use kbmcp_domain::entity::Entity;
use kbmcp_domain::tasks::TaskLine;

#[derive(Debug, Clone)]
pub struct Index {
    pool: SqlitePool,
}

#[derive(Debug, Clone)]
pub struct EntityRow {
    pub path: String,
    pub kind: String,
    pub slug: String,
    pub status: Option<String>,
    pub started: Option<String>,
    pub captured: Option<String>,
    pub tags_json: String,
    pub frontmatter_json: String,
    pub body_text: String,
    pub mtime: i64,
    pub blob_sha: String,
}

#[derive(Debug, Clone)]
pub struct TaskRow {
    pub id: i64,
    pub file_path: String,
    pub line_no: i64,
    pub text_normalized: String,
    pub text_raw: String,
    pub id_marker: Option<String>,
    pub due: Option<String>,
    pub scheduled: Option<String>,
    pub start: Option<String>,
    pub done_date: Option<String>,
    pub priority: Option<i32>,
    pub recurrence: Option<String>,
    pub done: bool,
    pub in_progress: bool,
    pub cancelled: bool,
    pub tags_json: String,
}

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub path: String,
    pub kind: String,
    pub slug: String,
    pub snippet: String,
    pub rank: f64,
    pub blob_sha: String,
}

#[derive(Debug, Clone, Default)]
pub struct SearchFilters {
    pub kinds: Vec<String>,
    pub status: Option<String>,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Default, Copy, PartialEq, Eq)]
pub enum SortBy {
    #[default]
    Path,
    CapturedDesc,
}

#[derive(Debug, Clone, Default)]
pub struct ListFilters {
    pub status: Option<String>,
    pub tags: Vec<String>,
    pub since: Option<i64>,
    pub sort_by: SortBy,
}

#[derive(Debug, Clone)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone)]
pub enum DueRange {
    Today(String),
    Overdue(String),
    Upcoming(String, i32),
    Range(String, String),
}

#[derive(Debug, Clone)]
pub struct Stats {
    pub entities: usize,
    pub tasks: usize,
}

impl Index {
    pub async fn open(path: &Path) -> anyhow::Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            tokio::fs::create_dir_all(parent).await?;
        }

        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .foreign_keys(true);

        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(options)
            .await?;

        let index = Self { pool };
        index.migrate().await?;
        Ok(index)
    }

    pub async fn open_in_memory() -> anyhow::Result<Self> {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(":memory:")
                    .foreign_keys(true),
            )
            .await?;

        let index = Self { pool };
        index.migrate().await?;
        Ok(index)
    }

    async fn migrate(&self) -> anyhow::Result<()> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS entities (
                path TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                slug TEXT NOT NULL,
                status TEXT,
                started TEXT,
                captured TEXT,
                tags_json TEXT NOT NULL,
                frontmatter_json TEXT NOT NULL,
                body_text TEXT NOT NULL,
                mtime INTEGER NOT NULL,
                blob_sha TEXT NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;

        // Idempotent column addition for databases created before `captured` was added.
        sqlx::query("ALTER TABLE entities ADD COLUMN captured TEXT")
            .execute(&self.pool)
            .await
            .ok();

        sqlx::query("CREATE INDEX IF NOT EXISTS entities_kind ON entities(kind)")
            .execute(&self.pool)
            .await?;
        sqlx::query("CREATE INDEX IF NOT EXISTS entities_status ON entities(status)")
            .execute(&self.pool)
            .await?;
        sqlx::query("CREATE INDEX IF NOT EXISTS entities_kind_slug ON entities(kind, slug)")
            .execute(&self.pool)
            .await?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS entities_captured ON entities(captured) WHERE captured IS NOT NULL",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS tasks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                file_path TEXT NOT NULL,
                line_no INTEGER NOT NULL,
                text_normalized TEXT NOT NULL,
                text_raw TEXT NOT NULL,
                id_marker TEXT,
                due TEXT,
                scheduled TEXT,
                start TEXT,
                done_date TEXT,
                priority INTEGER,
                recurrence TEXT,
                done INTEGER NOT NULL,
                in_progress INTEGER NOT NULL,
                cancelled INTEGER NOT NULL,
                tags_json TEXT NOT NULL,
                FOREIGN KEY (file_path) REFERENCES entities(path) ON DELETE CASCADE
            )",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query("CREATE INDEX IF NOT EXISTS tasks_file ON tasks(file_path)")
            .execute(&self.pool)
            .await?;
        sqlx::query("CREATE INDEX IF NOT EXISTS tasks_due ON tasks(due) WHERE done = 0")
            .execute(&self.pool)
            .await?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS tasks_marker ON tasks(id_marker) WHERE id_marker IS NOT NULL",
        )
        .execute(&self.pool)
        .await?;

        // FTS5. An index built before the tokenizer was pinned is dropped
        // rather than migrated: `full_reindex` runs at every startup and
        // upserts every file unconditionally, so it refills on boot.
        let existing_fts: Option<String> =
            sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE type='table' AND name='fts'")
                .fetch_optional(&self.pool)
                .await?;

        let stale = existing_fts
            .as_deref()
            .is_some_and(|sql| !sql.contains(FTS_TOKENIZE));
        if stale {
            sqlx::query("DROP TABLE fts").execute(&self.pool).await?;
        }

        if existing_fts.is_none() || stale {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "CREATE VIRTUAL TABLE fts USING fts5(
                    path UNINDEXED,
                    kind UNINDEXED,
                    slug,
                    body_text,
                    task_text,
                    tags,
                    tokenize = '{FTS_TOKENIZE}'
                )"
            )))
            .execute(&self.pool)
            .await?;
        }

        Ok(())
    }

    pub async fn upsert_entity(
        &self,
        entity: &Entity,
        task_lines: &[TaskLine],
    ) -> anyhow::Result<()> {
        let path_str = normalize_path_sep(&entity.path.to_string_lossy());
        let kind_str = entity.kind.to_string();
        let mut all_tags: Vec<String> = entity.frontmatter.tags.clone();
        let body_tags = kbmcp_domain::tasks::extract_tags(&entity.body);
        all_tags.extend(body_tags);
        let mut seen = std::collections::HashSet::new();
        all_tags.retain(|t| seen.insert(t.clone()));
        let tags_json = serde_json::to_string(&all_tags)?;
        // YAML allows mapping keys JSON has no room for — `foo: {{bar}}` is a
        // flow mapping keyed by another mapping, and Templater placeholders in
        // frontmatter produce exactly that. Index the file with its extra
        // frontmatter dropped rather than failing the whole reindex, which is
        // fatal at startup.
        let fm_json = serde_json::to_string(&entity.frontmatter).unwrap_or_else(|e| {
            tracing::warn!(
                path = %path_str,
                error = %e,
                "frontmatter is not representable as JSON; indexing without it"
            );
            "{}".to_owned()
        });
        let mtime = entity
            .mtime
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;

        let mut tx = self.pool.begin().await?;

        // Delete old FTS rows for this entity
        sqlx::query("DELETE FROM fts WHERE path = ?")
            .bind(&path_str)
            .execute(&mut *tx)
            .await?;

        // Delete old tasks
        sqlx::query("DELETE FROM tasks WHERE file_path = ?")
            .bind(&path_str)
            .execute(&mut *tx)
            .await?;

        // Upsert entity
        sqlx::query(
            "INSERT OR REPLACE INTO entities (path, kind, slug, status, started, captured, tags_json, frontmatter_json, body_text, mtime, blob_sha)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&path_str)
        .bind(&kind_str)
        .bind(&entity.slug)
        .bind(&entity.frontmatter.status)
        .bind(&entity.frontmatter.started)
        .bind(&entity.frontmatter.captured)
        .bind(&tags_json)
        .bind(&fm_json)
        .bind(&entity.body)
        .bind(mtime)
        .bind(&entity.blob_sha)
        .execute(&mut *tx)
        .await?;

        // Insert tasks
        let mut all_task_text = String::new();
        for task in task_lines {
            let task_tags_json = serde_json::to_string(&task.tags)?;
            let priority_int = task.priority.map(|p| p as i32);

            sqlx::query(
                "INSERT INTO tasks (file_path, line_no, text_normalized, text_raw, id_marker, due, scheduled, start, done_date, priority, recurrence, done, in_progress, cancelled, tags_json)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&path_str)
            .bind(task.line_no as i64)
            .bind(&task.text)
            .bind(&task.raw)
            .bind(&task.id_marker)
            .bind(&task.due)
            .bind(&task.scheduled)
            .bind(&task.start)
            .bind(&task.done_date)
            .bind(priority_int)
            .bind(&task.recurrence)
            .bind(task.done)
            .bind(task.in_progress)
            .bind(task.cancelled)
            .bind(&task_tags_json)
            .execute(&mut *tx)
            .await?;

            if !all_task_text.is_empty() {
                all_task_text.push(' ');
            }
            all_task_text.push_str(&task.text);
        }

        // Insert FTS row
        sqlx::query(
            "INSERT INTO fts (path, kind, slug, body_text, task_text, tags)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(&path_str)
        .bind(&kind_str)
        .bind(&entity.slug)
        .bind(&entity.body)
        .bind(&all_task_text)
        .bind(&tags_json)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(())
    }

    pub async fn delete_entity(&self, path: &str) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;

        sqlx::query("DELETE FROM fts WHERE path = ?")
            .bind(path)
            .execute(&mut *tx)
            .await?;

        // tasks deleted via CASCADE
        sqlx::query("DELETE FROM entities WHERE path = ?")
            .bind(path)
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;
        Ok(())
    }

    pub async fn delete_entities_under(&self, dir_prefix: &str) -> anyhow::Result<u64> {
        let prefix_pattern = format!("{}/", dir_prefix.trim_end_matches('/'));
        let glob_pattern = format!("{}*", escape_glob(&prefix_pattern));
        let mut tx = self.pool.begin().await?;

        sqlx::query("DELETE FROM fts WHERE path GLOB ?")
            .bind(&glob_pattern)
            .execute(&mut *tx)
            .await?;

        // tasks deleted via CASCADE
        let result = sqlx::query("DELETE FROM entities WHERE path GLOB ?")
            .bind(&glob_pattern)
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;
        Ok(result.rows_affected())
    }

    /// Full-text search, most precise match first: every term must be present.
    /// When that finds nothing, retry once with a prefix-OR query, so a caller
    /// who guessed one term wrong (or typed half a word) still gets the hits
    /// its other terms earned instead of an empty page.
    pub async fn search(
        &self,
        query: &str,
        filters: &SearchFilters,
        limit: i64,
    ) -> anyhow::Result<Vec<SearchHit>> {
        let Some(all_terms) = sanitize_fts_query(query) else {
            return Ok(vec![]);
        };

        let hits = self.search_fts(&all_terms, filters, limit).await?;
        if !hits.is_empty() {
            return Ok(hits);
        }
        match fuzzy_fts_query(query).filter(|q| *q != all_terms) {
            Some(fuzzy) => self.search_fts(&fuzzy, filters, limit).await,
            None => Ok(hits),
        }
    }

    async fn search_fts(
        &self,
        fts_query: &str,
        filters: &SearchFilters,
        limit: i64,
    ) -> anyhow::Result<Vec<SearchHit>> {
        let limit = limit.max(1);

        let mut sql = String::from(
            "SELECT fts.path, fts.kind, fts.slug, entities.blob_sha, snippet(fts, -1, '<mark>', '</mark>', '...', 32) as snip, bm25(fts) as rank
             FROM fts
             JOIN entities ON entities.path = fts.path
             WHERE fts MATCH ?",
        );
        let mut binds: Vec<String> = vec![fts_query.to_owned()];

        if !filters.kinds.is_empty() {
            let placeholders = filters
                .kinds
                .iter()
                .map(|_| "?")
                .collect::<Vec<_>>()
                .join(", ");
            sql.push_str(&format!(" AND entities.kind IN ({placeholders})"));
            binds.extend(filters.kinds.iter().cloned());
        }
        if let Some(ref status) = filters.status {
            sql.push_str(" AND entities.status = ?");
            binds.push(status.clone());
        }
        for tag in &filters.tags {
            sql.push_str(" AND entities.tags_json LIKE ? ESCAPE '\\'");
            let json_tag =
                serde_json::to_string(tag.as_str()).unwrap_or_else(|_| format!("\"{}\"", tag));
            binds.push(format!("%{}%", escape_like(&json_tag)));
        }

        sql.push_str(" ORDER BY rank LIMIT ?");
        binds.push(limit.to_string());

        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql));
        for b in &binds {
            q = q.bind(b);
        }

        let rows = q.fetch_all(&self.pool).await?;

        Ok(rows
            .iter()
            .map(|r| SearchHit {
                path: r.get("path"),
                kind: r.get("kind"),
                slug: r.get("slug"),
                snippet: r.get("snip"),
                rank: r.get("rank"),
                blob_sha: r.get("blob_sha"),
            })
            .collect())
    }

    pub async fn list_entities(
        &self,
        kind: Option<&str>,
        filters: &ListFilters,
        cursor: Option<&str>,
        limit: i64,
    ) -> anyhow::Result<Page<EntityRow>> {
        let kinds: Vec<String> = kind.into_iter().map(|s| s.to_owned()).collect();
        self.list_entities_in(&kinds, filters, cursor, limit).await
    }

    /// List entities matching any of the supplied `kinds` (empty = no kind filter).
    pub async fn list_entities_in(
        &self,
        kinds: &[String],
        filters: &ListFilters,
        cursor: Option<&str>,
        limit: i64,
    ) -> anyhow::Result<Page<EntityRow>> {
        let limit = limit.max(1);

        let mut sql = String::from("SELECT * FROM entities WHERE 1=1");
        let mut binds: Vec<String> = vec![];

        if !kinds.is_empty() {
            let placeholders = kinds.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
            sql.push_str(&format!(" AND kind IN ({placeholders})"));
            binds.extend(kinds.iter().cloned());
        }
        if let Some(ref status) = filters.status {
            sql.push_str(" AND status = ?");
            binds.push(status.clone());
        }
        for tag in &filters.tags {
            sql.push_str(" AND tags_json LIKE ? ESCAPE '\\'");
            let json_tag =
                serde_json::to_string(tag.as_str()).unwrap_or_else(|_| format!("\"{}\"", tag));
            binds.push(format!("%{}%", escape_like(&json_tag)));
        }
        if let Some(since) = filters.since {
            sql.push_str(" AND mtime >= ?");
            binds.push(since.to_string());
        }

        match filters.sort_by {
            SortBy::Path => {
                if let Some(cursor) = cursor {
                    sql.push_str(" AND path > ?");
                    binds.push(cursor.to_owned());
                }
                sql.push_str(" ORDER BY path LIMIT ?");
            }
            SortBy::CapturedDesc => {
                if let Some(cursor) = cursor {
                    // Cursor format: "N|{path}" for NULL captured, "V{captured}|{path}" for Some.
                    // The tag prefix avoids ambiguity between NULL and Some("").
                    if let Some(path_after) = cursor.strip_prefix("N|") {
                        sql.push_str(" AND (captured IS NULL AND path > ?)");
                        binds.push(path_after.to_owned());
                    } else if let Some(rest) = cursor.strip_prefix('V') {
                        let (cap, path_after) = rest.split_once('|').unwrap_or((rest, ""));
                        sql.push_str(
                            " AND (captured < ? OR (captured = ? AND path > ?) OR captured IS NULL)",
                        );
                        binds.push(cap.to_owned());
                        binds.push(cap.to_owned());
                        binds.push(path_after.to_owned());
                    } else {
                        anyhow::bail!("invalid cursor for CapturedDesc: {cursor:?}");
                    }
                }
                sql.push_str(" ORDER BY captured DESC NULLS LAST, path LIMIT ?");
            }
        }

        let fetch_limit = limit.saturating_add(1);
        binds.push(fetch_limit.to_string());

        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql));
        for b in &binds {
            q = q.bind(b);
        }

        let rows = q.fetch_all(&self.pool).await?;

        let has_more = rows.len() as i64 > limit;
        let take = if has_more { limit as usize } else { rows.len() };

        let items: Vec<EntityRow> = rows[..take]
            .iter()
            .map(|r| EntityRow {
                path: r.get("path"),
                kind: r.get("kind"),
                slug: r.get("slug"),
                status: r.get("status"),
                started: r.get("started"),
                captured: r.get("captured"),
                tags_json: r.get("tags_json"),
                frontmatter_json: r.get("frontmatter_json"),
                body_text: r.get("body_text"),
                mtime: r.get("mtime"),
                blob_sha: r.get("blob_sha"),
            })
            .collect();

        let next_cursor = if has_more {
            items.last().map(|i| match filters.sort_by {
                SortBy::Path => i.path.clone(),
                SortBy::CapturedDesc => match i.captured.as_deref() {
                    None => format!("N|{}", i.path),
                    Some(cap) => format!("V{}|{}", cap, i.path),
                },
            })
        } else {
            None
        };

        Ok(Page { items, next_cursor })
    }

    pub async fn get_entity(&self, path: &str) -> anyhow::Result<Option<EntityRow>> {
        let row = sqlx::query("SELECT * FROM entities WHERE path = ?")
            .bind(path)
            .fetch_optional(&self.pool)
            .await?;

        Ok(row.map(|r| EntityRow {
            path: r.get("path"),
            kind: r.get("kind"),
            slug: r.get("slug"),
            status: r.get("status"),
            started: r.get("started"),
            captured: r.get("captured"),
            tags_json: r.get("tags_json"),
            frontmatter_json: r.get("frontmatter_json"),
            body_text: r.get("body_text"),
            mtime: r.get("mtime"),
            blob_sha: r.get("blob_sha"),
        }))
    }

    pub async fn get_entity_by_kind_slug(
        &self,
        kind: &str,
        slug: &str,
    ) -> anyhow::Result<Option<EntityRow>> {
        let row = sqlx::query("SELECT * FROM entities WHERE kind = ? AND slug = ? LIMIT 1")
            .bind(kind)
            .bind(slug)
            .fetch_optional(&self.pool)
            .await?;

        Ok(row.map(|r| EntityRow {
            path: r.get("path"),
            kind: r.get("kind"),
            slug: r.get("slug"),
            status: r.get("status"),
            started: r.get("started"),
            captured: r.get("captured"),
            tags_json: r.get("tags_json"),
            frontmatter_json: r.get("frontmatter_json"),
            body_text: r.get("body_text"),
            mtime: r.get("mtime"),
            blob_sha: r.get("blob_sha"),
        }))
    }

    pub async fn tasks_due(
        &self,
        range: &DueRange,
        limit: i64,
        include_done: bool,
    ) -> anyhow::Result<Vec<TaskRow>> {
        let limit = limit.max(1);
        let status_filter = if include_done {
            ""
        } else {
            "done = 0 AND cancelled = 0 AND "
        };
        let (sql, mut binds) = match range {
            DueRange::Today(date) => (
                format!(
                    "SELECT * FROM tasks WHERE {status_filter}due = ? ORDER BY priority NULLS LAST, due, file_path, line_no LIMIT ?"
                ),
                vec![date.clone()],
            ),
            DueRange::Overdue(today) => (
                format!(
                    "SELECT * FROM tasks WHERE {status_filter}due < ? ORDER BY due, priority NULLS LAST, file_path, line_no LIMIT ?"
                ),
                vec![today.clone()],
            ),
            DueRange::Upcoming(today, days) => {
                let end = add_days(today, *days);
                (
                    format!(
                        "SELECT * FROM tasks WHERE {status_filter}due >= ? AND due <= ? ORDER BY due, priority NULLS LAST, file_path, line_no LIMIT ?"
                    ),
                    vec![today.clone(), end],
                )
            }
            DueRange::Range(from, to) => (
                format!(
                    "SELECT * FROM tasks WHERE {status_filter}due >= ? AND due <= ? ORDER BY due, priority NULLS LAST, file_path, line_no LIMIT ?"
                ),
                vec![from.clone(), to.clone()],
            ),
        };
        binds.push(limit.to_string());

        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql));
        for b in &binds {
            q = q.bind(b);
        }

        let rows = q.fetch_all(&self.pool).await?;

        Ok(rows.iter().map(task_row).collect())
    }

    /// Every task neither done nor cancelled, dated or not, in file order.
    /// Feeds per-project counts on the web home page.
    pub async fn open_tasks(&self, limit: i64) -> anyhow::Result<Vec<TaskRow>> {
        let rows = sqlx::query(
            "SELECT * FROM tasks WHERE done = 0 AND cancelled = 0 ORDER BY file_path, line_no LIMIT ?",
        )
        .bind(limit.max(1))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(task_row).collect())
    }

    pub async fn all_entity_paths(&self) -> anyhow::Result<Vec<String>> {
        let rows = sqlx::query("SELECT path FROM entities ORDER BY path")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.iter().map(|r| r.get("path")).collect())
    }

    /// Stored mtime (epoch seconds) for `path`, or `None` when the path is not
    /// indexed. Lets the watcher and subtree reindex cheaply detect that an
    /// on-disk file already matches its indexed row and skip the parse + upsert.
    pub async fn entity_mtime(&self, path: &str) -> anyhow::Result<Option<i64>> {
        let path = normalize_path_sep(path);
        let row: Option<(i64,)> = sqlx::query_as("SELECT mtime FROM entities WHERE path = ?")
            .bind(&path)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|r| r.0))
    }

    pub async fn entity_count(&self) -> anyhow::Result<i64> {
        let count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM entities")
            .fetch_one(&self.pool)
            .await?;
        Ok(count.0)
    }

    pub async fn task_count(&self) -> anyhow::Result<i64> {
        let count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM tasks")
            .fetch_one(&self.pool)
            .await?;
        Ok(count.0)
    }
}

/// Wrap each whitespace-separated token in double quotes so user input cannot
/// inject FTS5 operators (unmatched quotes, `-`, `NOT`, `AND`, `OR`, etc.).
/// Tokenizer for the `fts` table. `porter` stems, so a search for `debugging`
/// still finds a note that says `debug`. Changing this string rebuilds the
/// index on next startup — see `migrate`.
const FTS_TOKENIZE: &str = "porter unicode61";

fn fts_terms(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .map(|w| w.replace('"', ""))
        .filter(|w| !w.is_empty())
        .collect()
}

/// All terms required (FTS5 space-separation is an implicit AND).
fn sanitize_fts_query(query: &str) -> Option<String> {
    let terms = fts_terms(query);
    if terms.is_empty() {
        return None;
    }
    Some(
        terms
            .iter()
            .map(|t| format!("\"{t}\""))
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// Any term, matched as a prefix. The widened retry behind [`Index::search`].
fn fuzzy_fts_query(query: &str) -> Option<String> {
    let terms = fts_terms(query);
    if terms.is_empty() {
        return None;
    }
    Some(
        terms
            .iter()
            .map(|t| format!("\"{t}\"*"))
            .collect::<Vec<_>>()
            .join(" OR "),
    )
}

fn task_row(r: &sqlx::sqlite::SqliteRow) -> TaskRow {
    TaskRow {
        id: r.get("id"),
        file_path: r.get("file_path"),
        line_no: r.get("line_no"),
        text_normalized: r.get("text_normalized"),
        text_raw: r.get("text_raw"),
        id_marker: r.get("id_marker"),
        due: r.get("due"),
        scheduled: r.get("scheduled"),
        start: r.get("start"),
        done_date: r.get("done_date"),
        priority: r.get("priority"),
        recurrence: r.get("recurrence"),
        done: r.get::<bool, _>("done"),
        in_progress: r.get::<bool, _>("in_progress"),
        cancelled: r.get::<bool, _>("cancelled"),
        tags_json: r.get("tags_json"),
    }
}

fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn escape_glob(s: &str) -> String {
    s.replace('[', "[[]")
        .replace('*', "[*]")
        .replace('?', "[?]")
}

fn normalize_path_sep(s: &str) -> String {
    s.replace('\\', "/")
}

fn add_days(date_str: &str, days: i32) -> String {
    if let Ok(date) = jiff::civil::Date::strptime("%Y-%m-%d", date_str) {
        let span = jiff::Span::new().days(i64::from(days));
        if let Ok(new_date) = date.checked_add(span) {
            return new_date.strftime("%Y-%m-%d").to_string();
        }
    }
    date_str.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_glob_literal_bracket() {
        // A literal `[` must become `[[]` so SQLite GLOB doesn't start a bracket expression.
        assert_eq!(escape_glob("dir[foo]/"), "dir[[]foo]/");
    }

    #[test]
    fn escape_glob_wildcard_chars() {
        assert_eq!(escape_glob("a*b?c"), "a[*]b[?]c");
    }

    #[test]
    fn escape_glob_no_special_chars() {
        assert_eq!(escape_glob("projects/my-note"), "projects/my-note");
    }
}
