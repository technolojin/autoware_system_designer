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

//! Components of a system as subsystems: interface launchers, records and subsystem files.

mod common;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use awsd_base::{vmap, Value};
use awsd_export::structure::component_interface::component_subsystem_records;
use awsd_model::model::config::{Component, ConfigCommon, SystemConfig};
use common::design::{dump_yaml, edit_yaml, find_all, iter_all, load_yaml, read_text, write_text, yaml, ValueExt};
use common::pipeline_harness::{read_json, run_pipeline, run_pipeline_with, stage_case, PipelineRun, RunOptions};
use common::TempDir;

const SYSTEM: &str = "tuned_pkg/Tuned.system.yaml";

fn shared_set() -> Value {
    yaml(
        "autoware_system_design_format: '0.4.0'
name: Shared.parameter_set
local_variables:
  - {name: rate, value: 30.0}
parameters:
  - node: /feeder
    param_values:
      - {name: rate_hz, type: double, value: 30.0}
  - node: /app/duo/worker_a
    param_values:
      - {name: enabled, type: bool, value: true}
",
    )
}

/// The parameter set case with a parameter set and global parameters of the system.
fn stage(tmp: &TempDir) -> PathBuf {
    let workspace = stage_case("parameter_sets", tmp.root());
    let package = workspace.join("tuned_pkg");
    dump_yaml(&package.join("Shared.parameter_set.yaml"), &shared_set());
    edit_yaml(&workspace.join(SYSTEM), |system| {
        system.set("autoware_system_design_format", Value::from("0.5.0"));
        system.set("parameter_sets", yaml("[Shared.parameter_set]"));
        system.set(
            "global_parameters",
            yaml("param_values: [{name: use_sim_time, type: bool, value: true}]"),
        );
    });
    workspace
}

/// Launched nodes of a structure by path.
fn nodes(data: &Value) -> BTreeMap<String, Value> {
    fn walk(data: &Value, found: &mut BTreeMap<String, Value>) {
        if data.get_str("entity_type") == Some("node") && data.get("launcher").is_some_and(Value::truthy) {
            found.insert(data.at("path").text().to_string(), data.clone());
        }
        for child in data.get("children").map(|children| children.list()).unwrap_or_default() {
            walk(child, found);
        }
    }
    let mut found = BTreeMap::new();
    walk(data, &mut found);
    found
}

fn unit_dir(run: &PipelineRun) -> PathBuf {
    run.launcher_dir("default").join("main_ecu")
}

/// Name and default of each argument a launch file declares at its top.
fn argument_defaults(root: roxmltree::Node) -> Vec<(Option<String>, Option<String>)> {
    find_all(root, "arg")
        .iter()
        .map(|arg| {
            let attribute = |name: &str| arg.attribute(name).map(str::to_string);
            (attribute("name"), attribute("default"))
        })
        .collect()
}

fn pair(name: &str, default: &str) -> (Option<String>, Option<String>) {
    (Some(name.to_string()), Some(default.to_string()))
}

fn component_subsystems(run: &PipelineRun) -> Value {
    let manifest = read_json(&run.exports_dir().join("deployment.json"));
    manifest.at("component_subsystems").at("default").clone()
}

#[test]
fn component_launcher_is_a_subsystem() {
    let tmp = TempDir::new("component_launcher_is_a_subsystem");
    let run = run_pipeline(&stage(&tmp), SYSTEM, tmp.root()).expect("pipeline run");
    let unit_dir = unit_dir(&run);

    let text = read_text(&unit_dir.join("duo").join("duo.launch.xml"));
    let document = roxmltree::Document::parse(&text).expect("launch file");
    let duo = document.root_element();
    assert_eq!(argument_defaults(duo), [pair("input/input", "/feeder/output")]);
    let remaps: BTreeSet<Option<&str>> = iter_all(duo, "remap")
        .iter()
        .map(|remap| remap.attribute("to"))
        .collect();
    assert_eq!(remaps, BTreeSet::from([Some("$(var input/input)")]));

    let text = read_text(&unit_dir.join("feeder").join("feeder.launch.xml"));
    let document = roxmltree::Document::parse(&text).expect("launch file");
    assert_eq!(
        argument_defaults(document.root_element()),
        [pair("output/output", "/feeder/output")]
    );

    // The unit launcher combines the component launchers and names no topic.
    let text = read_text(&unit_dir.join("main_ecu.launch.xml"));
    let document = roxmltree::Document::parse(&text).expect("launch file");
    let unit = document.root_element();
    let includes: Vec<Option<&str>> = iter_all(unit, "include")
        .iter()
        .map(|include| include.attribute("file"))
        .collect();
    assert_eq!(
        includes,
        [
            Some("$(var root_dir)/feeder/feeder.launch.xml"),
            Some("$(var root_dir)/duo/duo.launch.xml")
        ]
    );
    assert!(iter_all(unit, "arg").iter().all(|arg| {
        let name = arg.attribute("name").expect("name of an argument");
        !name.starts_with("input/") && !name.starts_with("output/")
    }));
}

