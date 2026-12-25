// Copyright 2026 TIER IV, inc.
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

//! Canonical path namespace shared by manifest readers, file maps and duplicate ranking.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use regex::Regex;

use crate::error::{Error, Result};
use crate::ospath;
use crate::value::{Map, Value};

/// Manifest recording the workspace package map and the anchor for relative entries.
pub const PACKAGE_MAP_FILENAME: &str = "_package_map.yaml";
pub const WORKSPACE_ROOT_KEY: &str = "workspace_root";
/// Placeholder for the workspace root in exported files; expanded on load.
pub const WORKSPACE_ROOT_TOKEN: &str = "${workspace_root}";
pub const WORKSPACE_ROOT_ENV: &str = "AUTOWARE_SYSTEM_DESIGNER_WORKSPACE_ROOT";

fn path_segment() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    // A design name usable as one component of a generated file path.
    PATTERN.get_or_init(|| Regex::new(r"^[A-Za-z0-9_][A-Za-z0-9_.\-]*$").expect("pattern"))
}

/// `value` as a single path component; separators, dot entries and control characters are rejected.
pub fn validate_path_segment<'a>(value: &'a str, what: &str) -> Result<&'a str> {
    // Python's `$` also matches before a trailing newline; `fullmatch` does not, and neither does this.
    if !path_segment().is_match(value) || value.ends_with('\n') {
        return Err(Error::validation(format!(
            "{what} is not usable as a path segment: {}",
            crate::pyfmt::str_repr(value)
        )));
    }
    Ok(value)
}

/// The same check for a value that may be no string.
pub fn validate_path_segment_value<'a>(value: &'a Value, what: &str) -> Result<&'a str> {
    match value {
        Value::Str(text) => validate_path_segment(text, what),
        other => Err(Error::validation(format!(
            "{what} is not usable as a path segment: {}",
            other.py_repr()
        ))),
    }
}

/// Path under `root` joined from validated segments, so generated files stay inside the export tree.
pub fn export_path(root: &str, segments: &[&str]) -> Result<String> {
    for segment in segments {
        validate_path_segment(segment, "name")?;
    }
    Ok(ospath::join(root, segments))
}

/// Absolute path with symlinks resolved; the single key namespace for file lookups and ranking.
pub fn canonical_path(path: &str) -> String {
    static CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(found) = cache.get(path) {
        return found.clone();
    }
    let resolved = ospath::realpath(path);
    cache.insert(path.to_string(), resolved.clone());
    resolved
}

/// Canonical absolute path of a manifest entry; relative entries are joined to the anchor.
pub fn resolve_manifest_path(path: &str, anchor: &str) -> String {
    if ospath::is_abs(path) {
        canonical_path(path)
    } else {
        canonical_path(&ospath::join2(anchor, path))
    }
}

/// Name of the package a `package.xml` declares; None when it has no name element or cannot be read.
pub fn package_xml_name(package_xml: &Path) -> Option<String> {
    let text = std::fs::read_to_string(package_xml).ok()?;
    let document = roxmltree::Document::parse(&text).ok()?;
    let name = document.root_element().children().find(|n| n.has_tag_name("name"))?;
    name.text().map(str::to_string)
}

/// Name and directory of the nearest `package.xml` above `path`; None without one.
pub fn owning_package(path: &str) -> Option<(Option<String>, String)> {
    let resolved = ospath::realpath(path);
    let mut directory = ospath::dirname(&resolved).to_string();
    loop {
        let package_xml = ospath::join2(&directory, "package.xml");
        if ospath::is_file(&package_xml) {
            // An element without text is no name; one of white space only is the empty name.
            let name = package_xml_name(Path::new(&package_xml))
                .filter(|name| !name.is_empty())
                .map(|name| crate::pyfmt::strip(&name).to_string());
            return Some((name, directory));
        }
        if directory == "/" || directory.is_empty() {
            return None;
        }
        directory = ospath::dirname(&directory).to_string();
    }
}

/// True when `path` resolves inside `root`, both in canonical form.
pub fn is_within(path: &str, root: &str) -> bool {
    let root = canonical_path(root);
    let root = root.trim_end_matches('/');
    let path = canonical_path(path);
    let path = path.trim_end_matches('/');
    path == root || path.starts_with(&format!("{root}/"))
}

/// Copy of a payload with `convert` applied to every string, mapping keys included.
fn map_strings(value: &Value, convert: &dyn Fn(&str) -> String) -> Value {
    match value {
        Value::Str(text) => Value::Str(convert(text)),
        Value::Map(map) => Value::Map(
            map.iter()
                .map(|(k, v)| (map_strings(k, convert), map_strings(v, convert)))
                .collect::<Map>(),
        ),
        Value::List(items) => Value::List(items.iter().map(|item| map_strings(item, convert)).collect()),
        other => other.clone(),
    }
}

