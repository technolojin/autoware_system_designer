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

//! Kind-aware connection and wildcard resolution, end to end over fixture cases.

mod common;

use awsd_base::Value;
use common::design::ValueExt;
use common::pipeline_harness::{run_pipeline, stage_case};
use common::TempDir;

/// The message of the designer error a system of the port kind case fails with.
fn failure_of(test: &str, system: &str) -> String {
    let tmp = TempDir::new(test);
    let workspace = stage_case("errors_port_kind", tmp.root());
    let failure =
        run_pipeline(&workspace, &format!("kind_pkg/{system}"), tmp.root()).expect_err("the build has to fail");
    assert!(failure.error.is_designer_error(), "{:?}", failure.error);
    failure.error.to_string()
}

fn sorted_names(ports: &Value) -> Vec<String> {
    let mut names: Vec<String> = ports
        .list()
        .iter()
        .map(|port| port.at("name").text().to_string())
        .collect();
    names.sort();
    names
}

/// Publisher and server wildcard exports coexist, each matching only its kind.
#[test]
fn parallel_kind_wildcards_build() {
    let tmp = TempDir::new("parallel_kind_wildcards_build");
    let workspace = stage_case("module_services", tmp.root());
    let run = run_pipeline(&workspace, "services_pkg/Hub.system.yaml", tmp.root()).expect("pipeline run");
    let structure = run.structure("default");
    let api = structure.at("data").at("children").named("api");
    assert_eq!(sorted_names(api.at("out_ports")), ["reset", "set_mode", "status"]);
    let provider = api.at("children").named("provider");
    assert_eq!(sorted_names(provider.at("out_ports")), ["reset", "set_mode", "status"]);
}

#[test]
fn kind_mismatch_fails() {
    let message = failure_of("kind_mismatch_fails", "Mismatch.system.yaml");
    assert!(message.contains("E_PORT_KIND"), "{message}");
}

#[test]
fn duplicate_connection_still_fails() {
    let message = failure_of("duplicate_connection_still_fails", "Dup.system.yaml");
    assert!(message.contains("E_DUPLICATE_CONNECTION"), "{message}");
}

#[test]
fn wrong_kind_wildcard_is_empty() {
    let message = failure_of("wrong_kind_wildcard_is_empty", "EmptyWildcard.system.yaml");
    assert!(message.contains("E_WILDCARD_EMPTY"), "{message}");
}

#[test]
fn remap_kind_mismatch_fails() {
    let message = failure_of("remap_kind_mismatch_fails", "RemapKind.system.yaml");
    assert!(message.contains("E_REMAP_PORT_TYPE"), "{message}");
}
