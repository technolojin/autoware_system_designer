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

//! Launchers of a mode: one of each compute unit, including the launcher of each of its components.

use indexmap::IndexMap;

use awsd_base::common::naming::GLOBAL_PARAMETER_LOADER_PACKAGE;
use awsd_base::paths::export_path;
use awsd_base::{format_source, ospath, Error, Logger, Map, Result, SourceLocation, Value};
use awsd_export::common::files;
use awsd_export::common::template_renderer::TemplateRenderer;
use awsd_export::structure::component_interface::{component_launch_file, component_subsystem_config};

use super::component_map::{build_serialized_system_component_maps, collect_component_nodes};
use crate::generator::subsystem_launcher::{component_interface_arguments, generate_component_subsystem_launcher};

static LOGGER: Logger = Logger::new("autoware_system_designer.generator.ros2_launcher.generate_module_launcher");

/// Domain identifiers of the default DDS port mapping.
pub const ROS_DOMAIN_ID_MAX: i64 = 232;

/// The error of a launcher that was not generated, logged with the launcher as its source.
fn log_failure(launcher_file: &str, error: Box<Error>) -> Box<Error> {
    let src = SourceLocation::file(launcher_file);
    LOGGER.error(format!(
        "Failed to generate launcher {launcher_file}: {error}{}",
        format_source(Some(&src))
    ));
    error
}

/// Render template and write to file with error handling.
fn render_template_to_file(template_name: &str, output_file_path: &str, template_data: &Value) -> Result<()> {
    let written = TemplateRenderer::new()
        .render_template(template_name, template_data)
        .and_then(|launcher_xml| files::write_text(output_file_path, &launcher_xml));
    match written {
        Ok(()) => {
            LOGGER.info(format!("Successfully generated launcher: {output_file_path}"));
            Ok(())
        }
        Err(error) => Err(log_failure(output_file_path, error)),
    }
}

/// Text of a key of a component; empty without the key.
fn text(component: &Value, key: &str) -> String {
    component.get(key).map_or_else(String::new, Value::py_str)
}

/// Generate the launcher of a system component, a subsystem behind its interface arguments.
fn generate_component_launcher(
    compute_unit: &str,
    component: &Value,
    output_dir: &str,
    system_file: &str,
    mode: &str,
    component_forward_args: &[String],
) -> Result<()> {
    let segments = component_launch_file(compute_unit, &text(component, "name"));
    let segments: Vec<&str> = segments.iter().map(String::as_str).collect();
    let launcher_file = export_path(output_dir, &segments)?;
    files::makedirs(ospath::dirname(&launcher_file))?;
    LOGGER.debug(format!("Creating component launcher: {launcher_file}"));

    let subsystem = component_subsystem_config(component, component_forward_args, system_file, None)?;
    generate_component_subsystem_launcher(&subsystem, component, &launcher_file, mode)
        .map_err(|error| log_failure(&launcher_file, error))?;
    Ok(())
}

/// The communication domain identifier of a unit as a ROS domain; a null without one.
fn ros_domain_id(compute_unit: &str, domain_id: Option<&Value>) -> Result<Value> {
    let number = match domain_id {
        None | Some(Value::Null) => return Ok(Value::Null),
        Some(Value::Int(number)) => Some(*number),
        Some(Value::Bool(flag)) => Some(i64::from(*flag)),
        Some(_) => None,
    };
    let domain_id = domain_id.cloned().unwrap_or(Value::Null);
    match number {
        Some(number) if (0..=ROS_DOMAIN_ID_MAX).contains(&number) => Ok(domain_id),
        _ => Err(Error::validation(format!(
            "Compute unit '{compute_unit}': communication domain identifier {domain_id} is no ROS domain \
             (0..{ROS_DOMAIN_ID_MAX})"
        ))),
    }
}

