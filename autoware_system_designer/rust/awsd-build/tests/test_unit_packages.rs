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

//! Packages of each compute unit, exported as unit_packages.json.

mod common;

use awsd_base::Value;
use common::design::ValueExt;
use common::pipeline_harness::{read_json, run_pipeline, stage_case};
use common::TempDir;

#[test]
fn export_lists_units_of_each_mode_with_their_launch_file() {
    let tmp = TempDir::new("export_lists_units_of_each_mode_with_their_launch_file");
    let workspace = stage_case("compute_units", tmp.root());
    let run = run_pipeline(&workspace, "units_pkg/Multi.system.yaml", tmp.root()).expect("pipeline run");

    let export = read_json(&run.exports_dir().join("unit_packages.json"));
    assert_eq!(export.at("name").text(), "Multi");
    let mut modes = export.at("modes").keys();
    modes.sort();
    assert_eq!(modes, ["default", "solo"]);
    let units = export.at("modes").at("solo").at("compute_units");
    let launch_file = units.at("main_ecu").at("launch_file").text();
    assert_eq!(launch_file, "exports/Multi/launcher/solo/main_ecu/main_ecu.launch.xml");
    assert!(run.out_root.join(launch_file).is_file());
    // A unit no node of the mode runs on keeps its launcher and needs no package.
    assert!(units.at("sub_ecu").at("run").list().is_empty());
    // An offboard unit has no launcher.
    assert!(!units.at("remote_ecu").has("launch_file"));
}

#[test]
fn design_only_node_package_is_a_design_package_only() {
    let tmp = TempDir::new("design_only_node_package_is_a_design_package_only");
    let workspace = stage_case("design_only", tmp.root());
    let run = run_pipeline(&workspace, "app_pkg/Tool.system.yaml", tmp.root()).expect("pipeline run");

    let export = read_json(&run.exports_dir().join("unit_packages.json"));
    let mode = export.at("modes").at("default");
    assert_eq!(mode.at("design").texts(), ["app_pkg", "tools_pkg"]);
    let run_packages = mode.at("compute_units").at("main_ecu").at("run");
    assert!(!run_packages.list().contains(&Value::from("tools_pkg")));
}
