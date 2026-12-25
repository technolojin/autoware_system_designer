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

//! `awsd node-launcher` on a variant of a node: the launcher is the one of the node its base declares.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

const NODE: &str = "\
autoware_system_design_format: 0.4.0
name: Probe.node
description: Node with parameter files and typed values.
package:
  name: nl_pkg
  provider: dummy
launch:
  plugin: nl::Probe
  executable: probe_node
  node_output: screen
subscribers: []
publishers: []
param_files:
  - name: probe_param_path
    default: config/probe.param.yaml
  - name: literal_param_path
    default: config/literal.param.yaml
    allow_substs: false
param_values:
  - name: enabled
    type: bool
    default: true
  - name: gain
    type: double
    default: 1.0e-5
  - name: serial
    type: string
    default: \"012\"
  - name: scales
    type: double_array
    default: [1.0, 2.5]
processes: []
";

const VARIANT: &str = "\
autoware_system_design_format: 0.4.0
name: Probe_fast.node
base: {base}
override:
  param_files:
    - name: fast_param_path
      default: config/fast.param.yaml
  param_values:
    - name: gain
      type: double
      default: 2.0
";

/// A directory of its own for one test, emptied when the test starts.
fn test_dir(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("node_launcher").join(name);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn variant(base: &str) -> String {
    VARIANT.replace("{base}", base)
}

/// Writes a node design into the design directory of a package, with the manifest of the package.
fn package_design(package_dir: &Path, name: &str, content: &str) -> PathBuf {
    std::fs::create_dir_all(package_dir.join("design")).unwrap();
    let package = package_dir.file_name().unwrap().to_str().unwrap();
    std::fs::write(
        package_dir.join("package.xml"),
        format!("<package><name>{package}</name></package>"),
    )
    .unwrap();
    let design = package_dir.join("design").join(format!("{name}.node.yaml"));
    std::fs::write(&design, content).unwrap();
    design
}

/// Runs the command on design files with the workspace `<tmp>/ws`, writing into `<tmp>/launch`: its exit code
/// and everything it prints.
fn generate(tmp_path: &Path, designs: &[PathBuf]) -> (Option<i32>, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_awsd"))
        .arg("node-launcher")
        .args(designs)
        .arg(tmp_path.join("launch"))
        .arg("--workspace-root")
        .arg(tmp_path.join("ws"))
        .env_remove("AMENT_PREFIX_PATH")
        .env_remove("AUTOWARE_SYSTEM_DESIGNER_WORKSPACE_ROOT")
        .env_remove("AUTOWARE_SYSTEM_DESIGNER_SOURCE_ROOT")
        .output()
        .unwrap();
    let printed = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
    (output.status.code(), printed)
}

/// Package and executable of a launched node.
type Launched = (Option<String>, Option<String>);

/// Package and executable of the node a launch file launches, and the default of each of its arguments.
fn launcher(path: &Path) -> (Launched, BTreeMap<String, Option<String>>) {
    let content = std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let document = roxmltree::Document::parse(&content).unwrap();
    let root = document.root_element();
    let children = |tag: &'static str| root.children().filter(move |child| child.has_tag_name(tag));
    let node = children("node").next().unwrap();
    let attribute = |name: &str| node.attribute(name).map(str::to_string);
    let arguments = children("arg")
        .map(|arg| {
            let default = arg.attribute("default").map(str::to_string);
            (arg.attribute("name").unwrap().to_string(), default)
        })
        .collect();
    ((attribute("pkg"), attribute("exec")), arguments)
}

fn probe_node() -> Launched {
    (Some("nl_pkg".to_string()), Some("probe_node".to_string()))
}

fn launch_files(tmp_path: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(tmp_path.join("launch"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_str().unwrap().to_string())
        .collect();
    names.sort();
    names
}

#[test]
fn test_variant_launches_the_node_of_its_base() {
    for base in ["Probe.node", "nl_pkg/Probe.node"] {
        for variant_package in ["nl_pkg", "variant_pkg"] {
            let tmp_path = test_dir(&format!("base_{}_{variant_package}", base.replace('/', "_")));
            let src = tmp_path.join("ws/src");
            let probe = package_design(&src.join("nl_pkg"), "Probe", NODE);
            let fast = package_design(&src.join(variant_package), "Probe_fast", &variant(base));
            let own: Vec<PathBuf> = [probe, fast]
                .into_iter()
                .filter(|path| path.parent().unwrap().parent().unwrap().file_name().unwrap() == variant_package)
                .collect();

            let (code, printed) = generate(&tmp_path, &own);
            assert_eq!(code, Some(0), "{printed}");
            let (node, args) = launcher(&tmp_path.join("launch/probe_fast.launch.xml"));
            let default = |name: &str| args[name].as_deref();
            assert_eq!(node, probe_node());
            assert_eq!(
                default("probe_param_path"),
                Some("$(find-pkg-share nl_pkg)/config/probe.param.yaml")
            );
            assert_eq!(
                default("fast_param_path"),
                Some("$(find-pkg-share nl_pkg)/config/fast.param.yaml")
            );
            assert_eq!((default("gain"), default("serial")), (Some("2.0"), Some("012")));
        }
    }
}

#[test]
fn test_variant_in_a_linked_package_finds_its_base_in_the_workspace() {
    let tmp_path = test_dir("variant_in_a_linked_package");
    let src = tmp_path.join("ws/src");
    package_design(&src.join("nl_pkg"), "Probe", NODE);
    package_design(
        &tmp_path.join("elsewhere/variant_pkg"),
        "Probe_fast",
        &variant("Probe.node"),
    );
    std::os::unix::fs::symlink(tmp_path.join("elsewhere/variant_pkg"), src.join("variant_pkg")).unwrap();

    let design = src.join("variant_pkg/design/Probe_fast.node.yaml");
    let (code, printed) = generate(&tmp_path, &[design]);
    assert_eq!(code, Some(0), "{printed}");
    let (node, _) = launcher(&tmp_path.join("launch/probe_fast.launch.xml"));
    assert_eq!(node, probe_node());
}

#[test]
fn test_variant_without_a_known_base_is_skipped() {
    let tmp_path = test_dir("variant_without_a_known_base");
    let package_dir = tmp_path.join("ws/src/variant_pkg");
    let designs = [
        package_design(&package_dir, "Probe_fast", &variant("Absent.node")),
        package_design(&package_dir, "Probe", NODE),
    ];
    let (code, printed) = generate(&tmp_path, &designs);
    assert_eq!(code, Some(0), "{printed}");
    assert_eq!(launch_files(&tmp_path), ["probe.launch.xml"]);
    assert!(
        printed.contains("The base of Probe_fast.node is not found: Absent.node"),
        "{printed}"
    );
}

#[test]
fn test_variant_of_a_name_its_package_extends_fails_and_the_extension_launches_the_original() {
    let tmp_path = test_dir("variant_of_a_name_its_package_extends");
    let src = tmp_path.join("ws/src");
    package_design(&src.join("nl_pkg"), "Probe", NODE);
    let fast = variant("Probe.node");
    let designs = [
        package_design(&src.join("variant_pkg"), "Probe_fast", &fast),
        package_design(
            &src.join("variant_pkg"),
            "Probe",
            &fast.replace("name: Probe_fast", "name: Probe"),
        ),
    ];

    let (code, printed) = generate(&tmp_path, &designs);
    assert_eq!(code, Some(1), "{printed}");
    assert!(
        printed.contains("The base of Probe_fast.node is itself a variant: Probe.node"),
        "{printed}"
    );
    let xml_files: Vec<String> = launch_files(&tmp_path)
        .into_iter()
        .filter(|name| name.ends_with(".xml"))
        .collect();
    assert_eq!(xml_files, ["probe.launch.xml"]);
    let (node, _) = launcher(&tmp_path.join("launch/probe.launch.xml"));
    assert_eq!(node, probe_node());
}

#[test]
fn test_variant_of_a_variant_has_no_launcher_and_fails() {
    let tmp_path = test_dir("variant_of_a_variant");
    let package_dir = tmp_path.join("ws/src/nl_pkg");
    package_design(&package_dir, "Probe", NODE);
    package_design(&package_dir, "Probe_fast", &variant("Probe.node"));
    let chained_text = variant("Probe_fast.node").replace("name: Probe_fast.node", "name: Probe_faster.node");
    let chained = package_design(&package_dir, "Probe_faster", &chained_text);
    let (code, printed) = generate(&tmp_path, &[chained]);
    assert_eq!(code, Some(1), "{printed}");
    assert!(
        printed.contains("The base of Probe_faster.node is itself a variant: Probe_fast.node"),
        "{printed}"
    );
}