#[test]
fn manifest_records_the_component_subsystems() {
    let tmp = TempDir::new("manifest_records_the_component_subsystems");
    let run = run_pipeline(&stage(&tmp), SYSTEM, tmp.root()).expect("pipeline run");
    let records = component_subsystems(&run);
    assert_eq!(records.keys(), ["feeder", "duo"]);
    assert_eq!(
        records.at("duo"),
        &yaml(
            "compute_unit: main_ecu
launch_file: exports/Tuned/launcher/default/main_ecu/duo/duo.launch.xml
arguments: []
subscribers: [{name: input, topic: /feeder/output}]
clients: []
publishers: []
servers: []
subsystem_file: exports/Tuned/subsystem/default/duo.subsystem.yaml
"
        )
    );
    assert!(run.out_root.join(records.at("duo").at("launch_file").text()).is_file());
    assert!(run
        .out_root
        .join(records.at("duo").at("subsystem_file").text())
        .is_file());
}

#[test]
fn subsystem_file_narrows_the_shared_parameter_sets() {
    let tmp = TempDir::new("subsystem_file_narrows_the_shared_parameter_sets");
    let run = run_pipeline(&stage(&tmp), SYSTEM, tmp.root()).expect("pipeline run");
    let subsystem_dir = run.exports_dir().join("subsystem").join("default");

    let duo = load_yaml(&subsystem_dir.join("duo.subsystem.yaml"));
    // A set of this component alone is named as it is; the set of the system is narrowed.
    assert_eq!(
        duo.at("instance"),
        &yaml(
            "name: duo
entity: Duo.module
path: /app/duo
parameter_sets: [Tuning.parameter_set, Shared_duo_default.parameter_set]
"
        )
    );
    assert_eq!(duo.at("subscribers"), &yaml("[{name: input, topic: /feeder/output}]"));
    assert_eq!(
        duo.at("global_parameters"),
        &yaml("param_values: [{name: use_sim_time, type: bool, value: true}]")
    );

    let narrowed_dir = subsystem_dir.join("parameter_set");
    let narrowed = load_yaml(&narrowed_dir.join("Shared_duo_default.parameter_set.yaml"));
    assert_eq!(narrowed.at("name").text(), "Shared_duo_default.parameter_set");
    assert_eq!(narrowed.at("local_variables"), shared_set().at("local_variables"));
    assert_eq!(
        narrowed.at("parameters").column("node"),
        [Value::from("/app/duo/worker_a")]
    );

    let feeder = load_yaml(&subsystem_dir.join("feeder.subsystem.yaml"));
    assert_eq!(
        feeder.at("instance").at("parameter_sets").texts(),
        ["Feed.parameter_set", "Shared_feeder_default.parameter_set"]
    );
    let mut narrowed_files: Vec<String> = std::fs::read_dir(&narrowed_dir)
        .expect("directory of the narrowed sets")
        .map(|entry| entry.expect("entry").file_name().to_str().expect("name").to_string())
        .collect();
    narrowed_files.sort();
    assert_eq!(
        narrowed_files,
        [
            "Shared_duo_default.parameter_set.yaml",
            "Shared_feeder_default.parameter_set.yaml"
        ]
    );
}

