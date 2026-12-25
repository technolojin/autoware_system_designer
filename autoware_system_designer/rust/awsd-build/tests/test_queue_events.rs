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

//! Queue events: a `to_queue` outcome fills a node-owned queue, a `reads` entry binds a reader to it.
//!
//! Filling is a trigger relation, so the filler's rate reaches the queue and stops there; reading carries no
//! rate, so the reader keeps the rate of its own trigger.

mod common;

use std::collections::BTreeMap;

use awsd_base::log::Level;
use awsd_base::Value;
use common::design::{replace_in_file, stderr_at, ValueExt};
use common::pipeline_harness::{run_pipeline, run_pipeline_with, stage_case, RunOptions};
use common::TempDir;

/// The exported node of a name.
fn node(structure: &Value, name: &str) -> Value {
    let mut stack = vec![structure.at("data")];
    while let Some(item) = stack.pop() {
        if item.get_str("entity_type") == Some("node") && item.get_str("name") == Some(name) {
            return item.clone();
        }
        if let Some(children) = item.get("children").and_then(Value::as_list) {
            stack.extend(children);
        }
    }
    panic!("node {name} not exported");
}

#[test]
fn queue_read_keeps_reader_on_its_own_clock() {
    let tmp = TempDir::new("queue_read_keeps_reader_on_its_own_clock");
    let workspace = stage_case("queue_reads", tmp.root());
    let run = run_pipeline(&workspace, "queue_pkg/Queued.system.yaml", tmp.root()).expect("pipeline run");
    let corrector = node(&run.structure("default"), "corrector");
    let events: BTreeMap<&str, &Value> = corrector
        .at("events")
        .list()
        .iter()
        .map(|event| (event.at("name").text(), event))
        .collect();

    let queue = events["imu"];
    assert_eq!(queue.at("type").text(), "queue");
    assert_eq!(
        queue.at("trigger_ids").list(),
        [events["queue_imu"].at("unique_id").clone()]
    );
    assert!(queue.at("action_ids").list().is_empty());
    assert_eq!(
        queue.at("reader_ids").list(),
        [events["undistort"].at("unique_id").clone()]
    );
    assert_eq!(
        events["undistort"].at("read_ids").list(),
        [queue.at("unique_id").clone()]
    );

    // The IMU chain paces the queue; the lidar chain alone paces the reader.
    assert_eq!(events["queue_imu"].at("frequency_hz"), &Value::from(100.0));
    assert_eq!(queue.at("frequency_hz"), &Value::from(100.0));
    assert_eq!(events["undistort"].at("frequency_hz"), &Value::from(10.0));
}

#[test]
fn from_queue_without_a_filler_is_rejected() {
    let tmp = TempDir::new("from_queue_without_a_filler_is_rejected");
    let workspace = stage_case("errors_unknown_queue", tmp.root());
    let failure =
        run_pipeline(&workspace, "queue_pkg/Unknown.system.yaml", tmp.root()).expect_err("the build has to fail");
    assert!(failure.error.is_designer_error(), "{:?}", failure.error);
    let message = failure.error.to_string();
    assert!(message.contains("Queue not found: twist"), "{message}");
}

/// Warnings reach the terminal at the print level the package build runs with.
#[test]
fn queue_without_a_reader_is_reported() {
    let tmp = TempDir::new("queue_without_a_reader_is_reported");
    let workspace = stage_case("queue_reads", tmp.root());
    replace_in_file(
        &workspace.join("queue_pkg").join("Corrector.node.yaml"),
        "    reads:\n      - from_queue: imu\n",
        "",
    );
    let run = run_pipeline(&workspace, "queue_pkg/Queued.system.yaml", tmp.root()).expect("pipeline run");
    let stderr = stderr_at(&run.records, Level::Warning);
    assert!(
        stderr.contains("Queue 'imu' of corrector is filled but read by no process"),
        "{stderr}"
    );
}

#[test]
fn unknown_sole_trigger_condition_builds_with_a_warning() {
    let tmp = TempDir::new("unknown_sole_trigger_condition_builds_with_a_warning");
    let workspace = stage_case("module_pipeline", tmp.root());
    replace_in_file(
        &workspace.join("pipeline_pkg").join("Source.node.yaml"),
        "trigger_conditions: []",
        "trigger_conditions:\n      - on_timer: true",
    );

    let strict = RunOptions {
        strict: true,
        ..Default::default()
    };
    let run =
        run_pipeline_with(&workspace, "pipeline_pkg/Chain.system.yaml", tmp.root(), &strict).expect("pipeline run");

    let stderr = stderr_at(&run.records, Level::Warning);
    assert!(
        stderr.contains("Unknown trigger condition 'on_timer' of process 'capture'"),
        "{stderr}"
    );
}
