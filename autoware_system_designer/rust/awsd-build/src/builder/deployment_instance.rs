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

//! The top-level instance of a deployment: one system in one mode, built into its instance tree.

use std::cell::Cell;
use std::collections::HashMap;
use std::ops::Deref;
use std::rc::Rc;

use awsd_base::{pyfmt, Error, Logger, Result, SourceLocation, Value};
use awsd_model::model::config::{Config, SystemConfig, DEBUG_LEVELS};
use awsd_model::model::namespace::Namespace;
use awsd_model::registry::config_registry::ConfigRegistry;
use indexmap::IndexMap;

use crate::builder::compute_units::{
    apply_default_communication_domain, check_communication_domains, check_component_compute_units,
};
use crate::builder::domain_bridges::{
    apply_bridge_names, apply_domain_bridges, carry_domain_bridges, check_domain_bridges, scope_instances_by_domain,
    DomainBridgeCarriage,
};
use crate::builder::instances::instance_tree::set_instances;
use crate::builder::instances::instances::Instance;
use crate::builder::observations::apply_observations;
use crate::builder::parameters::parameter_resolver::ParameterResolver;

static LOGGER: Logger = Logger::new("autoware_system_designer.builder.deployment_instance");

/// What a deployment instance holds on top of an instance.
#[derive(Default)]
pub(crate) struct DeploymentState {
    /// Compute units placed in the default communication domain, with that domain.
    pub(crate) defaulted_compute_units: IndexMap<String, String>,
    /// What the domain bridges carry; empty until the connections are set.
    pub(crate) domain_bridges: DomainBridgeCarriage,
    /// Export record of each observer node; empty until the observations are wired.
    pub(crate) observations: Vec<Value>,
}

/// Called with a step and the error the step failed with, to save a snapshot of the instance.
pub type SnapshotCallback<'a> = dyn Fn(&str, Option<&Error>) -> Result<()> + 'a;

/// Top-level deployment instance representing a complete system deployment.
///
/// This instance manages the entire system hierarchy, including setting up the system configuration, building
/// the instance tree, establishing connections, and resolving parameters. Orchestrates Config→Instance
/// conversion.
///
/// The handle is the root instance of the tree: it dereferences to `Instance`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeploymentInstance(Instance);

impl Deref for DeploymentInstance {
    type Target = Instance;

    fn deref(&self) -> &Instance {
        &self.0
    }
}

impl DeploymentInstance {
    pub fn new(name: &str) -> Result<DeploymentInstance> {
        let instance = Instance::new::<&str>(name, Some(""), &[], 0)?;
        instance.with_mut(|inner| inner.deployment = Some(DeploymentState::default()));
        Ok(DeploymentInstance(instance))
    }

    /// The root instance of the tree.
    pub fn instance(&self) -> &Instance {
        &self.0
    }

    /// Compute units placed in the default communication domain, with that domain.
    pub fn defaulted_compute_units(&self) -> IndexMap<String, String> {
        self.0.with(|inner| {
            inner
                .deployment
                .as_ref()
                .map(|state| state.defaulted_compute_units.clone())
                .unwrap_or_default()
        })
    }

    /// What the domain bridges carry; empty until the connections are set.
    pub fn domain_bridges(&self) -> DomainBridgeCarriage {
        self.0.with(|inner| {
            inner
                .deployment
                .as_ref()
                .map(|state| state.domain_bridges.clone())
                .unwrap_or_default()
        })
    }

    /// Export record of each observer node; empty until the observations are wired.
    pub fn observations(&self) -> Vec<Value> {
        self.0.with(|inner| {
            inner
                .deployment
                .as_ref()
                .map(|state| state.observations.clone())
                .unwrap_or_default()
        })
    }

    fn with_state(&self, change: impl FnOnce(&mut DeploymentState)) {
        self.0
            .with_mut(|inner| change(inner.deployment.get_or_insert_with(DeploymentState::default)));
    }

    /// The system configuration the instance was set from, with the defaults the build gave it.
    pub fn system_config(&self) -> Option<Rc<Config>> {
        self.0
            .configuration()
            .filter(|configuration| configuration.as_system().is_some())
    }

