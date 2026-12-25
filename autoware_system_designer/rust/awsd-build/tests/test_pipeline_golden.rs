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

//! Golden-file pipeline tests: fixture designs in, exported artifacts out.
//!
//! Each case runs the full pipeline in-process and compares normalized outputs against the files in
//! `test/golden/<case>/` of the Python package.

mod common;

use common::pipeline_harness::{
    dump_canonical, files_below, golden_check, golden_dir, normalize, normalize_text, run_pipeline, stage_case,
};
use common::TempDir;

/// Text artifacts snapshotted alongside the structure JSON, per case: relative to `exports/<system>/`, with
/// `{mode}` substituted.
fn text_artifacts(case: &str) -> &'static [&'static str] {
    match case {
        "single_node" => &[
            "launcher/{mode}/main_ecu/main_ecu.launch.xml",
            "launcher/{mode}/main_ecu/talker/talker.launch.xml",
            "parameter_set/{mode}/Solo__talker.parameter_set.yaml",
        ],
        "module_pipeline" => &[
            "launcher/{mode}/main_ecu/main_ecu.launch.xml",
            "launcher/{mode}/main_ecu/pipeline/pipeline.launch.xml",
        ],
        "module_services" => &[
            "launcher/{mode}/main_ecu/main_ecu.launch.xml",
            "launcher/{mode}/main_ecu/api/api.launch.xml",
        ],
        "launch_wrapper" => &["launcher/{mode}/main_ecu/map/map.launch.xml"],
        // A wrapper below the root runs in a group pushing its parent namespace; the loader does not.
        "launch_wrapper_nested" => &[
            "launcher/{mode}/main_ecu/can/can.launch.xml",
            "launcher/{mode}/main_ecu/loader/loader.launch.xml",
        ],
        // Global parameters and the namespace push share one group around the include.
        "launch_wrapper_global" => &["launcher/{mode}/main_ecu/map/map.launch.xml"],
        "compute_units" => &[
            "launcher/{mode}/main_ecu/main_ecu.launch.xml",
            "launcher/{mode}/sub_ecu/sub_ecu.launch.xml",
        ],
        _ => &[],
    }
}

fn check_case(case: &str, target: &str, modes: &[&str]) {
    let tmp = TempDir::new(&format!("golden_{case}"));
    let workspace = stage_case(case, tmp.root());
    let run = run_pipeline(&workspace, target, tmp.root()).expect("pipeline run");
    let replacements = run.replacements();

    for mode in modes {
        let structure = normalize(&run.structure(mode), &replacements);
        golden_check(
            &golden_dir().join(case).join(format!("{mode}.json")),
            &dump_canonical(&structure),
        );

        for artifact in text_artifacts(case) {
            let rel = artifact.replace("{mode}", mode);
            let path = run.exports_dir().join(&rel);
            assert!(path.is_file(), "expected generated artifact {rel}");
            let text = normalize_text(&std::fs::read_to_string(&path).expect("artifact"), &replacements);
            let golden_name = rel.replace('/', "__");
            golden_check(&golden_dir().join(case).join(golden_name), &text);
        }
    }
}

/// One test a case: its name, deployment target, and modes to snapshot.
macro_rules! golden_cases {
    ($($case:ident: $target:expr, $modes:expr;)*) => {
        mod pipeline_golden {
            $(
                #[test]
                fn $case() {
                    super::check_case(stringify!($case), $target, &$modes);
                }
            )*
        }
    };
}

golden_cases! {
    single_node: "demo_pkg/Solo.system.yaml", ["default"];
    module_pipeline: "pipeline_pkg/Chain.system.yaml", ["default"];
    module_services: "services_pkg/Hub.system.yaml", ["default"];
    modes_variant: "variant_pkg/VehicleY.system.yaml", ["default", "simulation"];
    parameter_sets: "tuned_pkg/Tuned.system.yaml", ["default"];
    launch_wrapper: "wrapper_pkg/Wrapped.system.yaml", ["default"];
    launch_wrapper_nested: "nested_wrapper_pkg/Nested.system.yaml", ["default"];
    launch_wrapper_global: "global_wrapper_pkg/NestedGlobal.system.yaml", ["default"];
    deployments_table: "fleet_pkg/deployment/fleet.deployments.yaml", ["default"];
    queue_reads: "queue_pkg/Queued.system.yaml", ["default"];
    compute_units: "units_pkg/Multi.system.yaml", ["default", "solo"];
}

/// Parameter set export produces per-node templates for the tuned system.
#[test]
fn parameter_set_template_exported() {
    let tmp = TempDir::new("parameter_set_template_exported");
    let workspace = stage_case("parameter_sets", tmp.root());
    let run = run_pipeline(&workspace, "tuned_pkg/Tuned.system.yaml", tmp.root()).expect("pipeline run");
    let files = files_below(&run.parameter_set_dir("default"));
    assert!(!files.is_empty(), "no parameter set templates were exported");
}

/// Each deploy-list entry gets a launcher entry point.
#[test]
fn deployments_table_generates_deploy_launchers() {
    let tmp = TempDir::new("deployments_table_generates_deploy_launchers");
    let workspace = stage_case("deployments_table", tmp.root());
    let target = "fleet_pkg/deployment/fleet.deployments.yaml";
    let run = run_pipeline(&workspace, target, tmp.root()).expect("pipeline run");
    let exports_dir = run.exports_dir();
    let launcher_files: Vec<String> = files_below(&exports_dir.join("launcher"))
        .iter()
        .map(|path| {
            path.strip_prefix(&exports_dir)
                .expect("below the export")
                .display()
                .to_string()
        })
        .collect();
    for vehicle in ["vehicle_a", "vehicle_b"] {
        assert!(
            launcher_files.iter().any(|file| file.contains(vehicle)),
            "no launcher generated for {vehicle}: {launcher_files:?}"
        );
    }
}
