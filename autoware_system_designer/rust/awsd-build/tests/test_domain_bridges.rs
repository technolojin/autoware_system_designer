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

//! Domain bridges: the checks of a resolved system, the QoS a bridge takes, far-side names and the topology.

mod common;

use awsd_base::common::naming::generate_unique_id;
use awsd_base::{vmap, ErrorKind, Value};
use awsd_build::builder::domain_bridges::{bridged_qos, check_domain_bridges, far_side_name, DomainTopology};
use awsd_build::builder::instances::Instance;
use awsd_model::model::config::{Config, DomainBridge, SystemConfig};
use awsd_model::model::namespace::Namespace;
use awsd_model::parser::data_parser::ConfigParser;

use common::TempDir;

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

fn parse(test: &str) -> SystemConfig {
    let tmp = TempDir::new(test);
    let path = tmp.write("Probe.system.yaml", BRIDGE_SYSTEM);
    match ConfigParser::default().parse_entity_file(&path).expect("system") {
        Config::System(system) => system,
        other => panic!("{} is no system", other.full_name),
    }
}

fn bridge(config: &mut SystemConfig) -> &mut DomainBridge {
    config
        .domain_bridges
        .as_mut()
        .and_then(|bridges| bridges.first_mut())
        .expect("bridge")
}

fn rejected(config: &SystemConfig) -> String {
    let error = check_domain_bridges(config).expect_err("rejected bridge");
    assert_eq!(error.kind, ErrorKind::Validation);
    error.to_string()
}

#[test]
fn test_parsed_bridges_pass_the_resolved_check() {
    check_domain_bridges(&parse("parsed")).expect("valid bridges");
}

