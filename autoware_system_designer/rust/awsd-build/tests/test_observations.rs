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

//! Observer nodes and the topic selections parameter sets give them, in a build.
//!
//! The selector engine is tested with its module (`awsd_base::common::selectors`), the checks of the linter and
//! the selection report with the commands (`awsd-cli`).

mod common;

use std::collections::BTreeMap;
use std::path::Path;

use awsd_base::{json, Value};
use common::design::{load_yaml, replace_in_file, write_text, ValueExt};
use common::pipeline_harness::{run_pipeline_with, stage_case, PipelineFailure, PipelineRun, RunOptions};
use common::TempDir;
use regex::Regex;

const SYSTEM: &str = "observation_pkg/Observation.system.yaml";

fn options(workspace: &Path, strict: bool) -> RunOptions {
    RunOptions {
        strict,
        workspace_yaml: Some(workspace.join("workspace.yaml").to_str().expect("path").to_string()),
        ..Default::default()
    }
}

/// A non-strict build of the system of a workspace.
fn run(workspace: &Path, tmp_path: &Path) -> PipelineRun {
    run_pipeline_with(workspace, SYSTEM, tmp_path, &options(workspace, false)).expect("pipeline run")
}

/// The failure of a non-strict build, which has to be an error of the designer.
fn failure(workspace: &Path, tmp_path: &Path) -> PipelineFailure {
    let failure =
        run_pipeline_with(workspace, SYSTEM, tmp_path, &options(workspace, false)).expect_err("the build has to fail");
    assert!(failure.error.is_designer_error(), "{:?}", failure.error);
    failure
}

/// The strict build of the fixture as it is.
fn built(test: &str) -> (TempDir, PipelineRun) {
    let tmp = TempDir::new(test);
    let workspace = stage_case("observation", tmp.root());
    let run = run_pipeline_with(&workspace, SYSTEM, tmp.root(), &options(&workspace, true)).expect("pipeline run");
    (tmp, run)
}

/// The observation record of a node of a mode.
fn observation(run: &PipelineRun, mode: &str, node: &str) -> Value {
    let structure = run.structure(mode);
    let entries = structure.at("metadata").at("observations").list();
    // A later record of a node replaces an earlier one, as in a mapping by the node.
    let found = entries.iter().rev().find(|entry| entry.at("node").text() == node);
    found.unwrap_or_else(|| panic!("no observation of {node}")).clone()
}

/// The nodes of a structure by path.
fn nodes(data: &Value) -> BTreeMap<String, Value> {
    fn walk(data: &Value, found: &mut BTreeMap<String, Value>) {
        if data.get_str("entity_type") == Some("node") {
            found.insert(data.at("path").text().to_string(), data.clone());
        }
        for child in data.get("children").map(Value::items).unwrap_or_default() {
            walk(child, found);
        }
    }
    let mut found = BTreeMap::new();
    walk(data, &mut found);
    found
}

fn by_name(entries: &Value) -> BTreeMap<String, Value> {
    entries
        .list()
        .iter()
        .map(|entry| (entry.at("name").text().to_string(), entry.at("value").clone()))
        .collect()
}

/// The parameter values of the launcher of a node, by name.
fn values(node: &Value) -> BTreeMap<String, Value> {
    by_name(node.at("launcher").at("param_values"))
}

/// The parameters of a node, by name.
fn parameters(node: &Value) -> BTreeMap<String, Value> {
    by_name(node.at("parameters"))
}

fn topics(record: &Value) -> Vec<String> {
    let topics = record.at("topics").list().iter();
    topics.map(|topic| topic.at("topic").text().to_string()).collect()
}

fn observed(node: &Value) -> Vec<Value> {
    node.at("in_ports").column("observed")
}

fn literal(text: &str) -> Value {
    json::loads(text).expect("JSON of a test")
}

fn is_true(value: &Value) -> bool {
    matches!(value, Value::Bool(true))
}

fn search(pattern: &str, text: &str) -> bool {
    Regex::new(pattern).expect("pattern of a test").is_match(text)
}

