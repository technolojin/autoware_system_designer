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

//! Scope of the references of a design: what the front end and the registry decide of it.
//!
//! The cases are the ones of the build tests of the reference scope, as far as the front end goes: the system a
//! target resolves to and the lookups the builder makes for its components, each from the package of the system.

mod common;

use std::path::Path;
use std::rc::Rc;

use awsd_base::{format_source, ErrorKind, Result, SourceLocation};
use awsd_model::model::config::Config;

use common::front_end::FrontEnd;
use common::{run_front_end, text, write, TempDir};

const FORMAT: &str = "autoware_system_design_format: 0.4.0\n";

fn node(name: &str, package: &str) -> String {
    format!(
        "{FORMAT}\nname: {name}.node\npackage:\n  name: {package}\n  provider: dummy\nlaunch:\n  plugin: \
         dummy::{name}\n  executable: {}_node\nsubscribers: []\npublishers: []\nparam_files: []\nparam_values: \
         []\nprocesses: []\n",
        name.to_lowercase()
    )
}

fn system(name: &str, body: &str) -> String {
    format!("{FORMAT}\nname: {name}.system\n{body}")
}

fn robot(entity: &str) -> String {
    system(
        "Robot",
        &format!("components:\n  - name: cam\n    entity: {entity}\n    compute_unit: main_ecu\nconnections: []\n"),
    )
}

fn variant(name: &str, base: &str) -> String {
    format!("{FORMAT}\nname: {name}.node\nbase: {base}\n")
}

/// The front end on the system of `robot_pkg`, then the lookup of the entity of its component.
fn component_node(ws: &Path, tmp: &TempDir) -> (FrontEnd, Result<Rc<Config>>) {
    let (front_end, result) = run_front_end(ws, "robot_pkg/Robot.system.yaml", tmp.path(), None);
    result.unwrap();
    let found = {
        let system = front_end.system_config.as_ref().unwrap();
        let registry = front_end.registry.as_ref().unwrap();
        assert_eq!(registry.deployment_package_name().as_deref(), Some("robot_pkg"));
        let entity = system.components().unwrap()[0].entity.clone().unwrap();
        registry.get_node(&entity, system.package.as_deref())
    };
    (front_end, found)
}

fn used_duplicates(front_end: &FrontEnd) -> Vec<String> {
    let registry = front_end.registry.as_ref().unwrap();
    registry
        .used_duplicates()
        .iter()
        .map(|group| group.full_name.clone())
        .collect()
}

/// Robot.system in robot_pkg extends Base.system of base_pkg.
fn base_package_workspace(tmp: &TempDir) -> std::path::PathBuf {
    let ws = tmp.join("ws");
    write(&ws.join("node_pkg/Driver.node.yaml"), &node("Driver", "node_pkg"));
    write(
        &ws.join("base_pkg/Base.system.yaml"),
        &format!(
            "{FORMAT}\nname: Base.system\narguments:\n  - name: model\nmodes:\n  - name: default\n    \
             default: true\ncomponents:\n  - name: driver\n    entity: Driver.node\n    compute_unit: \
             main_ecu\nconnections: []\n"
        ),
    );
    write(
        &ws.join("robot_pkg/Robot.system.yaml"),
        &format!("{FORMAT}\nname: Robot.system\nbase: Base.system\n"),
    );
    write(
        &ws.join("robot_pkg/deployment/robot.deployments.yaml"),
        "base: Robot.system\ndeploy_list:\n  - name: robot_a\n    arguments:\n      - name: model\n        value: \
         robot_a\n",
    );
    ws
}

#[test]
fn a_deployments_table_resolves_the_variant_of_its_package_onto_the_base_of_another() {
    let tmp = TempDir::new("table_resolves");
    let ws = base_package_workspace(&tmp);
    let (front_end, result) = run_front_end(&ws, "robot_pkg/deployment/robot.deployments.yaml", tmp.path(), None);
    result.unwrap();
    let system = front_end.system_config.unwrap();
    let registry = front_end.registry.unwrap();
    assert_eq!(system.full_name, "Robot.system");
    assert_eq!(system.package.as_deref(), Some("robot_pkg"));
    assert_eq!(system.components().unwrap()[0].entity.as_deref(), Some("Driver.node"));
    // The component is declared by the package of the base.
    assert_eq!(
        system.declaring_package("components", &"driver".into()).as_deref(),
        Some("base_pkg")
    );
    assert_eq!(
        registry.recorded_files(),
        [
            text(&ws.join("base_pkg/Base.system.yaml")),
            text(&ws.join("robot_pkg/Robot.system.yaml"))
        ]
    );
    let target = front_end.target.unwrap();
    assert_eq!(target.deploy_list.len(), 1);
    assert_eq!(
        target.file_path,
        Some(text(&ws.join("robot_pkg/deployment/robot.deployments.yaml")))
    );
}

