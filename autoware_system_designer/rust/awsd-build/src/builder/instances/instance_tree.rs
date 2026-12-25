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

//! Construction of the instance tree of a system: its components, the modules and nodes below them, and the
//! parameters, global parameters and node groups the system gives them.

use std::rc::Rc;

use awsd_base::{format_source, pyfmt, Error, ErrorContext, Logger, Map, Result, SourceLocation, Value};
use awsd_model::model::config::{component_parameter_sets, Config};
use awsd_model::model::fields;
use awsd_model::model::namespace::Namespace;
use awsd_model::model::parameters::ParameterType;
use awsd_model::parser::data_validator::entity_name_decode_value;
use awsd_model::registry::config_registry::ConfigRegistry;

use super::instances::Instance;
use super::node_groups::apply_node_groups;
use crate::builder::config::launch_manager::LaunchManager;
use crate::builder::ee_architecture::peripheral_arguments;
use crate::builder::graph::link_manager::source_from_config;
use crate::builder::parameters::global_parameters::apply_global_parameters;
use crate::builder::parameters::parameter_set_applier::{apply_parameter_set, ParameterSetOptions};
use crate::builder::parameters::set_application::SetParameters;

static LOGGER: Logger = Logger::new("autoware_system_designer.builder.instances.instance_tree");

/// Resolve component namespace and full component path; the path of a component without a name and without a
/// path of its own is None, as it holds the missing name.
fn resolve_component_path(
    component_name: Option<&str>,
    raw_path: &Value,
) -> Result<(Vec<String>, Option<Vec<String>>)> {
    let path = match raw_path {
        Value::Str(path) => pyfmt::strip(path),
        other if other.truthy() => {
            return Err(Error::validation(format!(
                "Invalid component path type for '{}': {}",
                component_name.unwrap_or("None"),
                other.py_type_name()
            )))
        }
        _ => "",
    };

    // empty raw_path: place component under root with its name as namespace
    if path.is_empty() {
        return Ok((Vec::new(), component_name.map(|name| vec![name.to_string()])));
    }

    // raw_path is root: place component directly at root
    let resolved_path = Namespace::from_path(path).segments();
    let Some((_, namespace)) = resolved_path.split_last() else {
        return Ok((Vec::new(), Some(Vec::new())));
    };

    // raw_path is not root: remapped component. decompose to namespace and name
    Ok((namespace.to_vec(), Some(resolved_path)))
}

/// Resolve the entity of an instance and build its subtree; `referrer_package` is the package of the design
/// holding the reference.
pub fn set_instances(
    instance: &Instance,
    entity_id: &Value,
    config_registry: &ConfigRegistry,
    referrer_package: Option<&str>,
) -> Result<()> {
    let source = config_source(instance);
    let set = || -> Result<()> {
        let (entity_name, entity_type) = entity_name_decode_value(entity_id)?;
        match entity_type.as_str() {
            "system" => set_system_instances(instance, config_registry),
            "module" => set_module_instances(instance, entity_id, &entity_name, config_registry, referrer_package),
            "node" => set_node_instances(instance, entity_id, &entity_name, config_registry, referrer_package),
            _ => Ok(()),
        }
    };
    set().context(
        || format!("setting instances for {}", entity_id.py_str()),
        source.as_ref(),
    )
}

fn config_source(instance: &Instance) -> Option<SourceLocation> {
    instance
        .configuration()
        .map(|configuration| SourceLocation::of(None, Some(&configuration.file_path), None))
}

/// The design file of a configuration, as `str(path)` gives it.
fn file_text(configuration: &Config) -> String {
    configuration.file_path.display().to_string()
}

/// The configuration of an instance that has been given one.
fn configuration_of(instance: &Instance, attribute: &str) -> Result<Rc<Config>> {
    instance.configuration().ok_or_else(|| {
        Error::unexpected_class(
            "AttributeError",
            format!("'NoneType' object has no attribute '{attribute}'"),
        )
    })
}

