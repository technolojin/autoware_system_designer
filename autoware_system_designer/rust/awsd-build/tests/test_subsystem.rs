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

//! Subsystem targets: an instance behind a generated entry launch file.
//!
//! The reader of a subsystem file is tested with its module (`awsd-model`), the plan of the parameter files with
//! the generator (`awsd-generate`), and the `generate-subsystem` command with the commands (`awsd-cli`).

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use awsd_base::{json, vlist, vmap, Value};
use awsd_generate::generator::subsystem_launcher::check_replaceable_launch_file;
use common::design::{edit_yaml, find_all, iter_all, load_yaml, read_text, write_text, ValueExt};
use common::pipeline_harness::{run_pipeline, run_pipeline_with, stage_case, PipelineRun, RunOptions};
use common::TempDir;
use roxmltree::{Document, Node};

const SUBSYSTEM: &str = "pipeline_pkg/design/pipeline.subsystem.yaml";

fn strict() -> RunOptions {
    RunOptions {
        strict: true,
        ..Default::default()
    }
}

/// The strict build of the subsystem of a workspace.
fn build(workspace: &Path, tmp: &TempDir) -> PipelineRun {
    run_pipeline_with(workspace, SUBSYSTEM, tmp.root(), &strict()).expect("pipeline run")
}

/// The message of the designer error a strict build of the subsystem ends with.
fn build_error(workspace: &Path, tmp: &TempDir) -> String {
    let failure = run_pipeline_with(workspace, SUBSYSTEM, tmp.root(), &strict()).expect_err("the build has to fail");
    assert!(failure.error.is_designer_error(), "{:?}", failure.error);
    failure.error.to_string()
}

fn literal(text: &str) -> Value {
    json::loads(text).expect("JSON of a test")
}

/// Sets the keys of the subsystem file to the values given, and removes a key given no value.
fn rewrite_subsystem(workspace: &Path, changes: &[(&str, Option<Value>)]) {
    edit_yaml(&workspace.join(SUBSYSTEM), |data| {
        for (key, value) in changes {
            match value {
                None => {
                    data.as_map_mut().expect("subsystem").remove(key);
                }
                Some(value) => data.set(key, value.clone()),
            }
        }
    });
}

fn entry_launch_file(run: &PipelineRun) -> String {
    read_text(&run.out_root.join("launch").join("pipeline.launch.xml"))
}

/// Two attributes of each element as a mapping from the first to the second, None where one is not set.
fn pairs<'a>(elements: &[Node<'a, '_>], key: &str, value: &str) -> BTreeMap<Option<&'a str>, Option<&'a str>> {
    elements
        .iter()
        .map(|element| (element.attribute(key), element.attribute(value)))
        .collect()
}

fn mapping<'a>(expected: &[(&'a str, &'a str)]) -> BTreeMap<Option<&'a str>, Option<&'a str>> {
    expected.iter().map(|(key, value)| (Some(*key), Some(*value))).collect()
}

/// The first child of an element with a tag, as `element.find(tag)` gives it.
fn find<'a, 'input>(element: Node<'a, 'input>, tag: &str) -> Option<Node<'a, 'input>> {
    find_all(element, tag).into_iter().next()
}

/// Composable nodes by name: (container target, remaps).
type Loaded<'a> = BTreeMap<&'a str, (Option<&'a str>, BTreeMap<Option<&'a str>, Option<&'a str>>)>;

fn loaded_nodes<'a>(root: Node<'a, '_>) -> Loaded<'a> {
    let mut nodes = Loaded::new();
    for load in iter_all(root, "load_composable_node") {
        for node in iter_all(load, "composable_node") {
            let remaps = pairs(&iter_all(node, "remap"), "from", "to");
            nodes.insert(
                node.attribute("name").expect("node name"),
                (load.attribute("target"), remaps),
            );
        }
    }
    nodes
}

/// Namespace pushed by each group, by the names of the nodes directly in it.
fn groups<'a>(root: Node<'a, '_>) -> BTreeMap<Option<&'a str>, Option<&'a str>> {
    let mut groups = BTreeMap::new();
    for group in iter_all(root, "group") {
        let Some(push) = find(group, "push-ros-namespace") else {
            continue;
        };
        for child in group.children().filter(Node::is_element) {
            let tag = child.tag_name().name();
            if tag == "node" || tag == "node_container" {
                groups.insert(child.attribute("name"), push.attribute("namespace"));
            } else if tag == "load_composable_node" {
                let node = find(child, "composable_node").expect("composable node");
                groups.insert(node.attribute("name"), push.attribute("namespace"));
            }
        }
    }
    groups
}

