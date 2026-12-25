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

//! How a node instance is launched.

use awsd_base::Value;

use crate::model::config::NodeConfig;

/// Launch mode for a node instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LaunchState {
    Ros2LaunchFile,
    SingleNode,
    ComposableNode,
    NodeContainer,
    /// In the graph for its ports only; served by a process started outside the design, so nothing is built or
    /// launched.
    DesignOnly,
}

impl LaunchState {
    /// Value of the member, as designs and exports write it.
    pub fn value(self) -> &'static str {
        match self {
            LaunchState::Ros2LaunchFile => "ros2_launch_file",
            LaunchState::SingleNode => "single_node",
            LaunchState::ComposableNode => "composable_node",
            LaunchState::NodeContainer => "node_container",
            LaunchState::DesignOnly => "design_only",
        }
    }

    /// Name of the member, in upper case.
    pub fn name(self) -> &'static str {
        match self {
            LaunchState::Ros2LaunchFile => "ROS2_LAUNCH_FILE",
            LaunchState::SingleNode => "SINGLE_NODE",
            LaunchState::ComposableNode => "COMPOSABLE_NODE",
            LaunchState::NodeContainer => "NODE_CONTAINER",
            LaunchState::DesignOnly => "DESIGN_ONLY",
        }
    }

    /// Launch state a node design declares: design-only, a launch file, or a single node.
    ///
    /// `launch` is the launch mapping of the design, or a null. A value that is no mapping declares nothing.
    pub fn from_config(launch: &Value) -> LaunchState {
        if !launch.truthy() {
            return LaunchState::SingleNode;
        }
        if launch.get_str("launch_state") == Some(LaunchState::DesignOnly.value()) {
            return LaunchState::DesignOnly;
        }
        match launch.get("ros2_launch_file") {
            None | Some(Value::Null) => LaunchState::SingleNode,
            Some(Value::Str(file)) if file.is_empty() => LaunchState::SingleNode,
            Some(_) => LaunchState::Ros2LaunchFile,
        }
    }
}

/// Canonical launch configuration for a node instance.
///
/// Holds all launch-related fields; used by the launch manager for launcher generation and serialization.
/// The fields a design gives under `launch` hold the value written there, whatever its type.
#[derive(Clone, Debug, PartialEq)]
pub struct LaunchConfig {
    pub package_name: String,
    /// Launch file of the package; a null without one.
    pub ros2_launch_file: Value,
    pub node_output: Value,
    pub args: Value,
    pub plugin: Value,
    pub executable: Value,
    pub container_target: String,
    pub launch_state: LaunchState,
    pub use_intra_process_comms: bool,
    /// The args hold launch-time substitutions and stay as written at build time.
    pub launch_time_args: bool,
}

impl Default for LaunchConfig {
    fn default() -> Self {
        LaunchConfig {
            package_name: String::new(),
            ros2_launch_file: Value::Null,
            node_output: Value::from("screen"),
            args: Value::from(""),
            plugin: Value::from(""),
            executable: Value::from(""),
            container_target: String::new(),
            launch_state: LaunchState::SingleNode,
            use_intra_process_comms: false,
            launch_time_args: false,
        }
    }
}

impl LaunchConfig {
    /// Build the launch configuration of a node design (its `launch` and `package_name`).
    pub fn from_config(config: &NodeConfig) -> LaunchConfig {
        LaunchConfig::from_launch(&config.launch, config.package_name.as_deref())
    }

    /// Build the launch configuration from the launch mapping of a design and the name of its package.
    pub fn from_launch(launch: &Value, package_name: Option<&str>) -> LaunchConfig {
        let field = |key: &str, default: &str| launch.get(key).cloned().unwrap_or_else(|| Value::from(default));
        LaunchConfig {
            package_name: package_name.unwrap_or("").to_string(),
            ros2_launch_file: launch.get("ros2_launch_file").cloned().unwrap_or(Value::Null),
            node_output: field("node_output", "screen"),
            args: field("args", ""),
            plugin: field("plugin", ""),
            executable: field("executable", ""),
            launch_state: LaunchState::from_config(launch),
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use awsd_base::vmap;

    #[test]
    fn launch_state_of_a_design() {
        assert_eq!(LaunchState::from_config(&Value::Null), LaunchState::SingleNode);
        assert_eq!(LaunchState::from_config(&vmap! {}), LaunchState::SingleNode);
        assert_eq!(
            LaunchState::from_config(&vmap! {"launch_state" => "design_only"}),
            LaunchState::DesignOnly
        );
        assert_eq!(
            LaunchState::from_config(&vmap! {"ros2_launch_file" => ""}),
            LaunchState::SingleNode
        );
        assert_eq!(
            LaunchState::from_config(&vmap! {"ros2_launch_file" => "a.launch.xml"}),
            LaunchState::Ros2LaunchFile
        );
        assert_eq!(
            LaunchState::from_config(&vmap! {"ros2_launch_file" => 0i64}),
            LaunchState::Ros2LaunchFile
        );
    }

    #[test]
    fn launch_config_takes_the_fields_of_the_launch_mapping() {
        let launch = vmap! {"plugin" => "p::Node", "args" => Value::Null};
        let config = LaunchConfig::from_launch(&launch, Some("pkg"));
        assert_eq!(config.package_name, "pkg");
        assert_eq!(config.plugin, Value::from("p::Node"));
        assert_eq!(config.args, Value::Null);
        assert_eq!(config.node_output, Value::from("screen"));
        assert_eq!(config.launch_state, LaunchState::SingleNode);
    }
}
