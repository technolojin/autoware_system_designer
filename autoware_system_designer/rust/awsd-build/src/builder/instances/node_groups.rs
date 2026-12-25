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

//! Node groups of a system: the containers its component nodes load into.

use std::collections::HashSet;
use std::sync::OnceLock;

use awsd_base::{pyfmt, yaml, Error, Logger, Map, Result, SourceLocation, Value};
use awsd_model::model::execution::{LaunchConfig, LaunchState};
use awsd_model::model::fields;
use awsd_model::model::namespace::{node_group_pattern_matches, resolve_common_namespace_from_paths};
use awsd_model::subsystem::reader::is_subsystem_file;

use super::instances::Instance;
use crate::builder::config::launch_manager::LaunchManager;

static LOGGER: Logger = Logger::new("autoware_system_designer.builder.instances.node_groups");

/// The node group types file, as a message names it.
pub const NODE_GROUP_TYPES_FILE: &str = "config/node_group_types.yaml";

const NODE_GROUP_TYPES: &str = include_str!("../../../../../autoware_system_designer/config/node_group_types.yaml");

/// Container spec of each node group type, as declared in the node group types file.
pub fn node_group_types() -> Result<&'static Map> {
    static TYPES: OnceLock<std::result::Result<Map, String>> = OnceLock::new();
    let types = TYPES.get_or_init(|| {
        let types = match yaml::load(NODE_GROUP_TYPES, yaml::Flavor::Safe) {
            Ok(Value::Map(types)) => types,
            Ok(_) => Map::new(),
            Err(error) => return Err(error.to_string()),
        };
        for (type_name, spec) in types.iter() {
            let complete = spec.is_map()
                && spec.get("package").is_some_and(Value::truthy)
                && spec.get("executable").is_some_and(Value::truthy);
            if !complete {
                return Err(format!(
                    "Node group type '{}' in {NODE_GROUP_TYPES_FILE} needs 'package' and 'executable'",
                    type_name.py_str()
                ));
            }
        }
        Ok(types)
    });
    types.as_ref().map_err(|message| Error::validation(message.clone()))
}

/// Spec of a node group type the groups were validated against.
fn type_spec(group_type: &str) -> Result<&'static Value> {
    node_group_types()?
        .get(group_type)
        .ok_or_else(|| Error::unexpected_class("KeyError", pyfmt::str_repr(group_type)))
}

/// The `node_groups` of the system an instance is built from; a null for any other instance.
fn declared_node_groups(instance: &Instance) -> Value {
    instance
        .configuration()
        .and_then(|configuration| configuration.as_system().map(|system| system.node_groups.clone()))
        .unwrap_or(Value::Null)
}

/// Containers the `external` groups of `instance` load into, named as their nodes target them.
pub fn external_containers(instance: &Instance) -> Result<Vec<Value>> {
    let node_groups = declared_node_groups(instance);
    let node_groups = if node_groups.truthy() {
        fields::iterate(&node_groups)?
    } else {
        Vec::new()
    };
    let mut containers = Vec::new();
    for group in validate_node_groups(&node_groups, true)? {
        if !group.get("external").is_some_and(Value::truthy) {
            continue;
        }
        let spec = type_spec(group.get_str("type").unwrap_or_default())?;
        let mut container = Map::new();
        container.insert(
            "name",
            external_target(instance, group.get_str("name").unwrap_or_default()),
        );
        container.insert("package", fields::item(spec, "package")?.clone());
        container.insert("executable", fields::item(spec, "executable")?.clone());
        containers.push(Value::Map(container));
    }
    Ok(containers)
}

/// Container an external group loads into; variables resolve now, arguments at launch.
fn external_target(instance: &Instance, group_name: &str) -> String {
    let Some(resolver) = instance.parameter_resolver() else {
        return group_name.to_string();
    };
    let source = instance
        .configuration()
        .filter(|configuration| !configuration.file_path.as_os_str().is_empty())
        .map(|configuration| SourceLocation::of(None, Some(&configuration.file_path), None));
    resolver.resolve_string(group_name, source.as_ref())
}

