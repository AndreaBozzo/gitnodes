// Copyright 2026 Andrea Bozzo
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! `[[wikilinks]]` in note bodies: scanning and resolution.
//!
//! Scanning finds the link targets in a body, skipping code and embeds.
//! Resolution maps a target to a note through a [`WikiIndex`] built once from
//! the notes that become graph nodes. The graph build, the backlink
//! projection and the validation report all resolve through this module, so an
//! edge, a backlink and a diagnostic cannot disagree.
//!
//! Everything here is pure and I/O-free.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use pulldown_cmark::{Event, Options, Parser, Tag};

use crate::parse::{Parsed, is_included_md};

/// One wikilink found in a body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WikiLink {
    /// The target as written, without heading, label or surrounding space.
    pub target: String,
    /// Byte range of `target` in the scanned text.
    pub range: Range<usize>,
}

/// Find the wikilinks in `text`.
///
/// Recognised forms: `[[target]]`, `[[target#heading]]`, `[[target|label]]`,
/// `[[target#heading|label]]` and `[[target\|label]]` (a pipe escaped inside a
/// table). A wikilink does not span lines. Embeds (`![[x]]`), links with an
/// empty target (`[[#heading]]`, `[[]]`), markdown links whose text is in
/// brackets (`[[1]](url)`) and anything touching code (fenced or indented
/// blocks, inline spans) are skipped.
pub fn scan_wikilinks(text: &str) -> Vec<WikiLink> {
    if !text.contains("[[") {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut code: Option<Vec<Range<usize>>> = None;
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] != b'[' || bytes[i + 1] != b'[' {
            i += 1;
            continue;
        }
        let inner_start = i + 2;
        // Stop at the first bracket or line end, so a line of unclosed brackets
        // costs linear time.
        let Some(close) = bytes[inner_start..]
            .iter()
            .position(|b| matches!(b, b'[' | b']' | b'\n'))
            .map(|p| inner_start + p)
            .filter(|&p| bytes[p..].starts_with(b"]]"))
        else {
            i += 1;
            continue;
        };
        let inner = &text[inner_start..close];
        let end = close + 2;
        // `[[1]](url)` is a markdown link whose text is in brackets.
        if bytes.get(end) == Some(&b'(') {
            i = end;
            continue;
        }
        let is_embed = i > 0 && bytes[i - 1] == b'!';
        let Some(range) = target_range(inner_start, inner) else {
            i = end;
            continue;
        };
        if is_embed {
            i = end;
            continue;
        }
        let ranges = code.get_or_insert_with(|| code_ranges(text));
        let from = ranges.partition_point(|r| r.end <= i);
        if ranges.get(from).is_some_and(|r| r.start < end) {
            i = end;
            continue;
        }
        found.push(WikiLink {
            target: text[range.clone()].to_string(),
            range,
        });
        i = end;
    }
    found
}

/// Byte range of the trimmed target inside `inner`, or `None` when it is empty.
fn target_range(inner_start: usize, inner: &str) -> Option<Range<usize>> {
    let cut = inner.find(['|', '#']).unwrap_or(inner.len());
    let mut raw = &inner[..cut];
    if let Some(unescaped) = raw.strip_suffix('\\') {
        raw = unescaped;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let start = inner_start + (raw.len() - raw.trim_start().len());
    Some(start..start + trimmed.len())
}

/// Byte ranges of code blocks and inline code, in document order.
fn code_ranges(text: &str) -> Vec<Range<usize>> {
    Parser::new_ext(text, Options::ENABLE_TABLES)
        .into_offset_iter()
        .filter_map(|(event, range)| match event {
            Event::Start(Tag::CodeBlock(_)) | Event::Code(_) => Some(range),
            _ => None,
        })
        .collect()
}

/// The outcome of resolving one wikilink target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WikiResolution {
    /// The target names exactly one note.
    Found(String),
    /// No note matches.
    Missing,
    /// Several notes share the stem; the paths are sorted.
    Ambiguous(Vec<String>),
}

/// The candidate notes for wikilink resolution, indexed once per build.
///
/// Build it from the notes that become nodes: the files that pass
/// [`is_included_md`] and parse as typed notes.
#[derive(Clone, Debug, Default)]
pub struct WikiIndex {
    paths: HashSet<String>,
    by_stem: HashMap<String, Vec<String>>,
}

