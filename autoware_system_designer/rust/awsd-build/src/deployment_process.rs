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

//! The process of a deployment build: the build stage, then every generation step that consumes its artifacts,
//! with a failure reported once at the boundary.

use std::rc::Rc;

use awsd_base::yaml::{self, Flavor};
use awsd_base::{ospath, Logger, Map, Result, Value};
use awsd_export::artifacts::BuildArtifacts;
use awsd_generate::generator::pipeline::{
    export_component_subsystems, export_parameter_set_templates, export_reference_latency, export_unit_packages,
    generate_build_scripts, generate_domain_bridge_configs, generate_launchers, generate_subsystem_launch_file,
};
use awsd_model::common::deployment_config::DeploymentConfig;
use awsd_model::model::fields;
use awsd_model::parser::yaml_parser::read_text;
use awsd_model::registry::config_registry::{format_duplicate_report, format_mismatch_hint, ConfigRegistry};
use awsd_model::subsystem::reader::is_subsystem_file;

use crate::deploy::build_deployment;

/// The logger of the package, which reports the steps of the process.
static PACKAGE_LOGGER: Logger = Logger::new("autoware_system_designer");
static LOGGER: Logger = Logger::new("autoware_system_designer.deployment_process");

/// The `workspace` list of a workspace.yaml; None without a file, a list or a readable document.
pub fn load_workspace_config(workspace_yaml: Option<&str>) -> Result<Option<Vec<Value>>> {
    let Some(workspace_yaml) = workspace_yaml.filter(|path| !path.is_empty()) else {
        return Ok(None);
    };
    if !ospath::is_file(workspace_yaml) {
        return Ok(None);
    }
    let text = match read_text(workspace_yaml) {
        Ok(text) => text,
        Err(error) => {
            LOGGER.warning(format!("Failed to read workspace.yaml '{workspace_yaml}': {error}"));
            return Ok(None);
        }
    };
    let data = match yaml::load(&text, Flavor::Safe) {
        Ok(data) => data,
        Err(error) => {
            LOGGER.warning(format!(
                "Failed to read workspace.yaml '{workspace_yaml}': {}",
                error.message
            ));
            return Ok(None);
        }
    };
    let data = if data.truthy() { data } else { Value::Map(Map::new()) };
    match fields::get_or_null(&data, "workspace")? {
        Value::List(workspace_list) => Ok(Some(workspace_list.clone())),
        _ => Ok(None),
    }
}

/// The configuration of a deployment build, as the deployment process makes it from its arguments: the
/// environment gives the defaults, so that a caller such as CMake controls the verbosity of the terminal.
pub fn deployment_config(
    deployment_file: &str,
    manifest_dir: &str,
    output_root_dir: &str,
    workspace_yaml: Option<&str>,
    package_name: Option<&str>,
) -> Result<DeploymentConfig> {
    let mut deploy_config = DeploymentConfig::from_env()?;
    deploy_config.deployment_file = deployment_file.to_string();
    deploy_config.manifest_dir = manifest_dir.to_string();
    deploy_config.output_root_dir = output_root_dir.to_string();
    deploy_config.workspace_config = load_workspace_config(workspace_yaml)?;
    deploy_config.deployment_package_name = package_name.filter(|name| !name.is_empty()).map(str::to_string);
    Ok(deploy_config)
}

/// Build a deployment and generate everything its export holds.
///
/// `deployment_file` is the deployments table, a system file, a subsystem file or a bare system name;
/// `manifest_dir` the directory of the per-package manifests, each listing the design files of a package;
/// `output_root_dir` the root directory of the generated exports; `package_name` the package that owns the
/// deployment, whose entities are searched first. With `unit_packages_only` the process stops after the system
/// structure and `unit_packages.json`.
///
/// A failure is logged once, with the hints of the registry, and returned.
pub fn build(
    deployment_file: &str,
    manifest_dir: &str,
    output_root_dir: &str,
    workspace_yaml: Option<&str>,
    package_name: Option<&str>,
    unit_packages_only: bool,
) -> Result<()> {
    let deploy_config = deployment_config(
        deployment_file,
        manifest_dir,
        output_root_dir,
        workspace_yaml,
        package_name,
    )?;
    deploy_config.set_logging();
    build_configured(deploy_config, unit_packages_only)
}