/// Set instances for system entity type.
///
/// Creates component instances from the system configuration.
pub fn set_system_instances(instance: &Instance, config_registry: &ConfigRegistry) -> Result<()> {
    let configuration = configuration_of(instance, "components")?;
    instance.set_source_file(Some(file_text(&configuration)));

    let Some(components_to_instantiate) = configuration.components() else {
        return Err(Error::unexpected_class(
            "TypeError",
            "'NoneType' object is not iterable",
        ));
    };

    // First pass: create all component instances
    for cfg_component in components_to_instantiate {
        let compute_unit_name = cfg_component.compute_unit.as_deref();
        let entity_id = Value::from(cfg_component.entity.clone());
        // a component of a mode can be declared without a name
        let declared_name = cfg_component.name.as_deref();
        let instance_name = declared_name.unwrap_or("None");
        let (namespace, resolved_path) = resolve_component_path(declared_name, &cfg_component.path)?;

        // create instance
        let child_instance = create_child_instance(declared_name, compute_unit_name, &namespace, instance, 0)?;
        if let Some(resolved_path) = &resolved_path {
            child_instance.set_resolved_path(resolved_path);
        }
        child_instance.set_debug(cfg_component.debug);

        let referrer = configuration.declaring_package("components", &Value::from(cfg_component.name.clone()));
        let outcome = set_instances(&child_instance, &entity_id, config_registry, referrer.as_deref()).context(
            || format!("setting component instance '{instance_name}'"),
            config_source(instance).as_ref(),
        );
        // a failed child is kept visible for debugging
        instance.insert_child_named(declared_name, child_instance.clone());
        outcome?;

        LOGGER.debug(format!(
            "System instance '{}' added component '{instance_name}' (uid={})",
            instance.path(),
            child_instance.try_unique_id()?
        ));
    }

    // Apply system-level parameter sets
    let parameter_sets_to_apply = configuration.parameter_sets();
    if parameter_sets_to_apply.truthy() {
        let count = if parameter_sets_to_apply.is_str() {
            1
        } else {
            fields::length(parameter_sets_to_apply)?
        };
        LOGGER.info(format!("Applying {count} system-level parameter set(s)"));

        // Apply to self (root), disabling namespace check to allow global parameters
        let mut holder = Map::new();
        holder.insert("parameter_sets", parameter_sets_to_apply.clone());
        let references = component_parameter_sets(&Value::Map(holder))?;
        for (position, reference) in references.iter().enumerate() {
            let referrer = configuration.declaring_package("parameter_sets", &Value::Int(position as i64));
            apply_parameter_set(
                instance,
                instance,
                std::slice::from_ref(reference),
                config_registry,
                ParameterSetOptions {
                    check_namespace: false,
                    file_parameter_type: ParameterType::ModeFile,
                    direct_parameter_type: ParameterType::Mode,
                    referrer_package: referrer.as_deref(),
                },
            )?;
        }
    }

    // Second pass: apply parameter sets after all instances are created
    // This ensures that parameter_sets can target nodes across different components
    for cfg_component in components_to_instantiate {
        let name = cfg_component.name.as_deref();
        let Some(child_instance) = instance.child_named(name) else {
            return Err(Error::unexpected_class(
                "KeyError",
                Value::from(cfg_component.name.clone()).py_repr(),
            ));
        };
        let parameter_sets: Vec<Value> = cfg_component.parameter_sets.iter().cloned().map(Value::Str).collect();
        let referrer = configuration.declaring_package("components", &Value::from(cfg_component.name.clone()));
        apply_parameter_set(
            instance,
            &child_instance,
            &parameter_sets,
            config_registry,
            ParameterSetOptions {
                referrer_package: referrer.as_deref(),
                ..ParameterSetOptions::default()
            },
        )?;
    }

    // Third pass: node parameters an E/E architecture gives, bound at launch by their system arguments.
    apply_peripheral_parameters(instance, config_registry)?;

    // Fourth pass: global parameters of the system, given to every node at the lowest priority.
    apply_global_parameters(instance, config_registry)?;

    // Fifth pass: set node groups.
    apply_node_groups(instance)
}