#[test]
fn subsystem_file_narrows_the_parameter_set_of_the_named_package() {
    let tmp = TempDir::new("subsystem_file_narrows_the_parameter_set_of_the_named_package");
    let workspace = stage(&tmp);
    let mut other = shared_set();
    other.set(
        "parameters",
        yaml("[{node: /app/duo/worker_b, param_values: []}, {node: /feeder}]"),
    );
    dump_yaml(&workspace.join("other_pkg").join("Shared.parameter_set.yaml"), &other);
    edit_yaml(&workspace.join(SYSTEM), |system| {
        system.set("parameter_sets", yaml("[tuned_pkg/Shared.parameter_set]"));
    });
    let strict = RunOptions {
        strict: true,
        ..Default::default()
    };
    let run = run_pipeline_with(&workspace, SYSTEM, tmp.root(), &strict).expect("pipeline run");

    let narrowed_dir = run
        .exports_dir()
        .join("subsystem")
        .join("default")
        .join("parameter_set");
    let narrowed = load_yaml(&narrowed_dir.join("Shared_duo_default.parameter_set.yaml"));
    assert_eq!(
        narrowed.at("parameters").column("node"),
        [Value::from("/app/duo/worker_a")]
    );
}

#[test]
fn subsystem_file_names_the_containers_and_valued_variables_of_the_system() {
    let tmp = TempDir::new("subsystem_file_names_the_containers_and_valued_variables");
    let workspace = stage(&tmp);
    edit_yaml(&workspace.join(SYSTEM), |system| {
        system.set(
            "node_groups",
            yaml("[{name: duo_container, type: ros2_component_container, nodes: ['/app/duo/*']}]"),
        );
        system.set("variables", yaml("[{name: unset}, {name: rate, value: 10.0}]"));
    });
    let run = run_pipeline(&workspace, SYSTEM, tmp.root()).expect("pipeline run");

    let subsystem_dir = run.exports_dir().join("subsystem").join("default");
    let duo = load_yaml(&subsystem_dir.join("duo.subsystem.yaml"));
    let worker = &nodes(run.structure("default").at("data"))["/app/duo/worker_a"];
    assert_eq!(
        duo.at("node_groups").column("name"),
        [worker.at("launcher").at("container_target").clone()]
    );
    assert_eq!(duo.at("node_groups").nth(0).at("name").text(), "/app/duo/duo_container");
    assert_eq!(duo.at("variables"), &yaml("[{name: rate, value: 10.0}]"));
}

#[test]
fn component_outside_the_launch_units_has_no_launch_file() {
    let tmp = TempDir::new("component_outside_the_launch_units_has_no_launch_file");
    let run = run_pipeline(&stage(&tmp), SYSTEM, tmp.root()).expect("pipeline run");
    let components = ["feeder", "duo"]
        .iter()
        .map(|name| Component::from_dict(&vmap! {"name" => *name}).expect("component"))
        .collect();
    let config = SystemConfig {
        common: ConfigCommon::new("Tuned", "Tuned.system", "system", Value::Null, SYSTEM),
        components: Some(components),
        ..Default::default()
    };
    let structure = run.structure("default");
    let (no_arguments, no_units): (&[&str], &[&str]) = (&[], &[]);
    let records = component_subsystem_records(
        structure.at("data"),
        &config,
        no_arguments,
        "launcher/default",
        Some(no_units),
    )
    .expect("records");
    assert_eq!(records.keys().collect::<Vec<_>>(), ["feeder", "duo"]);
    assert!(records.values().all(|record| !record.has("launch_file")));
}

#[test]
fn subsystem_file_builds_the_component_as_the_system_does() {
    let tmp = TempDir::new("subsystem_file_builds_the_component_as_the_system_does");
    let workspace = stage(&tmp);
    let system_run = run_pipeline(&workspace, SYSTEM, tmp.root()).expect("pipeline run");
    let subsystem_dir = system_run.exports_dir().join("subsystem").join("default");

    let design_dir = workspace.join("tuned_pkg").join("design");
    let mut copied = vec![subsystem_dir.join("duo.subsystem.yaml")];
    for entry in std::fs::read_dir(subsystem_dir.join("parameter_set")).expect("directory of the narrowed sets") {
        copied.push(entry.expect("entry").path());
    }
    for path in copied {
        write_text(
            &design_dir.join(path.file_name().expect("file name")),
            &read_text(&path),
        );
    }
    write_text(
        &workspace.join("tuned_pkg").join("package.xml"),
        "<package><name>tuned_pkg</name></package>",
    );
    let alone = tmp.root().join("alone");
    let options = RunOptions {
        out_root: Some(alone.join("out")),
        ..Default::default()
    };
    let subsystem_run = run_pipeline_with(&workspace, "tuned_pkg/design/duo.subsystem.yaml", &alone, &options)
        .expect("pipeline run of the subsystem");

    let expected: BTreeMap<String, Value> = nodes(system_run.structure("default").at("data"))
        .into_iter()
        .filter(|(path, _)| path.contains("/duo/"))
        .collect();
    let actual = nodes(subsystem_run.structure("default").at("data"));
    let paths = ["/app/duo/worker_a", "/app/duo/worker_b"];
    assert_eq!(actual.keys().collect::<Vec<_>>(), paths);
    assert_eq!(expected.keys().collect::<Vec<_>>(), paths);
    let values = |node: &Value| -> BTreeMap<String, Value> {
        let listed = node.at("launcher").at("param_values").list();
        let named = |p: &Value| (p.at("name").text().to_string(), p.at("value").clone());
        listed.iter().map(named).collect()
    };
    for (path, node) in &expected {
        assert_eq!(actual[path].at("launcher").at("ports"), node.at("launcher").at("ports"));
        assert_eq!(values(&actual[path]), values(node));
    }
}

