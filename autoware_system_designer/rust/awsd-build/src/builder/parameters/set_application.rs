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

//! Application of parameter set entries to the nodes they target.

use std::rc::Rc;

use awsd_base::{format_source, Logger, Result, SourceLocation, Value};
use awsd_model::model::namespace::{
    has_path_wildcard, is_root_namespace, namespace_path_is_descendant, namespace_paths_equal,
    node_group_pattern_matches, resolve_common_namespace_from_paths,
};
use awsd_model::model::parameters::ParameterType;
use awsd_model::registry::config_registry::ConfigRegistry;

use super::parameter_manager::ParameterManager;
use super::parameter_paths::non_text_path;
use super::parameter_resolver::ParameterResolver;
use crate::builder::instances::instances::Instance;

static LOGGER: Logger = Logger::new("autoware_system_designer.builder.parameters.set_application");

/// Parameter files and values one entry gives its target nodes, and how they are applied.
#[derive(Clone)]
pub struct SetParameters<'a> {
    /// Parameter file mappings, e.g. `{"model_param_path": "path/to/file.yaml"}`.
    pub param_files: &'a [Value],
    /// Direct parameters, e.g. `{"name": "build_only", "type": "bool", "value": false}`.
    pub param_values: &'a [Value],
    /// Registry for resolving paths.
    pub config_registry: Option<&'a ConfigRegistry>,
    /// Type of the parameters loaded from files.
    pub file_parameter_type: ParameterType,
    /// Type of the directly specified parameters.
    pub direct_parameter_type: ParameterType,
    /// Location of each parameter file mapping.
    pub parameter_file_sources: &'a [SourceLocation],
    /// Location of each direct parameter.
    pub parameter_sources: &'a [SourceLocation],
    /// Substitution scope of the parameter set; the resolver of the instance without one.
    pub resolver: Option<Rc<ParameterResolver>>,
    /// Whether the files and values are already resolved in that scope.
    pub resolved: bool,
}

impl<'a> SetParameters<'a> {
    /// Override files and values without sources, resolved in the scope of the instance.
    pub fn new(param_files: &'a [Value], param_values: &'a [Value]) -> SetParameters<'a> {
        SetParameters {
            param_files,
            param_values,
            config_registry: None,
            file_parameter_type: ParameterType::OverrideFile,
            direct_parameter_type: ParameterType::Override,
            parameter_file_sources: &[],
            parameter_sources: &[],
            resolver: None,
            resolved: false,
        }
    }
}

