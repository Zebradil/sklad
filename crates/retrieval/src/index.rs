//! The in-memory index (plan 13 sections 2–4 and 9), rebuilt on every call.
//!
//! Ranking reproduces FTS5's `bm25(fts, 2.0, 1.0, 0.5)` over the columns
//! heading, body and meta, in plain Rust: the index stays plain data that is
//! `Send + Sync`, needs no async runtime, and never pins a second SQLite
//! binding against sqlx's.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::{Duration, Instant};

use rust_stemmers::Stemmer;
use serde::{Serialize, Serializer};
use serde_json::{Map, Value};
use sklad_core::{Document, Filter, LinkKind, Resolved, Section, Unresolved, VaultIndex, resolve};

use crate::Error;
use crate::filter::{Matcher, sort_cmp};
use crate::text::{snippet, stemmer, tokens};

const HEADING_WEIGHT: f64 = 2.0;
const BODY_WEIGHT: f64 = 1.0;
const META_WEIGHT: f64 = 0.5;
/// FTS5's BM25 parameters.
const K1: f64 = 1.2;
const B: f64 = 0.75;
/// Plan 13 section 3, rule 4, in chars of indexed text.
const SOFT_CAP: usize = 2_000;
const HARD_CAP: usize = 4_000;
const MAX_EXPANSIONS: usize = 3;
/// Longer words skip typo expansion: Levenshtein is quadratic in length.
const MAX_TYPO_LEN: usize = 32;
const MAX_DEPTH: usize = 3;
const RRF_K: f64 = 10.0;

pub struct Index {
    /// Sorted by path, so chunk order is (path, line) order.
    docs: Vec<Document>,
    by_path: HashMap<String, usize>,
    chunks: Vec<Chunk>,
    /// Stem → term id.
    terms: HashMap<String, usize>,
    /// Per term, the (chunk, weighted frequency) pairs holding it.
    postings: Vec<Vec<(usize, f64)>>,
    /// Tokens per chunk over all columns.
    lengths: Vec<f64>,
    avg_length: f64,
    /// Folded, unstemmed heading and body token → number of chunks holding it.
    vocab: HashMap<String, usize>,
    /// Per document, the resolution of each of its links.
    targets: Vec<Vec<Result<Resolved, Unresolved>>>,
    /// Per document, the other documents it links to.
    out_edges: Vec<Vec<usize>>,
    /// Per document, the (source document, link index) pairs resolving to it.
    in_edges: Vec<Vec<(usize, usize)>>,
    build: Duration,
}

