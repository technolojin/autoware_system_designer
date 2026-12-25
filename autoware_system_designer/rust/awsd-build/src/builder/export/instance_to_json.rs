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

//! Projection of the in-memory Instance graph to the system-structure payload.
//!
//! Field-level serialization is generic (the records of the model dump themselves); this module owns only what
//! a record cannot know about itself: the boundary-relative direction of link ends and tree assembly across the
//! instance's managers.

use std::collections::HashSet;

use awsd_base::{Error, Map, Result, Value};
use awsd_export::structure::json_io::save_system_structure;
use awsd_model::model::export_schema::{
    EventData, InstanceData, ParameterData, ParameterFileData, PortData, SystemStructurePayload, SCHEMA_VERSION,
};
use awsd_model::model::ports::Port;
use awsd_model::model::serde::dump;

use crate::builder::compute_units::{communication_domain_records, compute_unit_records};
use crate::builder::ee_architecture::peripheral_nodes;
use crate::builder::instances::instances::Instance;

pub fn serialize_port(port: &Port) -> PortData {
    let mut data = dump(port);
    if let Some(record) = data.as_map_mut() {
        // Base ports carry no server/user references.
        if record.get("connected_ids").is_none() {
            record.insert("connected_ids", Value::List(Vec::new()));
        }
        if port.is_debug() {
            record.insert("debug", true);
        }
    }
    data
}

/// Collect node data required for launcher generation.
pub fn collect_launcher_data(instance: &Instance) -> Result<Map> {
    if !instance.is_node() {
        return Ok(Map::new());
    }

    match instance.launch_manager() {
        Some(launch_manager) => launch_manager.get_launcher_data(instance),
        None => Ok(Map::new()),
    }
}

/// Assemble the instance tree payload from the instance and its managers.
pub fn collect_instance_data(instance: &Instance) -> Result<InstanceData> {
    let mut data = Map::new();
    data.insert("name", instance.declared_name());
    data.insert("unique_id", instance.try_unique_id()?);
    data.insert("entity_type", instance.entity_type());
    data.insert("namespace", instance.namespace().to_string());
    data.insert("path", instance.path());
    data.insert("compute_unit", instance.compute_unit());
    data.insert("source_file", instance.source_file());
    data.insert("in_ports", Value::List(collect_in_ports(instance)));
    data.insert("out_ports", Value::List(collect_out_ports(instance)));
    data.insert("children", Value::List(collect_children(instance)?));
    data.insert("links", Value::List(collect_links(instance)));
    data.insert("events", Value::List(collect_events(instance)));
    data.insert("parameters", Value::List(collect_parameters(instance)));
    // Names of the instance and of its ports are unique within this communication domain.
    let communication_domain = instance.communication_domain();
    if !communication_domain.is_empty() {
        data.insert("communication_domain", communication_domain);
    }
    if instance.debug() {
        data.insert("debug", true);
    }

    if instance.is_node() {
        let Some(launch_manager) = instance.launch_manager() else {
            return Err(Error::unexpected_class(
                "AttributeError",
                "'NoneType' object has no attribute 'package_name'",
            ));
        };
        data.insert("package", launch_manager.package_name());
        data.insert("parameter_files", Value::List(collect_parameter_files(instance)));
        // A design-only node is launched outside the design; it and a debug node the debug level turns off are
        // not launched and carry no launcher.
        let launched = instance.launched();
        data.insert("launched", launched);
        if instance.design_only() {
            data.insert("design_only", true);
        } else if launched {
            data.insert("launcher", Value::Map(collect_launcher_data(instance)?));
        }
    }

    Ok(Value::Map(data))
}

/// Collect and serialize all input ports.
fn collect_in_ports(instance: &Instance) -> Vec<PortData> {
    instance
        .link_manager()
        .get_all_in_ports()
        .iter()
        .map(serialize_port)
        .collect()
}

/// Collect and serialize all output ports.
fn collect_out_ports(instance: &Instance) -> Vec<PortData> {
    instance
        .link_manager()
        .get_all_out_ports()
        .iter()
        .map(serialize_port)
        .collect()
}

/// Recursively collect child instance data.
fn collect_children(instance: &Instance) -> Result<Vec<InstanceData>> {
    instance.child_instances().iter().map(collect_instance_data).collect()
}

/// Collect and serialize all links by the ids of their ports; an outward end is a port of the instance itself.
fn collect_links(instance: &Instance) -> Vec<Value> {
    let boundary_path = instance.resolved_path();
    let mut result = Vec::new();
    for link in instance.link_manager().get_all_links() {
        let mut data = dump(&link);
        if let Some(record) = data.as_map_mut() {
            record.insert("from_port_id", link.from_port.unique_id());
            record.insert("to_port_id", link.to_port.unique_id());
            record.insert("from_outward", link.from_port.namespace() == boundary_path);
            record.insert("to_outward", link.to_port.namespace() == boundary_path);
            if link.is_debug() {
                record.insert("debug", true);
            }
        }
        result.push(data);
    }
    result
}

/// Collect and serialize all events.
fn collect_events(instance: &Instance) -> Vec<EventData> {
    instance.event_manager().get_all_events().iter().map(dump).collect()
}

/// `record` with a source in the design file of the instance left without `file_path`.
fn local_source(mut record: Value, instance: &Instance) -> Value {
    let Some(source_file) = instance.source_file().filter(|source_file| !source_file.is_empty()) else {
        return record;
    };
    let source = record.as_map_mut().and_then(|record| record.get_mut("source"));
    if let Some(Value::Map(source)) = source {
        if !source.is_empty() && source.get_str("file_path") == Some(source_file.as_str()) {
            source.remove("file_path");
        }
    }
    record
}

