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

//! Generation steps of a deployment: consumers of the build artifacts and the exported system structure.

use std::collections::BTreeSet;

use indexmap::IndexMap;

use awsd_base::common::naming::PARAMETER_SET_SUFFIX;
use awsd_base::json::{self, JsonStyle};
use awsd_base::paths::{export_path, owning_package};
use awsd_base::yaml::{self, DumpOptions};
use awsd_base::{ospath, vmap, Error, Logger, Map, Result, Value};
use awsd_export::artifacts::{deploy_argument_names, BuildArtifacts};
use awsd_export::common::files;
use awsd_export::common::template_renderer::TemplateRenderer;
use awsd_export::structure::json_io::{
    compute_unit_domain_ids, iter_mode_data, iter_mode_payloads, launcher_compute_units, ModePayload,
};
use awsd_model::model::export_schema::SCHEMA_VERSION;
use awsd_model::model::fields::{item, PyError};
use awsd_model::subsystem::reader::{KIND_SYSTEM, SUBSYSTEM_SUFFIX};
use awsd_model::subsystem::system::subsystem_launch_file;

use super::build_script_generator;
use super::deploy_launchers::generate_deploy_launchers;
use super::parameter_template_generator::ParameterTemplateGenerator;
use super::ros2_launcher::domain_bridge_config::write_domain_bridge_configs;
use super::ros2_launcher::generate_module_launcher::generate_module_launch_file;
use super::subsystem_launcher::generate_subsystem_launcher;
use super::subsystem_parameters::PackagePaths;
use super::unit_packages::{deploy_packages, design_packages, unit_packages};

static LOGGER: Logger = Logger::new("autoware_system_designer.generator.pipeline");

/// Reference measurements kept beside the system file, and the shapes accepted there.
pub const REFERENCE_LATENCY_DIR: &str = "latency";
pub const REFERENCE_LATENCY_SUFFIXES: [&str; 2] = [".json", ".js"];

/// The data of each mode, read from `structure_dir`, the system structure directory of the artifacts.
fn mode_data<'a>(
    artifacts: &'a BuildArtifacts,
    structure_dir: &'a str,
) -> impl Iterator<Item = Result<(String, Value)>> + 'a {
    iter_mode_data(&artifacts.mode_keys, structure_dir, artifacts.workspace_root.as_deref())
}

/// The payload of each mode, read from `structure_dir`, the system structure directory of the artifacts.
fn mode_payloads<'a>(
    artifacts: &'a BuildArtifacts,
    structure_dir: &'a str,
) -> impl Iterator<Item = Result<ModePayload>> + 'a {
    iter_mode_payloads(&artifacts.mode_keys, structure_dir, artifacts.workspace_root.as_deref())
}

/// Copy the reference latency files kept beside the system file into the export; returns the modes copied.
///
/// `latency/<mode>_latency.json` (or the `.js` script shape) beside the system file is a checked-in measurement
/// the design is compared against; it travels with the export unchanged.
pub fn export_reference_latency(artifacts: &BuildArtifacts) -> Result<Vec<String>> {
    if artifacts.system_file.is_empty() {
        return Ok(Vec::new());
    }
    let system_file = ospath::pathlib_str(&artifacts.system_file);
    let parent = match ospath::dirname(&system_file) {
        "" => ".",
        parent => parent,
    };
    let source_dir = ospath::join2(parent, REFERENCE_LATENCY_DIR);
    if !ospath::is_dir(&source_dir) {
        return Ok(Vec::new());
    }
    let mut copied = Vec::new();
    for mode_key in &artifacts.mode_keys {
        for suffix in REFERENCE_LATENCY_SUFFIXES {
            let source = ospath::pathlib_str(&ospath::join2(&source_dir, &format!("{mode_key}_latency{suffix}")));
            if ospath::is_file(&source) {
                let name = ospath::basename(&source);
                let target = export_path(&artifacts.layout.latency_dir(), &[name])?;
                files::make_parent_dirs(&target)?;
                let content = std::fs::read(&source).map_err(|error| files::os_error(&error, &source))?;
                std::fs::write(&target, content).map_err(|error| files::os_error(&error, &target))?;
                copied.push(mode_key.clone());
                LOGGER.info(format!("Exported reference latency: {name}"));
                break;
            }
        }
    }
    Ok(copied)
}