/// A section, or one part of a section past the size cap.
struct Chunk {
    doc: usize,
    section: usize,
    lines: (usize, usize),
    body: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchQuery {
    pub text: String,
    pub filter: Filter,
    /// Hits returned, counted after the filter and `per_doc`.
    pub limit: usize,
    /// At most this many hits per document; `None` for no cap.
    pub per_doc: Option<usize>,
}

impl Default for SearchQuery {
    fn default() -> Self {
        Self {
            text: String::new(),
            filter: Filter::default(),
            limit: 10,
            per_doc: Some(3),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SectionHit {
    pub path: String,
    pub title: String,
    /// The heading trail below the title.
    pub heading: Vec<String>,
    /// `None` for the content before the first heading.
    pub anchor: Option<String>,
    /// 1-based, inclusive, in file coordinates.
    pub lines: (usize, usize),
    pub score: f64,
    /// Plain text, at most 200 chars.
    pub snippet: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DocRow {
    pub path: String,
    pub title: String,
    pub frontmatter: Map<String, Value>,
}

/// Orders `query` results by a top-level frontmatter key. Documents without
/// the key come last; ties keep path order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortKey {
    pub key: String,
    pub desc: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    In,
    Out,
    Both,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LinkResult {
    /// Every link in the document, external and unresolved ones included.
    pub out: Vec<OutLink>,
    /// Links from other documents that resolve to this one.
    #[serde(rename = "in")]
    pub inbound: Vec<InLink>,
    /// Documents within the requested depth, nearest first.
    pub neighbours: Vec<Neighbour>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OutLink {
    pub line: usize,
    #[serde(serialize_with = "kind_name")]
    pub kind: LinkKind,
    /// The target as written.
    pub raw: String,
    pub text: String,
    pub embed: bool,
    /// Serialized as `{"resolved": {"path", "anchor"}}` or
    /// `{"unresolved": "<reason>"}`.
    #[serde(serialize_with = "target_json")]
    pub target: Result<Resolved, Unresolved>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InLink {
    /// The linking document.
    pub path: String,
    pub title: String,
    /// The heading trail, below the title, of the section holding the link.
    pub heading: Vec<String>,
    pub line: usize,
    /// The anchor the link points at in this document.
    pub anchor: Option<String>,
    pub embed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Neighbour {
    pub path: String,
    pub distance: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RelatedHit {
    pub path: String,
    pub title: String,
    pub score: f64,
    /// `link:N` for graph distance N, `shared:tags=VALUE` per shared tag, and
    /// `shared:KEY` for other list keys with shared values.
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stats {
    pub docs: usize,
    /// Indexed sections, counting each part of a split section.
    pub sections: usize,
    /// Distinct stems.
    pub terms: usize,
    pub links: usize,
    /// Non-external links that did not resolve.
    pub unresolved: usize,
    pub build: Duration,
}

impl Index {
    /// Indexes `docs`; `files` lists every vault file, so links to
    /// non-markdown files and directories resolve too.
    pub fn build(mut docs: Vec<Document>, files: &VaultIndex) -> Self {
        let started = Instant::now();
        docs.sort_by(|a, b| a.path.cmp(&b.path));
        let stemmer = stemmer();
        let mut index = Self {
            by_path: docs
                .iter()
                .enumerate()
                .map(|(i, d)| (d.path.clone(), i))
                .collect(),
            docs: Vec::new(),
            chunks: Vec::new(),
            terms: HashMap::new(),
            postings: Vec::new(),
            lengths: Vec::new(),
            avg_length: 0.0,
            vocab: HashMap::new(),
            targets: Vec::new(),
            out_edges: vec![Vec::new(); docs.len()],
            in_edges: vec![Vec::new(); docs.len()],
            build: Duration::ZERO,
        };
        // Folded word → (term id, word id); stemming once per distinct word.
        let mut words: HashMap<String, (usize, usize)> = HashMap::new();
        let mut df: Vec<usize> = Vec::new();

        for (d, doc) in docs.iter().enumerate() {
            let meta = meta_text(&doc.frontmatter);
            for (s, section) in doc.sections.iter().enumerate() {
                let heading_text = std::iter::once(doc.title.as_str())
                    .chain(heading(doc, section).iter().map(String::as_str))
                    .collect::<Vec<_>>()
                    .join(" > ");
                for (lines, body) in split(section) {
                    let first = index.chunks.last().is_none_or(|c| c.doc != d);
                    let columns = [
                        (heading_text.as_str(), HEADING_WEIGHT, true),
                        (body.as_str(), BODY_WEIGHT, true),
                        (if first { meta.as_str() } else { "" }, META_WEIGHT, false),
                    ];
                    let mut freq: HashMap<usize, f64> = HashMap::new();
                    let mut seen: HashSet<usize> = HashSet::new();
                    let mut length = 0usize;
                    for (text, weight, in_vocab) in columns {
                        for (_, word) in tokens(text) {
                            length += 1;
                            let (term, id) = match words.get(&word) {
                                Some(&ids) => ids,
                                None => {
                                    let stem = stemmer.stem(&word).into_owned();
                                    let next = index.terms.len();
                                    let term = *index.terms.entry(stem).or_insert(next);
                                    if term == index.postings.len() {
                                        index.postings.push(Vec::new());
                                    }
                                    let ids = (term, df.len());
                                    df.push(0);
                                    words.insert(word, ids);
                                    ids
                                }
                            };
                            *freq.entry(term).or_default() += weight;
                            if in_vocab {
                                seen.insert(id);
                            }
                        }
                    }
                    let chunk = index.chunks.len();
                    for (term, f) in freq {
                        index.postings[term].push((chunk, f));
                    }
                    for id in seen {
                        df[id] += 1;
                    }
                    index.lengths.push(length as f64);
                    index.chunks.push(Chunk {
                        doc: d,
                        section: s,
                        lines,
                        body,
                    });
                }
            }

            let targets: Vec<_> = doc
                .links
                .iter()
                .map(|link| resolve(&doc.path, link, files))
                .collect();
            for (i, target) in targets.iter().enumerate() {
                if let Ok(Resolved { path, .. }) = target
                    && let Some(&t) = index.by_path.get(path)
                    && t != d
                {
                    index.out_edges[d].push(t);
                    index.in_edges[t].push((d, i));
                }
            }
            index.out_edges[d].sort_unstable();
            index.out_edges[d].dedup();
            index.targets.push(targets);
        }

        index.vocab = words
            .into_iter()
            .filter(|&(_, (_, id))| df[id] > 0)
            .map(|(word, (_, id))| (word, df[id]))
            .collect();
        index.avg_length = index.lengths.iter().sum::<f64>() / index.lengths.len().max(1) as f64;
        index.docs = docs;
        index.build = started.elapsed();
        index
    }

    /// Section hits for `query.text`, best first (plan 13 section 4). Every
    /// query term is optional, and terms of four or more letters missing
    /// from the corpus add their nearest corpus words.
    pub fn search(&self, query: &SearchQuery) -> Result<Vec<SectionHit>, Error> {
        let matcher = Matcher::new(&query.filter)?;
        let allowed: Vec<bool> = self
            .docs
            .iter()
            .map(|d| matcher.matches(&d.path, &d.frontmatter))
            .collect();
        let stemmer = stemmer();
        let stems = self.query_stems(&query.text, &stemmer);

        let rows = self.chunks.len() as f64;
        let mut scores = vec![0.0; self.chunks.len()];
        for stem in &stems {
            let Some(&term) = self.terms.get(stem) else {
                continue;
            };
            let postings = &self.postings[term];
            let hits = postings.len() as f64;
            let idf = ((rows - hits + 0.5) / (hits + 0.5)).ln();
            let idf = if idf <= 0.0 { 1e-6 } else { idf };
            for &(chunk, f) in postings {
                if allowed[self.chunks[chunk].doc] {
                    let norm = K1 * (1.0 - B + B * self.lengths[chunk] / self.avg_length);
                    scores[chunk] += idf * f * (K1 + 1.0) / (f + norm);
                }
            }
        }

        let mut ranked: Vec<usize> = (0..scores.len()).filter(|&c| scores[c] > 0.0).collect();
        ranked.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]).then(a.cmp(&b)));
        let mut per_doc = vec![0usize; self.docs.len()];
        let stems: HashSet<String> = stems.into_iter().collect();
        Ok(ranked
            .into_iter()
            .filter(|&c| {
                let seen = &mut per_doc[self.chunks[c].doc];
                *seen += 1;
                query.per_doc.is_none_or(|max| *seen <= max)
            })
            .take(query.limit)
            .map(|c| self.hit(c, scores[c], &stems, &stemmer))
            .collect())
    }

    /// Documents matching `filter`, by path unless `sort` says otherwise.
    pub fn query(
        &self,
        filter: &Filter,
        sort: Option<&SortKey>,
        limit: Option<usize>,
    ) -> Result<Vec<DocRow>, Error> {
        let matcher = Matcher::new(filter)?;
        let mut docs: Vec<&Document> = self
            .docs
            .iter()
            .filter(|d| matcher.matches(&d.path, &d.frontmatter))
            .collect();
        if let Some(sort) = sort {
            fn field<'a>(d: &'a Document, key: &str) -> Option<&'a Value> {
                d.frontmatter.get(key).filter(|v| !v.is_null())
            }
            docs.sort_by(|a, b| match (field(a, &sort.key), field(b, &sort.key)) {
                (Some(x), Some(y)) if sort.desc => sort_cmp(y, x),
                (Some(x), Some(y)) => sort_cmp(x, y),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            });
        }
        Ok(docs
            .into_iter()
            .take(limit.unwrap_or(usize::MAX))
            .map(|d| DocRow {
                path: d.path.clone(),
                title: d.title.clone(),
                frontmatter: d.frontmatter.clone(),
            })
            .collect())
    }

    /// Outlinks and backlinks of `path`, and the documents within `depth`
    /// hops (at most 3) along resolved links in `direction`.
    pub fn links(
        &self,
        path: &str,
        direction: Direction,
        depth: usize,
    ) -> Result<LinkResult, Error> {
        let d = self.doc_id(path)?;
        let doc = &self.docs[d];
        let out = match direction {
            Direction::In => Vec::new(),
            _ => doc
                .links
                .iter()
                .zip(&self.targets[d])
                .map(|(link, target)| OutLink {
                    line: link.line,
                    kind: link.kind,
                    raw: link.raw.clone(),
                    text: link.text.clone(),
                    embed: link.embed,
                    target: target.clone(),
                })
                .collect(),
        };
        let inbound = match direction {
            Direction::Out => Vec::new(),
            _ => self.in_edges[d]
                .iter()
                .map(|&(s, i)| {
                    let src = &self.docs[s];
                    let link = &src.links[i];
                    InLink {
                        path: src.path.clone(),
                        title: src.title.clone(),
                        heading: src
                            .sections
                            .get(link.section)
                            .map(|section| heading(src, section).to_vec())
                            .unwrap_or_default(),
                        line: link.line,
                        anchor: link.anchor.clone(),
                        embed: link.embed,
                    }
                })
                .collect(),
        };
        let neighbours = self
            .neighbours(d, direction, depth.min(MAX_DEPTH))
            .into_iter()
            .map(|(n, distance)| Neighbour {
                path: self.docs[n].path.clone(),
                distance,
            })
            .collect();
        Ok(LinkResult {
            out,
            inbound,
            neighbours,
        })
    }

    /// Documents near `path`: RRF over graph distance (up to 2) and the
    /// number of values shared in list-valued frontmatter keys.
    pub fn related(&self, path: &str, limit: usize) -> Result<Vec<RelatedHit>, Error> {
        let src = self.doc_id(path)?;
        let mut scores = vec![0.0; self.docs.len()];
        let mut reasons: Vec<Vec<String>> = vec![Vec::new(); self.docs.len()];

        let near = self.neighbours(src, Direction::Both, 2);
        rrf(&mut scores, &near);
        for &(d, distance) in &near {
            reasons[d].push(format!("link:{distance}"));
        }

        let fm = &self.docs[src].frontmatter;
        let mut shared: Vec<(usize, Vec<String>)> = self
            .docs
            .iter()
            .enumerate()
            .filter(|&(d, _)| d != src)
            .map(|(d, doc)| (d, shared_values(fm, &doc.frontmatter)))
            .filter(|(_, values)| !values.is_empty())
            .collect();
        shared.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(&b.0)));
        let counts: Vec<(usize, usize)> = shared.iter().map(|(d, v)| (*d, v.len())).collect();
        rrf(&mut scores, &counts);
        for (d, mut values) in shared {
            values.dedup();
            reasons[d].extend(values);
        }

        let mut hits: Vec<usize> = (0..scores.len()).filter(|&d| scores[d] > 0.0).collect();
        hits.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]).then(a.cmp(&b)));
        Ok(hits
            .into_iter()
            .take(limit)
            .map(|d| RelatedHit {
                path: self.docs[d].path.clone(),
                title: self.docs[d].title.clone(),
                score: scores[d],
                reasons: std::mem::take(&mut reasons[d]),
            })
            .collect())
    }

