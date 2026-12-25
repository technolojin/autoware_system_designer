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

//! Parameter set templates of a deployment: one per component, with the empty parameter files they name.

use indexmap::IndexMap;

use awsd_base::paths::export_path;
use awsd_base::{format_source, ospath, Logger, Map, Result, SourceLocation, Value};
use awsd_export::common::files;
use awsd_export::common::template_renderer::TemplateRenderer;
use awsd_model::model::domain::ParameterType;
use awsd_model::model::fields::item;
use awsd_model::model::parameters::parameter_type_to_str;

static LOGGER: Logger = Logger::new("autoware_system_designer.generator.parameter_template_generator");

/// The list a key of an instance holds; nothing without the key.
fn records<'a>(data: &'a Value, key: &str) -> &'a [Value] {
    data.get(key).map_or(&[][..], Value::items)
}

/// Generates parameter set templates for deployment instances.
///
/// This handles:
/// 1. Collecting node parameter data from serialized deployment data
/// 2. Creating namespace-based directory structures
/// 3. Copying and organizing parameter configuration files
/// 4. Generating parameter set template files from templates
pub struct ParameterTemplateGenerator;

impl ParameterTemplateGenerator {
    /// Generate parameter set templates from serialized system structure data.
    pub fn generate_parameter_set_template_from_data(
        root_data: &Value,
        deployment_name: &str,
        template_renderer: &TemplateRenderer,
        output_dir: &str,
    ) -> Result<Vec<String>> {
        let mut component_nodes: IndexMap<String, Vec<Value>> = IndexMap::new();
        for comp in records(root_data, "children") {
            let comp_name = comp
                .get("name")
                .map_or_else(|| "unknown_component".to_string(), Value::py_str);
            let mut nodes = Vec::new();
            Self::collect_node_parameter_files_recursive_data(comp, &mut nodes)?;
            component_nodes.insert(comp_name, nodes);
        }

        let system_root = export_path(output_dir, &[&format!("{deployment_name}.parameter_set")])?;
        files::makedirs(&system_root)?;

        for nodes in component_nodes.values_mut() {
            for node in nodes {
                Self::create_namespace_structure_and_copy_configs(node, &system_root)?;
            }
        }

        let mut generated = Vec::new();
        for (comp_name, nodes) in &component_nodes {
            let output_file_name = format!("{deployment_name}__{comp_name}.parameter_set");
            let output_path = export_path(output_dir, &[&format!("{output_file_name}.yaml")])?;
            let mut context = Map::new();
            context.insert("name", output_file_name);
            context.insert("parameters", nodes.clone());
            template_renderer.render_template_to_file(
                "parameter_set.yaml.jinja2",
                &output_path,
                &Value::Map(context),
            )?;
            LOGGER.info(format!(
                "Generated component parameter set template: {output_path} (shared root: {system_root})"
            ));
            generated.push(output_path);
        }
        Ok(generated)
    }

    fn collect_node_parameter_files_recursive_data(instance_data: &Value, node_data: &mut Vec<Value>) -> Result<()> {
        let design_only = instance_data.get("design_only").is_some_and(Value::truthy);
        if instance_data.get_str("entity_type") == Some("node") && !design_only {
            let node_path = instance_data.get("path").cloned().unwrap_or(Value::Null);

            let (parameter_files_list, parameters) = Self::extract_parameters_from_data(instance_data, &node_path);
            let mut parameter_files = Map::new();
            for parameter_file in &parameter_files_list {
                parameter_files.insert(
                    item(parameter_file, "name")?.clone(),
                    item(parameter_file, "path")?.clone(),
                );
            }

            if !parameter_files.is_empty() || !parameters.is_empty() {
                let package = match instance_data.get("launcher") {
                    None => Value::from("unknown_package"),
                    Some(launcher) => launcher
                        .get("package")
                        .cloned()
                        .unwrap_or_else(|| "unknown_package".into()),
                };
                let mut node_info = Map::new();
                node_info.insert("node", node_path);
                node_info.insert("parameter_files", parameter_files);
                node_info.insert("parameters", parameters);
                node_info.insert("package", package);
                node_data.push(Value::Map(node_info));
            }
        }

        for child in records(instance_data, "children") {
            Self::collect_node_parameter_files_recursive_data(child, node_data)?;
        }
        Ok(())
    }

