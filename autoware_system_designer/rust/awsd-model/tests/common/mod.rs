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

//! What the tests of the front end share: the front end itself and workspaces of design files to run it on.

#![allow(dead_code)]

pub mod front_end;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use awsd_base::Result;
use awsd_model::common::deployment_config::DeploymentConfig;
use indexmap::IndexMap;

use front_end::FrontEnd;

/// A directory of one test, removed when the test ends.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(test: &str) -> TempDir {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("frontend-{}-{count}-{test}", std::process::id());
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("temporary directory");
        TempDir(path.canonicalize().expect("temporary directory"))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn join(&self, relative: &str) -> PathBuf {
        self.0.join(relative)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Write a file, with the directories above it.
pub fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("directory");
    }
    std::fs::write(path, content).expect("file");
}

/// The fixture design workspaces of the Python test suite.
pub fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test/fixtures/designs")
}

pub fn copy_tree(source: &Path, destination: &Path) {
    std::fs::create_dir_all(destination).expect("directory");
    for entry in std::fs::read_dir(source).expect("directory").flatten() {
        let target = destination.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("copy");
        }
    }
}

/// Copy a fixture case into a temporary workspace so runs never touch the repository tree.
pub fn stage_case(case_name: &str, tmp_path: &Path) -> PathBuf {
    let workspace = tmp_path.join("ws");
    copy_tree(&fixtures_dir().join(case_name), &workspace);
    workspace
}

pub fn write_node(pkg_dir: &Path, name: &str, package: &str) -> PathBuf {
    let path = pkg_dir.join(format!("{name}.node.yaml"));
    write(
        &path,
        &format!(
            "autoware_system_design_format: 0.3.0\n\nname: {name}.node\n\npackage:\n  name: {package}\n  provider: \
             dummy\n\nlaunch:\n  plugin: dummy::{name}\n\nsubscribers: []\npublishers: []\nparam_files: \
             []\nparam_values: []\nprocesses: []\n"
        ),
    );
    path
}

pub fn write_system(pkg_dir: &Path, name: &str, node: &str) -> PathBuf {
    let path = pkg_dir.join(format!("{name}.system.yaml"));
    write(
        &path,
        &format!(
            "autoware_system_design_format: 0.3.0\n\nname: {name}.system\n\nmodes:\n  - name: default\n    \
             description: Default mode\n    default: true\n\ncomponents:\n  - name: demo\n    entity: {node}.node\n    \
             compute_unit: main_ecu\n\nconnections: []\n"
        ),
    );
    path
}

/// Two packages declaring the same node name; pkg_a also declares the system.
pub struct DuplicateWorkspace {
    pub root: PathBuf,
    pub pkg_a: PathBuf,
    pub pkg_b: PathBuf,
    pub node_a: String,
    pub node_b: String,
    pub system_a: String,
    pub file_paths: Vec<String>,
    pub file_package_map: IndexMap<String, String>,
}

pub fn duplicate_workspace(tmp_path: &Path) -> DuplicateWorkspace {
    let pkg_a = tmp_path.join("pkg_a");
    let pkg_b = tmp_path.join("pkg_b");
    let node_a = text(&write_node(&pkg_a, "Demo", "pkg_a"));
    let node_b = text(&write_node(&pkg_b, "Demo", "pkg_b"));
    let system_a = text(&write_system(&pkg_a, "Tiny", "Demo"));
    let mut file_package_map = IndexMap::new();
    file_package_map.insert(node_a.clone(), "pkg_a".to_string());
    file_package_map.insert(node_b.clone(), "pkg_b".to_string());
    file_package_map.insert(system_a.clone(), "pkg_a".to_string());
    DuplicateWorkspace {
        root: tmp_path.to_path_buf(),
        pkg_a,
        pkg_b,
        file_paths: vec![node_a.clone(), node_b.clone(), system_a.clone()],
        node_a,
        node_b,
        system_a,
        file_package_map,
    }
}

fn design_type(file_name: &str) -> Option<&'static str> {
    [
        (".node.yaml", "node"),
        (".module.yaml", "module"),
        (".system.yaml", "system"),
        (".parameter_set.yaml", "parameter_set"),
    ]
    .into_iter()
    .find(|(suffix, _)| file_name.ends_with(suffix))
    .map(|(_, design)| design)
}

fn yaml_files(directory: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).expect("directory").flatten() {
        let path = entry.path();
        if path.is_dir() {
            yaml_files(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "yaml") {
            found.push(path);
        }
    }
}

/// Fabricate the manifest tree the CMake collector produces.
///
/// Every immediate subdirectory of `workspace` is one design package. Paths are written absolute; the recorded
/// workspace root is the directory above the workspace.
pub fn write_manifests(workspace: &Path, manifest_dir: &Path) {
    std::fs::create_dir_all(manifest_dir).expect("directory");
    let mut packages: Vec<PathBuf> = std::fs::read_dir(workspace)
        .expect("workspace")
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    packages.sort();
    let mut package_map = String::from("package_map:\n");
    for package in &packages {
        let name = package.file_name().expect("name").to_string_lossy().into_owned();
        package_map.push_str(&format!("  {name}: '{}'\n", text(package)));
        let mut files = Vec::new();
        yaml_files(package, &mut files);
        files.sort();
        let mut manifest = String::from("deploy_config_files:");
        let mut entries = 0;
        for file in &files {
            let file_name = file.file_name().expect("name").to_string_lossy().into_owned();
            if let Some(design) = design_type(&file_name) {
                manifest.push_str(&format!("\n- path: '{}'\n  type: {design}", text(file)));
                entries += 1;
            }
        }
        manifest.push_str(if entries == 0 { " []\n" } else { "\n" });
        manifest.push_str(&format!("package_name: {name}\n"));
        write(&manifest_dir.join(format!("{name}.yaml")), &manifest);
    }
    let root = workspace.parent().expect("parent");
    package_map.push_str(&format!("workspace_root: '{}'\n", text(root)));
    write(&manifest_dir.join("_package_map.yaml"), &package_map);
}

/// Run the front end on a workspace as the pipeline harness runs the build.
///
/// `target` is a path relative to `workspace` or an absolute path or bare entity name passed through unchanged.
pub fn run_front_end(workspace: &Path, target: &str, tmp_path: &Path, package: Option<&str>) -> (FrontEnd, Result<()>) {
    let manifest_dir = tmp_path.join("manifests");
    write_manifests(workspace, &manifest_dir);
    let target_path = workspace.join(target);
    let deploy_config = DeploymentConfig {
        deployment_file: if target_path.exists() {
            text(&target_path)
        } else {
            target.to_string()
        },
        manifest_dir: text(&manifest_dir),
        output_root_dir: text(&tmp_path.join("out")),
        deployment_package_name: package.map(str::to_string),
        ..Default::default()
    };
    let mut front_end = FrontEnd::default();
    let result = front_end::resolve_target(&mut front_end, &deploy_config);
    (front_end, result)
}
