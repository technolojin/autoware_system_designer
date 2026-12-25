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

//! `awsd collect` run as a package build runs it: which packages of a workspace it scans and maps.
#![cfg(unix)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use awsd_base::yaml::{self, Flavor};
use awsd_base::Value;

const SYSTEM: &str = "\
autoware_system_design_format: 0.3.0
name: Tiny.system
modes:
  - name: default
    description: Default mode
    default: true
components:
  - name: demo
    entity: Demo.node
    compute_unit: main_ecu
connections: []
";

const NODE: &str = "\
autoware_system_design_format: 0.3.0
name: Demo.node
package:
  name: pkg_src
  provider: dummy
launch:
  plugin: dummy::Demo
subscribers: []
publishers: []
param_files: []
param_values: []
processes: []
";

/// A directory of its own for one test, emptied when the test starts.
fn test_dir(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("path_utils").join(name);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn text(path: &Path) -> String {
    path.to_str().unwrap().to_string()
}

fn realpath(path: &Path) -> String {
    text(&path.canonicalize().unwrap())
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn write_package(package_dir: &Path, name: &str) {
    write(
        &package_dir.join("package.xml"),
        &format!("<package><name>{name}</name></package>"),
    );
}

/// The system `Tiny` of the node `Demo` in a design directory.
fn write_system(design_dir: &Path) -> PathBuf {
    let path = design_dir.join("Tiny.system.yaml");
    write(&path, SYSTEM);
    path
}

fn index_package(prefix: &Path, name: &str) {
    let index_dir = prefix.join("share/ament_index/resource_index/packages");
    write(&index_dir.join(name), "");
    std::fs::create_dir_all(prefix.join("share").join(name)).unwrap();
}

fn load(path: &Path) -> Value {
    let content = std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    yaml::load(&content, Flavor::Safe).unwrap()
}

/// Runs the collector for a deploying package and gives the package map it writes. The prefix path of ament is
/// the given underlay, or unset.
fn run_collector(
    out: &Path,
    deploying: &Path,
    install_prefix: &Path,
    extra: &[&str],
    underlay: Option<&Path>,
) -> Value {
    let mut command = Command::new(env!("CARGO_BIN_EXE_awsd"));
    command
        .arg("collect")
        .args([deploying, out, install_prefix])
        .args(extra);
    command.env_remove("AUTOWARE_SYSTEM_DESIGNER_WORKSPACE_ROOT");
    command.env_remove("AUTOWARE_SYSTEM_DESIGNER_SOURCE_ROOT");
    match underlay {
        Some(underlay) => command.env("AMENT_PREFIX_PATH", underlay),
        None => command.env_remove("AMENT_PREFIX_PATH"),
    };
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    load(&out.join("_package_map.yaml"))
}

fn names(map: &Value) -> BTreeSet<String> {
    map.as_map()
        .unwrap()
        .keys()
        .map(|key| key.as_str().unwrap().to_string())
        .collect()
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| name.to_string()).collect()
}

fn mapping(entries: &[(&str, String)]) -> Value {
    Value::Map(entries.iter().map(|(name, path)| (*name, path.as_str())).collect())
}

#[test]
fn test_collector_scans_the_deploying_package_outside_the_source_root() {
    let tmp_path = test_dir("deploying_package_outside_the_source_root");
    let ws = tmp_path.join("ws");
    for marker in ["build", "install"] {
        std::fs::create_dir_all(ws.join(marker)).unwrap();
    }
    write_package(&ws.join("src/pkg_src"), "pkg_src");
    write(&ws.join("src/pkg_src/Demo.node.yaml"), NODE);
    let deploying = ws.join("launcher/pkg_launcher");
    write_package(&deploying, "pkg_launcher");
    let system = write_system(&deploying.join("design"));

    let out = tmp_path.join("manifests");
    let data = run_collector(
        &out,
        &deploying,
        &ws.join("install"),
        &["--package-map-mode", "source"],
        None,
    );

    let manifest = load(&out.join("pkg_launcher.yaml"));
    let paths: Vec<&str> = manifest
        .get("deploy_config_files")
        .unwrap()
        .items()
        .iter()
        .map(|entry| entry.get_str("path").unwrap())
        .collect();
    assert_eq!(paths, [realpath(&system)]);
    assert_eq!(
        names(data.get("package_map").unwrap()),
        set(&["pkg_src", "pkg_launcher"])
    );
    assert!(out.join("pkg_src.yaml").is_file());
}

/// Deploying package in a non-src workspace layer, with packages in, beside and outside the scope.
struct ScopedWorkspace {
    ws: PathBuf,
    install: PathBuf,
    deploying: PathBuf,
    underlay: PathBuf,
}

fn scoped_workspace(tmp_path: &Path) -> ScopedWorkspace {
    let ws = tmp_path.join("ws");
    let install = ws.join("install");
    std::fs::create_dir_all(ws.join("build")).unwrap();
    write_package(&ws.join("src/pkg_src"), "pkg_src");
    let deploying = ws.join("launcher/pkg_launcher");
    write_package(&deploying, "pkg_launcher");
    write_system(&deploying.join("design"));
    write_package(&ws.join("launcher/vehicle/pkg_vehicle"), "pkg_vehicle");
    // Another workspace layer and an underlay, both outside the scope; only known by their install.
    write_package(&ws.join("other/pkg_other"), "pkg_other");
    index_package(&install.join("pkg_other"), "pkg_other");
    index_package(&install.join("pkg_launcher"), "pkg_launcher");
    let underlay = tmp_path.join("underlay");
    index_package(&underlay, "pkg_underlay");
    index_package(&underlay, "pkg_src");
    ScopedWorkspace {
        ws,
        install,
        deploying,
        underlay,
    }
}

#[test]
fn test_collector_scope_is_the_package_its_workspace_layer_and_src() {
    let tmp_path = test_dir("scope_is_the_package_its_workspace_layer_and_src");
    let ws = scoped_workspace(&tmp_path);

    let prefix = ws.install.join("pkg_launcher");
    let data = run_collector(
        &tmp_path.join("manifests"),
        &ws.deploying,
        &prefix,
        &[],
        Some(&ws.underlay),
    );

    let share = |name: &str| text(&ws.install.join(name).join("share").join(name));
    assert_eq!(
        data.get("package_map").unwrap(),
        &mapping(&[
            ("pkg_launcher", share("pkg_launcher")),
            ("pkg_vehicle", share("pkg_vehicle")),
            ("pkg_src", share("pkg_src")),
        ])
    );
    assert_eq!(
        data.get("source_map").unwrap(),
        &mapping(&[
            ("pkg_launcher", realpath(&ws.deploying)),
            ("pkg_vehicle", realpath(&ws.ws.join("launcher/vehicle/pkg_vehicle"))),
            ("pkg_src", realpath(&ws.ws.join("src/pkg_src"))),
        ])
    );
}

#[test]
fn test_collector_scope_follows_the_given_workspace_root() {
    let tmp_path = test_dir("scope_follows_the_given_workspace_root");
    let ws = scoped_workspace(&tmp_path);
    // Without build/install markers the layer is only known through the given root.
    std::fs::remove_dir(ws.ws.join("build")).unwrap();

    let data = run_collector(
        &tmp_path.join("manifests"),
        &ws.deploying,
        &tmp_path.join("elsewhere/pkg_launcher"),
        &["--workspace-root", &text(&ws.ws)],
        None,
    );

    assert_eq!(
        names(data.get("package_map").unwrap()),
        set(&["pkg_launcher", "pkg_vehicle", "pkg_src"])
    );
}

/// colcon run from another directory: the root that CMake derives from the build tree holds no sources.
#[test]
fn test_collector_ignores_a_workspace_root_that_does_not_hold_the_package() {
    let tmp_path = test_dir("ignores_a_workspace_root_that_does_not_hold_the_package");
    let sources = tmp_path.join("autoware/src/core");
    let deploying = sources.join("demo/pkg_systems");
    write_package(&deploying, "pkg_systems");
    write_system(&deploying.join("design"));
    write_package(&sources.join("demo/pkg_nodes"), "pkg_nodes");
    let build_cwd = tmp_path.join("home");
    std::fs::create_dir_all(build_cwd.join("build")).unwrap();

    let data = run_collector(
        &tmp_path.join("manifests"),
        &deploying,
        &tmp_path.join("install/pkg_systems"),
        &["--workspace-root", &text(&build_cwd)],
        None,
    );

    assert_eq!(
        names(data.get("package_map").unwrap()),
        set(&["pkg_systems", "pkg_nodes"])
    );
}

#[test]
fn test_collector_keeps_a_workspace_root_that_holds_a_symlinked_package() {
    let tmp_path = test_dir("keeps_a_workspace_root_that_holds_a_symlinked_package");
    let ws = tmp_path.join("ws");
    let target = tmp_path.join("external/pkg_linked");
    write_package(&target, "pkg_linked");
    write_system(&target.join("design"));
    write_package(&ws.join("src/pkg_nodes"), "pkg_nodes");
    std::os::unix::fs::symlink(&target, ws.join("src/pkg_linked")).unwrap();

    let data = run_collector(
        &tmp_path.join("manifests"),
        &ws.join("src/pkg_linked"),
        &tmp_path.join("install/pkg_linked"),
        &["--workspace-root", &text(&ws)],
        None,
    );

    assert_eq!(
        names(data.get("package_map").unwrap()),
        set(&["pkg_linked", "pkg_nodes"])
    );
}

#[test]
fn test_collector_maps_installed_packages_outside_the_scope_on_request() {
    let tmp_path = test_dir("maps_installed_packages_outside_the_scope_on_request");
    let ws = scoped_workspace(&tmp_path);

    let prefix = ws.install.join("pkg_launcher");
    let extra = ["--include-installed"];
    let data = run_collector(
        &tmp_path.join("manifests"),
        &ws.deploying,
        &prefix,
        &extra,
        Some(&ws.underlay),
    );

    let package_map = data.get("package_map").unwrap();
    let share = |prefix: &Path, name: &str| text(&prefix.join("share").join(name));
    assert_eq!(
        package_map.get_str("pkg_other"),
        Some(share(&ws.install.join("pkg_other"), "pkg_other").as_str())
    );
    assert_eq!(
        package_map.get_str("pkg_underlay"),
        Some(share(&ws.underlay, "pkg_underlay").as_str())
    );
    // A workspace package keeps its workspace install over an underlay of the same name.
    assert_eq!(
        package_map.get_str("pkg_src"),
        Some(share(&ws.install.join("pkg_src"), "pkg_src").as_str())
    );
    // Installed packages carry no source directory.
    assert!(data.get("source_map").unwrap().get("pkg_other").is_none());
}

#[test]
fn test_collector_source_mode_ignores_installed_packages() {
    let tmp_path = test_dir("source_mode_ignores_installed_packages");
    let ws = tmp_path.join("ws");
    std::fs::create_dir_all(ws.join("build")).unwrap();
    std::fs::create_dir_all(ws.join("install")).unwrap();
    let deploying = ws.join("src/pkg_launcher");
    write_package(&deploying, "pkg_launcher");
    write_system(&deploying.join("design"));
    let underlay = tmp_path.join("underlay");
    index_package(&underlay, "pkg_underlay");

    let out = tmp_path.join("manifests");
    let extra = ["--package-map-mode", "source"];
    let data = run_collector(&out, &deploying, &ws.join("install"), &extra, Some(&underlay));

    assert_eq!(names(data.get("package_map").unwrap()), set(&["pkg_launcher"]));
}
