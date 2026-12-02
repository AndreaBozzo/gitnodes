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

use serde_yaml::{Mapping, Value};
use std::collections::BTreeMap;
use thiserror::Error;

/// Split a raw markdown file with optional YAML frontmatter into (front, body).
/// Returns `("", raw)` if no frontmatter is present.
pub fn split_frontmatter(raw: &str) -> (&str, &str) {
    let Some(rest) = raw
        .strip_prefix("---\n")
        .or_else(|| raw.strip_prefix("---\r\n"))
    else {
        return ("", raw);
    };
    let Some(end) = rest.find("\n---") else {
        return ("", raw);
    };
    let front = &rest[..end];
    let after = &rest[end..];
    let body = after
        .strip_prefix("\n---\n")
        .or_else(|| after.strip_prefix("\n---\r\n"))
        .unwrap_or("");
    (front, body)
}

/// Frontmatter key that holds the node type unless `type_key` says otherwise.
pub const DEFAULT_TYPE_KEY: &str = "type";

/// A dotted frontmatter path cannot be written because one of its parents
/// already holds a value that is not a mapping.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("frontmatter key `{key}` is not a mapping, so `{path}` cannot be set under it")]
pub struct ParentNotMapping {
    /// The dotted prefix whose value is not a mapping.
    pub key: String,
    /// The full dotted path that was being set.
    pub path: String,
}

/// Read the value at a dotted path (`metadata.type`) from a frontmatter
/// mapping. A path without a dot is a plain top-level lookup.
pub fn get_path_in_mapping<'a>(map: &'a Mapping, path: &str) -> Option<&'a Value> {
    let mut segments = path.split('.');
    descend(map.get(segments.next()?)?, segments)
}

/// Same as [`get_path_in_mapping`] for the `BTreeMap` the editor keeps.
pub fn get_path_in_map<'a>(map: &'a BTreeMap<String, Value>, path: &str) -> Option<&'a Value> {
    let mut segments = path.split('.');
    descend(map.get(segments.next()?)?, segments)
}

fn descend<'a>(mut current: &'a Value, segments: std::str::Split<'_, char>) -> Option<&'a Value> {
    for segment in segments {
        current = current.as_mapping()?.get(segment)?;
    }
    Some(current)
}

/// Set the value at a dotted path, keeping sibling keys under every parent.
/// Missing parents (and parents that are `null`) become mappings. A parent that
/// holds a string, number, sequence or bool is an error and nothing changes.
/// The final key is overwritten, like a plain `insert`.
pub fn set_path_in_map(
    map: &mut BTreeMap<String, Value>,
    path: &str,
    value: Value,
) -> Result<(), ParentNotMapping> {
    let Some((first, rest)) = path.split_once('.') else {
        map.insert(path.to_string(), value);
        return Ok(());
    };
    let segments: Vec<&str> = rest.split('.').collect();
    let slot = map.entry(first.to_string()).or_insert(Value::Null);
    set_in_value(slot, &segments, first.to_string(), path, value)
}

