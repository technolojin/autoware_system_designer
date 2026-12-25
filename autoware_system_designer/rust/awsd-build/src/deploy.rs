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

//! Deployment pipeline orchestrator.
//!
//! `DeploymentBuilder::build` parses the workspace, builds every mode, exports the system-structure JSON, and
//! returns `BuildArtifacts`, the complete input of every generation step in `generator::pipeline`.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use awsd_base::paths::{canonical_path, export_path, is_within};
use awsd_base::{log, ospath, pyfmt, Error, ErrorKind, Logger, Map, Result, SourceLocation, Value};
use awsd_export::artifacts::{deploy_argument_names, save_artifacts_manifest, BuildArtifacts};
use awsd_export::common::export_layout::ExportLayout;
use awsd_export::structure::component_interface::component_subsystem_records;
use awsd_export::structure::json_io::{extract_system_structure_data, launcher_compute_units, save_system_structure};
use awsd_export::structure::launcher_args::launcher_var_names;
use awsd_model::common::deployment_config::DeploymentConfig;
use awsd_model::model::config::{Config, SystemConfig, EXPERIMENTAL_FILE_SUFFIXES};
use awsd_model::model::fields::{self, PyError};
use awsd_model::parser::data_validator::split_package_qualifier;
use awsd_model::registry::config_registry::{format_duplicate_report, ConfigRegistry, RegistryOptions};
use awsd_model::subsystem::reader::{KIND_SUBSYSTEM, SUBSYSTEM_SUFFIX};
use awsd_model::subsystem::system::subsystem_record;
use awsd_model::workspace::manifest::load_workspace_manifest;
use awsd_model::workspace::target::{parse_build_target, target_system_config, BuildTarget};
use indexmap::{IndexMap, IndexSet};

use crate::builder::component_subsystems::component_subsystem_files;
use crate::builder::compute_units::{deployment_compute_unit_records, warn_default_communication_domains};
use crate::builder::deployment_instance::DeploymentInstance;
use crate::builder::ee_architecture::{
    peripheral_arguments, registry_device_lookup, resolve_ee_architecture, EeError, EeResult,
};
use crate::builder::export::instance_to_json::{collect_system_structure, save_system_structure_snapshot};
use crate::builder::instances::node_groups::external_containers;
use crate::builder::modes::{apply_mode_configuration, select_modes};
use crate::builder::parameters::parameter_set_applier::{warn_unmatched_entries, ParameterSetEntry};

static LOGGER: Logger = Logger::new("autoware_system_designer.deploy");

pub const EE_ARCHITECTURE_SUFFIX: &str = ".ee_architecture";

/// Outcome of building one mode of a system.
#[derive(Default)]
pub struct ModeBuildResult {
    pub mode_key: String,
    /// System configuration with the mode applied, as the build resolved it.
    pub system_config: Option<Rc<Config>>,
    pub instance: Option<DeploymentInstance>,
    /// Exported system structure payload.
    pub structure: Value,
    /// Compute units the mode gets launchers for.
    pub launch_units: Vec<String>,
    /// Stage snapshots saved while the instance was populated, by step.
    pub snapshots: IndexMap<String, Value>,
    /// `$(var ...)` references reaching a launcher that name no variable or argument, with their locations.
    pub undefined_variables: IndexMap<String, Vec<String>>,
    /// Values holding `$(command ...)`, by source location.
    pub command_uses: IndexMap<String, String>,
    /// Design files and system-level parameter files the build read.
    pub read_files: Vec<String>,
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

/// A build that failed, with the registry it read: failure hints read the registry when the build aborts.
#[derive(Debug)]
pub struct BuildFailure {
    pub error: Box<Error>,
    pub config_registry: Option<Rc<ConfigRegistry>>,
}

/// Parse the workspace, build every mode, and export the system structure.
pub struct DeploymentBuilder {
    pub deploy_config: DeploymentConfig,
    pub config_registry: Option<Rc<ConfigRegistry>>,
    package_paths: IndexMap<String, String>,
    workspace_root: Option<String>,
    target: Option<BuildTarget>,
    /// Undefined `$(var ...)` references per mode: name -> source locations.
    pub undefined_variables: IndexMap<String, IndexMap<String, Vec<String>>>,
    /// Parameter set entries of every mode, with whether a mode has a target node.
    pub parameter_set_entries: IndexMap<ParameterSetEntry, bool>,
    /// Defects of the domain bridges of each mode.
    pub domain_bridge_issues: IndexMap<String, Vec<String>>,
    /// Compute units placed in the default communication domain, over every mode.
    pub defaulted_compute_units: IndexMap<String, String>,
    /// Values holding `$(command ...)`, by source location, over every mode.
    pub command_uses: IndexMap<String, String>,
    /// Built system structure of each mode.
    structures: IndexMap<String, Value>,
    /// System configuration each mode was built from.
    mode_configs: IndexMap<String, Rc<Config>>,
}

impl DeploymentBuilder {
    pub fn new(deploy_config: DeploymentConfig) -> DeploymentBuilder {
        DeploymentBuilder {
            deploy_config,
            config_registry: None,
            package_paths: IndexMap::new(),
            workspace_root: None,
            target: None,
            undefined_variables: IndexMap::new(),
            parameter_set_entries: IndexMap::new(),
            domain_bridge_issues: IndexMap::new(),
            defaulted_compute_units: IndexMap::new(),
            command_uses: IndexMap::new(),
            structures: IndexMap::new(),
            mode_configs: IndexMap::new(),
        }
    }

