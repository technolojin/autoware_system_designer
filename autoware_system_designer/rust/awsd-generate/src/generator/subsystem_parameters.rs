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

//! Parameters of subsystem nodes: build-time values as parameter files, package paths as find-pkg-share.
//!
//! A node's parameters keep the launch order of the tiered launcher (default, override, mode; per tier values
//! expanded from files, files loaded at launch time, direct values). Consecutive build-time values share one
//! parameter file; values carrying a substitution stay inline, and files loaded at launch time stay in place, so
//! the last-wins outcome equals the tiered launcher.

use std::collections::{BTreeSet, HashSet};

use indexmap::IndexMap;

use awsd_base::common::parameter_types::{to_launch_param_attr, typed_parameter_value};
use awsd_base::yaml::{self, DumpOptions, Flavor};
use awsd_base::{ospath, vmap, Map, Result, Value};
use awsd_export::common::files;
use awsd_model::model::fields::{item, PyError};

/// Tier order of the launcher: (types of values from files, type of launch-time files, types of direct values).
const TIERS: [(&[&str], &str, &[&str]); 3] = [
    (&["global", "default_file"], "default_file", &["default"]),
    (&["override_file"], "override_file", &["override"]),
    (&["mode_file"], "mode_file", &["mode"]),
];
const PARAM_FILE_SUFFIX: &str = ".param.yaml";

/// Rewrites absolute paths under a package's share or source directory to find-pkg-share.
///
/// A source directory stands for the share directory of its package, so files under it are expected to be
/// installed at the same relative path.
#[derive(Clone, Debug, Default)]
pub struct PackagePaths {
    /// Package of each directory, as written and with its links resolved.
    packages: IndexMap<String, String>,
    /// First bytes of the directories: where a directory can start in a text.
    starts: HashSet<u8>,
}

impl PackagePaths {
    /// `package_dirs` holds (directory, package) pairs; the first package of a directory keeps it.
    pub fn new<D: AsRef<str>, P: AsRef<str>>(package_dirs: &[(D, P)]) -> PackagePaths {
        let mut packages: IndexMap<String, String> = IndexMap::new();
        for (directory, package) in package_dirs {
            let directory = directory.as_ref();
            if directory.is_empty() {
                continue;
            }
            for variant in [ospath::normpath(directory), ospath::realpath(directory)] {
                packages.entry(variant).or_insert_with(|| package.as_ref().to_string());
            }
        }
        let starts = packages
            .keys()
            .filter_map(|directory| directory.bytes().next())
            .collect();
        PackagePaths { packages, starts }
    }

    /// A text with every package directory that ends at a `/` or at the end of the text rewritten; the longest
    /// directory at a place wins.
    fn portable_text(&self, text: &str) -> String {
        let bytes = text.as_bytes();
        // A directory may also end before a line feed that ends the text.
        let ends_text = |end: usize| end == bytes.len() || (end + 1 == bytes.len() && bytes[end] == b'\n');
        let boundaries: Vec<usize> = (0..=bytes.len())
            .filter(|&end| ends_text(end) || bytes.get(end) == Some(&b'/'))
            .collect();
        let mut out = String::with_capacity(text.len());
        let mut copied = 0;
        let mut at = 0;
        while at < bytes.len() {
            let found = if self.starts.contains(&bytes[at]) && text.is_char_boundary(at) {
                boundaries
                    .iter()
                    .rev()
                    .take_while(|&&end| end > at)
                    .find_map(|&end| self.packages.get(&text[at..end]).map(|package| (end, package)))
            } else {
                None
            };
            match found {
                Some((end, package)) => {
                    out.push_str(&text[copied..at]);
                    out.push_str(&format!("$(find-pkg-share {package})"));
                    copied = end;
                    at = end;
                }
                None => at += 1,
            }
        }
        out.push_str(&text[copied..]);
        out
    }

