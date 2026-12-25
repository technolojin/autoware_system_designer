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

//! The deprecation notice of `$(command ...)` values, as `awsd deploy` prints it on stderr.
//!
//! The notice is written to stderr itself, past the log records, so the build runs as a process here.

use std::path::{Path, PathBuf};
use std::process::Command;

/// A directory of its own for one test, emptied when the test starts.
fn test_dir(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("parameter_resolver_command")
        .join(name);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path.canonicalize().unwrap()
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// Copies the single node case into `<tmp>/ws` and writes the manifests of its package into `<tmp>/manifests`.
fn stage_single_node(tmp: &Path) -> (PathBuf, PathBuf) {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test/fixtures/designs/single_node/demo_pkg");
    let package = tmp.join("ws").join("demo_pkg");
    std::fs::create_dir_all(&package).unwrap();
    let mut entries = String::new();
    let mut designs: Vec<PathBuf> = std::fs::read_dir(fixture)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    designs.sort();
    for design in designs {
        let name = design.file_name().unwrap().to_str().unwrap();
        let copy = package.join(name);
        std::fs::copy(&design, &copy).unwrap();
        let design_type = name.rsplit('.').nth(1).unwrap();
        entries.push_str(&format!("- path: '{}'\n  type: {design_type}\n", text(&copy)));
    }
    let manifests = tmp.join("manifests");
    std::fs::create_dir_all(&manifests).unwrap();
    let manifest = format!("deploy_config_files:\n{entries}package_name: demo_pkg\n");
    std::fs::write(manifests.join("demo_pkg.yaml"), manifest).unwrap();
    let package_map = format!(
        "package_map:\n  demo_pkg: '{}'\nworkspace_root: '{}'\n",
        text(&package),
        text(tmp)
    );
    std::fs::write(manifests.join("_package_map.yaml"), package_map).unwrap();
    (package, manifests)
}

#[test]
fn test_build_names_each_command_value_once_on_stderr() {
    let tmp = test_dir("build_names_each_command_value_once_on_stderr");
    let (package, manifests) = stage_single_node(&tmp);
    let node_file = package.join("Talker.node.yaml");
    let content = std::fs::read_to_string(&node_file).unwrap();
    let marker = "param_values:\n";
    assert!(content.contains(marker));
    let added = format!(
        "{marker}  - name: robot_description\n    type: string\n    \
         default: $(command 'xacro $(find-pkg-share demo_pkg)/model.xacro')\n"
    );
    std::fs::write(&node_file, content.replacen(marker, &added, 1)).unwrap();

    // The warnings of the build go to stderr too, as they do where no logging is set up.
    let output = Command::new(env!("CARGO_BIN_EXE_awsd"))
        .args(["deploy", text(&package.join("Solo.system.yaml")), text(&manifests)])
        .arg(tmp.join("out"))
        .env("AUTOWARE_SYSTEM_DESIGNER_STRICT", "0")
        .env("AUTOWARE_SYSTEM_DESIGNER_PRINT_LEVEL", "WARNING")
        .env_remove("AUTOWARE_SYSTEM_DESIGNER_LOG_LEVEL")
        .env_remove("AUTOWARE_SYSTEM_DESIGNER_STAGE_SNAPSHOTS")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{err}");

    assert_eq!(err.matches("WARNING: $(command ...) is deprecated").count(), 1, "{err}");
    assert_eq!(err.matches("model.xacro").count(), 1, "{err}");
    assert!(err.contains("Talker.node.yaml"), "{err}");
}
