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

//! Parameter files whose path is known at launch only: where they load, and what a strict build accepts.

mod common;

use std::path::{Path, PathBuf};

use common::design::{find_all, iter_all, read_text, replace_in_file, write_text, ValueExt};
use common::pipeline_harness::{run_pipeline, run_pipeline_with, PipelineFailure, PipelineRun, RunOptions};
use common::TempDir;

const TARGET: &str = "lt_pkg/Probed.system.yaml";

const NODE: &str = "\
autoware_system_design_format: 0.4.0
name: Probe.node
description: Node with a build-time and a launch-time parameter file.
package:
  name: lt_pkg
  provider: dummy
launch:
  plugin: lt::Probe
  executable: probe_node
  node_output: screen
subscribers: []
publishers: []
param_files:
  - name: defaults_param_path
    default: config/defaults.param.yaml
  - name: vehicle_param_path
    default: $(var params_dir)/vehicle.param.yaml
param_values:
  - name: rate_hz
    type: double
    default: 10.0
processes: []
";

const PARAMETER_SET: &str = "\
autoware_system_design_format: 0.4.0
name: Tune.parameter_set
description: Launch-time override file and an override value.
parameters:
  - node: /probe
    param_files:
      - defaults_param_path: $(var params_dir)/override.param.yaml
    param_values:
      - name: rate_hz
        type: double
        value: 20.0
";

const SYSTEM: &str = "\
autoware_system_design_format: 0.4.0
name: Probed.system
description: Probe node whose parameter files follow a launch argument.
arguments:
  - name: params_dir
variables: []
modes:
  - name: default
    description: Default mode
    default: true
components:
  - name: probe
    entity: Probe.node
    compute_unit: main_ecu
    parameter_set: [{parameter_set}]
connections: []
";

const DEFAULTS: &str = "\
/**:
  ros__parameters:
    gain: 1.5
";

fn stage(tmp: &TempDir, parameter_set: bool) -> PathBuf {
    let package = tmp.root().join("ws").join("lt_pkg");
    write_text(&package.join("Probe.node.yaml"), NODE);
    write_text(&package.join("config").join("defaults.param.yaml"), DEFAULTS);
    if parameter_set {
        write_text(&package.join("Tune.parameter_set.yaml"), PARAMETER_SET);
    }
    let listed = if parameter_set { "Tune.parameter_set" } else { "" };
    write_text(
        &package.join("Probed.system.yaml"),
        &SYSTEM.replace("{parameter_set}", listed),
    );
    tmp.root().join("ws")
}

fn strict() -> RunOptions {
    RunOptions {
        strict: true,
        ..Default::default()
    }
}

fn probe_launcher(run: &PipelineRun) -> String {
    read_text(
        &run.launcher_dir("default")
            .join("main_ecu")
            .join("probe")
            .join("probe.launch.xml"),
    )
}

/// The file or the name of each parameter of the launched node, in the order of the launch file.
fn node_params(run: &PipelineRun) -> Vec<String> {
    let text = probe_launcher(run);
    let document = roxmltree::Document::parse(&text).expect("launch file");
    let node = find_all(document.root_element(), "node")[0];
    find_all(node, "param")
        .iter()
        .map(|param| {
            let from = param.attribute("from").filter(|from| !from.is_empty());
            from.or(param.attribute("name")).expect("file or name").to_string()
        })
        .collect()
}

/// The failure of a strict build, which has to be a validation error.
fn strict_failure(workspace: &Path, tmp: &TempDir) -> PipelineFailure {
    let failure = run_pipeline_with(workspace, TARGET, tmp.root(), &strict()).expect_err("the build has to fail");
    assert!(failure.error.is_validation(), "{:?}", failure.error);
    failure
}

#[test]
fn launch_time_files_load_within_their_tier() {
    let tmp = TempDir::new("launch_time_files_load_within_their_tier");
    let run = run_pipeline(&stage(&tmp, true), TARGET, tmp.root()).expect("pipeline run");
    assert_eq!(
        node_params(&run),
        [
            "gain",
            "$(var params_dir)/vehicle.param.yaml",
            "$(var params_dir)/override.param.yaml",
            "rate_hz",
        ]
    );
}

#[test]
fn launch_time_files_are_listed_in_the_launcher_data() {
    let tmp = TempDir::new("launch_time_files_are_listed_in_the_launcher_data");
    let run = run_pipeline(&stage(&tmp, true), TARGET, tmp.root()).expect("pipeline run");
    let structure = run.structure("default");
    let probe = structure.at("data").at("children").named("probe");
    let files = probe.at("launcher").at("launch_time_param_files");
    let listed: Vec<(&str, &str)> = files
        .list()
        .iter()
        .map(|file| (file.at("path").text(), file.at("parameter_type").text()))
        .collect();
    assert_eq!(
        listed,
        [
            ("$(var params_dir)/vehicle.param.yaml", "default_file"),
            ("$(var params_dir)/override.param.yaml", "override_file"),
        ]
    );
}