    /// The indexed documents, sorted by path.
    pub fn documents(&self) -> &[Document] {
        &self.docs
    }

    /// The indexed document at `path`.
    pub fn document(&self, path: &str) -> Option<&Document> {
        self.by_path.get(path).map(|&d| &self.docs[d])
    }

    pub fn stats(&self) -> Stats {
        let links = self.targets.iter().flatten();
        Stats {
            docs: self.docs.len(),
            sections: self.chunks.len(),
            terms: self.terms.len(),
            links: links.clone().count(),
            unresolved: links
                .filter(|t| matches!(t, Err(e) if *e != Unresolved::External))
                .count(),
            build: self.build,
        }
    }

    fn doc_id(&self, path: &str) -> Result<usize, Error> {
        self.by_path
            .get(path)
            .copied()
            .ok_or_else(|| Error::NotFound(path.to_owned()))
    }

    /// The stems of the query's words, plus, for each word of 4 to 32 chars
    /// that is not a number and whose stem the corpus lacks, the stems of up
    /// to three vocabulary words within edit distance 1 (2 from eight chars),
    /// most frequent first. Checking the stem, not the word, keeps a correct
    /// inflection (`ports` when only `port` occurs) from pulling in neighbours
    /// such as `posts`.
    fn query_stems(&self, text: &str, stemmer: &Stemmer) -> BTreeSet<String> {
        let mut stems = BTreeSet::new();
        for (_, word) in tokens(text) {
            let stem = stemmer.stem(&word).into_owned();
            let len = word.chars().count();
            if (4..=MAX_TYPO_LEN).contains(&len)
                && !word.chars().all(char::is_numeric)
                && !self.terms.contains_key(&stem)
            {
                let max = if len >= 8 { 2 } else { 1 };
                let mut near: Vec<(&str, usize)> = self
                    .vocab
                    .iter()
                    .filter(|(w, _)| w.chars().count().abs_diff(len) <= max)
                    .filter(|(w, _)| strsim::levenshtein(&word, w) <= max)
                    .map(|(w, &df)| (w.as_str(), df))
                    .collect();
                near.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
                for (w, _) in near.into_iter().take(MAX_EXPANSIONS) {
                    stems.insert(stemmer.stem(w).into_owned());
                }
            }
            stems.insert(stem);
        }
        stems
    }