#[test]
fn test_subsystem_generates_one_launch_file() {
    let tmp = TempDir::new("subsystem_generates_one_launch_file");
    let workspace = stage_case("subsystem", tmp.root());
    let run = build(&workspace, &tmp);

    let entry = entry_launch_file(&run);
    let document = Document::parse(&entry).expect("launch file");
    let root = document.root_element();
    assert_eq!(
        pairs(&find_all(root, "arg"), "name", "default"),
        mapping(&[
            ("score_threshold", "0.3"),
            ("pointcloud_container_name", "pointcloud_container"),
            ("use_sim_time", "false"),
            ("input/pointcloud", "/sensing/lidar/concatenated/pointcloud"),
            ("input/get_config", "/api/perception/get_config"),
            ("output/objects", "/perception/objects"),
            ("output/reset", "/perception/pipeline/reset"),
        ])
    );
    assert!(!run.launcher_dir("default").exists());

    // System launches precede the instance.
    let system_launch = find(root, "group").expect("group of the system launches");
    assert_eq!(system_launch.attribute("scoped"), Some("false"));
    let include = find(system_launch, "include").expect("include");
    assert_eq!(
        include.attribute("file"),
        Some("$(find-pkg-share autoware_global_parameter_loader)/launch/global_params.launch.py")
    );
    assert_eq!(
        pairs(&find_all(include, "arg"), "name", "value"),
        mapping(&[("use_sim_time", "$(var use_sim_time)")])
    );

    // Interface topics are reached through the interface arguments.
    let nodes = loaded_nodes(root);
    let (target, remaps) = &nodes["filter_primary"];
    assert_eq!(*target, Some("$(var pointcloud_container_name)"));
    assert_eq!(remaps[&Some("~/input/pointcloud")], Some("$(var input/pointcloud)"));
    assert_eq!(
        nodes["filter_secondary"].1[&Some("~/input/pointcloud")],
        Some("$(var input/pointcloud)")
    );
    assert_eq!(nodes["node_merger"].0, Some("/perception/pipeline/pipeline_container"));
    assert_eq!(
        nodes["node_merger"].1[&Some("~/output/objects")],
        Some("$(var output/objects)")
    );
    // Services are bound like topics: a server through its output argument, clients through the input one.
    assert_eq!(
        nodes["node_merger"].1[&Some("~/output/reset")],
        Some("$(var output/reset)")
    );
    assert_eq!(remaps[&Some("~/input/get_config")], Some("$(var input/get_config)"));
    assert_eq!(
        nodes["filter_secondary"].1[&Some("~/input/get_config")],
        Some("$(var input/get_config)")
    );

    // Nodes sit in the group of their namespace; the external group starts no container.
    let groups = groups(root);
    assert_eq!(groups[&Some("filter_primary")], Some("pipeline"));
    assert_eq!(groups[&Some("pipeline_container")], Some("pipeline"));
    let loads = iter_all(root, "load_composable_node");
    let loaded = loads
        .iter()
        .map(|load| find(*load, "composable_node").expect("composable node"));
    let mut started = iter_all(root, "node");
    started.extend(loaded);
    assert!(started.iter().all(|node| node.attribute("namespace").is_none()));
    let containers = iter_all(root, "node_container");
    assert!(containers
        .iter()
        .all(|container| container.attribute("namespace") == Some("")));
    let names: Vec<Option<&str>> = containers.iter().map(|container| container.attribute("name")).collect();
    assert_eq!(names, [Some("pipeline_container")]);
    let pipeline_group = iter_all(root, "group")
        .into_iter()
        .find(|group| find(*group, "node_container").is_some())
        .expect("group of the container");
    let tags: Vec<&str> = pipeline_group
        .children()
        .filter(Node::is_element)
        .map(|child| child.tag_name().name())
        .collect();
    let index = |tag: &str| tags.iter().position(|found| *found == tag).expect("tag in the group");
    assert!(index("node_container") < index("load_composable_node"));
    let primary = iter_all(root, "composable_node")
        .into_iter()
        .find(|node| node.attribute("name") == Some("filter_primary"))
        .expect("filter_primary");
    assert_eq!(
        pairs(&iter_all(primary, "param"), "name", "value")[&Some("score_threshold")],
        Some("$(var score_threshold)")
    );
}