#[test]
fn unconnected_node_is_no_subsystem() {
    let tmp = TempDir::new("unconnected_node_is_no_subsystem");
    let workspace = stage(&tmp);
    edit_yaml(&workspace.join(SYSTEM), |system| {
        system
            .at_mut("components")
            .push(yaml("{name: spare, entity: Feeder.node, compute_unit: main_ecu}"));
    });
    let run = run_pipeline(&workspace, SYSTEM, tmp.root()).expect("pipeline run");

    assert_eq!(component_subsystems(&run).keys(), ["feeder", "duo"]);
    let subsystem_dir = run.exports_dir().join("subsystem").join("default");
    assert!(!subsystem_dir.join("spare.subsystem.yaml").exists());
    // It is launched with its compute unit all the same.
    assert!(unit_dir(&run).join("spare").join("spare.launch.xml").is_file());
}

/// The launch configurations a launch file is read with, and the remap targets of the nodes met.
#[derive(Default)]
struct Launch {
    configurations: HashMap<String, String>,
    remaps: BTreeMap<String, Vec<String>>,
}

impl Launch {
    /// A text with its `$(dirname)` and `$(var name)` substitutions performed.
    fn perform(&self, text: &str, directory: &Path) -> String {
        let mut text = text.replace("$(dirname)", directory.to_str().expect("path"));
        while let Some(start) = text.find("$(var ") {
            let end = start + text[start..].find(')').expect("end of the substitution");
            let name = &text[start + "$(var ".len()..end];
            let value = self
                .configurations
                .get(name)
                .unwrap_or_else(|| panic!("launch configuration '{name}' does not exist"));
            text = format!("{}{value}{}", &text[..start], &text[end + 1..]);
        }
        text
    }

    /// Reads an element as launch does: an argument keeps a value already set, a group ends the scope of
    /// what is set inside it unless it is unscoped, an included file is read in the scope of its include.
    fn visit(&mut self, element: roxmltree::Node, directory: &Path) {
        let attribute = |name: &str| element.attribute(name).unwrap_or_else(|| panic!("no attribute {name}"));
        let children = || element.children().filter(|child| child.is_element());
        match element.tag_name().name() {
            "launch" => children().for_each(|child| self.visit(child, directory)),
            "arg" => {
                if let Some(default) = element.attribute("default") {
                    let default = self.perform(default, directory);
                    self.configurations
                        .entry(attribute("name").to_string())
                        .or_insert(default);
                }
            }
            "let" => {
                let value = self.perform(attribute("value"), directory);
                self.configurations.insert(attribute("name").to_string(), value);
            }
            "group" => {
                let outer = self.configurations.clone();
                children().for_each(|child| self.visit(child, directory));
                if element.attribute("scoped") != Some("false") {
                    self.configurations = outer;
                }
            }
            "include" => {
                let file = PathBuf::from(self.perform(attribute("file"), directory));
                for argument in find_all(element, "arg") {
                    let value = self.perform(argument.attribute("value").expect("value"), directory);
                    let name = argument.attribute("name").expect("name");
                    self.configurations.insert(name.to_string(), value);
                }
                let text = read_text(&file);
                let document = roxmltree::Document::parse(&text).expect("launch file");
                self.visit(document.root_element(), file.parent().expect("directory"));
            }
            "node" => {
                let name = self.perform(attribute("name"), directory);
                let targets = find_all(element, "remap")
                    .iter()
                    .map(|remap| self.perform(remap.attribute("to").expect("target"), directory))
                    .collect();
                self.remaps.insert(name, targets);
            }
            _ => {}
        }
    }
}