fn set_in_value(
    slot: &mut Value,
    segments: &[&str],
    prefix: String,
    path: &str,
    value: Value,
) -> Result<(), ParentNotMapping> {
    if slot.is_null() {
        *slot = Value::Mapping(Mapping::new());
    }
    let Some(mapping) = slot.as_mapping_mut() else {
        return Err(ParentNotMapping {
            key: prefix,
            path: path.to_string(),
        });
    };
    let Some((head, rest)) = segments.split_first() else {
        return Ok(());
    };
    if rest.is_empty() {
        mapping.insert(Value::String((*head).to_string()), value);
        return Ok(());
    }
    let child = mapping
        .entry(Value::String((*head).to_string()))
        .or_insert(Value::Null);
    set_in_value(child, rest, format!("{prefix}.{head}"), path, value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn yaml_map(src: &str) -> BTreeMap<String, Value> {
        serde_yaml::from_str(src).unwrap()
    }

    #[test]
    fn get_path_reads_top_level_and_nested() {
        let map = yaml_map(
            "type: a
metadata:
  type: b
  deep:
    k: c
",
        );
        assert_eq!(
            get_path_in_map(&map, "type").and_then(Value::as_str),
            Some("a")
        );
        assert_eq!(
            get_path_in_map(&map, "metadata.type").and_then(Value::as_str),
            Some("b")
        );
        assert_eq!(
            get_path_in_map(&map, "metadata.deep.k").and_then(Value::as_str),
            Some("c")
        );
        assert!(get_path_in_map(&map, "metadata.missing").is_none());
        assert!(get_path_in_map(&map, "type.x").is_none());
        assert!(get_path_in_map(&map, "nope.type").is_none());
        let mapping: Mapping = serde_yaml::from_str(
            "metadata:
  type: b
",
        )
        .unwrap();
        assert_eq!(
            get_path_in_mapping(&mapping, "metadata.type").and_then(Value::as_str),
            Some("b")
        );
    }

    #[test]
    fn set_path_keeps_siblings_and_creates_parents() {
        let mut map = yaml_map(
            "metadata:
  owner: me
other: 1
",
        );
        set_path_in_map(&mut map, "metadata.type", Value::String("adr".into())).unwrap();
        assert_eq!(
            get_path_in_map(&map, "metadata.owner").and_then(Value::as_str),
            Some("me")
        );
        assert_eq!(
            get_path_in_map(&map, "metadata.type").and_then(Value::as_str),
            Some("adr")
        );
        assert!(map.contains_key("other"));
        assert!(!map.contains_key("type"));

        let mut empty = BTreeMap::new();
        set_path_in_map(&mut empty, "a.b.c", Value::String("x".into())).unwrap();
        assert_eq!(
            get_path_in_map(&empty, "a.b.c").and_then(Value::as_str),
            Some("x")
        );

        let mut deep = yaml_map("a:\n  b:\n    x: 1\n  y: 2\n");
        set_path_in_map(&mut deep, "a.b.c", Value::String("new".into())).unwrap();
        assert_eq!(
            get_path_in_map(&deep, "a.b.x").and_then(Value::as_i64),
            Some(1)
        );
        assert_eq!(
            get_path_in_map(&deep, "a.y").and_then(Value::as_i64),
            Some(2)
        );
        assert_eq!(
            get_path_in_map(&deep, "a.b.c").and_then(Value::as_str),
            Some("new")
        );

        let mut flat = BTreeMap::new();
        set_path_in_map(&mut flat, "type", Value::String("x".into())).unwrap();
        assert_eq!(flat.len(), 1);
    }

    #[test]
    fn set_path_turns_null_parent_into_mapping() {
        let mut map = yaml_map(
            "metadata:
",
        );
        set_path_in_map(&mut map, "metadata.type", Value::String("adr".into())).unwrap();
        assert_eq!(
            get_path_in_map(&map, "metadata.type").and_then(Value::as_str),
            Some("adr")
        );
    }

    #[test]
    fn set_path_refuses_a_parent_that_is_not_a_mapping() {
        for src in [
            "metadata: text
",
            "metadata: 3
",
            "metadata: [a]
",
            "metadata: true
",
            "metadata:
  inner: text
",
        ] {
            let mut map = yaml_map(src);
            let before = map.clone();
            let path = if src.contains("inner") {
                "metadata.inner.type"
            } else {
                "metadata.type"
            };
            let err = set_path_in_map(&mut map, path, Value::String("adr".into())).unwrap_err();
            assert_eq!(map, before, "map changed for {src}");
            assert!(err.to_string().contains("not a mapping"), "{err}");
        }
    }

    #[test]
    fn no_frontmatter() {
        let (f, b) = split_frontmatter("# hi\nbody");
        assert_eq!(f, "");
        assert_eq!(b, "# hi\nbody");
    }

    #[test]
    fn basic_frontmatter() {
        let raw = "---\ntype: concept\ntopic: Foo\n---\nbody here";
        let (f, b) = split_frontmatter(raw);
        assert!(f.contains("type: concept"));
        assert_eq!(b, "body here");
    }

    #[test]
    fn crlf_frontmatter() {
        let raw = "---\r\ntype: adr\r\n---\r\nbody";
        let (f, b) = split_frontmatter(raw);
        assert!(f.contains("type: adr"));
        assert_eq!(b, "body");
    }

    #[test]
    fn unterminated_frontmatter_returns_raw() {
        let raw = "---\ntype: concept\nno-close";
        let (f, b) = split_frontmatter(raw);
        assert_eq!(f, "");
        assert_eq!(b, raw);
    }
}
