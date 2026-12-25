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

//! A design-only node: it is linked and exported with its ports, and is neither launched nor built.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use awsd_base::log::Level;
use awsd_base::Value;
use awsd_generate::generator::ros2_launcher::generate_node_launcher;
use awsd_model::model::config::Config;
use awsd_model::registry::node_design::load_node_design;
use common::design::{read_text, stderr_at, ValueExt};
use common::pipeline_harness::{files_below, fixtures_dir, run_pipeline_with, stage_case, PipelineRun, RunOptions};
use common::TempDir;

const TARGET: &str = "app_pkg/Tool.system.yaml";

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

/// A build of the design-only case with its workspace file.
fn run_case(test: &str, strict: bool) -> (TempDir, PipelineRun) {
    let tmp = TempDir::new(test);
    let workspace = stage_case("design_only", tmp.root());
    let options = RunOptions {
        strict,
        workspace_yaml: Some(workspace.join("workspace.yaml").to_str().expect("path").to_string()),
        ..Default::default()
    };
    let run = run_pipeline_with(&workspace, TARGET, tmp.root(), &options).expect("pipeline run");
    (tmp, run)
}

fn run(test: &str) -> (TempDir, PipelineRun) {
    run_case(test, true)
}

#[test]
fn design_only_node_exports_ports_and_no_launcher() {
    let (_tmp, run) = run("design_only_node_exports_ports_and_no_launcher");
    let nodes = nodes(run.structure("default").at("data"));

    assert!(matches!(nodes["tool"].at("design_only"), Value::Bool(true)));
    assert!(!nodes["tool"].has("launcher"));
    let out_ports: BTreeSet<&str> = nodes["tool"]
        .at("out_ports")
        .list()
        .iter()
        .map(|port| port.at("name").text())
        .collect();
    assert_eq!(out_ports, BTreeSet::from(["goal"]));
    assert!(!nodes["user"].has("design_only"));
}

#[test]
fn design_only_node_is_neither_launched_nor_built() {
    let (_tmp, run) = run("design_only_node_is_neither_launched_nor_built");
    let launcher_files = files_below(&run.launcher_dir("default"));
    let launch_text = launcher_files
        .iter()
        .filter(|path| path.extension().is_some_and(|extension| extension == "xml"))
        .map(|path| read_text(path))
        .collect::<Vec<String>>()
        .join("\n");
    let build_script = read_text(
        &run.exports_dir()
            .join("build_scripts")
            .join("default")
            .join("build_main_ecu.sh"),
    );

    assert!(launch_text.contains(r#"name="user""#));
    assert!(!launch_text.contains(r#"name="tool""#));
    assert!(!launch_text.contains(r#"name="marker""#));
    let mut launcher_dirs: Vec<String> = launcher_files
        .iter()
        .filter(|path| path.to_str().is_some_and(|path| path.ends_with(".launch.xml")))
        .map(|path| {
            let directory = path.parent().and_then(|parent| parent.file_name()).expect("directory");
            directory.to_str().expect("name").to_string()
        })
        .collect();
    launcher_dirs.sort();
    assert_eq!(launcher_dirs, ["all_nodes", "main_ecu", "user"]);
    assert!(!build_script.contains("tools_pkg"));
    assert!(build_script.contains("app_pkg"));
}

#[test]
fn design_only_node_gets_no_node_launcher() {
    let tmp = TempDir::new("design_only_node_gets_no_node_launcher");
    let output_dir = tmp.root().join("launch");

    let design = fixtures_dir()
        .join("design_only")
        .join("tools_pkg")
        .join("PoseTool.node.yaml");
    let config = load_node_design(design.to_str().expect("path"), &[], None).expect("node design");
    let Config::Node(node) = &*config else {
        panic!("{} is no node design", design.display());
    };
    let written = generate_node_launcher(node, output_dir.to_str().expect("path")).expect("generation");
    assert_eq!(written, None);
    assert!(!output_dir.exists());
}

#[test]
fn node_group_pattern_leaves_design_only_node_out() {
    let (_tmp, run) = run("node_group_pattern_leaves_design_only_node_out");
    let nodes = nodes(run.structure("default").at("data"));

    assert_eq!(
        nodes["user"].at("launcher").at("launch_state").text(),
        "composable_node"
    );
    assert!(!nodes["tool"].has("launcher"));
}

#[test]
fn design_only_events_fire_once_and_end_at_inputs() {
    let (_tmp, run) = run("design_only_events_fire_once_and_end_at_inputs");
    let nodes = nodes(run.structure("default").at("data"));
    let events: BTreeMap<&str, &Value> = nodes["tool"]
        .at("events")
        .list()
        .iter()
        .map(|event| (event.at("name").text(), event))
        .collect();

    assert_eq!(events["design_only_output"].at("type").text(), "once");
    assert_eq!(events["design_only_output"].at("frequency_hz"), &Value::from(0.0));
    assert!(events["design_only_input_current_pose"]
        .at("action_ids")
        .list()
        .is_empty());
}

#[test]
fn design_only_node_without_processes_is_not_warned() {
    let (_tmp, run) = run_case("design_only_node_without_processes_is_not_warned", false);

    assert!(!stderr_at(&run.records, Level::Debug).contains("No process found"));
}
