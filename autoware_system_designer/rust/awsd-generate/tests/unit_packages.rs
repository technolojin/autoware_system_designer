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

use indexmap::IndexMap;

use awsd_base::{vlist, vmap, Map, Value};
use awsd_generate::generator::subsystem_parameters::PackagePaths;
use awsd_generate::generator::unit_packages::{deploy_packages, design_packages, referenced_packages, unit_packages};

const NO_DIRS: [(&str, &str); 0] = [];

fn node(unit: &str, package: &str, launched: bool, launcher: Value) -> Value {
    let mut full = Map::new();
    full.insert("package", package);
    if let Value::Map(extra) = launcher {
        full.extend(extra);
    }
    vmap! {
        "entity_type" => "node", "compute_unit" => unit, "package" => package, "launched" => launched,
        "launcher" => full,
    }
}

fn names(value: &Value) -> Vec<String> {
    value.items().iter().map(Value::py_str).collect()
}

#[test]
fn test_run_packages_cover_nodes_and_container_components() {
    let data = vmap! {
        "entity_type" => "system",
        "children" => vlist![
            node("main_ecu", "rclcpp_components", true,
                 vmap!{"container_components" => vlist![vmap!{"package" => "glog_pkg"}]}),
            node("main_ecu", "filter_pkg", true, vmap!{}),
            node("sub_ecu", "driver_pkg", true, vmap!{}),
            node("sub_ecu", "debug_pkg", false, vmap!{}),
        ],
    };
    let units = unit_packages(&data, &PackagePaths::new(&NO_DIRS));
    assert_eq!(
        names(units.get("main_ecu").unwrap().get("run").unwrap()),
        ["filter_pkg", "glog_pkg", "rclcpp_components"]
    );
    assert_eq!(names(units.get("sub_ecu").unwrap().get("run").unwrap()), ["driver_pkg"]);
}

#[test]
fn test_data_packages_are_named_by_path_substitution_or_resource_url() {
    let data = node(
        "main_ecu",
        "filter_pkg",
        true,
        vmap! {
            "param_files" => vlist![vmap!{"path" => "/ws/src/config_pkg/config/filter.param.yaml"}],
            "param_values" => vlist![
                vmap!{"name" => "model", "value" => "$(find-pkg-share model_pkg)/model.onnx"},
                vmap!{"name" => "info", "value" => "package://calibration_pkg/camera.yaml"},
                vmap!{"name" => "own", "value" => "/ws/src/filter_pkg/config/own.yaml"},
            ],
        },
    );
    let package_paths = PackagePaths::new(&[
        ("/ws/src/config_pkg", "config_pkg"),
        ("/ws/src/filter_pkg", "filter_pkg"),
    ]);
    let units = unit_packages(&data, &package_paths);
    assert_eq!(
        Value::Map(units).py_repr(),
        "{'main_ecu': {'run': ['filter_pkg'], 'data': ['calibration_pkg', 'config_pkg', 'model_pkg']}}"
    );
}

#[test]
fn test_url_naming_its_package_through_an_argument_names_no_package() {
    let url = Value::from("package://robot_$(var id)_description/x");
    assert!(referenced_packages(&url, &PackagePaths::new(&NO_DIRS)).is_empty());
    let found = referenced_packages(&"package://robot_a_description".into(), &PackagePaths::new(&NO_DIRS));
    assert_eq!(found.into_iter().collect::<Vec<_>>(), ["robot_a_description"]);
}

#[test]
fn test_parameter_files_expanded_at_build_time_name_data_packages() {
    let mut data = node("main_ecu", "filter_pkg", true, vmap! {});
    data.as_map_mut().unwrap().insert(
        "parameter_files",
        vlist![vmap! {"name" => "tuning", "path" => "/ws/src/tuning_pkg/config/filter.param.yaml"}],
    );
    let units = unit_packages(&data, &PackagePaths::new(&[("/ws/src/tuning_pkg", "tuning_pkg")]));
    assert_eq!(
        names(units.get("main_ecu").unwrap().get("data").unwrap()),
        ["tuning_pkg"]
    );
}

#[test]
fn test_design_packages_own_the_design_files_of_the_structure_and_the_files_read() {
    let data = vmap! {
        "source_file" => "/ws/a/A.system.yaml",
        "children" => vlist![vmap!{"source_file" => "/ws/b/B.node.yaml"}],
    };
    let file_package_map: IndexMap<String, String> = [
        ("/ws/a/A.system.yaml", "a_pkg"),
        ("/ws/b/B.node.yaml", "b_pkg"),
        ("/ws/c/C.node.yaml", "c_pkg"),
    ]
    .into_iter()
    .map(|(path, package)| (path.to_string(), package.to_string()))
    .collect();
    let package_paths = PackagePaths::new(&[("/ws/d", "d_pkg")]);
    let none: [&str; 0] = [];
    assert_eq!(
        design_packages(&[&data], &file_package_map, &none, &package_paths),
        ["a_pkg", "b_pkg"]
    );
    let read = ["/ws/c/C.node.yaml", "/ws/d/config/global.param.yaml"];
    assert_eq!(
        design_packages(&[&data], &file_package_map, &read, &package_paths),
        ["a_pkg", "b_pkg", "c_pkg", "d_pkg"]
    );
}

#[test]
fn a_deploy_names_the_packages_its_arguments_complete() {
    let launcher = vmap! {"param_values" => vlist![
        vmap!{"name" => "urdf", "value" => "$(find-pkg-share $(var model)_description)/urdf/x.urdf"},
        vmap!{"name" => "mesh", "value" => "package://$(var sensor)_meshes/a.dae"},
    ]};
    let data = node("main_ecu", "viewer_pkg", true, launcher);
    let arguments = vlist![
        vmap! {"name" => "model", "value" => "alpha"},
        vmap! {"name" => "map", "value" => "$(find-pkg-share map_pkg)/map"},
        "not an argument",
    ];
    let (packages, records) =
        awsd_base::log::capture(|| deploy_packages(&arguments, &[&data], &PackagePaths::new(&NO_DIRS)));
    assert_eq!(
        packages.into_iter().collect::<Vec<_>>(),
        ["alpha_description", "map_pkg"]
    );
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].message,
        "Package of 'package://$(var sensor)_meshes/a.dae' is not listed: the deploy sets no value for its launch \
         argument"
    );
}
