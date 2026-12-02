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

use gitnodes_domain::split_frontmatter;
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

/// The text a wikilink should carry after `old_path` was renamed to
/// `new_path`, or `None` when `target` does not resolve to `old_path` or its
/// text can stay as it is.
///
/// A bare name stays bare when the new stem resolves to the new path, and
/// becomes a path otherwise (the new stem may now be ambiguous or shadowed).
/// A path stays a path. The `.md` suffix is kept or left out as written. A
/// target that cannot be spelled so that it resolves to the new path is left
/// as it is.
pub fn retarget_for_rename(
    old_index: &WikiIndex,
    new_index: &WikiIndex,
    old_path: &str,
    new_path: &str,
    target: &str,
) -> Option<String> {
    if old_index.resolve(target) != WikiResolution::Found(old_path.to_string()) {
        return None;
    }
    let with_md = target.trim().ends_with(".md");
    let spell = |path: &str| {
        let base = path.strip_suffix(".md").unwrap_or(path);
        if with_md {
            format!("{base}.md")
        } else {
            base.to_string()
        }
    };
    let mut chosen = spell(new_path);
    if !target.contains('/') {
        let file = new_path.rsplit('/').next().unwrap_or(new_path);
        let bare = spell(file);
        if new_index.resolve(&bare) == WikiResolution::Found(new_path.to_string()) {
            chosen = bare;
        }
    }
    // Never write a form that does not resolve to the new path or that does
    // not survive scanning (a path holding `|`, `#` or brackets).
    let resolves = new_index.resolve(&chosen) == WikiResolution::Found(new_path.to_string());
    let scans = scan_wikilinks(&format!("[[{chosen}]]"))
        .first()
        .is_some_and(|link| link.target == chosen);
    (resolves && scans && chosen != target.trim()).then_some(chosen)
}

/// Rewrite the target text of the wikilinks in a note (frontmatter untouched)
/// with `retarget`, keeping heading, label and the rest of the text. Returns
/// `None` when nothing changed.
pub fn rewrite_wikilink_targets(
    content: &str,
    mut retarget: impl FnMut(&str) -> Option<String>,
) -> Option<String> {
    let (_, body) = split_frontmatter(content);
    let offset = content.len() - body.len();
    let mut out = String::new();
    let mut copied = 0;
    let mut changed = false;
    for link in scan_wikilinks(body) {
        let Some(new_target) = retarget(&link.target) else {
            continue;
        };
        out.push_str(&content[copied..offset + link.range.start]);
        out.push_str(&new_target);
        copied = offset + link.range.end;
        changed = true;
    }
    if !changed {
        return None;
    }
    out.push_str(&content[copied..]);
    Some(out)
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

    /// Rewrite `content` for the rename of `old` to `new` among `all` notes.
    fn rename(all: &[&str], old: &str, new: &str, content: &str) -> Option<String> {
        let old_index = index(all);
        let renamed: Vec<&str> = all
            .iter()
            .map(|p| if *p == old { new } else { *p })
            .collect();
        let new_index = index(&renamed);
        rewrite_wikilink_targets(content, |target| {
            retarget_for_rename(&old_index, &new_index, old, new, target)
        })
    }

    const OLD: &str = "concepts/old.md";

    #[test]
    fn rename_leaves_a_bare_name_alone_when_the_stem_still_resolves() {
        let all = [OLD, "concepts/b.md"];
        assert_eq!(
            rename(&all, OLD, "adrs/old.md", "[[old]] [[old#h|l]]"),
            None
        );
    }

    #[test]
    fn rename_rewrites_a_bare_name_and_keeps_heading_and_label() {
        let all = [OLD, "concepts/b.md"];
        let out = rename(
            &all,
            OLD,
            "adrs/new.md",
            "x [[old]] [[old#h]] [[old|l]] [[old#h|l]]",
        );
        assert_eq!(
            out.as_deref(),
            Some("x [[new]] [[new#h]] [[new|l]] [[new#h|l]]")
        );
    }

    #[test]
    fn rename_keeps_the_md_suffix_as_written() {
        let all = [OLD];
        assert_eq!(
            rename(&all, OLD, "adrs/new.md", "[[old.md]] [[old]]").as_deref(),
            Some("[[new.md]] [[new]]")
        );
    }

    #[test]
    fn rename_keeps_a_path_a_path() {
        let all = [OLD, "adrs/other.md"];
        let out = rename(
            &all,
            OLD,
            "adrs/new.md",
            "[[concepts/old]] [[concepts/old.md#h|l]]",
        );
        assert_eq!(out.as_deref(), Some("[[adrs/new]] [[adrs/new.md#h|l]]"));
    }

    #[test]
    fn rename_switches_to_the_path_when_the_new_stem_is_ambiguous() {
        let all = [OLD, "x/new.md"];
        let out = rename(&all, OLD, "adrs/new.md", "[[old]] [[old.md]]");
        assert_eq!(out.as_deref(), Some("[[adrs/new]] [[adrs/new.md]]"));
    }

    #[test]
    fn rename_matches_the_name_ignoring_case() {
        let all = [OLD];
        assert_eq!(
            rename(&all, OLD, "concepts/new.md", "[[OLD]]").as_deref(),
            Some("[[new]]")
        );
    }

    #[test]
    fn rename_does_not_touch_links_that_do_not_resolve_to_the_renamed_note() {
        // Ambiguous before the rename, another note, a missing target.
        let all = [OLD, "y/old.md", "concepts/b.md"];
        assert_eq!(
            rename(&all, OLD, "adrs/new.md", "[[old]] [[b]] [[gone]]"),
            None
        );
    }

    #[test]
    fn rename_leaves_code_embeds_and_frontmatter_alone() {
        let all = [OLD];
        let content = "---\ntype: concept\nrelated: [[old]]\n---\n\
                       `[[old]]` ![[old]]\n```\n[[old]]\n```\n[[old]]\n";
        let out = rename(&all, OLD, "adrs/new.md", content).unwrap();
        assert_eq!(
            out,
            "---\ntype: concept\nrelated: [[old]]\n---\n\
             `[[old]]` ![[old]]\n```\n[[old]]\n```\n[[new]]\n"
        );
    }

    #[test]
    fn rename_keeps_non_ascii_text_and_escaped_table_pipes() {
        let all = [OLD];
        let out = rename(
            &all,
            OLD,
            "adrs/new.md",
            "é | [[old\\|ü]] 日本 [[ old ]] 😀",
        );
        assert_eq!(out.as_deref(), Some("é | [[new\\|ü]] 日本 [[ new ]] 😀"));
    }

    #[test]
    fn rename_never_writes_a_form_that_does_not_resolve_or_scan() {
        let all = [OLD];
        // `#` and `|` cannot be spelled inside a wikilink.
        assert_eq!(rename(&all, OLD, "adrs/new#1.md", "[[old]]"), None);
        assert_eq!(rename(&all, OLD, "adrs/a|b.md", "[[old]]"), None);
    }

    #[test]
    fn rename_rewritten_links_resolve_to_the_new_path() {
        let all = [OLD, "x/new.md", "y/other.md"];
        let new_path = "adrs/new.md";
        let renamed = ["adrs/new.md", "x/new.md", "y/other.md"];
        let new_index = index(&renamed);
        for target in ["old", "old.md", "OLD", "concepts/old", "concepts/old.md"] {
            let out = rename(&all, OLD, new_path, &format!("[[{target}]]")).unwrap();
            let rewritten = &scan_wikilinks(&out)[0].target;
            assert_eq!(new_index.resolve(rewritten), found(new_path), "{target}");
        }
    }
}
