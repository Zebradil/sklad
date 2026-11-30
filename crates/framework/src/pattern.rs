//! Path patterns with typed placeholders (plan 12 §1.3, mechanism M1).

use std::collections::BTreeMap;

use regex::Regex;

/// Placeholder name → bound value.
pub type Bindings = BTreeMap<String, String>;

const SLUG: &str = "[a-z0-9]+(?:-[a-z0-9]+)*";

pub(crate) fn builtin(name: &str) -> Option<String> {
    Some(match name {
        "slug" => SLUG.to_owned(),
        "path" => format!("{SLUG}(?:/{SLUG})*"),
        "yyyy" => "[0-9]{4}".to_owned(),
        "mm" => "0[1-9]|1[0-2]".to_owned(),
        "dd" => "0[1-9]|[12][0-9]|3[01]".to_owned(),
        "n" => "[1-9][0-9]*".to_owned(),
        "nn" => "[0-9]{2}".to_owned(),
        _ => return None,
    })
}

#[derive(Debug, Clone)]
enum Seg {
    Lit(String),
    Builtin(String),
    /// A `[placeholders]` entry: its name and its alternatives.
    Alt(String, Vec<Vec<Seg>>),
}

/// A compiled pattern such as `log/{yyyy}/{mm}/{yyyy}-{mm}-{dd}.md`.
#[derive(Debug, Clone)]
pub struct Pattern {
    source: String,
    segs: Vec<Seg>,
    regex: Regex,
    /// Capture group `i + 1` binds `names[i]`.
    names: Vec<String>,
    /// Per `/`-separated segment up to any `{path}`: the placeholder when
    /// the segment is exactly one, and the segment's anchored regex.
    segments: Vec<(Option<String>, Regex)>,
}

impl Pattern {
    /// Compiles `source`. `custom` holds the `[placeholders]` table.
    pub(crate) fn compile(
        source: &str,
        custom: &BTreeMap<String, Vec<String>>,
    ) -> Result<Self, String> {
        let segs = parse(source, Some(custom))?;
        let mut names = Vec::new();
        let mut re = String::from("^");
        to_regex(&segs, &mut re, &mut names);
        re.push('$');
        let regex = Regex::new(&re).map_err(|e| format!("pattern `{source}`: {e}"))?;
        let mut segments = Vec::new();
        for part in source.split('/').take_while(|p| !p.contains("{path}")) {
            let parsed = parse(part, Some(custom))?;
            let mut re = String::from("^");
            to_regex(&parsed, &mut re, &mut Vec::new());
            re.push('$');
            let placeholder = match parsed.as_slice() {
                [Seg::Builtin(name) | Seg::Alt(name, _)] => Some(name.clone()),
                _ => None,
            };
            let regex = Regex::new(&re).map_err(|e| format!("pattern `{source}`: {e}"))?;
            segments.push((placeholder, regex));
        }
        Ok(Self {
            source: source.to_owned(),
            segs,
            regex,
            names,
            segments,
        })
    }

    /// The placeholder names used, alternatives' inner ones included.
    pub(crate) fn names(&self) -> &[String] {
        &self.names
    }

    /// Paths the pattern generates from distinct sample values, including
    /// a one- and a two-segment `{path}`. A pattern that matches all of
    /// another's samples shadows it.
    pub(crate) fn samples(&self) -> Vec<String> {
        const SETS: [[&str; 7]; 3] = [
            ["a", "a", "2000", "01", "01", "1", "01"],
            ["b2-c", "d/e-f", "2001", "12", "31", "23", "42"],
            ["g", "h/i/j", "2004", "02", "29", "456", "07"],
        ];
        const NAMES: [&str; 7] = ["slug", "path", "yyyy", "mm", "dd", "n", "nn"];
        SETS.iter()
            .filter_map(|set| {
                let mut b: Bindings = NAMES
                    .iter()
                    .zip(set)
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                    .collect();
                self.render(&mut b).ok()
            })
            .collect()
    }

