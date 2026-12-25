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

//! What an E/E architecture reads of the system design: compute units, components and their connections.

use std::collections::BTreeSet;

use awsd_base::{pyfmt, Value};
use awsd_model::model::config::{Component, SystemConfig};
use awsd_model::model::fields::PyError;
use indexmap::IndexMap;

use super::base::{EeResult, KIND_ONBOARD};
use super::pyops::{items_or_empty, text_len};
use crate::builder::modes::mode_configurations;

/// Runs `visit` with the configuration of each mode: the given ones, else those resolved from the system.
fn with_mode_configs<T>(
    system_config: &SystemConfig,
    mode_configs: Option<&[&SystemConfig]>,
    visit: impl FnOnce(&[&SystemConfig]) -> EeResult<T>,
) -> EeResult<T> {
    match mode_configs {
        Some(mode_configs) => visit(mode_configs),
        None => {
            let resolved = mode_configurations(system_config)?;
            visit(&resolved.iter().collect::<Vec<_>>())
        }
    }
}

/// Kind of each compute unit of a system; the units its components name in any mode when it declares none.
pub fn system_units(
    system_config: &SystemConfig,
    mode_configs: Option<&[&SystemConfig]>,
) -> EeResult<IndexMap<String, String>> {
    match system_config.compute_units.as_deref() {
        Some(compute_units) if !compute_units.is_empty() => Ok(compute_units
            .iter()
            .map(|unit| (unit.name.clone(), unit.kind.clone()))
            .collect()),
        _ => Ok(component_units(system_config, mode_configs)?
            .into_values()
            .flatten()
            .map(|unit| (unit, KIND_ONBOARD.to_string()))
            .collect()),
    }
}

/// Capabilities each declared compute unit of a system requires of its environment.
pub fn system_requirements(system_config: &SystemConfig) -> IndexMap<String, Vec<Value>> {
    system_config
        .compute_units
        .iter()
        .flatten()
        .map(|unit| (unit.name.clone(), unit.requires.clone()))
        .collect()
}

/// Compute units each top-level component runs on, over all modes of the system; a component without a name
/// is listed under None.
///
/// `mode_configs` holds the configuration of each mode; without it the modes are resolved from the system.
pub fn component_units(
    system_config: &SystemConfig,
    mode_configs: Option<&[&SystemConfig]>,
) -> EeResult<IndexMap<Option<String>, Vec<String>>> {
    with_mode_configs(system_config, mode_configs, |mode_configs| {
        let mut units: IndexMap<Option<String>, Vec<String>> = IndexMap::new();
        for mode_config in mode_configs {
            for component in mode_config.components.iter().flatten() {
                let found = units.entry(component.name.clone()).or_default();
                match &component.compute_unit {
                    Some(unit) if !unit.is_empty() && !found.contains(unit) => found.push(unit.clone()),
                    _ => {}
                }
            }
        }
        Ok(units)
    })
}

/// Pairs of compute units a connection crosses, in any mode of the system.
///
/// Python holds the pairs in a set; they are kept sorted here, as their one reader sorts them.
pub fn cross_unit_pairs(
    system_config: &SystemConfig,
    mode_configs: Option<&[&SystemConfig]>,
) -> EeResult<BTreeSet<(String, String)>> {
    with_mode_configs(system_config, mode_configs, |mode_configs| {
        let mut pairs: BTreeSet<(String, String)> = BTreeSet::new();
        for mode_config in mode_configs {
            let unit_of: IndexMap<Option<&str>, Option<&str>> = mode_config
                .components
                .iter()
                .flatten()
                .map(|component| (component.name.as_deref(), component.compute_unit.as_deref()))
                .collect();
            for connection in items_or_empty(&mode_config.connections)? {
                let Value::List(ends) = connection else {
                    continue;
                };
                let units: BTreeSet<&str> = ends
                    .iter()
                    .filter_map(Value::as_str)
                    .filter_map(|end| {
                        let component = end.split('.').next().unwrap_or(end);
                        unit_of.get(&Some(component)).copied().flatten()
                    })
                    .filter(|unit| !unit.is_empty())
                    .collect();
                let units: Vec<&str> = units.into_iter().collect();
                for (index, first) in units.iter().enumerate() {
                    for second in &units[index + 1..] {
                        pairs.insert((first.to_string(), second.to_string()));
                    }
                }
            }
        }
        Ok(pairs)
    })
}