/// Collect and serialize all parameters.
fn collect_parameters(instance: &Instance) -> Vec<ParameterData> {
    instance
        .parameter_manager()
        .get_all_parameters()
        .iter()
        .map(|parameter| local_source(dump(parameter), instance))
        .collect()
}

/// Collect and serialize all parameter files.
fn collect_parameter_files(instance: &Instance) -> Vec<ParameterFileData> {
    instance
        .parameter_manager()
        .get_all_parameter_files()
        .iter()
        .map(|parameter_file| local_source(dump(parameter_file), instance))
        .collect()
}

/// Compute units declared by the system config in effect for this mode; each names its communication domain.
fn collect_compute_units(instance: &Instance) -> Vec<Value> {
    let Some(configuration) = instance.configuration() else {
        return Vec::new();
    };
    match configuration.as_system() {
        Some(system) if system.compute_units.as_ref().is_some_and(|units| !units.is_empty()) => {
            compute_unit_records(system, false)
        }
        _ => Vec::new(),
    }
}

/// Communication domains declared by the system config in effect for this mode.
fn collect_communication_domains(instance: &Instance) -> Vec<Value> {
    instance
        .configuration()
        .and_then(|configuration| configuration.as_system().map(communication_domain_records))
        .unwrap_or_default()
}

fn node_paths(instance: &Instance, paths: &mut HashSet<String>) {
    if instance.is_node() {
        paths.insert(instance.path());
    }
    for child in instance.child_instances() {
        node_paths(&child, paths);
    }
}

/// Peripherals of the system with their gateway nodes in this mode: the nodes that talk to the hardware.
fn collect_peripherals(instance: &Instance) -> Vec<Value> {
    let Some(configuration) = instance.configuration() else {
        return Vec::new();
    };
    let Value::List(peripherals) = configuration.peripherals() else {
        return Vec::new();
    };
    let mut present = HashSet::new();
    node_paths(instance, &mut present);
    let mut records = Vec::new();
    for peripheral in peripherals {
        let (true, Some(name)) = (peripheral.is_map(), peripheral.get_str("name")) else {
            continue;
        };
        let nodes: Vec<Value> = peripheral_nodes(peripheral)
            .into_iter()
            .filter(|path| present.contains(path))
            .map(Value::Str)
            .collect();
        let mut record = Map::new();
        record.insert("name", name);
        record.insert(
            "description",
            peripheral
                .get("description")
                .cloned()
                .unwrap_or_else(|| Value::from("")),
        );
        record.insert("component", peripheral.get("component").cloned().unwrap_or(Value::Null));
        record.insert("nodes", Value::List(nodes));
        records.push(Value::Map(record));
    }
    records
}

/// Collect instance data with schema/version metadata for JSON handover.
pub fn collect_system_structure(instance: &Instance, system_name: &str, mode: &str) -> Result<SystemStructurePayload> {
    let mut metadata = Map::new();
    metadata.insert("system_name", system_name);
    metadata.insert("mode", mode);
    metadata.insert("compute_units", Value::List(collect_compute_units(instance)));
    metadata.insert(
        "communication_domains",
        Value::List(collect_communication_domains(instance)),
    );
    if let Some(configuration) = instance.configuration() {
        if let Some(system) = configuration.as_system() {
            metadata.insert("debug_level", system.effective_debug_level());
        }
    }
    // A deployment instance holds what its bridges carry once its connections are set.
    let (records, observations) = instance.with(|inner| match &inner.deployment {
        Some(state) => (state.domain_bridges.records.clone(), state.observations.clone()),
        None => (Vec::new(), Vec::new()),
    });
    if !records.is_empty() {
        metadata.insert("domain_bridges", Value::List(records));
    }
    let peripherals = collect_peripherals(instance);
    if !peripherals.is_empty() {
        metadata.insert("peripherals", Value::List(peripherals));
    }
    if let Some(global_parameters) = instance.global_parameters().filter(|parameters| !parameters.is_empty()) {
        metadata.insert(
            "global_parameters",
            Value::List(
                global_parameters
                    .iter()
                    .map(|parameter| local_source(dump(parameter), instance))
                    .collect(),
            ),
        );
    }
    if !observations.is_empty() {
        metadata.insert("observations", Value::List(observations));
    }
    let mut payload = Map::new();
    payload.insert("schema_version", SCHEMA_VERSION);
    payload.insert("metadata", Value::Map(metadata));
    payload.insert("data", collect_instance_data(instance)?);
    Ok(Value::Map(payload))
}

/// Build a system structure payload with step/error metadata for snapshots.
pub fn build_system_structure_snapshot(
    instance: &Instance,
    system_name: &str,
    mode: &str,
    step: &str,
    error: Option<&Error>,
) -> Result<SystemStructurePayload> {
    let mut payload = collect_system_structure(instance, system_name, mode)?;
    if let Some(Value::Map(metadata)) = payload.as_map_mut().and_then(|payload| payload.get_mut("metadata")) {
        metadata.insert("step", step);
        if let Some(error) = error {
            let mut record = Map::new();
            record.insert("message", error.to_string());
            record.insert("type", error.class_name());
            metadata.insert("error", Value::Map(record));
        }
    }
    Ok(payload)
}

/// Build and save a system structure snapshot payload to JSON.
pub fn save_system_structure_snapshot(
    output_path: &str,
    instance: &Instance,
    system_name: &str,
    mode: &str,
    step: &str,
    error: Option<&Error>,
    workspace_root: Option<&str>,
) -> Result<SystemStructurePayload> {
    let payload = build_system_structure_snapshot(instance, system_name, mode, step, error)?;
    save_system_structure(output_path, &payload, workspace_root)?;
    Ok(payload)
}
