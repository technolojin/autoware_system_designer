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

//! The registry of a failed build reaches the hints of the failure.

mod common;

use std::rc::Rc;

use awsd_base::json;
use awsd_base::log::capture;
use awsd_build::deploy::build_deployment;
use awsd_build::deployment_process::find_registry;
use awsd_model::common::deployment_config::DeploymentConfig;
use awsd_model::registry::config_registry::{ConfigRegistry, RegistryOptions};
use common::pipeline_harness::{write_node, write_system};
use common::TempDir;

/// The configuration of a build of a bare system name over a manifest of one package holding a node and a
/// system of the given component entity.
fn config_of(tmp: &TempDir, system: &str, entity: &str) -> DeploymentConfig {
    let pkg_a = tmp.root().join("pkg_a");
    let system_file = write_system(&pkg_a, system, entity);
    let node_file = write_node(&pkg_a, "Demo", "pkg_a");
    let quote = |path: &std::path::Path| json::quote(path.to_str().expect("path"));
    tmp.write(
        "resource/pkg_a.yaml",
        &format!(
            "package_name: pkg_a\ndeploy_config_files:\n- path: {}\n  type: system\n- path: {}\n  type: node\n",
            quote(&system_file),
            quote(&node_file)
        ),
    );
    DeploymentConfig {
        deployment_file: format!("{system}.system"),
        manifest_dir: tmp.path("resource"),
        output_root_dir: tmp.path("out"),
        ..Default::default()
    }
}

#[test]
fn construction_failure_carries_registry_on_exception() {
    let tmp = TempDir::new("construction_failure_carries_registry");
    let config = config_of(&tmp, "Broken", "Missing");
    let (outcome, _) = capture(|| build_deployment(config));
    let failure = outcome.expect_err("the build has to fail");
    assert!(failure.config_registry.is_some());
}

#[test]
fn find_registry_prefers_the_exception_attachment() {
    let from_exception = Rc::new(ConfigRegistry::new(&[], RegistryOptions::default()).expect("registry"));
    let found = find_registry(None, Some(&from_exception)).expect("registry");
    assert!(Rc::ptr_eq(&found, &from_exception));

    let tmp = TempDir::new("find_registry_prefers_the_exception_attachment");
    let (outcome, _) = capture(|| build_deployment(config_of(&tmp, "Tiny", "Demo")));
    let artifacts = outcome.expect("build");
    let found = find_registry(Some(&artifacts), Some(&from_exception)).expect("registry");
    assert!(Rc::ptr_eq(&found, &from_exception));
}

#[test]
fn find_registry_falls_back_to_the_deployment() {
    let tmp = TempDir::new("find_registry_falls_back_to_the_deployment");
    let (outcome, _) = capture(|| build_deployment(config_of(&tmp, "Tiny", "Demo")));
    let artifacts = outcome.expect("build");
    let from_deployment = artifacts.config_registry.clone().expect("registry of the build");
    let found = find_registry(Some(&artifacts), None).expect("registry");
    assert!(Rc::ptr_eq(&found, &from_deployment));
    assert!(find_registry(None, None).is_none());
}
