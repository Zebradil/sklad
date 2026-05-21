//! Deterministic, unicode-safe slugify.
//!
//! Algorithm: NFKD-normalize → keep only ASCII alphanumerics (combining
//! marks and non-ASCII letters fall away) → ASCII-lowercase → replace
//! anything else with `-` → collapse runs of `-` → trim. Empty result
//! becomes `"untitled"`.

use unicode_normalization::UnicodeNormalization;

pub fn slugify(input: &str) -> String {
    let normalized: String = input.nfkd().collect();
    let mut out = String::with_capacity(normalized.len());
    let mut last_dash = true;
    for ch in normalized.chars() {
        if ch.is_ascii_alphanumeric() {
            for c in ch.to_lowercase() {
                out.push(c);
            }
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "untitled".to_owned()
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic() {
        assert_eq!(slugify("Hello World"), "hello-world");
    }

    #[test]
    fn collapses_separators() {
        assert_eq!(slugify("foo   ---   bar"), "foo-bar");
    }

    #[test]
    fn strips_diacritics() {
        assert_eq!(slugify("Café Olé"), "cafe-ole");
    }

    #[test]
    fn handles_empty() {
        assert_eq!(slugify(""), "untitled");
        assert_eq!(slugify("   "), "untitled");
        assert_eq!(slugify("!!!"), "untitled");
    }

    #[test]
    fn deterministic() {
        assert_eq!(slugify("My Project #1"), slugify("My Project #1"));
    }

    #[test]
    fn drops_non_ascii_letters() {
        // Cyrillic does not transliterate; characters fall away, leaving empty.
        assert_eq!(slugify("Привет"), "untitled");
    }
}