#[test]
fn test_deployments_table_deploys_a_system_of_its_own_package() {
    let tmp = TempDir::new("table_own_package");
    let ws = base_package_workspace(&tmp);
    let table = ws.join("robot_pkg/deployment/robot.deployments.yaml");
    write(&table, "base: Base.system\ndeploy_list:\n  - name: robot_a\n");
    let (_, result) = run_front_end(&ws, "robot_pkg/deployment/robot.deployments.yaml", tmp.path(), None);
    let error = result.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Validation);
    assert_eq!(
        error.message,
        format!(
            "Deployments table {} deploys system 'Base', which its package 'robot_pkg' does not declare (declared by \
             ['base_pkg']); a deployments table deploys a system of its own package",
            text(&table)
        )
    );
}

#[test]
fn test_variant_naming_its_base_like_itself_extends_the_other_definition() {
    let tmp = TempDir::new("base_like_itself");
    let ws = tmp.join("ws");
    write(&ws.join("base_pkg/Sensor.node.yaml"), &node("Sensor", "base_pkg"));
    write(
        &ws.join("var_pkg/Sensor.node.yaml"),
        &format!("{FORMAT}\nname: Sensor.node\nbase: Sensor.node\noverride: {{}}\n"),
    );
    write(&ws.join("robot_pkg/Robot.system.yaml"), &robot("var_pkg/Sensor.node"));

    let (front_end, found) = component_node(&ws, &tmp);
    let found = found.unwrap();
    assert_eq!(found.as_node().unwrap().package_name.as_deref(), Some("base_pkg"));
    assert_eq!(found.package.as_deref(), Some("var_pkg"));
    assert!(used_duplicates(&front_end).is_empty());
    let registry = front_end.registry.unwrap();
    assert!(registry
        .recorded_files()
        .contains(&text(&ws.join("base_pkg/Sensor.node.yaml"))));
}

#[test]
fn test_ambiguous_base_named_like_its_variant_is_a_used_duplicate() {
    let tmp = TempDir::new("ambiguous_base");
    let ws = tmp.join("ws");
    write(&ws.join("base_pkg/Sensor.node.yaml"), &node("Sensor", "base_pkg"));
    write(&ws.join("other_pkg/Sensor.node.yaml"), &node("Sensor", "other_pkg"));
    write(
        &ws.join("var_pkg/Sensor.node.yaml"),
        &format!("{FORMAT}\nname: Sensor.node\nbase: Sensor.node\noverride: {{}}\n"),
    );
    write(&ws.join("robot_pkg/Robot.system.yaml"), &robot("var_pkg/Sensor.node"));

    let (front_end, found) = component_node(&ws, &tmp);
    found.unwrap();
    assert_eq!(used_duplicates(&front_end), ["Sensor.node"]);
}

#[test]
fn test_variant_as_its_own_base_is_reported() {
    for base in ["A.system", "robot_pkg/A.system"] {
        let tmp = TempDir::new("own_base");
        let ws = tmp.join("ws");
        write(
            &ws.join("robot_pkg/A.system.yaml"),
            &system("A", &format!("base: {base}\n")),
        );
        let (_, result) = run_front_end(&ws, "robot_pkg/A.system.yaml", tmp.path(), None);
        let error = result.unwrap_err();
        assert_eq!(error.kind, ErrorKind::Validation);
        assert_eq!(error.message, "The base of A.system is the variant itself");
    }
}

#[test]
fn test_variant_of_a_variant_is_an_error() {
    let tmp = TempDir::new("variant_of_variant");
    let ws = tmp.join("ws");
    write(&ws.join("base_pkg/Sensor.node.yaml"), &node("Sensor", "base_pkg"));
    write(
        &ws.join("base_pkg/Sensor_a.node.yaml"),
        &variant("Sensor_a", "Sensor.node"),
    );
    write(
        &ws.join("var_pkg/Sensor_b.node.yaml"),
        &variant("Sensor_b", "Sensor_a.node"),
    );
    write(&ws.join("robot_pkg/Robot.system.yaml"), &robot("Sensor_a.node"));
    let (_, found) = component_node(&ws, &tmp);
    assert_eq!(
        found.unwrap().as_node().unwrap().package_name.as_deref(),
        Some("base_pkg")
    );

    let tmp = TempDir::new("variant_of_variant_error");
    let second = tmp.join("ws");
    common::copy_tree(&ws, &second);
    write(&second.join("robot_pkg/Robot.system.yaml"), &robot("Sensor_b.node"));
    let (_, found) = component_node(&second, &tmp);
    let error = found.unwrap_err();
    assert_eq!(error.kind, ErrorKind::NodeConfiguration);
    // The place is written as every source location is: relative to the workspace a path lies in, if it lies in one.
    let source = format_source(Some(&SourceLocation {
        file_path: Some(second.join("var_pkg/Sensor_b.node.yaml")),
        yaml_path: Some("/base".to_string()),
        line: Some(4),
        column: Some(7),
    }));
    assert_eq!(
        error.message,
        format!(
            "The base of Sensor_b.node is itself a variant: Sensor_a.node (base Sensor.node) at {}. An entity is \
             overridden once; name the original definition as the base{source}",
            text(&second.join("base_pkg/Sensor_a.node.yaml"))
        )
    );
}

