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

//! Bare references inherited from a base design resolve in the package of the design holding them.

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use awsd_base::{json, Error, ErrorKind, Value};
use awsd_model::parser::yaml_parser::yaml_parser;
use common::design::{load_yaml, read_text, write_text, ValueExt};
use common::pipeline_harness::{files_below, read_json, run_pipeline_with, PipelineRun, RunOptions};
use common::TempDir;
use regex::Regex;

const FORMAT: &str = "autoware_system_design_format: 0.4.0\n";

fn node_with(name: &str, package: &str, param_values: &str) -> String {
    format!(
        "{FORMAT}
name: {name}.node
package:
  name: {package}
  provider: dummy
launch:
  plugin: dummy::{name}
  executable: {executable}_node
subscribers: []
publishers: []
param_files: []
param_values: {param_values}
processes: []
",
        executable = name.to_lowercase()
    )
}

fn node(name: &str, package: &str) -> String {
    node_with(name, package, "[]")
}

fn write(path: &Path, text: &str) {
    write_text(path, text);
}

fn strict() -> RunOptions {
    RunOptions {
        strict: true,
        ..Default::default()
    }
}

fn package(name: &str) -> RunOptions {
    RunOptions {
        package: Some(name.to_string()),
        ..Default::default()
    }
}

fn build(workspace: &Path, target: &str, tmp: &TempDir, options: &RunOptions) -> PipelineRun {
    run_pipeline_with(workspace, target, tmp.root(), options).expect("pipeline run")
}

fn build_error(workspace: &Path, target: &str, tmp: &TempDir, options: &RunOptions) -> Box<Error> {
    let failure = run_pipeline_with(workspace, target, tmp.root(), options).expect_err("the build has to fail");
    failure.error
}

fn search(pattern: &str, text: &str) -> bool {
    Regex::new(pattern).expect("pattern of a test").is_match(text)
}

fn literal(text: &str) -> Value {
    json::loads(text).expect("JSON of a test")
}

/// The package of each node of a structure, by path.
fn node_packages(structure: &Value) -> BTreeMap<String, String> {
    fn walk(instance: &Value, found: &mut BTreeMap<String, String>) {
        if instance.get_str("entity_type") == Some("node") {
            found.insert(
                instance.at("path").text().to_string(),
                instance.at("package").text().to_string(),
            );
        }
        for child in instance.get("children").map(Value::items).unwrap_or_default() {
            walk(child, found);
        }
    }
    let mut found = BTreeMap::new();
    walk(structure.at("data"), &mut found);
    found
}

fn packages(expected: &[(&str, &str)]) -> BTreeMap<String, String> {
    expected
        .iter()
        .map(|(path, package)| (path.to_string(), package.to_string()))
        .collect()
}

/// The values of the parameters of the instance of a path, by name.
fn parameters(structure: &Value, path: &str) -> BTreeMap<String, Value> {
    fn walk(instance: &Value, path: &str, found: &mut BTreeMap<String, Value>) {
        if instance.get_str("path") == Some(path) {
            for parameter in instance.at("parameters").list() {
                found.insert(parameter.at("name").text().to_string(), parameter.at("value").clone());
            }
        }
        for child in instance.get("children").map(Value::items).unwrap_or_default() {
            walk(child, path, found);
        }
    }
    let mut found = BTreeMap::new();
    walk(structure.at("data"), path, &mut found);
    found
}

fn integers(expected: &[(&str, i64)]) -> BTreeMap<String, Value> {
    expected
        .iter()
        .map(|(name, value)| (name.to_string(), Value::Int(*value)))
        .collect()
}

fn system(name: &str, body: &str) -> String {
    format!("{FORMAT}\nname: {name}.system\n{body}")
}

fn parameter_set(name: &str, entries: &[(&str, &str, i64)]) -> String {
    let mut lines = vec![format!("{FORMAT}\nname: {name}.parameter_set\nparameters:")];
    for (node, parameter, value) in entries {
        lines.push(format!(
            "  - node: {node}\n    param_values:\n      - name: {parameter}\n        value: {value}"
        ));
    }
    lines.join("\n") + "\n"
}

const AB_VALUES: &str = "\n  - name: a\n    type: int\n    default: 0\n  - name: b\n    type: int\n    default: 0";

