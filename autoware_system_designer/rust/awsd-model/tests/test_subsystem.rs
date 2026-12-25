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

//! A subsystem file as the reader takes it, and the system and the manifest record made of it.

mod common;

use std::path::{Path, PathBuf};

use awsd_base::log::{self, Level};
use awsd_base::{vlist, vmap, Value};
use awsd_model::model::config::Config;
use awsd_model::subsystem::reader::{is_subsystem_file, parse_subsystem};
use awsd_model::subsystem::system::{subsystem_launch_file, subsystem_record};

use common::{run_front_end, stage_case, text, write, TempDir};

const SUBSYSTEM: &str = "pipeline_pkg/design/pipeline.subsystem.yaml";

/// The sections of the subsystem file of the fixture, by key.
const SECTIONS: [(&str, &str); 9] = [
    ("name", "name: pipeline\n"),
    (
        "instance",
        "instance:\n  name: pipeline\n  entity: Pipeline.module\n  path: /perception/pipeline\n  parameter_set: \
         [Pipeline.parameter_set]\n",
    ),
    (
        "arguments",
        "arguments:\n  - name: score_threshold\n    default: 0.3\n  - name: pointcloud_container_name\n    default: \
         pointcloud_container\n    description: container started by the caller\n  - name: use_sim_time\n    default: \
         false\n",
    ),
    (
        "subscribers",
        "subscribers:\n  - name: pointcloud\n    topic: /sensing/lidar/concatenated/pointcloud\n",
    ),
    (
        "publishers",
        "publishers:\n  - name: objects\n    topic: /perception/objects\n",
    ),
    (
        "servers",
        "servers:\n  - name: reset\n    topic: /perception/pipeline/reset\n",
    ),
    (
        "clients",
        "clients:\n  - name: get_config\n    topic: /api/perception/get_config\n",
    ),
    (
        "system_launches",
        "system_launches:\n  - package: autoware_global_parameter_loader\n    file: \
         launch/global_params.launch.py\n    scoped: false\n    arguments:\n      - name: use_sim_time\n        \
         value: $(var use_sim_time)\n",
    ),
    (
        "node_groups",
        "node_groups:\n  - name: $(var pointcloud_container_name)\n    type: ros2_component_container_mt\n    \
         external: true\n    nodes:\n      - /perception/pipeline/filter_primary\n  - name: pipeline_container\n    \
         type: \
         ros2_component_container_mt\n    nodes:\n      - /perception/pipeline/filter_secondary\n      - \
         /perception/pipeline/node_merger\n",
    ),
];

/// Write the subsystem file of the fixture with the sections of `changes` replaced or added.
fn rewrite_subsystem(workspace: &Path, changes: &[(&str, &str)]) -> PathBuf {
    let mut content = String::new();
    for (key, section) in SECTIONS {
        match changes.iter().find(|(changed, _)| *changed == key) {
            Some((_, replacement)) => content.push_str(replacement),
            None => content.push_str(section),
        }
        content.push('\n');
    }
    for (key, addition) in changes {
        if SECTIONS.iter().all(|(known, _)| known != key) {
            content.push_str(addition);
            content.push('\n');
        }
    }
    let path = workspace.join(SUBSYSTEM);
    write(&path, &content);
    path
}

#[test]
fn the_sections_are_the_file_of_the_fixture() {
    let tmp = TempDir::new("subsystem_sections");
    let workspace = stage_case("subsystem", tmp.path());
    let original = parse_subsystem(&text(&workspace.join(SUBSYSTEM))).unwrap();
    let rewritten = parse_subsystem(&text(&rewrite_subsystem(&workspace, &[]))).unwrap();
    assert_eq!(rewritten.raw, original.raw);
    assert!(is_subsystem_file(SUBSYSTEM));
    assert!(!is_subsystem_file("pipeline_pkg/Chain.system.yaml"));
}

#[test]
fn test_subsystem_manifest_records_the_launch_file_interface() {
    let tmp = TempDir::new("subsystem_record");
    let workspace = stage_case("subsystem", tmp.path());
    let subsystem = parse_subsystem(&text(&workspace.join(SUBSYSTEM))).unwrap();

    assert_eq!(subsystem_launch_file(&subsystem.name), "launch/pipeline.launch.xml");
    let argument = |name: &str, default: &str, description: &str| {
        vmap! {"name" => name, "default" => default, "description" => description}
    };
    let port = |name: &str, topic: &str| vlist![vmap! {"name" => name, "topic" => topic}];
    let expected = vmap! {
        "launch_file" => "launch/pipeline.launch.xml",
        "arguments" => vlist![
            argument("score_threshold", "0.3", ""),
            argument("pointcloud_container_name", "pointcloud_container", "container started by the caller"),
            argument("use_sim_time", "false", ""),
        ],
        "subscribers" => port("pointcloud", "/sensing/lidar/concatenated/pointcloud"),
        "clients" => port("get_config", "/api/perception/get_config"),
        "publishers" => port("objects", "/perception/objects"),
        "servers" => port("reset", "/perception/pipeline/reset"),
        "system_launches" => vlist![vmap! {
            "package" => "autoware_global_parameter_loader",
            "file" => "launch/global_params.launch.py",
            "scoped" => false,
            "arguments" => vlist![vmap! {"name" => "use_sim_time", "value" => "$(var use_sim_time)"}],
        }],
    };
    let record = subsystem_record(&subsystem);
    assert_eq!(record, expected);
    assert_eq!(record.py_repr(), expected.py_repr());
}