/// Generate compute unit launcher from serialized system structure.
fn generate_compute_unit_launcher(
    compute_unit: &str,
    components: &[&Value],
    output_dir: &str,
    forward_args: &[String],
    component_forward_args: &IndexMap<String, &[String]>,
    ros_domain_id: Value,
    system_file: &str,
) -> Result<()> {
    let compute_unit_dir = export_path(output_dir, &[compute_unit])?;
    files::makedirs(&compute_unit_dir)?;

    let launcher_file = export_path(
        &compute_unit_dir,
        &[&format!("{}.launch.xml", compute_unit.to_lowercase())],
    )?;
    LOGGER.debug(format!("Creating compute unit launcher: {launcher_file}"));

    // Components are included in system-design declaration order; global parameter setters must run before the
    // nodes that read them.
    let mut components_data = Vec::new();
    // Interface arguments an unscoped component leaves set, by name, with the component declaring them.
    let mut unscoped_interfaces: IndexMap<String, String> = IndexMap::new();
    for component in components {
        let component_name = text(component, "name");
        let args_for_component = component_forward_args.get(&component_name).copied().unwrap_or(&[]);
        let subsystem = component_subsystem_config(component, args_for_component, system_file, None)?;
        let interfaces: Vec<String> = component_interface_arguments(&subsystem, component)
            .into_iter()
            .map(|interface| interface.name)
            .collect();
        if let Some(shadowed) = interfaces.iter().find(|name| unscoped_interfaces.contains_key(*name)) {
            return Err(Error::validation(format!(
                "Compute unit '{compute_unit}': interface argument '{shadowed}' of component '{component_name}' is \
                 already set by component '{}', which is included unscoped for its global parameter loader; \
                 declare the loader as a component of its own",
                unscoped_interfaces[shadowed]
            )));
        }
        // The parameters a global parameter loader sets must reach the components after it.
        let scoped = collect_component_nodes(component)
            .iter()
            .all(|node| node.get_str("package") != Some(GLOBAL_PARAMETER_LOADER_PACKAGE));
        if !scoped {
            for name in interfaces {
                unscoped_interfaces.insert(name, component_name.clone());
            }
        }
        let mut data = Map::new();
        data.insert("component", component_name);
        data.insert(
            "args",
            args_for_component
                .iter()
                .map(|name| Value::from(name.as_str()))
                .collect::<Vec<_>>(),
        );
        data.insert("scoped", scoped);
        components_data.push(Value::Map(data));
    }

    let mut template_data = Map::new();
    template_data.insert("compute_unit", compute_unit);
    template_data.insert("components", components_data);
    template_data.insert(
        "forward_args",
        forward_args
            .iter()
            .map(|name| Value::from(name.as_str()))
            .collect::<Vec<_>>(),
    );
    template_data.insert("ros_domain_id", ros_domain_id);
    render_template_to_file(
        "compute_unit_launcher.xml.jinja2",
        &launcher_file,
        &Value::Map(template_data),
    )
}

