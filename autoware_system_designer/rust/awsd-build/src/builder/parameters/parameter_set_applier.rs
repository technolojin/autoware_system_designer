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

//! Application of the parameter sets a component or a system references to the nodes they target.

use std::rc::Rc;

use awsd_base::common::parameter_types::scalar_text;
use awsd_base::{format_source, Error, ErrorContext, Logger, Map, Result, Value};
use awsd_model::model::fields;
use awsd_model::model::namespace::node_target_in_scope;
use awsd_model::model::parameters::ParameterType;
use awsd_model::parser::data_validator::entity_name_decode_value;
use awsd_model::registry::config_registry::ConfigRegistry;
use indexmap::IndexMap;

use super::set_application::SetParameters;
use crate::builder::graph::link_manager::source_from_config;
use crate::builder::instances::instances::Instance;
use crate::builder::observations::record_observations;

static LOGGER: Logger = Logger::new("autoware_system_designer.builder.parameters.parameter_set_applier");

/// Node entry of a parameter set.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ParameterSetEntry {
    pub parameter_set: String,
    pub node: String,
    /// Location of the entry, as a message prints it.
    pub source: String,
}

/// Report the parameter set entries without a target node.
pub fn warn_unmatched_entries(entry_matches: &IndexMap<ParameterSetEntry, bool>) {
    for (entry, matched) in entry_matches {
        if !matched {
            LOGGER.warning(format!(
                "Parameter set '{}': no node matches '{}'{}",
                entry.parameter_set, entry.node, entry.source
            ));
        }
    }
}

/// How the parameter sets of one reference list are applied.
#[derive(Clone, Copy, Debug)]
pub struct ParameterSetOptions<'a> {
    /// Whether only the nodes under the target instance take the parameters.
    pub check_namespace: bool,
    pub file_parameter_type: ParameterType,
    pub direct_parameter_type: ParameterType,
    /// Package of the design holding the references; the package of the owner without one.
    pub referrer_package: Option<&'a str>,
}

impl Default for ParameterSetOptions<'_> {
    fn default() -> Self {
        ParameterSetOptions {
            check_namespace: true,
            file_parameter_type: ParameterType::OverrideFile,
            direct_parameter_type: ParameterType::Override,
            referrer_package: None,
        }
    }
}

/// Apply parameter set(s) to an instance using direct node targeting.
///
/// The sets are applied in the listed order, so a later set overwrites an earlier one.
///
/// Only applies parameters to nodes that are descendants of the given instance. Whether each entry of the sets
/// has a target node is collected in the parameter set entries of `owner_instance`.
pub fn apply_parameter_set(
    owner_instance: &Instance,
    target_instance: &Instance,
    parameter_sets: &[Value],
    config_registry: &ConfigRegistry,
    options: ParameterSetOptions<'_>,
) -> Result<()> {
    let mut referrer_package = options.referrer_package.map(str::to_string);
    for param_set_id in parameter_sets {
        apply_one(
            owner_instance,
            target_instance,
            param_set_id,
            config_registry,
            &options,
            &mut referrer_package,
        )
        .context(
            || {
                format!(
                    "applying parameter set '{}' to instance '{}'",
                    param_set_id.py_str(),
                    target_instance.name()
                )
            },
            None,
        )?;
    }
    Ok(())
}

/// The text of a node target; a target that is no text cannot be searched for.
fn target_text(node: &Value) -> Result<&str> {
    match node {
        Value::Str(text) => Ok(text),
        other => Err(Error::unexpected_class(
            "TypeError",
            format!("argument of type '{}' is not iterable", other.py_type_name()),
        )),
    }
}