/// Set each node parameter a peripheral takes from the E/E architecture to its system argument.
pub fn apply_peripheral_parameters(instance: &Instance, config_registry: &ConfigRegistry) -> Result<()> {
    let Some(configuration) = instance.configuration() else {
        return Ok(());
    };
    for entry in peripheral_arguments(configuration.peripherals())? {
        let source = source_from_config(&configuration, Some("/peripherals"));
        if entry.nodes.is_empty() {
            LOGGER.warning(format!(
                "Peripheral '{}' gives parameter '{}' and names no node{}",
                entry.peripheral,
                entry.parameter,
                format_source(Some(&source))
            ));
            continue;
        }
        for node in &entry.nodes {
            if instance.parameter_manager().find_matching_nodes(node).is_empty() {
                LOGGER.info(format!(
                    "Peripheral '{}': node '{node}' is not in this mode",
                    entry.peripheral
                ));
                continue;
            }
            let mut value = Map::new();
            value.insert("name", entry.parameter.clone());
            value.insert("type", "string");
            value.insert("value", format!("$(var {})", entry.argument));
            let param_values = [Value::Map(value)];
            let sources = [source.clone()];
            let outcome = instance.parameter_manager().apply_node_parameters(
                node,
                &SetParameters {
                    config_registry: Some(config_registry),
                    direct_parameter_type: ParameterType::Mode,
                    parameter_sources: &sources,
                    ..SetParameters::new(&[], &param_values)
                },
                Some(&source),
            );
            if let Err(exc) = outcome {
                LOGGER.warning(format!(
                    "Peripheral '{}': parameter '{}' of node '{node}' is not set from the E/E architecture: {exc}",
                    entry.peripheral, entry.parameter
                ));
            }
        }
    }
    Ok(())
}

/// Set instances for module entity type.
pub fn set_module_instances(
    instance: &Instance,
    entity_id: &Value,
    entity_name: &str,
    config_registry: &ConfigRegistry,
    referrer_package: Option<&str>,
) -> Result<()> {
    LOGGER.info(format!(
        "Setting module entity {} for instance {}",
        entity_id.py_str(),
        instance.try_path()?
    ));
    let configuration = config_registry.get_module(entity_name, referrer_package)?;
    let source_file = file_text(&configuration);
    instance.set_configuration(Some(configuration));
    instance.set_source_file(Some(source_file.clone()));
    instance.set_entity_type("module");

    // A module is identified by its design file: one entity can be referenced under several spellings.
    let module_id = if source_file.is_empty() {
        entity_id.py_str()
    } else {
        source_file
    };
    let mut parent_module_list = instance.parent_module_list();
    if parent_module_list.contains(&module_id) {
        return Err(Error::validation(format!(
            "Config is already set: {}, avoid circular reference",
            entity_id.py_str()
        )));
    }
    parent_module_list.push(module_id);
    instance.set_parent_module_list(parent_module_list);

    // set children
    create_module_children(instance, config_registry)?;

    // run the module configuration
    run_module_configuration(instance)
}

/// Set instances for node entity type.
pub fn set_node_instances(
    instance: &Instance,
    entity_id: &Value,
    entity_name: &str,
    config_registry: &ConfigRegistry,
    referrer_package: Option<&str>,
) -> Result<()> {
    LOGGER.info(format!(
        "Setting node entity {} for instance {}",
        entity_id.py_str(),
        instance.try_path()?
    ));
    let configuration = config_registry.get_node(entity_name, referrer_package)?;
    instance.set_configuration(Some(Rc::clone(&configuration)));
    instance.set_source_file(Some(file_text(&configuration)));
    instance.set_entity_type("node");
    let Some(node_config) = configuration.as_node() else {
        return Err(Error::unexpected_class(
            "AttributeError",
            format!("'{}' object has no attribute 'debug'", configuration.class_name()),
        ));
    };
    instance.set_debug(instance.debug() || node_config.debug);
    instance.set_launch_manager(Some(LaunchManager::from_config(node_config)));

    // run the node configuration
    run_node_configuration(instance, config_registry)
}