    fn hit(&self, c: usize, score: f64, stems: &HashSet<String>, stemmer: &Stemmer) -> SectionHit {
        let chunk = &self.chunks[c];
        let doc = &self.docs[chunk.doc];
        let section = &doc.sections[chunk.section];
        SectionHit {
            path: doc.path.clone(),
            title: doc.title.clone(),
            heading: heading(doc, section).to_vec(),
            anchor: section.anchor.clone(),
            lines: chunk.lines,
            score,
            snippet: snippet(&chunk.body, stems, stemmer),
        }
    }

    /// Breadth-first over resolved links; (document, distance) pairs ordered
    /// by distance, then path.
    fn neighbours(&self, src: usize, direction: Direction, depth: usize) -> Vec<(usize, usize)> {
        let mut seen = vec![false; self.docs.len()];
        seen[src] = true;
        let mut frontier = vec![src];
        let mut found = Vec::new();
        for distance in 1..=depth {
            let mut next = Vec::new();
            for &n in &frontier {
                let out = match direction {
                    Direction::In => &[][..],
                    _ => &self.out_edges[n][..],
                };
                let inbound = match direction {
                    Direction::Out => &[][..],
                    _ => &self.in_edges[n][..],
                };
                for m in out.iter().copied().chain(inbound.iter().map(|&(s, _)| s)) {
                    if !seen[m] {
                        seen[m] = true;
                        next.push(m);
                    }
                }
            }
            next.sort_unstable();
            found.extend(next.iter().map(|&m| (m, distance)));
            frontier = next;
        }
        found
    }
}

