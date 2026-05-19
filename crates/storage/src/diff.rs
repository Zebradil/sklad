use similar::{ChangeTag, TextDiff};

pub const DEFAULT_CONTEXT_LINES: usize = 3;
pub const DEFAULT_MAX_LINES: usize = 200;

/// Render a unified diff between `old` and `new` with `context` context lines
/// around each hunk. The two header lines (`--- a/…` / `+++ b/…`) are always
/// emitted unconditionally, so the minimum output is always those two lines
/// regardless of `max_lines`. When `max_lines >= 2`, the remaining output
/// (hunk headers, context/change lines, and an optional `... (diff truncated)`
/// marker) is capped so the total line count stays within `max_lines`. Pass
/// `max_lines >= 4` to guarantee at least one hunk header line's worth of
/// diff content beyond the two fixed header lines.
pub fn unified(old: &str, new: &str, path: &str, context: usize, max_lines: usize) -> String {
    let diff = TextDiff::from_lines(old, new);
    let mut out = String::new();
    out.push_str(&format!("--- a/{path}\n"));
    out.push_str(&format!("+++ b/{path}\n"));

    let mut emitted: usize = 2; // header lines
    // Reserve one slot for the "... (diff truncated)" marker so the total
    // output never exceeds `max_lines`.
    let cap = max_lines.saturating_sub(1);
    // The 2 header lines are unconditional; if the budget is already spent,
    // return early without adding a spurious truncation marker.
    if cap <= emitted {
        return out;
    }

    for group in diff.grouped_ops(context).iter() {
        if emitted >= cap {
            out.push_str("... (diff truncated)\n");
            return out;
        }
        let (old_start, old_len, new_start, new_len) = hunk_range(group);
        // Unified-diff convention: for an empty range the start is the last
        // line before the change (the 0-based index), so `0` only appears for
        // a brand-new / fully-deleted file. Non-empty ranges are 1-based.
        let old_disp = if old_len == 0 {
            old_start
        } else {
            old_start + 1
        };
        let new_disp = if new_len == 0 {
            new_start
        } else {
            new_start + 1
        };
        out.push_str(&format!(
            "@@ -{old_disp},{old_len} +{new_disp},{new_len} @@\n"
        ));
        emitted += 1;
        for op in group {
            for change in diff.iter_changes(op) {
                if emitted >= cap {
                    out.push_str("... (diff truncated)\n");
                    return out;
                }
                let sigil = match change.tag() {
                    ChangeTag::Delete => '-',
                    ChangeTag::Insert => '+',
                    ChangeTag::Equal => ' ',
                };
                out.push(sigil);
                let value = change.value();
                out.push_str(value);
                if !value.ends_with('\n') {
                    out.push('\n');
                }
                emitted += 1;
            }
        }
    }
    out
}

fn hunk_range(ops: &[similar::DiffOp]) -> (usize, usize, usize, usize) {
    let (mut old_start, mut new_start) = (usize::MAX, usize::MAX);
    let (mut old_end, mut new_end) = (0usize, 0usize);
    for op in ops {
        let (os, ol, ns, nl) = match *op {
            similar::DiffOp::Equal {
                old_index,
                new_index,
                len,
            } => (old_index, len, new_index, len),
            similar::DiffOp::Delete {
                old_index,
                old_len,
                new_index,
            } => (old_index, old_len, new_index, 0),
            similar::DiffOp::Insert {
                old_index,
                new_index,
                new_len,
            } => (old_index, 0, new_index, new_len),
            similar::DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => (old_index, old_len, new_index, new_len),
        };
        old_start = old_start.min(os);
        new_start = new_start.min(ns);
        if ol > 0 {
            old_end = old_end.max(os + ol);
        }
        if nl > 0 {
            new_end = new_end.max(ns + nl);
        }
    }
    let old_start = if old_start == usize::MAX {
        0
    } else {
        old_start
    };
    let new_start = if new_start == usize::MAX {
        0
    } else {
        new_start
    };
    (
        old_start,
        old_end.saturating_sub(old_start),
        new_start,
        new_end.saturating_sub(new_start),
    )
}

/// Return the 1-based line numbers in `new` that differ from `old`. Used to
/// scope the policy scan to "what's about to be introduced".
pub fn changed_line_nos(old: &str, new: &str) -> Vec<usize> {
    let diff = TextDiff::from_lines(old, new);
    let mut out = Vec::new();
    let mut new_lineno: usize = 0;
    for change in diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Insert => {
                new_lineno += 1;
                out.push(new_lineno);
            }
            ChangeTag::Equal => {
                new_lineno += 1;
            }
            ChangeTag::Delete => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_basic() {
        let old = "a\nb\nc\n";
        let new = "a\nB\nc\n";
        let d = unified(old, new, "x.md", 3, 200);
        assert!(d.contains("--- a/x.md"));
        assert!(d.contains("+++ b/x.md"));
        assert!(d.contains("-b"));
        assert!(d.contains("+B"));
    }

    #[test]
    fn truncation_marker() {
        let old: String = (0..500).map(|i| format!("line {i}\n")).collect();
        let new: String = (0..500).map(|i| format!("LINE {i}\n")).collect();
        let d = unified(&old, &new, "x.md", 1, 50);
        assert!(d.ends_with("... (diff truncated)\n"));
        assert!(d.lines().count() <= 50);
    }

    #[test]
    fn changed_lines() {
        let old = "a\nb\nc\n";
        let new = "a\nB\nc\nD\n";
        let changed = changed_line_nos(old, new);
        assert!(changed.contains(&2)); // 'B' replaces 'b'
        assert!(changed.contains(&4)); // 'D' inserted
    }

    #[test]
    fn mid_file_pure_insertion_context0() {
        // Insert 2 lines after line 3 (1-based) with context=0.
        // Expected hunk header: @@ -3,0 +4,2 @@ (not -0,0)
        let old = "line1\nline2\nline3\nline4\nline5\n";
        let new = "line1\nline2\nline3\nnewA\nnewB\nline4\nline5\n";
        let d = unified(old, new, "x.md", 0, 200);
        assert!(
            d.contains("@@ -3,0 +4,2 @@"),
            "unexpected hunk header in:\n{d}"
        );
    }

    #[test]
    fn mid_file_pure_deletion_context0() {
        // Delete lines 3-4 (1-based) with context=0.
        // Expected hunk header: @@ -3,2 +2,0 @@ (not +0,0)
        let old = "line1\nline2\nline3\nline4\nline5\n";
        let new = "line1\nline2\nline5\n";
        let d = unified(old, new, "x.md", 0, 200);
        assert!(
            d.contains("@@ -3,2 +2,0 @@"),
            "unexpected hunk header in:\n{d}"
        );
    }
}
