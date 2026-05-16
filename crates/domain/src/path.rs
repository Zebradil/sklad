use std::path::Path;

use jiff::civil::Date;

use crate::entity::Kind;

#[derive(Debug, thiserror::Error)]
pub enum PathError {
    #[error("path is outside the knowledge base root")]
    OutsideRoot,
    #[error("absolute paths are not allowed")]
    AbsolutePath,
    #[error("unrecognized path: {0}")]
    Unrecognized(String),
}

pub fn classify(rel_path: &Path) -> Result<(Kind, String), PathError> {
    let path_str = rel_path.to_string_lossy();

    if rel_path.is_absolute() {
        return Err(PathError::AbsolutePath);
    }

    for component in rel_path.components() {
        if let std::path::Component::ParentDir = component {
            return Err(PathError::OutsideRoot);
        }
    }

    if rel_path.extension().is_none_or(|ext| ext != "md") {
        return Err(PathError::Unrecognized(path_str.into_owned()));
    }

    let components: Vec<&str> = rel_path
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect();

    if components.is_empty() {
        return Err(PathError::Unrecognized(path_str.into_owned()));
    }

    if components[0] == "templates" {
        let slug = rel_path
            .strip_prefix("templates")
            .unwrap_or(rel_path)
            .with_extension("")
            .to_string_lossy()
            .replace('\\', "/");
        return Ok((Kind::Template, slug));
    }

    if components[0] == "projects" {
        return classify_project(&components, rel_path);
    }

    if components[0] == "people" && components.len() == 2 {
        let slug = stem(components[1]);
        return Ok((Kind::Person, slug));
    }

    if components[0] == "areas" {
        return classify_area(&components, rel_path);
    }

    if components[0] == "reference" {
        let slug = rel_path
            .strip_prefix("reference")
            .unwrap_or(rel_path)
            .with_extension("")
            .to_string_lossy()
            .replace('\\', "/");
        return Ok((Kind::Reference, slug));
    }

    if components[0] == "journal"
        && components.len() == 4
        && is_valid_journal_path(components[1], components[2], components[3])
    {
        let slug = stem(components[3]);
        return Ok((Kind::Journal, slug));
    }

    if components[0] == "inbox" {
        let slug = rel_path
            .strip_prefix("inbox")
            .unwrap_or(rel_path)
            .with_extension("")
            .to_string_lossy()
            .replace('\\', "/");
        return Ok((Kind::Inbox, slug));
    }

    Err(PathError::Unrecognized(path_str.into_owned()))
}

fn classify_project(components: &[&str], rel_path: &Path) -> Result<(Kind, String), PathError> {
    match components.len() {
        2 => {
            let slug = stem(components[1]);
            Ok((Kind::Project, slug))
        }
        3.. => {
            let slug = components[1].to_owned();
            if components.len() == 3 && components[2] == "index.md" {
                Ok((Kind::ProjectDir, slug))
            } else {
                // Use the full path relative to projects/ (minus extension) so that
                // projects/a/notes.md and projects/b/notes.md get distinct slugs.
                let slug = rel_path
                    .strip_prefix("projects")
                    .unwrap_or(rel_path)
                    .with_extension("")
                    .to_string_lossy()
                    .replace('\\', "/");
                Ok((Kind::Project, slug))
            }
        }
        _ => Err(PathError::Unrecognized(
            rel_path.to_string_lossy().into_owned(),
        )),
    }
}

fn classify_area(components: &[&str], rel_path: &Path) -> Result<(Kind, String), PathError> {
    match components.len() {
        2 => {
            let slug = stem(components[1]);
            Ok((Kind::Area, slug))
        }
        3.. => {
            let slug = components[1].to_owned();
            if components.len() == 3 && components[2] == "index.md" {
                Ok((Kind::AreaDir, slug))
            } else {
                // Use the full path relative to areas/ (minus extension) so that
                // areas/home/notes.md and areas/work/notes.md get distinct slugs.
                let slug = rel_path
                    .strip_prefix("areas")
                    .unwrap_or(rel_path)
                    .with_extension("")
                    .to_string_lossy()
                    .replace('\\', "/");
                Ok((Kind::Area, slug))
            }
        }
        _ => Err(PathError::Unrecognized(
            rel_path.to_string_lossy().into_owned(),
        )),
    }
}

fn is_valid_journal_path(year: &str, month: &str, date_file: &str) -> bool {
    let is_digits = |s: &str, n: usize| s.len() == n && s.chars().all(|c| c.is_ascii_digit());
    let Some(date_stem) = date_file.strip_suffix(".md") else {
        return false;
    };
    let parts: Vec<&str> = date_stem.splitn(3, '-').collect();
    if !(parts.len() == 3
        && is_digits(year, 4)
        && is_digits(month, 2)
        && is_digits(parts[0], 4)
        && is_digits(parts[1], 2)
        && is_digits(parts[2], 2)
        && parts[0] == year
        && parts[1] == month)
    {
        return false;
    }
    // Validate that the digits form a real calendar date.
    let (Ok(y), Ok(m), Ok(d)) = (
        year.parse::<i16>(),
        month.parse::<i8>(),
        parts[2].parse::<i8>(),
    ) else {
        return false;
    };
    Date::new(y, m, d).is_ok()
}