#[test]
fn strict_build_rejects_an_undeclared_reference() {
    let tmp = TempDir::new("strict_build_rejects_an_undeclared_reference");
    let workspace = stage(&tmp, false);
    replace_in_file(
        &workspace.join(TARGET),
        "  - name: params_dir\n",
        "  - name: other_dir\n",
    );
    let failure = strict_failure(&workspace, &tmp);
    assert!(
        failure.error.to_string().contains("$(var params_dir)"),
        "{}",
        failure.error
    );
}

#[test]
fn strict_build_accepts_a_reference_a_deployment_sets() {
    let tmp = TempDir::new("strict_build_accepts_a_reference_a_deployment_sets");
    let workspace = stage(&tmp, false);
    replace_in_file(
        &workspace.join(TARGET),
        "  - name: params_dir\n",
        "  - name: other_dir\n",
    );
    write_text(
        &workspace.join("lt_pkg").join("probed.deployments.yaml"),
        "autoware_system_design_format: 0.4.0\n\
         base: Probed.system\n\
         deploy_list:\n\
         \x20 - name: car_a\n\
         \x20   arguments:\n\
         \x20     - name: params_dir\n\
         \x20       value: /cfg/car_a\n",
    );
    let run =
        run_pipeline_with(&workspace, "lt_pkg/probed.deployments.yaml", tmp.root(), &strict()).expect("pipeline run");
    assert!(node_params(&run).contains(&"$(var params_dir)/vehicle.param.yaml".to_string()));
}

#[test]
fn included_launch_file_receives_only_launch_time_default_files() {
    let tmp = TempDir::new("included_launch_file_receives_only_launch_time_default_files");
    let workspace = stage(&tmp, false);
    replace_in_file(
        &workspace.join("lt_pkg").join("Probe.node.yaml"),
        "  plugin: lt::Probe\n  executable: probe_node\n",
        "  ros2_launch_file: probe.launch.xml\n",
    );
    let run = run_pipeline(&workspace, TARGET, tmp.root()).expect("pipeline run");
    let text = probe_launcher(&run);
    let document = roxmltree::Document::parse(&text).expect("launch file");
    let include = iter_all(document.root_element(), "include")[0];
    let args: Vec<(Option<&str>, Option<&str>)> = find_all(include, "arg")
        .iter()
        .map(|arg| (arg.attribute("name"), arg.attribute("value")))
        .collect();
    let value_of = |name: &str| {
        args.iter()
            .rev()
            .find(|(arg, _)| *arg == Some(name))
            .map(|(_, value)| *value)
    };
    assert_eq!(
        value_of("vehicle_param_path"),
        Some(Some("$(var params_dir)/vehicle.param.yaml"))
    );
    assert_eq!(value_of("defaults_param_path"), None);
}

fn model_reference(workspace: &Path) {
    let defaults = format!("{DEFAULTS}    model: $(var model_path)/model.onnx\n");
    write_text(
        &workspace.join("lt_pkg").join("config").join("defaults.param.yaml"),
        &defaults,
    );
}

#[test]
fn strict_build_accepts_a_reference_overridden_before_the_launcher() {
    let tmp = TempDir::new("strict_build_accepts_a_reference_overridden_before_the_launcher");
    let workspace = stage(&tmp, false);
    let package = workspace.join("lt_pkg");
    model_reference(&workspace);
    write_text(
        &package.join("Model.parameter_set.yaml"),
        "autoware_system_design_format: 0.4.0\n\
         name: Model.parameter_set\n\
         description: Overrides the model path of the default file.\n\
         parameters:\n\
         \x20 - node: /probe\n\
         \x20   param_files: []\n\
         \x20   param_values:\n\
         \x20     - name: model\n\
         \x20       type: string\n\
         \x20       value: /models/model.onnx\n",
    );
    replace_in_file(
        &package.join("Probed.system.yaml"),
        "parameter_set: []",
        "parameter_set: [Model.parameter_set]",
    );
    run_pipeline_with(&workspace, TARGET, tmp.root(), &strict()).expect("pipeline run");
}

#[test]
fn strict_build_rejects_a_reference_reaching_the_launcher() {
    let tmp = TempDir::new("strict_build_rejects_a_reference_reaching_the_launcher");
    let workspace = stage(&tmp, false);
    model_reference(&workspace);
    let failure = strict_failure(&workspace, &tmp);
    assert!(
        failure.error.to_string().contains("$(var model_path)"),
        "{}",
        failure.error
    );
}

#[test]
fn unresolved_find_pkg_share_files_load_at_launch() {
    let paths = [
        // The package name holds a launch argument.
        "$(find-pkg-share $(var params_dir)_description)/config/vehicle.param.yaml",
        // The package is outside the collected designs.
        "$(find-pkg-share unmapped_pkg)/config/vehicle.param.yaml",
    ];
    for path in paths {
        let tmp = TempDir::new("unresolved_find_pkg_share_files_load_at_launch");
        let workspace = stage(&tmp, true);
        replace_in_file(
            &workspace.join("lt_pkg").join("Probe.node.yaml"),
            "$(var params_dir)/vehicle.param.yaml",
            path,
        );
        let run = run_pipeline(&workspace, TARGET, tmp.root()).expect("pipeline run");
        assert_eq!(
            node_params(&run),
            ["gain", path, "$(var params_dir)/override.param.yaml", "rate_hz"]
        );
    }
}
