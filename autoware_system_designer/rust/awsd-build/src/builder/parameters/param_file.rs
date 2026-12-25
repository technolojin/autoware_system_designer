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

//! Reading of ROS 2 parameter files: node sections, flattened names and the file on disk.

use std::path::Path;

use awsd_base::{Map, Value};
use awsd_model::registry::config_registry::ConfigRegistry;

/// Node section of a parameter file that applies to every node.
pub const WILDCARD_NODE: &str = "/**";
/// Key of a node section holding its parameters.
pub const ROS_PARAMETERS: &str = "ros__parameters";

/// Nested parameter mapping as one level of names joined by `separator`, each under `parent_key` when it is
/// not empty.
pub fn flatten_parameters(params: &Map, parent_key: &str, separator: &str) -> Map {
    let mut items = Map::new();
    flatten_into(&mut items, params, &Value::Str(parent_key.to_string()), separator);
    items
}

/// Adds the flattened names of `params`; a parent key that Python holds false, such as a key 0, names nothing.
fn flatten_into(items: &mut Map, params: &Map, parent_key: &Value, separator: &str) {
    for (key, value) in params.iter() {
        let name = if parent_key.truthy() {
            Value::Str(format!("{parent_key}{separator}{key}"))
        } else {
            key.clone()
        };
        match value {
            Value::Map(nested) => flatten_into(items, nested, &name, separator),
            other => {
                items.insert(name, other.clone());
            }
        }
    }
}

/// Parameters of the section applying to every node; None when the file has none.
pub fn wildcard_parameters(data: &Value) -> Option<&Map> {
    data.as_map()?
        .get(WILDCARD_NODE)?
        .as_map()?
        .get(ROS_PARAMETERS)?
        .as_map()
}

/// Parameters of every node section of a parameter file.
pub fn node_parameter_sections(data: &Value) -> Vec<&Map> {
    let Some(sections) = data.as_map() else {
        return Vec::new();
    };
    sections
        .values()
        .filter_map(|section| section.as_map()?.get(ROS_PARAMETERS)?.as_map())
        .collect()
}

/// The file at `path`, or its counterpart in the package source while the install is not populated.
pub fn existing_parameter_file(path: &str, config_registry: Option<&ConfigRegistry>) -> Option<String> {
    if Path::new(path).exists() {
        return Some(path.to_string());
    }
    let counterpart = config_registry?.source_counterpart(path)?;
    if !counterpart.is_empty() && Path::new(&counterpart).exists() {
        return Some(counterpart);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use awsd_base::yaml::{load, Flavor};

    fn document(text: &str) -> Value {
        load(text, Flavor::Safe).expect("document")
    }

    #[test]
    fn nested_parameters_are_flattened_under_their_parents() {
        let data = document("a:\n  b: 1\n  c:\n    d: [1, 2]\ne: x\n0:\n  f: 2\n");
        let flat = flatten_parameters(data.as_map().expect("map"), "", ".");
        assert_eq!(
            Value::Map(flat).py_repr(),
            "{'a.b': 1, 'a.c.d': [1, 2], 'e': 'x', 'f': 2}"
        );
        let flat = flatten_parameters(data.as_map().expect("map"), "p", "/");
        assert_eq!(
            Value::Map(flat).py_repr(),
            "{'p/a/b': 1, 'p/a/c/d': [1, 2], 'p/e': 'x', 'p/0/f': 2}"
        );
    }

    #[test]
    fn node_sections_are_those_holding_ros_parameters() {
        let data = document("/**:\n  ros__parameters:\n    a: 1\nnode:\n  ros__parameters:\n    b: 2\nother: 3\n");
        assert_eq!(wildcard_parameters(&data).map(Map::len), Some(1));
        assert_eq!(node_parameter_sections(&data).len(), 2);
        assert!(wildcard_parameters(&document("node:\n  ros__parameters: {a: 1}\n")).is_none());
        assert!(wildcard_parameters(&document("- 1\n")).is_none());
        assert!(node_parameter_sections(&document("text\n")).is_empty());
    }

    #[test]
    fn a_missing_file_without_a_registry_is_none() {
        assert_eq!(existing_parameter_file("/nonexistent/params.yaml", None), None);
        let here = env!("CARGO_MANIFEST_DIR").to_string() + "/Cargo.toml";
        assert_eq!(existing_parameter_file(&here, None), Some(here.clone()));
    }
}
