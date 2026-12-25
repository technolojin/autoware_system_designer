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

//! Launch-file interface of the components of a system, read from its system structure.

use std::collections::HashSet;
use std::path::PathBuf;

use indexmap::IndexMap;

use awsd_base::{ospath, Map, Result, Value};
use awsd_model::model::config::SystemConfig;
use awsd_model::model::fields::item;
use awsd_model::subsystem::reader::{SubsystemArgument, SubsystemConfig, SubsystemPort};
use awsd_model::subsystem::system::subsystem_record;

use super::json_io::launched_nodes;
use super::launcher_args::required_system_arguments;

/// The list a key of an instance holds; nothing without the key.
fn records<'a>(data: &'a Value, key: &str) -> &'a [Value] {
    data.get(key).map_or(&[][..], Value::items)
}

fn truthy(data: &Value, key: &str) -> bool {
    data.get(key).is_some_and(Value::truthy)
}

fn launcher_nodes(component: &Value) -> Result<Vec<&Value>> {
    launched_nodes(component)
        .into_iter()
        .map(|node| Ok(item(node, "launcher")?))
        .collect()
}

fn topic(port: &Value) -> String {
    port.get("topic")
        .filter(|topic| topic.truthy())
        .map_or_else(String::new, Value::py_str)
}

/// Interface of a component in a system structure: its boundary ports on a topic one of its nodes is bound to,
/// inputs then outputs.
///
/// A topic is declared once: by the first port publishing or serving it, else by the first port subscribing to
/// it. A global port keeps its name and is left out.
pub fn component_interface(component: &Value) -> Result<(Vec<SubsystemPort>, Vec<SubsystemPort>)> {
    let launchers = launcher_nodes(component)?;
    let bound: HashSet<&str> = launchers
        .iter()
        .flat_map(|launcher| records(launcher, "ports"))
        .filter_map(|port| port.get_str("topic"))
        .collect();
    let mut declared: HashSet<String> = HashSet::new();

    let mut ports = |key: &str| -> Result<Vec<SubsystemPort>> {
        let mut result = Vec::new();
        for port in records(component, key) {
            let topic = topic(port);
            if truthy(port, "is_global") || !bound.contains(topic.as_str()) || declared.contains(&topic) {
                continue;
            }
            declared.insert(topic.clone());
            result.push(SubsystemPort {
                name: item(port, "name")?.py_str(),
                topic,
                role: item(port, "role")?.py_str(),
                debug_read: None,
            });
        }
        Ok(result)
    };

    let outputs = ports("out_ports")?;
    Ok((ports("in_ports")?, outputs))
}

/// System arguments the nodes of a component use at launch, in the order the system declares them.
pub fn component_arguments<S: AsRef<str>>(component: &Value, system_arguments: &[S]) -> Result<Vec<String>> {
    Ok(required_system_arguments(&launcher_nodes(component)?, system_arguments))
}

/// Subsystem of a component in a system structure; the system file stands for its source.
pub fn component_subsystem_config<S: AsRef<str>>(
    component: &Value,
    system_arguments: &[S],
    system_file: &str,
    descriptions: Option<&IndexMap<String, String>>,
) -> Result<SubsystemConfig> {
    let (inputs, outputs) = component_interface(component)?;
    let arguments = component_arguments(component, system_arguments)?
        .into_iter()
        .map(|name| SubsystemArgument {
            description: descriptions
                .and_then(|texts| texts.get(&name))
                .cloned()
                .unwrap_or_default(),
            name,
            default: None,
        })
        .collect();
    Ok(SubsystemConfig {
        name: component.get("name").map_or_else(String::new, Value::py_str),
        file_path: PathBuf::from(ospath::pathlib_str(system_file)),
        instance: Value::Map(Map::new()),
        arguments,
        variables: Vec::new(),
        global_parameters: Value::Null,
        debug_level: None,
        inputs,
        outputs,
        system_launches: Vec::new(),
        node_groups: Vec::new(),
        source_map: None,
        raw: Value::Map(Map::new()),
    })
}

/// Whether a connection of the system reaches a boundary port of the component.
fn connected(component: &Value) -> bool {
    ["in_ports", "out_ports"]
        .iter()
        .any(|key| records(component, key).iter().any(|port| truthy(port, "connected_ids")))
}

/// Path segments of the launch file of a component, under the launcher directory of its mode.
pub fn component_launch_file(compute_unit: &str, component_name: &str) -> Vec<String> {
    let mut segments = vec![compute_unit.to_string()];
    segments.extend(
        component_name
            .split('/')
            .filter(|part| !part.is_empty())
            .map(str::to_string),
    );
    segments.push(format!("{}.launch.xml", component_name.replace('/', "__")));
    segments
}

