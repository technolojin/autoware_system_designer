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

//! The selection report on a built system: `awsd selection explain`.
//!
//! The observations of a build are tested with the builder (`awsd-build`), the selector engine with its module
//! (`awsd_base::common::selectors`) and the checks of the linter with the linter.

#[allow(dead_code)]
#[path = "../../awsd-build/tests/common/pipeline_harness.rs"]
mod pipeline_harness;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use pipeline_harness::{run_pipeline_with, stage_case, RunOptions};

const SYSTEM: &str = "observation_pkg/Observation.system.yaml";

/// A directory of its own for one test, emptied when the test starts.
fn test_dir(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("test_observations")
        .join(name);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("directory of the test");
    path.canonicalize().expect("directory of the test")
}

fn text(path: &Path) -> &str {
    path.to_str().expect("path of a test is text")
}

/// Runs `awsd selection explain` and gives its exit code with what it printed.
fn explain(arguments: &[&str]) -> (Option<i32>, String) {
    let output: Output = Command::new(env!("CARGO_BIN_EXE_awsd"))
        .args(["selection", "explain"])
        .args(arguments)
        .output()
        .expect("run of awsd");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

/// The report reads the structure of the mode asked for, else of the default mode of the deployment, else the
/// first one. Each structure of the test names its mode, which the report prints.
#[test]
fn test_selection_explain_reads_the_default_mode_of_the_deployment() {
    let tmp = test_dir("selection_explain_reads_the_default_mode_of_the_deployment");
    std::fs::create_dir(tmp.join("system_structure")).expect("structure directory");
    for mode in ["A", "B"] {
        let structure = format!(r#"{{"metadata": {{"mode": "{mode}"}}}}"#);
        std::fs::write(tmp.join("system_structure").join(format!("{mode}.json")), structure).expect("structure");
    }
    assert_eq!(
        explain(&[text(&tmp)]),
        (Some(0), "Mode 'A' has no observer node.\n".to_string())
    );
    std::fs::write(tmp.join("deployment.json"), r#"{"default_mode": "B"}"#).expect("deployment manifest");
    assert_eq!(
        explain(&[text(&tmp)]),
        (Some(0), "Mode 'B' has no observer node.\n".to_string())
    );
    assert_eq!(
        explain(&[text(&tmp), "--mode", "A"]),
        (Some(0), "Mode 'A' has no observer node.\n".to_string())
    );
}

#[test]
fn test_selection_explain() {
    let tmp = test_dir("selection_explain");
    let workspace = stage_case("observation", &tmp);
    let options = RunOptions {
        strict: true,
        workspace_yaml: Some(text(&workspace.join("workspace.yaml")).to_string()),
        ..Default::default()
    };
    let run = run_pipeline_with(&workspace, SYSTEM, &tmp, &options).expect("pipeline run");
    let exports_dir = run.exports_dir();
    let exports = text(&exports_dir);

    let (code, out) = explain(&[exports, "/logging/recorder", "--mode", "replay"]);
    assert_eq!(code, Some(0));
    assert!(
        out.contains("selection: Replay.parameter_set at priority mode"),
        "{out}"
    );
    assert!(out.contains("/sub/lidar/points [sensor_msgs/msg/PointCloud2]"), "{out}");
    assert!(out.contains("published by /lidar/output/points"), "{out}");
    let (code, out) = explain(&[exports]);
    assert_eq!(code, Some(0));
    assert!(
        out.contains("/trajectory_monitor (single): 1 topic(s) from SubMonitor.parameter_set"),
        "{out}"
    );
    assert_eq!(explain(&[exports, "/planner"]).0, Some(1));
}