    /// The literal text before the first placeholder.
    pub(crate) fn literal_prefix(&self) -> &str {
        match self.segs.first() {
            Some(Seg::Lit(text)) => text,
            _ => "",
        }
    }

    /// The placeholder that the last segment of the directory `dir` binds,
    /// when `dir` is a parent of (or equal to) the pattern's paths and that
    /// segment is exactly one placeholder: `{mm}` for `log/2026/05` under
    /// `log/{yyyy}/{mm}/{yyyy}-{mm}-{dd}.md`.
    pub fn segment_placeholder(&self, dir: &str) -> Option<&str> {
        let parts: Vec<&str> = dir.split('/').collect();
        if parts.len() > self.segments.len() {
            return None;
        }
        let all = parts
            .iter()
            .zip(&self.segments)
            .all(|(part, (_, re))| re.is_match(part));
        all.then(|| self.segments[parts.len() - 1].0.as_deref())
            .flatten()
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    /// Matches the whole of `path`. A placeholder used twice must bind the
    /// same value, and `yyyy`/`mm`/`dd`, when all bound, a real date.
    pub fn matches(&self, path: &str) -> Option<Bindings> {
        let caps = self.regex.captures(path)?;
        let mut bindings = Bindings::new();
        for (i, name) in self.names.iter().enumerate() {
            let Some(m) = caps.get(i + 1) else { continue };
            match bindings.get(name) {
                Some(v) if v != m.as_str() => return None,
                Some(_) => {}
                None => {
                    bindings.insert(name.clone(), m.as_str().to_owned());
                }
            }
        }
        if let (Some(y), Some(m), Some(d)) =
            (bindings.get("yyyy"), bindings.get("mm"), bindings.get("dd"))
            && !is_date(y, m, d)
        {
            return None;
        }
        Some(bindings)
    }

    /// Fills the placeholders from `bindings`. An alternatives placeholder
    /// that is not bound takes its first alternative whose placeholders are
    /// all bound, and its value is added to `bindings`. Fails with the name
    /// of the first placeholder that cannot be filled.
    pub fn render(&self, bindings: &mut Bindings) -> Result<String, String> {
        render(&self.segs, bindings)
    }

    /// A glob (plan 13 §5 syntax) matching a superset of the pattern: each
    /// placeholder becomes `*`, `{path}` becomes `**/*`.
    pub fn glob(&self) -> String {
        let mut out = String::new();
        for seg in &self.segs {
            match seg {
                Seg::Lit(text) => {
                    for c in text.chars() {
                        if matches!(c, '*' | '?' | '[' | ']' | '{' | '}' | '\\') {
                            out.push('[');
                            out.push(c);
                            out.push(']');
                        } else {
                            out.push(c);
                        }
                    }
                }
                Seg::Builtin(name) if name == "path" => out.push_str("**/*"),
                _ if out.ends_with('*') => {}
                _ => out.push('*'),
            }
        }
        out
    }
}

/// Parses a pattern. `custom` is `None` inside an alternative, where only
/// built-in placeholders are allowed.
fn parse(source: &str, custom: Option<&BTreeMap<String, Vec<String>>>) -> Result<Vec<Seg>, String> {
    let mut segs = Vec::new();
    let mut rest = source;
    while !rest.is_empty() {
        let Some(open) = rest.find(['{', '}']) else {
            segs.push(Seg::Lit(rest.to_owned()));
            break;
        };
        if rest[open..].starts_with('}') {
            return Err(format!("pattern `{source}`: unmatched `}}`"));
        }
        if open > 0 {
            segs.push(Seg::Lit(rest[..open].to_owned()));
        }
        let close = rest[open..]
            .find('}')
            .ok_or_else(|| format!("pattern `{source}`: unclosed `{{`"))?
            + open;
        let name = &rest[open + 1..close];
        if name == "path" {
            let before = &source[..source.len() - rest.len() + open];
            if !(before.is_empty() || before.ends_with('/')) {
                return Err(format!(
                    "pattern `{source}`: {{path}} must start a path segment"
                ));
            }
        }
        if builtin(name).is_some() {
            segs.push(Seg::Builtin(name.to_owned()));
        } else if let Some(alternatives) = custom.and_then(|c| c.get(name)) {
            let alts = alternatives
                .iter()
                .map(|a| parse(a, None))
                .collect::<Result<_, _>>()?;
            segs.push(Seg::Alt(name.to_owned(), alts));
        } else {
            return Err(format!(
                "pattern `{source}`: unknown placeholder {{{name}}}"
            ));
        }
        rest = &rest[close + 1..];
    }
    Ok(segs)
}

fn to_regex(segs: &[Seg], re: &mut String, names: &mut Vec<String>) {
    for seg in segs {
        match seg {
            Seg::Lit(text) => re.push_str(&regex::escape(text)),
            Seg::Builtin(name) => {
                names.push(name.clone());
                re.push_str(&format!("({})", builtin(name).unwrap_or_default()));
            }
            Seg::Alt(name, alts) => {
                names.push(name.clone());
                re.push('(');
                for (i, alt) in alts.iter().enumerate() {
                    if i > 0 {
                        re.push('|');
                    }
                    re.push_str("(?:");
                    to_regex(alt, re, names);
                    re.push(')');
                }
                re.push(')');
            }
        }
    }
}

fn render(segs: &[Seg], bindings: &mut Bindings) -> Result<String, String> {
    let mut out = String::new();
    for seg in segs {
        match seg {
            Seg::Lit(text) => out.push_str(text),
            Seg::Builtin(name) => out.push_str(bindings.get(name).ok_or_else(|| name.clone())?),
            Seg::Alt(name, alts) => {
                if let Some(value) = bindings.get(name) {
                    out.push_str(value);
                    continue;
                }
                let value = alts
                    .iter()
                    .find_map(|alt| render(alt, &mut bindings.clone()).ok())
                    .ok_or_else(|| name.clone())?;
                out.push_str(&value);
                bindings.insert(name.clone(), value);
            }
        }
    }
    Ok(out)
}

pub(crate) fn is_date(y: &str, m: &str, d: &str) -> bool {
    match (y.parse::<i16>(), m.parse::<i8>(), d.parse::<i8>()) {
        (Ok(y), Ok(m), Ok(d)) => jiff::civil::Date::new(y, m, d).is_ok(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn custom() -> BTreeMap<String, Vec<String>> {
        BTreeMap::from([(
            "handle".to_owned(),
            vec!["know-{n}".to_owned(), "{yyyy}-{mm}-{dd}".to_owned()],
        )])
    }

    fn pat(s: &str) -> Pattern {
        Pattern::compile(s, &custom()).unwrap()
    }

    fn b(pairs: &[(&str, &str)]) -> Bindings {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn repeated_placeholders_must_agree_and_dates_must_exist() {
        let p = pat("journal/{yyyy}/{mm}/{yyyy}-{mm}-{dd}.md");
        assert_eq!(
            p.matches("journal/2026/05/2026-05-09.md"),
            Some(b(&[("yyyy", "2026"), ("mm", "05"), ("dd", "09")]))
        );
        assert_eq!(p.matches("journal/2026/05/2026-06-01.md"), None);
        assert_eq!(p.matches("journal/2026/02/2026-02-30.md"), None);
        assert_eq!(p.matches("journal/2026/13/2026-13-01.md"), None);
    }

    #[test]
    fn slug_and_path() {
        let p = pat("projects/{slug}.md");
        assert!(p.matches("projects/a-b1.md").is_some());
        assert!(p.matches("projects/A.md").is_none());
        assert!(p.matches("projects/a/b.md").is_none());
        assert!(p.matches("projects/a--b.md").is_none());
        let p = pat("reference/{path}.md");
        assert_eq!(
            p.matches("reference/linux/systemd.md"),
            Some(b(&[("path", "linux/systemd")]))
        );
        assert!(p.matches("reference/x.md").is_some());
        assert!(p.matches("reference/.md").is_none());
    }

    #[test]
    fn alternatives_bind_their_name_and_inner_placeholders() {
        let p = pat("tickets/{handle}_{slug}");
        assert_eq!(
            p.matches("tickets/know-4_some-work"),
            Some(b(&[
                ("handle", "know-4"),
                ("n", "4"),
                ("slug", "some-work")
            ]))
        );
        assert_eq!(
            p.matches("tickets/2026-11-26_x"),
            Some(b(&[
                ("handle", "2026-11-26"),
                ("yyyy", "2026"),
                ("mm", "11"),
                ("dd", "26"),
                ("slug", "x")
            ]))
        );
        assert!(p.matches("tickets/know-0_x").is_none());
        assert!(p.matches("tickets/2026-02-31_x").is_none());
    }

    #[test]
    fn render_takes_the_first_fully_bound_alternative() {
        let p = pat("tickets/{handle}_{slug}");
        let mut date = b(&[("slug", "s"), ("yyyy", "2026"), ("mm", "11"), ("dd", "26")]);
        assert_eq!(p.render(&mut date).unwrap(), "tickets/2026-11-26_s");
        assert_eq!(date["handle"], "2026-11-26");
        let mut n = b(&[
            ("slug", "s"),
            ("n", "12"),
            ("yyyy", "2026"),
            ("mm", "11"),
            ("dd", "26"),
        ]);
        assert_eq!(p.render(&mut n).unwrap(), "tickets/know-12_s");
        assert_eq!(p.render(&mut b(&[("n", "1")])), Err("slug".to_owned()));
        assert_eq!(p.render(&mut b(&[("slug", "s")])), Err("handle".to_owned()));
    }

    #[test]
    fn glob_projection() {
        assert_eq!(pat("projects/{slug}.md").glob(), "projects/*.md");
        assert_eq!(pat("tickets/{handle}_{slug}").glob(), "tickets/*_*");
        assert_eq!(pat("reference/{path}.md").glob(), "reference/**/*.md");
        assert_eq!(pat("inbox/{yyyy}{mm}.md").glob(), "inbox/*.md");
        assert_eq!(pat("a[b]/{slug}.md").glob(), "a[[]b[]]/*.md");
    }

    #[test]
    fn segment_placeholders_and_samples() {
        let p = pat("log/{yyyy}/{mm}/{yyyy}-{mm}-{dd}.md");
        assert_eq!(p.segment_placeholder("log/2026"), Some("yyyy"));
        assert_eq!(p.segment_placeholder("log/2026/05"), Some("mm"));
        assert_eq!(p.segment_placeholder("log/2026/13"), None);
        assert_eq!(p.segment_placeholder("log"), None);
        assert_eq!(p.segment_placeholder("other/2026"), None);
        assert_eq!(pat("t/{handle}_{slug}").segment_placeholder("t/x"), None);
        assert_eq!(
            pat("t/{handle}").segment_placeholder("t/know-3"),
            Some("handle")
        );
        assert_eq!(pat("r/{path}/x.md").segment_placeholder("r/a"), None);
        assert_eq!(p.samples()[1], "log/2001/12/2001-12-31.md");
        assert_eq!(pat("t/{handle}_{slug}").samples()[0], "t/know-1_a");
        assert_eq!(pat("r/{path}.md").samples()[1], "r/d/e-f.md");
        assert_eq!(pat("r/{path}.md").literal_prefix(), "r/");
    }

    #[test]
    fn compile_errors() {
        let err = |s: &str| Pattern::compile(s, &custom()).unwrap_err();
        assert!(err("x/{nope}.md").contains("unknown placeholder {nope}"));
        assert!(err("x/{slug.md").contains("unclosed"));
        assert!(err("x/slug}.md").contains("unmatched"));
        assert!(err("x/a-{path}.md").contains("must start a path segment"));
        let nested = BTreeMap::from([("h".to_owned(), vec!["{handle}".to_owned()])]);
        assert!(Pattern::compile("{h}", &nested).is_err());
    }
}
