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

//! Global parameters of a system: values every node receives at the lowest priority.
//!
//! A designed node holds them as GLOBAL parameters. A launch-file node holds them apart from its launch
//! arguments; its launcher sets them on the nodes the launch file starts.

use awsd_base::common::naming::GLOBAL_PARAMETER_LOADER_PACKAGE;
use awsd_base::common::parameter_types::{coerce_numeric_value, normalize_type_name};
use awsd_base::{format_source, ospath, Error, ErrorContext, Logger, Map, Result, SourceLocation, Value};
use awsd_model::model::config::Config;
use awsd_model::model::execution::LaunchState;
use awsd_model::model::fields;
use awsd_model::model::parameters::{canonical_parameter_type, Parameter, ParameterType};
use awsd_model::parser::yaml_parser::yaml_parser;
use awsd_model::registry::config_registry::ConfigRegistry;
use indexmap::IndexMap;

use super::param_file::{existing_parameter_file, flatten_parameters, wildcard_parameters};
use super::parameter_paths::numeric_error;
use crate::builder::graph::link_manager::source_from_config;
use crate::builder::instances::instances::Instance;

static LOGGER: Logger = Logger::new("autoware_system_designer.builder.parameters.global_parameters");

/// A declared global parameter with its resolved value.
struct GlobalParameter {
    name: Value,
    value: Value,
    r#type: Option<String>,
    source: SourceLocation,
}