fn stem(filename: &str) -> String {
    filename.strip_suffix(".md").unwrap_or(filename).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn project_file() {
        let (kind, slug) = classify(Path::new("projects/my-project.md")).unwrap();
        assert_eq!(kind, Kind::Project);
        assert_eq!(slug, "my-project");
    }

    #[test]
    fn project_dir() {
        let (kind, slug) = classify(Path::new("projects/big-project/index.md")).unwrap();
        assert_eq!(kind, Kind::ProjectDir);
        assert_eq!(slug, "big-project");
    }

    #[test]
    fn project_nested_file() {
        let (kind, slug) = classify(Path::new("projects/big-project/notes.md")).unwrap();
        assert_eq!(kind, Kind::Project);
        assert_eq!(slug, "big-project/notes");
    }

    #[test]
    fn project_nested_siblings_are_distinct() {
        let (_, slug_a) = classify(Path::new("projects/a/notes.md")).unwrap();
        let (_, slug_b) = classify(Path::new("projects/b/notes.md")).unwrap();
        assert_ne!(slug_a, slug_b);
    }

    #[test]
    fn person() {
        let (kind, slug) = classify(Path::new("people/john-doe.md")).unwrap();
        assert_eq!(kind, Kind::Person);
        assert_eq!(slug, "john-doe");
    }

    #[test]
    fn area_file() {
        let (kind, slug) = classify(Path::new("areas/health.md")).unwrap();
        assert_eq!(kind, Kind::Area);
        assert_eq!(slug, "health");
    }

    #[test]
    fn area_dir() {
        let (kind, slug) = classify(Path::new("areas/finance/index.md")).unwrap();
        assert_eq!(kind, Kind::AreaDir);
        assert_eq!(slug, "finance");
    }

    #[test]
    fn area_nested_file() {
        let (kind, slug) = classify(Path::new("areas/home/notes.md")).unwrap();
        assert_eq!(kind, Kind::Area);
        assert_eq!(slug, "home/notes");
    }

    #[test]
    fn area_nested_siblings_are_distinct() {
        let (_, slug_a) = classify(Path::new("areas/home/notes.md")).unwrap();
        let (_, slug_b) = classify(Path::new("areas/work/notes.md")).unwrap();
        assert_ne!(slug_a, slug_b);
    }

    #[test]
    fn reference_nested() {
        let (kind, _slug) = classify(Path::new("reference/books/rust-book.md")).unwrap();
        assert_eq!(kind, Kind::Reference);
    }

    #[test]
    fn journal() {
        let (kind, slug) = classify(Path::new("journal/2026/05/2026-05-14.md")).unwrap();
        assert_eq!(kind, Kind::Journal);
        assert_eq!(slug, "2026-05-14");
    }

    #[test]
    fn journal_invalid_structure() {
        let result = classify(Path::new("journal/foo/bar/baz.md"));
        assert!(matches!(result, Err(PathError::Unrecognized(_))));
    }

    #[test]
    fn journal_mismatched_date() {
        let result = classify(Path::new("journal/2026/05/2026-06-14.md"));
        assert!(matches!(result, Err(PathError::Unrecognized(_))));
    }

    #[test]
    fn journal_impossible_date() {
        let result = classify(Path::new("journal/2026/99/2026-99-99.md"));
        assert!(matches!(result, Err(PathError::Unrecognized(_))));
    }

    #[test]
    fn inbox() {
        let (kind, slug) = classify(Path::new("inbox/2026-05-14-quick-note.md")).unwrap();
        assert_eq!(kind, Kind::Inbox);
        assert_eq!(slug, "2026-05-14-quick-note");
    }

    #[test]
    fn template() {
        let (kind, _slug) = classify(Path::new("templates/daily.md")).unwrap();
        assert_eq!(kind, Kind::Template);
    }

    #[test]
    fn outside_root() {
        let result = classify(Path::new("../etc/passwd"));
        assert!(matches!(result, Err(PathError::OutsideRoot)));
    }

    #[test]
    fn absolute_path() {
        let result = classify(&PathBuf::from("/etc/passwd"));
        assert!(matches!(result, Err(PathError::AbsolutePath)));
    }

    #[test]
    fn unrecognized() {
        let result = classify(Path::new("random/stuff.md"));
        assert!(matches!(result, Err(PathError::Unrecognized(_))));
    }

    #[test]
    fn non_md_extension_rejected() {
        let result = classify(Path::new("projects/foo.txt"));
        assert!(matches!(result, Err(PathError::Unrecognized(_))));
    }

    #[test]
    fn no_extension_rejected() {
        let result = classify(Path::new("people/jane-doe"));
        assert!(matches!(result, Err(PathError::Unrecognized(_))));
    }
}
