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

//! The exported artifacts manifest is a complete generator input.
//!
//! Every generator must run from `load_build_artifacts` alone (no registry, no rebuild) and reproduce the
//! outputs of the original pipeline run.

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use awsd_base::log::capture;
use awsd_base::paths::WORKSPACE_ROOT_TOKEN;
use awsd_export::artifacts::{deploy_argument_names, load_build_artifacts, BuildArtifacts};
use awsd_generate::generator::pipeline::{generate_build_scripts, generate_launchers};
use common::pipeline_harness::{files_below, run_pipeline, run_pipeline_with, stage_case, PipelineRun, RunOptions};
use common::TempDir;

/// The files below a directory with their content, by relative path.
fn tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    files_below(root)
        .into_iter()
        .map(|path| {
            let relative = path.strip_prefix(root).expect("below the root").to_path_buf();
            (relative, std::fs::read(&path).expect("file"))
        })
        .collect()
}

fn load(run: &PipelineRun) -> BuildArtifacts {
    load_build_artifacts(run.out_root.to_str().expect("path"), &run.system_name).expect("artifacts manifest")
}

/// Names of the files of a directory with an extension, in order.
fn files_with_extension(directory: &Path, extension: &str) -> Vec<PathBuf> {
    files_below(directory)
        .into_iter()
        .filter(|path| path.extension().is_some_and(|found| found == extension))
        .collect()
}

#[test]
fn generators_rerun_from_manifest_alone() {
    let tmp = TempDir::new("generators_rerun_from_manifest_alone");
    let workspace = stage_case("deployments_table", tmp.root());
    let target = "fleet_pkg/deployment/fleet.deployments.yaml";
    let run = run_pipeline(&workspace, target, tmp.root()).expect("pipeline run");

    let artifacts = load(&run);
    assert!(artifacts.config_registry.is_none());
    assert_eq!(artifacts.mode_keys, ["default"]);
    assert!(
        !artifacts.deploy_variants.is_empty(),
        "deploy-list metadata must survive the manifest round-trip"
    );
    assert!(deploy_argument_names(&artifacts)
        .iter()
        .any(|name| name == "vehicle_id"));

    let launcher_dir = run.exports_dir().join("launcher");
    let scripts_dir = run.exports_dir().join("build_scripts");
    let before = (tree(&launcher_dir), tree(&scripts_dir));
    assert!(!before.0.is_empty());
    std::fs::remove_dir_all(&launcher_dir).expect("launcher directory");
    std::fs::remove_dir_all(&scripts_dir).expect("build script directory");

    let (outcome, _) = capture(|| generate_launchers(&artifacts).and_then(|()| generate_build_scripts(&artifacts)));
    outcome.expect("generation from the manifest");
    let after = (tree(&launcher_dir), tree(&scripts_dir));
    assert!(after == before);
}

/// system_structure files carry the workspace token, never machine paths.
#[test]
fn export_json_holds_no_absolute_workspace_paths() {
    let tmp = TempDir::new("export_json_holds_no_absolute_workspace_paths");
    let workspace = stage_case("single_node", tmp.root());
    let run = run_pipeline(&workspace, "demo_pkg/Solo.system.yaml", tmp.root()).expect("pipeline run");
    let root = tmp.root().to_str().expect("path");

    let json_files = files_with_extension(&run.exports_dir().join("system_structure"), "json");
    assert!(!json_files.is_empty());
    for json_file in &json_files {
        let text = std::fs::read_to_string(json_file).expect("structure file");
        assert!(
            !text.contains(root),
            "absolute workspace path leaked into {}",
            json_file.display()
        );
    }

    let artifacts = load(&run);
    assert_eq!(artifacts.workspace_root.as_deref(), Some(root));
    assert!(artifacts.system_file.starts_with(root));
}

/// The manifest lives outside the mode namespace, so no mode name can claim its file.
#[test]
fn mode_named_deployment_keeps_its_structure_export() {
    let tmp = TempDir::new("mode_named_deployment_keeps_its_structure_export");
    let workspace = stage_case("modes_variant", tmp.root());
    let system_file = workspace.join("variant_pkg").join("Base.system.yaml");
    let content = std::fs::read_to_string(&system_file).expect("system file");
    std::fs::write(&system_file, content.replace("simulation", "deployment")).expect("system file");

    let run = run_pipeline(&workspace, "variant_pkg/VehicleY.system.yaml", tmp.root()).expect("pipeline run");
    let structure = run.structure("deployment");
    assert!(
        structure.get("data").is_some_and(|data| data.truthy()),
        "the mode export must survive the artifacts manifest write"
    );
    assert!(run.exports_dir().join("deployment.json").is_file());
    let artifacts = load(&run);
    assert!(artifacts.mode_keys.iter().any(|mode| mode == "deployment"));
}

/// An export outside the workspace cannot re-derive the root, so it carries no token.
#[test]
fn export_outside_workspace_stays_absolute() {
    let tmp = TempDir::new("export_outside_workspace_stays_absolute");
    let workspace = stage_case("single_node", tmp.root());
    // The harness records the directory of the test as the workspace root; export beside it, not under it.
    let outside = TempDir::new("export_outside_workspace_stays_absolute_external_export");
    let options = RunOptions {
        out_root: Some(outside.root().to_path_buf()),
        ..Default::default()
    };
    let run = run_pipeline_with(&workspace, "demo_pkg/Solo.system.yaml", tmp.root(), &options).expect("pipeline run");
    for json_file in files_with_extension(&run.exports_dir(), "json") {
        let text = std::fs::read_to_string(&json_file).expect("exported file");
        assert!(
            !text.contains(WORKSPACE_ROOT_TOKEN),
            "{} is unresolvable here",
            json_file.display()
        );
    }
    let artifacts = load(&run);
    assert_eq!(artifacts.workspace_root, None);
    assert!(artifacts.system_file.starts_with(tmp.root().to_str().expect("path")));
    let (outcome, _) = capture(|| generate_launchers(&artifacts));
    outcome.expect("generation from the manifest");
}

/// The manifest lists each mode's launched units; regeneration leaves no launcher of a unit outside them.
#[test]
fn manifest_records_launch_units_and_launchers_drop_stale_units() {
    let tmp = TempDir::new("manifest_records_launch_units");
    let workspace = stage_case("deployments_table", tmp.root());
    let target = "fleet_pkg/deployment/fleet.deployments.yaml";
    let run = run_pipeline(&workspace, target, tmp.root()).expect("pipeline run");
    let artifacts = load(&run);

    let mut units = artifacts
        .launch_units
        .get("default")
        .cloned()
        .expect("launch units of the mode");
    assert!(!units.is_empty());
    units.sort();
    let mode_dir = run.exports_dir().join("launcher").join("default");
    let mut unit_dirs: Vec<String> = std::fs::read_dir(&mode_dir)
        .expect("launcher directory of the mode")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| path.is_dir())
        .map(|path| path.file_name().expect("name").to_string_lossy().into_owned())
        .collect();
    unit_dirs.sort();
    assert_eq!(unit_dirs, units);

    let stale = mode_dir.join("old_ecu");
    std::fs::create_dir(&stale).expect("stale unit directory");
    std::fs::write(stale.join("old_ecu.launch.xml"), "<launch/>").expect("stale launcher");
    let (outcome, _) = capture(|| generate_launchers(&artifacts));
    outcome.expect("generation from the manifest");
    assert!(!stale.exists());
}
