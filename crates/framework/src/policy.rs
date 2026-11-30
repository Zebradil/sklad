//! The secrets and personal-data scan behind `policy.<category>` (plan 12
//! §4), configured by `[policy]`.

use std::collections::HashMap;
use std::sync::LazyLock;

use globset::GlobSet;
use regex::Regex;
use serde::Deserialize;

use crate::def::{Ctx, glob_set};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Secret,
    PhoneNumber,
    EmailAddress,
    PhysicalAddress,
}

impl Category {
    pub const ALL: [Self; 4] = [
        Self::Secret,
        Self::PhoneNumber,
        Self::EmailAddress,
        Self::PhysicalAddress,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Secret => "secret",
            Self::PhoneNumber => "phone_number",
            Self::EmailAddress => "email_address",
            Self::PhysicalAddress => "physical_address",
        }
    }

    /// High-confidence categories block; low-confidence ones warn.
    fn default_severity(self) -> PolicySeverity {
        match self {
            Self::Secret | Self::EmailAddress | Self::PhoneNumber => PolicySeverity::Block,
            Self::PhysicalAddress => PolicySeverity::Warn,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicySeverity {
    Warn,
    Block,
}

/// One policy match in a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub category: Category,
    pub severity: PolicySeverity,
    pub rule: &'static str,
    pub line: usize,
    /// The matched token, redacted. The only part of a hit ever shown.
    pub redacted: String,
}

#[derive(Debug, Clone)]
pub(crate) struct Policy {
    pub include: GlobSet,
    allowlist: Vec<Regex>,
    severity: HashMap<Category, PolicySeverity>,
}

impl Policy {
    pub(crate) fn new(
        ctx: &mut Ctx,
        include: &[String],
        allowlist: &[String],
        severity: HashMap<Category, PolicySeverity>,
    ) -> Self {
        let allowlist = allowlist
            .iter()
            .filter_map(|s| {
                Regex::new(s)
                    .map_err(|e| {
                        ctx.error(
                            &["policy", "allowlist"],
                            format!("bad allowlist regex: {e}"),
                        )
                    })
                    .ok()
            })
            .collect();
        Self {
            include: glob_set(ctx, include, &["policy", "include"]),
            allowlist,
            severity,
        }
    }

    fn severity_for(&self, category: Category) -> PolicySeverity {
        self.severity
            .get(&category)
            .copied()
            .unwrap_or_else(|| category.default_severity())
    }

    fn allowed(&self, span: &str) -> bool {
        self.allowlist.iter().any(|re| re.is_match(span))
    }

    /// Scans every line of `content`.
    pub(crate) fn scan(&self, content: &str) -> Vec<Hit> {
        let mut hits = Vec::new();
        for (i, line) in content.lines().enumerate() {
            let mut push = |category: Category, rule: &'static str, span: &str| {
                if !self.allowed(span) {
                    hits.push(Hit {
                        category,
                        severity: self.severity_for(category),
                        rule,
                        line: i + 1,
                        redacted: redact(span),
                    });
                }
            };
            for m in EMAIL.find_iter(line) {
                push(Category::EmailAddress, "email", m.as_str());
            }
            for m in PHONE.find_iter(line) {
                push(Category::PhoneNumber, "phone", m.as_str());
            }
            for m in ADDRESS.find_iter(line) {
                push(Category::PhysicalAddress, "address", m.as_str());
            }
            for (rule, re) in SECRETS.iter() {
                for m in re.find_iter(line) {
                    push(Category::Secret, rule, m.as_str());
                }
            }
            // Long base64-ish runs count only with high entropy, so prose
            // and long identifiers pass.
            for m in GENERIC_SECRET.find_iter(line) {
                if self.allowed(m.as_str()) {
                    continue;
                }
                for (start, end) in generic_candidates(m.as_str()) {
                    let s = &m.as_str()[start..end];
                    if s.len() >= 40 && shannon_entropy(s) >= 4.0 {
                        push(Category::Secret, "generic_high_entropy", s);
                    }
                }
            }
        }
        hits
    }
}

// No `\b` anchors: strings ending in `=` or holding `+` or `/` would never
// match. The entropy gate keeps false positives down instead.
static GENERIC_SECRET: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z0-9+/=]{40,}").expect("static pattern compiles"));

