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

//! Parsing helpers: markdown file → internal `Parsed` intermediate.

use gitnodes_domain::{BrainConfig, EdgeKind, get_path_in_mapping, split_frontmatter};
use serde_yaml::Value;

use crate::wikilink::scan_wikilinks;

/// A typed Brain doc parsed out of raw markdown. Internal to the graph build;
/// not exposed as a public API surface.
pub struct Parsed {
    pub rel: String,
    pub sha: String,
    pub title: String,
    pub summary: String,
    pub node_type: String,
    pub tags: Vec<String>,
    pub links: Vec<ParsedLink>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedLink {
    pub target: String,
    pub kind: EdgeKind,
    /// How `target` is to be read: a relative path, or a wikilink name.
    pub form: LinkForm,
}

/// The syntax a body link was written in. Frontmatter links are always `Path`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkForm {
    /// A path, relative to the note for body links.
    Path,
    /// A `[[wikilink]]` target, resolved through [`crate::WikiIndex`].
    Wiki,
}

/// True if a path should be included in the Brain graph.
/// Skips hidden segments, `templates/`, README, AGENTS.
pub fn is_included_md(path: &str) -> bool {
    if !path.ends_with(".md") {
        return false;
    }
    for seg in path.split('/') {
        if seg.starts_with('.') || seg == "templates" {
            return false;
        }
    }
    let file = path.rsplit('/').next().unwrap_or(path);
    if file.eq_ignore_ascii_case("README.md") || file.eq_ignore_ascii_case("AGENTS.md") {
        return false;
    }
    true
}

pub fn parse_file(raw: &str, rel: &str, sha: &str, config: &BrainConfig) -> Option<Parsed> {
    let (front, body) = split_frontmatter(raw);
    if front.is_empty() {
        return None;
    }

    let frontmatter = serde_yaml::from_str::<Value>(front).ok()?;
    let node_type = yaml_string_at_path(&frontmatter, &config.type_key)?;
    let tags = yaml_string_sequence(&frontmatter, "tags");

    let title = config
        .lookup(&node_type)
        .and_then(|spec| spec.title_key.as_deref())
        .and_then(|key| {
            yaml_string(&frontmatter, key).map(|value| {
                if key == "topic" {
                    title_case(value.as_str())
                } else {
                    value
                }
            })
        })
        .or_else(|| yaml_string(&frontmatter, "topic").map(|topic| title_case(topic.as_str())))
        .unwrap_or_else(|| {
            first_heading(body).unwrap_or_else(|| {
                std::path::Path::new(rel)
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| rel.to_string())
            })
        });

    let summary = extract_summary(body);
    let mut links = extract_links(body);
    links.extend(extract_wikilinks(body));
    links.extend(extract_frontmatter_links(&frontmatter, &node_type, config));

    Some(Parsed {
        rel: rel.to_string(),
        sha: sha.to_string(),
        title,
        summary,
        node_type,
        tags,
        links,
    })
}

fn yaml_string(root: &Value, key: &str) -> Option<String> {
    root.as_mapping()?
        .get(Value::String(key.to_string()))?
        .as_str()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToOwned::to_owned)
}

/// Like `yaml_string`, for a dotted path such as `metadata.type`.
fn yaml_string_at_path(root: &Value, path: &str) -> Option<String> {
    get_path_in_mapping(root.as_mapping()?, path)?
        .as_str()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToOwned::to_owned)
}

