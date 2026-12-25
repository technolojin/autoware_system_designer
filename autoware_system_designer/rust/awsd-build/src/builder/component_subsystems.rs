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

//! Subsystem of each component of a built system.
//!
//! A component of a system is a subsystem: its boundary ports are the interface, bound to the topics the system
//! build resolved, and the system arguments its nodes use are its arguments. A component that is one node no
//! connection reaches is left out. The interface and the arguments derive from the system structure of a mode.
//! The subsystem file of a component adds what the system gives the component: its parameter sets, narrowed to
//! the entries that reach a node of the component, the variables, the global parameters, the node groups its
//! nodes load into, and on each debug publisher how the rest of the system reads it (`debug_read`).

use std::sync::OnceLock;

use awsd_base::common::naming::PARAMETER_SET_SUFFIX;
use awsd_base::{Error, Logger, Map, Result, Value};
use awsd_model::model::config::{component_parameter_sets, SystemConfig};
use awsd_model::model::fields;
use awsd_model::model::namespace::{node_group_pattern_matches, node_target_in_scope};
use awsd_model::parser::data_validator::{entity_name_decode, entity_name_decode_value, split_package_qualifier};
use awsd_model::registry::config_registry::ConfigRegistry;
use awsd_model::subsystem::system::ComponentSubsystemFiles;
use indexmap::IndexMap;
use regex::Regex;

use crate::builder::instances::instances::Instance;
use crate::builder::parameters::debug_switch::debug_read;
use crate::builder::parameters::parameter_resolver::ParameterResolver;

static LOGGER: Logger = Logger::new("autoware_system_designer.builder.component_subsystems");

/// Sections of a subsystem file holding its interface, in the order they are written.
const INTERFACE_SECTIONS: [&str; 4] = ["subscribers", "clients", "publishers", "servers"];

/// A subsystem name, as a match of `SUBSYSTEM_NAME_PATTERN` from the start of a text reads it: the end may be
/// before a final line break.
fn subsystem_name_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"^[a-z][a-z0-9_]*\n?\z").expect("pattern"))
}

/// The nodes at and below an instance, an instance before its children.
fn iter_nodes(instance: &Instance) -> Vec<Instance> {
    let mut nodes = Vec::new();
    fn collect(instance: &Instance, nodes: &mut Vec<Instance>) {
        if instance.is_entity_type("node") {
            nodes.push(instance.clone());
        }
        for child in instance.child_instances() {
            collect(&child, nodes);
        }
    }
    collect(instance, &mut nodes);
    nodes
}

/// Whether a parameter set entry applies to a node of the component, as the build applies it.
fn entry_reaches(component: &Instance, node_target: &Value, check_namespace: bool) -> bool {
    let Value::Str(target) = node_target else {
        return false;
    };
    if check_namespace && !node_target_in_scope(node_target, &component.resolved_path()) {
        return false;
    }
    !component.parameter_manager().find_matching_nodes(target).is_empty()
}

/// Reference a subsystem file names an entity by.
///
/// The subsystem file resolves a bare reference in the deployment package; a bare reference the system holds in
/// a design of another package is qualified with the package of the definition the system resolved.
fn subsystem_reference(
    reference: &str,
    resolved_package: Option<&str>,
    referrer_package: Option<&str>,
    deployment_package: Option<&str>,
) -> String {
    let Some(resolved_package) = resolved_package.filter(|package| !package.is_empty()) else {
        return reference.to_string();
    };
    if split_package_qualifier(reference).0.is_some() {
        return reference.to_string();
    }
    if referrer_package.is_none() || referrer_package == deployment_package {
        return reference.to_string();
    }
    format!("{resolved_package}/{reference}")
}

/// `name`, numbered when it is used: sets of one name may come from several packages.
fn unused_name(name: &str, used: &IndexMap<String, Map>) -> String {
    if !used.contains_key(name) {
        return name.to_string();
    }
    let mut number = 2;
    while used.contains_key(&format!("{name}_{number}")) {
        number += 1;
    }
    format!("{name}_{number}")
}

