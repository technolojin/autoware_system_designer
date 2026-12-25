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

//! Variants of an E/E architecture as the registry resolves them.

mod common;

use awsd_base::{vlist, vmap, ErrorKind, Value};
use awsd_model::parser::data_parser::ConfigParser;
use awsd_model::registry::config_registry::{ConfigRegistry, RegistryOptions};

use common::{text, write, TempDir};

const TWO_DEVICES: &str = r#"autoware_system_design_format: 0.5.0

name: Bench.ee_architecture

networks:
  - name: control
    subnet: 10.0.1.0/24
  - name: data
    subnet: 10.0.2.0/24

devices:
  - name: ecu_a
    interfaces:
      - {name: eth0, network: control, address: 10.0.1.1}
    environments:
      - {name: host, daemon_port: 8781}
  - name: ecu_b
    interfaces:
      - {name: eth0, network: data, address: 10.0.2.2}
      - {name: eth1, network: control, address: 10.0.1.2}
    environments:
      - {name: host, daemon_port: 8782}

main_environment: ecu_a/host

bindings:
  - {compute_unit: main_ecu, environment: ecu_a/host}
  - {compute_unit: sub_ecu, environment: ecu_b/host}
"#;

const VARIANT: &str = r#"autoware_system_design_format: 0.5.0

name: Bench_lite.ee_architecture

base: Bench.ee_architecture

remove:
  devices:
    - name: ecu_b

override:
  devices:
    - name: ecu_a
      interfaces:
        - {name: mgbe0, network: control, address: 10.0.1.1}
      environments:
        - {name: host, daemon_port: 8781}
        - {name: box, kind: container, daemon_port: 8782}
  bindings:
    - {compute_unit: sub_ecu, environment: ecu_a/box}
"#;

const WIRED: &str = r#"autoware_system_design_format: 0.5.0

name: Bench.ee_architecture

networks:
  - {name: control, subnet: 10.0.1.0/24, carries: [daemon]}
  - {name: sensor, subnet: 10.0.3.0/24}

devices:
  - name: ecu_a
    device: Board.device
    interfaces:
      - name: eth0
        networks:
          - {network: sensor, address: 10.0.3.1}
          - {network: control, address: 10.0.1.1}
    environments:
      - {name: host, daemon_port: 8781}
  - name: ecu_b
    interfaces:
      - {name: eth0, network: sensor, address: 10.0.3.2}
      - {name: eth1, network: control, address: 10.0.1.2}
      - {name: can0, type: can}
    environments:
      - {name: host, daemon_port: 8782}
  - name: lidar
    role: sensor
    interfaces:
      - {name: eth, network: sensor, address: 10.0.3.9}
  - name: vcu
    role: actuator
    interfaces:
      - {name: can, type: can}

connections:
  - link: [ecu_a.switch.p1, lidar.eth]
  - link: [ecu_a.switch.p2, ecu_b.eth0]
  - name: vehicle_can
    bus: [ecu_a.can0, ecu_b.can0, vcu.can]
    bitrate: 500k

time_sync:
  - name: ecus
    profile: ptpv2
    reference: ntp
    grandmaster: ecu_a.eth0
    members: [ecu_b.eth0, lidar.eth]

main_environment: ecu_a/host

bindings:
  - {compute_unit: main_ecu, environment: ecu_a/host}
  - {compute_unit: sub_ecu, environment: ecu_b/host}
  - {peripheral: lidar_front, device: lidar}
  - {peripheral: vcu, device: vcu}
"#;

const VARIANT_HEAD: &str = "autoware_system_design_format: 0.5.0\n\nname: {name}.ee_architecture\n\nbase: \
                            Bench.ee_architecture\n\n";

/// The registry of a base architecture and one variant of it.
fn registry(tmp: &TempDir, base: &str, variant_name: &str, variant: &str) -> ConfigRegistry {
    let base_file = tmp.join("Bench.ee_architecture.yaml");
    write(&base_file, base);
    let variant_file = tmp.join(&format!("{variant_name}.ee_architecture.yaml"));
    write(&variant_file, variant);
    ConfigRegistry::new(&[text(&base_file), text(&variant_file)], RegistryOptions::default()).unwrap()
}

fn names(entries: &Value) -> Vec<Value> {
    entries
        .as_list()
        .unwrap()
        .iter()
        .map(|entry| entry.get("name").cloned().unwrap_or(Value::Null))
        .collect()
}

