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

//! Launch configuration of a node instance and the launcher data built from it.

use awsd_base::yaml::{self, Flavor};
use awsd_base::{Error, Map, Result, Value};
use awsd_model::model::config::NodeConfig;
use awsd_model::model::execution::{LaunchConfig, LaunchState};

use crate::builder::instances::instances::Instance;

/// File declaring the components loaded into every node container.
pub const CONTAINER_COMPONENTS_FILE: &str = "config/container_components.yaml";

const CONTAINER_COMPONENTS: &str =
    include_str!("../../../../../autoware_system_designer/config/container_components.yaml");

/// Components loaded into every node container before its members, as declared in the container components
/// file.
pub fn container_components() -> Result<Vec<Value>> {
    read_container_components(CONTAINER_COMPONENTS)
}

/// The components the text of a container components file declares.
fn read_container_components(text: &str) -> Result<Vec<Value>> {
    let components = yaml::load(text, Flavor::Safe).map_err(|error| Error::unexpected(error.message))?;
    let components = match components {
        Value::List(components) => components,
        other if !other.truthy() => Vec::new(),
        other => {
            return Err(Error::validation(format!(
                "Entry {} in {CONTAINER_COMPONENTS_FILE} needs 'package', 'plugin' and 'name'",
                other.py_repr()
            )))
        }
    };
    for component in &components {
        let complete = component.is_map()
            && ["package", "plugin", "name"]
                .iter()
                .all(|key| component.get(key).is_some_and(Value::truthy));
        if !complete {
            return Err(Error::validation(format!(
                "Entry {} in {CONTAINER_COMPONENTS_FILE} needs 'package', 'plugin' and 'name'",
                component.py_repr()
            )));
        }
    }
    Ok(components)
}

/// Components of one container, named after it so siblings sharing a namespace stay distinct.
pub fn container_components_for(container_name: &str) -> Result<Vec<Value>> {
    Ok(container_components()?
        .iter()
        .map(|component| {
            let mut entry = Map::new();
            entry.insert("package", component.get("package").cloned().unwrap_or(Value::Null));
            entry.insert("plugin", component.get("plugin").cloned().unwrap_or(Value::Null));
            let name = component.get("name").map(Value::py_str).unwrap_or_default();
            entry.insert("name", format!("{name}_{container_name}"));
            Value::Map(entry)
        })
        .collect())
}

/// Manages launch configuration for a node instance.
///
/// Holds canonical launch config in a single `LaunchConfig` (runtime) object, the source of launcher
/// generation and serialization.
#[derive(Clone, Debug, PartialEq)]
pub struct LaunchManager {
    pub launch_config: LaunchConfig,
    /// Global parameters of a launch-file node, set on the nodes its launch file starts.
    pub global_parameters: Vec<Value>,
}

impl LaunchManager {
    pub fn new(launch_config: LaunchConfig) -> LaunchManager {
        LaunchManager {
            launch_config,
            global_parameters: Vec::new(),
        }
    }

    /// Build the launch manager of a node design (its `launch` and `package_name`).
    pub fn from_config(config: &NodeConfig) -> LaunchManager {
        LaunchManager::new(LaunchConfig::from_config(config))
    }

    /// Update launch configuration with a new container target and/or IPC setting.
    pub fn update(&mut self, container_target: &str, use_intra_process_comms: Option<bool>) {
        if !container_target.is_empty() {
            self.launch_config.container_target = container_target.to_string();
            self.launch_config.launch_state = LaunchState::ComposableNode;
        }
        if let Some(use_intra_process_comms) = use_intra_process_comms {
            self.launch_config.use_intra_process_comms = use_intra_process_comms;
        }
    }

    /// Convenience access for code that expects `launch_manager.package_name`.
    pub fn package_name(&self) -> &str {
        &self.launch_config.package_name
    }

    /// Build full launcher dict for this node instance (for generation/serialization); empty when nothing is
    /// launched.
    pub fn get_launcher_data(&self, instance: &Instance) -> Result<Map> {
        let cfg = &self.launch_config;
        let mut launcher_data = Map::new();
        if !instance.launched() {
            return Ok(launcher_data);
        }
        let resolved_args = if cfg.launch_time_args {
            cfg.args.clone()
        } else {
            instance.parameter_manager().resolve_substitutions(&cfg.args, None)?
        };

        launcher_data.insert("package", cfg.package_name.clone());
        launcher_data.insert("node_output", cfg.node_output.clone());
        launcher_data.insert("args", resolved_args);
        launcher_data.insert("launch_state", cfg.launch_state.value());

        // Set container name and launch-type-specific fields by launch state
        match cfg.launch_state {
            LaunchState::Ros2LaunchFile => {
                launcher_data.insert("ros2_launch_file", cfg.ros2_launch_file.clone());
                if !self.global_parameters.is_empty() {
                    launcher_data.insert("global_parameters", Value::List(self.global_parameters.clone()));
                }
            }
            LaunchState::NodeContainer => {
                launcher_data.insert("executable", cfg.executable.clone());
                launcher_data.insert(
                    "container_components",
                    Value::List(container_components_for(&instance.name())?),
                );
            }
            LaunchState::ComposableNode => {
                launcher_data.insert("container_target", cfg.container_target.clone());
                launcher_data.insert("plugin", cfg.plugin.clone());
                launcher_data.insert("use_intra_process_comms", cfg.use_intra_process_comms);
            }
            // SINGLE_NODE
            _ => {
                launcher_data.insert("executable", cfg.executable.clone());
            }
        }

        // Ports for topic remapping
        launcher_data.insert("ports", Value::List(instance.link_manager().get_all_remap_ports()));

        // param_values and param_files from instance (template-ready: parameter_type as string)
        let parameter_manager = instance.parameter_manager();
        launcher_data.insert(
            "param_values",
            Value::List(parameter_manager.get_parameters_for_launch()),
        );
        launcher_data.insert(
            "param_files",
            Value::List(parameter_manager.get_parameter_files_for_launch()?),
        );
        launcher_data.insert(
            "launch_time_param_files",
            Value::List(parameter_manager.get_launch_time_parameter_files()?),
        );

        Ok(launcher_data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn components_of_a_container_carry_its_name() {
        let components = container_components_for("my_container").expect("components");
        assert!(!components.is_empty());
        for component in &components {
            assert!(component.get_str("package").is_some_and(|package| !package.is_empty()));
            assert!(component.get_str("plugin").is_some_and(|plugin| !plugin.is_empty()));
            assert!(component
                .get_str("name")
                .is_some_and(|name| name.ends_with("_my_container")));
        }
    }

    #[test]
    fn test_container_component_entries_need_package_plugin_and_name() {
        let error = read_container_components("- package: pkg\n  name: comp\n").expect_err("incomplete entry");
        assert!(error.message.contains("needs 'package', 'plugin' and 'name'"));
        assert!(error
            .message
            .starts_with("Entry {'package': 'pkg', 'name': 'comp'} in "));
        assert!(read_container_components("").expect("no components").is_empty());
    }

    #[test]
    fn a_container_target_makes_a_composable_node() {
        let mut manager = LaunchManager::new(LaunchConfig::default());
        manager.update("", Some(true));
        assert_eq!(manager.launch_config.launch_state, LaunchState::SingleNode);
        assert!(manager.launch_config.use_intra_process_comms);
        manager.update("/container", None);
        assert_eq!(manager.launch_config.launch_state, LaunchState::ComposableNode);
        assert_eq!(manager.launch_config.container_target, "/container");
        assert!(manager.launch_config.use_intra_process_comms);
    }
}