/// Reference a component subsystem names for a parameter set, and the narrowed set when it is a new one.
///
/// A set reaching no node of another component is named as it is. A set that also reaches other components is
/// narrowed to the entries of this one under `narrowed_name`; a set reaching the component with no entry is left
/// out.
fn narrowed_parameter_set(
    system_instance: &Instance,
    component: &Instance,
    reference: &Value,
    config_registry: &ConfigRegistry,
    check_namespace: bool,
    narrowed_name: &str,
    referrer_package: Option<&str>,
) -> Result<(Option<String>, Option<Map>)> {
    let (qualified_name, _) = entity_name_decode_value(reference)?;
    let config = config_registry.get_parameter_set(&qualified_name, referrer_package)?;
    let Some(config) = config.as_parameter_set() else {
        return Err(Error::unexpected(format!("'{qualified_name}' is no parameter set")));
    };
    let entries: Vec<Value> = if config.parameters.truthy() {
        fields::iterate(&config.parameters)?
            .into_iter()
            .filter(Value::is_map)
            .collect()
    } else {
        Vec::new()
    };
    let null = Value::Null;
    let reached: Vec<bool> = entries
        .iter()
        .map(|entry| entry_reaches(component, entry.get("node").unwrap_or(&null), check_namespace))
        .collect();
    let observations = delivered_observations(component, config, &qualified_name, check_namespace)?;
    if !reached.contains(&true) && observations.is_empty() {
        return Ok((None, None));
    }
    let shared = entries.iter().zip(&reached).any(|(entry, kept)| {
        !kept
            && entry
                .get_str("node")
                .is_some_and(|node| !system_instance.parameter_manager().find_matching_nodes(node).is_empty())
    });
    if !shared && !config.observations.truthy() {
        let reference = reference.py_str();
        let named = subsystem_reference(
            &reference,
            config.package.as_deref(),
            referrer_package,
            config_registry.deployment_package_name().as_deref(),
        );
        return Ok((Some(named), None));
    }
    let mut data = Map::new();
    let format_version = if config.config.truthy() {
        fields::get_or_null(&config.config, "autoware_system_design_format")?.clone()
    } else {
        Value::Null
    };
    if format_version.truthy() {
        data.insert("autoware_system_design_format", format_version);
    }
    let name = format!("{narrowed_name}{PARAMETER_SET_SUFFIX}");
    data.insert("name", name.as_str());
    if config.local_variables.truthy() {
        data.insert("local_variables", config.local_variables.clone());
    }
    let mut parameters: Vec<Value> = entries
        .into_iter()
        .zip(&reached)
        .filter(|(_, kept)| **kept)
        .map(|(entry, _)| entry)
        .collect();
    parameters.extend(observations);
    data.insert("parameters", Value::List(parameters));
    Ok((Some(name), Some(data)))
}

/// Entries setting the values the observations of a set delivered to the nodes of the component.
///
/// A selection reads the whole system, which a subsystem build does not hold; the subsystem takes the values it
/// resolved to. An observation another set replaced, or a value dropped, gives none.
fn delivered_observations(
    component: &Instance,
    config: &awsd_model::model::config::ParameterSetConfig,
    qualified_name: &str,
    check_namespace: bool,
) -> Result<Vec<Value>> {
    let set_name = format!("{qualified_name}{PARAMETER_SET_SUFFIX}");
    let mut entries = Vec::new();
    if !config.observations.truthy() {
        return Ok(entries);
    }
    let null = Value::Null;
    for (idx, entry) in fields::iterate(&config.observations)?.iter().enumerate() {
        if !entry.is_map() {
            continue;
        }
        let node_target = entry.get("node").unwrap_or(&null);
        let Value::Str(target) = node_target else {
            continue;
        };
        if !entry_reaches(component, node_target, check_namespace) {
            continue;
        }
        let yaml_path = format!("/observations/{idx}");
        for node in component.parameter_manager().find_matching_nodes(target) {
            let Some(delivery) = node.observation_delivery().filter(Value::truthy) else {
                continue;
            };
            if fields::item(&delivery, "parameter_set")?.as_str() == Some(set_name.as_str())
                && fields::item(&delivery, "yaml_path")?.as_str() == Some(yaml_path.as_str())
            {
                let values = fields::iterate(fields::item(&delivery, "param_values")?)?;
                let mut record = Map::new();
                record.insert("node", node_target.clone());
                record.insert("param_values", Value::List(values));
                entries.push(Value::Map(record));
            }
        }
    }
    Ok(entries)
}

