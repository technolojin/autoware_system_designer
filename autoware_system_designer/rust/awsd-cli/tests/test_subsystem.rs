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

//! The `subsystem` command: the launch file and the parameter files of a subsystem, written into its package.
//!
//! The build of a subsystem target is tested with the builder (`awsd-build`), the reader of a subsystem file with
//! its module (`awsd-model`) and the plan of the parameter files with the generator (`awsd-generate`).

use std::path::{Path, PathBuf};
use std::process::Command;

/// A directory of its own for one test, emptied when the test starts.
fn test_dir(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("test_subsystem").join(name);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("directory of the test");
    path.canonicalize().expect("directory of the test")
}

fn copy_tree(source: &Path, destination: &Path) {
    std::fs::create_dir_all(destination).expect("directory of the copy");
    for entry in std::fs::read_dir(source).expect("fixture directory") {
        let entry = entry.expect("fixture entry");
        let target = destination.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("copy of a fixture file");
        }
    }
}

/// The names of the entries of a directory.
fn entries(directory: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(directory).expect("directory");
    entries
        .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
        .collect()
}

/// The names of the composable nodes a launch file loads into a container.
fn loaded_nodes(launch_file: &str) -> Vec<String> {
    let mut names = Vec::new();
    for load in launch_file.split("<load_composable_node").skip(1) {
        let load = load.split("</load_composable_node>").next().unwrap_or(load);
        for node in load.split("<composable_node").skip(1) {
            let attributes = node.split('>').next().unwrap_or(node);
            let name = attributes
                .split(" name=\"")
                .nth(1)
                .and_then(|rest| rest.split('"').next());
            names.extend(name.map(str::to_string));
        }
    }
    names
}

#[test]
fn test_generate_subsystem_script() {
    // A workspace nested under another 'src' directory.
    let tmp = test_dir("generate_subsystem_script");
    let package_dir = tmp.join("src").join("ws").join("src").join("pipeline_pkg");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test/fixtures/designs/subsystem/pipeline_pkg");
    copy_tree(&fixture, &package_dir);
    let subsystem_file = package_dir.join("design").join("pipeline.subsystem.yaml");
    let result = Command::new(env!("CARGO_BIN_EXE_awsd"))
        .arg("subsystem")
        .arg(&subsystem_file)
        .arg("--source-only")
        .output()
        .expect("run of awsd");
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let launch_file = std::fs::read_to_string(package_dir.join("launch").join("pipeline.launch.xml"));
    let nodes = loaded_nodes(&launch_file.expect("launch file"));
    assert!(nodes.iter().any(|name| name == "filter_primary"), "{nodes:?}");
    assert!(package_dir
        .join("exports/pipeline/config/perception/pipeline/filter_secondary.param.yaml")
        .is_file());
    // Only the parameter files of the export reach the package source.
    assert_eq!(entries(&package_dir.join("exports").join("pipeline")), ["config"]);
    assert!(!package_dir.join("config").join("pipeline").exists());
}