/// Prefix spellings of the root; the symlink-resolved form covers canonical paths.
fn root_variants(workspace_root: &str) -> Vec<String> {
    let root = workspace_root.trim_end_matches('/').to_string();
    let mut variants = Vec::new();
    for variant in [root.clone(), canonical_path(&root)] {
        if !variant.is_empty() && variant != "/" && !variants.contains(&variant) {
            variants.push(variant);
        }
    }
    variants
}

/// Payload with every workspace-root prefix replaced by the export token.
pub fn contract_workspace_paths(value: &Value, workspace_root: Option<&str>) -> Value {
    let Some(workspace_root) = workspace_root.filter(|root| !root.is_empty()) else {
        return value.clone();
    };
    let roots = root_variants(workspace_root);
    map_strings(value, &|text: &str| {
        let mut text = text.to_string();
        for root in &roots {
            text = text.replace(&format!("{root}/"), &format!("{WORKSPACE_ROOT_TOKEN}/"));
            if &text == root {
                text = WORKSPACE_ROOT_TOKEN.to_string();
            }
        }
        text
    })
}

/// Payload with every export token replaced by the workspace root.
pub fn expand_workspace_paths(value: &Value, workspace_root: Option<&str>) -> Value {
    let Some(workspace_root) = workspace_root.filter(|root| !root.is_empty()) else {
        return value.clone();
    };
    let root = workspace_root.trim_end_matches('/').to_string();
    map_strings(value, &|text: &str| {
        let text = text.replace(&format!("{WORKSPACE_ROOT_TOKEN}/"), &format!("{root}/"));
        if text == WORKSPACE_ROOT_TOKEN {
            root.clone()
        } else {
            text
        }
    })
}

/// True when any string in the payload still carries the export token.
pub fn has_workspace_token(value: &Value) -> bool {
    match value {
        Value::Str(text) => text.contains(WORKSPACE_ROOT_TOKEN),
        Value::Map(map) => map
            .iter()
            .any(|(k, v)| has_workspace_token(k) || has_workspace_token(v)),
        Value::List(items) => items.iter().any(has_workspace_token),
        _ => false,
    }
}

/// Workspace root implied by where a tokenized directory actually resides.
///
/// The token-relative tail of `tokenized_dir` is matched against the end of `actual_dir`; the environment
/// override wins. None when the directory was exported without a token or the tail does not match.
pub fn derive_workspace_root(actual_dir: &str, tokenized_dir: &str) -> Option<String> {
    if let Ok(env_root) = std::env::var(WORKSPACE_ROOT_ENV) {
        if !env_root.is_empty() {
            return Some(canonical_path(&env_root));
        }
    }
    let rest = tokenized_dir.strip_prefix(WORKSPACE_ROOT_TOKEN)?;
    let tail: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
    let canonical = canonical_path(actual_dir);
    let actual: Vec<&str> = canonical.trim_end_matches('/').split('/').collect();
    let or_root = |joined: String| if joined.is_empty() { "/".to_string() } else { joined };
    if tail.is_empty() {
        return Some(or_root(actual.join("/")));
    }
    if actual.len() < tail.len() || actual[actual.len() - tail.len()..] != tail[..] {
        return None;
    }
    Some(or_root(actual[..actual.len() - tail.len()].join("/")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vmap;

    #[test]
    fn path_segments_are_validated() {
        assert!(validate_path_segment("Runtime", "mode").is_ok());
        assert!(validate_path_segment("a.b-c_1", "name").is_ok());
        for bad in ["", ".", "..", "a/b", ".hidden", "a\n", "-x"] {
            assert!(validate_path_segment(bad, "name").is_err(), "{bad:?}");
        }
        let error = validate_path_segment("a/b", "system name").unwrap_err();
        assert_eq!(error.message, "system name is not usable as a path segment: 'a/b'");
        assert_eq!(export_path("/out", &["a", "b"]).unwrap(), "/out/a/b");
    }

    #[test]
    fn workspace_paths_contract_and_expand() {
        let payload = vmap! {"/nonexistent-ws/src/a" => "/nonexistent-ws", "other" => "/elsewhere/x"};
        let contracted = contract_workspace_paths(&payload, Some("/nonexistent-ws/"));
        assert_eq!(
            contracted.py_repr(),
            "{'${workspace_root}/src/a': '${workspace_root}', 'other': '/elsewhere/x'}"
        );
        assert!(has_workspace_token(&contracted));
        assert_eq!(expand_workspace_paths(&contracted, Some("/nonexistent-ws")), payload);
        assert_eq!(
            derive_workspace_root("/nonexistent-ws/install/pkg", "${workspace_root}/install/pkg"),
            Some("/nonexistent-ws".to_string())
        );
        assert_eq!(
            derive_workspace_root("/nonexistent-ws/install/pkg", "/abs/install/pkg"),
            None
        );
    }
}