/// Generate shell build scripts from the exported JSON and package resolutions.
pub fn generate_build_scripts(artifacts: &BuildArtifacts) -> Result<()> {
    let structure_dir = artifacts.layout.system_structure_dir();
    let mut deploy_data: IndexMap<String, Value> = IndexMap::new();
    for mode in mode_data(artifacts, &structure_dir) {
        let (mode_key, data) = mode?;
        deploy_data.insert(mode_key, data);
    }
    let packages_without_provider: BTreeSet<String> = artifacts.packages_without_provider.iter().cloned().collect();

    build_script_generator::generate_build_scripts(
        &deploy_data,
        artifacts.layout.output_root_dir(),
        artifacts.name(),
        &artifacts.system_file,
        &artifacts.file_package_map,
        Some(&artifacts.package_resolution_by_name),
        Some(&packages_without_provider),
    )
}

/// Write the packages each compute unit of each mode runs and reads, and the design packages of the mode;
/// returns the path of the file.
///
/// `unit_packages.json` lets a build narrow a workspace to one compute unit: the packages to build up to are
/// its `run` and `data` packages, the packages of the deploy it launches and the deployment package, and the
/// packages whose sources the deployment build reads are the `design` packages of the mode.
pub fn export_unit_packages(artifacts: &BuildArtifacts) -> Result<String> {
    let structure_dir = artifacts.layout.system_structure_dir();
    let package_paths = package_paths(artifacts)?;
    let launcher_dir = artifacts.layout.launcher_dir_in_package();
    let mut modes = Map::new();
    let mut all_mode_data: Vec<Value> = Vec::new();
    let no_files: Vec<String> = Vec::new();
    for mode in mode_payloads(artifacts, &structure_dir) {
        let (mode_key, data, metadata) = mode?;
        let mut units = unit_packages(&data, &package_paths);
        let launcher_units = if artifacts.kind == KIND_SYSTEM {
            launcher_compute_units(&data, &metadata)
        } else {
            Vec::new()
        };
        for unit in launcher_units {
            let launch_file = format!("{launcher_dir}/{mode_key}/{unit}/{}.launch.xml", unit.to_lowercase());
            let record = units.entry_or_insert(
                unit.as_str(),
                vmap! {"run" => Value::List(vec![]), "data" => Value::List(vec![])},
            );
            if let Value::Map(record) = record {
                record.insert("launch_file", launch_file);
            }
        }
        let mut sorted_units: Vec<(Value, Value)> = units.into_iter().collect();
        sorted_units.sort_by(|(a, _), (b, _)| a.as_str().cmp(&b.as_str()));
        let read_files = artifacts.read_files.get(&mode_key).unwrap_or(&no_files);
        let design = design_packages(
            &[&data, &metadata],
            &artifacts.file_package_map,
            read_files,
            &package_paths,
        );
        let mut record = Map::new();
        record.insert("design", design.into_iter().map(Value::Str).collect::<Vec<_>>());
        record.insert("compute_units", sorted_units.into_iter().collect::<Map>());
        modes.insert(mode_key, record);
        all_mode_data.push(data);
    }
    let mode_data: Vec<&Value> = all_mode_data.iter().collect();
    let mut deploys = Map::new();
    for variant in &artifacts.deploy_variants {
        if !variant.get("name").is_some_and(Value::truthy) {
            continue;
        }
        let no_arguments = Value::List(Vec::new());
        let arguments = variant.get("arguments").unwrap_or(&no_arguments);
        let packages = deploy_packages(arguments, &mode_data, &package_paths);
        deploys.insert(
            item(variant, "name")?.clone(),
            packages.into_iter().map(Value::Str).collect::<Vec<_>>(),
        );
    }
    let mut payload = Map::new();
    payload.insert("schema_version", SCHEMA_VERSION);
    payload.insert("name", artifacts.name());
    payload.insert("kind", artifacts.kind.as_str());
    payload.insert(
        "deployment_package",
        artifacts
            .deployment_package_name
            .as_deref()
            .map_or(Value::Null, Value::from),
    );
    payload.insert("default_mode", artifacts.default_mode.as_str());
    payload.insert("modes", modes);
    payload.insert("deploys", deploys);
    let path = artifacts.layout.unit_packages_file();
    files::make_parent_dirs(&path)?;
    files::write_text(
        &path,
        &format!("{}\n", json::dumps(&Value::Map(payload), JsonStyle::Indent(2))),
    )?;
    Ok(path)
}

