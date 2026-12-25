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

//! Standalone launch file of one node design.

use awsd_base::common::naming::pascal_to_snake;
use awsd_base::common::parameter_types::to_launch_arg_attr;
use awsd_base::paths::export_path;
use awsd_base::{Map, Result, Value};
use awsd_export::common::files;
use awsd_export::common::template_renderer::TemplateRenderer;
use awsd_model::model::config::NodeConfig;
use awsd_model::model::domain::{default_remap_target, PortDefinition};
use awsd_model::model::execution::LaunchState;
use awsd_model::model::parameters::canonical_parameter_type;

/// Process parameter path and add package prefix for relative paths.
fn process_parameter_path(path: &str, package_name: Option<&str>) -> String {
    const FILE_SUFFIXES: [&str; 5] = [".yaml", ".json", ".pcd", ".onnx", ".xml"];
    match package_name.filter(|name| !name.is_empty()) {
        Some(package_name)
            if !path.starts_with('/')
                && !path.starts_with("$(")
                && (path.contains('/') || FILE_SUFFIXES.iter().any(|suffix| path.ends_with(suffix))) =>
        {
            format!("$(find-pkg-share {package_name})/{path}")
        }
        _ => path.to_string(),
    }
}

/// Launch argument of a port and the node-local name it is remapped from.
fn launcher_port(port: &PortDefinition) -> Result<Value> {
    let remap_from = match port.remap_target.as_deref().filter(|target| !target.is_empty()) {
        Some(target) => target.to_string(),
        None => default_remap_target(&port.port_role, &port.name)?,
    };
    let mut record = Map::new();
    record.insert("name", port.name.as_str());
    record.insert("remap_from", remap_from);
    Ok(Value::Map(record))
}

/// The value of a key of the launch mapping, or the default without the key.
fn launch_value(launch: &Value, key: &str, default: Value) -> Value {
    launch.get(key).cloned().unwrap_or(default)
}

/// Generate a single-node launch XML (as a string) from a node design.
pub fn create_node_launcher_xml(node_config: &NodeConfig) -> Result<String> {
    let mut template_data = Map::new();
    template_data.insert("node_name", pascal_to_snake(&node_config.name));

    let launch_config = &node_config.launch;

    let package_name = node_config.package_name.as_deref();
    template_data.insert("package_name", Value::from(package_name));
    template_data.insert(
        "ros2_launch_file",
        launch_value(launch_config, "ros2_launch_file", Value::Null),
    );
    template_data.insert(
        "node_output",
        launch_value(launch_config, "node_output", "screen".into()),
    );
    let launch_state = LaunchState::from_config(launch_config);
    template_data.insert("launch_state", launch_state.value());

    if launch_state != LaunchState::Ros2LaunchFile {
        template_data.insert(
            "executable_name",
            launch_value(launch_config, "executable", Value::Null),
        );
    }

    let ports = |ports: &[PortDefinition]| ports.iter().map(launcher_port).collect::<Result<Vec<Value>>>();
    template_data.insert("inputs", ports(&node_config.inputs)?);
    template_data.insert("outputs", ports(&node_config.outputs)?);

    let mut param_files = Vec::new();
    for param_file in node_config.param_files.iter().flatten() {
        let mut record = Map::new();
        record.insert("name", param_file.name.as_str());
        record.insert("default", process_parameter_path(&param_file.path, package_name));
        record.insert("allow_substs", if param_file.allow_substs { "true" } else { "false" });
        param_files.push(Value::Map(record));
    }
    template_data.insert("param_files", param_files);

    let mut param_values = Vec::new();
    for param_value in node_config.param_values.iter().flatten() {
        let declared = Value::from(param_value.r#type.as_deref());
        let mut record = Map::new();
        record.insert("name", param_value.name.as_str());
        record.insert("default_value", to_launch_arg_attr(&param_value.value));
        record.insert(
            "is_string",
            canonical_parameter_type(&declared, &param_value.value).as_deref() == Some("string"),
        );
        param_values.push(Value::Map(record));
    }
    template_data.insert("param_values", param_values);

    TemplateRenderer::new().render_template("node_launcher.xml.jinja2", &Value::Map(template_data))
}

/// Generate a ROS 2 launch XML file for a single node, a variant merged onto its base.
///
/// Returns the generated launch file path, or None for a design-only node, which has nothing to launch.
pub fn generate_node_launcher(node_config: &NodeConfig, output_dir: &str) -> Result<Option<String>> {
    if node_config.design_only() {
        return Ok(None);
    }

    let node_name = pascal_to_snake(&node_config.name);
    let launcher_xml = create_node_launcher_xml(node_config)?;

    let launch_file_path = export_path(output_dir, &[&format!("{node_name}.launch.xml")])?;
    files::make_parent_dirs(&launch_file_path)?;
    files::write_text(&launch_file_path, &launcher_xml)?;

    Ok(Some(launch_file_path))
}
