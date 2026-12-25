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

//! Compute units and communication domains of a system as the parser reads them and the schema checks them.

mod common;

use awsd_base::{ErrorKind, Result};
use awsd_model::model::config::{CommunicationDomain, ComputeUnit, Config};
use awsd_model::parser::data_parser::ConfigParser;

use common::{text, write, TempDir};

const SYSTEM_HEAD: &str = r#"autoware_system_design_format: 0.5.0

name: Probe.system

modes:
  - name: default
    default: true
  - name: sim

compute_units:
  - name: main_ecu
  - name: sub_ecu
    kind: offboard
"#;

const COMPONENTS: &str = r#"
components:
  - name: a
    entity: A.node
    compute_unit: main_ecu

connections: []
"#;

const DOMAIN_SYSTEM: &str = r#"autoware_system_design_format: 0.5.0

name: Probe.system

communication_domains:
  - name: main
    id: {main_id}
  - name: mrm
    id: {mrm_id}
  - name: free

compute_units:
  - name: main_ecu
    communication_domain: {unit_domain}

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

fn domain_system(main_id: &str, mrm_id: &str, unit_domain: &str) -> String {
    DOMAIN_SYSTEM
        .replace("{main_id}", main_id)
        .replace("{mrm_id}", mrm_id)
        .replace("{unit_domain}", unit_domain)
}

/// The message of the validation error the parser gives for a design.
fn rejected(test: &str, content: &str) -> String {
    let tmp = TempDir::new(test);
    let error = parse(&tmp, content).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Validation);
    error.message.clone()
}

#[test]
fn test_unknown_kind_is_rejected_by_schema() {
    let message = rejected(
        "unknown_kind",
        "autoware_system_design_format: 0.5.0\n\nname: Probe.system\n\ncompute_units:\n  - name: main_ecu\n    kind: \
         dummy\n\ncomponents:\n  - name: a\n    entity: A.node\n    compute_unit: main_ecu\n\nconnections: []\n",
    );
    assert!(message.contains("/compute_units/0/kind"), "{message}");
}

#[test]
fn test_invalid_unit_name_is_rejected_by_schema() {
    for name in ["Main_ECU", "1st_ecu", "main-ecu", "main/ecu", ""] {
        let message = rejected(
            "invalid_unit_name",
            &format!(
                "autoware_system_design_format: 0.5.0\n\nname: Probe.system\n\ncompute_units:\n  - name: \
                 \"{name}\"\n\ncomponents:\n  - name: a\n    entity: A.node\n    compute_unit: \
                 \"{name}\"\n\nconnections: []\n"
            ),
        );
        assert!(message.contains("/compute_units/0/name"), "{message}");
    }
}

#[test]
fn test_parser_builds_typed_compute_units() {
    let tmp = TempDir::new("typed_compute_units");
    let config = parse(&tmp, &format!("{SYSTEM_HEAD}{COMPONENTS}")).unwrap();
    let system = config.as_system().unwrap();
    let mut sub_ecu = ComputeUnit::new("sub_ecu");
    sub_ecu.kind = "offboard".to_string();
    assert_eq!(system.compute_units, Some(vec![ComputeUnit::new("main_ecu"), sub_ecu]));
    assert_eq!(system.compute_units.as_ref().unwrap()[0].kind, "onboard");
}

#[test]
fn test_parser_builds_typed_communication_domains() {
    let tmp = TempDir::new("typed_communication_domains");
    let config = parse(&tmp, &domain_system("1", "3", "main")).unwrap();
    let system = config.as_system().unwrap();
    let domain = |name: &str, id: Option<i64>| CommunicationDomain {
        name: name.to_string(),
        id,
        ..Default::default()
    };
    assert_eq!(
        system.communication_domains,
        Some(vec![
            domain("main", Some(1)),
            domain("mrm", Some(3)),
            domain("free", None)
        ])
    );
    let mut main_ecu = ComputeUnit::new("main_ecu");
    main_ecu.communication_domain = Some("main".to_string());
    assert_eq!(system.compute_units, Some(vec![main_ecu]));
}

#[test]
fn test_invalid_domain_id_is_rejected_by_schema() {
    for value in ["-1", "1.5", "true", "\"1\""] {
        let message = rejected("invalid_domain_id", &domain_system(value, "3", "main"));
        assert!(message.contains("/communication_domains/0/id"), "{message}");
    }
}