fn kind_name<S: Serializer>(kind: &LinkKind, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(match kind {
        LinkKind::RootRelative => "root_relative",
        LinkKind::FileRelative => "file_relative",
        LinkKind::Wiki => "wiki",
        LinkKind::External => "external",
    })
}

fn target_json<S: Serializer>(
    target: &Result<Resolved, Unresolved>,
    s: S,
) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    #[serde(rename_all = "snake_case")]
    enum Target<'a> {
        Resolved {
            path: &'a str,
            anchor: Option<&'a str>,
        },
        Unresolved(String),
    }
    match target {
        Ok(r) => Target::Resolved {
            path: &r.path,
            anchor: r.anchor.as_deref(),
        },
        Err(e) => Target::Unresolved(e.to_string()),
    }
    .serialize(s)
}

/// The section's heading trail without the document title.
fn heading<'a>(doc: &Document, section: &'a Section) -> &'a [String] {
    match section.trail.split_first() {
        Some((first, rest)) if *first == doc.title => rest,
        _ => &section.trail,
    }
}

/// Splits a section past the size cap (plan 13 section 3, rule 4): after
/// 2,000 chars at the next block boundary, after 4,000 at the next line.
/// Returns each part's line range and text; parts cover the whole section.
fn split(section: &Section) -> Vec<((usize, usize), String)> {
    let mut starts = vec![section.line_start];
    let mut texts = vec![String::new()];
    let mut chars = 0;
    let mut cut = false;
    for block in &section.blocks {
        for (i, line) in block.plain.split('\n').enumerate() {
            if cut || chars >= HARD_CAP {
                starts.push((block.line_start + i).min(block.line_end));
                texts.push(String::new());
                chars = 0;
                cut = false;
            }
            let Some(text) = texts.last_mut() else {
                continue;
            };
            if !text.is_empty() {
                text.push('\n');
                chars += 1;
            }
            text.push_str(line);
            chars += line.chars().count();
        }
        cut = chars > SOFT_CAP;
    }
    let ends = starts
        .iter()
        .skip(1)
        .map(|&next| next - 1)
        .chain([section.line_end]);
    starts
        .iter()
        .zip(ends)
        .map(|(&start, end)| (start, end.max(start)))
        .zip(texts)
        .collect()
}