fn yaml_string_sequence(root: &Value, key: &str) -> Vec<String> {
    root.as_mapping()
        .and_then(|map| map.get(Value::String(key.to_string())))
        .and_then(Value::as_sequence)
        .map(|seq| {
            seq.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|tag| !tag.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn first_heading(body: &str) -> Option<String> {
    for line in body.lines() {
        let l = line.trim_start();
        if let Some(rest) = l.strip_prefix("# ") {
            return Some(clean_heading(rest));
        }
    }
    None
}

fn clean_heading(h: &str) -> String {
    let mut s = h.trim().to_string();
    for prefix in ["Concept: ", "ADR: ", "Meeting: ", "ADR 001: ", "ADR 002: "] {
        if s.starts_with(prefix) {
            s = s.trim_start_matches(prefix).to_string();
        }
    }
    if s.len() > 60 {
        s.truncate(57);
        s.push('…');
    }
    s
}

fn title_case(s: &str) -> String {
    let s = s.replace(['-', '_'], " ");
    s.split_whitespace()
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(first) => first.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn extract_summary(body: &str) -> String {
    let mut in_summary = false;
    let mut in_fence = false;
    let mut buf = String::new();
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if trimmed.starts_with("## ") {
            if in_summary {
                break;
            }
            if trimmed.to_lowercase().contains("summary")
                || trimmed.to_lowercase().contains("riepilogo")
            {
                in_summary = true;
                continue;
            }
        }
        if in_summary {
            if trimmed.is_empty() {
                if !buf.is_empty() {
                    break;
                }
                continue;
            }
            if !is_summary_text_line(trimmed) {
                continue;
            }
            if !buf.is_empty() {
                buf.push(' ');
            }
            buf.push_str(trimmed);
        }
    }
    if buf.is_empty() {
        let mut in_fence = false;
        for line in body.lines() {
            let t = line.trim();
            if t.starts_with("```") {
                in_fence = !in_fence;
                continue;
            }
            if in_fence || !is_summary_text_line(t) {
                continue;
            }
            buf = t.to_string();
            break;
        }
    }
    let cleaned = strip_md(&buf);
    truncate(&cleaned, 180)
}

fn is_summary_text_line(line: &str) -> bool {
    if line.is_empty()
        || line.starts_with('#')
        || line.starts_with('>')
        || line.starts_with("![")
        || line.starts_with("<img")
        || line.starts_with('|')
        || line.starts_with("```")
        || line.starts_with("---")
    {
        return false;
    }

    !(line.starts_with('*') && line.ends_with('*'))
}

fn strip_md(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c == '!'
            && s[i..].starts_with("![")
            && let Some(close) = s[i..].find("](")
        {
            let text_end = i + close;
            if let Some(paren) = s[text_end..].find(')') {
                let skip_to = text_end + paren + 1;
                while let Some(&(j, _)) = chars.peek() {
                    if j >= skip_to {
                        break;
                    }
                    chars.next();
                }
                continue;
            }
        }
        if c == '['
            && let Some(close) = s[i..].find("](")
        {
            let text_end = i + close;
            out.push_str(&s[i + 1..text_end]);
            if let Some(paren) = s[text_end..].find(')') {
                let skip_to = text_end + paren + 1;
                while let Some(&(j, _)) = chars.peek() {
                    if j >= skip_to {
                        break;
                    }
                    chars.next();
                }
                continue;
            }
        }
        if c == '*' || c == '_' || c == '`' {
            continue;
        }
        out.push(c);
    }
    out
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn extract_links(body: &str) -> Vec<ParsedLink> {
    let mut out = Vec::new();
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b']'
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'('
            && let Some(end) = body[i + 2..].find(')')
        {
            let url = &body[i + 2..i + 2 + end];
            if url.ends_with(".md") && !url.starts_with("http") {
                let clean = url.split('#').next().unwrap_or(url).to_string();
                out.push(ParsedLink {
                    target: clean,
                    kind: EdgeKind::Body,
                    form: LinkForm::Path,
                });
            }
            i = i + 2 + end + 1;
            continue;
        }
        i += 1;
    }
    out
}

fn extract_wikilinks(body: &str) -> Vec<ParsedLink> {
    scan_wikilinks(body)
        .into_iter()
        .map(|link| ParsedLink {
            target: link.target,
            kind: EdgeKind::Body,
            form: LinkForm::Wiki,
        })
        .collect()
}

fn extract_frontmatter_links(
    frontmatter: &Value,
    node_type: &str,
    config: &BrainConfig,
) -> Vec<ParsedLink> {
    let Some(spec) = config.lookup(node_type) else {
        return Vec::new();
    };
    let Some(mapping) = frontmatter.as_mapping() else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for (field, target_type) in &spec.link_fields {
        let Some(target_spec) = config.lookup(target_type) else {
            continue;
        };
        let Some(value) = mapping.get(Value::String(field.clone())) else {
            continue;
        };
        for slug in yaml_link_values(value) {
            if let Some(target) = frontmatter_slug_to_path(&slug, target_spec.directory.as_str()) {
                out.push(ParsedLink {
                    target,
                    kind: EdgeKind::Frontmatter(field.clone()),
                    form: LinkForm::Path,
                });
            }
        }
    }
    out
}

fn yaml_link_values(value: &Value) -> Vec<String> {
    if let Some(single) = value.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        return vec![single.to_string()];
    }
    value
        .as_sequence()
        .map(|seq| {
            seq.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn frontmatter_slug_to_path(slug: &str, directory: &str) -> Option<String> {
    let slug = slug.trim().trim_start_matches('/');
    let directory = directory.trim_matches('/');
    if slug.is_empty() || directory.is_empty() {
        return None;
    }
    let path = if slug == directory || slug.starts_with(&format!("{directory}/")) {
        slug.to_string()
    } else {
        format!("{directory}/{slug}")
    };
    if path.ends_with(".md") {
        Some(path)
    } else {
        Some(format!("{path}.md"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn include_rules() {
        assert!(is_included_md("concepts/Foo.md"));
        assert!(!is_included_md("README.md"));
        assert!(!is_included_md("AGENTS.md"));
        assert!(!is_included_md("templates/X.md"));
        assert!(!is_included_md(".hidden/X.md"));
        assert!(!is_included_md("concepts/Foo.txt"));
    }

    #[test]
    fn parse_minimal_concept() {
        let p = parse_file(
            "---\ntype: concept\ntopic: alpha-beta\n---\nbody",
            "concepts/AB.md",
            "sha1",
            &BrainConfig::default(),
        )
        .unwrap();
        assert_eq!(p.title, "Alpha Beta");
        assert_eq!(p.node_type, "concept".to_string());
    }

    fn nested_key_config() -> BrainConfig {
        BrainConfig {
            type_key: "metadata.type".to_string(),
            ..BrainConfig::default()
        }
    }

    #[test]
    fn parse_reads_type_from_configured_nested_key() {
        let raw = "---
name: release-checklist
metadata:
  type: concept
---
body";
        let p = parse_file(raw, "concepts/rc.md", "sha1", &nested_key_config()).unwrap();
        assert_eq!(p.node_type, "concept");
        // The same note is not a node without the key configured.
        assert!(parse_file(raw, "concepts/rc.md", "sha1", &BrainConfig::default()).is_none());
    }

    #[test]
    fn parse_has_no_top_level_fallback_when_key_is_configured() {
        let raw = "---
type: concept
metadata:
  owner: me
---
body";
        assert!(parse_file(raw, "concepts/rc.md", "sha1", &nested_key_config()).is_none());
        let wrong_parent = "---
type: concept
metadata: text
---
body";
        assert!(parse_file(wrong_parent, "concepts/rc.md", "sha1", &nested_key_config()).is_none());
    }

    #[test]
    fn parse_nested_type_value_is_trimmed_and_must_be_non_empty() {
        let padded = "---
metadata:
  type: '  concept '
---
body";
        let p = parse_file(padded, "concepts/a.md", "s", &nested_key_config()).unwrap();
        assert_eq!(p.node_type, "concept");
        let empty = "---
metadata:
  type: ''
---
body";
        assert!(parse_file(empty, "concepts/a.md", "s", &nested_key_config()).is_none());
    }

    #[test]
    fn build_graph_makes_nodes_from_nested_type_key() {
        let files = vec![crate::RawFile {
            path: "concepts/rc.md".to_string(),
            sha: "sha1".to_string(),
            content: "---
name: rc
metadata:
  type: concept
---
# Release checklist
body"
                .to_string(),
        }];
        let (nodes, _) = crate::build_graph(&files, &nested_key_config());
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].node_type, "concept");
        let (none, _) = crate::build_graph(&files, &BrainConfig::default());
        assert!(none.is_empty());
    }

    #[test]
    fn parse_prefers_configured_title_key_over_heading() {
        let mut config = BrainConfig::default();
        let concept = config
            .node_types
            .iter_mut()
            .find(|spec| spec.name == "concept")
            .unwrap();
        concept.title_key = Some("name".to_string());

        let p = parse_file(
            "---\ntype: concept\nname: Clean Label\n---\n# Concept: Noisy Heading\nbody",
            "concepts/clean.md",
            "sha1",
            &config,
        )
        .unwrap();

        assert_eq!(p.title, "Clean Label");
    }

    #[test]
    fn parse_extracts_block_sequence_tags() {
        let raw = "---\ntype: task\ntopic: Knowledge Base Development\ntags:\n- knowledge\n- gitnodes\n- rustlang\n---\nbody";
        let p = parse_file(
            raw,
            "tasks/BrainUI-Development-.md",
            "sha",
            &BrainConfig::default(),
        )
        .unwrap();
        assert_eq!(p.tags, vec!["knowledge", "gitnodes", "rustlang"]);
    }

    #[test]
    fn parse_extracts_inline_sequence_tags() {
        let raw = "---\ntype: runbook\ntags: [\"knowledge\", \"gitnodes\", workflow]\n---\nbody";
        let p = parse_file(raw, "runbooks/usage.md", "sha", &BrainConfig::default()).unwrap();
        assert_eq!(p.tags, vec!["knowledge", "gitnodes", "workflow"]);
    }

    #[test]
    fn parse_extracts_md_links_excluding_external() {
        let raw = "---\ntype: concept\ntopic: X\n---\nsee [A](../a.md) and [ext](https://e.com)\n";
        let p = parse_file(raw, "concepts/X.md", "s", &BrainConfig::default()).unwrap();
        assert_eq!(p.links[0].target, "../a.md");
        assert_eq!(p.links[0].kind, EdgeKind::Body);
    }

    #[test]
    fn parse_rejects_missing_frontmatter() {
        assert!(parse_file("# just a heading", "x.md", "s", &BrainConfig::default()).is_none());
    }

    #[test]
    fn parse_preserves_unknown_type() {
        let raw = "---\ntype: unknown\n---\n";
        let parsed = parse_file(raw, "x.md", "s", &BrainConfig::default())
            .expect("unknown types now round-trip");
        assert_eq!(parsed.node_type, "unknown");
    }

    #[test]
    fn summary_prefers_summary_section() {
        let raw = "---\ntype: concept\ntopic: X\n---\n# Head\n\n## Summary\nHello world.\n\n## Other\nignore\n";
        let p = parse_file(raw, "x.md", "s", &BrainConfig::default()).unwrap();
        assert_eq!(p.summary, "Hello world.");
    }

    #[test]
    fn summary_fallback_skips_leading_markdown_images() {
        let raw = "---\ntype: pokemon\nname: Geodude\n---\n# Pokémon: Geodude\n\n![Geodude](../assets/geodude.png)\n\n## Note del Pokédex\nRoccia robusta e facile da riconoscere.\n";
        let p = parse_file(raw, "pokemon/geodude.md", "s", &BrainConfig::default()).unwrap();

        assert_eq!(p.summary, "Roccia robusta e facile da riconoscere.");
    }

    #[test]
    fn summary_fallback_skips_leading_mermaid_blocks() {
        let raw = "---\ntype: trainer\nname: Misty\n---\n# Allenatore: Misty\n\n![Misty](../assets/misty.png)\n\n```mermaid\nflowchart LR\n    Misty --> Starmie\n```\n\n## Profilo dell'Allenatore\nMisty è la Capopalestra ufficiale di Celestopoli.\n";
        let p = parse_file(raw, "allenatori/misty.md", "s", &BrainConfig::default()).unwrap();

        assert_eq!(
            p.summary,
            "Misty è la Capopalestra ufficiale di Celestopoli."
        );
    }

    #[test]
    fn strip_md_removes_inline_images_from_summary_text() {
        assert_eq!(
            strip_md("Intro ![cover](../assets/cover.png) with [link](x.md)."),
            "Intro  with link."
        );
    }

    #[test]
    fn parse_extracts_configured_frontmatter_links() {
        let mut config = BrainConfig::default();
        let concept = config
            .node_types
            .iter_mut()
            .find(|spec| spec.name == "concept")
            .unwrap();
        concept
            .link_fields
            .insert("trainer".to_string(), "meeting".to_string());

        let raw = "---\ntype: concept\ntopic: X\ntrainer: ash-ketchum\n---\n";
        let p = parse_file(raw, "concepts/X.md", "s", &config).unwrap();

        assert_eq!(p.links.len(), 1);
        assert_eq!(p.links[0].target, "meetings/ash-ketchum.md");
        assert_eq!(
            p.links[0].kind,
            EdgeKind::Frontmatter("trainer".to_string())
        );
    }

    #[test]
    fn frontmatter_nested_slug_stays_under_target_directory() {
        assert_eq!(
            frontmatter_slug_to_path("kanto/ash.md", "trainers").as_deref(),
            Some("trainers/kanto/ash.md")
        );
        assert_eq!(
            frontmatter_slug_to_path("/kanto/ash", "trainers").as_deref(),
            Some("trainers/kanto/ash.md")
        );
    }

    #[test]
    fn frontmatter_repo_path_is_not_prefixed_twice() {
        assert_eq!(
            frontmatter_slug_to_path("concepts/knowledge-graph.md", "concepts").as_deref(),
            Some("concepts/knowledge-graph.md")
        );
        assert_eq!(
            frontmatter_slug_to_path("/concepts/knowledge-graph", "concepts").as_deref(),
            Some("concepts/knowledge-graph.md")
        );
    }
}