/// Remap targets of each node a launch file launches, by node name, with every substitution performed.
fn resolved_remaps(launch_file: &Path) -> BTreeMap<String, Vec<String>> {
    let text = read_text(launch_file);
    let document = roxmltree::Document::parse(&text).expect("launch file");
    let mut launch = Launch::default();
    launch.visit(document.root_element(), launch_file.parent().expect("directory"));
    launch.remaps
}

/// Python performs the unit launcher with `launch_ros`; here `Launch` reads the elements the launchers hold.
#[test]
fn unit_launcher_keeps_the_interface_of_each_component() {
    let tmp = TempDir::new("unit_launcher_keeps_the_interface_of_each_component");
    let workspace = stage_case("single_node", tmp.root());
    // Two components of one entity declare the same interface argument names.
    edit_yaml(&workspace.join("demo_pkg").join("Solo.system.yaml"), |system| {
        system.set(
            "components",
            yaml(
                "- {name: talker, entity: Talker.node, compute_unit: main_ecu}\n\
                 - {name: talker_b, entity: Talker.node, compute_unit: main_ecu}\n",
            ),
        );
    });
    let run = run_pipeline(&workspace, "demo_pkg/Solo.system.yaml", tmp.root()).expect("pipeline run");
    let unit_dir = unit_dir(&run);

    for name in ["talker", "talker_b"] {
        let text = read_text(&unit_dir.join(name).join(format!("{name}.launch.xml")));
        let document = roxmltree::Document::parse(&text).expect("launch file");
        let defaults: Vec<Option<&str>> = find_all(document.root_element(), "arg")
            .iter()
            .map(|arg| arg.attribute("default"))
            .collect();
        assert_eq!(defaults, [Some(format!("/{name}/status").as_str())]);
    }
    let remaps = resolved_remaps(&unit_dir.join("main_ecu.launch.xml"));
    let expected = BTreeMap::from([
        ("talker".to_string(), vec!["/talker/status".to_string()]),
        ("talker_b".to_string(), vec!["/talker_b/status".to_string()]),
    ]);
    assert_eq!(remaps, expected);
}

fn nested_run(tmp: &TempDir) -> PipelineRun {
    let workspace = stage_case("launch_wrapper_nested", tmp.root());
    run_pipeline(&workspace, "nested_wrapper_pkg/Nested.system.yaml", tmp.root()).expect("pipeline run")
}

#[test]
fn unit_launcher_scopes_every_component_but_the_global_parameter_loader() {
    let tmp = TempDir::new("unit_launcher_scopes_every_component_but_the_loader");
    let run = nested_run(&tmp);
    let text = read_text(&unit_dir(&run).join("main_ecu.launch.xml"));
    let document = roxmltree::Document::parse(&text).expect("launch file");
    let unit = document.root_element();
    let scoped: BTreeMap<&str, Option<&str>> = find_all(unit, "group")
        .iter()
        .map(|group| {
            let file = find_all(*group, "include")[0].attribute("file").expect("file");
            let segments: Vec<&str> = file.split('/').collect();
            (segments[segments.len() - 2], group.attribute("scoped"))
        })
        .collect();
    assert_eq!(scoped, BTreeMap::from([("loader", Some("false")), ("can", None)]));
    assert!(find_all(unit, "include").is_empty());
}

#[test]
fn launch_file_node_is_included_in_a_group_of_its_own() {
    let tmp = TempDir::new("launch_file_node_is_included_in_a_group_of_its_own");
    let run = nested_run(&tmp);
    let text = read_text(&unit_dir(&run).join("can").join("can.launch.xml"));
    let document = roxmltree::Document::parse(&text).expect("launch file");
    let can = document.root_element();
    let include = iter_all(can, "include")[0];
    let group = include.parent().expect("parent of the include");
    let children: Vec<roxmltree::Node> = group.children().filter(|child| child.is_element()).collect();
    assert_eq!(group.tag_name().name(), "group");
    assert_eq!(
        children.iter().map(|child| child.tag_name().name()).collect::<Vec<_>>(),
        ["include"]
    );
    // The node beside it is outside the group and takes none of its arguments.
    assert!(iter_all(can, "node").iter().all(|node| !children.contains(node)));
}