impl WikiIndex {
    pub fn new<'a>(paths: impl IntoIterator<Item = &'a str>) -> Self {
        let mut index = Self::default();
        for path in paths {
            if index.paths.insert(path.to_string()) {
                index
                    .by_stem
                    .entry(stem_key(path))
                    .or_default()
                    .push(path.to_string());
            }
        }
        for paths in index.by_stem.values_mut() {
            paths.sort();
        }
        index
    }

    /// Index the parsed notes that become graph nodes.
    pub fn from_parsed(parsed: &[Parsed]) -> Self {
        Self::new(
            parsed
                .iter()
                .map(|p| p.rel.as_str())
                .filter(|path| is_included_md(path)),
        )
    }

    /// Resolve a target: an exact root-relative path first (`.md` optional),
    /// then the file stem, case-insensitively, anywhere. A target holding `/`
    /// is never tried as a stem. Only a trailing `.md` is stripped.
    pub fn resolve(&self, target: &str) -> WikiResolution {
        let target = target.trim();
        let base = target.strip_suffix(".md").unwrap_or(target);
        if base.is_empty() {
            return WikiResolution::Missing;
        }
        let exact = format!("{base}.md");
        if self.paths.contains(&exact) {
            return WikiResolution::Found(exact);
        }
        // A stem never holds `/`, so a path-shaped target that missed above
        // cannot match here and stays unresolved.
        match self.by_stem.get(&base.to_lowercase()).map(Vec::as_slice) {
            None | Some([]) => WikiResolution::Missing,
            Some([only]) => WikiResolution::Found(only.clone()),
            Some(several) => WikiResolution::Ambiguous(several.to_vec()),
        }
    }
}

