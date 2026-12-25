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

//! Global parameters of a system: what a designed node, a launch file node and the launchers hold of them.

mod common;

use std::collections::BTreeMap;

use awsd_base::Value;
use common::design::{read_text, replace_in_file, write_text, ValueExt};
use common::pipeline_harness::{run_pipeline_with, stage_case, PipelineRun, RunOptions};
use common::TempDir;

const TARGET: &str = "wrapper_pkg/Global.system.yaml";

fn strict() -> RunOptions {
    RunOptions {
        strict: true,
        ..Default::default()
    }
}

/// The nodes of a structure by name.
fn nodes(entity: &Value) -> BTreeMap<String, Value> {
    fn walk(entity: &Value, out: &mut BTreeMap<String, Value>) {
        if entity.get_str("entity_type") == Some("node") {
            out.insert(entity.at("name").text().to_string(), entity.clone());
        }
        for child in entity
            .get("children")
            .map(|children| children.list())
            .unwrap_or_default()
        {
            walk(child, out);
        }
    }
    let mut out = BTreeMap::new();
    walk(entity, &mut out);
    out
}

/// A strict build of the global parameter case.
fn run(test: &str) -> (TempDir, PipelineRun) {
    let tmp = TempDir::new(test);
    let workspace = stage_case("global_parameters", tmp.root());
    let run = run_pipeline_with(&workspace, TARGET, tmp.root(), &strict()).expect("pipeline run");
    (tmp, run)
}

/// Value and parameter type of each parameter of a list, by name.
fn typed(parameters: &Value) -> BTreeMap<String, (Value, String)> {
    parameters
        .list()
        .iter()
        .map(|p| {
            let entry = (p.at("value").clone(), p.at("parameter_type").text().to_string());
            (p.at("name").text().to_string(), entry)
        })
        .collect()
}

/// Value of each parameter of a list, by name.
fn valued(parameters: &Value) -> BTreeMap<String, Value> {
    parameters
        .list()
        .iter()
        .map(|p| (p.at("name").text().to_string(), p.at("value").clone()))
        .collect()
}

fn pair(value: impl Into<Value>, parameter_type: &str) -> (Value, String) {
    (value.into(), parameter_type.to_string())
}

/// The five global parameters of the system in its default mode.
fn default_globals() -> Vec<(&'static str, Value)> {
    vec![
        ("wheel_base", Value::from(2.79)),
        ("max_steer_angle", Value::from(0.7)),
        ("use_sim_time", Value::from(false)),
        ("vehicle_id", Value::from("$(var vehicle_id)")),
        ("vehicle_code", Value::from("001")),
    ]
}

#[test]
fn designed_node_holds_globals_below_its_own_values() {
    let (_tmp, run) = run("designed_node_holds_globals_below_its_own_values");
    let user = &nodes(run.structure("default").at("data"))["user"];
    let params = typed(user.at("parameters"));

    assert_eq!(params["max_steer_angle"], pair(0.7, "global"));
    assert_eq!(params["use_sim_time"], pair(false, "global"));
    assert_eq!(params["wheel_base"], pair(1.0, "default"));
    assert_eq!(params["vehicle_code"], pair("001", "global"));
}

#[test]
fn structure_lists_the_global_parameters_of_the_system_once() {
    let (_tmp, run) = run("structure_lists_the_global_parameters_of_the_system_once");
    let structure = run.structure("default");
    let listed = structure.at("metadata").at("global_parameters");

    let expected: BTreeMap<String, (Value, String)> = default_globals()
        .into_iter()
        .map(|(name, value)| (name.to_string(), pair(value, "global")))
        .collect();
    assert_eq!(typed(listed), expected);
}

#[test]
fn launch_file_node_holds_globals_apart_from_launch_arguments() {
    let (_tmp, run) = run("launch_file_node_holds_globals_apart_from_launch_arguments");
    let wrapper = &nodes(run.structure("default").at("data"))["map"];

    assert_eq!(wrapper.at("parameters").column("name"), vec![Value::from("map_file")]);
    let expected: BTreeMap<String, Value> = default_globals()
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect();
    assert_eq!(valued(wrapper.at("launcher").at("global_parameters")), expected);
}