impl ParameterManager<'_> {
    /// Apply parameters directly to a target node using new parameter set format.
    ///
    /// This method finds a node by its absolute namespace and applies both param_files and param_values
    /// directly to it. Parameters will override param_files.
    ///
    /// `node_path` is the absolute namespace path to the target node (e.g.
    /// "/perception/object_recognition/node_tracker").
    pub fn apply_node_parameters(
        &self,
        node_path: &str,
        parameters: &SetParameters<'_>,
        source: Option<&SourceLocation>,
    ) -> Result<()> {
        // Handle global parameters (root node)
        if is_root_namespace(node_path) {
            return self.apply_parameters_to_all_nodes(parameters);
        }

        let target_instances = self.find_matching_nodes(node_path);
        if target_instances.is_empty() {
            LOGGER.warning(format!("Target node not found: {node_path}{}", format_source(source)));
            return Ok(());
        }

        for target_instance in &target_instances {
            LOGGER.info(format!(
                "Applying parameters to node: {node_path} (instance: {})",
                target_instance.name()
            ));
            self.apply_parameters_to_instance(target_instance, parameters)?;
        }
        Ok(())
    }

    /// Apply parameters to all nodes in the instance tree.
    pub fn apply_parameters_to_all_nodes(&self, parameters: &SetParameters<'_>) -> Result<()> {
        LOGGER.info("Applying parameters to all nodes (global scope)");

        // Start from the root deployment instance
        let root_instance = self.instance.root();

        self.apply_parameters_recursive(&root_instance, parameters)
    }

    /// Recursively apply parameters to instance tree.
    fn apply_parameters_recursive(&self, instance: &Instance, parameters: &SetParameters<'_>) -> Result<()> {
        if instance.is_node() {
            self.apply_parameters_to_instance(instance, parameters)?;
        }

        for child in instance.child_instances() {
            self.apply_parameters_recursive(&child, parameters)?;
        }
        Ok(())
    }

    /// Apply parameters directly to a target instance object.
    ///
    /// The files and values resolve in the resolver given, the scope of the parameter set that gives them; with
    /// `resolved` they are already resolved there. File contents always resolve in that resolver.
    fn apply_parameters_to_instance(&self, target_instance: &Instance, parameters: &SetParameters<'_>) -> Result<()> {
        let resolver = parameters.resolver.clone().or_else(|| self.parameter_resolver());
        let target = target_instance.parameter_manager();

        // Apply parameter files first (as overrides, not defaults)
        for (idx, param_file_mapping) in parameters.param_files.iter().enumerate() {
            let pf_source = parameters.parameter_file_sources.get(idx);
            let Value::Map(param_file_mapping) = param_file_mapping else {
                continue;
            };
            for (param_name, param_path) in param_file_mapping.iter() {
                let param_name = param_name.py_str();
                // Resolve parameter file path if resolver is available
                let param_path = match (&resolver, param_path) {
                    (Some(resolver), Value::Str(param_path)) if !parameters.resolved => {
                        resolver.resolve_parameter_file_path(param_path, pf_source)
                    }
                    (_, Value::Str(param_path)) => param_path.clone(),
                    // A path that is no text is kept as such: reading the file fails on it.
                    _ => non_text_path(param_path),
                };

                // A file given for a name of the node takes the substitution setting of that name.
                let allow_substs = target.with_parameter_files(|files| files.allows_substs(&param_name));
                target.with_parameter_files_mut(|files| {
                    files.add_parameter_file(
                        &param_name,
                        &param_path,
                        None,
                        allow_substs,
                        // Parameter set parameter files are overrides
                        true,
                        parameters.file_parameter_type,
                        pf_source.cloned(),
                    );
                });

                // Load parameters from this file for visualization
                target.load_parameters_from_file(
                    &param_path,
                    None,
                    true,
                    parameters.config_registry,
                    Some(parameters.file_parameter_type),
                    pf_source,
                    resolver.as_deref(),
                    allow_substs,
                );
            }
        }

        // Apply parameters (these override parameter files)
        for (idx, param) in parameters.param_values.iter().enumerate() {
            let p_source = parameters.parameter_sources.get(idx);
            let param_name = param.get("name").unwrap_or(&Value::Null);
            let mut param_value = param.get("value").cloned().unwrap_or(Value::Null);
            let explicit_type = param.get("type").cloned().unwrap_or(Value::Null);

            // Resolve parameter value if resolver is available
            if let (Some(resolver), false) = (&resolver, parameters.resolved) {
                param_value = resolver.resolve_parameter_value(&param_value, p_source);
            }

            let param_type = explicit_type;
            let param_value = self.normalize_parameter_value(param_value, &param_type, p_source)?;

            target.with_parameters_mut(|list| {
                list.set_parameter(
                    &param_name.py_str(),
                    param_value,
                    &param_type,
                    None,
                    true,
                    // Parameter set overrides
                    parameters.direct_parameter_type,
                    p_source.cloned(),
                );
            });
        }
        Ok(())
    }

    /// Find all nodes matching the absolute namespace path in the current instance's subtree.
    ///
    /// `target_path` is an absolute namespace path or glob pattern (e.g.
    /// "/perception/object_recognition/node_tracker", "/*").
    pub fn find_matching_nodes(&self, target_path: &str) -> Vec<Instance> {
        let mut matches = Vec::new();
        let has_wildcard = has_path_wildcard(target_path);
        let target_namespace_prefix = if has_wildcard {
            resolve_common_namespace_from_paths(&[target_path])
        } else {
            Vec::new()
        };
        let target_namespace_path = if target_namespace_prefix.is_empty() {
            String::new()
        } else {
            format!("/{}", target_namespace_prefix.join("/"))
        };
        let candidate_path = if has_wildcard {
            target_namespace_path.as_str()
        } else {
            target_path
        };

        fn search(
            inst: &Instance,
            target_path: &str,
            candidate_path: &str,
            has_wildcard: bool,
            matches: &mut Vec<Instance>,
        ) {
            let path = inst.path();
            if inst.is_node() {
                if has_wildcard {
                    if node_group_pattern_matches(target_path, &path) {
                        matches.push(inst.clone());
                    }
                } else if namespace_paths_equal(&path, target_path) {
                    matches.push(inst.clone());
                }
            }

            // Optimization: only traverse if target could be deeper
            // i.e., target_path starts with current namespace
            // OR current namespace is root "/"
            // OR current namespace is a prefix of target
            let should_traverse = is_root_namespace(&path)
                || is_root_namespace(candidate_path)
                || namespace_path_is_descendant(candidate_path, &path, true);

            if should_traverse {
                for child in inst.child_instances() {
                    search(&child, target_path, candidate_path, has_wildcard, matches);
                }
            }
        }

        search(self.instance, target_path, candidate_path, has_wildcard, &mut matches);
        matches
    }
}
