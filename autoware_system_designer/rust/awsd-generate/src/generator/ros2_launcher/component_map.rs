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

//! Components of a serialized system by compute unit, with the launcher payloads of their nodes.

use indexmap::IndexMap;

use awsd_base::{Map, Value};
use awsd_export::structure::launcher_args::required_system_arguments;

/// Key of a component: its compute unit and its name.
pub type ComponentKey = (String, String);

/// The list a key of an instance holds; nothing without the key.
fn records<'a>(data: &'a Value, key: &str) -> &'a [Value] {
    data.get(key).map_or(&[][..], Value::items)
}

fn truthy(data: &Value, key: &str) -> bool {
    data.get(key).is_some_and(Value::truthy)
}

/// Extract node launcher data from a serialized node (the launcher is canonical from the launch manager).
fn extract_node_data(node_instance: &Value, namespace: Option<&Value>) -> Value {
    let mut data = match node_instance.get("launcher") {
        Some(Value::Map(launch_data)) => launch_data.clone(),
        _ => Map::new(),
    };
    data.insert("name", node_instance.get("name").cloned().unwrap_or(Value::Null));
    data.insert("namespace", namespace.cloned().unwrap_or(Value::Null));
    data.insert("node_path", node_instance.get("path").cloned().unwrap_or(Value::Null));
    Value::Map(data)
}

/// Collect launcher node payloads from serialized component data; nodes with nothing to launch are left out.
pub fn collect_component_nodes(component_data: &Value) -> Vec<Value> {
    fn traverse(current_data: &Value, nodes: &mut Vec<Value>) {
        for child in records(current_data, "children") {
            match child.get_str("entity_type") {
                Some("node") => {
                    if truthy(child, "launched") {
                        nodes.push(extract_node_data(child, child.get("namespace")));
                    }
                }
                Some("module") => traverse(child, nodes),
                _ => {}
            }
        }
    }

    let mut nodes = Vec::new();
    match component_data.get_str("entity_type") {
        Some("module") => traverse(component_data, &mut nodes),
        Some("node") if truthy(component_data, "launched") => {
            nodes.push(extract_node_data(component_data, component_data.get("namespace")));
        }
        _ => {}
    }
    nodes
}

/// Text of a key of a component; empty without the key.
fn text(component: &Value, key: &str) -> String {
    component.get(key).map_or_else(String::new, Value::py_str)
}

/// Compute-unit and component maps of serialized system data.
#[derive(Clone, Debug, Default)]
pub struct ComponentMaps<'a> {
    /// Components of each compute unit, in the order the system declares them.
    pub compute_unit_map: IndexMap<String, Vec<&'a Value>>,
    /// System arguments the nodes of each component use.
    pub component_required_args_map: IndexMap<ComponentKey, Vec<String>>,
    pub component_map: IndexMap<ComponentKey, Vec<&'a Value>>,
}

/// Build compute-unit and component maps from serialized system data.
pub fn build_serialized_system_component_maps<'a, S: AsRef<str>>(
    system_data: &'a Value,
    forward_args: &[S],
) -> ComponentMaps<'a> {
    let mut maps = ComponentMaps::default();
    for component in records(system_data, "children") {
        // A component with nothing to launch gets no launcher.
        let nodes = collect_component_nodes(component);
        if nodes.is_empty() {
            continue;
        }
        let compute_unit = text(component, "compute_unit");
        let component_key = (compute_unit.clone(), text(component, "name"));

        maps.compute_unit_map.entry(compute_unit).or_default().push(component);
        maps.component_map.insert(component_key.clone(), vec![component]);

        let nodes: Vec<&Value> = nodes.iter().collect();
        maps.component_required_args_map
            .insert(component_key, required_system_arguments(&nodes, forward_args));
    }
    maps
}

#[cfg(test)]
mod tests {
    use super::*;
    use awsd_base::{vlist, vmap};

    fn node(name: &str, launched: bool) -> Value {
        vmap! {
            "entity_type" => "node", "name" => name, "path" => format!("/m/{name}"), "namespace" => "/m",
            "launched" => launched,
            "launcher" => vmap!{"package" => "pkg", "name" => "shadowed", "args" => "$(var a)"},
        }
    }

    #[test]
    fn launched_nodes_of_a_component_are_collected() {
        let module = vmap! {
            "entity_type" => "module", "name" => "m", "compute_unit" => "ecu",
            "children" => vlist![node("a", true), node("b", false),
                vmap!{"entity_type" => "module", "children" => vlist![node("c", true)]}],
        };
        let nodes = collect_component_nodes(&module);
        assert_eq!(nodes.len(), 2);
        assert_eq!(
            nodes[0].py_repr(),
            "{'package': 'pkg', 'name': 'a', 'args': '$(var a)', 'namespace': '/m', 'node_path': '/m/a'}"
        );
        let system = vmap! {"children" => vlist![module, vmap!{"entity_type" => "module", "name" => "empty"}]};
        let maps = build_serialized_system_component_maps(&system, &["b", "a"]);
        assert_eq!(maps.compute_unit_map.keys().collect::<Vec<_>>(), ["ecu"]);
        let key = ("ecu".to_string(), "m".to_string());
        assert_eq!(maps.component_required_args_map[&key], ["a"]);
        assert_eq!(maps.component_map[&key].len(), 1);
    }
}