#[test]
fn mode_overrides_a_global_value() {
    let (_tmp, run) = run("mode_overrides_a_global_value");
    let nodes = nodes(run.structure("simulation").at("data"));

    let user = valued(nodes["user"].at("parameters"));
    let wrapper = valued(nodes["map"].at("launcher").at("global_parameters"));
    assert!(matches!(user["use_sim_time"], Value::Bool(true)));
    assert!(matches!(wrapper["use_sim_time"], Value::Bool(true)));
    assert_eq!(wrapper["wheel_base"], Value::from(2.79));
}

#[test]
fn mode_removes_global_files_and_values() {
    let (_tmp, run) = run("mode_removes_global_files_and_values");
    let user = typed(nodes(run.structure("bare").at("data"))["user"].at("parameters"));

    assert!(!user.contains_key("max_steer_angle"));
    assert!(!user.contains_key("vehicle_code"));
    assert_eq!(user["wheel_base"], pair(1.0, "default"));
    assert_eq!(user["use_sim_time"], pair(false, "global"));
}

#[test]
fn launcher_scopes_the_globals_to_the_included_launch_file() {
    let (_tmp, run) = run("launcher_scopes_the_globals_to_the_included_launch_file");
    let unit_dir = run.launcher_dir("default").join("main_ecu");
    let launcher = read_text(&unit_dir.join("map").join("map.launch.xml"));

    let start = launcher.find("<group>").expect("group");
    let end = launcher.find("</group>").expect("end of the group");
    let group = &launcher[start..end];
    assert!(group.contains(r#"<set_parameter name="wheel_base" value="2.79"/>"#));
    assert!(group.contains(r#"<set_parameter name="use_sim_time" value="false"/>"#));
    assert!(group.contains(r#"<set_parameter name="vehicle_code" value="&#39;001&#39;"/>"#));
    assert!(group.contains(r#"<set_parameter name="vehicle_id" value="&#39;$(var vehicle_id)&#39;"/>"#));
    assert!(launcher.contains(r#"<arg name="vehicle_id"/>"#));
    assert!(group.contains("map_loader.launch.xml"));

    let user = read_text(&unit_dir.join("user").join("user.launch.xml"));
    assert!(user.contains(r#"<param name="max_steer_angle" value="0.7"/>"#));
    let steer = user.find(r#"name="max_steer_angle""#).expect("max_steer_angle");
    let wheel_base = user.find(r#"name="wheel_base""#).expect("wheel_base");
    assert!(steer < wheel_base);
}

const LOADER_NODE: &str = "autoware_system_design_format: 0.4.0

name: GlobalParameterLoader.node

package:
  name: autoware_global_parameter_loader
  provider: autoware

launch:
  ros2_launch_file: global_params.launch.py

subscribers: []
publishers: []
param_files: []
param_values: []
processes: []
";

#[test]
fn system_with_global_parameters_rejects_a_loader_node() {
    let tmp = TempDir::new("system_with_global_parameters_rejects_a_loader_node");
    let workspace = stage_case("global_parameters", tmp.root());
    let loader_dir = workspace.join("autoware_global_parameter_loader");
    write_text(&loader_dir.join("GlobalParameterLoader.node.yaml"), LOADER_NODE);
    replace_in_file(
        &workspace.join(TARGET),
        "components:\n",
        "components:\n  - name: global_params\n    entity: GlobalParameterLoader.node\n    compute_unit: main_ecu\n",
    );

    let failure = run_pipeline_with(&workspace, TARGET, tmp.root(), &strict()).expect_err("the build has to fail");
    assert!(failure.error.is_validation(), "{:?}", failure.error);
    let message = failure.error.to_string();
    assert!(
        message.contains("must not launch autoware_global_parameter_loader"),
        "{message}"
    );
}
