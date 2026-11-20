use std::collections::HashSet;

use once_cell::sync::Lazy;
pub use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Secret,
    PhoneNumber,
    EmailAddress,
    PhysicalAddress,
}

impl Category {
    pub fn as_str(&self) -> &'static str {
        match self {
            Category::Secret => "secret",
            Category::PhoneNumber => "phone_number",
            Category::EmailAddress => "email_address",
            Category::PhysicalAddress => "physical_address",
        }
    }

    /// Default severity: high-confidence categories block; low-confidence warn.
    pub fn default_severity(&self) -> Severity {
        match self {
            Category::Secret | Category::EmailAddress | Category::PhoneNumber => Severity::Block,
            Category::PhysicalAddress => Severity::Warn,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Warn,
    Block,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyHit {
    pub category: Category,
    pub severity: Severity,
    /// Name of the detector that matched, e.g. `aws_access_key` or
    /// `generic_high_entropy`.
    pub rule: &'static str,
    pub line_no: usize,
    /// The matched token itself, redacted.
    pub redacted_match: String,
    pub redacted_excerpt: String,
}

#[derive(Debug, Clone, Default)]
pub struct PolicyConfig {
    /// Regex strings that suppress hits when they match the offending span.
    pub allowlist: Vec<String>,
    /// Per-category severity overrides.
    pub severity_overrides: Vec<(Category, Severity)>,
}

impl PolicyConfig {
    pub fn severity_for(&self, cat: Category) -> Severity {
        self.severity_overrides
            .iter()
            .find(|(c, _)| *c == cat)
            .map(|(_, s)| *s)
            .unwrap_or_else(|| cat.default_severity())
    }

    /// Compile this config's allowlist patterns into [`Regex`] values, skipping
    /// (with a warning) any entry that fails to compile. Callers that scan
    /// repeatedly should cache the result rather than calling this per scan.
    pub fn compile_allowlist(&self) -> Vec<Regex> {
        self.allowlist
            .iter()
            .filter_map(|s| match Regex::new(s) {
                Ok(re) => Some(re),
                Err(e) => {
                    tracing::warn!(
                        pattern = %s,
                        error = %e,
                        "policy allowlist entry is not a valid regex; ignoring"
                    );
                    None
                }
            })
            .collect()
    }
}

// Common secret patterns. Anchored on word boundaries / explicit shapes to
// keep false-positives down on prose.
// Generic high-entropy base64-ish blobs of >=40 chars, kept in its own static
// so the entropy gate in `scan` can apply it separately without brittle string
// prefix matching. No \b anchors: \b is a word-boundary on [A-Za-z0-9_], so
// strings ending in '=' or containing '+' or '/' would silently fail to match.
// Rely on the entropy gate to suppress false positives instead.
static GENERIC_SECRET_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[A-Za-z0-9+/=]{40,}").unwrap());

const GENERIC_SECRET_RULE: &str = "generic_high_entropy";

static SECRET_PATTERNS: Lazy<Vec<(&'static str, Regex)>> = Lazy::new(|| {
    vec![
        ("aws_access_key", Regex::new(r"AKIA[0-9A-Z]{16}").unwrap()),
        ("openai_key", Regex::new(r"sk-[A-Za-z0-9]{20,}").unwrap()),
        ("github_token", Regex::new(r"ghp_[A-Za-z0-9]{20,}").unwrap()),
        (
            "github_pat",
            Regex::new(r"github_pat_[A-Za-z0-9_]{20,}").unwrap(),
        ),
        (
            "slack_token",
            Regex::new(r"xox[baprs]-[A-Za-z0-9-]{10,}").unwrap(),
        ),
        (
            "jwt",
            Regex::new(r"eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}").unwrap(),
        ),
    ]
});

static EMAIL_PATTERN: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\b[A-Za-z0-9._%+\-]+@[A-Za-z0-9.\-]+\.[A-Za-z]{2,}\b").unwrap());

static PHONE_PATTERN: Lazy<Regex> = Lazy::new(|| {
    // E.164 (+15551234567) and common (555) 123-4567 / 555-123-4567 forms.
    Regex::new(r"(?:\+\d{8,15})|(?:\(\d{3}\)\s*\d{3}[-\s]?\d{4})|(?:\b\d{3}-\d{3}-\d{4}\b)")
        .unwrap()
});

static ADDRESS_PATTERN: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"\b\d{1,5}\s+[A-Z][A-Za-z]+(?:\s+[A-Z][A-Za-z]+)?\s+(?:St|Street|Ave|Avenue|Rd|Road|Blvd|Boulevard|Ln|Lane|Dr|Drive|Way|Ct|Court)\b",
    )
    .unwrap()
});

