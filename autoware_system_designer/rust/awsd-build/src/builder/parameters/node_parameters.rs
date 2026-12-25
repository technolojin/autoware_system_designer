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

//! Parameters a node takes from its own design: declared values, parameter files and their contents.

use std::rc::Rc;

use awsd_base::common::parameter_types::has_substitution as text_has_substitution;
use awsd_base::{format_source, ospath, Error, Logger, Result, SourceLocation, Value};
use awsd_model::model::fields::PyRepr;
use awsd_model::model::parameters::ParameterType;
use awsd_model::parser::yaml_parser::yaml_parser;
use awsd_model::registry::config_registry::ConfigRegistry;

use super::launch_parameters::has_substitution;
use super::param_file::{existing_parameter_file, flatten_parameters, wildcard_parameters};
use super::parameter_manager::ParameterManager;
use super::parameter_paths::path_text;
use super::parameter_resolver::ParameterResolver;
use crate::builder::graph::link_manager::source_from_config;

static LOGGER: Logger = Logger::new("autoware_system_designer.builder.parameters.node_parameters");

/// A declared value of a node resolved against the substitution scope the node inherits.
struct ResolvedParamValue {
    name: String,
    value: Value,
    r#type: Option<String>,
    source: SourceLocation,
}

impl ParameterManager<'_> {
    /// Initialize parameters for node entity during node configuration.
    ///
    /// This method initializes both default parameter_files and default parameters from the node's
    /// configuration file.
    pub fn initialize_node_parameters(&self, config_registry: Option<&ConfigRegistry>) -> Result<()> {
        if !self.instance.is_node() {
            return Ok(());
        }
        let configuration = self.instance.configuration();
        let node_config = configuration.as_ref().and_then(|configuration| configuration.as_node());

        let package_name = node_config.and_then(|node| node.package_name.clone());

        // 1. Resolve param_values first: they are the node's launch-arg scope, so the node's own
        // param files resolve their $(var ...) against them. The scope is a private copy, keeping
        // one node's values out of its siblings' resolution.
        let resolved_param_values = self.resolve_node_param_values()?;
        let mut node_resolver = self.parameter_resolver();
        if !resolved_param_values.is_empty() {
            if let Some(resolver) = &node_resolver {
                let scope = resolver.copy();
                for entry in &resolved_param_values {
                    scope.set_variable(entry.name.as_str(), entry.value.py_str());
                }
                node_resolver = Some(Rc::new(scope));
            }
        }

        // 2. Set default parameter_files from node configuration
        // Use new param_files field, fallback to parameter_files is handled in parser
        if let (Some(configuration), Some(param_files)) =
            (&configuration, node_config.and_then(|node| node.param_files.as_ref()))
        {
            for (idx, cfg_param) in param_files.iter().enumerate() {
                let param_name = &cfg_param.name;
                let mut param_value = cfg_param.path.clone();

                let cfg_source = source_from_config(configuration, Some(&format!("/param_files/{idx}")));

                // Resolve parameter file path if resolver is available
                if let Some(node_resolver) = &node_resolver {
                    param_value = node_resolver.resolve_parameter_file_path(&param_value, Some(&cfg_source));
                }

                // Add to parameter_files list
                self.with_parameter_files_mut(|files| {
                    files.add_parameter_file(
                        param_name,
                        &param_value,
                        None,
                        cfg_param.allow_substs,
                        false,
                        ParameterType::DefaultFile,
                        Some(cfg_source.clone()),
                    );
                });

                // Load individual parameters from this file; node configuration parameter files are defaults
                self.load_parameters_from_file(
                    &param_value,
                    package_name.as_deref(),
                    false,
                    config_registry,
                    None,
                    Some(&cfg_source),
                    node_resolver.as_deref(),
                    cfg_param.allow_substs,
                );
            }
        }

        // 3. Set default parameters from node parameters
        for entry in resolved_param_values {
            self.with_parameters_mut(|parameters| {
                parameters.set_parameter(
                    &entry.name,
                    entry.value,
                    &Value::from(entry.r#type),
                    None,
                    true,
                    // These are default parameters
                    ParameterType::Default,
                    Some(entry.source),
                );
            });
        }
        Ok(())
    }

    /// Resolve the node's param_values against the inherited substitution scope.
    ///
    /// Entries whose value normalizes to None are dropped; the survivors both seed the node's variable scope
    /// and become its DEFAULT parameters.
    fn resolve_node_param_values(&self) -> Result<Vec<ResolvedParamValue>> {
        // Use new param_values field, fallback to parameters is handled in parser
        let Some(configuration) = self.instance.configuration() else {
            return Ok(Vec::new());
        };
        let Some(param_values) = configuration.as_node().and_then(|node| node.param_values.as_ref()) else {
            return Ok(Vec::new());
        };

        let mut resolved = Vec::new();
        for (idx, cfg_param) in param_values.iter().enumerate() {
            let param_name = &cfg_param.name;
            let mut param_value = cfg_param.value.clone();
            let param_type = &cfg_param.r#type;

            let cfg_source = source_from_config(&configuration, Some(&format!("/param_values/{idx}")));

            if param_value.is_null() {
                let listed: Vec<String> = param_values.iter().map(PyRepr::py_repr).collect();
                return Err(Error::parameter_configuration(format!(
                    "param_name or param_value is None. path: {}, param_values: [{}]",
                    self.instance.path(),
                    listed.join(", ")
                )));
            }

            // Resolve parameter value if resolver is available
            if let Some(resolver) = self.parameter_resolver() {
                param_value = resolver.resolve_parameter_value(&param_value, Some(&cfg_source));
            }

            let param_value =
                self.normalize_parameter_value(param_value, &Value::from(param_type.clone()), Some(&cfg_source))?;

            // Only set if a default value is provided
            if param_value.is_null() {
                continue;
            }

            resolved.push(ResolvedParamValue {
                name: param_name.clone(),
                value: param_value,
                r#type: param_type.clone(),
                source: cfg_source,
            });
        }

        Ok(resolved)
    }

    /// Resolve a parameter file path to an existing absolute path (for visualization/template generation).
    ///
    /// This is used for *loading* parameter YAML contents. It intentionally returns None when the path can't be
    /// resolved to an existing absolute file.
    fn resolve_existing_parameter_file_path(
        &self,
        file_path: &str,
        package_name: Option<&str>,
        is_override: bool,
        config_registry: &ConfigRegistry,
        source: Option<&SourceLocation>,
        resolver: Option<&ParameterResolver>,
    ) -> Result<Option<String>> {
        let resolved_path =
            self.resolve_parameter_file_path(file_path, package_name, is_override, Some(config_registry), resolver)?;

        // Only load when resolved to an absolute filesystem path with no remaining substitutions.
        if resolved_path.is_empty() || has_substitution(Some(&resolved_path)) || !ospath::is_abs(&resolved_path) {
            LOGGER.debug(format!(
                "Skipping parameter file load for {file_path}: Could not resolve to absolute path ({resolved_path})"
            ));
            return Ok(None);
        }

        if let Some(existing) = existing_parameter_file(&resolved_path, Some(config_registry)) {
            return Ok(Some(existing));
        }

        LOGGER.warning(format!(
            "Parameter file not found: {resolved_path}{}",
            format_source(source)
        ));
        Ok(None)
    }

    /// Load parameters from a YAML file and add them to the parameter list.
    ///
    /// Without `allow_substs` the values stay as written: a substitution in them is text. A file that cannot be
    /// read is reported as a warning.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn load_parameters_from_file(
        &self,
        file_path: &str,
        package_name: Option<&str>,
        is_override: bool,
        config_registry: Option<&ConfigRegistry>,
        parameter_type: Option<ParameterType>,
        source: Option<&SourceLocation>,
        resolver: Option<&ParameterResolver>,
        allow_substs: bool,
    ) {
        let Some(config_registry) = config_registry else {
            LOGGER.debug(format!(
                "Skipping parameter file load for {}: No config_registry provided",
                path_text(file_path)
            ));
            return;
        };

        let load = || -> Result<()> {
            let Some(existing_path) = self.resolve_existing_parameter_file_path(
                file_path,
                package_name,
                is_override,
                config_registry,
                source,
                resolver,
            )?
            else {
                return Ok(());
            };

            LOGGER.debug(format!("Loading parameters from file: {existing_path}"));
            let data = yaml_parser().load_config(&existing_path)?;
            if !data.truthy() {
                return Ok(());
            }

            let Some(ros_params) = wildcard_parameters(&data).filter(|params| !params.is_empty()) else {
                return Ok(());
            };

            let flattened_params = flatten_parameters(ros_params, "", ".");
            let effective_type = parameter_type.unwrap_or(if is_override {
                ParameterType::OverrideFile
            } else {
                ParameterType::DefaultFile
            });

            if !matches!(
                effective_type,
                ParameterType::DefaultFile | ParameterType::OverrideFile | ParameterType::ModeFile
            ) {
                return Ok(());
            }

            let instance_resolver = self.parameter_resolver();
            let active_resolver = if allow_substs {
                resolver.or(instance_resolver.as_deref())
            } else {
                None
            };
            for (p_name, p_value) in flattened_params.iter() {
                // The file types its values; text holding a substitution is typed once substituted.
                let is_text = p_value
                    .as_str()
                    .is_some_and(|text| !(allow_substs && text_has_substitution(text)));
                let p_value = match active_resolver {
                    Some(active_resolver) => active_resolver.resolve_parameter_value(p_value, source),
                    None => p_value.clone(),
                };
                let data_type = if is_text { Value::from("string") } else { Value::Null };
                self.with_parameters_mut(|parameters| {
                    parameters.set_parameter(
                        &p_name.py_str(),
                        p_value,
                        &data_type,
                        None,
                        allow_substs,
                        effective_type,
                        source.cloned(),
                    );
                });
            }
            Ok(())
        };
        if let Err(error) = load() {
            LOGGER.warning(format!(
                "Failed to load parameters from file {}: {error}{}",
                path_text(file_path),
                format_source(source)
            ));
        }
    }
}
