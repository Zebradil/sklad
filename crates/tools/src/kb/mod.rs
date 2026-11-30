pub mod backlinks;
pub mod create;
pub mod edit;
pub mod git_log;
pub mod grep;
pub mod health;
pub mod kinds;
pub mod list;
pub mod next;
pub mod read;
pub mod related;
pub mod search;

use kbmcp_core::{Document, Filter, Op, Where};
use kbmcp_framework::{Role, Scope};
use kbmcp_storage::fs::Root;
use kbmcp_storage::kb::Snapshot;
use kbmcp_storage::write::WriteError;
use rmcp::ErrorData;

use crate::error;
use crate::write::map_write_error;

/// `path` as the vault walk lists it. Anything the walk skipped (hidden
/// paths, the definition's excludes, ignored files) is refused like a
/// missing file, so a caller cannot tell the two apart.
pub(crate) fn walked(s: &Snapshot, path: &str) -> Result<String, ErrorData> {
    let path = path.trim().trim_start_matches("./").trim_start_matches('/');
    if s.has_file(path) {
        Ok(path.to_owned())
    } else {
        Err(not_found(path))
    }
}

/// Like [`walked`], but a directory holding walked files counts too.
pub(crate) fn walked_or_dir(s: &Snapshot, path: &str) -> Result<String, ErrorData> {
    let path = path.trim().trim_start_matches("./").trim_matches('/');
    let dir = format!("{path}/");
    let i = s.files.partition_point(|f| f.as_str() < dir.as_str());
    if s.has_file(path) || s.files.get(i).is_some_and(|f| f.starts_with(&dir)) {
        Ok(path.to_owned())
    } else {
        Err(not_found(path))
    }
}

fn not_found(path: &str) -> ErrorData {
    map_write_error(WriteError::NotFound(format!(
        "{path} (no such file in the KB)"
    )))
}

/// The current content of a walked file and its blob SHA, refused when a
/// symlink leads elsewhere in the vault, where the walk's excludes would
/// not apply.
pub(crate) fn read_file(root: &Root, path: &str) -> Result<(String, String), ErrorData> {
    let not_found = || map_write_error(WriteError::NotFound(path.to_owned()));
    let abs = root.resolve(path).map_err(|_| not_found())?;
    if root.relative(&abs).as_deref() != Some(std::path::Path::new(path)) {
        return Err(not_found());
    }
    root.read_with_sha(&abs).map_err(|e| match e {
        kbmcp_storage::fs::PathError::Io(io) if io.kind() == std::io::ErrorKind::InvalidData => {
            error::invalid_args("path", "not a UTF-8 text file")
        }
        _ => not_found(),
    })
}

/// The kind and unit id `path` classifies as; for a path no kind claims, an
/// empty kind and the file stem.
pub(crate) fn kind_slug(s: &Snapshot, path: &str) -> (String, String) {
    match s.framework.classify(path) {
        Some(c) => (c.kind, c.id),
        None => {
            let name = path.rsplit('/').next().unwrap_or(path);
            (String::new(), name.trim_end_matches(".md").to_owned())
        }
    }
}

/// The live entry of `kind` whose unit id is `slug`.
pub(crate) fn find<'a>(s: &'a Snapshot, kind: &str, slug: &str) -> Option<&'a Document> {
    s.docs().iter().find(|d| {
        s.framework
            .classify(&d.path)
            .is_some_and(|c| c.kind == kind && c.role == Role::Entry && !c.archived && c.id == slug)
    })
}

/// The entries of `kind` in `scope`, in path order.
pub(crate) fn entries<'a>(
    s: &'a Snapshot,
    kind: &'a str,
    scope: Scope,
) -> impl Iterator<Item = &'a Document> + 'a {
    s.docs().iter().filter(move |d| {
        s.framework.classify(&d.path).is_some_and(|c| {
            c.kind == kind
                && c.role == Role::Entry
                && match scope {
                    Scope::Live => !c.archived,
                    Scope::Archived => c.archived,
                    Scope::Both => true,
                }
        })
    })
}

/// `kind` checked against the definition.
pub(crate) fn known_kind(s: &Snapshot, field: &str, kind: &str) -> Result<(), ErrorData> {
    match s.framework.kind(kind) {
        Some(_) => Ok(()),
        None => Err(error::invalid_args(
            field,
            "unknown kind; call kb_kinds to enumerate valid values",
        )),
    }
}

