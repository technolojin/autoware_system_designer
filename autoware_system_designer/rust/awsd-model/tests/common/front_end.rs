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

//! The front end of a deployment build as `deploy.py` and `deployment_process.py` run it, up to the system the
//! builder starts from: the manifests, the registry, the build target and the selection policy.

#![allow(dead_code)]

use std::rc::Rc;

use awsd_base::paths::{canonical_path, is_within};
use awsd_base::yaml::{self, Flavor};
use awsd_base::{ospath, Logger, Map, Result, Value};
use awsd_model::common::deployment_config::DeploymentConfig;
use awsd_model::model::config::Config;
use awsd_model::model::fields;
use awsd_model::parser::data_validator::split_package_qualifier;
use awsd_model::parser::yaml_parser::read_text;
use awsd_model::registry::config_registry::{ConfigRegistry, RegistryOptions};
use awsd_model::workspace::manifest::{load_workspace_manifest, WorkspaceManifest};
use awsd_model::workspace::target::{parse_build_target, target_system_config, BuildTarget};
use indexmap::IndexMap;

static LOGGER: Logger = Logger::new("autoware_system_designer.deploy");
static PROCESS_LOGGER: Logger = Logger::new("autoware_system_designer.deployment_process");

/// What the front end has read when it ends or fails.
#[derive(Default)]
pub struct FrontEnd {
    pub manifest: Option<WorkspaceManifest>,
    pub registry: Option<ConfigRegistry>,
    pub target: Option<BuildTarget>,
    pub system_config: Option<Rc<Config>>,
}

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
            PROCESS_LOGGER.warning(format!("Failed to read workspace.yaml '{workspace_yaml}': {error}"));
            return Ok(None);
        }
    };
    let data = match yaml::load(&text, Flavor::Safe) {
        Ok(data) => data,
        Err(error) => {
            PROCESS_LOGGER.warning(format!(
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

/// Directory of the deployment target; None when the target is a bare entity name.
pub fn anchor_from_input(input_path: &str) -> Option<String> {
    if input_path.is_empty() || !ospath::is_file(input_path) {
        return None;
    }
    Some(parent(&canonical_path(input_path)))
}

/// `str(Path(path).parent)`.
fn parent(path: &str) -> String {
    let path = ospath::pathlib_str(path);
    match path.rfind('/') {
        Some(0) => "/".to_string(),
        Some(index) => path[..index].to_string(),
        None => ".".to_string(),
    }
}

/// `len(Path(path).parts)`.
fn part_count(path: &str) -> usize {
    let path = ospath::pathlib_str(path);
    usize::from(path.starts_with('/')) + path.split('/').filter(|part| !part.is_empty() && *part != ".").count()
}

/// Registered package whose directory holds a file, the innermost one; None when none does.
pub fn containing_package(package_paths: &IndexMap<String, String>, file_path: &str) -> Option<String> {
    let file_path = canonical_path(file_path);
    let mut innermost: Option<(&str, usize)> = None;
    for (name, path) in package_paths {
        if path.is_empty() || !is_within(&file_path, &canonical_path(path)) {
            continue;
        }
        let depth = part_count(&canonical_path(path));
        if innermost.map_or(true, |(_, best)| depth > best) {
            innermost = Some((name, depth));
        }
    }
    innermost.map(|(name, _)| name.to_string())
}

/// Pin the anchor and preferred package to the target system before the first memoizing lookup.
pub fn finalize_selection_policy(
    system_name: &str,
    config_registry: &ConfigRegistry,
    file_package_map: &IndexMap<String, String>,
) -> Result<()> {
    if config_registry.anchor_dir().is_some() && config_registry.deployment_package_name().is_some() {
        return Ok(());
    }
    let Some(group) = config_registry.system_group(system_name) else {
        // The lookup of the target raises the canonical not-found error.
        return Ok(());
    };
    let (package, _) = split_package_qualifier(system_name);
    let picked = match group.choose(&config_registry.selection_policy(), package) {
        Ok(picked) => picked,
        // The lookup of the target raises the canonical error for a package lacking the system.
        Err(error) if error.is_validation() => return Ok(()),
        Err(error) => return Err(error),
    };
    let picked_path = canonical_path(&picked.file_path.to_string_lossy());
    let declared_by_deployment = config_registry.declared_by_deployment(&group);
    if config_registry.deployment_package_name().is_none() {
        let package_name = file_package_map
            .get(&picked_path)
            .filter(|package_name| !package_name.is_empty())
            .cloned()
            .or_else(|| picked.package.clone());
        config_registry.set_deployment_package_name(package_name);
    }
    if config_registry.anchor_dir().is_none() {
        if group.is_duplicated() && package.is_none() && !declared_by_deployment {
            LOGGER.warning(format!(
                "Deployment target '{system_name}' is a bare entity name with duplicated definitions; the anchor \
                 comes from the load-order pick:\n{}",
                group.describe()
            ));
        }
        config_registry.set_anchor_dir(Some(parent(&picked_path)));
    }
    Ok(())
}

/// Load YAML manifests and resolve the target system config; `front_end` keeps what was read before a fault.
pub fn resolve_target(front_end: &mut FrontEnd, deploy_config: &DeploymentConfig) -> Result<()> {
    let manifest = &*front_end
        .manifest
        .insert(load_workspace_manifest(&deploy_config.manifest_dir)?);
    let file_package_map = &manifest.file_package_map;
    let anchor_dir = deploy_config
        .anchor_dir
        .clone()
        .filter(|anchor_dir| !anchor_dir.is_empty())
        .or_else(|| anchor_from_input(&deploy_config.deployment_file));
    let config_registry = ConfigRegistry::new(
        &manifest.design_files,
        RegistryOptions {
            package_paths: manifest.package_paths.clone(),
            file_package_map: file_package_map.clone(),
            package_source_paths: manifest.package_source_paths.clone(),
            workspace_config: deploy_config.workspace_config.clone(),
            strict: deploy_config.strict,
            anchor_dir,
        },
    )?;
    let config_registry = &*front_end.registry.insert(config_registry);
    config_registry.set_deployment_package_name(
        deploy_config
            .deployment_package_name
            .clone()
            .filter(|package| !package.is_empty())
            .or_else(|| {
                file_package_map
                    .get(&canonical_path(&deploy_config.deployment_file))
                    .cloned()
            }),
    );

    LOGGER.info(format!(
        "deployment init Deployment file: {}",
        deploy_config.deployment_file
    ));

    // Resolve input target (could be deployment file or system-only file)
    let target = &*front_end
        .target
        .insert(parse_build_target(&deploy_config.deployment_file)?);
    if config_registry.deployment_package_name().is_none() {
        if let Some(file_path) = &target.file_path {
            config_registry.set_deployment_package_name(containing_package(&config_registry.package_paths, file_path));
        }
    }

    // Ranking inputs must be final before the first memoizing lookup.
    finalize_selection_policy(&target.system_name, config_registry, file_package_map)?;

    let system_config = target_system_config(target, config_registry)?;
    LOGGER.info(format!(
        "Resolved system file path from registry: {}",
        system_config.file_path.display()
    ));
    front_end.system_config = Some(system_config);
    Ok(())
}
