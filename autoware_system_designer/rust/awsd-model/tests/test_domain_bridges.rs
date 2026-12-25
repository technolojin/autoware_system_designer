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

//! Domain bridges of a system as the parser reads them and the schema checks them.

mod common;

use awsd_base::{ErrorKind, Result};
use awsd_model::model::config::{Config, DomainBridge};
use awsd_model::parser::data_parser::ConfigParser;

use common::{text, write, TempDir};

const BRIDGE_SYSTEM: &str = r#"autoware_system_design_format: 0.5.0

name: Probe.system

communication_domains:
  - name: main
    id: 1
    prefix: /main
  - name: mrm
    id: 3
    prefix: /mrm
  - name: free

compute_units:
  - name: main_ecu
    communication_domain: main
  - name: mrm_ecu
    communication_domain: mrm
  - name: remote_ecu
    kind: offboard
    communication_domain: main

domain_bridges:
  - name: mrm_bridge
    type: ros2_domain_bridge
    compute_unit: main_ecu
    domains: [main, mrm]

components:
  - name: a
    entity: A.node
    compute_unit: main_ecu

connections: []
"#;

fn parse(tmp: &TempDir, content: &str) -> Result<Config> {
    let path = tmp.join("Probe.system.yaml");
    write(&path, content);
    ConfigParser::default().parse_entity_file(&text(&path))
}

/// The message of the validation error the parser gives for a design.
fn rejected(test: &str, content: &str) -> String {
    let tmp = TempDir::new(test);
    let error = parse(&tmp, content).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Validation);
    error.message.clone()
}

#[test]
fn test_parser_builds_typed_domain_bridges() {
    let tmp = TempDir::new("typed_domain_bridges");
    let config = parse(&tmp, BRIDGE_SYSTEM).unwrap();
    let system = config.as_system().unwrap();
    assert_eq!(
        system.domain_bridges,
        Some(vec![DomainBridge {
            name: "mrm_bridge".to_string(),
            r#type: "ros2_domain_bridge".to_string(),
            compute_unit: "main_ecu".to_string(),
            domains: vec!["main".to_string(), "mrm".to_string()],
            shared_names: Vec::new(),
            renames: Vec::new(),
        }])
    );
}

#[test]
fn test_malformed_bridge_is_rejected_by_schema() {
    let cases = [
        ("domains: [main, mrm]", "domains: [main]", "/domain_bridges/0/domains"),
        (
            "domains: [main, mrm]",
            "domains: [main, main]",
            "/domain_bridges/0/domains",
        ),
        (
            "    compute_unit: main_ecu\n    domains",
            "    domains",
            "/domain_bridges/0",
        ),
        ("name: mrm_bridge", "name: MrmBridge", "/domain_bridges/0/name"),
    ];
    for (old, new, path) in cases {
        assert!(BRIDGE_SYSTEM.contains(old));
        let message = rejected("malformed_bridge", &BRIDGE_SYSTEM.replace(old, new));
        assert!(message.contains(path), "{message}");
    }
}

#[test]
fn test_domains_of_one_prefix_are_rejected() {
    let message = rejected(
        "one_prefix",
        &BRIDGE_SYSTEM.replace("    prefix: /mrm\n", "    prefix: /main\n"),
    );
    assert!(
        message.contains("'main' and 'mrm' share the prefix '/main'"),
        "{message}"
    );
}

#[test]
fn test_bridged_domain_needs_a_prefix() {
    let message = rejected("needs_prefix", &BRIDGE_SYSTEM.replace("    prefix: /mrm\n", ""));
    assert!(
        message.contains("joins ['mrm'], declared without a prefix"),
        "{message}"
    );
}

#[test]
fn test_resolved_check_rejects_a_contradicting_rename() {
    let cases = [
        (
            "[{from: free, name: /a, as: /b}]",
            "renames '/a' from 'free', which it does not join",
        ),
        (
            "[{from: main, name: /a, as: /b}, {from: main, name: /a, as: /b}]",
            "renames '/a' from 'main' twice",
        ),
        (
            "[{from: main, name: /shared, as: /b}]",
            "renames '/shared', which it also shares",
        ),
    ];
    for (renames, expected) in cases {
        let content = BRIDGE_SYSTEM.replace(
            "    domains: [main, mrm]\n",
            &format!("    domains: [main, mrm]\n    shared_names: [/shared]\n    renames: {renames}\n"),
        );
        let message = rejected("contradicting_rename", &content);
        assert!(message.contains(expected), "{message}");
    }
}

#[test]
fn a_bridge_reads_the_names_it_shares_and_renames() {
    let tmp = TempDir::new("bridge_renames");
    let content = BRIDGE_SYSTEM.replace(
        "    domains: [main, mrm]\n",
        "    domains: [main, mrm]\n    shared_names: [/shared]\n    renames: [{from: main, name: /a, as: /b}]\n",
    );
    let config = parse(&tmp, &content).unwrap();
    let bridge = &config.as_system().unwrap().domain_bridges.as_ref().unwrap()[0];
    assert_eq!(bridge.shared_names, ["/shared"]);
    assert_eq!(bridge.renames.len(), 1);
    assert_eq!(
        (
            bridge.renames[0].origin.as_str(),
            bridge.renames[0].name.as_str(),
            bridge.renames[0].far_name.as_str()
        ),
        ("main", "/a", "/b")
    );
}