    /// The build target, once it is resolved.
    pub fn target(&self) -> Option<&BuildTarget> {
        self.target.as_ref()
    }

    /// Install share directory of each package of the workspace.
    pub fn package_paths(&self) -> &IndexMap<String, String> {
        &self.package_paths
    }

    /// The registry of the build; the failure of a build that has none yet.
    fn registry(&self) -> Result<&Rc<ConfigRegistry>> {
        self.config_registry
            .as_ref()
            .ok_or_else(|| Error::unexpected("the build target is not resolved"))
    }

    /// Build the deployment up to its artifacts and their manifest.
    ///
    /// When the build fails the builder keeps the registry it read, for the failure hints.
    pub fn build(&mut self) -> Result<BuildArtifacts> {
        let (system_config, mut artifacts) = self.build_mode_structures()?;
        self.resolve_ee_architectures(&system_config, &mut artifacts)?;
        self.check_used_duplicates()?;
        self.check_undefined_variables(&artifacts)?;
        warn_unmatched_entries(&self.parameter_set_entries);
        warn_default_communication_domains(&self.defaulted_compute_units);
        self.check_domain_bridge_issues()?;
        self.report_command_substitutions();
        self.collect_package_resolution(&mut artifacts)?;
        save_artifacts_manifest(&artifacts)?;
        Ok(artifacts)
    }

    /// Resolve the target and build every mode of its system, up to the exported system structures.
    pub fn build_mode_instances(&mut self) -> Result<BuildArtifacts> {
        self.build_mode_structures().map(|(_, artifacts)| artifacts)
    }

    fn build_mode_structures(&mut self) -> Result<(SystemConfig, BuildArtifacts)> {
        let (system_config, deploy_variants) = self.resolve_target()?;
        let Some(system_config) = system_config.as_system() else {
            return Err(Error::unexpected("the build target is no system"));
        };
        let system_config = Self::with_peripheral_arguments(system_config)?;
        let mut artifacts = self.init_artifacts(&system_config, deploy_variants)?;
        Self::check_deploy_arguments(&artifacts)?;
        self.build_modes(&system_config, &mut artifacts)?;
        Ok((system_config, artifacts))
    }

    /// Load YAML manifests and resolve the target system config.
    pub fn resolve_target(&mut self) -> Result<(Rc<Config>, Vec<Value>)> {
        let deploy_config = &self.deploy_config;
        let manifest = load_workspace_manifest(&deploy_config.manifest_dir)?;
        self.package_paths = manifest.package_paths.clone();
        self.workspace_root = manifest.workspace_root.clone();
        let anchor_dir = deploy_config
            .anchor_dir
            .clone()
            .filter(|anchor_dir| !anchor_dir.is_empty())
            .or_else(|| Self::anchor_from_input(&deploy_config.deployment_file));
        let config_registry = &**self.config_registry.insert(Rc::new(ConfigRegistry::new(
            &manifest.design_files,
            RegistryOptions {
                package_paths: manifest.package_paths.clone(),
                file_package_map: manifest.file_package_map.clone(),
                package_source_paths: manifest.package_source_paths.clone(),
                workspace_config: deploy_config.workspace_config.clone(),
                strict: deploy_config.strict,
                anchor_dir,
            },
        )?));
        config_registry.set_deployment_package_name(
            deploy_config
                .deployment_package_name
                .clone()
                .filter(|package| !package.is_empty())
                .or_else(|| {
                    manifest
                        .file_package_map
                        .get(&canonical_path(&deploy_config.deployment_file))
                        .cloned()
                }),
        );

        LOGGER.info(format!(
            "deployment init Deployment file: {}",
            deploy_config.deployment_file
        ));

        // Resolve input target (could be deployment file or system-only file)
        let target = &*self.target.insert(parse_build_target(&deploy_config.deployment_file)?);
        if config_registry.deployment_package_name().is_none() {
            if let Some(file_path) = &target.file_path {
                config_registry
                    .set_deployment_package_name(Self::containing_package(&config_registry.package_paths, file_path));
            }
        }

        // Ranking inputs must be final before the first memoizing lookup.
        Self::finalize_selection_policy(&target.system_name, config_registry, &manifest.file_package_map)?;

        let system_config = target_system_config(target, config_registry)?;

        LOGGER.info(format!(
            "Resolved system file path from registry: {}",
            system_config.file_path.display()
        ));
        Ok((system_config, target.deploy_list.clone()))
    }