/// Apply system node group/container configuration to matched node instances.
///
/// Behavior:
///   - Supports wildcard patterns (glob) in each node-group `nodes` entry.
///   - For plain paths (no glob), treats them as path prefixes so all nodes under that path are registered.
///   - Strictly validates node-group name uniqueness and supported type.
///   - Creates container nodes only when at least one node is matched.
///   - An `external` group creates no container; its nodes load into the container named by the group, which
///     the caller of a subsystem launch file starts. Only a subsystem declares one.
pub fn apply_node_groups(instance: &Instance) -> Result<()> {
    let node_groups = declared_node_groups(instance);
    if !node_groups.truthy() {
        return Ok(());
    }
    let Value::List(node_groups) = &node_groups else {
        return Err(Error::validation("'node_groups' must be a list"));
    };

    let file_path = instance
        .configuration()
        .map(|configuration| configuration.file_path.display().to_string())
        .unwrap_or_default();
    let validated_groups = validate_node_groups(node_groups, is_subsystem_file(&file_path))?;
    let mut all_node_instances = Vec::new();
    iter_node_instances(instance, &mut all_node_instances);

    for group in validated_groups {
        let group_name = group.get_str("name").unwrap_or_default();
        let node_patterns = group.get("nodes").map(Value::items).unwrap_or(&[]);
        let group_type = group.get_str("type").unwrap_or_default();

        LOGGER.info(format!("Applying node group '{group_name}' (type={group_type})"));

        let mut matched_nodes: Vec<Instance> = Vec::new();
        let mut matched_ids: HashSet<String> = HashSet::new();
        let mut patterns: Vec<&str> = Vec::new();

        for pattern in node_patterns {
            let Some(pattern) = pattern.as_str().filter(|pattern| !pyfmt::strip(pattern).is_empty()) else {
                return Err(Error::validation(format!(
                    "Node group '{group_name}' contains invalid node pattern: {}",
                    pattern.py_repr()
                )));
            };
            patterns.push(pattern);

            for node_instance in &all_node_instances {
                let unique_id = node_instance.unique_id();
                if matched_ids.contains(&unique_id) {
                    continue;
                }

                if !node_instance.launched() {
                    continue;
                }
                if node_group_pattern_matches(pattern, &node_instance.path()) {
                    matched_nodes.push(node_instance.clone());
                    matched_ids.insert(unique_id);
                }
            }
        }

        if matched_nodes.is_empty() {
            LOGGER.info(format!(
                "Node group '{group_name}' matched no nodes; skipping container creation"
            ));
            continue;
        }

        let group_compute_unit = resolve_group_compute_unit(group_name, &matched_nodes)?;

        let container_target_path = if group.get("external").is_some_and(Value::truthy) {
            external_target(instance, group_name)
        } else {
            create_group_container_node(
                instance,
                group_name,
                group_type,
                group_compute_unit.as_deref(),
                &patterns,
            )?
            .path()
        };

        let mut without_plugin = Vec::new();
        for node in &matched_nodes {
            let Some(launch_manager) = node.launch_manager() else {
                return Err(Error::unexpected_class(
                    "AttributeError",
                    "'NoneType' object has no attribute 'launch_config'",
                ));
            };
            if !launch_manager.launch_config.plugin.truthy() {
                without_plugin.push(node.path());
            }
        }
        if !without_plugin.is_empty() {
            return Err(Error::validation(format!(
                "Node group '{group_name}' holds nodes without a component plugin, which a container cannot load: {}",
                pyfmt::str_list_repr(&without_plugin)
            )));
        }

        let use_ipc = type_spec(group_type)?
            .get("use_intra_process_comms")
            .is_some_and(Value::truthy);

        for node_instance in &matched_nodes {
            let previous_target = node_instance
                .launch_manager()
                .map(|manager| manager.launch_config.container_target)
                .unwrap_or_default();
            if !previous_target.is_empty() && previous_target != container_target_path {
                LOGGER.warning(format!(
                    "Node '{}' container target reassigned from '{previous_target}' to '{container_target_path}'",
                    node_instance.path()
                ));
            }

            node_instance.with_launch_manager_mut(|manager| manager.update(&container_target_path, Some(use_ipc)));
        }
    }
    Ok(())
}

/// The compute unit every node of a group runs on.
fn resolve_group_compute_unit(group_name: &str, matched_nodes: &[Instance]) -> Result<Option<String>> {
    let mut compute_units: Vec<Option<String>> = Vec::new();
    for node_instance in matched_nodes {
        let compute_unit = node_instance.compute_unit();
        if !compute_units.contains(&compute_unit) {
            compute_units.push(compute_unit);
        }
    }
    if compute_units.len() > 1 {
        let mut sorted_compute_units = Vec::new();
        for compute_unit in &compute_units {
            let Some(compute_unit) = compute_unit else {
                return Err(Error::unexpected_class(
                    "TypeError",
                    "'<' not supported between instances of 'NoneType' and 'str'",
                ));
            };
            sorted_compute_units.push(compute_unit.clone());
        }
        sorted_compute_units.sort_unstable();
        return Err(Error::validation(format!(
            "Node group '{group_name}' matches nodes across multiple compute units: {}",
            pyfmt::str_list_repr(&sorted_compute_units)
        )));
    }

    Ok(compute_units.into_iter().next().flatten())
}