/// Give every node under a system instance the system's global parameters.
pub fn apply_global_parameters(instance: &Instance, config_registry: &ConfigRegistry) -> Result<()> {
    let Some(configuration) = instance.configuration() else {
        return Ok(());
    };
    let Some(declared) = configuration
        .as_system()
        .map(|system| &system.global_parameters)
        .filter(|declared| declared.truthy())
    else {
        return Ok(());
    };

    let parameters = resolve_global_parameters(instance, &configuration, declared, config_registry)
        .context(|| "applying global parameters".to_string(), None)?;
    if parameters.is_empty() {
        return Ok(());
    }

    // Exported once as the global parameters of the system.
    instance.set_global_parameters(
        parameters
            .iter()
            .map(|p| {
                let mut parameter = Parameter::new(p.name.py_str(), p.value.clone(), &Value::from(p.r#type.clone()));
                parameter.parameter_type = ParameterType::Global;
                parameter.source = Some(p.source.clone());
                parameter
            })
            .collect(),
    );
    let mut nodes = Vec::new();
    iter_nodes(instance, &mut nodes);
    reject_global_parameter_loaders(&configuration, &nodes)?;
    LOGGER.info(format!(
        "Applying {} global parameter(s) to {} node(s)",
        parameters.len(),
        nodes.len()
    ));
    for node in &nodes {
        let is_launch_file = node
            .launch_manager()
            .is_some_and(|manager| manager.launch_config.launch_state == LaunchState::Ros2LaunchFile);
        if is_launch_file {
            let records: Vec<Value> = parameters
                .iter()
                .map(|p| {
                    let mut record = Map::new();
                    record.insert("name", p.name.clone());
                    record.insert("value", p.value.clone());
                    record.insert("type", p.r#type.clone());
                    Value::Map(record)
                })
                .collect();
            node.with_launch_manager_mut(|manager| manager.global_parameters = records);
            continue;
        }
        for p in &parameters {
            node.parameter_manager().with_parameters_mut(|list| {
                list.set_parameter(
                    &p.name.py_str(),
                    p.value.clone(),
                    &Value::from(p.r#type.clone()),
                    None,
                    true,
                    ParameterType::Global,
                    Some(p.source.clone()),
                );
            });
        }
    }
    Ok(())
}

/// Reject a loader node: its parameters reach only the nodes sharing its launch scope, which the scoped global
/// parameters of a launch-file node break.
fn reject_global_parameter_loaders(configuration: &Config, nodes: &[Instance]) -> Result<()> {
    let loaders: Vec<String> = nodes
        .iter()
        .filter(|node| {
            node.launch_manager()
                .is_some_and(|manager| manager.package_name() == GLOBAL_PARAMETER_LOADER_PACKAGE)
        })
        .map(Instance::path)
        .collect();
    if !loaders.is_empty() {
        let source = source_from_config(configuration, Some("/global_parameters"));
        return Err(Error::validation(format!(
            "A system declaring global_parameters must not launch {GLOBAL_PARAMETER_LOADER_PACKAGE}; declare its \
             parameter files under global_parameters instead: {}{}",
            loaders.join(", "),
            format_source(Some(&source))
        )));
    }
    Ok(())
}

fn iter_nodes(instance: &Instance, nodes: &mut Vec<Instance>) {
    if instance.is_node() && instance.launch_manager().is_some() {
        nodes.push(instance.clone());
    }
    for child in instance.child_instances() {
        iter_nodes(&child, nodes);
    }
}

/// Declared global parameters by name: the values of the files in order, then the direct values.
fn resolve_global_parameters(
    instance: &Instance,
    configuration: &Config,
    declared: &Value,
    config_registry: &ConfigRegistry,
) -> Result<Vec<GlobalParameter>> {
    let resolver = instance.parameter_resolver();
    let mut merged: IndexMap<Value, GlobalParameter> = IndexMap::new();
    let listed = |key: &str| -> Result<Vec<Value>> {
        let value = fields::get_or_null(declared, key)?;
        if value.truthy() {
            Ok(fields::iterate(value)?)
        } else {
            Ok(Vec::new())
        }
    };

    for (idx, path) in listed("param_files")?.iter().enumerate() {
        let source = source_from_config(configuration, Some(&format!("/global_parameters/param_files/{idx}")));
        let resolved = match (&resolver, path) {
            (Some(resolver), Value::Str(path)) => resolver.resolve_parameter_file_path(path, Some(&source)),
            (None, Value::Str(path)) => path.clone(),
            _ => {
                return Err(Error::unexpected_class(
                    "TypeError",
                    format!("expected str, bytes or os.PathLike object, not {}", path.py_type_name()),
                ))
            }
        };
        if !ospath::is_abs(&resolved) || resolved.contains("$(") {
            return Err(Error::parameter_configuration(format!(
                "Global parameter file is not resolved at build time: {resolved}{}",
                format_source(Some(&source))
            )));
        }
        let Some(resolved) = existing_parameter_file(&resolved, Some(config_registry)) else {
            return Err(Error::parameter_configuration(format!(
                "Global parameter file not found: {resolved}{}",
                format_source(Some(&source))
            )));
        };
        config_registry.record_file(&resolved);
        let data = yaml_parser().load_config(&resolved)?;
        let Some(ros_parameters) = wildcard_parameters(&data) else {
            return Err(Error::parameter_configuration(format!(
                "Global parameter file has no '/**' ros__parameters: {resolved}{}",
                format_source(Some(&source))
            )));
        };
        for (name, value) in flatten_parameters(ros_parameters, "", ".").iter() {
            let value = match &resolver {
                Some(resolver) => resolver.resolve_parameter_value(value, Some(&source)),
                None => value.clone(),
            };
            let r#type = canonical_parameter_type(&Value::Null, &value);
            merged.insert(
                name.clone(),
                GlobalParameter {
                    name: name.clone(),
                    value,
                    r#type,
                    source: source.clone(),
                },
            );
        }
    }

    for (idx, entry) in listed("param_values")?.iter().enumerate() {
        let source = source_from_config(configuration, Some(&format!("/global_parameters/param_values/{idx}")));
        let name = entry
            .as_map()
            .and_then(|_| entry.get("name"))
            .filter(|name| name.truthy());
        let value = entry.get("value").filter(|value| !value.is_null());
        let (Some(name), Some(value)) = (name, value) else {
            return Err(Error::parameter_configuration(format!(
                "Global parameter needs 'name' and 'value'{}",
                format_source(Some(&source))
            )));
        };
        let mut value = match &resolver {
            Some(resolver) => resolver.resolve_parameter_value(value, Some(&source)),
            None => value.clone(),
        };
        let declared_type = entry.get("type").cloned().unwrap_or(Value::Null);
        if let Some(type_name) = normalize_type_name(&declared_type).filter(|type_name| !type_name.is_empty()) {
            value =
                coerce_numeric_value(&value, Some(&type_name)).map_err(|error| numeric_error(error, Some(&source)))?;
        }
        let r#type = canonical_parameter_type(&declared_type, &value);
        merged.insert(
            name.clone(),
            GlobalParameter {
                name: name.clone(),
                value,
                r#type,
                source,
            },
        );
    }

    Ok(merged.into_values().collect())
}
