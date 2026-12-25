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

//! Standalone launcher of one node design: parameter files and parameter values.

use std::sync::atomic::{AtomicUsize, Ordering};

use awsd_base::{vlist, vmap, Value};
use awsd_generate::generator::ros2_launcher::generate_node_launcher;
use awsd_model::model::config::{ConfigCommon, NodeConfig};
use awsd_model::model::domain::{ParameterFileDefinition, ParameterValueDefinition, PortDefinition};

/// The node design the launcher tests share, as the registry gives it.
fn probe(launch_extra: Value) -> NodeConfig {
    let mut launch = vmap! {"plugin" => "nl::Probe", "executable" => "probe_node", "node_output" => "screen"};
    if let (Value::Map(launch), Value::Map(extra)) = (&mut launch, launch_extra) {
        launch.extend(extra);
    }
    let mut literal = ParameterFileDefinition::new("literal_param_path", "config/literal.param.yaml");
    literal.allow_substs = false;
    NodeConfig {
        common: ConfigCommon::new("Probe", "Probe.node", "node", Value::Null, "/ws/nl_pkg/Probe.node.yaml"),
        package_name: Some("nl_pkg".to_string()),
        package_provider: Some("dummy".to_string()),
        launch,
        param_files: Some(vec![
            ParameterFileDefinition::new("probe_param_path", "config/probe.param.yaml"),
            literal,
        ]),
        param_values: Some(vec![
            ParameterValueDefinition::new("enabled", true.into(), Some("bool".to_string())),
            ParameterValueDefinition::new("gain", 1.0e-5.into(), Some("double".to_string())),
            ParameterValueDefinition::new("serial", "012".into(), Some("string".to_string())),
            ParameterValueDefinition::new("scales", vlist![1.0, 2.5], Some("double_array".to_string())),
        ]),
        ..Default::default()
    }
}

fn launcher(node: &NodeConfig) -> String {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let directory = std::env::temp_dir().join(format!("awsd-node-launcher-{}-{count}", std::process::id()));
    let output_dir = directory.join("launch");
    let path = generate_node_launcher(node, output_dir.to_str().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(path, output_dir.join("probe.launch.xml").to_str().unwrap());
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_dir_all(&directory).unwrap();
    text
}

#[test]
fn test_node_loads_its_parameter_files() {
    let xml = launcher(&probe(vmap! {}));
    assert!(
        xml.contains("<arg name=\"probe_param_path\" default=\"$(find-pkg-share nl_pkg)/config/probe.param.yaml\"/>")
    );
    let files: Vec<&str> = xml
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("<param from="))
        .collect();
    assert_eq!(
        files,
        [
            "<param from=\"$(var probe_param_path)\" allow_substs=\"true\"/>",
            "<param from=\"$(var literal_param_path)\" allow_substs=\"false\"/>",
        ]
    );
}

#[test]
fn test_parameter_defaults_use_launch_value_text() {
    let xml = launcher(&probe(vmap! {}));
    for (name, default) in [
        ("enabled", "true"),
        ("gain", "0.00001"),
        ("serial", "012"),
        ("scales", "[1.0, 2.5]"),
    ] {
        assert!(
            xml.contains(&format!("<arg name=\"{name}\" default=\"{default}\"/>")),
            "{name}: {xml}"
        );
    }
}

#[test]
fn test_only_string_parameters_are_marked_as_text() {
    let xml = launcher(&probe(vmap! {}));
    let params: Vec<&str> = xml
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("<param name="))
        .collect();
    assert_eq!(
        params,
        [
            "<param name=\"enabled\" value=\"$(var enabled)\"/>",
            "<param name=\"gain\" value=\"$(var gain)\"/>",
            "<param name=\"serial\" value=\"$(var serial)\" type=\"str\"/>",
            "<param name=\"scales\" value=\"$(var scales)\"/>",
        ]
    );
}

#[test]
fn the_whole_launcher_of_a_node_with_ports() {
    let mut node = probe(vmap! {});
    node.inputs = vec![PortDefinition::new("objects", "subscriber")];
    let mut output = PortDefinition::new("path", "publisher");
    output.remap_target = Some("~/out/path".to_string());
    node.outputs = vec![output, PortDefinition::new("reset", "server")];
    node.param_files = None;
    node.param_values = None;
    assert_eq!(
        launcher(&node),
        r#"<?xml version="1.0"?>
<!-- This file is auto-generated ROS2 launcher by the Autoware System Designer -->
<launch>

  <arg name="node_name" default="probe"/>

  <!-- Interface -->
  <arg name="input/objects" default="objects"/>
  <arg name="output/path" default="path"/>
  <arg name="output/reset" default="reset"/>

  <!-- Parameter file paths -->

  <!-- Parameters -->

  <node pkg="nl_pkg" exec="probe_node" name="$(var node_name)" output="screen">
    <!-- Remap input and output topics -->
    <remap from="~/input/objects" to="$(var input/objects)"/>
    <remap from="~/out/path" to="$(var output/path)"/>
    <remap from="~/output/reset" to="$(var output/reset)"/>

    <!-- Parameter files -->

    <!-- Parameters -->
  </node>
</launch>
"#
    );
}

#[test]
fn a_launch_file_node_is_included_and_a_design_only_node_has_no_launcher() {
    let node = probe(vmap! {"ros2_launch_file" => "probe.launch.py"});
    let xml = launcher(&node);
    assert!(
        xml.contains("  <include file=\"$(find-pkg-share nl_pkg)/launch/probe.launch.py\">\n"),
        "{xml}"
    );
    assert!(
        xml.contains("    <arg name=\"gain\" value=\"$(var gain)\"/>\n"),
        "{xml}"
    );
    assert!(!xml.contains("<node "), "{xml}");

    let design_only = probe(vmap! {"launch_state" => "design_only"});
    assert_eq!(
        generate_node_launcher(&design_only, "/nonexistent-dir/launch").unwrap(),
        None
    );
    assert!(!std::path::Path::new("/nonexistent-dir").exists());
}