fn stem_key(path: &str) -> String {
    let file = path.rsplit('/').next().unwrap_or(path);
    file.strip_suffix(".md").unwrap_or(file).to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn targets(text: &str) -> Vec<String> {
        scan_wikilinks(text)
            .into_iter()
            .map(|link| link.target)
            .collect()
    }

    fn index(paths: &[&str]) -> WikiIndex {
        WikiIndex::new(paths.iter().copied())
    }

    fn found(path: &str) -> WikiResolution {
        WikiResolution::Found(path.to_string())
    }

    #[test]
    fn scan_reads_every_documented_form() {
        assert_eq!(targets("[[a]]"), ["a"]);
        assert_eq!(targets("[[a|label]]"), ["a"]);
        assert_eq!(targets("[[a#heading]]"), ["a"]);
        assert_eq!(targets("[[a#heading|label]]"), ["a"]);
        assert_eq!(targets("| x |\n|---|\n| [[a\\|label]] |"), ["a"]);
        assert_eq!(targets("[[dir/a.md]]"), ["dir/a.md"]);
        assert_eq!(targets("[[a]] and [[b]]\n[[c]]"), ["a", "b", "c"]);
    }

    #[test]
    fn scan_trims_whitespace_and_ignores_empty_targets() {
        assert_eq!(targets("[[  spaced name  |label]]"), ["spaced name"]);
        assert_eq!(targets("[[ a # h ]]"), ["a"]);
        assert!(targets("[[]]").is_empty());
        assert!(targets("[[   ]]").is_empty());
        assert!(targets("[[|label]]").is_empty());
        assert!(targets("[[#heading]]").is_empty());
    }

    #[test]
    fn scan_does_not_span_lines() {
        assert!(targets("[[a\nb]]").is_empty());
        assert!(targets("[[a\n]]").is_empty());
        assert_eq!(targets("[[a\n[[b]]"), ["b"]);
    }

    #[test]
    fn scan_ignores_embeds() {
        assert!(targets("![[image.png]]").is_empty());
        assert_eq!(targets("![[image.png]] [[note]]"), ["note"]);
    }

    #[test]
    fn scan_leaves_markdown_links_with_bracketed_text_alone() {
        assert!(targets("see [[1]](https://x.y)").is_empty());
        assert!(targets("[[a]](b.md)").is_empty());
        assert_eq!(targets("[[a]](b.md) [[c]] (aside)"), ["c"]);
    }

    #[test]
    fn scan_is_linear_on_unclosed_brackets() {
        // A quadratic scan takes minutes here; a linear one, milliseconds.
        let started = std::time::Instant::now();
        assert!(targets(&"[".repeat(1 << 20)).is_empty());
        assert!(targets(&"[[a".repeat(1 << 18)).is_empty());
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn scan_skips_fenced_code_blocks() {
        assert!(targets("```\n[[a]]\n```").is_empty());
        assert!(targets("~~~\n[[a]]\n~~~").is_empty());
        assert!(targets("````\n```\n[[a]]\n```\n````").is_empty());
        assert!(targets("```rust\n[[a]]\n```").is_empty());
        assert_eq!(targets("```\n[[a]]\n```\n[[b]]"), ["b"]);
        assert_eq!(targets("[[b]]\n```\n[[a]]\n```"), ["b"]);
    }

    #[test]
    fn scan_skips_an_unclosed_fence_to_the_end() {
        assert!(targets("```\n[[a]]\nmore [[b]]").is_empty());
        assert!(targets("~~~\n[[a]]").is_empty());
        assert_eq!(targets("[[kept]]\n```\n[[a]]"), ["kept"]);
    }

    #[test]
    fn scan_skips_indented_code_blocks() {
        assert!(targets("text\n\n    [[a]]\n").is_empty());
        assert!(targets("text\n\n\t[[a]]\n").is_empty());
        // A paragraph continuation is not code, whatever its indentation.
        assert_eq!(targets("text\n    [[a]]\n"), ["a"]);
    }

    #[test]
    fn scan_skips_inline_code() {
        assert!(targets("`[[a]]`").is_empty());
        assert!(targets("``[[a]]``").is_empty());
        assert!(targets("`` a ` [[b]] ``").is_empty());
        assert_eq!(targets("`code` [[a]] `more`"), ["a"]);
        assert_eq!(targets("`x` [[a]]"), ["a"]);
    }

    #[test]
    fn scan_survives_non_ascii_text() {
        assert_eq!(targets("é [[Café]] ü"), ["Café"]);
        assert_eq!(targets("日本語 [[ノート|ラベル]] 末尾"), ["ノート"]);
        assert_eq!(targets("[[ü#é]]"), ["ü"]);
        assert!(targets("[[é").is_empty());
        assert!(targets("[é[é]]é").is_empty());
        assert_eq!(targets("😀[[a]]😀"), ["a"]);
    }

    #[test]
    fn scan_ranges_point_at_the_target() {
        let text = "é [[ Café #h|x]] z";
        let link = &scan_wikilinks(text)[0];
        assert_eq!(&text[link.range.clone()], "Café");
    }

    #[test]
    fn scan_rejects_nested_brackets() {
        assert_eq!(targets("[[[a]]"), ["a"]);
        assert!(targets("[[a]b]]").is_empty());
    }

    #[test]
    fn resolve_exact_path_with_or_without_extension() {
        let idx = index(&["concepts/other-note.md", "a.md"]);
        assert_eq!(
            idx.resolve("concepts/other-note"),
            found("concepts/other-note.md")
        );
        assert_eq!(
            idx.resolve("concepts/other-note.md"),
            found("concepts/other-note.md")
        );
        assert_eq!(idx.resolve("a"), found("a.md"));
        assert_eq!(idx.resolve("a.md"), found("a.md"));
    }

    #[test]
    fn resolve_stem_is_case_insensitive_and_found_anywhere() {
        let idx = index(&["deep/er/Other-Note.md"]);
        assert_eq!(idx.resolve("other-note"), found("deep/er/Other-Note.md"));
        assert_eq!(idx.resolve("OTHER-NOTE.md"), found("deep/er/Other-Note.md"));
    }

    #[test]
    fn resolve_exact_path_beats_a_stem_match() {
        let idx = index(&["a.md", "dir/a.md"]);
        assert_eq!(idx.resolve("a"), found("a.md"));
        assert_eq!(idx.resolve("dir/a"), found("dir/a.md"));
    }

    #[test]
    fn resolve_ambiguous_stem_names_every_candidate() {
        let idx = index(&["x/a.md", "y/A.md", "z/b.md"]);
        assert_eq!(
            idx.resolve("a"),
            WikiResolution::Ambiguous(vec!["x/a.md".to_string(), "y/A.md".to_string()])
        );
        assert_eq!(idx.resolve("x/a"), found("x/a.md"));
    }

    #[test]
    fn resolve_missing_target() {
        let idx = index(&["a.md"]);
        assert_eq!(idx.resolve("nope"), WikiResolution::Missing);
        assert_eq!(idx.resolve(""), WikiResolution::Missing);
        assert_eq!(idx.resolve(".md"), WikiResolution::Missing);
    }

    #[test]
    fn resolve_never_tries_a_target_with_a_slash_as_stem() {
        let idx = index(&["concepts/a.md"]);
        assert_eq!(idx.resolve("other/a"), WikiResolution::Missing);
        assert_eq!(idx.resolve("a/a"), WikiResolution::Missing);
        assert_eq!(idx.resolve("./a"), WikiResolution::Missing);
    }

    #[test]
    fn resolve_strips_only_a_trailing_md() {
        let idx = index(&["notes/v0.14.md", "notes/v1.md"]);
        assert_eq!(idx.resolve("v0.14"), found("notes/v0.14.md"));
        assert_eq!(idx.resolve("v0.14.md"), found("notes/v0.14.md"));
        assert_eq!(idx.resolve("v0"), WikiResolution::Missing);
        assert_eq!(idx.resolve("v1.txt"), WikiResolution::Missing);
    }
}