/// Main entry point for launcher generation.
///
/// `compute_units` is the list of launchable units; each gets a compute-unit launcher even when no component of
/// this mode runs on it, and components on any other unit get none. Without a declaration the units are the ones
/// the components reference. A unit in `domain_ids` launches its nodes in the ROS domain of that identifier. A
/// unit launcher includes the launcher of each of its components and passes arguments only: every component
/// launcher is a subsystem whose interface arguments default to the topics of the system.
pub fn generate_module_launch_file(
    instance: &Value,
    output_dir: &str,
    forward_args: &[String],
    compute_units: Option<&[String]>,
    domain_ids: Option<&IndexMap<String, Value>>,
    mode: &str,
) -> Result<()> {
    LOGGER.debug(format!(
        "Generating launcher from system structure data in {output_dir}"
    ));

    if instance.get_str("entity_type") != Some("system") {
        LOGGER.debug("Launcher generation expects system-level data; skipping.");
        return Ok(());
    }

    let maps = build_serialized_system_component_maps(instance, forward_args);
    let system_file = match instance.get("source_file") {
        Some(Value::Str(source_file)) => source_file.as_str(),
        _ => "",
    };

    let mapped_units: Vec<String> = maps.compute_unit_map.keys().cloned().collect();
    let launcher_units = compute_units.unwrap_or(&mapped_units);
    for compute_unit in launcher_units {
        let components = maps.compute_unit_map.get(compute_unit).map_or(&[][..], Vec::as_slice);
        let mut component_args_map: IndexMap<String, &[String]> = IndexMap::new();
        for component in components {
            let name = text(component, "name");
            let args = maps
                .component_required_args_map
                .get(&(compute_unit.clone(), name.clone()))
                .map_or(&[][..], Vec::as_slice);
            component_args_map.insert(name, args);
        }
        generate_compute_unit_launcher(
            compute_unit,
            components,
            output_dir,
            forward_args,
            &component_args_map,
            ros_domain_id(compute_unit, domain_ids.and_then(|ids| ids.get(compute_unit)))?,
            system_file,
        )?;
    }

    for (key, components) in &maps.component_map {
        let (compute_unit, _component_name) = key;
        if !launcher_units.contains(compute_unit) {
            continue;
        }
        let args = maps.component_required_args_map.get(key).map_or(&[][..], Vec::as_slice);
        for component in components {
            generate_component_launcher(compute_unit, component, output_dir, system_file, mode, args)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use awsd_base::{vlist, vmap};

    fn component(name: &str, packages: &[&str]) -> Value {
        let port = vmap! {"name" => "status", "role" => "publisher", "topic" => format!("/{name}/status")};
        let nodes: Vec<Value> = packages
            .iter()
            .enumerate()
            .map(|(i, package)| {
                vmap! {
                    "entity_type" => "node", "name" => format!("n{i}"), "launched" => true,
                    "launcher" => vmap!{"package" => *package, "ports" => vlist![port.clone()]},
                }
            })
            .collect();
        vmap! {"entity_type" => "module", "name" => name, "children" => nodes, "out_ports" => vlist![port]}
    }

    #[test]
    fn test_interface_argument_left_set_by_an_unscoped_component_is_rejected() {
        let directory = std::env::temp_dir().join(format!("awsd-module-launcher-{}", std::process::id()));
        let output_dir = directory.to_str().unwrap();
        let generate = |components: &[&Value]| {
            generate_compute_unit_launcher(
                "main_ecu",
                components,
                output_dir,
                &[],
                &IndexMap::new(),
                Value::Null,
                "",
            )
        };
        let mixed = component("mixed", &[GLOBAL_PARAMETER_LOADER_PACKAGE, "demo_pkg"]);
        let error = generate(&[&mixed, &component("after", &["demo_pkg"])]).unwrap_err();
        assert_eq!(
            error.message,
            "Compute unit 'main_ecu': interface argument 'output/status' of component 'after' is already set by \
             component 'mixed', which is included unscoped for its global parameter loader; declare the loader as a \
             component of its own"
        );
        assert!(error.is_validation());
        generate(&[&component("before", &["demo_pkg"]), &mixed]).unwrap();
        let unit = std::fs::read_to_string(directory.join("main_ecu/main_ecu.launch.xml")).unwrap();
        std::fs::remove_dir_all(&directory).unwrap();
        assert!(unit.contains("<group scoped=\"false\">"), "{unit}");
    }

    #[test]
    fn a_domain_identifier_outside_the_ros_range_is_refused() {
        assert_eq!(ros_domain_id("ecu", None).unwrap(), Value::Null);
        assert_eq!(ros_domain_id("ecu", Some(&Value::Int(232))).unwrap(), Value::Int(232));
        assert_eq!(
            ros_domain_id("ecu", Some(&Value::Bool(true))).unwrap(),
            Value::Bool(true)
        );
        assert_eq!(
            ros_domain_id("ecu", Some(&Value::Int(233))).unwrap_err().message,
            "Compute unit 'ecu': communication domain identifier 233 is no ROS domain (0..232)"
        );
    }
}
