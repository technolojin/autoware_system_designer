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

//! A subsystem as a build target: the system built for it and the launch-file interface the manifest records.

use awsd_base::{vmap, Map, Result, Value};
use indexmap::IndexMap;

use crate::model::config::{Component, ConfigCommon, SystemConfig};
use crate::model::domain::PortDefinition;
use crate::model::fields;
use crate::registry::config_registry::ConfigRegistry;
use crate::subsystem::reader::{SubsystemConfig, SubsystemPort, INPUT_SECTIONS, OUTPUT_SECTIONS};

/// Launch file of a subsystem, relative to the share directory of the package installing it.
pub fn subsystem_launch_file(name: &str) -> String {
    format!("launch/{name}.launch.xml")
}

/// Subsystem file of one component and the narrowed parameter sets it names, as YAML data.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ComponentSubsystemFiles {
    pub subsystem: Map,
    /// Narrowed parameter sets by name, without the entity suffix.
    pub parameter_sets: IndexMap<String, Map>,
}

/// An optional text as a value: a null for none.
fn optional(text: &Option<String>) -> Value {
    text.as_deref().map_or(Value::Null, Value::from)
}

/// Launch-file interface of a subsystem as the artifacts manifest carries it.
pub fn subsystem_record(subsystem: &SubsystemConfig) -> Value {
    let mut record = Map::new();
    record.insert("launch_file", subsystem_launch_file(&subsystem.name));
    let arguments = subsystem
        .arguments
        .iter()
        .map(|argument| {
            vmap! {
                "name" => argument.name.as_str(),
                "default" => optional(&argument.default),
                "description" => argument.description.as_str(),
            }
        })
        .collect();
    record.insert("arguments", Value::List(arguments));
    for (sections, ports) in [
        (INPUT_SECTIONS, &subsystem.inputs),
        (OUTPUT_SECTIONS, &subsystem.outputs),
    ] {
        for (key, role) in sections {
            let listed = ports
                .iter()
                .filter(|port| port.role == role)
                .map(|port| vmap! {"name" => port.name.as_str(), "topic" => port.topic.as_str()})
                .collect();
            record.insert(key, Value::List(listed));
        }
    }
    let system_launches = subsystem
        .system_launches
        .iter()
        .map(|launch| {
            let arguments = launch
                .arguments
                .iter()
                .map(|(name, value)| vmap! {"name" => name.as_str(), "value" => value.as_str()})
                .collect();
            vmap! {
                "package" => launch.package.as_str(),
                "file" => launch.file.as_str(),
                "scoped" => launch.scoped,
                "arguments" => Value::List(arguments),
            }
        })
        .collect();
    record.insert("system_launches", Value::List(system_launches));
    Value::Map(record)
}

fn interface_ports(ports: &[SubsystemPort]) -> Vec<PortDefinition> {
    ports
        .iter()
        .map(|port| PortDefinition {
            topic: Some(port.topic.clone()),
            ..PortDefinition::new(port.name.as_str(), port.role.as_str())
        })
        .collect()
}

/// The values of a list, or a null for an empty one.
fn list_or_null(items: &[Value]) -> Value {
    if items.is_empty() {
        Value::Null
    } else {
        Value::List(items.to_vec())
    }
}

/// System the deployment build runs for the subsystem, on one compute unit.
///
/// The interface ports are the boundary ports of the system, each bound to its topic and connected to the
/// instance port of the same name.
pub fn subsystem_system_config(subsystem: &SubsystemConfig, config_registry: &ConfigRegistry) -> Result<SystemConfig> {
    let instance = fields::item(&subsystem.instance, "name")?.py_str();
    let endpoint = |port: &SubsystemPort| Value::from(format!("{}.{}", port.role, port.name));
    let instance_endpoint = |port: &SubsystemPort| Value::from(format!("{instance}.{}.{}", port.role, port.name));
    let connections: Vec<Value> = subsystem
        .inputs
        .iter()
        .map(|port| Value::List(vec![endpoint(port), instance_endpoint(port)]))
        .chain(
            subsystem
                .outputs
                .iter()
                .map(|port| Value::List(vec![instance_endpoint(port), endpoint(port)])),
        )
        .collect();

    let mut component = match &subsystem.instance {
        Value::Map(instance) => instance.clone(),
        _ => Map::new(),
    };
    component.insert("compute_unit", subsystem.name.as_str());

    let mut debug_reads = Map::new();
    for port in &subsystem.outputs {
        if let Some(debug_read) = port.debug_read.as_deref().filter(|level| !level.is_empty()) {
            debug_reads.insert(port.name.as_str(), debug_read);
        }
    }

    let mut common = ConfigCommon::new(
        subsystem.name.as_str(),
        format!("{}.system", subsystem.name),
        "system",
        subsystem.raw.clone(),
        &subsystem.file_path.to_string_lossy(),
    );
    common.source_map = subsystem.source_map.clone();
    common.package = config_registry.deployment_package_name();
    let arguments = subsystem
        .arguments
        .iter()
        .map(|argument| vmap! {"name" => argument.name.as_str()})
        .collect();
    Ok(SystemConfig {
        common,
        arguments: Value::List(arguments),
        components: Some(vec![Component::from_dict(&Value::Map(component))?]),
        connections: Value::List(connections),
        variables: list_or_null(&subsystem.variables),
        node_groups: list_or_null(&subsystem.node_groups),
        inputs: Some(interface_ports(&subsystem.inputs)),
        outputs: Some(interface_ports(&subsystem.outputs)),
        global_parameters: subsystem.global_parameters.clone(),
        debug_level: optional(&subsystem.debug_level),
        debug_reads: if debug_reads.is_empty() {
            Value::Null
        } else {
            Value::Map(debug_reads)
        },
        ..Default::default()
    })
}