/// Copies a component subsystem of a build with its parameter sets into the design directory of the package.
fn copy_subsystem(run: &PipelineRun, name: &str, package: &Path) {
    let subsystem_dir = run.exports_dir().join("subsystem").join("default");
    let design_dir = package.join("design");
    std::fs::create_dir_all(&design_dir).expect("design directory");
    let mut sources = vec![subsystem_dir.join(format!("{name}.subsystem.yaml"))];
    for entry in std::fs::read_dir(subsystem_dir.join("parameter_set")).expect("parameter sets of the subsystem") {
        sources.push(entry.expect("entry").path());
    }
    for source in sources {
        let file_name = source.file_name().expect("file name");
        std::fs::copy(&source, design_dir.join(file_name)).expect("copy of a subsystem file");
    }
    write_text(
        &package.join("package.xml"),
        "<package><name>observation_pkg</name></package>",
    );
}

#[test]
fn test_multiple_observer_receives_the_selected_topics_and_their_types() {
    let (_tmp, run) = built("multiple_observer_receives_the_selected_topics_and_their_types");
    let recorder = observation(&run, "default", "/logging/recorder");
    assert_eq!(recorder.at("parameter_set").text(), "Logging.parameter_set");
    assert_eq!(recorder.at("parameter_type").text(), "override");
    // The objects stay inside perception, and the debug image is no output: no node outside reads it.
    assert_eq!(
        *recorder.at("topics"),
        literal(
            r#"[{
                "topic": "/perception/tracks",
                "message_type": "std_msgs/msg/String",
                "publishers": ["/perception/tracker/output/tracks"]
            }]"#
        )
    );
    let structure = run.structure("default");
    let node = &nodes(structure.at("data"))["/logging/recorder"];
    assert_eq!(values(node)["record.topics"], literal(r#"["/perception/tracks"]"#));
    assert_eq!(values(node)["record.types"], literal(r#"["std_msgs/msg/String"]"#));
}

#[test]
fn test_observation_inputs_are_linked_and_take_no_remap() {
    let (_tmp, run) = built("observation_inputs_are_linked_and_take_no_remap");
    let structure = run.structure("default");
    let nodes = nodes(structure.at("data"));
    let in_ports = nodes["/logging/recorder"].at("in_ports").list();
    assert_eq!(in_ports.len(), 1, "{in_ports:?}");
    let port = &in_ports[0];
    assert!(is_true(port.at("observed")));
    assert_eq!(port.at("topic").text(), "/perception/tracks");
    assert_eq!(*nodes["/logging/recorder"].at("launcher").at("ports"), literal("[]"));
    let tracks = nodes["/perception/tracker"].at("out_ports").named("tracks");
    assert!(tracks.at("connected_ids").list().contains(port.at("unique_id")));
}

#[test]
fn test_single_observer_receives_the_topic_and_its_type() {
    let (_tmp, run) = built("single_observer_receives_the_topic_and_its_type");
    let monitor = observation(&run, "default", "/logging/monitor");
    assert_eq!(
        *monitor.at("parameters"),
        literal(
            r#"[
                {"name": "topic", "value": "/planner/trajectory"},
                {"name": "topic_type", "value": "std_msgs/msg/String"},
                {"name": "diag_name", "value": "topic_rate/planner/trajectory"}
            ]"#
        )
    );
}

#[test]
fn test_observer_across_a_bridge_takes_the_far_side_name() {
    let (_tmp, run) = built("observer_across_a_bridge_takes_the_far_side_name");
    let monitor = observation(&run, "default", "/trajectory_monitor");
    assert_eq!(topics(&monitor), ["/main/planner/trajectory"]);
    let structure = run.structure("default");
    let records = structure.at("metadata").at("domain_bridges").list();
    assert_eq!(records.len(), 1, "{records:?}");
    let carried = records[0].at("topics").list().iter();
    let carried: BTreeMap<&str, &Value> = carried.map(|topic| (topic.at("topic").text(), topic)).collect();
    assert_eq!(carried["/planner/trajectory"].at("from").text(), "main");
    assert_eq!(
        carried["/planner/trajectory"].at("far_name").text(),
        "/main/planner/trajectory"
    );
}

#[test]
fn test_mode_set_replaces_the_selection_of_a_component_set() {
    let (_tmp, run) = built("mode_set_replaces_the_selection_of_a_component_set");
    let recorder = observation(&run, "replay", "/logging/recorder");
    assert_eq!(recorder.at("parameter_set").text(), "Replay.parameter_set");
    assert_eq!(recorder.at("parameter_type").text(), "mode");
    assert_eq!(topics(&recorder), ["/sub/lidar/points"]);
    let structure = run.structure("replay");
    let node = &nodes(structure.at("data"))["/logging/recorder"];
    assert_eq!(values(node)["record.topics"], literal(r#"["/sub/lidar/points"]"#));
}

#[test]
fn test_value_of_a_higher_set_drops_the_selection() {
    let (_tmp, run) = built("value_of_a_higher_set_drops_the_selection");
    let recorder = observation(&run, "fixed", "/logging/recorder");
    assert!(is_true(recorder.at("dropped")));
    // The observer subscribes the topics the value names.
    assert_eq!(topics(&recorder), ["/planner/trajectory"]);
    let structure = run.structure("fixed");
    let nodes = nodes(structure.at("data"));
    assert_eq!(observed(&nodes["/logging/recorder"]), [Value::Bool(true)]);
    assert!(observed(&nodes["/logging/recorder"]).iter().all(is_true));
    assert_eq!(
        values(&nodes["/logging/recorder"])["record.topics"],
        literal(r#"["/planner/trajectory"]"#)
    );
}

#[test]
fn test_component_subsystem_takes_the_delivered_values() {
    let (_built, run) = built("component_subsystem_takes_the_delivered_values_system");
    let tmp = TempDir::new("component_subsystem_takes_the_delivered_values");
    let subsystem_dir = run.exports_dir().join("subsystem").join("default");
    let narrowed = load_yaml(
        &subsystem_dir
            .join("parameter_set")
            .join("Logging_logging_default.parameter_set.yaml"),
    );
    assert!(!narrowed.has("observations"));
    let delivered: BTreeMap<String, Value> = narrowed
        .at("parameters")
        .list()
        .iter()
        .map(|entry| (entry.at("node").text().to_string(), entry.at("param_values").clone()))
        .collect();
    let expected: BTreeMap<String, Value> = [
        (
            "/logging/recorder",
            r#"[
                {"name": "record.topics", "type": "string_array", "value": ["/perception/tracks"]},
                {"name": "record.types", "type": "string_array", "value": ["std_msgs/msg/String"]}
            ]"#,
        ),
        (
            "/logging/monitor",
            r#"[
                {"name": "topic", "type": "string", "value": "/planner/trajectory"},
                {"name": "topic_type", "type": "string", "value": "std_msgs/msg/String"},
                {"name": "diag_name", "type": "string", "value": "topic_rate/planner/trajectory"}
            ]"#,
        ),
    ]
    .into_iter()
    .map(|(node, values)| (node.to_string(), literal(values)))
    .collect();
    assert_eq!(delivered, expected);

    let workspace = &run.workspace;
    copy_subsystem(&run, "logging", &workspace.join("observation_pkg"));
    let alone_options = RunOptions {
        out_root: Some(tmp.root().join("out")),
        ..options(workspace, false)
    };
    let target = "observation_pkg/design/logging.subsystem.yaml";
    let alone = run_pipeline_with(workspace, target, tmp.root(), &alone_options).expect("pipeline run");
    let structure = run.structure("default");
    let expected = nodes(structure.at("data"));
    let alone_structure = alone.structure("default");
    let alone_nodes = nodes(alone_structure.at("data"));
    assert!(!alone_nodes.is_empty());
    for (path, node) in &alone_nodes {
        assert_eq!(values(node), values(&expected[path]), "{path}");
    }
}

#[test]
fn test_observer_without_selection_observes_nothing() {
    let tmp = TempDir::new("observer_without_selection_observes_nothing");
    let workspace = stage_case("observation", tmp.root());
    let path = workspace.join("observation_pkg").join("Logging.parameter_set.yaml");
    replace_in_file(&path, "  - node: /logging/recorder", "  - node: /none");
    let run = run(&workspace, tmp.root());
    let recorder = observation(&run, "default", "/logging/recorder");
    assert!(recorder.at("topics").list().is_empty() && !recorder.has("parameter_set"));
    assert!(recorder
        .at("warnings")
        .nth(0)
        .text()
        .contains("Observer node '/logging/recorder' has no selection"));
}

#[test]
fn test_selection_faults() {
    let cases = [
        (
            "      topic: /planner/trajectory",
            "      topic: /p*/*",
            "E_OBSERVATION_SINGLE",
        ),
        (
            "      topic: /planner/trajectory",
            "      topic: /nothing",
            "E_OBSERVATION_EMPTY",
        ),
        ("  - node: /logging/monitor", "  - node: /planner", "E_OBSERVER_NODE"),
        (
            "      topic: /planner/trajectory",
            "      topics: /planner/trajectory",
            "topics",
        ),
    ];
    for (old, new, code) in cases {
        let tmp = TempDir::new("selection_faults");
        let workspace = stage_case("observation", tmp.root());
        let path = workspace.join("observation_pkg").join("Logging.parameter_set.yaml");
        replace_in_file(&path, old, new);
        if new.ends_with("/planner") {
            // The planner is no component of the logging set's scope: the system set names it.
            let system = workspace.join("observation_pkg").join("Observation.system.yaml");
            replace_in_file(&system, "    parameter_set: Logging.parameter_set\n", "");
            replace_in_file(
                &system,
                "description: Lidar",
                "parameter_sets:\n  - Logging.parameter_set\n\ndescription: Lidar",
            );
            replace_in_file(
                &system,
                "replay:\n  override:\n    parameter_sets:\n      - Replay.parameter_set",
                "replay: {}",
            );
            replace_in_file(
                &system,
                "fixed:\n  override:\n    parameter_sets:\n      - FixedTopics.parameter_set",
                "fixed: {}",
            );
        }
        let message = failure(&workspace, tmp.root()).error.to_string();
        assert!(search(code, &message), "{code}: {message}");
    }
}

#[test]
fn test_optional_selection_matching_nothing_warns() {
    let tmp = TempDir::new("optional_selection_matching_nothing_warns");
    let workspace = stage_case("observation", tmp.root());
    let path = workspace.join("observation_pkg").join("Logging.parameter_set.yaml");
    replace_in_file(
        &path,
        "            message_type: sensor_msgs/msg/Image\n",
        "            message_type: sensor_msgs/msg/Image\n        - topic: /nothing/**\n    expect: optional\n",
    );
    let run = run(&workspace, tmp.root());
    let recorder = observation(&run, "default", "/logging/recorder");
    assert!(recorder.at("topics").list().is_empty());
    let warnings = recorder.at("warnings");
    assert!(warnings.nth(0).text().contains("'topic: /nothing/**' matches no topic"));
    assert!(warnings.nth(1).text().contains("E_OBSERVATION_EMPTY"));
}

#[test]
fn test_selection_faults_of_an_observer_turned_off_are_warnings() {
    let tmp = TempDir::new("selection_faults_of_an_observer_turned_off_are_warnings");
    let workspace = stage_case("observation", tmp.root());
    let package = workspace.join("observation_pkg");
    replace_in_file(
        &package.join("Logging.parameter_set.yaml"),
        "      topic: /planner/trajectory",
        "      topic: /nothing",
    );
    replace_in_file(
        &package.join("Logging.module.yaml"),
        "    entity: TopicMonitor.node\n",
        "    entity: TopicMonitor.node\n    debug: true\n",
    );
    replace_in_file(
        &package.join("Observation.system.yaml"),
        "modes:\n",
        "debug_level: off\n\nmodes:\n",
    );
    let run = run(&workspace, tmp.root());
    let monitor = observation(&run, "default", "/logging/monitor");
    assert!(monitor.at("topics").list().is_empty());
    assert!(monitor.at("warnings").nth(0).text().contains("E_OBSERVATION_EMPTY"));
    let structure = run.structure("default");
    let parameters = parameters(&nodes(structure.at("data"))["/logging/monitor"]);
    assert_eq!(parameters["topic"].text(), "");
}

#[test]
fn test_debug_observer_sees_no_other_domain_below_debug_level_full() {
    let tmp = TempDir::new("debug_observer_sees_no_other_domain_below_debug_level_full");
    let workspace = stage_case("observation", tmp.root());
    let system = workspace.join("observation_pkg").join("Observation.system.yaml");
    replace_in_file(
        &system,
        "    compute_unit: sub_ecu\n    parameter_set:",
        "    compute_unit: sub_ecu\n    debug: true\n    parameter_set:",
    );
    replace_in_file(&system, "modes:\n", "debug_level: local\n\nmodes:\n");
    let message = failure(&workspace, tmp.root()).error.to_string();
    assert!(
        search("E_OBSERVATION_EMPTY.*at debug level 'full' only", &message),
        "{message}"
    );
}

#[test]
fn test_debug_level_off_hides_switched_debug_outputs_from_a_selection() {
    let tmp = TempDir::new("debug_level_off_hides_switched_debug_outputs_from_a_selection");
    let workspace = stage_case("observation", tmp.root());
    let package = workspace.join("observation_pkg");
    replace_in_file(
        &package.join("Logging.parameter_set.yaml"),
        "            message_type: sensor_msgs/msg/Image",
        "            topic: /none",
    );
    replace_in_file(
        &package.join("Detector.node.yaml"),
        "param_values: []",
        "param_values:\n  - name: publish_image\n    type: bool\n    default: ${debug image}",
    );
    replace_in_file(
        &package.join("Observation.system.yaml"),
        "modes:\n",
        "debug_level: off\n\nmodes:\n",
    );
    let recorder = observation(&run(&workspace, tmp.root()), "default", "/logging/recorder");
    assert_eq!(topics(&recorder), ["/perception/tracks"]);

    replace_in_file(
        &package.join("Logging.parameter_set.yaml"),
        "      all:\n        - outputs_of:\n            namespace: /perception\n        - not:\n            topic: /none\n",
        "      message_type: sensor_msgs/msg/Image\n",
    );
    let run = run(&workspace, tmp.root());
    let recorder = observation(&run, "default", "/logging/recorder");
    // A multiple observer whose topics the debug level hides runs with none.
    assert!(recorder.at("topics").list().is_empty());
    assert!(recorder
        .at("warnings")
        .list()
        .iter()
        .any(|warning| warning.text().contains("parameters turn off the debug outputs")));
    let structure = run.structure("default");
    let recorder_node = &nodes(structure.at("data"))["/logging/recorder"];
    assert_eq!(parameters(recorder_node)["record.topics"], literal("[]"));
}

#[test]
fn test_observer_inside_a_component_subsystem_keeps_its_debug_reads() {
    let tmp = TempDir::new("observer_inside_a_component_subsystem_keeps_its_debug_reads");
    let workspace = stage_case("observation", tmp.root());
    let package = workspace.join("observation_pkg");
    replace_in_file(
        &package.join("Perception.module.yaml"),
        "    entity: Tracker.node\n",
        "    entity: Tracker.node\n  - name: recorder\n    entity: Recorder.node\n",
    );
    replace_in_file(
        &package.join("Detector.node.yaml"),
        "param_values: []",
        "param_values:\n  - name: publish_image\n    type: bool\n    default: ${debug image}",
    );
    replace_in_file(
        &package.join("Observation.system.yaml"),
        "modes:\n",
        "debug_level: full\n\nmodes:\n",
    );
    replace_in_file(
        &package.join("Observation.system.yaml"),
        "    entity: Perception.module\n    compute_unit: main_ecu\n",
        "    entity: Perception.module\n    compute_unit: main_ecu\n    parameter_set: PerceptionRecorder.parameter_set\n",
    );
    write_text(
        &package.join("PerceptionRecorder.parameter_set.yaml"),
        concat!(
            "autoware_system_design_format: 0.5.0\n\nname: PerceptionRecorder.parameter_set\n\nparameters: []\n\n",
            "observations:\n  - node: /perception/recorder\n    select:\n      message_type: sensor_msgs/msg/Image\n",
        ),
    );
    let run = run(&workspace, &tmp.root().join("system"));
    let structure = run.structure("default");
    let detector = values(&nodes(structure.at("data"))["/perception/detector"]);
    assert!(is_true(&detector["publish_image"]));

    assert!(!package.join("design").exists());
    copy_subsystem(&run, "perception", &package);
    let alone_dir = tmp.root().join("alone");
    std::fs::create_dir(&alone_dir).expect("directory of the subsystem build");
    let alone_options = RunOptions {
        out_root: Some(alone_dir.join("out")),
        ..options(&workspace, false)
    };
    let target = "observation_pkg/design/perception.subsystem.yaml";
    let alone = run_pipeline_with(&workspace, target, &alone_dir, &alone_options).expect("pipeline run");
    let alone_structure = alone.structure("default");
    let nodes = nodes(alone_structure.at("data"));
    // The recorder subscribes the topics its delivered value names, so the debug image stays read.
    assert!(is_true(&values(&nodes["/perception/detector"])["publish_image"]));
    let observed = observed(&nodes["/perception/recorder"]);
    assert!(observed.len() == 1 && is_true(&observed[0]), "{observed:?}");
}

#[test]
fn test_value_in_the_set_of_the_selection_overrides_its_delivery_parameter() {
    let tmp = TempDir::new("value_in_the_set_of_the_selection_overrides_its_delivery_parameter");
    let workspace = stage_case("observation", tmp.root());
    replace_in_file(
        &workspace.join("observation_pkg").join("Logging.parameter_set.yaml"),
        "parameters: []\n",
        "parameters:\n  - node: /logging/monitor\n    param_values:\n      - name: diag_name\n        value: trajectory\n",
    );
    let run = run(&workspace, tmp.root());
    let monitor = observation(&run, "default", "/logging/monitor");
    assert!(!monitor.has("dropped"));
    assert_eq!(
        *monitor.at("parameters"),
        literal(
            r#"[
                {"name": "topic", "value": "/planner/trajectory"},
                {"name": "topic_type", "value": "std_msgs/msg/String"},
                {"name": "diag_name", "value": "trajectory", "overridden": true}
            ]"#
        )
    );
    let structure = run.structure("default");
    let node = &nodes(structure.at("data"))["/logging/monitor"];
    assert_eq!(node.at("in_ports").list().len(), 1);
    assert_eq!(values(node)["diag_name"].text(), "trajectory");
}

#[test]
fn test_value_of_the_topics_in_the_set_of_the_selection_drops_it() {
    let tmp = TempDir::new("value_of_the_topics_in_the_set_of_the_selection_drops_it");
    let workspace = stage_case("observation", tmp.root());
    replace_in_file(
        &workspace.join("observation_pkg").join("Logging.parameter_set.yaml"),
        "parameters: []\n",
        concat!(
            "parameters:\n  - node: /logging/recorder\n    param_values:\n",
            "      - name: record.topics\n        type: string_array\n        value: [/a]\n",
        ),
    );
    let run = run(&workspace, tmp.root());
    let recorder = observation(&run, "default", "/logging/recorder");
    assert!(is_true(recorder.at("dropped")));
    let structure = run.structure("default");
    assert!(nodes(structure.at("data"))["/logging/recorder"]
        .at("in_ports")
        .list()
        .is_empty());
}

/// The node of each publisher of an observed topic.
fn publisher_nodes(topic: &Value) -> Vec<String> {
    let node = |publisher: &str| match publisher.rsplit_once("/output/") {
        Some((node, _)) => node.to_string(),
        None => publisher.to_string(),
    };
    let publishers = topic.at("publishers").list().iter();
    publishers.map(|publisher| node(publisher.text())).collect()
}

#[test]
fn test_outputs_of_an_observer_are_published_and_never_observed_by_itself() {
    let tmp = TempDir::new("outputs_of_an_observer_are_published_and_never_observed_by_itself");
    let workspace = stage_case("observation", tmp.root());
    let package = workspace.join("observation_pkg");
    let diagnostics = "  - name: diagnostics\n    message_type: std_msgs/msg/String\n    global: /diagnostics\n";
    let publishers = format!("publishers:\n{diagnostics}");
    replace_in_file(&package.join("TopicMonitor.node.yaml"), "publishers:\n", &publishers);
    replace_in_file(&package.join("Planner.node.yaml"), "publishers:\n", &publishers);
    replace_in_file(
        &package.join("Logging.parameter_set.yaml"),
        concat!(
            "      all:\n        - outputs_of:\n            namespace: /perception\n",
            "        - not:\n            message_type: sensor_msgs/msg/Image\n",
        ),
        "      topic: /diagnostics\n",
    );
    replace_in_file(
        &package.join("Logging.parameter_set.yaml"),
        "      topic: /planner/trajectory\n",
        "      topic: /diagnostics\n",
    );
    let run = run(&workspace, tmp.root());
    let recorded = observation(&run, "default", "/logging/recorder");
    let recorded = recorded.at("topics").list();
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0].at("topic").text(), "/diagnostics");
    let mut recorded_nodes = publisher_nodes(&recorded[0]);
    recorded_nodes.sort();
    assert_eq!(recorded_nodes, ["/logging/monitor", "/planner"]);
    let monitored = observation(&run, "default", "/logging/monitor");
    let monitored = monitored.at("topics").list();
    assert_eq!(monitored.len(), 1, "{monitored:?}");
    assert_eq!(publisher_nodes(&monitored[0]), ["/planner"]);
}

#[test]
fn test_selection_across_domains_without_a_bridge_is_rejected() {
    let tmp = TempDir::new("selection_across_domains_without_a_bridge_is_rejected");
    let workspace = stage_case("observation", tmp.root());
    let system = workspace.join("observation_pkg").join("Observation.system.yaml");
    replace_in_file(
        &system,
        concat!(
            "domain_bridges:\n  - name: sub_bridge\n    type: ros2_domain_bridge\n    compute_unit: main_ecu\n",
            "    domains: [main, sub]\n",
        ),
        "",
    );
    let message = failure(&workspace, tmp.root()).error.to_string();
    assert!(search("E_OBSERVATION_DOMAIN", &message), "{message}");
}
