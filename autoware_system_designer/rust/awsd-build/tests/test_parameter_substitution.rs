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

//! Port substitutions in the parameter values of a node design.

mod common;

use common::design::{read_text, replace_in_file};
use common::pipeline_harness::{run_pipeline, stage_case};
use common::TempDir;

/// The value of the parameter of a name in a launch file, as the file writes it.
fn written_value<'a>(launcher: &'a str, name: &str) -> &'a str {
    let start = format!(r#"<param name="{name}" value=""#);
    let rest = launcher.split_once(&start).map(|(_, rest)| rest).unwrap_or("");
    rest.split_once('"').map(|(value, _)| value).unwrap_or(rest)
}

#[test]
fn port_substitutions_resolve_in_each_element_of_a_list_value() {
    let tmp = TempDir::new("port_substitutions_resolve_in_each_element_of_a_list_value");
    let workspace = stage_case("compute_units", tmp.root());
    replace_in_file(
        &workspace.join("units_pkg").join("Listener.node.yaml"),
        "param_values: []",
        "param_values:\n\
         \x20 - name: source\n    type: string\n    default: ${input chatter}\n\
         \x20 - name: sources\n    type: string_array\n    default:\n      - ${input chatter}\n      - fixed\n",
    );
    let run = run_pipeline(&workspace, "units_pkg/Multi.system.yaml", tmp.root()).expect("pipeline run");

    let launcher = read_text(
        &run.launcher_dir("default")
            .join("sub_ecu")
            .join("listener")
            .join("listener.launch.xml"),
    );
    let topic = written_value(&launcher, "source");
    assert!(topic.starts_with('/') && !topic.contains("${"), "{topic}");
    let sources = written_value(&launcher, "sources");
    assert!(
        sources.contains(topic) && sources.contains("fixed") && !sources.contains("${"),
        "{sources}"
    );
}
