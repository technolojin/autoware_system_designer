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

//! Build of a deployment: the workspace is parsed, every mode of the target system is built into its instance
//! tree, and the system structure of each mode is exported.
//!
//! This holds the build up to the per-mode system structures: target resolution, peripheral arguments, the
//! mode builds with their stage snapshots, and the structure files.

use std::cell::RefCell;
use std::rc::Rc;

use awsd_base::paths::{canonical_path, export_path, is_within};
use awsd_base::yaml::{self, Flavor};
use awsd_base::{ospath, Error, ErrorKind, Logger, Map, Result, SourceLocation, Value};
use awsd_export::common::export_layout::ExportLayout;
use awsd_export::structure::json_io::{extract_system_structure_data, launcher_compute_units, save_system_structure};
use awsd_export::structure::launcher_args::launcher_var_names;
use awsd_model::common::deployment_config::DeploymentConfig;
use awsd_model::model::config::{Config, SystemConfig};
use awsd_model::model::fields;
use awsd_model::parser::data_validator::split_package_qualifier;
use awsd_model::parser::yaml_parser::read_text;
use awsd_model::registry::config_registry::{ConfigRegistry, RegistryOptions};
use awsd_model::subsystem::system::subsystem_record;
use awsd_model::workspace::manifest::load_workspace_manifest;
use awsd_model::workspace::target::{parse_build_target, target_system_config, BuildTarget};
use indexmap::IndexMap;

use crate::builder::deployment_instance::DeploymentInstance;
use crate::builder::ee_architecture::peripheral_arguments;
use crate::builder::export::instance_to_json::{collect_system_structure, save_system_structure_snapshot};
use crate::builder::instances::node_groups::external_containers;
use crate::builder::modes::{apply_mode_configuration, select_modes};
use crate::builder::parameters::parameter_set_applier::ParameterSetEntry;

static LOGGER: Logger = Logger::new("autoware_system_designer.deploy");
static PROCESS_LOGGER: Logger = Logger::new("autoware_system_designer.deployment_process");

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

/// The configuration of a deployment build, as the deployment process makes it from its arguments.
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

/// What the mode builds of one deployment share: where the exports go and what the target declares.
pub struct BuildContext {
    pub layout: ExportLayout,
    /// Base for tokenized paths in the export files; None when the export tree sits outside the workspace.
    pub workspace_root: Option<String>,
    pub system_file: String,
    pub deployment_package_name: Option<String>,
    pub argument_names: Vec<String>,
    pub deploy_variants: Vec<Value>,
    pub default_mode: String,
    /// Launch-file interface of a subsystem target; None for a system.
    pub subsystem: Option<Value>,
    /// Stage snapshots of each mode, by mode and step.
    pub system_structure_snapshots: IndexMap<String, IndexMap<String, Value>>,
}

impl BuildContext {
    pub fn name(&self) -> &str {
        self.layout.system_name()
    }
}