static SECRETS: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    [
        ("aws_access_key", r"AKIA[0-9A-Z]{16}"),
        ("openai_key", r"sk-[A-Za-z0-9]{20,}"),
        ("github_token", r"ghp_[A-Za-z0-9]{20,}"),
        ("github_pat", r"github_pat_[A-Za-z0-9_]{20,}"),
        ("slack_token", r"xox[baprs]-[A-Za-z0-9-]{10,}"),
        (
            "jwt",
            r"eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}",
        ),
    ]
    .into_iter()
    .map(|(rule, re)| (rule, Regex::new(re).expect("static pattern compiles")))
    .collect()
});

static EMAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b[A-Za-z0-9._%+\-]+@[A-Za-z0-9.\-]+\.[A-Za-z]{2,}\b")
        .expect("static pattern compiles")
});

static PHONE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:\+\d{8,15})|(?:\(\d{3}\)\s*\d{3}[-\s]?\d{4})|(?:\b\d{3}-\d{3}-\d{4}\b)")
        .expect("static pattern compiles")
});

static ADDRESS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\b\d{1,5}\s+[A-Z][A-Za-z]+(?:\s+[A-Z][A-Za-z]+)?\s+(?:St|Street|Ave|Avenue|Rd|Road|Blvd|Boulevard|Ln|Lane|Dr|Drive|Way|Ct|Court)\b",
    )
    .expect("static pattern compiles")
});

/// Shannon entropy in bits per byte.
fn shannon_entropy(s: &str) -> f64 {
    let mut counts = [0u32; 256];
    for b in s.bytes() {
        counts[b as usize] += 1;
    }
    let len = s.len() as f64;
    counts
        .iter()
        .filter(|c| **c > 0)
        .map(|c| {
            let p = f64::from(*c) / len;
            -p * p.log2()
        })
        .sum()
}

/// Lowercase hex of at least 7 chars: git object ids and digests. Hex holds
/// at most 4 bits per char, so it is never a secret on entropy alone.
fn is_hex_id(s: &str) -> bool {
    s.len() >= 7 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// URL paths such as `repo/blob/<sha>/docs/FILE` match the generic regex as
/// one run whose mixed alphabet clears the entropy gate, so `/`-delimited
/// hex segments split the run.
fn generic_candidates(span: &str) -> Vec<(usize, usize)> {
    let mut pieces = Vec::new();
    let mut run_start = 0;
    let mut offset = 0;
    for seg in span.split('/') {
        let end = offset + seg.len();
        if is_hex_id(seg) {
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

/// Keeps the first 4 and last 2 characters.
fn redact(s: &str) -> String {
    let len = s.chars().count();
    if len <= 8 {
        return "…".repeat(len.min(6));
    }
    let head: String = s.chars().take(4).collect();
    let tail: String = s.chars().skip(len - 2).collect();
    format!("{head}…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(allowlist: &[&str]) -> Policy {
        let mut ctx = crate::def::tests_ctx();
        let allow: Vec<String> = allowlist.iter().map(|s| (*s).to_owned()).collect();
        Policy::new(&mut ctx, &[], &allow, HashMap::new())
    }

    #[test]
    fn categories_and_severities() {
        let hits = policy(&[]).scan(
            "mail someone@example.org\ncall +15551234567\nship to 123 Main Street\nkey sk-abcdefghijklmnopqrstuvwxyz0123\n",
        );
        let got: Vec<(Category, PolicySeverity, usize)> = hits
            .iter()
            .map(|h| (h.category, h.severity, h.line))
            .collect();
        assert_eq!(
            got,
            [
                (Category::EmailAddress, PolicySeverity::Block, 1),
                (Category::PhoneNumber, PolicySeverity::Block, 2),
                (Category::PhysicalAddress, PolicySeverity::Warn, 3),
                (Category::Secret, PolicySeverity::Block, 4),
            ]
        );
        assert!(hits.iter().all(|h| h.redacted.contains('…')));
        assert!(!hits[0].redacted.contains("someone@example"));
    }

    #[test]
    fn allowlist_and_entropy_gate() {
        assert!(
            policy(&[r".*@example\.org"])
                .scan("a@example.org")
                .is_empty()
        );
        assert!(policy(&[]).scan(&"a".repeat(44)).is_empty());
        let sha = "3e37a34b1c2d4e5f60718293a4b5c6d7e8f90123";
        assert!(
            policy(&[])
                .scan(&format!(
                    "https://github.com/o/r/blob/{sha}/docs/ARCHITECTURE.md"
                ))
                .is_empty()
        );
        let blob = "Zq8Lr2Xw9Kd4Tn7Vb1Mc6Hy3Pg5Js0FaUeRiOoWt";
        let hits = policy(&[]).scan(&format!("x/3e37a34b1c2d/{blob}"));
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].redacted, redact(blob));
    }
}