/// The groups of a system, each checked to be a named group of a known type with a list of node patterns.
fn validate_node_groups(node_groups: &[Value], allow_external: bool) -> Result<Vec<&Value>> {
    let mut validated_groups = Vec::new();
    let mut seen_group_names: HashSet<&str> = HashSet::new();

    for (idx, group) in node_groups.iter().enumerate() {
        if !group.is_map() {
            return Err(Error::validation(format!(
                "Node group entry at index {idx} must be a mapping, got: {}",
                group.py_type_name()
            )));
        }

        let group_name = group.get("name").unwrap_or(&Value::Null);
        let group_type = group.get("type").unwrap_or(&Value::Null);
        let node_patterns = group.get("nodes").unwrap_or(&Value::Null);

        let Some(name) = group_name.as_str().filter(|name| !name.is_empty()) else {
            return Err(Error::validation(format!(
                "Node group at index {idx} has invalid 'name': {}",
                group_name.py_repr()
            )));
        };
        if seen_group_names.contains(name) {
            return Err(Error::validation(format!("Duplicate node group name found: '{name}'")));
        }
        seen_group_names.insert(name);

        let Some(type_name) = group_type.as_str().filter(|type_name| !type_name.is_empty()) else {
            return Err(Error::validation(format!(
                "Node group '{name}' has invalid 'type': {}",
                group_type.py_repr()
            )));
        };
        let types = node_group_types()?;
        if types.get(type_name).is_none() {
            let mut supported_types: Vec<String> = types.keys().map(Value::py_str).collect();
            supported_types.sort_unstable();
            return Err(Error::validation(format!(
                "Node group '{name}' uses unsupported type '{type_name}'. Supported types: {}",
                supported_types.join(", ")
            )));
        }

        if !node_patterns.is_list() {
            return Err(Error::validation(format!(
                "Node group '{name}' has invalid 'nodes' field (expected list)"
            )));
        }
        let external = group.get("external").unwrap_or(&Value::Bool(false));
        if !external.is_bool() {
            return Err(Error::validation(format!(
                "Node group '{name}' has invalid 'external' field (expected bool)"
            )));
        }
        if external.truthy() && !allow_external {
            return Err(Error::validation(format!(
                "Node group '{name}' is external, but only a subsystem has a caller that starts its container"
            )));
        }

        validated_groups.push(group);
    }

    Ok(validated_groups)
}

/// The container node of a group, added to the system under the name of the group.
fn create_group_container_node(
    instance: &Instance,
    group_name: &str,
    group_type: &str,
    compute_unit: Option<&str>,
    node_patterns: &[&str],
) -> Result<Instance> {
    if instance.has_child(group_name) {
        return Err(Error::validation(format!(
            "Node group name '{group_name}' conflicts with existing system component name"
        )));
    }

    let container_namespace = resolve_common_namespace_from_paths(node_patterns);

    let container_instance =
        create_container_node_instance(instance, group_name, group_type, compute_unit, &container_namespace)?;
    instance.insert_child(group_name, container_instance.clone());

    LOGGER.info(format!(
        "Created synthetic container node for group '{group_name}' (type={group_type}, compute_unit={})",
        compute_unit.unwrap_or("None")
    ));

    Ok(container_instance)
}

fn create_container_node_instance(
    parent_instance: &Instance,
    group_name: &str,
    group_type: &str,
    compute_unit: Option<&str>,
    namespace: &[String],
) -> Result<Instance> {
    let container_spec = type_spec(group_type)?;

    let container_instance = Instance::new(group_name, compute_unit, namespace, parent_instance.layer())?;
    container_instance.set_parent(parent_instance);
    container_instance.set_entity_type("node");
    container_instance.set_launch_manager(Some(LaunchManager::new(LaunchConfig {
        package_name: fields::item(container_spec, "package")?.py_str(),
        node_output: Value::from("both"),
        executable: fields::item(container_spec, "executable")?.clone(),
        launch_state: LaunchState::NodeContainer,
        ..LaunchConfig::default()
    })));

    Ok(container_instance)
}

fn iter_node_instances(instance: &Instance, nodes: &mut Vec<Instance>) {
    if instance.is_node() {
        nodes.push(instance.clone());
    }

    for child in instance.child_instances() {
        iter_node_instances(&child, nodes);
    }
}