/// Create child instances for module entities.
pub fn create_module_children(instance: &Instance, config_registry: &ConfigRegistry) -> Result<()> {
    let configuration = configuration_of(instance, "instances")?;
    for cfg_node in fields::iterate(configuration.instances())? {
        // check if cfg_node has 'name' and 'entity'
        if !fields::contains(&cfg_node, "name")? || !fields::contains(&cfg_node, "entity")? {
            return Err(Error::validation(format!(
                "Module instance configuration must have 'name' and 'entity' fields, at {}",
                file_text(&configuration)
            )));
        }

        let child_name = fields::get_or_null(&cfg_node, "name")?;
        let Value::Str(child_name) = child_name else {
            return Err(Error::unexpected_class(
                "AttributeError",
                format!("'{}' object has no attribute 'split'", child_name.py_type_name()),
            ));
        };
        let mut name_parts: Vec<&str> = child_name.split('/').collect();
        let actual_name = name_parts.pop().unwrap_or_default();
        let effective_ns = instance.resolved_path().joined(&name_parts);
        let child_instance = create_child_instance(
            Some(actual_name),
            instance.compute_unit().as_deref(),
            &effective_ns,
            instance,
            1,
        )?;
        child_instance.set_parent_module_list(instance.parent_module_list());
        child_instance.set_debug(instance.debug() || matches!(cfg_node.get("debug"), Some(Value::Bool(true))));

        // recursive call of set_instances
        let referrer = configuration.declaring_package("instances", &Value::from(child_name.as_str()));
        let outcome = set_instances(
            &child_instance,
            fields::get_or_null(&cfg_node, "entity")?,
            config_registry,
            referrer.as_deref(),
        )
        .context(
            || format!("setting child instance '{child_name}'"),
            config_source(instance).as_ref(),
        );
        // a failed child is kept visible for debugging
        instance.insert_child(child_name, child_instance);
        outcome?;
    }
    Ok(())
}

pub fn run_module_configuration(instance: &Instance) -> Result<()> {
    if !instance.is_entity_type("module") {
        return Err(Error::validation(format!(
            "run_module_configuration is only supported for module, at {}",
            file_text(configuration_of(instance, "file_path")?.as_ref())
        )));
    }

    // link the children; the links create the module's boundary ports
    instance.link_manager().set_links()?;

    // log module configuration
    instance.link_manager().log_module_configuration();
    Ok(())
}

pub fn run_node_configuration(instance: &Instance, config_registry: &ConfigRegistry) -> Result<()> {
    if !instance.is_node() {
        return Err(Error::validation(format!(
            "run_node_configuration is only supported for node, at {}",
            file_text(configuration_of(instance, "file_path")?.as_ref())
        )));
    }

    // set ports
    instance.link_manager().initialize_node_ports()?;

    // Initialize node parameters; processes are built once the tree's parameters are final
    instance
        .parameter_manager()
        .initialize_node_parameters(Some(config_registry))
}

fn create_child_instance<S: AsRef<str>>(
    name: Option<&str>,
    compute_unit: Option<&str>,
    namespace: &[S],
    parent_instance: &Instance,
    layer_delta: i64,
) -> Result<Instance> {
    let child_instance = Instance::new_named(name, compute_unit, namespace, parent_instance.layer() + layer_delta)?;
    child_instance.set_parent(parent_instance);
    // parameter resolver propagation
    if let Some(resolver) = parent_instance.parameter_resolver() {
        child_instance.set_parameter_resolver(Some(resolver));
    }

    Ok(child_instance)
}