/// The built modes of a deployment, in build order.
pub struct ModeBuilds {
    pub context: BuildContext,
    pub results: Vec<ModeBuildResult>,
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

/// Parse the workspace, build every mode, and export the system structure.
pub struct DeploymentBuilder {
    pub deploy_config: DeploymentConfig,
    pub config_registry: Option<ConfigRegistry>,
    package_paths: IndexMap<String, String>,
    workspace_root: Option<String>,
    target: Option<BuildTarget>,
    /// Parameter set entries of every mode, with whether a mode has a target node.
    pub parameter_set_entries: IndexMap<ParameterSetEntry, bool>,
    /// Defects of the domain bridges of each mode.
    pub domain_bridge_issues: IndexMap<String, Vec<String>>,
    /// Compute units placed in the default communication domain, over every mode.
    pub defaulted_compute_units: IndexMap<String, String>,
    /// Values holding `$(command ...)`, by source location, over every mode.
    pub command_uses: IndexMap<String, String>,
    /// Undefined `$(var ...)` references per mode: name -> source locations.
    pub undefined_variables: IndexMap<String, IndexMap<String, Vec<String>>>,
}

impl DeploymentBuilder {
    pub fn new(deploy_config: DeploymentConfig) -> DeploymentBuilder {
        DeploymentBuilder {
            deploy_config,
            config_registry: None,
            package_paths: IndexMap::new(),
            workspace_root: None,
            target: None,
            parameter_set_entries: IndexMap::new(),
            domain_bridge_issues: IndexMap::new(),
            defaulted_compute_units: IndexMap::new(),
            command_uses: IndexMap::new(),
            undefined_variables: IndexMap::new(),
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

    /// Resolve the target and build every mode of its system, up to the exported system structures.
    pub fn build_mode_instances(&mut self) -> Result<ModeBuilds> {
        let (system_config, deploy_variants) = self.resolve_target()?;
        let Some(system_config) = system_config.as_system() else {
            return Err(Error::unexpected("the build target is no system"));
        };
        let system_config = Self::with_peripheral_arguments(system_config)?;
        let mut context = self.init_context(&system_config, deploy_variants)?;
        Self::check_deploy_arguments(&context)?;
        let results = self.build_modes(&system_config, &mut context)?;
        Ok(ModeBuilds { context, results })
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
        let config_registry = &*self.config_registry.insert(ConfigRegistry::new(
            &manifest.design_files,
            RegistryOptions {
                package_paths: manifest.package_paths.clone(),
                file_package_map: manifest.file_package_map.clone(),
                package_source_paths: manifest.package_source_paths.clone(),
                workspace_config: deploy_config.workspace_config.clone(),
                strict: deploy_config.strict,
                anchor_dir,
            },
        )?);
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

    /// Where the exports of the target go and what the target declares.
    pub fn init_context(&self, system_config: &SystemConfig, deploy_variants: Vec<Value>) -> Result<BuildContext> {
        let layout = ExportLayout::new(self.deploy_config.output_root_dir.as_str(), system_config.name.as_str())?;
        let subsystem = self.target.as_ref().and_then(|target| target.subsystem.as_ref());
        Ok(BuildContext {
            layout,
            workspace_root: self.export_workspace_root(),
            system_file: system_config.file_path.display().to_string(),
            deployment_package_name: self
                .config_registry
                .as_ref()
                .and_then(ConfigRegistry::deployment_package_name),
            argument_names: Self::collect_system_argument_names(system_config),
            deploy_variants,
            default_mode: "default".to_string(),
            subsystem: subsystem.map(subsystem_record),
            system_structure_snapshots: IndexMap::new(),
        })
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
        context: &BuildContext,
        result: &mut ModeBuildResult,
    ) -> Result<()> {
        let Some(config_registry) = self.config_registry.as_ref() else {
            return Err(Error::unexpected("the build target is not resolved"));
        };
        let mode_config = apply_mode_configuration(system_config, mode_name)?;
        let mode_suffix = if mode_name.truthy() {
            format!("_{}", mode_name.py_str())
        } else {
            String::new()
        };
        let instance = DeploymentInstance::new(&format!("{}{mode_suffix}", context.name()))?;
        result.instance = Some(instance.clone());
        config_registry.start_recording_files();
        config_registry.record_file(&system_config.file_path.display().to_string());

        // Saves the intermediate snapshots during instance population.
        let stage_snapshots = self.deploy_config.stage_snapshots;
        let snapshot_store: RefCell<IndexMap<String, Value>> = RefCell::new(IndexMap::new());
        let mode_key = result.mode_key.clone();
        let snapshot_callback = |step: &str, error: Option<&Error>| -> Result<()> {
            let snapshot_path = export_path(
                &context.layout.system_structure_dir(),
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
                context.name(),
                &mode_key,
                step,
                error,
                context.workspace_root.as_deref(),
            )?;
            snapshot_store.borrow_mut().insert(step.to_string(), payload);
            Ok(())
        };
        let outcome = instance.set_system(
            mode_config,
            config_registry,
            &self.package_paths,
            Some(&snapshot_callback),
            &Self::domain_bridge_config_dir(context, &result.mode_key),
        );
        result.snapshots = snapshot_store.into_inner();
        result.system_config = instance.system_config();
        outcome?;
        result.read_files = config_registry.recorded_files();
        result.structure = self.export_mode_structure(&result.mode_key, &instance, context)?;
        // A subsystem is launched through its entry launch file; it has no unit launchers.
        if context.subsystem.is_none() {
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
    fn domain_bridge_config_dir(context: &BuildContext, mode_key: &str) -> String {
        match context
            .deployment_package_name
            .as_deref()
            .filter(|name| !name.is_empty())
        {
            Some(package_name) => format!(
                "$(find-pkg-share {package_name})/{}/{mode_key}",
                context.layout.domain_bridge_dir_in_package()
            ),
            None => ospath::join2(&ospath::realpath(&context.layout.domain_bridge_dir()), mode_key),
        }
    }

    /// Serialize one mode's DeploymentInstance to the system-structure JSON.
    fn export_mode_structure(
        &self,
        mode_key: &str,
        deploy_instance: &DeploymentInstance,
        context: &BuildContext,
    ) -> Result<Value> {
        let structure_payload = collect_system_structure(deploy_instance, context.name(), mode_key)?;
        let structure_path = export_path(&context.layout.system_structure_dir(), &[&format!("{mode_key}.json")])?;
        save_system_structure(&structure_path, &structure_payload, context.workspace_root.as_deref())?;
        Ok(structure_payload)
    }

    /// Build every mode of the system; a mode that fails ends the build with the mode named in the error.
    pub fn build_modes(
        &mut self,
        system_config: &SystemConfig,
        context: &mut BuildContext,
    ) -> Result<Vec<ModeBuildResult>> {
        let (mode_names, default_mode) = select_modes(system_config)?;
        let default_mode = default_mode.py_str();
        context.default_mode = default_mode.clone();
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

        let mut results = Vec::new();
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
                .build_mode(mode_name, system_config, context, &mut result)
                .and_then(|()| self.collect_mode_result(&mut result, context));
            context
                .system_structure_snapshots
                .insert(mode_key.clone(), result.snapshots.clone());
            match outcome {
                Ok(()) => {
                    LOGGER.info(format!("Successfully built deployment instance for mode: {mode_key}"));
                    results.push(result);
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
        Ok(results)
    }

    /// Add the outcome of one built mode to the diagnostics reported over every mode.
    fn collect_mode_result(&mut self, result: &mut ModeBuildResult, context: &mut BuildContext) -> Result<()> {
        let Some(instance) = result.instance.as_ref() else {
            return Ok(());
        };
        let mode_key = &result.mode_key;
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
        if let Some(Value::Map(subsystem)) = context.subsystem.as_mut() {
            if subsystem.get("external_containers").is_none() {
                subsystem.insert("external_containers", Value::List(external_containers(instance)?));
            }
        }
        Ok(())
    }

    /// Warn on deployment arguments the system does not declare.
    pub fn check_deploy_arguments(context: &BuildContext) -> Result<()> {
        for deploy_item in &context.deploy_variants {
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
                if !context
                    .argument_names
                    .iter()
                    .any(|declared| name.as_str() == Some(declared))
                {
                    LOGGER.warning(format!(
                        "Deployment '{}' sets argument '{}', which system {} does not declare",
                        fields::get_or_null(deploy_item, "name")?.py_str(),
                        name.py_str(),
                        context.name()
                    ));
                }
            }
        }
        Ok(())
    }
}
