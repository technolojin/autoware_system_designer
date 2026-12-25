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

//! Wrapper launch files of the deploy variants of a deployment.

use awsd_base::paths::{export_path, validate_path_segment_value};
use awsd_base::{ospath, Logger, Map, Result, Value};
use awsd_export::common::template_renderer::TemplateRenderer;
use awsd_export::structure::json_io::{extract_system_structure_data, launcher_compute_units, load_system_structure};

static LOGGER: Logger = Logger::new("autoware_system_designer.generator.deploy_launchers");

/// Generate wrapper launch files for each deploy-variant (per mode and compute unit).
pub fn generate_deploy_launchers<S: AsRef<str>>(
    mode_keys: &[S],
    system_structure_dir: &str,
    launcher_dir: &str,
    deployment_package_path: &str,
    system_name: &str,
    deploy_variants: &[Value],
    workspace_root: Option<&str>,
) -> Result<()> {
    let renderer = TemplateRenderer::new();

    for mode_key in mode_keys {
        let mode_key = mode_key.as_ref();
        let structure_path = export_path(system_structure_dir, &[&format!("{mode_key}.json")])?;
        let payload = load_system_structure(&structure_path, workspace_root)?;
        let (data, metadata) = extract_system_structure_data(&payload)?;

        let compute_units = launcher_compute_units(&data, &metadata);

        for deploy_item in deploy_variants {
            let Some(deploy_name) = deploy_item.get("name").filter(|name| name.truthy()) else {
                continue;
            };
            let arguments = deploy_item
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| Value::List(Vec::new()));

            for compute_unit in &compute_units {
                let deploy_segment = validate_path_segment_value(deploy_name, "name")?;
                let output_dir = export_path(launcher_dir, &["deployments", deploy_segment, mode_key, compute_unit])?;
                let output_filename = format!("{}.launch.xml", compute_unit.to_lowercase());
                let base_launcher_path = ospath::join(
                    deployment_package_path,
                    &[
                        "exports",
                        system_name,
                        "launcher",
                        mode_key,
                        compute_unit,
                        &output_filename,
                    ],
                )
                .replace("\\\\", "/");

                let mut context = Map::new();
                context.insert("deploy_name", deploy_name.clone());
                context.insert("mode_key", mode_key);
                context.insert("compute_unit", compute_unit.as_str());
                context.insert("arguments", arguments.clone());
                context.insert("base_launcher_path", base_launcher_path);
                renderer.render_template_to_file(
                    "deployment_variant_wrapper.launch.xml.jinja2",
                    &ospath::join2(&output_dir, &output_filename),
                    &Value::Map(context),
                )?;
            }

            LOGGER.info(format!(
                "Generated deploy launchers for deploy='{deploy_name}', mode='{mode_key}'"
            ));
        }
    }
    Ok(())
}