/// Shannon entropy in bits per byte computed over the raw byte distribution
/// of the input (all bytes, not restricted to the printable range).
fn shannon_entropy(s: &str) -> f64 {
    if s.is_empty() {
        return 0.0;
    }
    let mut counts = [0u32; 256];
    for b in s.bytes() {
        counts[b as usize] += 1;
    }
    let len = s.len() as f64;
    counts
        .iter()
        .filter(|c| **c > 0)
        .map(|c| {
            let p = (*c as f64) / len;
            -p * p.log2()
        })
        .sum()
}

/// Lowercase hex of at least 7 chars: git object ids (abbreviated or full)
/// and digests. Hex carries at most 4 bits per char, so it is never a secret
/// on entropy grounds alone.
fn is_hex_id(s: &str) -> bool {
    s.len() >= 7 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Split a [`GENERIC_SECRET_RE`] match into the byte ranges that still need
/// the length + entropy check. Because the regex admits `/`, URL paths such
/// as `repo/blob/<commit-sha>/docs/FILE` match as one run whose mixed
/// alphabet clears the entropy gate; `/`-delimited hex segments are treated
/// as separators so they don't lend their entropy to the surrounding path.
fn generic_candidates(span: &str) -> Vec<(usize, usize)> {
    let mut pieces = Vec::new();
    let mut run_start = 0;
    let mut offset = 0;
    for seg in span.split('/') {
        let end = offset + seg.len();
        if is_hex_id(seg) {
            // Exclude the `/` separators on both sides of the hex segment.
            let piece_end = offset.saturating_sub(1);
            if piece_end > run_start {
                pieces.push((run_start, piece_end));
            }
            run_start = (end + 1).min(span.len());
        }
        offset = end + 1;
    }
    if span.len() > run_start {
        pieces.push((run_start, span.len()));
    }
    pieces
}

fn redact(s: &str) -> String {
    // Keep first 4 and last 2 characters; replace the middle with `…`.
    let len = s.chars().count();
    if len <= 8 {
        return "…".repeat(len.min(6));
    }
    let head: String = s.chars().take(4).collect();
    let tail: String = s.chars().skip(len - 2).collect();
    format!("{head}…{tail}")
}

/// Redact all `(start, end)` byte spans in `line` simultaneously, then
/// truncate to 160 chars.  Spans must index valid UTF-8 boundaries.
/// Overlapping or zero-length spans are skipped.
fn redact_all_spans(line: &str, spans: &[(usize, usize)]) -> String {
    let mut sorted = spans.to_vec();
    sorted.sort_by_key(|(s, _)| *s);

    let mut result = String::with_capacity(line.len());
    let mut last = 0usize;
    for (start, end) in &sorted {
        if *start >= last && *end > *start {
            result.push_str(&line[last..*start]);
            result.push_str(&redact(&line[*start..*end]));
            last = *end;
        }
    }
    result.push_str(&line[last..]);
    result.chars().take(160).collect()
}

fn allow(allowlist: &[Regex], span: &str) -> bool {
    allowlist.iter().any(|re| re.is_match(span))
}

/// Scan content; report hits on lines whose 1-based line number is in
/// `changed_lines`. If `changed_lines` is empty, all lines are scanned.
///
/// Allowlist patterns are compiled on every call. Hot paths that scan
/// repeatedly with the same config should precompile via
/// [`PolicyConfig::compile_allowlist`] and call [`scan_with_allowlist`].
pub fn scan(content: &str, changed_lines: &[usize], cfg: &PolicyConfig) -> Vec<PolicyHit> {
    let allow_res = cfg.compile_allowlist();
    scan_with_allowlist(content, changed_lines, cfg, &allow_res)
}

/// Like [`scan`] but uses a precompiled allowlist.
pub fn scan_with_allowlist(
    content: &str,
    changed_lines: &[usize],
    cfg: &PolicyConfig,
    allow_res: &[Regex],
) -> Vec<PolicyHit> {
    let scan_all = changed_lines.is_empty();
    let changed_set: HashSet<usize> = if scan_all {
        HashSet::new()
    } else {
        changed_lines.iter().copied().collect()
    };
    let mut hits = Vec::new();

    for (i, line) in content.lines().enumerate() {
        let line_no = i + 1;
        if !scan_all && !changed_set.contains(&line_no) {
            continue;
        }

        // Collect all (start, end, category) spans for this line first so
        // the excerpt can redact every detected span at once, preventing
        // other sensitive tokens on the same line from leaking unredacted.
        let mut line_spans: Vec<(usize, usize, Category, &'static str)> = Vec::new();

        // Emails
        for m in EMAIL_PATTERN.find_iter(line) {
            if !allow(allow_res, m.as_str()) {
                line_spans.push((m.start(), m.end(), Category::EmailAddress, "email"));
            }
        }

        // Phones
        for m in PHONE_PATTERN.find_iter(line) {
            if !allow(allow_res, m.as_str()) {
                line_spans.push((m.start(), m.end(), Category::PhoneNumber, "phone"));
            }
        }

        // Addresses
        for m in ADDRESS_PATTERN.find_iter(line) {
            if !allow(allow_res, m.as_str()) {
                line_spans.push((m.start(), m.end(), Category::PhysicalAddress, "address"));
            }
        }

        // Secrets: structured patterns first, then the generic entropy-gated
        // catch-all. Use find_iter so that multiple secrets on the same line
        // are all reported, even if an earlier match was allowlisted.
        for (rule, re) in SECRET_PATTERNS.iter() {
            for m in re.find_iter(line) {
                if !allow(allow_res, m.as_str()) {
                    line_spans.push((m.start(), m.end(), Category::Secret, rule));
                }
            }
        }
        // Generic base64-ish catch-all: require entropy >= 4.0 bits/byte to
        // avoid flagging long runs of letters that look like prose.
        for m in GENERIC_SECRET_RE.find_iter(line) {
            if allow(allow_res, m.as_str()) {
                continue;
            }
            for (start, end) in generic_candidates(m.as_str()) {
                let s = &m.as_str()[start..end];
                if s.len() >= 40 && !allow(allow_res, s) && shannon_entropy(s) >= 4.0 {
                    line_spans.push((
                        m.start() + start,
                        m.start() + end,
                        Category::Secret,
                        GENERIC_SECRET_RULE,
                    ));
                }
            }
        }

        if line_spans.is_empty() {
            continue;
        }

        let excerpt_spans: Vec<(usize, usize)> =
            line_spans.iter().map(|(s, e, _, _)| (*s, *e)).collect();
        let redacted_excerpt = redact_all_spans(line, &excerpt_spans);

        for (start, end, category, rule) in line_spans {
            hits.push(PolicyHit {
                category,
                severity: cfg.severity_for(category),
                rule,
                line_no,
                redacted_match: redact(&line[start..end]),
                redacted_excerpt: redacted_excerpt.clone(),
            });
        }
    }

    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_blocked_by_default() {
        let cfg = PolicyConfig::default();
        let hits = scan("contact me at jane.doe@example.com today", &[1], &cfg);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].category, Category::EmailAddress);
        assert_eq!(hits[0].severity, Severity::Block);
    }

    #[test]
    fn email_allowlist_suppresses() {
        let cfg = PolicyConfig {
            allowlist: vec![r".*@example\.com".to_owned()],
            ..Default::default()
        };
        let hits = scan("contact: jane@example.com", &[1], &cfg);
        assert!(hits.is_empty(), "got {:?}", hits);
    }

    #[test]
    fn openai_key_detected() {
        let cfg = PolicyConfig::default();
        let hits = scan("key=sk-abcdefghijklmnopqrstuvwxyz0123", &[1], &cfg);
        assert!(hits.iter().any(|h| h.category == Category::Secret));
    }

    #[test]
    fn aws_access_key_detected() {
        let cfg = PolicyConfig::default();
        let hits = scan("AWS=AKIAIOSFODNN7EXAMPLE", &[1], &cfg);
        assert!(hits.iter().any(|h| h.category == Category::Secret));
    }

    #[test]
    fn phone_detected() {
        let cfg = PolicyConfig::default();
        let hits = scan("call me at +15551234567 anytime", &[1], &cfg);
        assert!(hits.iter().any(|h| h.category == Category::PhoneNumber));
    }

    #[test]
    fn address_is_warn_not_block() {
        let cfg = PolicyConfig::default();
        let hits = scan("ship to 123 Main Street", &[1], &cfg);
        let addr = hits
            .iter()
            .find(|h| h.category == Category::PhysicalAddress);
        assert!(addr.is_some());
        assert_eq!(addr.unwrap().severity, Severity::Warn);
    }

    #[test]
    fn unchanged_lines_not_scanned() {
        let cfg = PolicyConfig::default();
        let content = "line one with sk-abcdefghijklmnopqrstuvwxyz0123\nline two clean\n";
        let hits = scan(content, &[2], &cfg);
        assert!(hits.is_empty());
    }

    #[test]
    fn entropy_filter_excludes_prose() {
        let cfg = PolicyConfig::default();
        // 40+ contiguous letters but pure ASCII letters — low entropy, no match.
        let hits = scan(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", // all 'a'
            &[1],
            &cfg,
        );
        assert!(hits.is_empty(), "entropy guard missed prose: {:?}", hits);
    }

    #[test]
    fn commit_pinned_github_urls_allowed() {
        let cfg = PolicyConfig::default();
        let sha = "3e37a34b1c2d4e5f60718293a4b5c6d7e8f90123";
        for kind in ["blob", "tree", "commit"] {
            let line =
                format!("see https://github.com/owner/know-mcp/{kind}/{sha}/docs/ARCHITECTURE.md");
            let hits = scan(&line, &[1], &cfg);
            assert!(hits.is_empty(), "{kind}: {:?}", hits);
        }
        let hits = scan(&format!("pinned to {sha}"), &[1], &cfg);
        assert!(hits.is_empty(), "bare sha: {:?}", hits);
    }

    #[test]
    fn hex_segment_does_not_hide_adjacent_secret() {
        let cfg = PolicyConfig::default();
        // A high-entropy blob next to a hex segment is still reported, with
        // the span narrowed to the blob.
        let blob = "Zq8Lr2Xw9Kd4Tn7Vb1Mc6Hy3Pg5Js0FaUeRiOoWt";
        let line = format!("x/3e37a34b1c2d/{blob}");
        let hits = scan(&line, &[1], &cfg);
        assert_eq!(hits.len(), 1, "{:?}", hits);
        assert_eq!(hits[0].rule, GENERIC_SECRET_RULE);
        assert_eq!(hits[0].redacted_match, redact(blob));
    }

    #[test]
    fn hit_names_rule_and_redacted_match() {
        let cfg = PolicyConfig::default();
        let hits = scan("AWS=AKIAIOSFODNN7EXAMPLE", &[1], &cfg);
        let hit = hits.iter().find(|h| h.rule == "aws_access_key").unwrap();
        assert_eq!(hit.redacted_match, "AKIA…LE");
    }

    #[test]
    fn severity_override() {
        let cfg = PolicyConfig {
            severity_overrides: vec![(Category::PhysicalAddress, Severity::Block)],
            ..Default::default()
        };
        let hits = scan("ship to 123 Main Street", &[1], &cfg);
        let addr = hits
            .iter()
            .find(|h| h.category == Category::PhysicalAddress);
        assert_eq!(addr.unwrap().severity, Severity::Block);
    }

    #[test]
    fn redacts_long_secret() {
        assert!(redact("sk-abcdefghijklmnop").contains('…'));
    }
}