fn apply_one(
    owner_instance: &Instance,
    target_instance: &Instance,
    param_set_id: &Value,
    config_registry: &ConfigRegistry,
    options: &ParameterSetOptions<'_>,
    referrer_package: &mut Option<String>,
) -> Result<()> {
    let owner_config = owner_instance.configuration();
    let (param_set_name, entity_type) = entity_name_decode_value(param_set_id)?;
    if entity_type != "parameter_set" {
        let file_path = owner_config
            .as_ref()
            .map(|config| config.file_path.display().to_string())
            .ok_or_else(|| {
                Error::unexpected_class("AttributeError", "'NoneType' object has no attribute 'file_path'")
            })?;
        return Err(Error::validation(format!(
            "Invalid parameter set type: {entity_type}, at {file_path}"
        )));
    }

    if referrer_package.is_none() {
        if let Some(owner_config) = &owner_config {
            *referrer_package = owner_config.package.clone();
        }
    }
    let config = config_registry.get_parameter_set(&param_set_name, referrer_package.as_deref())?;
    let Some(cfg_param_set) = config.as_parameter_set() else {
        return Err(Error::unexpected_class(
            "AttributeError",
            format!("'{}' object has no attribute 'parameters'", config.class_name()),
        ));
    };

    // Whether a node path lies under the instance the set is applied to.
    let scope = target_instance.resolved_path();
    let in_scope = |node_path: &Value| node_target_in_scope(node_path, &scope);

    LOGGER.info(format!(
        "Applying parameter set '{param_set_name}' to component '{}'",
        target_instance.name()
    ));

    // Substitution scope of this set: its local variables and the values it applies stay inside it.
    let resolver_to_use = match owner_instance.parameter_resolver() {
        Some(resolver) => {
            let scope = resolver.copy();
            if cfg_param_set.local_variables.truthy() {
                for (lv_idx, lv) in fields::iterate(&cfg_param_set.local_variables)?.iter().enumerate() {
                    let (Some(name), Some(value)) = (lv.get("name"), lv.get("value")) else {
                        continue;
                    };
                    let lv_source = source_from_config(&config, Some(&format!("/local_variables/{lv_idx}")));
                    let value = scope.resolve_parameter_value(value, Some(&lv_source));
                    scope.set_variable(name.clone(), scalar_text(&value));
                }
            }
            Some(Rc::new(scope))
        }
        None => None,
    };

    for (node_idx, param_config) in fields::iterate(&cfg_param_set.parameters)?.iter().enumerate() {
        let Some(node_namespace) = param_config.as_map().and_then(|_| param_config.get("node")) else {
            continue;
        };
        let node_source = source_from_config(&config, Some(&format!("/parameters/{node_idx}/node")));

        let entry = ParameterSetEntry {
            parameter_set: param_set_name.clone(),
            node: node_namespace.py_str(),
            source: format_source(Some(&node_source)),
        };
        owner_instance.with_mut(|inner| {
            inner.parameter_set_entries.entry(entry.clone()).or_insert(false);
        });

        // Only apply if the target node or wildcard prefix is under this component's namespace
        if options.check_namespace && !in_scope(node_namespace) {
            LOGGER.debug(format!(
                "Parameter set '{param_set_name}' skip node '{}' (component path '{}')",
                node_namespace.py_str(),
                target_instance.path()
            ));
            continue;
        }
        let node_path = target_text(node_namespace)?;

        // Pre-check: verify the target node actually exists in this
        // component's instance subtree.
        if target_instance
            .parameter_manager()
            .find_matching_nodes(node_path)
            .is_empty()
        {
            LOGGER.debug(format!(
                "Parameter set '{param_set_name}' skip node '{node_path}' (not in '{}' subtree)",
                target_instance.name()
            ));
            continue;
        }

        owner_instance.with_mut(|inner| {
            inner.parameter_set_entries.insert(entry, true);
        });

        let or_empty = |value: Option<&Value>| -> Result<Vec<Value>> {
            match value {
                Some(value) if value.truthy() => Ok(fields::iterate(value)?),
                _ => Ok(Vec::new()),
            }
        };
        let param_files_raw = or_empty(param_config.get("param_files"))?;
        let param_values_raw = or_empty(param_config.get("param_values"))?;

        // Resolve + validate parameter_files with per-entry source context
        let mut param_files = Vec::new();
        let mut parameter_file_sources = Vec::new();
        for (pf_idx, pf) in param_files_raw.iter().enumerate() {
            let Value::Map(pf) = pf else {
                LOGGER.warning(format!(
                    "Invalid param_files format in parameter set '{param_set_name}': {}{}",
                    pf.py_str(),
                    format_source(Some(&node_source))
                ));
                continue;
            };
            let pf_source = source_from_config(&config, Some(&format!("/parameters/{node_idx}/param_files/{pf_idx}")));
            let mut resolved_mapping = Map::new();
            for (param_name, file_path) in pf.iter() {
                let resolved = match (&resolver_to_use, file_path) {
                    (Some(resolver), Value::Str(file_path)) => {
                        Value::Str(resolver.resolve_parameter_file_path(file_path, Some(&pf_source)))
                    }
                    _ => file_path.clone(),
                };
                resolved_mapping.insert(param_name.clone(), resolved);
            }
            param_files.push(Value::Map(resolved_mapping));
            parameter_file_sources.push(pf_source);
        }

        // Resolve parameters with per-entry source context
        let mut param_values = Vec::new();
        let mut parameter_sources = Vec::new();
        for (p_idx, p) in param_values_raw.iter().enumerate() {
            let Value::Map(p) = p else {
                continue;
            };
            let p_source = source_from_config(&config, Some(&format!("/parameters/{node_idx}/param_values/{p_idx}")));
            let mut resolved_p = p.clone();
            if let Some(resolver) = &resolver_to_use {
                if let Some(value) = p.get("value") {
                    let value = resolver.resolve_parameter_value(value, Some(&p_source));
                    if let Some(name) = p.get("name") {
                        resolver.set_variable(name.clone(), scalar_text(&value));
                    }
                    resolved_p.insert("value", value);
                }
            }
            param_values.push(Value::Map(resolved_p));
            parameter_sources.push(p_source);
        }

        // Apply parameters directly to the target node
        target_instance.parameter_manager().apply_node_parameters(
            node_path,
            &SetParameters {
                param_files: &param_files,
                param_values: &param_values,
                config_registry: Some(config_registry),
                file_parameter_type: options.file_parameter_type,
                direct_parameter_type: options.direct_parameter_type,
                parameter_file_sources: &parameter_file_sources,
                parameter_sources: &parameter_sources,
                resolver: resolver_to_use.clone(),
                resolved: resolver_to_use.is_some(),
            },
            Some(&node_source),
        )?;
        LOGGER.debug(format!(
            "Applied parameters to node '{node_path}' from set '{param_set_name}' files={} configs={}",
            param_files.len(),
            param_values.len()
        ));
    }

    record_observations(
        target_instance,
        &config,
        &param_set_name,
        options.direct_parameter_type,
        options.check_namespace,
    )
}