/// Frontmatter string values, including strings inside lists.
fn meta_text(frontmatter: &Map<String, Value>) -> String {
    let mut out = String::new();
    for value in frontmatter.values() {
        let items = match value {
            Value::Array(items) => items.as_slice(),
            v => std::slice::from_ref(v),
        };
        for s in items.iter().filter_map(Value::as_str) {
            out.push_str(s);
            out.push('\n');
        }
    }
    out
}

/// One reason per value both documents list under the same key. Only tag
/// values are shown: other lists may hold addresses or names.
fn shared_values(a: &Map<String, Value>, b: &Map<String, Value>) -> Vec<String> {
    let mut out = Vec::new();
    for (key, value) in a {
        let (Some(xs), Some(ys)) = (value.as_array(), b.get(key).and_then(Value::as_array)) else {
            continue;
        };
        for (i, x) in xs.iter().enumerate() {
            if ys.contains(x) && !xs[..i].contains(x) {
                if key == "tags" {
                    let shown = x.as_str().map_or_else(|| x.to_string(), str::to_owned);
                    out.push(format!("shared:{key}={shown}"));
                } else {
                    out.push(format!("shared:{key}"));
                }
            }
        }
    }
    out
}

/// Adds reciprocal-rank scores for a list ordered best first, keyed by what
/// it was ranked on; equal keys share the better rank.
fn rrf(scores: &mut [f64], ranked: &[(usize, usize)]) {
    let mut rank = 0;
    for (i, &(d, key)) in ranked.iter().enumerate() {
        if i == 0 || key != ranked[i - 1].1 {
            rank = i + 1;
        }
        scores[d] += 1.0 / (RRF_K + rank as f64);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(docs: &[(&str, &str)]) -> Index {
        let docs: Vec<Document> = docs
            .iter()
            .map(|(path, src)| Document::parse(path, src.as_bytes()).unwrap())
            .collect();
        let files = VaultIndex::new(docs.iter().map(|d| d.path.clone()));
        Index::build(docs, &files)
    }

    fn hits(index: &Index, text: &str) -> Vec<(String, Vec<String>)> {
        let query = SearchQuery {
            text: text.to_owned(),
            per_doc: None,
            ..SearchQuery::default()
        };
        index
            .search(&query)
            .unwrap()
            .into_iter()
            .map(|h| (h.path, h.heading))
            .collect()
    }

    #[test]
    fn index_is_send_and_sync() {
        fn check<T: Send + Sync>() {}
        check::<Index>();
    }

    #[test]
    fn large_sections_split_at_blocks_then_lines() {
        let para = format!("{}\n\n", "word ".repeat(100).trim_end());
        let src = format!("# T\n\n## Big\n\n{}## Next\n\nsmall\n", para.repeat(9));
        let doc = Document::parse("a.md", src.as_bytes()).unwrap();
        let parts = split(&doc.sections[1]);
        let lines: Vec<(usize, usize)> = parts.iter().map(|(l, _)| *l).collect();
        // 499 chars per paragraph: the cut follows the paragraph that passes 2,000.
        assert_eq!(lines, [(3, 14), (15, 22)]);
        assert_eq!(parts[0].1.chars().count(), 499 * 5 + 4);
        assert_eq!(split(&doc.sections[2]), [((23, 25), "small".to_owned())]);

        let code = format!(
            "# T\n\n```\n{}```\n",
            format!("{}\n", "x".repeat(99)).repeat(100)
        );
        let doc = Document::parse("b.md", code.as_bytes()).unwrap();
        let parts = split(&doc.sections[0]);
        let lines: Vec<(usize, usize)> = parts.iter().map(|(l, _)| *l).collect();
        // One block of 100-char lines: cut at the line after the part passes 4,000.
        assert_eq!(lines, [(1, 44), (45, 85), (86, 104)]);
        assert!(parts.iter().all(|(_, t)| t.chars().count() < 4_100));

        let index = build(&[("a.md", &src)]);
        let big = index
            .search(&SearchQuery {
                text: "word".to_owned(),
                per_doc: None,
                ..SearchQuery::default()
            })
            .unwrap();
        assert_eq!(big.len(), 2);
        assert!(big.iter().all(|h| h.heading == ["Big"]));
    }

    #[test]
    fn heading_hits_outrank_body_hits_and_more_terms_rank_higher() {
        let index = build(&[
            (
                "a.md",
                "# A\n\n## Other\n\nsome text about rust and more filler words\n",
            ),
            ("b.md", "# B\n\n## Rust\n\nsome text\n"),
            ("c.md", "# C\n\nrust cargo build\n"),
            ("d.md", "# D\n\nnothing relevant\n"),
        ]);
        let got = hits(&index, "rust");
        assert_eq!(got[0], ("b.md".to_owned(), vec!["Rust".to_owned()]));
        assert_eq!(got.len(), 3);
        assert_eq!(hits(&index, "rust cargo")[0].0, "c.md");
    }

    #[test]
    fn per_doc_caps_hits_from_one_document() {
        let index = build(&[
            (
                "a.md",
                "# A\n## x1\nkiwi\n## x2\nkiwi\n## x3\nkiwi\n## x4\nkiwi\n",
            ),
            ("b.md", "# B\nkiwi kiwi\n"),
        ]);
        let query = |per_doc| SearchQuery {
            text: "kiwi".to_owned(),
            per_doc,
            ..SearchQuery::default()
        };
        let count = |per_doc, path: &str| {
            index
                .search(&query(per_doc))
                .unwrap()
                .iter()
                .filter(|h| h.path == path)
                .count()
        };
        assert_eq!(count(Some(3), "a.md"), 3);
        assert_eq!(count(Some(1), "a.md"), 1);
        assert_eq!(count(None, "a.md"), 4);
        assert_eq!(count(Some(1), "b.md"), 1);
    }

    #[test]
    fn typo_expansion_rules() {
        let index = build(&[
            (
                "a.md",
                "# A\n\nfirecracker snapshot snapshots network networks netwerk 2026 cake\n",
            ),
            ("b.md", "# B\n\nnetwork network cave care\n"),
        ]);
        let stems = |text: &str| index.query_stems(text, &stemmer());
        // Unknown word, distance 2 from eight chars: expands.
        assert!(stems("firecraker").contains("firecrack"));
        // Known word: no expansion.
        assert_eq!(stems("cake").into_iter().collect::<Vec<_>>(), ["cake"]);
        // Distance 1 up to seven chars, three words at most, most frequent first.
        let got = stems("cate");
        assert!(got.contains("cate") && got.len() == 4, "{got:?}");
        // Short and numeric words never expand.
        assert_eq!(stems("cak").len(), 1);
        assert_eq!(stems("2025").len(), 1);
        assert!(!hits(&index, "netwrk").is_empty());
    }

    #[test]
    fn typo_expansion_skips_known_stems_and_long_words() {
        let (w32, w33) = ("c".repeat(32), "d".repeat(33));
        let index = build(&[("a.md", &format!("# A\n\nport posts parts {w32} {w33}\n"))]);
        let stems = |text: &str| index.query_stems(text, &stemmer());
        assert_eq!(stems("ports").into_iter().collect::<Vec<_>>(), ["port"]);
        assert_eq!(stems(&format!("{}x", &w32[1..])).len(), 2);
        assert_eq!(stems(&format!("{}x", &w33[1..])).len(), 1);
    }

    #[test]
    fn heading_trail_drops_the_title_only() {
        let doc = Document::parse("a.md", b"pre\n# Title\n## Sub\n").unwrap();
        let trails: Vec<&[String]> = doc.sections.iter().map(|s| heading(&doc, s)).collect();
        assert_eq!(trails, [&[][..], &[][..], &["Sub".to_owned()][..]]);
        let doc = Document::parse("b.md", b"## Only\n").unwrap();
        assert_eq!(heading(&doc, &doc.sections[0]), ["Only"]);
    }

    #[test]
    fn frontmatter_strings_are_searchable_once_per_document() {
        let index = build(&[(
            "a.md",
            "---\ntags: [zebra]\nowner: okapi\nn: 3\n---\n# A\n## One\nx\n## Two\ny\n",
        )]);
        let got = hits(&index, "zebra okapi");
        assert_eq!(got, [("a.md".to_owned(), vec![])]);
    }
}