#[test]
fn test_subsystem_manifest_records_the_launch_file_interface() {
    let tmp = TempDir::new("subsystem_manifest_records_the_launch_file_interface");
    let workspace = stage_case("subsystem", tmp.root());
    let run = build(&workspace, &tmp);

    let manifest = common::pipeline_harness::read_json(&run.exports_dir().join("deployment.json"));
    assert_eq!(manifest.at("kind").text(), "subsystem");
    assert_eq!(*manifest.at("launch_units"), literal(r#"{"default": []}"#));
    let subsystem = manifest.at("subsystem");
    assert_eq!(subsystem.at("launch_file").text(), "launch/pipeline.launch.xml");
    assert!(run.out_root.join(subsystem.at("launch_file").text()).is_file());
    assert_eq!(
        *subsystem.at("arguments"),
        literal(
            r#"[
                {"name": "score_threshold", "default": "0.3", "description": ""},
                {
                    "name": "pointcloud_container_name",
                    "default": "pointcloud_container",
                    "description": "container started by the caller"
                },
                {"name": "use_sim_time", "default": "false", "description": ""}
            ]"#
        )
    );
    assert_eq!(
        *subsystem.at("external_containers"),
        literal(
            r#"[
                {
                    "name": "$(var pointcloud_container_name)",
                    "package": "rclcpp_components",
                    "executable": "component_container_mt"
                }
            ]"#
        )
    );
    assert_eq!(
        *subsystem.at("subscribers"),
        literal(r#"[{"name": "pointcloud", "topic": "/sensing/lidar/concatenated/pointcloud"}]"#)
    );
    assert_eq!(
        *subsystem.at("publishers"),
        literal(r#"[{"name": "objects", "topic": "/perception/objects"}]"#)
    );
    assert_eq!(
        *subsystem.at("servers"),
        literal(r#"[{"name": "reset", "topic": "/perception/pipeline/reset"}]"#)
    );
    assert_eq!(
        *subsystem.at("clients"),
        literal(r#"[{"name": "get_config", "topic": "/api/perception/get_config"}]"#)
    );
    assert_eq!(
        *subsystem.at("system_launches"),
        literal(
            r#"[
                {
                    "package": "autoware_global_parameter_loader",
                    "file": "launch/global_params.launch.py",
                    "scoped": false,
                    "arguments": [{"name": "use_sim_time", "value": "$(var use_sim_time)"}]
                }
            ]"#
        )
    );
}

/// Role and topic of each port of a list, by name.
fn boundary_ports(ports: &Value) -> BTreeMap<String, (String, String)> {
    let described = |port: &Value| {
        (
            port.at("name").text().to_string(),
            (port.at("role").text().to_string(), port.at("topic").text().to_string()),
        )
    };
    ports.list().iter().map(described).collect()
}

fn roles(expected: &[(&str, &str, &str)]) -> BTreeMap<String, (String, String)> {
    expected
        .iter()
        .map(|(name, role, topic)| (name.to_string(), (role.to_string(), topic.to_string())))
        .collect()
}

#[test]
fn test_subsystem_interface_is_the_system_boundary() {
    let tmp = TempDir::new("subsystem_interface_is_the_system_boundary");
    let workspace = stage_case("subsystem", tmp.root());
    let run = build(&workspace, &tmp);
    let structure = run.structure("default");
    let root = structure.at("data");
    assert_eq!(
        boundary_ports(root.at("in_ports")),
        roles(&[
            ("pointcloud", "subscriber", "/sensing/lidar/concatenated/pointcloud"),
            ("get_config", "client", "/api/perception/get_config"),
        ])
    );
    assert_eq!(
        boundary_ports(root.at("out_ports")),
        roles(&[
            ("objects", "publisher", "/perception/objects"),
            ("reset", "server", "/perception/pipeline/reset"),
        ])
    );
    let ports = root.at("in_ports").list().iter().chain(root.at("out_ports").list());
    let boundary: BTreeSet<&str> = ports.map(|port| port.at("unique_id").text()).collect();
    let links = root.at("links").list().iter();
    let linked: BTreeSet<&str> = links
        .flat_map(|link| [link.at("from_port_id").text(), link.at("to_port_id").text()])
        .collect();
    assert!(boundary.is_subset(&linked));
}

#[test]
fn test_subsystem_errors() {
    let cases: &[(&[(&str, &str)], &str)] = &[
        (&[("connections", "[]")], "unknown key(s) ['connections']"),
        (
            &[("instance", r#"[{"name": "pipeline", "entity": "Pipeline.module"}]"#)],
            "'instance' must be a mapping",
        ),
        (
            &[("publishers", r#"[{"name": "objects", "topic": "relative"}]"#)],
            "must be an absolute ROS name",
        ),
        (
            &[("publishers", r#"[{"name": "objects", "topic": "//objects"}]"#)],
            "must be an absolute ROS name",
        ),
        (
            &[("clients", r#"[{"name": "pointcloud", "topic": "/api/pointcloud"}]"#)],
            "client port 'pointcloud' is already declared in subscribers",
        ),
        (
            &[("servers", r#"[{"name": "restart", "topic": "/perception/restart"}]"#)],
            "'restart' not in 'pipeline'",
        ),
        (&[("name", r#""other""#)], "differs from the file name"),
        (&[("name", r#""pipe.line""#)], "must match"),
        (
            &[("instance", r#"{"name": "pipe.line", "entity": "Pipeline.module"}"#)],
            "instance name 'pipe.line' must match",
        ),
        (
            &[(
                "publishers",
                r#"[{"name": "obj.ects", "topic": "/perception/objects"}]"#,
            )],
            "port name 'obj.ects' must match",
        ),
        (
            &[("instance", r#"{"name": "pipeline", "entity": "Pipeline.system"}"#)],
            "must be a module or a node",
        ),
        (
            &[(
                "instance",
                r#"{"name": "pipeline", "entity": "Pipeline.module", "parameter_set": "Pipeline.parameter_set"}"#,
            )],
            "must be a list of parameter set names",
        ),
        (
            &[("variables", r#"[{"name": "score_threshold", "value": 1}]"#)],
            "both an argument and a variable",
        ),
        (
            &[("arguments", r#"[{"name": "a"}, {"name": "a"}]"#)],
            "argument 'a' is declared twice",
        ),
        (
            &[(
                "arguments",
                r#"[
                    {"name": "score_threshold"},
                    {"name": "pointcloud_container_name"},
                    {"name": "use_sim_time"},
                    {"name": "output/objects"}
                ]"#,
            )],
            "external interface 'output/objects' collides with an argument",
        ),
        (
            &[(
                "arguments",
                r#"[{"name": "score_threshold"}, {"name": "use_sim_time"}]"#,
            )],
            "$(var pointcloud_container_name)",
        ),
        (
            &[("subscribers", r#"[{"name": "lidar", "topic": "/sensing/lidar"}]"#)],
            "input port 'lidar' not in 'pipeline'",
        ),
        (
            &[("publishers", r#"[{"name": "markers", "topic": "/perception/markers"}]"#)],
            "'markers' not in 'pipeline'",
        ),
        (
            &[("system_launches", r#"[{"package": "p", "file": "f", "scoped": "no"}]"#)],
            "'scoped' must be a boolean",
        ),
        (
            &[(
                "system_launches",
                r#"[{"package": "p", "file": "f", "arguments": [{"name": "a"}]}]"#,
            )],
            "requires 'value'",
        ),
        (
            &[("global_parameters", r#"[{"name": "use_sim_time", "value": true}]"#)],
            "'global_parameters' must be a mapping",
        ),
        (
            &[("global_parameters", r#"{"values": []}"#)],
            "unknown global parameter key(s) ['values']",
        ),
        (
            &[("global_parameters", r#"{"param_files": "a.param.yaml"}"#)],
            "'param_files' must be a list",
        ),
        (
            &[(
                "global_parameters",
                r#"{"param_values": [{"name": "use_sim_time", "value": true}]}"#,
            )],
            "must not launch autoware_global_parameter_loader",
        ),
    ];
    for (changes, message) in cases {
        let tmp = TempDir::new("subsystem_errors");
        let workspace = stage_case("subsystem", tmp.root());
        let changes: Vec<(&str, Option<Value>)> = changes
            .iter()
            .map(|(key, value)| (*key, Some(literal(value))))
            .collect();
        rewrite_subsystem(&workspace, &changes);
        let found = build_error(&workspace, &tmp);
        assert!(found.contains(message), "{message}: {found}");
        assert!(found.contains("pipeline.subsystem.yaml"), "{message}: {found}");
    }
}

#[test]
fn test_subsystem_global_parameters_reach_every_node() {
    fn launched<'a>(data: &'a Value, found: &mut Vec<&'a Value>) {
        let plugin = data.get("launcher").and_then(|launcher| launcher.get("plugin"));
        if data.get_str("entity_type") == Some("node") && plugin.is_some_and(Value::truthy) {
            found.push(data);
        }
        for child in data.get("children").map(Value::items).unwrap_or_default() {
            launched(child, found);
        }
    }

    let tmp = TempDir::new("subsystem_global_parameters_reach_every_node");
    let workspace = stage_case("subsystem", tmp.root());
    rewrite_subsystem(
        &workspace,
        &[
            ("system_launches", None),
            (
                "global_parameters",
                Some(literal(
                    r#"{"param_values": [{"name": "use_sim_time", "type": "bool", "value": true}]}"#,
                )),
            ),
        ],
    );
    let run = build(&workspace, &tmp);

    let structure = run.structure("default");
    let mut nodes = Vec::new();
    launched(structure.at("data"), &mut nodes);
    assert_eq!(nodes.len(), 3);
    for node in nodes {
        let values = node.at("launcher").at("param_values").list().iter();
        let parameters: Vec<&Value> = values
            .filter(|parameter| parameter.at("name").text() == "use_sim_time")
            .collect();
        assert_eq!(parameters.len(), 1, "{parameters:?}");
        assert_eq!(*parameters[0].at("value"), Value::Bool(true));
        assert_eq!(parameters[0].at("parameter_type").text(), "global");
    }
}

#[test]
fn test_subsystem_external_group_name_resolves_variables() {
    let tmp = TempDir::new("subsystem_external_group_name_resolves_variables");
    let workspace = stage_case("subsystem", tmp.root());
    let mut data = load_yaml(&workspace.join(SUBSYSTEM));
    data.at_mut("node_groups").nth_mut(0).set(
        "name",
        Value::from("$(var container_ns)/$(var pointcloud_container_name)"),
    );
    rewrite_subsystem(
        &workspace,
        &[
            ("node_groups", Some(data.at("node_groups").clone())),
            (
                "variables",
                Some(literal(r#"[{"name": "container_ns", "value": "/sensing"}]"#)),
            ),
        ],
    );
    let run = build(&workspace, &tmp);
    let entry = entry_launch_file(&run);
    let document = Document::parse(&entry).expect("launch file");
    let nodes = loaded_nodes(document.root_element());
    assert_eq!(
        nodes["filter_primary"].0,
        Some("/sensing/$(var pointcloud_container_name)")
    );
    let manifest = common::pipeline_harness::read_json(&run.exports_dir().join("deployment.json"));
    assert_eq!(
        manifest.at("subsystem").at("external_containers").column("name"),
        [Value::from("/sensing/$(var pointcloud_container_name)")]
    );
}

const DIAG: &str = "diagnostic_msgs/msg/DiagnosticArray";

/// Merger and the primary filter each publish 'diag', exported as diag_a and diag_b.
fn export_diagnostics(workspace: &Path, global_topic: Option<&str>, topic_a: &str, topic_b: &str) {
    let package = workspace.join("pipeline_pkg");

    let mut port = vmap! {"name" => "diag", "message_type" => DIAG};
    if let Some(global_topic) = global_topic {
        port.set("global", Value::from(global_topic));
    }
    for node in ["Merger.node.yaml", "Filter.node.yaml"] {
        edit_yaml(&package.join(node), |data| {
            let publishers = data.as_map_mut().expect("node");
            publishers.entry_or_insert("publishers", vlist![]).push(port.clone());
        });
    }

    edit_yaml(&package.join("Pipeline.module.yaml"), |data| {
        let publishers = data.at_mut("publishers");
        publishers.push(vmap! {"name" => "diag_a"});
        publishers.push(vmap! {"name" => "diag_b"});
        let connections = data.at_mut("connections");
        connections.push(vlist!["node_merger.publisher.diag", "publisher.diag_a"]);
        connections.push(vlist!["filter_primary.publisher.diag", "publisher.diag_b"]);
    });
    edit_yaml(&package.join("design/pipeline.subsystem.yaml"), |data| {
        let publishers = data.at_mut("publishers");
        publishers.push(vmap! {"name" => "diag_a", "topic" => topic_a});
        publishers.push(vmap! {"name" => "diag_b", "topic" => topic_b});
    });
}

#[test]
fn test_subsystem_interface_ports_share_no_topic() {
    let tmp = TempDir::new("subsystem_interface_ports_share_no_topic");
    let workspace = stage_case("subsystem", tmp.root());
    export_diagnostics(&workspace, None, "/diagnostics", "/diagnostics");
    let message = build_error(&workspace, &tmp);
    assert!(message.contains("E_INTERFACE_TOPIC_SHARED"), "{message}");
    assert!(message.contains("publisher 'diag_a', publisher 'diag_b'"), "{message}");
}

#[test]
fn test_subsystem_interface_ports_share_a_global_topic() {
    let tmp = TempDir::new("subsystem_interface_ports_share_a_global_topic");
    let workspace = stage_case("subsystem", tmp.root());
    export_diagnostics(&workspace, Some("/diagnostics"), "/diagnostics", "/diagnostics");
    let run = build(&workspace, &tmp);
    let entry = entry_launch_file(&run);
    let document = Document::parse(&entry).expect("launch file");
    let root = document.root_element();
    // A global topic is fixed: no interface argument, and every node keeps it.
    let arguments = iter_all(root, "arg");
    let names = arguments
        .iter()
        .map(|argument| argument.attribute("name").expect("argument name"));
    let of_diagnostics: Vec<&str> = names.filter(|name| name.contains("diag")).collect();
    assert!(of_diagnostics.is_empty(), "{of_diagnostics:?}");
    let nodes = loaded_nodes(root);
    for name in ["filter_primary", "filter_secondary", "node_merger"] {
        assert_eq!(nodes[name].1[&Some("~/output/diag")], Some("/diagnostics"), "{name}");
    }
}

#[test]
fn test_subsystem_interface_keeps_a_global_topic() {
    let tmp = TempDir::new("subsystem_interface_keeps_a_global_topic");
    let workspace = stage_case("subsystem", tmp.root());
    export_diagnostics(&workspace, Some("/diagnostics"), "/diagnostics", "/other");
    let message = build_error(&workspace, &tmp);
    assert!(message.contains("E_INTERFACE_GLOBAL"), "{message}");
}

#[test]
fn test_external_group_requires_a_subsystem() {
    let tmp = TempDir::new("external_group_requires_a_subsystem");
    let workspace = stage_case("module_pipeline", tmp.root());
    edit_yaml(&workspace.join("pipeline_pkg/Chain.system.yaml"), |data| {
        data.at_mut("node_groups").nth_mut(0).set("external", Value::Bool(true));
    });
    let failure =
        run_pipeline(&workspace, "pipeline_pkg/Chain.system.yaml", tmp.root()).expect_err("the build has to fail");
    assert!(failure.error.is_designer_error(), "{:?}", failure.error);
    let message = failure.error.to_string();
    assert!(message.contains("only a subsystem"), "{message}");
}

#[test]
fn test_generated_launch_file_replaces_only_a_generated_one() {
    let tmp = TempDir::new("generated_launch_file_replaces_only_a_generated_one");
    let workspace = stage_case("subsystem", tmp.root());
    let run = build(&workspace, &tmp);
    let generated = run.out_root.join("launch").join("pipeline.launch.xml");
    check_replaceable_launch_file(generated.to_str().expect("path")).expect("a generated launch file");
    check_replaceable_launch_file(&tmp.path("absent.launch.xml")).expect("no launch file");

    let handwritten = tmp.write("pipeline.launch.xml", "<launch/>\n");
    let error = check_replaceable_launch_file(&handwritten).expect_err("a launch file written by hand");
    assert!(error.is_designer_error(), "{error:?}");
    assert!(error.to_string().contains("was not generated"), "{error}");
}

#[test]
fn test_subsystem_parameters_stay_apart_from_package_config() {
    let tmp = TempDir::new("subsystem_parameters_stay_apart_from_package_config");
    let workspace = stage_case("subsystem", tmp.root());
    let own = tmp
        .root()
        .join("out")
        .join("config")
        .join("pipeline")
        .join("own.param.yaml");
    write_text(&own, "{}\n");
    let run = build(&workspace, &tmp);
    let directory = std::fs::read_dir(own.parent().expect("directory")).expect("directory");
    let names: Vec<String> = directory
        .map(|entry| entry.expect("entry").file_name().to_str().expect("name").to_string())
        .collect();
    assert_eq!(names, ["own.param.yaml"]);
    assert!(run
        .out_root
        .join("exports/pipeline/config/perception/pipeline/filter_primary.param.yaml")
        .is_file());
}

/// Source file, name and value of a parameter of a launch file.
type Param<'a> = (Option<&'a str>, Option<&'a str>, Option<&'a str>);

fn param_attributes<'a>(param: Node<'a, '_>) -> Param<'a> {
    (
        param.attribute("from"),
        param.attribute("name"),
        param.attribute("value"),
    )
}

#[test]
fn test_subsystem_parameter_files() {
    let tmp = TempDir::new("subsystem_parameter_files");
    let workspace = stage_case("subsystem", tmp.root());
    let run = build(&workspace, &tmp);
    let entry = entry_launch_file(&run);
    let document = Document::parse(&entry).expect("launch file");
    let params: BTreeMap<&str, Vec<Param>> = iter_all(document.root_element(), "composable_node")
        .into_iter()
        .map(|node| {
            let params = iter_all(node, "param").into_iter().map(param_attributes);
            (node.attribute("name").expect("node name"), params.collect())
        })
        .collect();
    let file_ref = |node: &str| {
        format!("$(find-pkg-share pipeline_pkg)/exports/pipeline/config/perception/pipeline/{node}.param.yaml")
    };
    // Build-time values load from a file; a value with a substitution stays inline after it.
    let (primary, secondary) = (file_ref("filter_primary"), file_ref("filter_secondary"));
    assert_eq!(
        params["filter_primary"],
        [
            (Some(primary.as_str()), None, None),
            (None, Some("score_threshold"), Some("$(var score_threshold)")),
        ]
    );
    assert_eq!(params["filter_secondary"], [(Some(secondary.as_str()), None, None)]);
    let written = load_yaml(
        &run.out_root
            .join("exports/pipeline/config/perception/pipeline/filter_secondary.param.yaml"),
    );
    assert_eq!(
        written,
        literal(
            // The node default follows its default file in launch order.
            r#"{
                "/**": {
                    "ros__parameters": {
                        "score_threshold": 0.5,
                        "max_range": 100.0,
                        "labels": ["car", "truck"],
                        "filter": {"enabled": true}
                    }
                }
            }"#
        )
    );
}