/// Generate ROS 2 launch files from the exported JSON.
pub fn generate_launchers(artifacts: &BuildArtifacts) -> Result<()> {
    let structure_dir = artifacts.layout.system_structure_dir();
    let deploy_variable_names = deploy_argument_names(artifacts);
    // The launcher tree is wholly generated; launchers of units, modes or variants gone from the design go with
    // it.
    files::rmtree_ignore_errors(&artifacts.layout.launcher_dir());
    for mode in mode_payloads(artifacts, &structure_dir) {
        let (mode_key, data, metadata) = mode?;
        let mode_launcher_dir = export_path(&artifacts.layout.launcher_dir(), &[&mode_key])?;
        // A mode may declare units no component of it uses, and offboard units get no launcher.
        let compute_units = launcher_compute_units(&data, &metadata);

        generate_module_launch_file(
            &data,
            &mode_launcher_dir,
            &deploy_variable_names,
            Some(&compute_units),
            Some(&compute_unit_domain_ids(&metadata)),
            &mode_key,
        )?;

        LOGGER.info(format!("Generated launcher for mode: {mode_key}"));
    }

    if !artifacts.deploy_variants.is_empty() {
        generate_deploy_launchers(
            &artifacts.mode_keys,
            &structure_dir,
            &artifacts.layout.launcher_dir(),
            &artifacts.deployment_package_path,
            artifacts.name(),
            &artifacts.deploy_variants,
            artifacts.workspace_root.as_deref(),
        )?;
    }
    Ok(())
}

/// Generate the configuration file of each domain bridge from the exported JSON; returns the written paths.
pub fn generate_domain_bridge_configs(artifacts: &BuildArtifacts) -> Result<Vec<String>> {
    let structure_dir = artifacts.layout.system_structure_dir();
    // The tree is wholly generated; configurations of bridges or modes gone from the design go with it.
    let domain_bridge_dir = artifacts.layout.domain_bridge_dir();
    if ospath::is_dir(&domain_bridge_dir) {
        files::rmtree(&domain_bridge_dir)?;
    }
    let mut output_paths = Vec::new();
    for mode in mode_payloads(artifacts, &structure_dir) {
        let (mode_key, _data, metadata) = mode?;
        let mode_dir = export_path(&domain_bridge_dir, &[&mode_key])?;
        let bridges = metadata.get("domain_bridges").map_or(&[][..], Value::items);
        output_paths.extend(write_domain_bridge_configs(bridges, &mode_dir)?);
    }
    Ok(output_paths)
}

/// Write the subsystem file of each system component per mode, with the parameter sets narrowed to it; returns
/// the written paths.
///
/// `subsystem/<mode>/<component>.subsystem.yaml` declares the component as the system builds it; a parameter
/// set of the system that also reaches other components is written beside it, holding the entries of this
/// component only.
pub fn export_component_subsystems(artifacts: &BuildArtifacts) -> Result<Vec<String>> {
    // The tree is wholly generated; files of components or modes gone from the design go with it.
    let subsystem_dir = artifacts.layout.subsystem_dir();
    files::rmtree_ignore_errors(&subsystem_dir);
    let system_file = ospath::basename(&artifacts.system_file);
    let mut output_paths: Vec<String> = Vec::new();

    let mut write = |path: String, header: String, data: &Map| -> Result<()> {
        files::make_parent_dirs(&path)?;
        let options = DumpOptions {
            sort_keys: false,
            default_flow_style: false,
            width: 1000,
        };
        let text = format!("# {header}\n{}", yaml::dump(&Value::Map(data.clone()), &options));
        files::write_text(&path, &text)?;
        output_paths.push(path);
        Ok(())
    };

    for (mode_key, mode_files) in &artifacts.component_subsystem_files {
        let mode_dir = export_path(&subsystem_dir, &[mode_key])?;
        for (name, component_files) in mode_files {
            let origin =
                format!("auto-generated by the autoware_system_designer from {system_file}, mode '{mode_key}'");
            write(
                export_path(&mode_dir, &[&format!("{name}{SUBSYSTEM_SUFFIX}")])?,
                format!("Subsystem of component '{name}', {origin}"),
                &component_files.subsystem,
            )?;
            for (set_name, data) in &component_files.parameter_sets {
                write(
                    export_path(
                        &mode_dir,
                        &["parameter_set", &format!("{set_name}{PARAMETER_SET_SUFFIX}.yaml")],
                    )?,
                    format!("Parameter set narrowed to component '{name}', {origin}"),
                    data,
                )?;
            }
        }
    }
    Ok(output_paths)
}

