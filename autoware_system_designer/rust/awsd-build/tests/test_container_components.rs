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

//! Components loaded into every node container, and the plugin a member of a container needs.

mod common;

use awsd_base::json::{self, JsonStyle};
use awsd_base::Value;
use awsd_export::artifacts::load_build_artifacts;
use awsd_generate::generator::pipeline::generate_launchers;
use common::design::{find_all, iter_all, read_text, write_text, yaml, ValueExt};
use common::pipeline_harness::{files_below, run_pipeline, run_pipeline_with, stage_case, PipelineRun, RunOptions};
use common::TempDir;
use regex::Regex;

fn run(tmp: &TempDir) -> PipelineRun {
    let workspace = stage_case("design_only", tmp.root());
    let options = RunOptions {
        strict: true,
        workspace_yaml: Some(workspace.join("workspace.yaml").to_str().expect("path").to_string()),
        ..Default::default()
    };
    run_pipeline_with(&workspace, "app_pkg/Tool.system.yaml", tmp.root(), &options).expect("pipeline run")
}

/// Package and name of a component a launch file loads into a container.
type Loaded = (Option<String>, Option<String>);

/// The container of the structure, and package and name of each component its launch file loads into it.
fn container(run: &PipelineRun) -> (Value, Vec<Loaded>) {
    let structure = run.structure("default");
    let containers: Vec<&Value> = structure
        .at("data")
        .at("children")
        .list()
        .iter()
        .filter(|child| child.get_str("name") == Some("all_nodes"))
        .collect();
    assert_eq!(containers.len(), 1);
    let launch_files: Vec<_> = files_below(&run.launcher_dir("default"))
        .into_iter()
        .filter(|path| path.to_str().is_some_and(|path| path.ends_with(".launch.xml")))
        .filter(|path| path.parent().and_then(|parent| parent.file_name()) == Some("all_nodes".as_ref()))
        .collect();
    assert_eq!(launch_files.len(), 1, "{launch_files:?}");
    let text = read_text(&launch_files[0]);
    let document = roxmltree::Document::parse(&text).expect("launch file");
    let node_container = iter_all(document.root_element(), "node_container")[0];
    let components = find_all(node_container, "composable_node")
        .iter()
        .map(|component| {
            let attribute = |name: &str| component.attribute(name).map(str::to_string);
            (attribute("pkg"), attribute("name"))
        })
        .collect();
    (containers[0].clone(), components)
}

#[test]
fn container_loads_the_configured_components_named_after_it() {
    let tmp = TempDir::new("container_loads_the_configured_components_named_after_it");
    let (container, components) = container(&run(&tmp));

    assert_eq!(
        container.at("launcher").at("container_components"),
        &yaml(
            "- package: autoware_glog_component\n  \
               plugin: autoware::glog_component::GlogComponent\n  \
               name: glog_component_all_nodes\n"
        )
    );
    assert_eq!(
        components,
        [(
            Some("autoware_glog_component".to_string()),
            Some("glog_component_all_nodes".to_string())
        )]
    );
}

/// The container components file is part of the awsd binary, so a build cannot run without the configured
/// components. The launchers are generated again from the structure a build without them exports.
#[test]
fn container_loads_nothing_without_configured_components() {
    let tmp = TempDir::new("container_loads_nothing_without_configured_components");
    let run = run(&tmp);
    let out_root = run.out_root.to_str().expect("path");
    let artifacts = load_build_artifacts(out_root, &run.system_name).expect("artifacts of the build");

    let mut structure = run.structure("default");
    let children = structure.at_mut("data").at_mut("children");
    for index in 0..children.list().len() {
        if children.nth(index).get_str("name") == Some("all_nodes") {
            let launcher = children.nth_mut(index).at_mut("launcher");
            launcher.set("container_components", Value::List(Vec::new()));
        }
    }
    let structure_file = run.exports_dir().join("system_structure").join("default.json");
    write_text(&structure_file, &json::dumps(&structure, JsonStyle::Compact));
    assert_eq!(run.structure("default"), structure);
    generate_launchers(&artifacts).expect("launchers");

    let (container, components) = container(&run);
    assert!(container.at("launcher").at("container_components").list().is_empty());
    assert_eq!(components, []);
}

#[test]
fn container_rejects_a_node_without_a_plugin() {
    let tmp = TempDir::new("container_rejects_a_node_without_a_plugin");
    let workspace = stage_case("module_pipeline", tmp.root());
    for design in files_below(&workspace) {
        if !design.to_str().is_some_and(|path| path.ends_with(".node.yaml")) {
            continue;
        }
        let text = read_text(&design);
        let kept: Vec<&str> = text.lines().filter(|line| !line.starts_with("  plugin:")).collect();
        write_text(&design, &(kept.join("\n") + "\n"));
    }

    let failure =
        run_pipeline(&workspace, "pipeline_pkg/Chain.system.yaml", tmp.root()).expect_err("the build has to fail");
    let pattern = Regex::new("nodes without a component plugin.*perception/pipeline").expect("pattern");
    let message = failure.error.to_string();
    assert!(pattern.is_match(&message), "{message}");
}