    /// Set system for this deployment instance.
    ///
    /// `snapshot_callback` is called after each stage, and with the error at the stage a build fails at.
    /// `domain_bridge_config_dir` is where a launched domain bridge finds its generated configuration.
    pub fn set_system(
        &self,
        system_config: SystemConfig,
        config_registry: &ConfigRegistry,
        package_paths: &IndexMap<String, String>,
        snapshot_callback: Option<&SnapshotCallback<'_>>,
        domain_bridge_config_dir: &str,
    ) -> Result<()> {
        let snapshot = |step: &str, error: Option<&Error>| -> Result<()> {
            match snapshot_callback {
                Some(snapshot_callback) => snapshot_callback(step, error),
                None => Ok(()),
            }
        };

        let current_step = Cell::new("parse");
        let populate = || -> Result<()> {
            self.declare_system(system_config, config_registry, package_paths)?;
            self.set_components(config_registry, domain_bridge_config_dir)?;
            snapshot("1_parse", None)?;

            // Every instance of the tree resolves through the resolver of the system.
            self.set_parameter_resolver(self.parameter_resolver());

            current_step.set("connections");
            self.set_connections()?;
            // Selections see the linked system; the bridges then carry what the observers read.
            current_step.set("observations");
            let observations = apply_observations(self)?;
            self.with_state(|state| state.observations = observations);
            let carriage = carry_domain_bridges(self)?;
            self.with_state(|state| state.domain_bridges = carriage);
            snapshot("2_connections", None)?;

            // The topology reads the effective parameter values.
            current_step.set("finalize");
            self.finalize_parameters_recursive()?;

            current_step.set("events");
            LOGGER.info(format!("Instance '{}': building logical topology", self.name()));
            self.set_event_tree()?;
            snapshot("3_events", None)
        };
        if let Err(error) = populate() {
            snapshot(current_step.get(), Some(&error))?;
            return Err(error);
        }
        Ok(())
    }

    /// Take the system as the configuration of the root and declare its variables and arguments.
    fn declare_system(
        &self,
        system_config: SystemConfig,
        config_registry: &ConfigRegistry,
        package_paths: &IndexMap<String, String>,
    ) -> Result<()> {
        let resolver = Rc::new(ParameterResolver::new(&Value::List(Vec::new()), package_paths)?);
        self.0
            .with_mut(|inner| inner.parameter_resolver = Some(Rc::clone(&resolver)));
        LOGGER.info(format!(
            "Setting system {} for instance {}",
            system_config.full_name,
            self.name()
        ));
        let configuration = Rc::new(Config::System(system_config));
        self.set_configuration(Some(Rc::clone(&configuration)));
        self.set_entity_type("system");
        self.set_resolved_path::<&str>(&[]);
        let Some(system_config) = configuration.as_system() else {
            return Ok(());
        };

        if system_config.variables.truthy() {
            resolver.load_system_variables(&system_config.variables)?;
        }
        if system_config.variable_files.truthy() {
            for path in resolver.load_system_variable_files(&system_config.variable_files)? {
                config_registry.record_file(&path);
            }
        }

        let argument_names: Vec<Value> = system_config
            .arguments
            .items()
            .iter()
            .filter(|argument| argument.is_map())
            .filter_map(|argument| argument.get("name"))
            .filter(|name| name.truthy())
            .cloned()
            .collect();
        let file_source = || SourceLocation::of(None, Some(&system_config.file_path), None);
        // One $(var name) cannot be both build-time and launch-time.
        let mut conflicts = Vec::new();
        {
            let variable_map = resolver.variable_map();
            for name in &argument_names {
                if variable_map.contains_key(name) {
                    let Value::Str(name) = name else {
                        return Err(Error::unexpected_class(
                            "TypeError",
                            format!("sequence item 0: expected str instance, {} found", name.py_type_name()),
                        ));
                    };
                    if !conflicts.contains(name) {
                        conflicts.push(name.clone());
                    }
                }
            }
        }
        if !conflicts.is_empty() {
            conflicts.sort_unstable();
            return Err(Error::validation(format!(
                "System {} declares {} as both an argument and a variable; $(var ...) resolves a variable at build \
                 time and an argument at launch time, so each name is one or the other",
                system_config.full_name,
                conflicts.join(", ")
            ))
            .with_source(file_source()));
        }
        let declared: Vec<String> = argument_names.iter().map(Value::py_str).collect();
        resolver.declare_arguments(&declared);
        if !DEBUG_LEVELS.contains(&system_config.effective_debug_level().as_str()) {
            return Err(Error::validation(format!(
                "System {} has debug_level '{}'; one of {} is expected",
                system_config.full_name,
                system_config.debug_level.py_str(),
                pyfmt::str_list_repr(&DEBUG_LEVELS)
            ))
            .with_source(file_source()));
        }
        Ok(())
    }