/// Generate parameter set templates from the exported JSON; returns the written paths of each mode.
pub fn export_parameter_set_templates(artifacts: &BuildArtifacts) -> Result<IndexMap<String, Vec<String>>> {
    let structure_dir = artifacts.layout.system_structure_dir();
    if artifacts.mode_keys.is_empty() {
        return Err(Error::deployment("Deployment instances are not initialized"));
    }

    let mut output_paths = IndexMap::new();
    for mode in mode_data(artifacts, &structure_dir) {
        let (mode_key, data) = mode?;
        let mode_parameter_dir = export_path(&artifacts.layout.parameter_set_dir(), &[&mode_key])?;
        files::makedirs(&mode_parameter_dir)?;

        let renderer = TemplateRenderer::new();

        let template_name = if mode_key != "default" {
            format!("{}_{mode_key}", artifacts.name())
        } else {
            artifacts.name().to_string()
        };
        let output_path_list = ParameterTemplateGenerator::generate_parameter_set_template_from_data(
            &data,
            &template_name,
            &renderer,
            &mode_parameter_dir,
        )?;

        LOGGER.info(format!(
            "Generated {} parameter set templates for mode: {mode_key}",
            output_path_list.len()
        ));
        output_paths.insert(mode_key, output_path_list);
    }

    Ok(output_paths)
}

/// Generate the subsystem launch file at launch/<name>.launch.xml under the output root; returns its path.
pub fn generate_subsystem_launch_file(artifacts: &BuildArtifacts) -> Result<String> {
    let structure_dir = artifacts.layout.system_structure_dir();
    let Some(subsystem) = &artifacts.subsystem_config else {
        return Err(PyError::attribute(&Value::Null, "name").into());
    };
    let output_file = ospath::join2(
        artifacts.layout.output_root_dir(),
        &subsystem_launch_file(&subsystem.name),
    );
    let (_, data, _) = match mode_payloads(artifacts, &structure_dir).next() {
        Some(mode) => mode?,
        // An export without a mode has nothing to launch.
        None => return Err(Error::unexpected_class("StopIteration", "")),
    };
    let file_path = ospath::pathlib_str(&subsystem.file_path.to_string_lossy());
    let package = match artifacts
        .deployment_package_name
        .as_deref()
        .filter(|name| !name.is_empty())
    {
        Some(package) => Some(package.to_string()),
        None => owning_package(&file_path)
            .and_then(|(name, _)| name)
            .filter(|name| !name.is_empty()),
    };
    let Some(package) = package else {
        let name = if file_path == "." {
            ""
        } else {
            ospath::basename(&file_path)
        };
        return Err(Error::validation(format!(
            "Subsystem {name}: the package that installs its launch file is unknown"
        )));
    };
    generate_subsystem_launcher(
        subsystem,
        &data,
        &output_file,
        &package,
        &artifacts.layout,
        &package_paths(artifacts)?,
    )
}

/// Share and source directories of every mapped package.
fn package_paths(artifacts: &BuildArtifacts) -> Result<PackagePaths> {
    let Some(registry) = &artifacts.config_registry else {
        return Err(PyError::attribute(&Value::Null, "package_paths").into());
    };
    let mut dirs: Vec<(String, &str)> = Vec::new();
    for (name, share_dir) in &registry.package_paths {
        dirs.push((share_dir.clone(), name));
        dirs.push((registry.get_package_source_path(name).unwrap_or_default(), name));
    }
    Ok(PackagePaths::new(&dirs))
}
