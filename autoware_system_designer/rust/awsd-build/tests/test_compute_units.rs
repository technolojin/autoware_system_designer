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

//! Compute unit and communication domain rules on a resolved system.

mod common;

use awsd_base::log::capture;
use awsd_base::{vmap, ErrorKind};
use awsd_build::builder::compute_units::{
    apply_default_communication_domain, check_communication_domains, check_component_compute_units,
    communication_domain_records, compute_unit_names, compute_unit_records, default_communication_domain,
    deployment_compute_unit_records, warn_default_communication_domains,
};
use awsd_model::model::config::{Component, ComputeUnit, Config, SystemConfig};
use awsd_model::parser::data_parser::ConfigParser;

use common::{warnings, TempDir};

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
    id: 1
  - name: mrm
    id: 3
  - name: free

compute_units:
  - name: main_ecu
    communication_domain: main

components:
  - name: a
    entity: A.node
    compute_unit: main_ecu

connections: []
"#;

fn parse(tmp: &TempDir, content: &str) -> SystemConfig {
    let path = tmp.write("Probe.system.yaml", content);
    match ConfigParser::default().parse_entity_file(&path).expect("system") {
        Config::System(config) => config,
        other => panic!("not a system: {}", other.entity_type),
    }
}

fn unit(name: &str, communication_domain: Option<&str>) -> ComputeUnit {
    let mut entry = vmap! {"name" => name};
    if let (Some(domain), Some(fields)) = (communication_domain, entry.as_map_mut()) {
        fields.insert("communication_domain", domain);
    }
    ComputeUnit::from_dict(&entry).expect("unit")
}

#[test]
fn test_resolved_check_rejects_invalid_unit_name() {
    let tmp = TempDir::new("invalid_unit_name");
    let mut config = parse(&tmp, SYSTEM_HEAD);
    config
        .compute_units
        .as_mut()
        .expect("units")
        .push(unit("Sim-ECU", None));
    let error = check_component_compute_units(&config).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Validation);
    assert!(error
        .message
        .starts_with("Invalid compute unit name 'Sim-ECU'; expected ^[a-z][a-z0-9_]*$ (source= "));
    assert!(
        error.message.ends_with("yaml_path=/compute_units/2/name)"),
        "{}",
        error.message
    );
}

#[test]
fn test_resolved_check_names_component_and_unit() {
    let tmp = TempDir::new("component_and_unit");
    let mut config = parse(&tmp, SYSTEM_HEAD);
    check_component_compute_units(&config).expect("bound components");
    let late = Component::from_dict(&vmap! {"name" => "late", "entity" => "L.node", "compute_unit" => "ghost_ecu"})
        .expect("component");
    config.components.as_mut().expect("components").push(late);
    let error = check_component_compute_units(&config).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Validation);
    assert!(error.message.contains("late"), "{}", error.message);
    assert!(error.message.contains("ghost_ecu"), "{}", error.message);
}

#[test]
fn test_parsed_communication_domains_pass_the_resolved_check() {
    let tmp = TempDir::new("domains_pass");
    let config = parse(&tmp, DOMAIN_SYSTEM);
    check_communication_domains(&config).expect("declared domains");
}

#[test]
fn test_resolved_check_rejects_shared_identifiers_and_undeclared_domains() {
    let tmp = TempDir::new("shared_identifiers");
    let mut config = parse(&tmp, DOMAIN_SYSTEM);
    config
        .compute_units
        .as_mut()
        .expect("units")
        .push(unit("late_ecu", Some("ghost")));
    let error = check_communication_domains(&config).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Validation);
    assert!(
        error.message.contains("late_ecu") && error.message.contains("ghost"),
        "{}",
        error.message
    );

    let mut config = parse(&tmp, DOMAIN_SYSTEM);
    config.communication_domains.as_mut().expect("domains")[1].id = Some(1);
    let error = check_communication_domains(&config).unwrap_err();
    assert!(error.message.contains("'main' and 'mrm'"), "{}", error.message);
}

#[test]
fn a_system_without_units_passes_the_component_check() {
    let config = SystemConfig::default();
    check_component_compute_units(&config).expect("no units");
    assert!(compute_unit_names(&config).is_empty());
    assert!(compute_unit_records(&config, true).is_empty());
    assert!(communication_domain_records(&config).is_empty());
    assert_eq!(default_communication_domain(&config), None);
}

#[test]
fn units_without_a_domain_run_in_the_default_one() {
    let tmp = TempDir::new("default_domain");
    let mut config = parse(&tmp, DOMAIN_SYSTEM);
    config
        .compute_units
        .as_mut()
        .expect("units")
        .push(unit("sub_ecu", None));
    assert_eq!(default_communication_domain(&config).as_deref(), Some("main"));

    let records = compute_unit_records(&config, true);
    assert_eq!(
        records[1].py_repr(),
        "{'name': 'sub_ecu', 'kind': 'onboard', 'description': '', 'requires': [], 'communication_domain': 'main', \
         'domain_id': 1}"
    );
    let plain = compute_unit_records(&config, false);
    assert_eq!(plain[1].get("domain_id"), None);
    assert_eq!(
        deployment_compute_unit_records([&config, &config]).len(),
        2,
        "a unit of several modes is listed once"
    );
    assert_eq!(
        communication_domain_records(&config)[2].py_repr(),
        "{'name': 'free', 'description': ''}"
    );

    let (defaulted, records) = capture(|| {
        let defaulted = apply_default_communication_domain(&mut config);
        warn_default_communication_domains(&defaulted);
        defaulted
    });
    assert_eq!(defaulted.get("sub_ecu").map(String::as_str), Some("main"));
    assert_eq!(defaulted.len(), 1);
    assert_eq!(
        config.compute_units.as_ref().expect("units")[1]
            .communication_domain
            .as_deref(),
        Some("main")
    );
    assert_eq!(
        warnings(&records),
        ["Compute unit 'sub_ecu' declares no communication domain; it runs in the default communication domain 'main'"]
    );
}