    /// Pin the anchor and preferred package to the target system before the first memoizing lookup.
    fn finalize_selection_policy(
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
                    "Deployment target '{system_name}' is a bare entity name with duplicated definitions; the \
                     anchor comes from the load-order pick:\n{}",
                    group.describe()
                ));
            }
            config_registry.set_anchor_dir(Some(parent(&picked_path)));
        }
        Ok(())
    }

    /// The artifacts of the target before any mode is built: where the exports go and what the target declares.
    pub fn init_artifacts(&self, system_config: &SystemConfig, deploy_variants: Vec<Value>) -> Result<BuildArtifacts> {
        let layout = ExportLayout::new(self.deploy_config.output_root_dir.as_str(), system_config.name.as_str())?;
        let subsystem = self.target.as_ref().and_then(|target| target.subsystem.as_ref());
        let subsystem_record = match subsystem.map(subsystem_record) {
            Some(Value::Map(record)) => Some(record),
            _ => None,
        };
        let config_registry = self.config_registry.as_ref();
        let workspace_root = self.export_workspace_root();
        let mut artifacts = BuildArtifacts::new(
            layout,
            system_config.file_path.display().to_string(),
            ospath::realpath(&ospath::pathlib_str(&self.deploy_config.output_root_dir)),
            config_registry.and_then(|registry| registry.deployment_package_name()),
            Self::collect_system_argument_names(system_config),
            deploy_variants,
        );
        if subsystem.is_some() {
            artifacts.kind = KIND_SUBSYSTEM.to_string();
        }
        artifacts.subsystem = subsystem_record;
        artifacts.subsystem_config = subsystem.cloned();
        artifacts.workspace_root = workspace_root;
        if let Some(registry) = config_registry {
            artifacts.file_package_map = registry.file_package_map.clone();
        }
        artifacts.config_registry = config_registry.cloned();
        Ok(artifacts)
    }

    /// Copy of the system declaring a system argument for each node parameter a peripheral takes from the E/E
    /// architecture; the registry's system stays as its file declares it.
    pub fn with_peripheral_arguments(system_config: &SystemConfig) -> Result<SystemConfig> {
        let mut declared: Vec<Value> = system_config
            .arguments
            .items()
            .iter()
            .filter(|argument| argument.is_map())
            .map(|argument| argument.get("name").cloned().unwrap_or(Value::Null))
            .collect();
        let mut added = Vec::new();
        for entry in peripheral_arguments(&system_config.peripherals)? {
            let argument = Value::from(entry.argument.as_str());
            if declared.contains(&argument) {
                LOGGER.warning(format!(
                    "System {} declares argument '{}', which parameter '{}' of peripheral '{}' is bound by; the \
                     system's own argument is kept",
                    system_config.full_name, entry.argument, entry.parameter, entry.peripheral
                ));
                continue;
            }
            declared.push(argument);
            let mut record = Map::new();
            record.insert("name", entry.argument.clone());
            record.insert(
                "description",
                format!(
                    "{} of peripheral '{}', set by the E/E architecture",
                    entry.value.py_str(),
                    entry.peripheral
                ),
            );
            added.push(Value::Map(record));
        }
        let mut system_config = system_config.clone();
        if added.is_empty() {
            return Ok(system_config);
        }
        let mut arguments = if system_config.arguments.truthy() {
            fields::iterate(&system_config.arguments)?
        } else {
            Vec::new()
        };
        arguments.extend(added);
        system_config.arguments = Value::List(arguments);
        Ok(system_config)
    }

    /// Resolve the E/E architectures the deployments table lists; one that fails warns and is left out.
    fn resolve_ee_architectures(&self, system_config: &SystemConfig, artifacts: &mut BuildArtifacts) -> Result<()> {
        let listed: &[String] = self
            .target
            .as_ref()
            .map_or(&[], |target| target.ee_architectures.as_slice());
        let duplicates: BTreeSet<&str> = listed
            .iter()
            .filter(|name| listed.iter().filter(|other| other == name).count() > 1)
            .map(String::as_str)
            .collect();
        if !duplicates.is_empty() {
            let duplicates: Vec<&str> = duplicates.into_iter().collect();
            LOGGER.warning(format!(
                "E/E architecture(s) {} are listed more than once in the deployments table",
                pyfmt::str_list_repr(&duplicates)
            ));
        }
        let names: IndexSet<String> = listed
            .iter()
            .map(|name| name.strip_suffix(EE_ARCHITECTURE_SUFFIX).unwrap_or(name).to_string())
            .collect();
        if !names.is_empty() {
            let registry = self.registry()?;
            let local = ConfigRegistry::new(
                &self.local_ee_design_files()?,
                RegistryOptions {
                    package_paths: registry.package_paths.clone(),
                    file_package_map: registry.file_package_map.clone(),
                    ..RegistryOptions::default()
                },
            )?;
            let mode_configs: Vec<&SystemConfig> = self
                .mode_configs
                .values()
                .filter_map(|config| config.as_system())
                .collect();
            for name in &names {
                let resolve = || -> EeResult<Value> {
                    let config = local.get_ee_architecture(name, None)?;
                    let Config::EeArchitecture(architecture) = &*config else {
                        return Err(Error::unexpected("the registry gave no E/E architecture").into());
                    };
                    let lookup = registry_device_lookup(&local);
                    resolve_ee_architecture(
                        architecture,
                        system_config,
                        Some(&lookup),
                        Some(&self.structures),
                        Some(&mode_configs),
                    )
                };
                match resolve() {
                    Ok(record) => artifacts.ee_architectures.push(record),
                    Err(error) if error.is_validation() => {
                        LOGGER.warning(format!(
                            "E/E architecture '{name}' is left out of the build: {}",
                            error.message()
                        ));
                    }
                    // experimental format: a malformed description never fails the build
                    Err(error) => {
                        LOGGER.warning(format!(
                            "E/E architecture '{name}' is left out of the build: malformed description ({}: {})",
                            error.class_name(),
                            error.message()
                        ));
                        LOGGER.debug("E/E architecture resolution failure");
                    }
                }
            }
        }
        Self::bind_deploy_architectures(artifacts, system_config, &names).map_err(EeError::into)
    }

    /// E/E architecture and device files of the package holding the deployments table.
    ///
    /// They are local to that package, like the deployments table, and never looked up across the workspace.
    fn local_ee_design_files(&self) -> Result<Vec<String>> {
        let root = self.deployment_package_root()?;
        let mut files = Vec::new();
        for suffix in EXPERIMENTAL_FILE_SUFFIXES {
            rglob_suffix(&root, suffix, &mut files);
        }
        files.sort();
        LOGGER.debug(format!(
            "E/E design files of package '{root}': {}",
            pyfmt::str_list_repr(&files)
        ));
        Ok(files)
    }

    /// Registered package whose directory holds a file, the innermost one; None when none does.
    fn containing_package(package_paths: &IndexMap<String, String>, file_path: &str) -> Option<String> {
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

    /// Package directory of the deployments table: the registered package containing it, else the nearest
    /// directory with a package.xml, else the table's own directory.
    fn deployment_package_root(&self) -> Result<String> {
        let table = ospath::pathlib_str(&canonical_path(&self.deploy_config.deployment_file));
        let mut innermost: Option<(String, usize)> = None;
        for path in self.registry()?.package_paths.values() {
            if path.is_empty() || !is_within(&table, &canonical_path(path)) {
                continue;
            }
            let directory = ospath::pathlib_str(&canonical_path(path));
            let depth = part_count(&directory);
            if innermost.as_ref().map_or(true, |(_, best)| depth > *best) {
                innermost = Some((directory, depth));
            }
        }
        if let Some((directory, _)) = innermost {
            return Ok(directory);
        }
        let mut directory = parent(&table);
        loop {
            if ospath::is_file(&ospath::join2(&directory, "package.xml")) {
                return Ok(directory);
            }
            let above = parent(&directory);
            if above == directory {
                break;
            }
            directory = above;
        }
        Ok(parent(&table))
    }

    /// Set the peripheral arguments of each deploy from the E/E architecture it names.
    ///
    /// A deploy naming an architecture the build has no record of keeps no architecture and binds the arguments
    /// by hand; an argument the deploy sets itself keeps the deploy's value.
    fn bind_deploy_architectures(
        artifacts: &mut BuildArtifacts,
        system_config: &SystemConfig,
        names: &IndexSet<String>,
    ) -> EeResult<()> {
        let mut records: IndexMap<Value, Value> = IndexMap::new();
        for record in &artifacts.ee_architectures {
            records.insert(fields::item(record, "name")?.clone(), record.clone());
        }
        let bound: BTreeSet<String> = peripheral_arguments(&system_config.peripherals)?
            .into_iter()
            .map(|entry| entry.argument)
            .collect();
        let bound: Vec<String> = bound.into_iter().collect();
        let listed: Vec<&str> = names.iter().map(String::as_str).collect();
        for deploy_item in artifacts.deploy_variants.iter_mut() {
            let Value::Map(deploy_item) = deploy_item else {
                return Err(PyError::attribute(deploy_item, "pop").into());
            };
            let deploy_name = deploy_item.get("name").map_or("None".to_string(), Value::py_str);
            let mut name = match deploy_item.remove("ee_architecture") {
                None | Some(Value::Null) => None,
                Some(Value::Str(name)) => Some(name.strip_suffix(EE_ARCHITECTURE_SUFFIX).unwrap_or(&name).to_string()),
                Some(other) => return Err(PyError::attribute(&other, "removesuffix").into()),
            };
            if let Some(named) = &name {
                if !records.contains_key(&Value::from(named.as_str())) {
                    let reason = if names.contains(named) {
                        "failed to resolve".to_string()
                    } else {
                        format!("the deployments table does not list {}", pyfmt::str_list_repr(&listed))
                    };
                    LOGGER.warning(format!(
                        "Deployment '{deploy_name}' names E/E architecture '{named}', which {reason}"
                    ));
                    name = None;
                }
            }
            let Some(name) = name else {
                if !bound.is_empty() {
                    LOGGER.warning(format!(
                        "Deployment '{deploy_name}' has no E/E architecture; its launches bind argument(s) {} by hand",
                        pyfmt::str_list_repr(&bound)
                    ));
                }
                continue;
            };
            deploy_item.insert("ee_architecture", name.as_str());
            let mut arguments = match deploy_item.get("arguments") {
                Some(arguments) if arguments.truthy() => fields::iterate(arguments)?,
                _ => Vec::new(),
            };
            let given: Vec<Value> = arguments
                .iter()
                .filter(|argument| argument.is_map())
                .map(|argument| argument.get("name").cloned().unwrap_or(Value::Null))
                .collect();
            let Some(record) = records.get(&Value::from(name.as_str())) else {
                continue;
            };
            for peripheral in fields::iterate(fields::item(record, "peripherals")?)? {
                for parameter in fields::iterate(fields::item(&peripheral, "parameters")?)? {
                    let argument = fields::item(&parameter, "argument")?;
                    if given.contains(argument) {
                        LOGGER.warning(format!(
                            "Deployment '{deploy_name}' sets argument '{}', which E/E architecture '{name}' sets; \
                             the deployment's value is kept",
                            argument.py_str()
                        ));
                        continue;
                    }
                    let mut entry = Map::new();
                    entry.insert("name", argument.clone());
                    entry.insert("value", fields::item(&parameter, "resolved")?.clone());
                    arguments.push(Value::Map(entry));
                }
            }
            deploy_item.insert("arguments", Value::List(arguments));
        }
        Ok(())
    }

    /// Token base for exported paths; None when the export tree sits outside the workspace.
    ///
    /// The root is re-derived on load from where the export tree resides, which only works while the tree is
    /// under the root; otherwise paths are exported absolute.
    fn export_workspace_root(&self) -> Option<String> {
        let root = self.workspace_root.as_deref().filter(|root| !root.is_empty())?;
        if !is_within(&self.deploy_config.output_root_dir, root) {
            LOGGER.info(format!(
                "Export directory '{}' is outside the workspace root '{root}'; exporting absolute paths.",
                self.deploy_config.output_root_dir
            ));
            return None;
        }
        Some(root.to_string())
    }

    fn collect_system_argument_names(system_config: &SystemConfig) -> Vec<String> {
        let mut result: Vec<String> = Vec::new();
        for argument in system_config.arguments.items() {
            if !argument.is_map() {
                continue;
            }
            let Some(name) = argument.get_str("name").filter(|name| !name.is_empty()) else {
                continue;
            };
            if !result.iter().any(|seen| seen == name) {
                result.push(name.to_string());
            }
        }
        result
    }

    /// Directory of the deployment target; None when the target is a bare entity name.
    fn anchor_from_input(input_path: &str) -> Option<String> {
        if input_path.is_empty() || !ospath::is_file(input_path) {
            return None;
        }
        Some(parent(&canonical_path(input_path)))
    }

    /// Build one mode of the system and export its system structure.
    ///
    /// The result holds what the build reached when it failed: the instance and the snapshots saved so far.
    fn build_mode(
        &self,
        mode_name: &Value,
        system_config: &SystemConfig,
        artifacts: &BuildArtifacts,
        result: &mut ModeBuildResult,
    ) -> Result<()> {
        let config_registry = self.registry()?;
        let mode_config = apply_mode_configuration(system_config, mode_name)?;
        let mode_suffix = if mode_name.truthy() {
            format!("_{}", mode_name.py_str())
        } else {
            String::new()
        };
        let instance = DeploymentInstance::new(&format!("{}{mode_suffix}", artifacts.name()))?;
        result.instance = Some(instance.clone());
        config_registry.start_recording_files();
        config_registry.record_file(&system_config.file_path.display().to_string());

        // Saves the intermediate snapshots during instance population.
        let stage_snapshots = self.deploy_config.stage_snapshots;
        let snapshot_store: RefCell<IndexMap<String, Value>> = RefCell::new(IndexMap::new());
        let mode_key = result.mode_key.clone();
        let snapshot_callback = |step: &str, error: Option<&Error>| -> Result<()> {
            let snapshot_path = export_path(
                &artifacts.layout.system_structure_dir(),
                &[&format!("{mode_key}_{step}.json")],
            )?;
            if error.is_none() && !stage_snapshots {
                // A snapshot left by an earlier build would describe another design.
                if ospath::exists(&snapshot_path) {
                    std::fs::remove_file(&snapshot_path)?;
                }
                return Ok(());
            }
            let payload = save_system_structure_snapshot(
                &snapshot_path,
                &instance,
                artifacts.name(),
                &mode_key,
                step,
                error,
                artifacts.workspace_root.as_deref(),
            )?;
            snapshot_store.borrow_mut().insert(step.to_string(), payload);
            Ok(())
        };
        let outcome = instance.set_system(
            mode_config,
            config_registry,
            &self.package_paths,
            Some(&snapshot_callback),
            &Self::domain_bridge_config_dir(artifacts, &result.mode_key),
        );
        result.snapshots = snapshot_store.into_inner();
        result.system_config = instance.system_config();
        outcome?;
        result.read_files = config_registry.recorded_files();
        result.structure = self.export_mode_structure(&result.mode_key, &instance, artifacts)?;
        // A subsystem is launched through its entry launch file; it has no unit launchers.
        if artifacts.kind != KIND_SUBSYSTEM {
            let (data, metadata) = extract_system_structure_data(&result.structure)?;
            result.launch_units = launcher_compute_units(&data, &metadata);
        }
        if let Some(resolver) = instance.parameter_resolver() {
            result.command_uses = resolver.command_uses();
            let undefined = resolver.undefined_variables();
            if !undefined.is_empty() {
                // A reference overridden before it reaches a launcher binds nothing at launch time.
                let launched = launcher_var_names(&result.structure, false);
                result.undefined_variables = undefined
                    .into_iter()
                    .filter(|(name, _)| launched.contains(name))
                    .collect();
            }
        }
        Ok(())
    }

    /// Launch-time location of a mode's domain bridge configurations: in the installed deployment package.
    fn domain_bridge_config_dir(artifacts: &BuildArtifacts, mode_key: &str) -> String {
        match artifacts
            .deployment_package_name
            .as_deref()
            .filter(|name| !name.is_empty())
        {
            Some(package_name) => format!(
                "$(find-pkg-share {package_name})/{}/{mode_key}",
                artifacts.layout.domain_bridge_dir_in_package()
            ),
            None => ospath::join2(&ospath::realpath(&artifacts.layout.domain_bridge_dir()), mode_key),
        }
    }

    /// Serialize one mode's DeploymentInstance to the system-structure JSON.
    fn export_mode_structure(
        &self,
        mode_key: &str,
        deploy_instance: &DeploymentInstance,
        artifacts: &BuildArtifacts,
    ) -> Result<Value> {
        let structure_payload = collect_system_structure(deploy_instance, artifacts.name(), mode_key)?;
        let structure_path = export_path(&artifacts.layout.system_structure_dir(), &[&format!("{mode_key}.json")])?;
        save_system_structure(&structure_path, &structure_payload, artifacts.workspace_root.as_deref())?;
        Ok(structure_payload)
    }

    /// Build every mode of the system; a mode that fails ends the build with the mode named in the error.
    pub fn build_modes(&mut self, system_config: &SystemConfig, artifacts: &mut BuildArtifacts) -> Result<()> {
        let (mode_names, default_mode) = select_modes(system_config)?;
        let default_mode = default_mode.py_str();
        artifacts.default_mode = default_mode.clone();
        if system_config.modes.truthy() {
            let listed: Vec<String> = mode_names.iter().map(Value::py_repr).collect();
            LOGGER.info(format!(
                "Building deployment for {} modes: [{}], default: {default_mode}",
                mode_names.len(),
                listed.join(", ")
            ));
        } else {
            LOGGER.info("Building deployment with single 'default' mode");
        }

        for mode_name in &mode_names {
            let mode_key = if mode_name.truthy() {
                mode_name.py_str()
            } else {
                default_mode.clone()
            };
            let mut result = ModeBuildResult {
                mode_key: mode_key.clone(),
                ..ModeBuildResult::default()
            };
            let outcome = self
                .build_mode(mode_name, system_config, artifacts, &mut result)
                .and_then(|()| self.collect_mode_result(&result, artifacts));
            let snapshots: Map = result
                .snapshots
                .iter()
                .map(|(step, payload)| (Value::from(step.as_str()), payload.clone()))
                .collect();
            artifacts
                .system_structure_snapshots
                .insert(mode_key.clone(), Value::Map(snapshots));
            match outcome {
                Ok(()) => {
                    LOGGER.info(format!("Successfully built deployment instance for mode: {mode_key}"));
                }
                Err(error) => {
                    let default_note = if mode_key == default_mode { " (default)" } else { "" };
                    let source = Some(SourceLocation::of(None, Some(&system_config.file_path), None))
                        .filter(|_| !system_config.file_path.as_os_str().is_empty());
                    return Err(error.annotate(
                        format!("building deployment for mode '{mode_key}'{default_note}"),
                        source,
                        ErrorKind::Deployment,
                    ));
                }
            }
        }
        let mut default_first: Vec<&String> = self.mode_configs.keys().collect();
        default_first.sort_by_key(|mode_key| **mode_key != default_mode);
        artifacts.compute_units = deployment_compute_unit_records(
            default_first
                .into_iter()
                .filter_map(|mode_key| self.mode_configs.get(mode_key))
                .filter_map(|config| config.as_system()),
        );
        Ok(())
    }

    /// Add the outcome of one built mode to the artifacts and to the diagnostics reported over every mode.
    fn collect_mode_result(&mut self, result: &ModeBuildResult, artifacts: &mut BuildArtifacts) -> Result<()> {
        let (Some(instance), Some(system_config)) = (result.instance.as_ref(), result.system_config.as_ref()) else {
            return Err(Error::unexpected("the mode is not built"));
        };
        let mode_key = &result.mode_key;
        self.mode_configs.insert(mode_key.clone(), Rc::clone(system_config));
        self.structures
            .insert(mode_key.clone(), fields::item(&result.structure, "data")?.clone());
        let issues = instance.domain_bridges().issues;
        if !issues.is_empty() {
            self.domain_bridge_issues.insert(mode_key.clone(), issues);
        }
        for (unit, domain) in instance.defaulted_compute_units() {
            self.defaulted_compute_units.entry(unit).or_insert(domain);
        }
        for (location, value) in &result.command_uses {
            self.command_uses
                .entry(location.clone())
                .or_insert_with(|| value.clone());
        }
        if !result.undefined_variables.is_empty() {
            self.undefined_variables
                .insert(mode_key.clone(), result.undefined_variables.clone());
        }
        for (entry, matched) in instance.parameter_set_entries() {
            let known = self.parameter_set_entries.entry(entry).or_insert(false);
            *known = *known || matched;
        }
        if let Some(subsystem) = artifacts.subsystem.as_mut() {
            let containers = external_containers(instance)?;
            if subsystem.get("external_containers").is_none() {
                subsystem.insert("external_containers", Value::List(containers));
            }
        } else {
            self.derive_component_subsystems(mode_key, system_config, instance, artifacts, &result.launch_units)?;
        }
        artifacts.mode_keys.push(mode_key.clone());
        artifacts.read_files.insert(mode_key.clone(), result.read_files.clone());
        artifacts
            .launch_units
            .insert(mode_key.clone(), result.launch_units.clone());
        artifacts.debug_levels.insert(mode_key.clone(), instance.debug_level());
        Ok(())
    }

    /// Record each component of a built mode as a subsystem, with the subsystem file that declares it.
    fn derive_component_subsystems(
        &self,
        mode_key: &str,
        mode_system_config: &Config,
        deploy_instance: &DeploymentInstance,
        artifacts: &mut BuildArtifacts,
        launch_units: &[String],
    ) -> Result<()> {
        let Some(mode_system_config) = mode_system_config.as_system() else {
            return Err(Error::unexpected("the mode is built from no system"));
        };
        let structure = self
            .structures
            .get(mode_key)
            .ok_or_else(|| Error::unexpected_class("KeyError", pyfmt::str_repr(mode_key)))?;
        let launcher_dir = format!("{}/{mode_key}", artifacts.layout.launcher_dir_in_package());
        let mut records = component_subsystem_records(
            structure,
            mode_system_config,
            &deploy_argument_names(artifacts),
            &launcher_dir,
            Some(launch_units),
        )?;
        let files = component_subsystem_files(
            deploy_instance,
            mode_system_config,
            &records,
            self.registry()?,
            &self.package_paths,
            mode_key,
        )?;
        let subsystem_dir = artifacts.layout.subsystem_dir_in_package();
        for name in files.keys() {
            if let Some(Value::Map(record)) = records.get_mut(name) {
                record.insert(
                    "subsystem_file",
                    format!("{subsystem_dir}/{mode_key}/{name}{SUBSYSTEM_SUFFIX}"),
                );
            }
        }
        artifacts.component_subsystems.insert(mode_key.to_string(), records);
        artifacts.component_subsystem_files.insert(mode_key.to_string(), files);
        Ok(())
    }

    /// Strict gate on duplicated names, raised once every mode has been built and reported.
    fn check_used_duplicates(&self) -> Result<()> {
        let registry = self.registry()?;
        let duplicates = registry.used_duplicates();
        if duplicates.is_empty() || !registry.strict {
            return Ok(());
        }
        Err(Error::validation(format!(
            "{} duplicated entity name(s) are used by this deployment; '->' marks the definition in use:\n{}",
            duplicates.len(),
            format_duplicate_report(&duplicates)
        )))
    }

    /// Strict gate on cross-domain connections no bridge carries and bridges joining a domain without nodes.
    fn check_domain_bridge_issues(&self) -> Result<()> {
        if self.domain_bridge_issues.is_empty() || !self.registry()?.strict {
            return Ok(());
        }
        let lines: Vec<String> = self
            .domain_bridge_issues
            .iter()
            .flat_map(|(mode_key, issues)| issues.iter().map(move |issue| format!("  [{mode_key}] {issue}")))
            .collect();
        Err(Error::validation(format!(
            "{} domain bridge defect(s):\n{}",
            lines.len(),
            lines.join("\n")
        )))
    }

    /// Strict gate on `$(var ...)` references that name no variable, system argument or deployment argument.
    fn check_undefined_variables(&self, artifacts: &BuildArtifacts) -> Result<()> {
        if self.undefined_variables.is_empty() || !self.registry()?.strict {
            return Ok(());
        }
        // Deployment arguments reach the launchers as launch arguments, as system arguments do.
        let launch_arguments = deploy_argument_names(artifacts);
        let mut lines: Vec<String> = Vec::new();
        for (mode_key, undefined) in &self.undefined_variables {
            for (name, locations) in undefined {
                if launch_arguments.contains(name) {
                    continue;
                }
                lines.push(format!("  [{mode_key}] $(var {name})"));
                lines.extend(
                    locations
                        .iter()
                        .map(|location| pyfmt::strip(location))
                        .filter(|location| !location.is_empty())
                        .map(|location| format!("      {location}")),
                );
            }
        }
        if lines.is_empty() {
            return Ok(());
        }
        Err(Error::validation(format!(
            "Undefined $(var ...) references; declare each name as a system variable or argument:\n{}",
            lines.join("\n")
        )))
    }

    /// Announce the deprecation of every `$(command ...)` value on stderr, which the build shows at any print
    /// level.
    fn report_command_substitutions(&self) {
        if self.command_uses.is_empty() {
            return;
        }
        let mut lines = vec![
            "[autoware_system_designer] WARNING: $(command ...) is deprecated and will be removed. It runs a \
             process at launch, so the design does not hold the value; generate it at build time:"
                .to_string(),
        ];
        for (location, value) in &self.command_uses {
            lines.push(format!("  {value}"));
            if location != value {
                lines.push(format!("      {location}"));
            }
        }
        log::print_err(lines.join("\n"));
    }

    /// Warn on deployment arguments the system does not declare.
    pub fn check_deploy_arguments(artifacts: &BuildArtifacts) -> Result<()> {
        for deploy_item in &artifacts.deploy_variants {
            let arguments = match fields::get(deploy_item, "arguments")? {
                Some(arguments) => fields::iterate(arguments)?,
                None => Vec::new(),
            };
            for argument in &arguments {
                let Some(name) = argument.get("name").filter(|name| argument.is_map() && name.truthy()) else {
                    continue;
                };
                if matches!(name, Value::List(_) | Value::Map(_)) {
                    // The declared names are looked up by hash.
                    return Err(Error::unexpected_class(
                        "TypeError",
                        format!("unhashable type: '{}'", name.py_type_name()),
                    ));
                }
                if !artifacts
                    .argument_names
                    .iter()
                    .any(|declared| name.as_str() == Some(declared))
                {
                    LOGGER.warning(format!(
                        "Deployment '{}' sets argument '{}', which system {} does not declare",
                        fields::get_or_null(deploy_item, "name")?.py_str(),
                        name.py_str(),
                        artifacts.name()
                    ));
                }
            }
        }
        Ok(())
    }

    /// Record per-package build resolution for the build-script generator.
    fn collect_package_resolution(&self, artifacts: &mut BuildArtifacts) -> Result<()> {
        let mut package_resolution_by_name: IndexMap<String, Option<String>> = IndexMap::new();
        let mut packages_without_provider: BTreeSet<String> = BTreeSet::new();
        for entity in self.registry()?.iter_used_configs() {
            let Some(entity) = entity.as_node().filter(|node| !node.design_only()) else {
                continue;
            };
            let Some(pkg_name) = entity.package_name.as_deref().filter(|name| !name.is_empty()) else {
                continue;
            };
            if !entity
                .package_provider
                .as_deref()
                .is_some_and(|provider| !provider.is_empty())
            {
                packages_without_provider.insert(pkg_name.to_string());
                continue;
            }
            let Some(resolution) = entity.package_resolution.as_deref() else {
                package_resolution_by_name.entry(pkg_name.to_string()).or_insert(None);
                continue;
            };
            let existing = package_resolution_by_name
                .get(pkg_name)
                .and_then(|existing| existing.as_deref());
            if existing != Some("source") {
                package_resolution_by_name.insert(pkg_name.to_string(), Some(resolution.to_string()));
            }
        }
        artifacts.package_resolution_by_name = package_resolution_by_name;
        artifacts.packages_without_provider = packages_without_provider.into_iter().collect();
        Ok(())
    }
}

/// Paths below `root` whose name ends with `suffix`, as `Path(root).rglob("*<suffix>")` finds them: every
/// directory is searched but the ones behind a symbolic link.
fn rglob_suffix(root: &str, suffix: &str, found: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = ospath::join2(root, &name);
        if name.ends_with(suffix) {
            found.push(ospath::pathlib_str(&path));
        }
        if entry.file_type().is_ok_and(|file_type| file_type.is_dir()) {
            rglob_suffix(&path, suffix, found);
        }
    }
}

/// Run the build stage and return the artifacts every generator consumes.
pub fn build_deployment(deploy_config: DeploymentConfig) -> std::result::Result<BuildArtifacts, BuildFailure> {
    let mut builder = DeploymentBuilder::new(deploy_config);
    builder.build().map_err(|error| BuildFailure {
        error,
        config_registry: builder.config_registry.clone(),
    })
}
