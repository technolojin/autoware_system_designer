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

//! Ports and topics of a built system: one topic per port, no event on a service port.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use awsd_base::Value;
use common::design::{replace_in_file, ValueExt};
use common::pipeline_harness::{run_pipeline, stage_case};
use common::TempDir;
use regex::Regex;

/// Every mapping below a value that holds a `port_path`.
fn ports<'a>(value: &'a Value, found: &mut Vec<&'a Value>) {
    match value {
        Value::Map(map) => {
            if map.contains_key("port_path") {
                found.push(value);
            }
            for item in map.values() {
                ports(item, found);
            }
        }
        Value::List(items) => {
            for item in items {
                ports(item, found);
            }
        }
        _ => {}
    }
}

#[test]
fn shared_external_input_is_one_port() {
    let tmp = TempDir::new("shared_external_input_is_one_port");
    let workspace = stage_case("module_pipeline", tmp.root());
    let run = run_pipeline(&workspace, "pipeline_pkg/Chain.system.yaml", tmp.root()).expect("pipeline run");

    let structure = run.structure("default");
    let mut found = Vec::new();
    ports(&structure, &mut found);
    let mut topics: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for port in found {
        let topic = port.at("topic");
        assert!(topic.truthy(), "{} has no topic", port.at("port_path").py_str());
        topics
            .entry(port.at("unique_id").py_repr())
            .or_default()
            .insert(topic.py_repr());
    }
    assert!(!topics.is_empty());
    assert!(topics.values().all(|seen| seen.len() == 1), "{topics:?}");
}

/// The ports of an instance and of everything below it.
fn instance_ports<'a>(instance: &'a Value, found: &mut Vec<&'a Value>) {
    for side in ["in_ports", "out_ports"] {
        if let Some(ports) = instance.get(side) {
            found.extend(ports.list());
        }
    }
    for child in instance
        .get("children")
        .map(|children| children.list())
        .unwrap_or_default()
    {
        instance_ports(child, found);
    }
}

#[test]
fn service_ports_of_a_build_have_no_event_and_a_process_cannot_name_them() {
    let tmp = TempDir::new("service_ports_of_a_build_have_no_event");
    let workspace = stage_case("module_services", tmp.root());
    let run = run_pipeline(&workspace, "services_pkg/Hub.system.yaml", tmp.root()).expect("pipeline run");

    let structure = run.structure("default");
    let mut found = Vec::new();
    instance_ports(structure.at("data"), &mut found);
    let services: Vec<&Value> = found
        .into_iter()
        .filter(|port| matches!(port.at("role").text(), "server" | "client"))
        .collect();
    assert!(!services.is_empty() && services.iter().all(|port| !port.has("event")));

    replace_in_file(
        &workspace.join("services_pkg").join("Consumer.node.yaml"),
        "          - on_input: status",
        "          - on_input: set_mode",
    );
    let second = tmp.root().join("second");
    let failure = run_pipeline(&workspace, "services_pkg/Hub.system.yaml", &second).expect_err("the build has to fail");
    let pattern = Regex::new("Input event not found: set_mode").expect("pattern");
    let message = failure.error.to_string();
    assert!(pattern.is_match(&message), "{message}");
}