fn unit_packages(run: &PipelineRun) -> Value {
    read_json(&run.exports_dir().join("unit_packages.json"))
}

/// `Sensor.node` in alt_pkg and common_pkg, alt_pkg first in load order; the deployment package robot_pkg
/// declares none. Base designs in common_pkg reference it bare; their variants live in other packages.
fn inherited_workspace(tmp: &TempDir) -> PathBuf {
    let ws = tmp.root().join("ws");
    write(&ws.join("alt_pkg/Sensor.node.yaml"), &node("Sensor", "alt_pkg"));
    write(&ws.join("common_pkg/Sensor.node.yaml"), &node("Sensor", "common_pkg"));
    write(
        &ws.join("common_pkg/Base.module.yaml"),
        &format!(
            "{FORMAT}
name: Base.module
instances:
  - name: sensor
    entity: Sensor.node
subscribers: []
publishers: []
connections: []
"
        ),
    );
    write(
        &ws.join("common_pkg/Base.system.yaml"),
        &format!(
            "{FORMAT}
name: Base.system
modes:
  - name: default
    default: true
  - name: sim
components:
  - name: cam
    entity: Sensor.node
    compute_unit: main_ecu
  - name: front
    entity: Base.module
    compute_unit: main_ecu
connections: []
sim:
  override:
    components:
      - name: cam_sim
        entity: Sensor.node
        compute_unit: main_ecu
"
        ),
    );
    write(
        &ws.join("alt_pkg/Custom.module.yaml"),
        &format!(
            "{FORMAT}
name: Custom.module
base: Base.module
override:
  instances:
    - name: extra
      entity: Sensor.node
"
        ),
    );
    write(
        &ws.join("robot_pkg/Robot.system.yaml"),
        &format!(
            "{FORMAT}
name: Robot.system
base: Base.system
override:
  components:
    - name: custom
      entity: Custom.module
      compute_unit: main_ecu
"
        ),
    );
    ws
}

#[test]
fn test_inherited_references_resolve_in_the_package_of_their_base_design() {
    let tmp = TempDir::new("inherited_references_resolve_in_the_package_of_their_base_design");
    let ws = inherited_workspace(&tmp);
    let run = build(&ws, "robot_pkg/Robot.system.yaml", &tmp, &RunOptions::default());

    let default = node_packages(&run.structure("default"));
    assert_eq!(default["/cam"], "common_pkg");
    assert_eq!(default["/front/sensor"], "common_pkg");
    assert_eq!(default["/custom/sensor"], "common_pkg");
    assert_eq!(default["/custom/extra"], "alt_pkg");
    assert_eq!(node_packages(&run.structure("sim"))["/cam_sim"], "common_pkg");
}

#[test]
fn test_component_subsystem_qualifies_a_reference_inherited_from_another_package() {
    let tmp = TempDir::new("component_subsystem_qualifies_a_reference_inherited_from_another_package");
    let ws = inherited_workspace(&tmp);
    let run = build(&ws, "robot_pkg/Robot.system.yaml", &tmp, &RunOptions::default());

    let subsystem_dir = run.exports_dir().join("subsystem").join("default");
    let front = load_yaml(&subsystem_dir.join("front.subsystem.yaml"));
    let custom = load_yaml(&subsystem_dir.join("custom.subsystem.yaml"));
    assert_eq!(front.at("instance").at("entity").text(), "common_pkg/Base.module");
    assert_eq!(custom.at("instance").at("entity").text(), "Custom.module");
}

/// Robot.system in robot_pkg extends Base.system of base_pkg, whose node names its parameter file's package
/// through a launch argument.
fn base_package_workspace(tmp: &TempDir) -> PathBuf {
    let ws = tmp.root().join("ws");
    write(
        &ws.join("node_pkg/Driver.node.yaml"),
        &node_with(
            "Driver",
            "node_pkg",
            concat!(
                "\n  - name: info\n    type: string\n",
                "    default: $(find-pkg-share  $(var model)_description )/config/info.yaml",
            ),
        ),
    );
    write(
        &ws.join("base_pkg/Base.system.yaml"),
        &format!(
            "{FORMAT}
name: Base.system
arguments:
  - name: model
modes:
  - name: default
    default: true
components:
  - name: driver
    entity: Driver.node
    compute_unit: main_ecu
connections: []
"
        ),
    );
    write(
        &ws.join("robot_pkg/Robot.system.yaml"),
        &format!("{FORMAT}\nname: Robot.system\nbase: Base.system\n"),
    );
    write(
        &ws.join("robot_pkg/deployment/robot.deployments.yaml"),
        concat!(
            "base: Robot.system\ndeploy_list:\n  - name: robot_a\n    arguments:\n",
            "      - name: model\n        value: robot_a\n",
        ),
    );
    ws
}

