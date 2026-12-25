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

//! A parameter file a build cannot find in the installed package is read from the source of the package.

mod common;

use std::path::Path;

use awsd_base::log::capture;
use awsd_build::deployment_process::{build_configured, deployment_config};
use common::design::{dump_yaml, read_text, write_text, yaml};
use common::pipeline_harness::{files_below, write_system};
use common::TempDir;

const NODE: &str = "\
autoware_system_design_format: 0.3.0

name: Demo.node

package:
  name: pkg_node
  provider: dummy

launch:
  plugin: dummy::Demo

subscribers: []
publishers: []
param_files:
  - name: demo_param
    default: $(find-pkg-share pkg_node)/config/demo.param.yaml
param_values: []
processes: []
";

fn text(path: &Path) -> &str {
    path.to_str().expect("path of a test is text")
}

/// Build a one-node system whose parameter file exists only in the node's source package; the launch files of
/// the export, in the order of their paths, joined by line feeds.
fn build(tmp: &TempDir, with_source_map: bool) -> String {
    let src = tmp.root().join("ws").join("src");
    let node_pkg = src.join("pkg_node");
    let node_design = node_pkg.join("design").join("Demo.node.yaml");
    write_text(&node_design, NODE);
    write_text(
        &node_pkg.join("config").join("demo.param.yaml"),
        "/**:\n  ros__parameters:\n    from_source_file: 42\n",
    );
    let system = write_system(&src.join("pkg_system").join("design"), "Tiny", "Demo");

    let install = tmp.root().join("ws").join("install");
    let manifests = tmp.root().join("manifests");
    for (package, design, design_type) in [("pkg_node", &node_design, "node"), ("pkg_system", &system, "system")] {
        let manifest = yaml(&format!(
            "package_name: {package}\ndeploy_config_files:\n  - path: '{}'\n    type: {design_type}\n",
            text(design)
        ));
        dump_yaml(&manifests.join(format!("{package}.yaml")), &manifest);
    }
    let packages = ["pkg_node", "pkg_system"];
    let mut package_map = String::from("package_map:\n");
    for package in packages {
        let share = install.join(package).join("share").join(package);
        package_map.push_str(&format!("  {package}: '{}'\n", text(&share)));
    }
    package_map.push_str(&format!("workspace_root: '{}'\n", text(tmp.root())));
    if with_source_map {
        package_map.push_str("source_map:\n");
        for package in packages {
            package_map.push_str(&format!("  {package}: '{}'\n", text(&src.join(package))));
        }
    }
    dump_yaml(&manifests.join("_package_map.yaml"), &yaml(&package_map));

    let out = tmp.root().join("out");
    let (outcome, _records) = capture(|| {
        let mut config = deployment_config(text(&system), text(&manifests), text(&out), None, None)?;
        config.strict = false;
        build_configured(config, false)
    });
    outcome.expect("build");
    files_below(&out.join("exports"))
        .iter()
        .filter(|path| text(path).ends_with(".launch.xml"))
        .map(|path| read_text(path))
        .collect::<Vec<String>>()
        .join("\n")
}

#[test]
fn parameter_file_falls_back_to_the_package_source() {
    let tmp = TempDir::new("parameter_file_falls_back_to_the_package_source");
    let launch = build(&tmp, true);

    assert!(launch.contains(r#"name="from_source_file" value="42""#), "{launch}");
    // The launcher keeps the install path; the source tree is only read at build time.
    assert!(!launch.contains(text(&tmp.root().join("ws").join("src"))));
}

#[test]
fn parameter_file_without_source_map_is_not_loaded() {
    let tmp = TempDir::new("parameter_file_without_source_map_is_not_loaded");
    let launch = build(&tmp, false);

    assert!(!launch.contains("from_source_file"));
}
