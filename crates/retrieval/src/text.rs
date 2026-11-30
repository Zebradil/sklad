//! Tokens, stems and snippets (plan 13 sections 3 and 4). Tokenizing
//! follows FTS5's `unicode61 remove_diacritics 2`: runs of letters and
//! digits, lowercased, without combining marks.

use std::collections::HashSet;
use std::ops::Range;

use rust_stemmers::{Algorithm, Stemmer};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// Snippet window, as FTS5 `snippet(…, 24)`.
const SNIPPET_TOKENS: usize = 24;
/// Plan 13 R11.
const SNIPPET_CHARS: usize = 200;
/// Tokens shown before the first match in a snippet.
const SNIPPET_LEAD: usize = 4;

/// Folded tokens of `text` with their byte ranges in `text`.
pub(crate) fn tokens(text: &str) -> impl Iterator<Item = (Range<usize>, String)> + '_ {
    let mut chars = text.char_indices().peekable();
    std::iter::from_fn(move || {
        while chars.next_if(|(_, c)| !c.is_alphanumeric()).is_some() {}
        let &(start, _) = chars.peek()?;
        let mut end = start;
        while let Some((i, c)) = chars.next_if(|(_, c)| c.is_alphanumeric()) {
            end = i + c.len_utf8();
        }
        Some((start..end, fold(&text[start..end])))
    })
}

fn fold(word: &str) -> String {
    if word.is_ascii() {
        return word.to_ascii_lowercase();
    }
    word.nfd()
        .filter(|&c| !is_combining_mark(c))
        .flat_map(char::to_lowercase)
        .collect()
}

pub(crate) fn stemmer() -> Stemmer {
    Stemmer::create(Algorithm::English)
}

/// Up to `SNIPPET_CHARS` of `body` around the window of `SNIPPET_TOKENS`
/// tokens holding the most distinct query stems; the start of `body` when
/// nothing matches.
pub(crate) fn snippet(body: &str, stems: &HashSet<String>, stemmer: &Stemmer) -> String {
    let toks: Vec<(Range<usize>, Option<String>)> = tokens(body)
        .map(|(range, word)| {
            let stem = stemmer.stem(&word);
            let hit = stems.contains(stem.as_ref()).then(|| stem.into_owned());
            (range, hit)
        })
        .collect();
    if toks.is_empty() {
        return String::new();
    }
    let distinct = |start: usize| {
        toks[start..(start + SNIPPET_TOKENS).min(toks.len())]
            .iter()
            .filter_map(|(_, hit)| hit.as_deref())
            .collect::<HashSet<_>>()
            .len()
    };
    let start = toks
        .iter()
        .enumerate()
        .filter(|(_, (_, hit))| hit.is_some())
        .map(|(i, _)| i.saturating_sub(SNIPPET_LEAD))
        .fold((0, 0), |best, start| {
            let n = distinct(start);
            if n > best.1 { (start, n) } else { best }
        })
        .0;
    let end = (start + SNIPPET_TOKENS).min(toks.len());
    let text = &body[toks[start].0.start..toks[end - 1].0.end];
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(text.split_whitespace().flat_map(|w| [w, " "]));
    out.pop();
    if end < toks.len() {
        out.push('…');
    }
    if out.chars().count() > SNIPPET_CHARS {
        out = out.chars().take(SNIPPET_CHARS - 1).collect();
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        tokens(text).map(|(_, w)| w).collect()
    }

    #[test]
    fn tokens_are_folded_letter_and_digit_runs() {
        assert_eq!(
            words("Café-Straße, IPv6_prefix (2026)! naïve"),
            ["cafe", "straße", "ipv6", "prefix", "2026", "naive"]
        );
        let text = "a  Bb";
        let ranges: Vec<_> = tokens(text).map(|(r, _)| &text[r]).collect();
        assert_eq!(ranges, ["a", "Bb"]);
        assert!(words(" -- ").is_empty());
    }

    #[test]
    fn stems_match_across_inflections() {
        let s = stemmer();
        assert_eq!(s.stem("connecting"), s.stem("connected"));
        assert_eq!(s.stem("keys"), "key");
    }

    #[test]
    fn snippet_centres_on_matches_and_marks_cuts() {
        let s = stemmer();
        let body = (0..60)
            .map(|i| format!("w{i}"))
            .collect::<Vec<_>>()
            .join(" ")
            + " target words here";
        let stems: HashSet<String> = ["target".to_owned()].into();
        let snip = snippet(&body, &stems, &s);
        assert!(snip.starts_with('…') && snip.contains("target"), "{snip}");
        assert_eq!(snippet("short body", &stems, &s), "short body");
        assert_eq!(snippet("", &stems, &s), "");
        let long = "x".repeat(500);
        assert_eq!(snippet(&long, &stems, &s).chars().count(), SNIPPET_CHARS);
    }
}