#[test]
fn test_unit_packages_list_base_designs_and_packages_named_through_arguments() {
    let tmp = TempDir::new("unit_packages_list_base_designs_and_packages_named_through_arguments");
    let ws = base_package_workspace(&tmp);
    let target = "robot_pkg/deployment/robot.deployments.yaml";
    let run = build(&ws, target, &tmp, &RunOptions::default());

    let export = unit_packages(&run);
    assert_eq!(
        *export.at("modes").at("default").at("design"),
        literal(r#"["base_pkg", "node_pkg", "robot_pkg"]"#)
    );
    assert_eq!(
        *export.at("deploys"),
        literal(r#"{"robot_a": ["robot_a_description"]}"#)
    );
}

#[test]
fn test_deployments_table_deploys_a_system_of_its_own_package() {
    let tmp = TempDir::new("deployments_table_deploys_a_system_of_its_own_package");
    let ws = base_package_workspace(&tmp);
    write(
        &ws.join("robot_pkg/deployment/robot.deployments.yaml"),
        "base: Base.system\ndeploy_list:\n  - name: robot_a\n",
    );
    let target = "robot_pkg/deployment/robot.deployments.yaml";
    let error = build_error(&ws, target, &tmp, &RunOptions::default());
    assert!(error.is_validation(), "{error:?}");
    assert!(
        search("deploys a system of its own package", &error.to_string()),
        "{error}"
    );
}

const CAM_OF_VARIANT_PACKAGE: &str =
    "components:\n  - name: cam\n    entity: var_pkg/Sensor.node\n    compute_unit: main_ecu\n";

#[test]
fn test_variant_naming_its_base_like_itself_extends_the_other_definition() {
    let tmp = TempDir::new("variant_naming_its_base_like_itself_extends_the_other_definition");
    let ws = tmp.root().join("ws");
    write(&ws.join("base_pkg/Sensor.node.yaml"), &node("Sensor", "base_pkg"));
    write(
        &ws.join("var_pkg/Sensor.node.yaml"),
        &format!("{FORMAT}\nname: Sensor.node\nbase: Sensor.node\noverride: {{}}\n"),
    );
    let components = format!("{CAM_OF_VARIANT_PACKAGE}connections: []\n");
    write(&ws.join("robot_pkg/Robot.system.yaml"), &system("Robot", &components));

    let run = build(&ws, "robot_pkg/Robot.system.yaml", &tmp, &strict());
    assert_eq!(
        node_packages(&run.structure("default")),
        packages(&[("/cam", "base_pkg")])
    );
    let export = unit_packages(&run);
    assert_eq!(
        *export.at("modes").at("default").at("design"),
        literal(r#"["base_pkg", "robot_pkg", "var_pkg"]"#)
    );
}

#[test]
fn test_ambiguous_base_named_like_its_variant_fails_a_strict_build() {
    let tmp = TempDir::new("ambiguous_base_named_like_its_variant_fails_a_strict_build");
    let ws = tmp.root().join("ws");
    write(&ws.join("base_pkg/Sensor.node.yaml"), &node("Sensor", "base_pkg"));
    write(&ws.join("other_pkg/Sensor.node.yaml"), &node("Sensor", "other_pkg"));
    write(
        &ws.join("var_pkg/Sensor.node.yaml"),
        &format!("{FORMAT}\nname: Sensor.node\nbase: Sensor.node\noverride: {{}}\n"),
    );
    let components = format!("{CAM_OF_VARIANT_PACKAGE}connections: []\n");
    write(&ws.join("robot_pkg/Robot.system.yaml"), &system("Robot", &components));

    let error = build_error(&ws, "robot_pkg/Robot.system.yaml", &tmp, &strict());
    assert!(error.is_validation(), "{error:?}");
    assert!(search("duplicated entity name", &error.to_string()), "{error}");
}

#[test]
fn test_variant_as_its_own_base_is_reported() {
    for base in ["A.system", "robot_pkg/A.system"] {
        let tmp = TempDir::new("variant_as_its_own_base_is_reported");
        let ws = tmp.root().join("ws");
        write(
            &ws.join("robot_pkg/A.system.yaml"),
            &system("A", &format!("base: {base}\n")),
        );
        let error = build_error(&ws, "robot_pkg/A.system.yaml", &tmp, &RunOptions::default());
        assert!(error.is_validation(), "{base}: {error:?}");
        assert!(
            search("base of A.system is the variant itself", &error.to_string()),
            "{base}: {error}"
        );
    }
}

#[test]
fn test_variant_of_a_variant_is_an_error() {
    let tmp = TempDir::new("variant_of_a_variant_is_an_error");
    let ws = tmp.root().join("ws");
    write(&ws.join("base_pkg/Sensor.node.yaml"), &node("Sensor", "base_pkg"));
    write(
        &ws.join("base_pkg/Sensor_a.node.yaml"),
        &format!("{FORMAT}\nname: Sensor_a.node\nbase: Sensor.node\n"),
    );
    write(
        &ws.join("var_pkg/Sensor_b.node.yaml"),
        &format!("{FORMAT}\nname: Sensor_b.node\nbase: Sensor_a.node\n"),
    );
    let components = |entity: &str| {
        format!("components:\n  - name: cam\n    entity: {entity}\n    compute_unit: main_ecu\nconnections: []\n")
    };
    write(
        &ws.join("robot_pkg/Robot.system.yaml"),
        &system("Robot", &components("Sensor_a.node")),
    );
    let run = build(&ws, "robot_pkg/Robot.system.yaml", &tmp, &RunOptions::default());
    assert_eq!(
        node_packages(&run.structure("default")),
        packages(&[("/cam", "base_pkg")])
    );

    write(
        &ws.join("robot_pkg/Robot.system.yaml"),
        &system("Robot", &components("Sensor_b.node")),
    );
    // The system keeps its size, and the parser serves a file of the same time and size from its cache.
    yaml_parser().clear_cache();
    let error = build_error(&ws, "robot_pkg/Robot.system.yaml", &tmp, &RunOptions::default());
    assert_eq!(error.kind, ErrorKind::NodeConfiguration, "{error:?}");
    assert!(
        search(
            r"base of Sensor_b.node is itself a variant: Sensor_a.node",
            &error.to_string()
        ),
        "{error}"
    );
}

#[test]
fn test_base_is_the_original_when_a_nearer_package_declares_a_variant_of_its_name() {
    for variant in ["Sensor", "Sensor_fast"] {
        let tmp = TempDir::new("base_is_the_original_when_a_nearer_package_declares_a_variant_of_its_name");
        let ws = tmp.root().join("ws");
        let same_name = format!("{FORMAT}\nname: Sensor.node\nbase: Sensor.node\n");
        write(&ws.join("base_pkg/deep/Sensor.node.yaml"), &node("Sensor", "base_pkg"));
        write(&ws.join("kit_b/Sensor.node.yaml"), &same_name);
        write(
            &ws.join(format!("kit_a/{variant}.node.yaml")),
            &same_name.replace("name: Sensor", &format!("name: {variant}")),
        );
        let components =
            format!("components:\n  - name: cam\n    entity: kit_a/{variant}.node\n    compute_unit: main_ecu\n");
        write(
            &ws.join("robot_pkg/Robot.system.yaml"),
            &system("Robot", &format!("{components}connections: []\n")),
        );

        let run = build(&ws, "robot_pkg/Robot.system.yaml", &tmp, &strict());
        assert_eq!(
            node_packages(&run.structure("default")),
            packages(&[("/cam", "base_pkg")]),
            "{variant}"
        );
    }
}

const CAM_OF_FAST_VARIANT: &str =
    "components:\n  - name: cam\n    entity: Sensor_fast.node\n    compute_unit: main_ecu\n";

#[test]
fn test_base_naming_a_variant_in_scope_is_an_error() {
    for variant_package in ["kit_a", "robot_pkg"] {
        let tmp = TempDir::new("base_naming_a_variant_in_scope_is_an_error");
        let ws = tmp.root().join("ws");
        write(&ws.join("base_pkg/deep/Sensor.node.yaml"), &node("Sensor", "base_pkg"));
        write(
            &ws.join(variant_package).join("Sensor.node.yaml"),
            &format!("{FORMAT}\nname: Sensor.node\nbase: Sensor.node\n"),
        );
        write(
            &ws.join("kit_a/Sensor_fast.node.yaml"),
            &format!("{FORMAT}\nname: Sensor_fast.node\nbase: Sensor.node\n"),
        );
        write(
            &ws.join("robot_pkg/Robot.system.yaml"),
            &system("Robot", &format!("{CAM_OF_FAST_VARIANT}connections: []\n")),
        );

        let error = build_error(&ws, "robot_pkg/Robot.system.yaml", &tmp, &strict());
        assert_eq!(error.kind, ErrorKind::NodeConfiguration, "{variant_package}: {error:?}");
        assert!(
            search(
                r"base of Sensor_fast.node is itself a variant: Sensor.node",
                &error.to_string()
            ),
            "{variant_package}: {error}"
        );
    }
}

/// The package of the variant declaring an original of the name does not change the definition named.
#[test]
fn test_base_naming_a_variant_of_the_deployment_package_is_an_error() {
    let tmp = TempDir::new("base_naming_a_variant_of_the_deployment_package_is_an_error");
    let ws = tmp.root().join("ws");
    write(&ws.join("base_pkg/Sensor.node.yaml"), &node("Sensor", "base_pkg"));
    write(&ws.join("kit_a/deep/Sensor.node.yaml"), &node("Sensor", "kit_a"));
    write(
        &ws.join("robot_pkg/Sensor.node.yaml"),
        &format!("{FORMAT}\nname: Sensor.node\nbase: base_pkg/Sensor.node\n"),
    );
    write(
        &ws.join("robot_pkg/Robot.system.yaml"),
        &system("Robot", &format!("{CAM_OF_FAST_VARIANT}connections: []\n")),
    );
    let fast = ws.join("kit_a/deep/Sensor_fast.node.yaml");
    let variant_of = |base: &str| format!("{FORMAT}\nname: Sensor_fast.node\nbase: {base}\n");

    write(&fast, &variant_of("Sensor.node"));
    let error = build_error(&ws, "robot_pkg/Robot.system.yaml", &tmp, &strict());
    assert_eq!(error.kind, ErrorKind::NodeConfiguration, "{error:?}");
    assert!(
        search(
            r"base of Sensor_fast.node is itself a variant: Sensor.node",
            &error.to_string()
        ),
        "{error}"
    );

    write(&fast, &variant_of("kit_a/Sensor.node"));
    let run = build(&ws, "robot_pkg/Robot.system.yaml", &tmp, &strict());
    assert_eq!(node_packages(&run.structure("default")), packages(&[("/cam", "kit_a")]));
}

/// The parameter files a variant adds are files of that package too.
#[test]
fn test_variant_runs_and_builds_the_package_of_its_base() {
    let tmp = TempDir::new("variant_runs_and_builds_the_package_of_its_base");
    let ws = tmp.root().join("ws");
    for name in ["sensor", "extra"] {
        write(
            &ws.join(format!("base_pkg/config/{name}.param.yaml")),
            &format!("/**:\n  ros__parameters:\n    {name}: 1\n"),
        );
    }
    let param_files = "param_files:\n  - name: sensor_file\n    default: config/sensor.param.yaml\n";
    write(
        &ws.join("base_pkg/Sensor.node.yaml"),
        &node("Sensor", "base_pkg").replace("param_files: []\n", param_files),
    );
    write(
        &ws.join("var_pkg/Sensor_a.node.yaml"),
        &format!(
            "{FORMAT}\nname: Sensor_a.node\nbase: Sensor.node\noverride:\n\
             \x20 param_files:\n    - name: extra_file\n      default: config/extra.param.yaml\n"
        ),
    );
    let components = "components:\n  - name: cam\n    entity: Sensor_a.node\n    compute_unit: main_ecu\n";
    write(
        &ws.join("robot_pkg/Robot.system.yaml"),
        &system("Robot", &format!("{components}connections: []\n")),
    );

    write(
        &ws.join("workspace.yaml"),
        "workspace:\n  - provider: dummy\n    resolution: source\n",
    );
    let options = RunOptions {
        strict: true,
        workspace_yaml: Some(ws.join("workspace.yaml").to_str().expect("path").to_string()),
        ..Default::default()
    };
    let run = build(&ws, "robot_pkg/Robot.system.yaml", &tmp, &options);
    assert_eq!(
        parameters(&run.structure("default"), "/cam"),
        integers(&[("sensor", 1), ("extra", 1)])
    );
    let mut launchers = files_below(&run.launcher_dir("default"));
    launchers.retain(|path| path.to_str().is_some_and(|path| path.ends_with(".launch.xml")));
    let launching = launchers
        .iter()
        .filter(|path| read_text(path).contains(r#"<node pkg="base_pkg" exec="sensor_node""#));
    assert_eq!(launching.count(), 1);
    let script = read_text(&run.exports_dir().join("build_scripts/default/build_main_ecu.sh"));
    assert!(script.contains("base_pkg") && !script.contains("var_pkg"));
    let export = unit_packages(&run);
    let units = export.at("modes").at("default").at("compute_units");
    assert_eq!(*units.at("main_ecu").at("run"), literal(r#"["base_pkg"]"#));
}

/// `Tune.parameter_set` in base_pkg sets `a` and in mid_pkg sets `b`; the system of each lists it bare.
///
/// robot_pkg, the deployment package, declares neither.
fn tuned_workspace(tmp: &TempDir) -> PathBuf {
    let ws = tmp.root().join("ws");
    write(
        &ws.join("node_pkg/Sensor.node.yaml"),
        &node_with("Sensor", "node_pkg", AB_VALUES),
    );
    write(
        &ws.join("node_pkg/Unit.module.yaml"),
        &format!(
            "{FORMAT}\nname: Unit.module\ninstances:\n  - name: sensor\n    entity: Sensor.node\n\
             subscribers: []\npublishers: []\nconnections: []\n"
        ),
    );
    write(
        &ws.join("base_pkg/Tune.parameter_set.yaml"),
        &parameter_set("Tune", &[("/cam/sensor", "a", 1), ("/rear/sensor", "a", 1)]),
    );
    write(
        &ws.join("mid_pkg/Tune.parameter_set.yaml"),
        &parameter_set("Tune", &[("/cam/sensor", "b", 2), ("/rear/sensor", "b", 2)]),
    );
    let component = |name: &str| format!("  - name: {name}\n    entity: Unit.module\n    compute_unit: main_ecu\n");
    let components = component("cam") + &component("rear");
    let modes = "modes:\n  - name: default\n    default: true\n  - name: sim\n";
    write(
        &ws.join("base_pkg/Base.system.yaml"),
        &system(
            "Base",
            &format!("{modes}parameter_sets:\n  - Tune.parameter_set\ncomponents:\n{components}connections: []\n"),
        ),
    );
    write(
        &ws.join("mid_pkg/Mid.system.yaml"),
        &system(
            "Mid",
            "base: Base.system\noverride:\n  parameter_sets:\n    - Tune.parameter_set\n",
        ),
    );
    std::fs::create_dir(ws.join("robot_pkg")).expect("deployment package");
    ws
}

#[test]
fn test_same_named_parameter_sets_of_base_and_variant_both_apply() {
    let tmp = TempDir::new("same_named_parameter_sets_of_base_and_variant_both_apply");
    let ws = tuned_workspace(&tmp);
    let run = build(&ws, "mid_pkg/Mid.system.yaml", &tmp, &package("robot_pkg"));
    assert_eq!(
        parameters(&run.structure("default"), "/cam/sensor"),
        integers(&[("a", 1), ("b", 2)])
    );
}

#[test]
fn test_mode_block_lists_the_parameter_set_its_base_lists() {
    let tmp = TempDir::new("mode_block_lists_the_parameter_set_its_base_lists");
    let ws = tuned_workspace(&tmp);
    write(
        &ws.join("mid_pkg/Mid.system.yaml"),
        &system(
            "Mid",
            "base: Base.system\noverride:\n  sim:\n    override:\n      parameter_sets:\n        - Tune.parameter_set\n",
        ),
    );
    let run = build(&ws, "mid_pkg/Mid.system.yaml", &tmp, &package("robot_pkg"));
    assert_eq!(
        parameters(&run.structure("default"), "/cam/sensor"),
        integers(&[("a", 1), ("b", 0)])
    );
    assert_eq!(
        parameters(&run.structure("sim"), "/cam/sensor"),
        integers(&[("a", 1), ("b", 2)])
    );
}

#[test]
fn test_removed_and_relisted_parameter_set_is_the_one_of_the_variant() {
    let tmp = TempDir::new("removed_and_relisted_parameter_set_is_the_one_of_the_variant");
    let ws = tuned_workspace(&tmp);
    write(
        &ws.join("mid_pkg/Mid.system.yaml"),
        &system(
            "Mid",
            concat!(
                "base: Base.system\nremove:\n  parameter_sets:\n    - Tune.parameter_set\n",
                "override:\n  parameter_sets:\n    - Tune.parameter_set\n",
            ),
        ),
    );
    let run = build(&ws, "mid_pkg/Mid.system.yaml", &tmp, &package("robot_pkg"));
    assert_eq!(
        parameters(&run.structure("default"), "/cam/sensor"),
        integers(&[("a", 0), ("b", 2)])
    );
}

#[test]
fn test_component_subsystem_keeps_same_named_parameter_sets_apart() {
    let tmp = TempDir::new("component_subsystem_keeps_same_named_parameter_sets_apart");
    let ws = tuned_workspace(&tmp);
    let run = build(&ws, "mid_pkg/Mid.system.yaml", &tmp, &package("robot_pkg"));

    let subsystem_dir = run.exports_dir().join("subsystem").join("default");
    let subsystem = load_yaml(&subsystem_dir.join("cam.subsystem.yaml"));
    let names = subsystem.at("instance").at("parameter_sets").texts();
    assert_eq!(
        names,
        ["Tune_cam_default.parameter_set", "Tune_cam_default_2.parameter_set"]
    );
    let mut values = BTreeMap::new();
    for name in &names {
        let file_name = format!("{name}.yaml");
        let mut paths = files_below(&subsystem_dir);
        paths.retain(|path| path.file_name().is_some_and(|found| found == file_name.as_str()));
        assert_eq!(paths.len(), 1, "{paths:?}");
        for entry in load_yaml(&paths[0]).at("parameters").list() {
            for value in entry.at("param_values").list() {
                values.insert(value.at("name").text().to_string(), value.at("value").clone());
            }
        }
    }
    assert_eq!(values, integers(&[("a", 1), ("b", 2)]));
}

/// A parameter set reaching no node, and the global parameter and variable files of the system.
#[test]
fn test_design_packages_hold_every_file_the_build_reads() {
    let tmp = TempDir::new("design_packages_hold_every_file_the_build_reads");
    let ws = tuned_workspace(&tmp);
    write(
        &ws.join("idle_pkg/Idle.parameter_set.yaml"),
        &parameter_set("Idle", &[("/absent", "a", 1)]),
    );
    for package in ["global_pkg", "variable_pkg"] {
        write(
            &ws.join(package).join("config/values.param.yaml"),
            "/**:\n  ros__parameters:\n    speed: 1.0\n",
        );
    }
    write(
        &ws.join("robot_pkg/Robot.system.yaml"),
        &system(
            "Robot",
            concat!(
                "base: Base.system\noverride:\n  parameter_sets:\n    - Idle.parameter_set\n",
                "  variable_files:\n    - name: vehicle\n",
                "      value: $(find-pkg-share variable_pkg)/config/values.param.yaml\n",
                "  global_parameters:\n    param_files:\n",
                "      - $(find-pkg-share global_pkg)/config/values.param.yaml\n",
            ),
        ),
    );
    let run = build(&ws, "robot_pkg/Robot.system.yaml", &tmp, &RunOptions::default());
    let export = unit_packages(&run);
    for mode in ["default", "sim"] {
        assert_eq!(
            *export.at("modes").at(mode).at("design"),
            literal(r#"["base_pkg", "global_pkg", "idle_pkg", "node_pkg", "robot_pkg", "variable_pkg"]"#),
            "{mode}"
        );
    }
}