#[test]
fn test_subsystem_interface_is_the_system_boundary() {
    let tmp = TempDir::new("subsystem_boundary");
    let workspace = stage_case("subsystem", tmp.path());
    let (front_end, result) = run_front_end(&workspace, SUBSYSTEM, tmp.path(), None);
    result.unwrap();
    let target = front_end.target.unwrap();
    assert_eq!(target.system_name, "pipeline");
    assert_eq!(target.file_path, Some(text(&workspace.join(SUBSYSTEM))));
    let system = front_end.system_config.unwrap();
    let Config::System(system) = &*system else {
        panic!("the target of a subsystem is a system");
    };
    assert_eq!(system.common.full_name, "pipeline.system");
    assert_eq!(system.common.package.as_deref(), Some("pipeline_pkg"));
    let ports = |ports: &Option<Vec<awsd_model::model::domain::PortDefinition>>| -> Vec<(String, String, String)> {
        ports
            .iter()
            .flatten()
            .map(|port| (port.name.clone(), port.port_role.clone(), port.topic.clone().unwrap()))
            .collect()
    };
    let named = |name: &str, role: &str, topic: &str| (name.to_string(), role.to_string(), topic.to_string());
    assert_eq!(
        ports(&system.inputs),
        [
            named("pointcloud", "subscriber", "/sensing/lidar/concatenated/pointcloud"),
            named("get_config", "client", "/api/perception/get_config"),
        ]
    );
    assert_eq!(
        ports(&system.outputs),
        [
            named("objects", "publisher", "/perception/objects"),
            named("reset", "server", "/perception/pipeline/reset"),
        ]
    );
    // Every boundary port is connected to the instance port of its name.
    assert_eq!(
        system.connections.py_repr(),
        "[['subscriber.pointcloud', 'pipeline.subscriber.pointcloud'], ['client.get_config', \
         'pipeline.client.get_config'], ['pipeline.publisher.objects', 'publisher.objects'], \
         ['pipeline.server.reset', 'server.reset']]"
    );
    let components = system.components.as_ref().unwrap();
    assert_eq!(components.len(), 1);
    assert_eq!(components[0].name.as_deref(), Some("pipeline"));
    assert_eq!(components[0].entity.as_deref(), Some("Pipeline.module"));
    assert_eq!(components[0].compute_unit.as_deref(), Some("pipeline"));
    assert_eq!(components[0].parameter_sets, ["Pipeline.parameter_set"]);
    assert_eq!(components[0].path, Value::from("/perception/pipeline"));
    assert_eq!(
        system.arguments.py_repr(),
        "[{'name': 'score_threshold'}, {'name': 'pointcloud_container_name'}, {'name': 'use_sim_time'}]"
    );
    assert_eq!(system.remaps, None);
    assert_eq!(system.variables, Value::Null);
    assert_eq!(system.debug_reads, Value::Null);
}