#[test]
fn test_resolved_check_rejects_a_bridge_that_cannot_run() {
    type Change = fn(&mut DomainBridge);
    let cases: [(Change, &str); 5] = [
        (|bridge| bridge.r#type = "pipe".to_string(), "unsupported type 'pipe'"),
        (
            |bridge| bridge.compute_unit = "lost_ecu".to_string(),
            "undeclared compute unit 'lost_ecu'",
        ),
        (
            |bridge| bridge.compute_unit = "remote_ecu".to_string(),
            "offboard compute unit 'remote_ecu'",
        ),
        (
            |bridge| bridge.domains = vec!["main".to_string(), "ghost".to_string()],
            "undeclared communication domain(s) ['ghost']",
        ),
        (
            |bridge| bridge.domains = vec!["main".to_string(), "free".to_string()],
            "['free'], declared without an identifier",
        ),
    ];
    for (change, message) in cases {
        let mut config = parse("cannot_run");
        change(bridge(&mut config));
        let text = rejected(&config);
        assert!(text.contains("mrm_bridge") && text.contains(message), "{text}");
    }
}

#[test]
fn test_resolved_check_rejects_two_bridges_of_one_domain_pair() {
    let mut config = parse("two_bridges");
    let mut second = bridge(&mut config).clone();
    second.name = "second".to_string();
    second.domains = vec!["mrm".to_string(), "main".to_string()];
    config.domain_bridges.as_mut().expect("bridges").push(second);
    let text = rejected(&config);
    assert!(
        text.contains("'second'") && text.contains("'mrm_bridge' joins already"),
        "{text}"
    );
}

#[test]
fn test_resolved_system_reports_a_domain_without_an_identifier() {
    let mut config = parse("no_identifier");
    config.communication_domains.as_mut().expect("domains")[1].id = None;
    let text = rejected(&config);
    assert!(text.contains("joins ['mrm'], declared without an identifier"), "{text}");
}

#[test]
fn test_bridge_takes_the_weakest_qos_and_the_history_of_the_publishers() {
    let latched_without_depth = || vmap! {"reliability" => "reliable", "durability" => "transient_local"};
    let latched = |depth: i64| vmap! {"reliability" => "reliable", "durability" => "transient_local", "depth" => depth};
    let reliable_latched = || latched(1);
    let cases: Vec<(Vec<Value>, Option<Value>)> = vec![
        (vec![reliable_latched()], Some(reliable_latched())),
        (
            vec![
                reliable_latched(),
                vmap! {"reliability" => "best_effort", "durability" => "volatile", "depth" => 5i64},
            ],
            Some(vmap! {"reliability" => "best_effort", "durability" => "volatile", "depth" => 10i64}),
        ),
        (vec![reliable_latched(); 3], Some(latched(10))),
        (vec![reliable_latched(); 12], Some(latched(12))),
        (vec![reliable_latched(), latched_without_depth()], Some(latched(11))),
        (vec![latched_without_depth()], Some(latched_without_depth())),
        (vec![latched_without_depth(); 12], Some(latched(120))),
        (
            vec![vmap! {"reliability" => "reliable", "durability" => "volatile", "depth" => 1i64}],
            Some(vmap! {"reliability" => "reliable", "durability" => "volatile", "depth" => 10i64}),
        ),
        (vec![reliable_latched(), Value::Null], None),
        (vec![vmap! {"reliability" => "reliable"}], None),
        (
            vec![vmap! {"reliability" => "system_default", "durability" => "volatile"}],
            None,
        ),
        (Vec::new(), None),
    ];
    for (declared, expected) in cases {
        assert_eq!(bridged_qos(&declared).expect("qos"), expected, "{declared:?}");
    }
}

#[test]
fn test_copy_of_a_path_stays_in_its_domain() {
    let path = Namespace::with_domain(["sensing".to_string(), "lidar".to_string()], "mrm");
    assert_eq!(path.clone().domain(), "mrm");
    assert_eq!(Namespace::of(["sensing".to_string(), "lidar".to_string()]).domain(), "");
    // Equal paths of two domains get distinct ids.
    let segments = ["sensing", "lidar"];
    assert_ne!(
        generate_unique_id(&segments, "mrm", &["port", "input"]),
        generate_unique_id(&segments, "main", &["port", "input"])
    );

    let instance = Instance::new("lidar", None, &["sensing"], 0).expect("instance");
    instance.set_communication_domain("mrm");
    instance.set_resolved_path(&["sensing", "lidar_top"]);
    assert_eq!(instance.communication_domain(), "mrm");
    assert_eq!(instance.path(), "/sensing/lidar_top");
}

#[test]
fn test_far_side_name_follows_the_rule_of_the_bridge_type() {
    let mut config = parse("far_side");
    let bridge = bridge(&mut config);
    bridge.domains = vec!["main".to_string(), "sub".to_string()];
    assert_eq!(
        far_side_name(bridge, "/vehicle/status", "/sub", false).expect("topic"),
        "/sub/vehicle/status"
    );
    assert_eq!(
        far_side_name(bridge, "/control/reset", "/sub", true).expect("service"),
        "/to_sub/control/reset"
    );
}

#[test]
fn test_topology_finds_the_bridge_of_two_domains() {
    let topology = DomainTopology::of(&parse("topology"));
    assert_eq!(topology.bridges.len(), 1);
    let name = |bridge: Option<&DomainBridge>| bridge.map(|bridge| bridge.name.clone());
    assert_eq!(
        name(topology.bridge_between(Some("main"), Some("mrm"))).as_deref(),
        Some("mrm_bridge")
    );
    assert_eq!(
        name(topology.bridge_between(Some("mrm"), Some("main"))).as_deref(),
        Some("mrm_bridge")
    );
    assert!(topology.bridge_between(Some("main"), Some("main")).is_none());
    assert!(topology.bridge_between(Some("main"), Some("ghost")).is_none());
    assert_eq!(topology.unit_domains["mrm_ecu"].as_deref(), Some("mrm"));
    assert_eq!(topology.prefixes["mrm"].as_deref(), Some("/mrm"));
}