/// Node groups of the system the nodes of the component load into; their containers start outside it.
///
/// A group is named by the path of the container the system starts for it.
fn component_node_groups(
    system_instance: &Instance,
    component: &Instance,
    system_config: &SystemConfig,
) -> Result<Vec<Value>> {
    let paths: Vec<String> = iter_nodes(component)
        .iter()
        .filter(|node| node.launched())
        .map(Instance::path)
        .collect();
    let mut groups = Vec::new();
    if !system_config.node_groups.truthy() {
        return Ok(groups);
    }
    for group in fields::iterate(&system_config.node_groups)? {
        let nodes = match fields::get(&group, "nodes")? {
            Some(nodes) if nodes.truthy() => fields::iterate(nodes)?,
            _ => Vec::new(),
        };
        let patterns: Vec<Value> = nodes
            .into_iter()
            .filter(|pattern| {
                pattern
                    .as_str()
                    .is_some_and(|pattern| paths.iter().any(|path| node_group_pattern_matches(pattern, path)))
            })
            .collect();
        if patterns.is_empty() {
            continue;
        }
        let group_name = fields::item(&group, "name")?;
        let container = group_name.as_str().and_then(|name| system_instance.child(name));
        let name = match container {
            Some(container) => Value::from(container.path()),
            None => group_name.clone(),
        };
        let mut record = Map::new();
        record.insert("name", name);
        record.insert("type", fields::item(&group, "type")?.clone());
        record.insert("external", true);
        record.insert("nodes", Value::List(patterns));
        groups.push(Value::Map(record));
    }
    Ok(groups)
}

/// `debug_read` of a boundary publisher of the component: how the system outside it reads a debug output.
fn component_debug_read(component: &Instance, name: &Value) -> Result<Option<&'static str>> {
    let Some(port) = name.as_str().and_then(|name| component.link_manager().out_port(name)) else {
        return Ok(None);
    };
    if !port.is_debug() {
        return Ok(None);
    }
    let node_port = port
        .get_reference_list()
        .into_iter()
        .next()
        .ok_or_else(|| Error::unexpected_class("IndexError", "list index out of range"))?;
    let publisher = iter_nodes(component)
        .into_iter()
        .find(|node| node.link_manager().out_ports().values().any(|port| *port == node_port));
    Ok(publisher.and_then(|publisher| debug_read(&publisher, &node_port, component)))
}

/// Variables of the system: the declared ones holding a value as written, then the ones its variable files hold.
fn system_variables(system_config: &SystemConfig, package_paths: &IndexMap<String, String>) -> Result<Vec<Value>> {
    let declared_variables = if system_config.variables.truthy() {
        fields::iterate(&system_config.variables)?
    } else {
        Vec::new()
    };
    let mut variables: Vec<Value> = declared_variables
        .iter()
        .filter(|variable| variable.is_map() && variable.get("value").is_some_and(|value| !value.is_null()))
        .cloned()
        .collect();
    if system_config.variable_files.truthy() {
        let resolver = ParameterResolver::new(&Value::List(Vec::new()), package_paths)?;
        resolver.load_system_variables(&Value::List(declared_variables))?;
        let declared: Vec<Value> = resolver.variable_map().keys().cloned().collect();
        resolver.load_system_variable_files(&system_config.variable_files)?;
        for (name, value) in resolver.variable_map().iter() {
            if declared.contains(name) {
                continue;
            }
            let mut record = Map::new();
            record.insert("name", name.clone());
            record.insert("value", value.as_str());
            variables.push(Value::Map(record));
        }
    }
    Ok(variables)
}