/// Launch-file interface of each launched component of a mode, by component name.
///
/// `launcher_dir` is the launcher directory of the mode, which the launch file of a record is under. A component
/// on a compute unit outside `launch_units` has no launch file. Children the build adds to the system, such as
/// node group containers, are no components, and a component that is one node no connection reaches is a node
/// of the system, no subsystem.
pub fn component_subsystem_records<S: AsRef<str>, U: AsRef<str>>(
    system_data: &Value,
    system_config: &SystemConfig,
    system_arguments: &[S],
    launcher_dir: &str,
    launch_units: Option<&[U]>,
) -> Result<IndexMap<String, Value>> {
    let names: HashSet<Option<&str>> = system_config
        .components
        .iter()
        .flatten()
        .map(|component| component.name.as_deref())
        .collect();
    let system_file = ospath::pathlib_str(&system_config.file_path.to_string_lossy());
    let mut records_by_name = IndexMap::new();
    for component in records(system_data, "children") {
        let declared = match component.get("name") {
            None | Some(Value::Null) => names.contains(&None),
            Some(Value::Str(name)) => names.contains(&Some(name.as_str())),
            Some(_) => false,
        };
        if !declared || launcher_nodes(component)?.is_empty() {
            continue;
        }
        let subsystem = component_subsystem_config(component, system_arguments, &system_file, None)?;
        if component.get_str("entity_type") == Some("node") && !connected(component) {
            continue;
        }
        let record = subsystem_record(&subsystem);
        let compute_unit = component.get("compute_unit").cloned().unwrap_or_else(|| "".into());
        let unit = compute_unit.py_str();
        let name = item(component, "name")?.py_str();
        let mut full = Map::new();
        full.insert("compute_unit", compute_unit);
        if let Value::Map(record) = record {
            full.extend(record);
        }
        if launch_units.map_or(true, |units| units.iter().any(|listed| listed.as_ref() == unit)) {
            let mut segments = vec![launcher_dir.trim_end_matches('/').to_string()];
            segments.extend(component_launch_file(&unit, &name));
            full.insert("launch_file", segments.join("/"));
        } else {
            full.remove("launch_file");
        }
        full.remove("system_launches");
        records_by_name.insert(name, Value::Map(full));
    }
    Ok(records_by_name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use awsd_base::{vlist, vmap};

    fn component() -> Value {
        vmap! {
            "entity_type" => "module", "name" => "sensing/lidar", "compute_unit" => "main_ecu",
            "in_ports" => vlist![
                vmap!{"name" => "cloud", "role" => "subscriber", "topic" => "/raw", "connected_ids" => vlist!["x"]},
                vmap!{"name" => "echo", "role" => "subscriber", "topic" => "/points"},
                vmap!{"name" => "unbound", "role" => "subscriber", "topic" => "/nobody"},
            ],
            "out_ports" => vlist![
                vmap!{"name" => "points", "role" => "publisher", "topic" => "/points"},
                vmap!{"name" => "tf", "role" => "publisher", "topic" => "/tf", "is_global" => true},
            ],
            "children" => vlist![vmap!{
                "entity_type" => "node", "name" => "driver", "launched" => true,
                "launcher" => vmap!{
                    "args" => "$(var model) $(var other)",
                    "ports" => vlist![vmap!{"topic" => "/raw"}, vmap!{"topic" => "/points"}, vmap!{"topic" => "/tf"}],
                },
            }],
        }
    }

    #[test]
    fn a_topic_is_declared_once_and_by_its_output_first() {
        let subsystem =
            component_subsystem_config(&component(), &["other", "unused", "model"], "/ws/p/S.system.yaml", None)
                .unwrap();
        let names = |ports: &[SubsystemPort]| ports.iter().map(|port| port.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&subsystem.inputs), ["cloud"]);
        assert_eq!(names(&subsystem.outputs), ["points"]);
        let arguments: Vec<&str> = subsystem
            .arguments
            .iter()
            .map(|argument| argument.name.as_str())
            .collect();
        assert_eq!(arguments, ["other", "model"]);
        assert_eq!(subsystem.name, "sensing/lidar");
        assert_eq!(subsystem.file_path, PathBuf::from("/ws/p/S.system.yaml"));
    }

    #[test]
    fn the_launch_file_of_a_component_is_under_its_unit_and_path() {
        assert_eq!(
            component_launch_file("main_ecu", "sensing/lidar"),
            ["main_ecu", "sensing", "lidar", "sensing__lidar.launch.xml"]
        );
        assert_eq!(component_launch_file("ecu", "a"), ["ecu", "a", "a.launch.xml"]);
    }
}