/// The cases of the build test that the reader rejects.
#[test]
fn test_subsystem_errors() {
    let cases: [(&[(&str, &str)], &str); 19] = [
        (
            &[("connections", "connections: []\n")],
            "unknown key(s) ['connections']",
        ),
        (
            &[(
                "instance",
                "instance:\n  - name: pipeline\n    entity: Pipeline.module\n",
            )],
            "'instance' must be a mapping",
        ),
        (
            &[("publishers", "publishers:\n  - name: objects\n    topic: relative\n")],
            "must be an absolute ROS name",
        ),
        (
            &[("publishers", "publishers:\n  - name: objects\n    topic: //objects\n")],
            "must be an absolute ROS name",
        ),
        (
            &[(
                "clients",
                "clients:\n  - name: pointcloud\n    topic: /api/pointcloud\n",
            )],
            "client port 'pointcloud' is already declared in subscribers",
        ),
        (&[("name", "name: other\n")], "differs from the file name"),
        (&[("name", "name: pipe.line\n")], "must match"),
        (
            &[("instance", "instance:\n  name: pipe.line\n  entity: Pipeline.module\n")],
            "instance name 'pipe.line' must match",
        ),
        (
            &[(
                "publishers",
                "publishers:\n  - name: obj.ects\n    topic: /perception/objects\n",
            )],
            "port name 'obj.ects' must match",
        ),
        (
            &[("instance", "instance:\n  name: pipeline\n  entity: Pipeline.system\n")],
            "must be a module or a node",
        ),
        (
            &[(
                "instance",
                "instance:\n  name: pipeline\n  entity: Pipeline.module\n  parameter_set: Pipeline.parameter_set\n",
            )],
            "must be a list of parameter set names",
        ),
        (
            &[("variables", "variables:\n  - name: score_threshold\n    value: 1\n")],
            "both an argument and a variable",
        ),
        (
            &[("arguments", "arguments:\n  - name: a\n  - name: a\n")],
            "argument 'a' is declared twice",
        ),
        (
            &[(
                "system_launches",
                "system_launches:\n  - package: p\n    file: f\n    scoped: 'no'\n",
            )],
            "'scoped' must be a boolean",
        ),
        (
            &[(
                "system_launches",
                "system_launches:\n  - package: p\n    file: f\n    arguments:\n      - name: a\n",
            )],
            "requires 'value'",
        ),
        (
            &[(
                "global_parameters",
                "global_parameters:\n  - name: use_sim_time\n    value: true\n",
            )],
            "'global_parameters' must be a mapping",
        ),
        (
            &[("global_parameters", "global_parameters:\n  values: []\n")],
            "unknown global parameter key(s) ['values']",
        ),
        (
            &[("global_parameters", "global_parameters:\n  param_files: a.param.yaml\n")],
            "'param_files' must be a list",
        ),
        (
            &[(
                "global_parameters",
                "global_parameters:\n  param_values:\n    - name: use_sim_time\n      value: true\n",
            )],
            "must not launch autoware_global_parameter_loader",
        ),
    ];
    for (changes, message) in cases {
        let tmp = TempDir::new("subsystem_errors");
        let workspace = stage_case("subsystem", tmp.path());
        rewrite_subsystem(&workspace, changes);
        let (_, result) = run_front_end(&workspace, SUBSYSTEM, tmp.path(), None);
        let error = result.unwrap_err();
        assert!(error.is_designer_error(), "{message}");
        assert!(error.message.contains(message), "{message}: {}", error.message);
        assert!(error.message.contains("pipeline.subsystem.yaml"), "{}", error.message);
        assert!(error.source.is_some(), "{message}");
    }
}

#[test]
fn test_subsystem_instance_parameter_sets_wins_over_its_older_name() {
    let tmp = TempDir::new("subsystem_parameter_sets");
    let workspace = stage_case("subsystem", tmp.path());
    let path = rewrite_subsystem(
        &workspace,
        &[(
            "instance",
            "instance:\n  name: pipeline\n  entity: Pipeline.module\n  path: /perception/pipeline\n  parameter_sets: \
             []\n  parameter_set: [Old.parameter_set]\n",
        )],
    );
    let (subsystem, records) = log::capture(|| parse_subsystem(&text(&path)).unwrap());
    assert_eq!(subsystem.instance.get("parameter_set"), None);
    assert_eq!(subsystem.instance.get("parameter_sets"), Some(&vlist![]));
    let warnings: Vec<&log::Record> = records.iter().filter(|record| record.level == Level::Warning).collect();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].logger, "autoware_system_designer.subsystem.reader");
    assert!(warnings[0].message.contains("'parameter_set' is ignored"));
}

#[test]
fn test_subsystem_debug_read_is_a_publisher_level() {
    let tmp = TempDir::new("subsystem_debug_read");
    let workspace = stage_case("debug", tmp.path());
    let path = workspace.join("debug_pkg/planner.subsystem.yaml");
    write(
        &path,
        "name: planner\ninstance:\n  name: planner\n  entity: Planner.node\npublishers:\n  - name: markers\n    topic: \
         /planner/markers\n    debug_read: everywhere\n",
    );
    let error = parse_subsystem(&text(&path)).unwrap_err();
    assert!(error.is_designer_error());
    assert!(
        error.message.contains("'debug_read' is one of ['local', 'full']"),
        "{}",
        error.message
    );

    write(
        &path,
        "name: planner\ninstance:\n  name: planner\n  entity: Planner.node\npublishers:\n  - name: markers\n    topic: \
         /planner/markers\n    debug_read: local\n",
    );
    let subsystem = parse_subsystem(&text(&path)).unwrap();
    assert_eq!(subsystem.outputs[0].debug_read.as_deref(), Some("local"));
}
