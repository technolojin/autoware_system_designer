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

//! Debug ports, debug nodes and the debug level of a system or mode.
//!
//! The checks of the linter on debug substitutions, debug nodes and debug levels are tested with the linter
//! (`awsd-cli`), the `debug_read` of a subsystem file with its reader (`awsd-model`).

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use awsd_base::{vmap, Value};
use common::design::{load_yaml, read_text, replace_in_file, write_text, ValueExt};
use common::pipeline_harness::stage_case;
use common::pipeline_harness::{files_below, read_json, run_pipeline_with, PipelineFailure, PipelineRun, RunOptions};
use common::TempDir;

const SYSTEM: &str = "debug_pkg/Debug.system.yaml";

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
    let workspace = stage_case("debug", tmp.root());
    let run = run_pipeline_with(&workspace, SYSTEM, tmp.root(), &options(&workspace, true)).expect("pipeline run");
    (tmp, run)
}

/// Nodes and modules of a structure by path.
fn entities(data: &Value) -> BTreeMap<String, Value> {
    fn walk(data: &Value, found: &mut BTreeMap<String, Value>) {
        if matches!(data.get_str("entity_type"), Some("node" | "module")) {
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

fn all_ports(entity: &Value) -> impl Iterator<Item = &Value> {
    entity.at("in_ports").list().iter().chain(entity.at("out_ports").list())
}

/// The debug flag of each port of an entity, false where it is not set.
fn ports(entity: &Value) -> BTreeMap<String, bool> {
    all_ports(entity)
        .map(|port| {
            let debug = port
                .get("debug")
                .map_or(false, |debug| debug.as_bool().expect("debug flag"));
            (port.at("name").text().to_string(), debug)
        })
        .collect()
}

fn flags(expected: &[(&str, bool)]) -> BTreeMap<String, bool> {
    expected
        .iter()
        .map(|(name, debug)| (name.to_string(), *debug))
        .collect()
}

/// Port paths of the two ends of each link.
fn link_paths(structure: &Value) -> Vec<((String, String), Value)> {
    let found = entities(structure.at("data"));
    let paths: BTreeMap<&str, &str> = found
        .values()
        .flat_map(all_ports)
        .map(|port| (port.at("unique_id").text(), port.at("port_path").text()))
        .collect();
    let path = |link: &Value, end: &str| paths[link.at(end).text()].to_string();
    structure
        .at("data")
        .at("links")
        .list()
        .iter()
        .map(|link| ((path(link, "from_port_id"), path(link, "to_port_id")), link.clone()))
        .collect()
}

fn link<'a>(links: &'a [((String, String), Value)], from: &str, to: &str) -> &'a Value {
    // A later link of the same ends replaces an earlier one, as in a mapping by the ends.
    let found = links.iter().rev().find(|((a, b), _)| a == from && b == to);
    &found.unwrap_or_else(|| panic!("no link {from} -> {to}")).1
}

fn has_link(links: &[((String, String), Value)], from: &str, to: &str) -> bool {
    links.iter().any(|((a, b), _)| a == from && b == to)
}

/// The single bridge record of a mode.
fn bridge_record(run: &PipelineRun, mode: &str) -> Value {
    let structure = run.structure(mode);
    let records = structure.at("metadata").at("domain_bridges").list();
    assert_eq!(records.len(), 1, "{records:?}");
    records[0].clone()
}

fn bridge_topics(run: &PipelineRun, mode: &str) -> Vec<String> {
    let mut topics: Vec<String> = bridge_record(run, mode)
        .at("topics")
        .list()
        .iter()
        .map(|topic| topic.at("topic").text().to_string())
        .collect();
    topics.sort();
    topics
}

/// The single parameter of a name of a node.
fn parameter_record(run: &PipelineRun, mode: &str, node: &str, name: &str) -> Value {
    let found = entities(run.structure(mode).at("data"));
    let parameters: Vec<&Value> = found[node]
        .at("parameters")
        .list()
        .iter()
        .filter(|parameter| parameter.at("name").text() == name)
        .collect();
    assert_eq!(parameters.len(), 1, "{parameters:?}");
    parameters[0].clone()
}

/// Value and parameter type of a parameter of a node.
fn parameter(run: &PipelineRun, mode: &str, node: &str, name: &str) -> (Value, String) {
    let parameter = parameter_record(run, mode, node, name);
    (
        parameter.at("value").clone(),
        parameter.at("parameter_type").text().to_string(),
    )
}

fn is_true(value: &Value) -> bool {
    matches!(value, Value::Bool(true))
}

fn truthy(entity: &Value, key: &str) -> bool {
    entity.get(key).is_some_and(Value::truthy)
}

fn switch() -> Value {
    vmap! {"off" => false, "local" => false, "full" => true}
}

/// The debug read of each publisher of the planner subsystem of a mode, null where none is stated.
fn debug_reads(run: &PipelineRun, mode: &str) -> BTreeMap<String, Value> {
    let path = run
        .exports_dir()
        .join("subsystem")
        .join(mode)
        .join("planner.subsystem.yaml");
    load_yaml(&path)
        .at("publishers")
        .list()
        .iter()
        .map(|publisher| {
            let read = publisher.get("debug_read").cloned().unwrap_or(Value::Null);
            (publisher.at("name").text().to_string(), read)
        })
        .collect()
}

fn reads(expected: &[(&str, Option<&str>)]) -> BTreeMap<String, Value> {
    expected
        .iter()
        .map(|(name, read)| (name.to_string(), Value::from(*read)))
        .collect()
}

#[test]
fn test_debug_flags_are_exported() {
    let (_tmp, run) = built("debug_flags_are_exported");
    let structure = run.structure("default");
    let entities = entities(structure.at("data"));

    assert_eq!(structure.at("metadata").at("debug_level").text(), "full");
    // A port declared debug, and every port of a debug node.
    assert_eq!(
        ports(&entities["/planner"]),
        flags(&[("trajectory", false), ("markers", true)])
    );
    assert!(is_true(entities["/viz"].at("debug")));
    let viz_flags: BTreeSet<bool> = ports(&entities["/viz"]).into_values().collect();
    assert_eq!(viz_flags, BTreeSet::from([true]));
    assert!(!entities["/planner"].has("debug") && !entities["/follower"].has("debug"));
    // A module instance marked debug makes its node a debug node; the module ports follow their node ports.
    assert!(is_true(entities["/tools/evaluator"].at("debug")));
    assert!(!entities["/tools"].has("debug"));
    assert_eq!(
        ports(&entities["/tools"]),
        flags(&[("trajectory", true), ("score", true)])
    );

    let links = link_paths(&structure);
    assert!(!link(&links, "/planner/output/trajectory", "/follower/input/trajectory").has("debug"));
    assert!(is_true(
        link(&links, "/planner/output/trajectory", "/viz/input/trajectory").at("debug")
    ));
    assert!(is_true(
        link(&links, "/planner/output/markers", "/viz/input/markers").at("debug")
    ));
}

#[test]
fn test_debug_level_full_bridges_debug_connections() {
    let (_tmp, run) = built("debug_level_full_bridges_debug_connections");
    assert_eq!(
        bridge_topics(&run, "default"),
        ["/planner/markers", "/planner/trajectory"]
    );
    let structure = run.structure("default");
    assert!(entities(structure.at("data"))
        .values()
        .filter(|entity| entity.at("entity_type").text() == "node")
        .all(|entity| truthy(entity, "launcher")));
}

#[test]
fn test_debug_level_local_keeps_debug_connections_off_the_bridge() {
    let (_tmp, run) = built("debug_level_local_keeps_debug_connections_off_the_bridge");
    assert_eq!(
        run.structure("local_debug").at("metadata").at("debug_level").text(),
        "local"
    );
    // The trajectory crosses for the follower; the markers reach debug inputs only.
    assert_eq!(bridge_topics(&run, "local_debug"), ["/planner/trajectory"]);
    let config = load_yaml(
        &run.exports_dir()
            .join("domain_bridge")
            .join("local_debug")
            .join("sub_bridge.yaml"),
    );
    assert_eq!(config.at("topics").keys(), ["/planner/trajectory"]);
    // Debug nodes run.
    assert!(truthy(
        &entities(run.structure("local_debug").at("data"))["/viz"],
        "launcher"
    ));
}

#[test]
fn test_debug_level_off_launches_no_debug_node() {
    let (_tmp, run) = built("debug_level_off_launches_no_debug_node");
    let structure = run.structure("no_debug");
    let entities_off = entities(structure.at("data"));

    assert_eq!(structure.at("metadata").at("debug_level").text(), "off");
    assert_eq!(bridge_topics(&run, "no_debug"), ["/planner/trajectory"]);
    // Debug nodes stay in the graph with their ports and get no launcher.
    assert!(!entities_off["/viz"].has("launcher") && !entities_off["/tools/evaluator"].has("launcher"));
    assert_eq!(
        ports(&entities_off["/viz"]),
        flags(&[("trajectory", true), ("markers", true), ("image", true)])
    );
    assert!(truthy(&entities_off["/planner"], "launcher") && truthy(&entities_off["/follower"], "launcher"));
    // No connection links a debug node that is not launched, through a module port neither.
    let links = link_paths(&structure);
    assert!(has_link(
        &links,
        "/planner/output/trajectory",
        "/follower/input/trajectory"
    ));
    let into_debug: Vec<&(String, String)> = links
        .iter()
        .map(|(pair, _)| pair)
        .filter(|(_, to)| to.starts_with("/viz/") || to.starts_with("/tools/"))
        .collect();
    assert!(into_debug.is_empty(), "{into_debug:?}");

    let launcher_dir = run.launcher_dir("no_debug");
    let mut launch_files: Vec<String> = files_below(&launcher_dir)
        .iter()
        .filter(|path| path.extension().is_some_and(|extension| extension == "xml"))
        .map(|path| {
            let relative = path.strip_prefix(&launcher_dir).expect("below the launcher directory");
            relative.to_str().expect("path").to_string()
        })
        .collect();
    launch_files.sort();
    assert_eq!(
        launch_files,
        [
            "main_ecu/main_ecu.launch.xml",
            "main_ecu/planner/planner.launch.xml",
            "main_ecu/sub_bridge/sub_bridge.launch.xml",
            "sub_ecu/follower/follower.launch.xml",
            "sub_ecu/sub_ecu.launch.xml",
        ]
    );
    // The node group of debug nodes only gets no container.
    assert!(!entities_off.contains_key("/tools/tools_container"));
    assert!(entities(run.structure("default").at("data")).contains_key("/tools/tools_container"));
}

#[test]
fn test_debug_substitution_follows_the_debug_level() {
    let (_tmp, run) = built("debug_substitution_follows_the_debug_level");
    // full: the debug output is read across the bridge.
    assert_eq!(
        parameter(&run, "default", "/planner", "publish_markers"),
        (Value::Bool(true), "default".to_string())
    );
    let launch = read_text(
        &run.launcher_dir("default")
            .join("main_ecu")
            .join("planner")
            .join("planner.launch.xml"),
    );
    assert!(launch.contains(r#"<param name="publish_markers" value="true"/>"#));
    // local: the only reader runs in another domain.
    assert_eq!(
        parameter(&run, "local_debug", "/planner", "publish_markers"),
        (Value::Bool(false), "default".to_string())
    );
    // off: switched off.
    assert_eq!(
        parameter(&run, "no_debug", "/planner", "publish_markers"),
        (Value::Bool(false), "default".to_string())
    );
}

#[test]
fn test_launch_data_of_the_lower_debug_levels_is_exported() {
    let (_tmp, run) = built("launch_data_of_the_lower_debug_levels_is_exported");
    let parameter = parameter_record(&run, "default", "/planner", "publish_markers");
    assert_eq!(*parameter.at("debug_switch"), switch());
    let record = bridge_record(&run, "default");
    let carried: BTreeMap<String, Value> = record
        .at("topics")
        .list()
        .iter()
        .map(|topic| {
            let debug = topic.get("debug").cloned().unwrap_or(Value::Bool(false));
            (topic.at("topic").text().to_string(), debug)
        })
        .collect();
    let expected: BTreeMap<String, Value> = [("/planner/markers", true), ("/planner/trajectory", false)]
        .into_iter()
        .map(|(topic, debug)| (topic.to_string(), Value::Bool(debug)))
        .collect();
    assert_eq!(carried, expected);
    let manifest = read_json(&run.exports_dir().join("deployment.json"));
    assert_eq!(
        *manifest.at("debug_levels"),
        vmap! {"default" => "full", "local_debug" => "local", "no_debug" => "off"}
    );
}

#[test]
fn test_debug_substitution_of_all_debug_outputs() {
    let tmp = TempDir::new("debug_substitution_of_all_debug_outputs");
    let workspace = stage_case("debug", tmp.root());
    replace_in_file(
        &workspace.join("debug_pkg").join("Planner.node.yaml"),
        "${debug markers}",
        "${debug}",
    );
    let run = run(&workspace, tmp.root());
    assert_eq!(
        parameter(&run, "default", "/planner", "publish_markers"),
        (Value::Bool(true), "default".to_string())
    );
}

#[test]
fn test_debug_substitution_yields_to_a_parameter_set() {
    let tmp = TempDir::new("debug_substitution_yields_to_a_parameter_set");
    let workspace = stage_case("debug", tmp.root());
    write_text(
        &workspace.join("debug_pkg").join("Markers.parameter_set.yaml"),
        concat!(
            "autoware_system_design_format: 0.5.0\n\nname: Markers.parameter_set\n\nparameters:\n",
            "  - node: /planner\n    param_files: []\n    param_values:\n",
            "      - name: publish_markers\n        type: bool\n        value: true\n",
        ),
    );
    replace_in_file(
        &workspace.join("debug_pkg").join("Debug.system.yaml"),
        "    entity: Planner.node\n",
        "    entity: Planner.node\n    parameter_set: Markers.parameter_set\n",
    );
    let run = run(&workspace, tmp.root());
    assert_eq!(
        parameter(&run, "no_debug", "/planner", "publish_markers"),
        (Value::Bool(true), "override".to_string())
    );
}

#[test]
fn test_debug_substitution_of_a_variant_is_checked_at_build() {
    let tmp = TempDir::new("debug_substitution_of_a_variant_is_checked_at_build");
    let workspace = stage_case("debug", tmp.root());
    write_text(
        &workspace.join("debug_pkg").join("PlannerQuiet.node.yaml"),
        concat!(
            "autoware_system_design_format: 0.5.0\n\nname: PlannerQuiet.node\n\nbase: Planner.node\n\n",
            "override:\n  param_values:\n    - name: publish_markers\n      type: bool\n",
            "      default: ${debug trajectory}\n",
        ),
    );
    replace_in_file(
        &workspace.join("debug_pkg").join("Debug.system.yaml"),
        "    entity: Planner.node\n",
        "    entity: PlannerQuiet.node\n",
    );
    let failure = failure(&workspace, tmp.root());
    assert!(failure.error.to_string().contains("[E_DEBUG_SUBSTITUTION]"));
}

#[test]
fn test_component_subsystem_carries_the_debug_level() {
    let (_tmp, run) = built("component_subsystem_carries_the_debug_level");
    let subsystem_dir = run.exports_dir().join("subsystem");
    let subsystem = load_yaml(&subsystem_dir.join("local_debug").join("viz.subsystem.yaml"));
    assert_eq!(subsystem.at("debug_level").text(), "local");
    let default = load_yaml(&subsystem_dir.join("default").join("viz.subsystem.yaml"));
    assert!(!default.has("debug_level"));
    // A component with nothing to launch is no subsystem.
    assert!(!subsystem_dir.join("no_debug").join("viz.subsystem.yaml").exists());
}

#[test]
fn test_debug_component_runs_at_its_debug_level() {
    let tmp = TempDir::new("debug_component_runs_at_its_debug_level");
    let workspace = stage_case("debug", tmp.root());
    replace_in_file(
        &workspace.join(SYSTEM),
        "    entity: Follower.node\n    compute_unit: sub_ecu\n",
        "    entity: Follower.node\n    compute_unit: sub_ecu\n    debug: true\n",
    );
    let run = run(&workspace, tmp.root());

    assert!(is_true(
        entities(run.structure("default").at("data"))["/follower"].at("debug")
    ));
    assert!(!entities(run.structure("no_debug").at("data"))["/follower"].has("launcher"));
    // With the follower a debug node, no bridge carries the trajectory below debug level full.
    assert!(bridge_topics(&run, "local_debug").is_empty());
    let subsystem = load_yaml(
        &run.exports_dir()
            .join("subsystem")
            .join("default")
            .join("follower.subsystem.yaml"),
    );
    assert!(is_true(subsystem.at("instance").at("debug")));
}

/// The build of a component subsystem of the fixture, copied into the design directory of its package.
fn build_alone(run: &PipelineRun, mode: &str, name: &str, tmp: &TempDir) -> PipelineRun {
    let workspace = stage_case("debug", tmp.root());
    let design_dir = workspace.join("debug_pkg").join("design");
    std::fs::create_dir(&design_dir).expect("design directory");
    let file_name = format!("{name}.subsystem.yaml");
    std::fs::copy(
        run.exports_dir().join("subsystem").join(mode).join(&file_name),
        design_dir.join(&file_name),
    )
    .expect("copy of the subsystem file");
    write_text(
        &workspace.join("debug_pkg").join("package.xml"),
        "<package><name>debug_pkg</name></package>",
    );
    let alone = tmp.root().join("alone");
    let options = RunOptions {
        out_root: Some(alone.join("out")),
        ..options(&workspace, false)
    };
    let target = format!("debug_pkg/design/{file_name}");
    run_pipeline_with(&workspace, &target, &alone, &options).expect("pipeline run")
}

#[test]
fn test_subsystem_file_builds_at_its_debug_level() {
    let (_built, run) = built("subsystem_file_builds_at_its_debug_level_system");
    let tmp = TempDir::new("subsystem_file_builds_at_its_debug_level");
    let alone = build_alone(&run, "local_debug", "viz", &tmp);

    let structure = alone.structure("default");
    assert_eq!(structure.at("metadata").at("debug_level").text(), "local");
    assert!(truthy(&entities(structure.at("data"))["/viz"], "launcher"));
}

#[test]
fn test_component_subsystem_marks_how_the_system_reads_its_debug_outputs() {
    let (_tmp, run) = built("component_subsystem_marks_how_the_system_reads_its_debug_outputs");
    // The visualizer reads the markers from the other domain; the trajectory is no debug output.
    assert_eq!(
        debug_reads(&run, "default"),
        reads(&[("trajectory", None), ("markers", Some("full"))])
    );
    // At off the visualizer takes no link.
    assert_eq!(
        debug_reads(&run, "no_debug"),
        reads(&[("trajectory", None), ("markers", None)])
    );
}

#[test]
fn test_design_only_debug_node_is_linked_and_read() {
    let tmp = TempDir::new("design_only_debug_node_is_linked_and_read");
    let workspace = stage_case("debug", tmp.root());
    replace_in_file(
        &workspace.join("debug_pkg").join("Visualizer.node.yaml"),
        "  plugin: debug::Visualizer\n  executable: visualizer_node\n",
        "  launch_state: design_only\n",
    );
    let run = run(&workspace, tmp.root());

    // A design-only debug node runs outside the design; its links and reads follow the debug level.
    let structure = run.structure("default");
    let links = link_paths(&structure);
    assert!(has_link(&links, "/planner/output/markers", "/viz/input/markers"));
    assert_eq!(
        parameter(&run, "default", "/planner", "publish_markers"),
        (Value::Bool(true), "default".to_string())
    );
    assert_eq!(
        debug_reads(&run, "default"),
        reads(&[("trajectory", None), ("markers", Some("full"))])
    );
}

#[test]
fn test_untyped_debug_substitution_switches_bools() {
    let tmp = TempDir::new("untyped_debug_substitution_switches_bools");
    let workspace = stage_case("debug", tmp.root());
    replace_in_file(
        &workspace.join("debug_pkg").join("Planner.node.yaml"),
        "    type: bool\n",
        "",
    );
    let run = run(&workspace, tmp.root());

    let parameter = parameter_record(&run, "default", "/planner", "publish_markers");
    assert!(is_true(parameter.at("value")));
    assert_eq!(*parameter.at("debug_switch"), switch());
}

#[test]
fn test_debug_level_local_carries_no_rename_of_a_debug_connection() {
    let tmp = TempDir::new("debug_level_local_carries_no_rename_of_a_debug_connection");
    let workspace = stage_case("debug", tmp.root());
    // Across the domains only the visualizer reads the trajectory, under a declared rename.
    replace_in_file(
        &workspace.join(SYSTEM),
        "  - - planner.publisher.trajectory\n    - follower.subscriber.trajectory\n",
        "",
    );
    replace_in_file(
        &workspace.join(SYSTEM),
        "    domains: [main, sub]\n",
        "    domains: [main, sub]\n    renames:\n      - {from: main, name: /planner/trajectory, as: /sub/trajectory}\n",
    );
    let run = run(&workspace, tmp.root());

    assert!(!bridge_topics(&run, "local_debug").contains(&"/planner/trajectory".to_string()));
    let record = bridge_record(&run, "default");
    let trajectory: Vec<&Value> = record
        .at("topics")
        .list()
        .iter()
        .filter(|topic| topic.at("topic").text() == "/planner/trajectory")
        .collect();
    assert_eq!(trajectory.len(), 1, "{trajectory:?}");
    assert!(is_true(trajectory[0].at("debug")));
}

#[test]
fn test_subsystem_build_switches_debug_outputs_as_the_system_does() {
    let (_built, run) = built("subsystem_build_switches_debug_outputs_as_the_system_does_system");
    let tmp = TempDir::new("subsystem_build_switches_debug_outputs_as_the_system_does");
    let alone = build_alone(&run, "default", "planner", &tmp);

    let parameter = parameter_record(&alone, "default", "/planner", "publish_markers");
    assert!(is_true(parameter.at("value")));
    assert_eq!(*parameter.at("debug_switch"), switch());
}

#[test]
fn test_debug_output_into_a_functional_input_is_rejected() {
    let tmp = TempDir::new("debug_output_into_a_functional_input_is_rejected");
    let workspace = stage_case("debug", tmp.root());
    replace_in_file(
        &workspace.join("debug_pkg").join("Visualizer.node.yaml"),
        "debug: true\n",
        "",
    );

    let message = failure(&workspace, tmp.root()).error.to_string();
    assert!(message.contains("[E_DEBUG_LINK]"), "{message}");
    assert!(
        message.contains("/planner/output/markers") && message.contains("/viz/input/markers"),
        "{message}"
    );
}

#[test]
fn test_debug_instance_with_a_global_output_is_rejected() {
    let tmp = TempDir::new("debug_instance_with_a_global_output_is_rejected");
    let workspace = stage_case("debug", tmp.root());
    replace_in_file(
        &workspace.join("debug_pkg").join("Evaluator.node.yaml"),
        "    message_type: std_msgs/msg/String\n\nparam_files",
        "    message_type: std_msgs/msg/String\n    global: /score\n\nparam_files",
    );

    let message = failure(&workspace, tmp.root()).error.to_string();
    assert!(
        message.contains("[E_DEBUG_GLOBAL_OUTPUT]") && message.contains("'/tools/evaluator'"),
        "{message}"
    );
}

#[test]
fn test_unknown_debug_level_fails_the_build() {
    let tmp = TempDir::new("unknown_debug_level_fails_the_build");
    let workspace = stage_case("debug", tmp.root());
    replace_in_file(
        &workspace.join(SYSTEM),
        "    debug_level: local\n",
        "    debug_level: verbose\n",
    );

    let message = failure(&workspace, tmp.root()).error.to_string();
    assert!(message.contains("'verbose' is not one of"), "{message}");
}