/// Subsystem file of each component of a built mode, by component name.
///
/// The parameter sets follow the order the system applies them in: the sets of the component, then the sets of
/// the system.
pub fn component_subsystem_files(
    system_instance: &Instance,
    system_config: &SystemConfig,
    records: &IndexMap<String, Value>,
    config_registry: &ConfigRegistry,
    package_paths: &IndexMap<String, String>,
    mode_key: &str,
) -> Result<IndexMap<String, ComponentSubsystemFiles>> {
    let mut descriptions: IndexMap<Value, Value> = IndexMap::new();
    for argument in system_config.arguments.items() {
        if argument.is_map() {
            descriptions.insert(
                argument.get("name").cloned().unwrap_or(Value::Null),
                argument.get("description").cloned().unwrap_or_else(|| Value::from("")),
            );
        }
    }
    let variables = system_variables(system_config, package_paths)?;
    let deployment_package = config_registry.deployment_package_name();
    let mut files: IndexMap<String, ComponentSubsystemFiles> = IndexMap::new();

    for cfg_component in system_config.components.iter().flatten() {
        let Some(name) = cfg_component.name.as_deref() else {
            if records.contains_key("None") && system_instance.child_named(None).is_some() {
                // The name of a subsystem is matched as a text.
                return Err(Error::unexpected_class(
                    "TypeError",
                    "expected string or bytes-like object, got 'NoneType'",
                ));
            }
            continue;
        };
        let (Some(record), Some(component)) = (records.get(name), system_instance.child(name)) else {
            continue;
        };
        if !subsystem_name_pattern().is_match(name) {
            LOGGER.warning(format!(
                "Component '{name}' gets no subsystem file: a subsystem name is lowercase with underscores"
            ));
            continue;
        }

        let mut result = ComponentSubsystemFiles {
            subsystem: Map::new(),
            parameter_sets: IndexMap::new(),
        };
        let mut references: Vec<Value> = Vec::new();
        let component_package = system_config.declaring_package("components", &Value::from(name));
        let mut applied: Vec<(Value, bool, Option<String>)> = cfg_component
            .parameter_sets
            .iter()
            .map(|reference| (Value::from(reference.as_str()), true, component_package.clone()))
            .collect();
        let mut system_sets = Map::new();
        system_sets.insert("parameter_sets", system_config.parameter_sets.clone());
        for (position, reference) in component_parameter_sets(&Value::Map(system_sets))?
            .into_iter()
            .enumerate()
        {
            let referrer = system_config.declaring_package("parameter_sets", &Value::from(position));
            applied.push((reference, false, referrer));
        }
        for (reference, check_namespace, referrer_package) in &applied {
            let (set_name, _) = match reference {
                Value::Str(text) => entity_name_decode(split_package_qualifier(text).1)?,
                other => entity_name_decode_value(other)?,
            };
            let narrowed_name = unused_name(&format!("{set_name}_{name}_{mode_key}"), &result.parameter_sets);
            let (named, data) = narrowed_parameter_set(
                system_instance,
                &component,
                reference,
                config_registry,
                *check_namespace,
                &narrowed_name,
                referrer_package.as_deref(),
            )?;
            let Some(named) = named else {
                continue;
            };
            references.push(Value::from(named));
            if let Some(data) = data {
                result.parameter_sets.insert(narrowed_name, data);
            }
        }

        let resolved = component.configuration();
        let resolved_package = resolved.as_ref().and_then(|config| config.package.clone());
        let entity = match cfg_component.entity.as_deref() {
            Some(entity) => Value::from(subsystem_reference(
                entity,
                resolved_package.as_deref(),
                component_package.as_deref(),
                deployment_package.as_deref(),
            )),
            None => match resolved_package.as_deref().filter(|package| !package.is_empty()) {
                Some(package)
                    if component_package.is_some() && component_package.as_deref() != deployment_package.as_deref() =>
                {
                    Value::from(format!("{package}/None"))
                }
                _ => Value::Null,
            },
        };
        let mut instance = Map::new();
        instance.insert("name", name);
        instance.insert("entity", entity);
        if cfg_component.path.truthy() {
            instance.insert("path", cfg_component.path.clone());
        }
        if cfg_component.debug {
            instance.insert("debug", true);
        }
        if !references.is_empty() {
            instance.insert("parameter_sets", Value::List(references));
        }

        let mut subsystem = Map::new();
        subsystem.insert("name", name);
        subsystem.insert("instance", instance);
        let mut arguments: Vec<Value> = Vec::new();
        let record_arguments = match fields::get(record, "arguments")? {
            Some(arguments) => fields::iterate(arguments)?,
            None => Vec::new(),
        };
        for argument in &record_arguments {
            let argument_name = fields::item(argument, "name")?;
            let mut entry = Map::new();
            entry.insert("name", argument_name.clone());
            if let Some(description) = descriptions.get(argument_name).filter(|text| text.truthy()) {
                entry.insert("description", description.clone());
            }
            arguments.push(Value::Map(entry));
        }
        if !arguments.is_empty() {
            subsystem.insert("arguments", Value::List(arguments));
        }
        if !variables.is_empty() {
            subsystem.insert("variables", Value::List(variables.clone()));
        }
        if system_config.global_parameters.truthy() {
            subsystem.insert("global_parameters", system_config.global_parameters.clone());
        }
        if system_config.debug_level.truthy() {
            subsystem.insert("debug_level", system_config.debug_level.clone());
        }
        for section in INTERFACE_SECTIONS {
            let Some(ports) = fields::get(record, section)?.filter(|ports| ports.truthy()) else {
                continue;
            };
            let mut entries: Vec<Value> = Vec::new();
            for port in fields::iterate(ports)? {
                let mut entry = Map::new();
                entry.insert("name", fields::item(&port, "name")?.clone());
                entry.insert("topic", fields::item(&port, "topic")?.clone());
                if section == "publishers" {
                    if let Some(read) = component_debug_read(&component, fields::item(&port, "name")?)? {
                        entry.insert("debug_read", read);
                    }
                }
                entries.push(Value::Map(entry));
            }
            subsystem.insert(section, Value::List(entries));
        }
        let node_groups = component_node_groups(system_instance, &component, system_config)?;
        if !node_groups.is_empty() {
            subsystem.insert("node_groups", Value::List(node_groups));
        }
        result.subsystem = subsystem;
        files.insert(name.to_string(), result);
    }
    Ok(files)
}