    fn extract_parameters_from_data(instance_data: &Value, node_path: &Value) -> (Vec<Value>, Vec<Value>) {
        let mut parameter_files: Vec<(i64, Value)> = Vec::new();
        let mut parameters: Vec<(i64, Value)> = Vec::new();

        let base_path = node_path.py_str();
        let default_file = parameter_type_to_str(Some(ParameterType::DefaultFile));
        let override_file = parameter_type_to_str(Some(ParameterType::OverrideFile));
        for param_file in records(instance_data, "parameter_files") {
            let Some(param_name) = param_file.get("name").filter(|name| name.truthy()) else {
                continue;
            };
            let template_path = format!("{base_path}/{param_name}.param.yaml");
            let is_default = param_file.get_str("parameter_type") == Some(default_file.as_str());
            let priority = if is_default { 1 } else { 2 };
            let mut record = Map::new();
            record.insert("name", param_name.clone());
            record.insert("path", template_path);
            record.insert("priority", priority);
            parameter_files.push((priority, Value::Map(record)));
        }

        let skip_types = [
            default_file,
            override_file,
            parameter_type_to_str(Some(ParameterType::Global)),
        ];
        for param in records(instance_data, "parameters") {
            let param_type = param.get_str("parameter_type");
            if param_type.is_some_and(|name| skip_types.iter().any(|skipped| skipped == name)) {
                continue;
            }
            let priority = ParameterType::ALL
                .iter()
                .find(|ptype| Some(parameter_type_to_str(Some(**ptype)).as_str()) == param_type)
                .map_or(0, |ptype| ptype.value());
            let mut configuration = Map::new();
            for key in ["name", "type", "value"] {
                configuration.insert(key, param.get(key).cloned().unwrap_or(Value::Null));
            }
            configuration.insert("priority", priority);
            parameters.push((priority, Value::Map(configuration)));
        }

        // Stable: entries of one priority keep the order of the export.
        parameter_files.sort_by_key(|(priority, _)| *priority);
        parameters.sort_by_key(|(priority, _)| *priority);

        let records = |entries: Vec<(i64, Value)>| entries.into_iter().map(|(_, record)| record).collect();
        (records(parameter_files), records(parameters))
    }

    fn create_namespace_structure_and_copy_configs(node_data: &mut Value, parameter_set_root: &str) -> Result<()> {
        let node_path = match item(node_data, "node")? {
            Value::Str(path) => path.clone(),
            other => {
                return Err(awsd_model::model::fields::PyError::attribute(other, "split").into());
            }
        };
        let parameter_files = item(node_data, "parameter_files")?.clone();

        let parts: Vec<&str> = node_path.split('/').filter(|part| !part.is_empty()).collect();
        let namespace_dir = export_path(parameter_set_root, &parts)?;
        files::makedirs(&namespace_dir)?;

        let mut updated_parameter_files = Map::new();
        if let Value::Map(parameter_files) = &parameter_files {
            for param_name in parameter_files.keys() {
                let name = param_name.py_str();
                let dest_filename = format!("{name}.param.yaml");
                let dest_path = export_path(&namespace_dir, &[&dest_filename])?;

                Self::create_empty_config_file(&dest_path, &name);

                let relative_path = ospath::relpath(&dest_path, parameter_set_root);
                let variable_path = format!("$(var config_path)/{}", relative_path.replace('\\', "/"));
                updated_parameter_files.insert(param_name.clone(), variable_path);
            }
        }

        if let Value::Map(node) = node_data {
            node.insert("parameter_files", updated_parameter_files);
        }
        Ok(())
    }

    fn create_empty_config_file(dest_path: &str, param_name: &str) {
        let empty_config_content = format!("/**:\n  ros__parameters:\n    []\n    # Add parameters for {param_name}\n");
        match files::write_text(dest_path, &empty_config_content) {
            Ok(()) => LOGGER.info(format!("Created empty config file: {dest_path}")),
            Err(error) => {
                let src = SourceLocation::file(dest_path);
                LOGGER.error(format!(
                    "Failed to create empty config file {dest_path}: {error}{}",
                    format_source(Some(&src))
                ));
            }
        }
    }
}
