//! Static assets for both tiers: the stylesheet, the bundled fonts and the
//! favicon.
//!
//! Served under `/s/assets/` rather than a top-level prefix so that whatever
//! edge rule already lets share recipients reach `/s/<id>` lets them fetch the
//! page's styling too. Everything is compiled into the binary; there is
//! nothing to ship next to it.

use std::fmt::Write as _;
use std::sync::LazyLock;

use axum::extract::Path as AxumPath;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use sha2::{Digest, Sha256};

use super::render::HIGHLIGHT_CSS;

const STYLE: &str = include_str!("style.css");

/// Name of the stylesheet under `/s/assets/`.
const STYLESHEET: &str = "kb.css";

const FAVICON: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/favicon.svg"));

/// Name of the favicon under `/s/assets/`.
const FAVICON_NAME: &str = "favicon.svg";

macro_rules! font {
    ($name:literal) => {
        (
            $name,
            include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/fonts/", $name)),
        )
    };
}

/// Fonts by file name. Subsetting follows Google Fonts: a browser downloads a
/// file only when the page holds a character inside its `unicode-range`.
const FONTS: [(&str, &[u8]); 10] = [
    font!("geist-latin-wght-normal.woff2"),
    font!("geist-latin-wght-italic.woff2"),
    font!("geist-latin-ext-wght-normal.woff2"),
    font!("geist-latin-ext-wght-italic.woff2"),
    font!("geist-cyrillic-wght-normal.woff2"),
    font!("geist-cyrillic-wght-italic.woff2"),
    font!("geist-mono-latin-wght-normal.woff2"),
    font!("geist-mono-latin-ext-wght-normal.woff2"),
    font!("geist-mono-cyrillic-wght-normal.woff2"),
    font!("space-grotesk-latin-wght-normal.woff2"),
];

const LATIN: &str = "U+0000-00FF,U+0131,U+0152-0153,U+02BB-02BC,U+02C6,U+02DA,U+02DC,U+0304,\
U+0308,U+0329,U+2000-206F,U+20AC,U+2122,U+2191,U+2193,U+2212,U+2215,U+FEFF,U+FFFD";
const LATIN_EXT: &str = "U+0100-02BA,U+02BD-02C5,U+02C7-02CC,U+02CE-02D7,U+02DD-02FF,U+0304,\
U+0308,U+0329,U+1D00-1DBF,U+1E00-1E9F,U+1EF2-1EFF,U+2020,U+20A0-20AB,U+20AD-20C0,U+2113,\
U+2C60-2C7F,U+A720-A7FF";
const CYRILLIC: &str = "U+0301,U+0400-045F,U+0490-0491,U+04B0-04B1,U+2116";

/// The whole stylesheet: `@font-face` rules, the layout, and the code
/// highlighting colours. Built once per process.
static CSS: LazyLock<String> = LazyLock::new(|| {
    let mut css = String::new();
    let all = [
        ("latin", LATIN),
        ("latin-ext", LATIN_EXT),
        ("cyrillic", CYRILLIC),
    ];
    // Space Grotesk sets only the "sklad" wordmark, which is Latin.
    // Weight ranges are the variable fonts' own axes.
    let faces = [
        ("Geist", "geist", "normal", "100 900", &all[..]),
        ("Geist", "geist", "italic", "100 900", &all[..]),
        ("Geist Mono", "geist-mono", "normal", "100 900", &all[..]),
        (
            "Space Grotesk",
            "space-grotesk",
            "normal",
            "300 700",
            &all[..1],
        ),
    ];
    for (family, stem, style, weight, subsets) in faces {
        for &(subset, range) in subsets {
            let _ = writeln!(
                css,
                "@font-face {{ font-family: \"{family}\"; font-style: {style}; font-weight: {weight}; \
                 font-display: swap; src: url(/s/assets/{stem}-{subset}-wght-{style}.woff2) format(\"woff2\"); \
                 unicode-range: {range}; }}"
            );
        }
    }
    css.push_str(STYLE);
    css.push_str(&HIGHLIGHT_CSS);
    css
});

/// Versioned URL of the stylesheet. The query string changes whenever the CSS
/// does, which is what lets the response be cached as immutable.
pub static STYLESHEET_URL: LazyLock<String> =
    LazyLock::new(|| versioned(STYLESHEET, CSS.as_bytes()));

/// Versioned URL of the favicon, for the same reason.
pub static FAVICON_URL: LazyLock<String> = LazyLock::new(|| versioned(FAVICON_NAME, FAVICON));

fn versioned(name: &str, body: &[u8]) -> String {
    let digest = Sha256::digest(body);
    let version: String = digest[..6].iter().map(|b| format!("{b:02x}")).collect();
    format!("/s/assets/{name}?v={version}")
}

/// `GET /s/assets/<name>`. An unknown name is a plain 404.
pub async fn asset(AxumPath(name): AxumPath<String>) -> Response {
    let (content_type, body): (&str, &'static [u8]) = if name == STYLESHEET {
        ("text/css; charset=utf-8", CSS.as_bytes())
    } else if name == FAVICON_NAME {
        ("image/svg+xml", FAVICON)
    } else if let Some((_, bytes)) = FONTS.iter().find(|(file, _)| *file == name) {
        ("font/woff2", *bytes)
    } else {
        return super::not_found();
    };
    (
        StatusCode::OK,
        [
            ("content-type", content_type),
            // Fonts never change under a name; the stylesheet's and the
            // favicon's URLs carry their content hash.
            ("cache-control", "public, max-age=31536000, immutable"),
        ],
        body,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_font_face_points_at_a_bundled_file() {
        for url in CSS.split("url(/s/assets/").skip(1) {
            let name = &url[..url.find(')').unwrap()];
            assert!(
                FONTS.iter().any(|(file, _)| *file == name),
                "{name} is referenced but not bundled"
            );
        }
    }

    #[test]
    fn stylesheet_and_favicon_urls_are_versioned() {
        assert!(STYLESHEET_URL.starts_with("/s/assets/kb.css?v="));
        assert!(FAVICON_URL.starts_with("/s/assets/favicon.svg?v="));
    }
}
