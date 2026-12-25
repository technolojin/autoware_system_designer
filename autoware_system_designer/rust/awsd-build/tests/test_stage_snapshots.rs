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

//! Per-stage structure snapshots are exported on request and for the stage a build fails at.

mod common;

use std::path::Path;

use common::pipeline_harness::{files_below, run_pipeline, run_pipeline_with, stage_case, RunOptions};
use common::TempDir;

/// Names of the structure files of an export.
fn structure_files(exports_dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(exports_dir.join("system_structure"))
        .expect("structure directory")
        .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".json"))
        .collect();
    names.sort();
    names
}

#[test]
fn successful_build_exports_only_the_final_structure() {
    let tmp = TempDir::new("successful_build_exports_only_the_final_structure");
    let workspace = stage_case("single_node", tmp.root());
    let run = run_pipeline(&workspace, "demo_pkg/Solo.system.yaml", tmp.root()).expect("pipeline run");
    assert_eq!(structure_files(&run.exports_dir()), ["default.json"]);
}

#[test]
fn stage_snapshots_are_exported_on_request() {
    let tmp = TempDir::new("stage_snapshots_are_exported_on_request");
    let workspace = stage_case("single_node", tmp.root());
    let options = RunOptions {
        stage_snapshots: true,
        ..Default::default()
    };
    let run = run_pipeline_with(&workspace, "demo_pkg/Solo.system.yaml", tmp.root(), &options).expect("pipeline run");
    assert_eq!(
        structure_files(&run.exports_dir()),
        [
            "default.json",
            "default_1_parse.json",
            "default_2_connections.json",
            "default_3_events.json",
        ]
    );
}

#[test]
fn failed_build_exports_the_failing_stage() {
    let tmp = TempDir::new("failed_build_exports_the_failing_stage");
    let workspace = stage_case("errors_bad_rate", tmp.root());
    let failure = run_pipeline(&workspace, "rate_pkg/Rate.system.yaml", tmp.root()).expect_err("the build fails");
    assert!(failure.error.is_designer_error());
    let snapshots: Vec<_> = files_below(&tmp.root().join("out"))
        .into_iter()
        .filter(|path| {
            path.extension().is_some_and(|extension| extension == "json")
                && path
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|name| name == "system_structure")
        })
        .collect();
    assert_eq!(snapshots.len(), 1);
    assert!(std::fs::read_to_string(&snapshots[0])
        .expect("snapshot")
        .contains("\"error\""));
}