#[test]
fn test_variant_replaces_devices_and_bindings_by_name() {
    let tmp = TempDir::new("variant_replaces");
    let registry = registry(&tmp, TWO_DEVICES, "Bench_lite", VARIANT);

    let architecture = registry
        .get_ee_architecture("Bench_lite.ee_architecture", None)
        .unwrap();
    let architecture = architecture.as_ee_architecture().unwrap();
    assert_eq!(names(&architecture.devices), [Value::from("ecu_a")]);
    assert_eq!(architecture.main_environment, Value::from("ecu_a/host"));
    assert_eq!(
        architecture.bindings,
        vlist![
            vmap! {"compute_unit" => "main_ecu", "environment" => "ecu_a/host"},
            vmap! {"compute_unit" => "sub_ecu", "environment" => "ecu_a/box"},
        ]
    );
    assert_eq!(architecture.common.name, "Bench_lite");
    // The base is left as written.
    let base = registry.get_ee_architecture("Bench", None).unwrap();
    assert_eq!(
        names(&base.as_ee_architecture().unwrap().devices),
        [Value::from("ecu_a"), Value::from("ecu_b")]
    );
}

#[test]
fn test_variant_keeps_fields_under_override() {
    let tmp = TempDir::new("fields_under_override");
    let content = VARIANT
        .replace("override:\n  devices:", "devices:")
        .replace("\n  bindings:", "\noverride:\n  bindings:");
    let path = tmp.join("Bench_lite.ee_architecture.yaml");
    write(&path, &content);
    let error = ConfigParser::default().parse_entity_file(&text(&path)).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Validation);
    assert!(
        error.message.contains("must be under 'override'") || error.message.contains("Schema validation failed"),
        "{}",
        error.message
    );
}

#[test]
fn test_variant_rebinds_a_peripheral_by_its_name() {
    let tmp = TempDir::new("variant_rebinds");
    let base = WIRED.replacen(
        "  - name: vcu\n",
        "  - name: spare\n    interfaces:\n      - {name: eth, network: sensor}\n  - name: vcu\n",
        1,
    );
    let variant = format!(
        "{}override:\n  connections:\n    - link: [ecu_a.switch.p1, spare.eth]\n      name: spare_link\n  \
         bindings:\n    - {{peripheral: lidar_front, device: spare}}\nremove:\n  time_sync:\n    - name: ecus\n",
        VARIANT_HEAD.replace("{name}", "BenchSpare")
    );
    let registry = registry(&tmp, &base, "BenchSpare", &variant);
    let architecture = registry
        .get_ee_architecture("BenchSpare.ee_architecture", None)
        .unwrap();
    let architecture = architecture.as_ee_architecture().unwrap();
    let peripherals: Vec<Value> = architecture
        .bindings
        .as_list()
        .unwrap()
        .iter()
        .filter(|binding| binding.get("peripheral").is_some())
        .cloned()
        .collect();
    assert_eq!(
        peripherals,
        [
            vmap! {"peripheral" => "lidar_front", "device" => "spare"},
            vmap! {"peripheral" => "vcu", "device" => "vcu"},
        ]
    );
    assert_eq!(architecture.time_sync, vlist![]);
}

#[test]
fn test_variant_removes_and_replaces_unnamed_connections_by_their_endpoints() {
    let tmp = TempDir::new("unnamed_connections");
    let variant = format!(
        "{}override:\n  connections:\n    - {{link: [ecu_b.eth0, ecu_a.switch.p2], bitrate: 100M}}\nremove:\n  \
         connections:\n    - {{link: [lidar.eth, ecu_a.switch.p1]}}\n",
        VARIANT_HEAD.replace("{name}", "BenchSlow")
    );
    let registry = registry(&tmp, WIRED, "BenchSlow", &variant);
    let architecture = registry.get_ee_architecture("BenchSlow.ee_architecture", None).unwrap();
    let architecture = architecture.as_ee_architecture().unwrap();
    let connections = architecture.connections.as_list().unwrap();
    assert_eq!(
        connections[0],
        vmap! {"link" => vlist!["ecu_b.eth0", "ecu_a.switch.p2"], "bitrate" => "100M"}
    );
    assert_eq!(
        names(&architecture.connections),
        [Value::Null, Value::from("vehicle_can")]
    );
}

#[test]
fn test_variant_keeps_a_binding_that_is_no_mapping_for_the_resolver_to_reject() {
    let tmp = TempDir::new("binding_no_mapping");
    let variant = format!(
        "{}override:\n  bindings:\n    - sub_ecu\n",
        VARIANT_HEAD.replace("{name}", "BenchOdd")
    );
    let registry = registry(&tmp, TWO_DEVICES, "BenchOdd", &variant);
    let architecture = registry.get_ee_architecture("BenchOdd.ee_architecture", None).unwrap();
    let bindings = architecture
        .as_ee_architecture()
        .unwrap()
        .bindings
        .as_list()
        .unwrap()
        .clone();
    assert_eq!(bindings.len(), 3);
    assert_eq!(bindings[2], Value::from("sub_ecu"));
}