/// The process of `build` for a configuration that is made and whose logging is set.
pub fn build_configured(deploy_config: DeploymentConfig, unit_packages_only: bool) -> Result<()> {
    let mut artifacts: Option<BuildArtifacts> = None;
    let mut failed_registry: Option<Rc<ConfigRegistry>> = None;
    let outcome = run_steps(deploy_config, unit_packages_only, &mut artifacts, &mut failed_registry);
    let Err(mut error) = outcome else {
        return Ok(());
    };
    let registry = find_registry(artifacts.as_ref(), failed_registry.as_ref());
    let hints = registry_hints(registry.as_deref());
    if error.is_designer_error() {
        // The process boundary reports once: hints attach to the error and the whole block (message, context
        // frames, hints) renders in one log entry.
        for hint in hints {
            error.add_hint(hint);
        }
        LOGGER.error(error.render());
    } else {
        // The hints still apply to an unexpected failure, and they matter most where the error itself names no
        // design entity.
        for hint in hints {
            LOGGER.error(hint);
        }
    }
    Err(error)
}

/// The build stage and the generation steps; `artifacts` holds the artifacts once the build stage is done and
/// `failed_registry` the registry of a build stage that failed.
fn run_steps(
    deploy_config: DeploymentConfig,
    unit_packages_only: bool,
    artifacts: &mut Option<BuildArtifacts>,
    failed_registry: &mut Option<Rc<ConfigRegistry>>,
) -> Result<()> {
    let deployment_file = deploy_config.deployment_file.clone();

    // build stage: parse, build every mode, export system structure + manifest
    PACKAGE_LOGGER.info("Autoware System Designer: Building deployment...");
    let built = match build_deployment(deploy_config) {
        Ok(built) => built,
        Err(failure) => {
            *failed_registry = failure.config_registry;
            return Err(failure.error);
        }
    };
    let artifacts = &*artifacts.insert(built);

    PACKAGE_LOGGER.info("Autoware System Designer: Exporting unit packages...");
    export_unit_packages(artifacts)?;
    if unit_packages_only {
        PACKAGE_LOGGER.info("Autoware System Designer: Done!");
        return Ok(());
    }

    if is_subsystem_file(&deployment_file) {
        // A subsystem yields one flat launch file; it has no deployment of its own to script or template.
        PACKAGE_LOGGER.info("Autoware System Designer: Generating the subsystem launch file...");
        generate_subsystem_launch_file(artifacts)?;
        PACKAGE_LOGGER.info("Autoware System Designer: Done!");
        return Ok(());
    }

    // generators: consumers of the build artifacts
    PACKAGE_LOGGER.info("Autoware System Designer: Exporting parameter set template...");
    export_parameter_set_templates(artifacts)?;

    PACKAGE_LOGGER.info("Autoware System Designer: Exporting reference latency...");
    export_reference_latency(artifacts)?;

    PACKAGE_LOGGER.info("Autoware System Designer: Generating launch files...");
    generate_launchers(artifacts)?;

    PACKAGE_LOGGER.info("Autoware System Designer: Exporting component subsystems...");
    export_component_subsystems(artifacts)?;

    PACKAGE_LOGGER.info("Autoware System Designer: Generating domain bridge configurations...");
    generate_domain_bridge_configs(artifacts)?;

    PACKAGE_LOGGER.info("Autoware System Designer: Generating build scripts...");
    generate_build_scripts(artifacts)?;

    PACKAGE_LOGGER.info("Autoware System Designer: Done!");
    Ok(())
}

/// Registry of the build that failed, or the build artifacts' when the build completed.
pub fn find_registry(
    artifacts: Option<&BuildArtifacts>,
    failed_registry: Option<&Rc<ConfigRegistry>>,
) -> Option<Rc<ConfigRegistry>> {
    failed_registry
        .cloned()
        .or_else(|| artifacts.and_then(|artifacts| artifacts.config_registry.clone()))
}

/// Duplicate-name and newer-version hints recorded by the registry.
pub fn registry_hints(registry: Option<&ConfigRegistry>) -> Vec<String> {
    let Some(registry) = registry else {
        return Vec::new();
    };
    let mut hints = Vec::new();
    let duplicates = registry.used_duplicates();
    if !duplicates.is_empty() {
        hints.push(format!(
            "Note: {} duplicated entity name(s) are used by this deployment. This may have contributed to the \
             error:\n{}",
            duplicates.len(),
            format_duplicate_report(&duplicates)
        ));
    }
    if !registry.newer_version_files.is_empty() {
        hints.push(format_mismatch_hint(&registry.newer_version_files));
    }
    hints
}