    /// Check the declarations of the system and build the instance tree of its components and bridges.
    fn set_components(&self, config_registry: &ConfigRegistry, domain_bridge_config_dir: &str) -> Result<()> {
        let Some(configuration) = self.system_config() else {
            return Ok(());
        };
        let Some(system_config) = configuration.as_system() else {
            return Ok(());
        };
        check_component_compute_units(system_config)?;
        check_communication_domains(system_config)?;
        // The units take their default domain in the configuration the instance holds from here on.
        let mut defaulted_config = system_config.clone();
        let defaulted = apply_default_communication_domain(&mut defaulted_config);
        let configuration = Rc::new(Config::System(defaulted_config));
        self.set_configuration(Some(Rc::clone(&configuration)));
        self.with_state(|state| state.defaulted_compute_units = defaulted);
        let Some(system_config) = configuration.as_system() else {
            return Ok(());
        };
        check_domain_bridges(system_config)?;
        LOGGER.info(format!("Instance '{}': setting component instances", self.name()));
        set_instances(
            self,
            &Value::from(system_config.full_name.as_str()),
            config_registry,
            None,
        )?;
        apply_domain_bridges(self, domain_bridge_config_dir)?;
        scope_instances_by_domain(self);
        self.check_duplicate_node_path()
    }

    /// Link the ports of the tree and give bridged inputs their names.
    fn set_connections(&self) -> Result<()> {
        LOGGER.info(format!("Instance '{}': setting connections", self.name()));
        self.link_manager().set_links()?;
        apply_bridge_names(self)?;
        self.check_duplicate_port_path()?;
        self.check_ports()
    }

    /// Check for duplicate normalized (namespace + name) node paths within a communication domain.
    ///
    /// Components/modules may share namespaces. Node instances of one domain must have unique normalized paths
    /// generated from namespace + node name.
    pub fn check_duplicate_node_path(&self) -> Result<()> {
        let mut node_path_map: HashMap<(String, String), Instance> = HashMap::new();
        for inst in self.iter_tree() {
            if !inst.is_node() {
                continue;
            }
            let mut segments = inst.namespace().segments();
            if let Some(name) = inst.declared_name().filter(|name| !name.is_empty()) {
                segments.push(name);
            }
            let normalized_path = Namespace::of(segments).to_string();
            let other = node_path_map
                .entry((inst.communication_domain(), normalized_path.clone()))
                .or_insert_with(|| inst.clone())
                .clone();
            if other != inst {
                let file = |instance: &Instance| instance.source_file().unwrap_or_else(|| "None".to_string());
                return Err(Error::validation(format!(
                    "Duplicate node path found: '{normalized_path}'. Conflict between instance '{}' ({}) and \
                     '{}' ({})",
                    inst.name(),
                    file(&inst),
                    other.name(),
                    file(&other)
                )));
            }
        }
        Ok(())
    }

    /// Every port of a communication domain has its own path; ids and default topics derive from it.
    ///
    /// Two instances placed on one path collide here when they define a port of the same name.
    pub fn check_duplicate_port_path(&self) -> Result<()> {
        let mut owners: HashMap<(String, bool, Vec<String>, String), Instance> = HashMap::new();
        for inst in self.iter_tree() {
            let manager = inst.link_manager();
            let ports = manager
                .get_all_in_ports()
                .into_iter()
                .chain(manager.get_all_out_ports());
            for port in ports {
                let key = (
                    inst.communication_domain(),
                    port.is_in_port(),
                    port.namespace().segments(),
                    port.name(),
                );
                let other = owners.entry(key).or_insert_with(|| inst.clone()).clone();
                if other != inst {
                    let file = |instance: &Instance| instance.source_file().unwrap_or_else(|| "None".to_string());
                    return Err(Error::validation(format!(
                        "[E_PORT_PATH_DUPLICATE] Port '{}' is defined by both '{}' ({}) and '{}' ({}); instances \
                         sharing a path need distinct port names",
                        port.port_path(),
                        other.name(),
                        file(&other),
                        inst.name(),
                        file(&inst)
                    )));
                }
            }
        }
        Ok(())
    }

    /// Resolve the parameters of every node in the tree.
    fn finalize_parameters_recursive(&self) -> Result<()> {
        for instance in self.iter_tree() {
            if instance.is_node() {
                instance.parameter_manager().resolve_all_parameters()?;
            }
        }
        Ok(())
    }
}
