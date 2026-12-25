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

//! End-to-end error-path tests over broken fixture designs.

mod common;

use awsd_base::Error;
use common::pipeline_harness::{run_pipeline, run_pipeline_with, stage_case, PipelineFailure, RunOptions};
use common::TempDir;

/// The failure of a default run of a fixture case, which has to be an error of the designer.
fn failure_of(case: &str, target: &str, options: &RunOptions) -> PipelineFailure {
    let tmp = TempDir::new(&format!("errors_{case}"));
    let workspace = stage_case(case, tmp.root());
    let failure = run_pipeline_with(&workspace, target, tmp.root(), options).expect_err("the build has to fail");
    assert!(failure.error.is_designer_error(), "{:?}", failure.error);
    failure
}

fn error_of(case: &str, target: &str) -> Box<Error> {
    failure_of(case, target, &RunOptions::default()).error
}

fn strict() -> RunOptions {
    RunOptions {
        strict: true,
        ..Default::default()
    }
}

#[test]
fn missing_entity_fails_with_entity_name() {
    let error = error_of("errors_missing_entity", "broken_pkg/Broken.system.yaml");
    assert!(error.to_string().contains("Ghost"));
}

#[test]
fn circular_module_fails() {
    let message = error_of("errors_circular", "loop_pkg/Loopy.system.yaml")
        .to_string()
        .to_lowercase();
    assert!(message.contains("circular") || message.contains("too deep"));
}

#[test]
fn duplicate_entity_strict_fails() {
    let error = failure_of("errors_duplicate", "pkg_c/Foreign.system.yaml", &strict()).error;
    assert!(error.to_string().to_lowercase().contains("duplicated"));
    assert!(error.to_string().contains("Echo"));
}

#[test]
fn duplicate_entity_non_strict_builds() {
    let tmp = TempDir::new("duplicate_entity_non_strict_builds");
    let workspace = stage_case("errors_duplicate", tmp.root());
    let run = run_pipeline(&workspace, "pkg_c/Foreign.system.yaml", tmp.root()).expect("pipeline run");
    assert!(run
        .exports_dir()
        .join("system_structure")
        .join("default.json")
        .is_file());
}

#[test]
fn duplicate_entity_declared_by_the_deployment_package_builds_strict() {
    let tmp = TempDir::new("duplicate_entity_declared_by_the_deployment_package");
    let workspace = stage_case("errors_duplicate", tmp.root());
    let run = run_pipeline_with(&workspace, "pkg_a/Dup.system.yaml", tmp.root(), &strict()).expect("pipeline run");
    assert!(run
        .exports_dir()
        .join("system_structure")
        .join("default.json")
        .is_file());
}

/// A trigger rate that does not resolve to a number is rejected with its field named.
#[test]
fn unresolved_rate_fails() {
    let message = error_of("errors_bad_rate", "rate_pkg/Rate.system.yaml").to_string();
    assert!(message.contains("periodic"));
    assert!(message.contains("${parameter missing_rate}"));
    assert!(message.contains("Ticker.node.yaml"));
}

/// A `from_queue` naming a queue no process of the node fills is rejected with the queue named.
#[test]
fn unknown_queue_fails() {
    let message = error_of("errors_unknown_queue", "queue_pkg/Unknown.system.yaml").to_string();
    assert!(message.contains("Queue not found: twist"));
    assert!(message.contains("Corrector.node.yaml"));
}

/// A component bound to a unit outside the declaration is rejected with both names.
#[test]
fn undeclared_compute_unit_fails() {
    let message = error_of("errors_unknown_compute_unit", "unit_pkg/Unknown.system.yaml").to_string();
    assert!(message.contains("ghost_ecu"));
    assert!(message.contains("main_ecu"));
    assert!(message.contains("Unknown.system.yaml"));
}

/// The binding rule applies to the resolved system, so a variant override cannot bypass it.
#[test]
fn variant_component_on_undeclared_compute_unit_fails() {
    let message = error_of("errors_variant_compute_unit", "variant_pkg/Variant.system.yaml").to_string();
    assert!(message.contains("listener"));
    assert!(message.contains("ghost_ecu"));
}

#[test]
fn bad_major_version_fails() {
    let error = error_of("errors_bad_major", "major_pkg/Major.system.yaml");
    assert!(error.to_string().to_lowercase().contains("format version"));
}

#[test]
fn newer_version_hint_surfaces_on_failure() {
    let failure = failure_of("errors_minor_hint", "hint_pkg/Hint.system.yaml", &RunOptions::default());
    assert!(
        failure.stderr().contains("newer format version"),
        "expected the newer-version hint on stderr"
    );
}

/// The leaf message appears exactly once; enclosing layers add frames, not re-wraps.
#[test]
fn error_reported_once_with_context_frames() {
    let error = error_of("errors_circular", "loop_pkg/Loopy.system.yaml");
    let leaf = "avoid circular reference";
    assert_eq!(error.to_string().matches(leaf).count(), 1);
    let rendered = error.render();
    assert_eq!(rendered.matches(leaf).count(), 1);
    assert_eq!(rendered.matches("while:").count(), 1);
    // system -> component -> module -> child recursion leaves at least four frames
    assert!(error.context.len() >= 4);
}

#[test]
fn newer_version_hint_attached_as_data() {
    let error = error_of("errors_minor_hint", "hint_pkg/Hint.system.yaml");
    assert!(error.hints.join("\n").contains("newer format version"));
}
