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

//! Parameters of subsystem nodes: their order, their files and the package paths in them.

use awsd_base::{vlist, vmap, Value};
use awsd_generate::generator::subsystem_parameters::{plan_node_parameters, write_parameter_files, PackagePaths};

#[test]
fn test_subsystem_parameter_order() {
    let node = vmap! {
        "param_values" => vlist![
            vmap!{"name" => "a", "value" => "1", "parameter_type" => "default_file"},
            vmap!{"name" => "s", "value" => "$(var s)", "parameter_type" => "global"},
            vmap!{"name" => "b", "value" => "x", "parameter_type" => "default_file"},
            vmap!{"name" => "s", "value" => "false", "parameter_type" => "default"},
            vmap!{"name" => "s", "value" => "true", "parameter_type" => "override"},
            vmap!{"name" => "a", "value" => "2", "parameter_type" => "mode"},
        ],
        "launch_time_param_files" => vlist![
            vmap!{"path" => "$(var dir)/f.yaml", "allow_substs" => true, "parameter_type" => "override_file"},
        ],
    };
    // A later value of an inline name opens a new file; a launch-time file closes the open one.
    assert_eq!(
        plan_node_parameters(&node).unwrap(),
        [
            vmap! {"values" => vmap!{"a" => 1i64, "b" => "x"}},
            vmap! {"name" => "s", "value" => "$(var s)", "type" => Value::Null},
            vmap! {"values" => vmap!{"s" => false}},
            vmap! {"path" => "$(var dir)/f.yaml", "allow_substs" => true},
            vmap! {"values" => vmap!{"s" => true, "a" => 2i64}},
        ]
    );
}

#[test]
fn test_subsystem_package_paths() {
    let paths = PackagePaths::new(&[
        ("/ws/install/pkg/share/pkg", "pkg"),
        ("/ws/src/pkg", "pkg"),
        ("/ws/src/pkg_b", "pkg_b"),
    ]);
    assert_eq!(
        paths.portable(&"/ws/install/pkg/share/pkg/config/a.yaml".into()),
        Value::from("$(find-pkg-share pkg)/config/a.yaml")
    );
    assert_eq!(
        paths.portable(&vmap! {"v" => vlist!["/ws/src/pkg_b/data/x.csv"]}),
        vmap! {"v" => vlist!["$(find-pkg-share pkg_b)/data/x.csv"]}
    );
    assert_eq!(
        paths.portable(&"/ws/src/pkg_c/x".into()),
        Value::from("/ws/src/pkg_c/x")
    );
}

#[test]
fn test_subsystem_parameter_file_values_follow_their_type() {
    let node = vmap! {
        "param_values" => vlist![
            vmap!{"name" => "serial", "value" => "012", "type" => "string", "parameter_type" => "default"},
            vmap!{"name" => "count", "value" => 12i64, "type" => "int", "parameter_type" => "default"},
            vmap!{"name" => "scales", "value" => vlist![1i64, 2.5], "type" => "double_array",
                  "parameter_type" => "default"},
            vmap!{"name" => "listed", "value" => "[a, b]", "type" => Value::Null, "parameter_type" => "default"},
        ],
    };
    assert_eq!(
        plan_node_parameters(&node).unwrap(),
        [vmap! {"values" => vmap!{
            "serial" => "012", "count" => 12i64, "scales" => vlist![1.0, 2.5], "listed" => vlist!["a", "b"],
        }}]
    );
}

#[test]
fn parameter_files_are_written_beside_the_launch_file() {
    let directory = std::env::temp_dir().join(format!("awsd-subsystem-parameters-{}", std::process::id()));
    let param_dir = directory.join("config");
    let node = |path: &str, state: &str, values: Value| {
        vmap! {"node_path" => path, "launch_state" => state, "param_values" => values}
    };
    let mut nodes = vec![
        node(
            "/sensing/filter",
            "single_node",
            vlist![
                vmap! {"name" => "range.max", "value" => 120.5, "type" => "double", "parameter_type" => "default"},
                vmap! {"name" => "range.min", "value" => "0.5", "parameter_type" => "default"},
                vmap! {"name" => "frame", "value" => "$(var frame)", "type" => "string", "parameter_type" => "default"},
                vmap! {"name" => "frame", "value" => "base_link", "type" => "string", "parameter_type" => "override"},
            ],
        ),
        node(
            "/sensing/included",
            "ros2_launch_file",
            vlist![vmap! {"name" => "a", "value" => 1i64}],
        ),
        node("/sensing/none", "single_node", vlist![]),
    ];
    write_parameter_files(&mut nodes, param_dir.to_str().unwrap(), "pkg", "exports/s/config").unwrap();
    let first = std::fs::read_to_string(param_dir.join("sensing/filter.1.param.yaml")).unwrap();
    let second = std::fs::read_to_string(param_dir.join("sensing/filter.2.param.yaml")).unwrap();
    std::fs::remove_dir_all(&directory).unwrap();
    assert_eq!(
        first,
        "/**:\n  ros__parameters:\n    range:\n      max: 120.5\n      min: 0.5\n"
    );
    assert_eq!(second, "/**:\n  ros__parameters:\n    frame: base_link\n");
    let share = "$(find-pkg-share pkg)/exports/s/config";
    assert_eq!(
        nodes[0].get("param_entries").unwrap(),
        &vlist![
            vmap! {"path" => format!("{share}/sensing/filter.1.param.yaml"), "allow_substs" => false},
            vmap! {"name" => "frame", "value" => "$(var frame)", "type" => "string"},
            vmap! {"path" => format!("{share}/sensing/filter.2.param.yaml"), "allow_substs" => false},
        ]
    );
    assert!(nodes[1].get("param_entries").is_none());
    assert_eq!(nodes[2].get("param_entries").unwrap(), &Value::List(vec![]));
}