#[test]
fn test_base_is_the_original_when_a_nearer_package_declares_a_variant_of_its_name() {
    for name in ["Sensor", "Sensor_fast"] {
        let tmp = TempDir::new("base_is_original");
        let ws = tmp.join("ws");
        let same_name = variant("Sensor", "Sensor.node");
        write(&ws.join("base_pkg/deep/Sensor.node.yaml"), &node("Sensor", "base_pkg"));
        write(&ws.join("kit_b/Sensor.node.yaml"), &same_name);
        write(
            &ws.join(format!("kit_a/{name}.node.yaml")),
            &same_name.replace("name: Sensor", &format!("name: {name}")),
        );
        write(
            &ws.join("robot_pkg/Robot.system.yaml"),
            &robot(&format!("kit_a/{name}.node")),
        );

        let (front_end, found) = component_node(&ws, &tmp);
        assert_eq!(
            found.unwrap().as_node().unwrap().package_name.as_deref(),
            Some("base_pkg")
        );
        assert!(used_duplicates(&front_end).is_empty());
    }
}

#[test]
fn test_base_naming_a_variant_in_scope_is_an_error() {
    for variant_package in ["kit_a", "robot_pkg"] {
        let tmp = TempDir::new("variant_in_scope");
        let ws = tmp.join("ws");
        write(&ws.join("base_pkg/deep/Sensor.node.yaml"), &node("Sensor", "base_pkg"));
        write(
            &ws.join(variant_package).join("Sensor.node.yaml"),
            &variant("Sensor", "Sensor.node"),
        );
        write(
            &ws.join("kit_a/Sensor_fast.node.yaml"),
            &variant("Sensor_fast", "Sensor.node"),
        );
        write(&ws.join("robot_pkg/Robot.system.yaml"), &robot("Sensor_fast.node"));

        let (_, found) = component_node(&ws, &tmp);
        let error = found.unwrap_err();
        assert_eq!(error.kind, ErrorKind::NodeConfiguration);
        assert!(
            error
                .message
                .starts_with("The base of Sensor_fast.node is itself a variant: Sensor.node (base Sensor.node) at "),
            "{}",
            error.message
        );
    }
}

/// The package of the variant declaring an original of the name does not change the definition named.
#[test]
fn test_base_naming_a_variant_of_the_deployment_package_is_an_error() {
    let stage = |tmp: &TempDir, base: &str| {
        let ws = tmp.join("ws");
        write(&ws.join("base_pkg/Sensor.node.yaml"), &node("Sensor", "base_pkg"));
        write(&ws.join("kit_a/deep/Sensor.node.yaml"), &node("Sensor", "kit_a"));
        write(
            &ws.join("kit_a/deep/Sensor_fast.node.yaml"),
            &variant("Sensor_fast", base),
        );
        write(
            &ws.join("robot_pkg/Sensor.node.yaml"),
            &variant("Sensor", "base_pkg/Sensor.node"),
        );
        write(&ws.join("robot_pkg/Robot.system.yaml"), &robot("Sensor_fast.node"));
        ws
    };

    let tmp = TempDir::new("variant_of_deployment_package");
    let ws = stage(&tmp, "Sensor.node");
    let (_, found) = component_node(&ws, &tmp);
    let error = found.unwrap_err();
    assert_eq!(error.kind, ErrorKind::NodeConfiguration);
    assert!(
        error
            .message
            .starts_with("The base of Sensor_fast.node is itself a variant: Sensor.node (base base_pkg/Sensor.node)"),
        "{}",
        error.message
    );

    let tmp = TempDir::new("qualified_base_of_deployment_package");
    let ws = stage(&tmp, "kit_a/Sensor.node");
    let (front_end, found) = component_node(&ws, &tmp);
    assert_eq!(found.unwrap().as_node().unwrap().package_name.as_deref(), Some("kit_a"));
    assert!(used_duplicates(&front_end).is_empty());
}