/// A document by `path`, or by `kind` + `slug`.
pub(crate) fn lookup<'a>(
    s: &'a Snapshot,
    path: Option<&str>,
    kind: Option<&str>,
    slug: Option<&str>,
) -> Result<Option<&'a Document>, ErrorData> {
    match (path, kind, slug) {
        (Some(path), None, None) => Ok(s.doc(path)),
        (None, Some(kind), Some(slug)) => Ok(find(s, kind, slug)),
        _ => Err(error::invalid_args(
            "path|kind+slug",
            "provide either `path`, or both `kind` and `slug`",
        )),
    }
}

/// The filter a search over `kinds` (all notes when empty) with an
/// optional state value runs under. Archived notes stay out unless
/// `include_archived`. `None` when nothing can match: a state value and no
/// kind with a state.
pub(crate) fn scope_filter(
    s: &Snapshot,
    kinds: &[String],
    state: Option<&str>,
    include_archived: bool,
) -> Option<Filter> {
    let scope = if include_archived {
        Scope::Both
    } else {
        Scope::Live
    };
    let mut filter = Filter::default();
    match state {
        None => {
            for kind in kinds {
                filter
                    .any
                    .extend(s.framework.kind_filter(kind, scope, true));
            }
        }
        Some(value) => {
            let defs = s.framework.kinds().iter();
            let defs: Vec<_> = defs
                .filter(|k| kinds.is_empty() || kinds.contains(&k.name))
                .collect();
            for k in defs {
                let (Some(st), Some(mut f)) =
                    (&k.state, s.framework.kind_filter(&k.name, scope, false))
                else {
                    continue;
                };
                f.where_.push(Where {
                    key: st.field.clone(),
                    op: Op::Eq,
                    value: value.into(),
                });
                filter.any.push(f);
            }
            if filter.any.is_empty() {
                return None;
            }
        }
    }
    if !include_archived && let Some(a) = &s.settings.archive {
        filter.not_path.push(format!("{a}/**"));
    }
    Some(filter)
}

/// The state field of `kind`, if it has one.
pub(crate) fn state_field<'a>(s: &'a Snapshot, kind: &str) -> Option<&'a str> {
    s.framework
        .kind(kind)
        .and_then(|k| k.state.as_ref())
        .map(|st| st.field.as_str())
}

/// A trimmed, non-empty argument.
pub(crate) fn arg(value: Option<String>) -> Option<String> {
    value.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

/// One page of `items`, sorted by `key`, starting after `cursor`. The
/// cursor need not name a live item: a page resumes after where its key
/// would sort, so a deleted file does not end the walk. `encode` turns the
/// last key into the next cursor.
pub(crate) fn paginate<T, K: Ord>(
    items: Vec<T>,
    key: impl Fn(&T) -> K,
    cursor: Option<K>,
    encode: impl Fn(&K) -> String,
    limit: usize,
) -> crate::views::Page<T> {
    let start = cursor.map_or(0, |c| items.partition_point(|i| key(i) <= c));
    let mut items: Vec<T> = items.into_iter().skip(start).collect();
    let next_cursor = (items.len() > limit).then(|| encode(&key(&items[limit - 1])));
    items.truncate(limit);
    crate::views::Page { items, next_cursor }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paginate_walks_pages_by_key() {
        fn page(
            items: Vec<&'static str>,
            cursor: Option<&str>,
        ) -> crate::views::Page<&'static str> {
            paginate(
                items,
                |s| s.to_string(),
                cursor.map(str::to_owned),
                Clone::clone,
                2,
            )
        }
        let all = vec!["a", "b", "c"];
        let p = page(all.clone(), None);
        assert_eq!(p.items, ["a", "b"]);
        assert_eq!(p.next_cursor.as_deref(), Some("b"));
        let p = page(all.clone(), Some("b"));
        assert_eq!(p.items, ["c"]);
        assert!(p.next_cursor.is_none());
        // The cursor's own item was deleted between pages.
        assert_eq!(page(vec!["a", "c"], Some("b")).items, ["c"]);
        assert!(page(all, Some("zz")).items.is_empty());
    }
}