/// Instance path of a top-level component: its `path`, else its name under the root.
fn component_path(component: &Component) -> Result<String, PyError> {
    let path = match &component.path {
        Value::Str(path) => pyfmt::strip(path),
        path if path.truthy() => return Err(PyError::attribute(path, "strip")),
        _ => "",
    };
    if !path.is_empty() {
        return Ok(format!("/{}", path.trim_matches('/')));
    }
    match &component.name {
        Some(name) => Ok(format!("/{name}")),
        None => Err(PyError::new(
            "TypeError",
            "can only concatenate str (not \"NoneType\") to str",
        )),
    }
}

/// True for a path at a prefix or below it.
pub(crate) fn is_under(path: &str, prefix: &str) -> bool {
    prefix == "/"
        || path == prefix
        || path
            .strip_prefix(prefix.trim_end_matches('/'))
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Top-level component the node path lies in, over the given modes of a system; the deepest one.
pub fn node_component(mode_configs: &[&SystemConfig], node: &str) -> EeResult<Option<String>> {
    let mut found: IndexMap<Option<&str>, String> = IndexMap::new();
    for mode_config in mode_configs {
        for component in mode_config.components.iter().flatten() {
            let path = component_path(component)?;
            if is_under(node, &path) {
                found.entry(component.name.as_deref()).or_insert(path);
            }
        }
    }
    // The first of the components with the longest path.
    let mut deepest: Option<(Option<&str>, usize)> = None;
    for (name, path) in &found {
        let length = text_len(path);
        if deepest.map_or(true, |(_, longest)| length > longest) {
            deepest = Some((*name, length));
        }
    }
    Ok(deepest.and_then(|(name, _)| name.map(str::to_string)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn component(name: Option<&str>, path: Value) -> Component {
        Component {
            name: name.map(str::to_string),
            path,
            ..Default::default()
        }
    }

    #[test]
    fn a_component_is_at_its_path_or_at_its_name() {
        assert_eq!(component_path(&component(Some("a"), Value::Null)).unwrap(), "/a");
        assert_eq!(
            component_path(&component(Some("a"), Value::from(" /x/y/ "))).unwrap(),
            "/x/y"
        );
        assert_eq!(component_path(&component(Some("a"), Value::from("  "))).unwrap(), "/a");
        assert_eq!(
            component_path(&component(Some("a"), Value::Int(5)))
                .unwrap_err()
                .message,
            "'int' object has no attribute 'strip'"
        );
        assert_eq!(
            component_path(&component(None, Value::Null)).unwrap_err().message,
            "can only concatenate str (not \"NoneType\") to str"
        );
    }

    #[test]
    fn a_path_is_under_itself_and_under_the_root() {
        assert!(is_under("/a/b", "/a"));
        assert!(is_under("/a", "/a"));
        assert!(is_under("/a/b", "/a/"));
        assert!(!is_under("/ab", "/a"));
        assert!(is_under("anything", "/"));
        assert!(is_under("//x", "//"));
    }

    #[test]
    fn the_deepest_component_holds_a_node() {
        let system = SystemConfig {
            components: Some(vec![
                component(Some("outer"), Value::from("/a")),
                component(Some("inner"), Value::from("/a/b")),
                component(Some("twin"), Value::from("a/b")),
            ]),
            ..Default::default()
        };
        assert_eq!(node_component(&[&system], "/a/b/c").unwrap().as_deref(), Some("inner"));
        assert_eq!(node_component(&[&system], "/a/x").unwrap().as_deref(), Some("outer"));
        assert_eq!(node_component(&[&system], "/z").unwrap(), None);
    }
}