    /// The value with the package directories in its strings rewritten; keys of mappings stay as they are.
    pub fn portable(&self, value: &Value) -> Value {
        if self.packages.is_empty() {
            return value.clone();
        }
        match value {
            Value::Str(text) => Value::Str(self.portable_text(text)),
            Value::List(items) => Value::List(items.iter().map(|item| self.portable(item)).collect()),
            Value::Map(map) => Value::Map(
                map.iter()
                    .map(|(key, item)| (key.clone(), self.portable(item)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
}

/// Value as the launch frontend reads its `value` attribute.
fn typed(value: &Value, data_type: Option<&str>) -> Value {
    let value = typed_parameter_value(value, data_type);
    if data_type == Some("string") || !value.is_str() {
        return value;
    }
    match yaml::load(&to_launch_param_attr(&value, None), Flavor::Safe) {
        Ok(read) => read,
        Err(_) => value,
    }
}

/// Dotted names as nested maps; a name that is also a prefix of another stays flat.
fn nested(values: &Map) -> Map {
    let names: Vec<String> = values.keys().map(Value::py_str).collect();
    let prefixes: BTreeSet<&str> = names
        .iter()
        .filter_map(|name| name.rsplit_once('.').map(|(prefix, _)| prefix))
        .collect();
    let mut tree = Map::new();
    for ((key, value), name) in values.iter().zip(&names) {
        let parts: Vec<&str> = name.split('.').collect();
        let shadowed = (1..parts.len()).any(|count| values.contains_key(&parts[..count].join(".")));
        if prefixes.contains(name.as_str()) || shadowed {
            tree.insert(key.clone(), value.clone());
            continue;
        }
        let mut node = &mut tree;
        for part in &parts[..parts.len() - 1] {
            let child = node.entry_or_insert(*part, Map::new());
            node = match child {
                Value::Map(map) => map,
                // A name the checks above let through never runs into a value.
                _ => return tree,
            };
        }
        node.insert(parts[parts.len() - 1], value.clone());
    }
    tree
}

fn is_type(record: &Value, types: &[&str]) -> bool {
    record
        .get_str("parameter_type")
        .is_some_and(|name| types.contains(&name))
}

/// Parameter values and launch-time files in launcher order.
fn ordered_items(node: &Value) -> Vec<Value> {
    let mut items = Vec::new();
    let values = node.get("param_values").map_or(&[][..], Value::items);
    let files = node.get("launch_time_param_files").map_or(&[][..], Value::items);
    for (value_types, file_type, direct_types) in TIERS {
        items.extend(values.iter().filter(|p| is_type(p, value_types)).cloned());
        for file in files.iter().filter(|f| is_type(f, &[file_type])) {
            let mut file = file.as_map().cloned().unwrap_or_default();
            file.insert("is_file", true);
            items.push(Value::Map(file));
        }
        items.extend(values.iter().filter(|p| is_type(p, direct_types)).cloned());
    }
    items
}

/// Launcher entries of a node in order: `{"values": {...}}` for one parameter file of build-time values,
/// `{"name", "value", "type"}` for an inline value, `{"path", "allow_substs"}` for a launch-time file.
pub fn plan_node_parameters(node: &Value) -> Result<Vec<Value>> {
    let truthy = |record: &Value, key: &str| record.get(key).is_some_and(Value::truthy);
    let mut entries: Vec<Value> = Vec::new();
    // Index of the entry holding the open parameter file.
    let mut chunk: Option<usize> = None;
    let mut inline_after_chunk: indexmap::IndexSet<Value> = indexmap::IndexSet::new();
    for entry in ordered_items(node) {
        if truthy(&entry, "is_file") {
            entries.push(
                vmap! {"path" => item(&entry, "path")?.clone(), "allow_substs" => truthy(&entry, "allow_substs")},
            );
            chunk = None;
            continue;
        }
        let value = item(&entry, "value")?;
        let name = item(&entry, "name")?;
        let data_type = entry.get("type").cloned().unwrap_or(Value::Null);
        if value.py_str().contains("$(") && entry.get("allow_substs").map_or(true, Value::truthy) {
            entries.push(vmap! {"name" => name.clone(), "value" => value.clone(), "type" => data_type});
            inline_after_chunk.insert(name.clone());
            continue;
        }
        // An inline value placed after the open file would override a later value of its name.
        let open = match chunk {
            Some(open) if !inline_after_chunk.contains(name) => open,
            _ => {
                inline_after_chunk.clear();
                entries.push(vmap! {"values" => Map::new()});
                entries.len() - 1
            }
        };
        chunk = Some(open);
        if let Some(Value::Map(values)) = entries[open].as_map_mut().and_then(|e| e.get_mut("values")) {
            values.insert(name.clone(), typed(value, data_type.as_str()));
        }
    }
    Ok(entries)
}

/// Set each node's `param_entries` to launcher entries referring to the files written here.
///
/// Files land at `<param_dir>/<node path>[.<n>].param.yaml` and are referenced through
/// `$(find-pkg-share <package>)/<param_dir_in_package>`.
pub fn write_parameter_files(
    nodes: &mut [Value],
    param_dir: &str,
    package: &str,
    param_dir_in_package: &str,
) -> Result<()> {
    for node in nodes {
        if matches!(
            node.get_str("launch_state"),
            Some("ros2_launch_file" | "node_container")
        ) {
            continue;
        }
        let entries = plan_node_parameters(node)?;
        let file_count = entries.iter().filter(|entry| entry.get("values").is_some()).count();
        let mut index = 0;
        let mut rendered = Vec::new();
        for entry in entries {
            let Some(Value::Map(values)) = entry.get("values") else {
                rendered.push(entry);
                continue;
            };
            index += 1;
            let suffix = if file_count > 1 {
                format!(".{index}")
            } else {
                String::new()
            };
            let node_path = match item(node, "node_path")? {
                Value::Str(path) => path.trim_matches('/'),
                other => return Err(PyError::attribute(other, "strip").into()),
            };
            let relative = format!("{node_path}{suffix}{PARAM_FILE_SUFFIX}");
            let path = ospath::join2(param_dir, &relative);
            files::make_parent_dirs(&path)?;
            let document = vmap! {"/**" => vmap!{"ros__parameters" => nested(values)}};
            let options = DumpOptions {
                sort_keys: false,
                ..DumpOptions::default()
            };
            files::write_text(&path, &yaml::dump(&document, &options))?;
            rendered.push(vmap! {
                "path" => format!("$(find-pkg-share {package})/{param_dir_in_package}/{relative}"),
                "allow_substs" => false,
            });
        }
        if let Value::Map(node) = node {
            node.insert("param_entries", rendered);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use awsd_base::vlist;

    #[test]
    fn package_directories_become_find_pkg_share() {
        let paths = PackagePaths::new(&[
            ("/nonexistent-ws/install/pkg/share/pkg", "pkg"),
            ("/nonexistent-ws/install/pkg/share/pkg_extra", "pkg_extra"),
            ("/nonexistent-ws/src/pkg/", "pkg"),
            ("", "none"),
        ]);
        let text = |text: &str| paths.portable(&Value::from(text)).py_str();
        assert_eq!(
            text("/nonexistent-ws/install/pkg/share/pkg/config/a.yaml"),
            "$(find-pkg-share pkg)/config/a.yaml"
        );
        assert_eq!(text("/nonexistent-ws/install/pkg/share/pkg"), "$(find-pkg-share pkg)");
        assert_eq!(
            text("/nonexistent-ws/install/pkg/share/pkg\n"),
            "$(find-pkg-share pkg)\n"
        );
        assert_eq!(
            text("/nonexistent-ws/install/pkg/share/pkg_extra/x"),
            "$(find-pkg-share pkg_extra)/x"
        );
        assert_eq!(
            text("/nonexistent-ws/install/pkg/share/pkg_other/x"),
            "/nonexistent-ws/install/pkg/share/pkg_other/x"
        );
        assert_eq!(
            text("a /nonexistent-ws/src/pkg/x b /nonexistent-ws/src/pkg"),
            "a $(find-pkg-share pkg)/x b $(find-pkg-share pkg)"
        );
        let nested = vmap! {"/nonexistent-ws/src/pkg" => vlist!["/nonexistent-ws/src/pkg/a", 1i64]};
        assert_eq!(
            paths.portable(&nested).py_repr(),
            "{'/nonexistent-ws/src/pkg': ['$(find-pkg-share pkg)/a', 1]}"
        );
        assert_eq!(PackagePaths::default().portable(&nested), nested);
    }

    #[test]
    fn dotted_names_nest_unless_a_name_is_a_prefix_of_another() {
        let values =
            vmap! {"a.b.c" => 1i64, "a.b.d" => 2i64, "x" => 3i64, "x.y" => 4i64, "p.q" => 5i64, "p.q.r" => 6i64};
        let tree = nested(values.as_map().unwrap());
        assert_eq!(
            Value::Map(tree).py_repr(),
            "{'a': {'b': {'c': 1, 'd': 2}}, 'x': 3, 'x.y': 4, 'p.q': 5, 'p.q.r': 6}"
        );
    }

    #[test]
    fn values_share_files_until_an_inline_value_of_their_name() {
        let node = vmap! {
            "param_values" => vlist![
                vmap!{"name" => "a", "value" => 1i64, "type" => "int", "parameter_type" => "default"},
                vmap!{"name" => "b", "value" => "$(var x)", "type" => "string", "parameter_type" => "default"},
                vmap!{"name" => "b", "value" => "plain", "type" => "string", "parameter_type" => "override"},
                vmap!{"name" => "c", "value" => "0.5", "parameter_type" => "override"},
                vmap!{"name" => "g", "value" => "true", "parameter_type" => "global"},
            ],
            "launch_time_param_files" => vlist![
                vmap!{"path" => "/f.yaml", "allow_substs" => true, "parameter_type" => "override_file"},
            ],
        };
        let entries = plan_node_parameters(&node).unwrap();
        assert_eq!(
            Value::List(entries).py_repr(),
            "[{'values': {'g': True, 'a': 1}}, {'name': 'b', 'value': '$(var x)', 'type': 'string'}, \
             {'path': '/f.yaml', 'allow_substs': True}, {'values': {'b': 'plain', 'c': 0.5}}]"
        );
    }
}
