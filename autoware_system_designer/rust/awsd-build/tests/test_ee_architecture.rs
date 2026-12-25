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

//! E/E architecture: checks of the description against a system, and what the resolution derives.

mod common;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use awsd_base::log::{capture, Level, Record};
use awsd_base::{json, vmap, Error, ErrorKind, Value};
use awsd_build::builder::ee_architecture::{
    cross_unit_pairs, parse_bitrate, peripheral_arguments, resolve_ee_architecture, system_units, topic_flows, EeError,
    EeResult,
};
use awsd_build::builder::modes::mode_configurations;
use awsd_export::artifacts::{load_build_artifacts, BuildArtifacts};
use awsd_model::model::config::{Config, EeArchitectureConfig, SystemConfig};
use awsd_model::parser::data_parser::ConfigParser;
use awsd_model::registry::config_registry::{ConfigRegistry, RegistryOptions};
use indexmap::IndexMap;

use common::design::{replace_in_file, write_text};
use common::pipeline_harness::{run_pipeline, stage_case, PipelineRun};
use common::TempDir;

macro_rules! head {
    () => {
        "autoware_system_design_format: 0.5.0\n\nname: Bench.ee_architecture\n"
    };
}

const HEAD: &str = head!();

const TWO_DEVICES: &str = concat!(
    head!(),
    r#"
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
"#
);

const ONE_DEVICE: &str = concat!(
    head!(),
    r#"
devices:
  - name: ecu
    environments:
      - {name: main, kind: container, shared_memory: %(main)s, daemon_port: 8781}
      - {name: sub, kind: container, shared_memory: %(sub)s, daemon_port: 8782}

main_environment: ecu/main

bindings:
  - {compute_unit: main_ecu, environment: ecu/main}
  - {compute_unit: sub_ecu, environment: ecu/sub}
"#
);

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

const SWITCH_DEVICE: &str = r#"autoware_system_design_format: 0.5.0

name: Switch.device

role: switch
interfaces:
  - {name: p0, bitrate: 10G}
  - {name: p1, bitrate: 10G}
  - {name: p2, bitrate: 10G}
"#;

const BOARD_DEVICE: &str = r#"autoware_system_design_format: 0.5.0

name: Board.device

role: ecu
hardware: x86_64
interfaces:
  - {name: eth0, bitrate: 1G}
  - {name: can0, type: can}
environments:
  - {name: host, provides: [gpu]}
parts:
  - {name: switch, device: Switch.device}
connections:
  - link: [eth0, switch.p0]
"#;

const WIRED: &str = concat!(
    head!(),
    r#"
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
"#
);

const PERIPHERALS: &str = r#"
peripherals:
  - {name: lidar_front, component: talker}
  - {name: vcu, component: listener}
"#;

const CHAINED: &str = r#"
  - name: can_side
    source: ecus
    grandmaster: ecu_b.can0
    members: [vcu.can]
"#;

const NODE_PERIPHERALS: &str = r#"
peripherals:
  - name: lidar_front
    node: /talker
    parameters:
      - {name: sensor_ip, value: address}
      - {name: host_ip, value: host_address}
      - {name: interface, value: host_interface}
  - name: vcu
    node: /listener
    parameters:
      - {name: can_interface, value: host_interface}
"#;

const GATEWAY_PERIPHERALS: &str = r#"
peripherals:
  - name: lidar_front
    node: /listener
  - name: vcu
    node: [/talker, /listener]
    parameters:
      - {name: can_interface, value: host_interface}
"#;

const DESCRIBED: &str = concat!(
    head!(),
    r#"
networks:
  - {name: fast, subnet: 10.0.1.0/24, carries: [daemon]}
  - {name: slow, subnet: 10.0.2.0/24, vlan: 500, gateway: 10.0.2.254}

devices:
  - name: ecu_a
    compute: {processor: Core i9, cores: 24, memory: 128G, gpu: RTX, gpu_memory: 20G}
    interfaces:
      - {name: eth0, network: slow, address: 10.0.2.1, bitrate: 1G, priority: 0}
      - {name: eth1, network: fast, address: 10.0.1.1, bitrate: 10G, mtu: 9000, priority: 1}
    environments:
      - {name: host, daemon_port: 8781, os: Ubuntu 24.04}
  - name: ecu_b
    interfaces:
      - {name: eth0, network: slow, address: 10.0.2.2, bitrate: 1G, priority: 0}
      - {name: eth1, network: fast, address: 10.0.1.2, bitrate: 10G, mtu: 1500, priority: 1}
    environments:
      - {name: host, daemon_port: 8782}
  - {name: hub_slow, role: switch}
  - {name: hub_fast, role: switch}

connections:
  - link: [ecu_a.eth0, hub_slow]
  - link: [ecu_b.eth0, hub_slow]
  - link: [ecu_a.eth1, hub_fast]
  - link: [ecu_b.eth1, hub_fast]

main_environment: ecu_a/host

bindings:
  - {compute_unit: main_ecu, environment: ecu_a/host}
  - {compute_unit: sub_ecu, environment: ecu_b/host}
"#
);

const NULL: &Value = &Value::Null;

// ---------------------------------------------------------------------------------------------------------------
// Values of a record

fn j(text: &str) -> Value {
    json::loads(text).expect("json")
}

/// The value at a path of keys and list positions joined by `/`; a null where a step is missing.
fn at<'a>(value: &'a Value, path: &str) -> &'a Value {
    let mut current = value;
    for step in path.split('/') {
        current = match current {
            Value::List(items) => step
                .parse::<usize>()
                .ok()
                .and_then(|index| items.get(index))
                .unwrap_or(NULL),
            _ => current.get(step).unwrap_or(NULL),
        };
    }
    current
}

/// The entries of a list by the text of one of their fields; the last of the entries sharing one.
fn keyed<'a>(list: &'a Value, key: &str) -> IndexMap<String, &'a Value> {
    list.items()
        .iter()
        .map(|entry| (at(entry, key).py_str(), entry))
        .collect()
}

/// One field of every entry of a list.
fn column(list: &Value, key: &str) -> Vec<Value> {
    list.items().iter().map(|entry| at(entry, key).clone()).collect()
}

fn strings(list: &Value) -> Vec<String> {
    list.items().iter().map(Value::py_str).collect()
}

fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names
}

/// Flows of an analysis by the names of their source and target.
fn flows_by_ends(analysis: &Value) -> IndexMap<(String, String), &Value> {
    at(analysis, "flows")
        .items()
        .iter()
        .map(|flow| {
            (
                (at(flow, "source/name").py_str(), at(flow, "target/name").py_str()),
                flow,
            )
        })
        .collect()
}

fn ends(source: &str, target: &str) -> (String, String) {
    (source.to_string(), target.to_string())
}

// ---------------------------------------------------------------------------------------------------------------
// Design files of a test

fn system_file() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test/fixtures/designs/compute_units/units_pkg/Multi.system.yaml")
}

fn system_text() -> String {
    std::fs::read_to_string(system_file()).expect("system fixture")
}

fn parse(path: &str) -> Result<Config, Box<Error>> {
    ConfigParser::default().parse_entity_file(path)
}

fn parse_system(path: &str) -> SystemConfig {
    parse(path).expect("system file").as_system().expect("system").clone()
}

fn system() -> SystemConfig {
    parse_system(system_file().to_str().expect("path"))
}

fn written_system(tmp: &TempDir, text: &str) -> SystemConfig {
    parse_system(&tmp.write("Multi.system.yaml", text))
}

fn architecture(tmp: &TempDir, text: &str) -> EeResult<EeArchitectureConfig> {
    let path = tmp.write("Bench.ee_architecture.yaml", text);
    Ok(parse(&path)?.as_ee_architecture().expect("architecture").clone())
}

fn try_resolve(tmp: &TempDir, text: &str) -> EeResult<Value> {
    resolve_ee_architecture(&architecture(tmp, text)?, &system(), None, None, None)
}

fn accepted(result: EeResult<Value>) -> Value {
    result.unwrap_or_else(|error| panic!("{}: {}", error.class_name(), error.message()))
}

/// The message of the validation error a resolution ends with.
fn refused(result: EeResult<Value>) -> String {
    let error = result.expect_err("the description is rejected");
    assert!(error.is_validation(), "{}: {}", error.class_name(), error.message());
    error.message().to_string()
}

fn resolve(tmp: &TempDir, text: &str) -> Value {
    accepted(try_resolve(tmp, text))
}

fn rejected(tmp: &TempDir, text: &str) -> String {
    refused(try_resolve(tmp, text))
}

/// Messages of the warnings and errors logged while `work` runs.
fn warned<T>(work: impl FnOnce() -> T) -> Vec<String> {
    let (_, records) = capture(work);
    messages(&records)
}

fn messages(records: &[Record]) -> Vec<String> {
    records
        .iter()
        .filter(|record| record.level >= Level::Warning)
        .map(|record| record.message.clone())
        .collect()
}

type Devices = IndexMap<String, Rc<Config>>;

fn devices_of(tmp: &TempDir, directory: &str, entities: &[(&str, &str)]) -> Devices {
    let mut devices = Devices::new();
    for (name, text) in entities {
        let path = tmp.write(&format!("{directory}{name}.device.yaml"), text);
        devices.insert(format!("{name}.device"), Rc::new(parse(&path).expect("device file")));
    }
    devices
}

fn lookup_in(devices: Devices) -> impl Fn(&Value) -> EeResult<Rc<Config>> {
    move |name: &Value| match name.as_str().and_then(|name| devices.get(name)) {
        Some(device) => Ok(device.clone()),
        None => Err(EeError::from(Error::validation(format!(
            "Device '{}' not found",
            name.py_str()
        )))),
    }
}

fn device_lookup(tmp: &TempDir) -> impl Fn(&Value) -> EeResult<Rc<Config>> {
    lookup_in(devices_of(
        tmp,
        "",
        &[("Switch", SWITCH_DEVICE), ("Board", BOARD_DEVICE)],
    ))
}

fn system_with_peripherals(tmp: &TempDir, peripherals: &str) -> SystemConfig {
    let text = system_text().replacen("\ncomponents:\n", &format!("{peripherals}\ncomponents:\n"), 1);
    written_system(tmp, &text)
}

fn structures(modes: &[(&str, Value)]) -> IndexMap<String, Value> {
    modes
        .iter()
        .map(|(mode, structure)| (mode.to_string(), structure.clone()))
        .collect()
}

fn try_wired(
    tmp: &TempDir,
    text: &str,
    peripherals: &str,
    structures: Option<&IndexMap<String, Value>>,
) -> EeResult<Value> {
    let system = system_with_peripherals(tmp, peripherals);
    let architecture = architecture(tmp, text)?;
    let lookup = device_lookup(tmp);
    resolve_ee_architecture(&architecture, &system, Some(&lookup), structures, None)
}

fn resolve_wired(tmp: &TempDir, text: &str, peripherals: &str) -> Value {
    accepted(try_wired(tmp, text, peripherals, None))
}

fn wired_rejected(tmp: &TempDir, text: &str, peripherals: &str) -> String {
    refused(try_wired(tmp, text, peripherals, None))
}

/// System structure of one mode: the talker on main_ecu publishing to the listener on sub_ecu.
fn structure(nodes: &[&str]) -> Value {
    let talker = j(
        r#"{"path": "/talker", "entity_type": "node", "compute_unit": "main_ecu", "out_ports": [
        {"unique_id": "out_chatter", "role": "publisher", "port_path": "/talker/output/chatter", "topic": "/chatter",
         "message_type": "std_msgs/msg/String", "event": {"frequency_hz": 10.0}}]}"#,
    );
    let listener = j(
        r#"{"path": "/listener", "entity_type": "node", "compute_unit": "sub_ecu", "in_ports": [
        {"unique_id": "in_chatter", "role": "subscriber", "port_path": "/listener/input/chatter"}]}"#,
    );
    let children: Vec<Value> = nodes
        .iter()
        .map(|path| {
            if *path == "/talker" {
                talker.clone()
            } else {
                listener.clone()
            }
        })
        .collect();
    vmap! {
        "children" => Value::List(children),
        "links" => j(r#"[{"from_port_id": "out_chatter", "to_port_id": "in_chatter"}]"#),
    }
}

fn whole_structure() -> Value {
    structure(&["/talker", "/listener"])
}

// ---------------------------------------------------------------------------------------------------------------

#[test]
fn test_environments_carry_units_namespace_and_reach_address() {
    let tmp = TempDir::new("environments_carry");
    let record = resolve(&tmp, TWO_DEVICES);
    assert_eq!(at(&record, "name").as_str(), Some("Bench"));
    assert_eq!(at(&record, "main_environment").as_str(), Some("ecu_a/host"));
    let environments = keyed(at(&record, "environments"), "id");
    assert_eq!(at(environments["ecu_a/host"], "compute_units"), &j(r#"["main_ecu"]"#));
    assert_eq!(at(environments["ecu_b/host"], "compute_units"), &j(r#"["sub_ecu"]"#));
    assert_eq!(
        at(environments["ecu_b/host"], "network_namespace").as_str(),
        Some("ecu_b")
    );
    // The address on the network the main environment's device is on, not the first interface's.
    assert_eq!(at(environments["ecu_b/host"], "address").as_str(), Some("10.0.1.2"));
    assert_eq!(at(environments["ecu_b/host"], "kind").as_str(), Some("host"));
    assert_eq!(at(environments["ecu_b/host"], "shared_memory"), &Value::Bool(false));
}

#[test]
fn test_environment_with_its_own_network_is_its_own_namespace() {
    let tmp = TempDir::new("own_network");
    let text = TWO_DEVICES
        .replace(
            "      - {name: host, daemon_port: 8782}",
            "      - {name: host, daemon_port: 8782}\n      - {name: box, kind: container, network: own, address: \
             10.0.1.3, daemon_port: 8783}",
        )
        .replace("environment: ecu_b/host", "environment: ecu_b/box");
    let record = resolve(&tmp, &text);
    let environments = keyed(at(&record, "environments"), "id");
    assert_eq!(
        at(environments["ecu_b/box"], "network_namespace").as_str(),
        Some("ecu_b/box")
    );
    assert_eq!(at(environments["ecu_b/box"], "address").as_str(), Some("10.0.1.3"));
    assert_eq!(at(environments["ecu_b/box"], "compute_units"), &j(r#"["sub_ecu"]"#));
    assert_eq!(at(environments["ecu_b/host"], "compute_units"), &j("[]"));
}

#[test]
fn test_rejected_descriptions() {
    let cases = [
        (
            "  - {compute_unit: sub_ecu, environment: ecu_b/host}\n",
            "",
            "['sub_ecu']",
        ),
        ("compute_unit: sub_ecu", "compute_unit: remote_ecu", "offboard"),
        ("compute_unit: sub_ecu", "compute_unit: ghost_ecu", "no compute unit"),
        (
            "compute_unit: sub_ecu",
            "compute_unit: main_ecu",
            "bound more than once",
        ),
        (
            "environment: ecu_b/host",
            "environment: ecu_b/guest",
            "undeclared environment",
        ),
        ("main_environment: ecu_a/host\n", "", "main_environment"),
        (
            "main_environment: ecu_a/host",
            "main_environment: ecu_c/host",
            "not declared",
        ),
        ("daemon_port: 8782", "kind: host", "daemon_port"),
        ("daemon_port: 8782", "daemon_port: 8781", "more than one environment"),
        ("network: data", "network: backbone", "undeclared network"),
        ("address: 10.0.2.2", "address: 10.0.3.2", "outside"),
        ("address: 10.0.1.2", "address: 10.0.1.1", "more than once"),
        (
            "{name: host, daemon_port: 8782}",
            "{name: host, network: own, daemon_port: 8782}",
            "needs an address",
        ),
        (
            "{name: host, daemon_port: 8782}",
            "{name: host, address: 10.0.1.9, daemon_port: 8782}",
            "takes no address",
        ),
        ("  - name: ecu_b\n", "  - name: ecu_a\n", "duplicate device"),
        (
            "  - name: ecu_b\n",
            "  - name: ecu_b\n    role: swich\n",
            "device 'ecu_b' has unknown role 'swich'",
        ),
        ("daemon_port: 8782", "daemon_port: '8782'", "invalid daemon_port"),
        ("daemon_port: 8782", "daemon_port: 8782.5", "invalid daemon_port"),
        (
            "{name: host, daemon_port: 8782}",
            "{name: host, network: bridge, daemon_port: 8782}",
            "invalid network",
        ),
    ];
    let tmp = TempDir::new("rejected_descriptions");
    for (old, new, expected) in cases {
        assert!(TWO_DEVICES.contains(old), "{old}");
        let message = rejected(&tmp, &TWO_DEVICES.replace(old, new));
        assert!(message.contains(expected), "{new:?}: {message}");
    }
}

#[test]
fn test_an_address_may_repeat_on_another_network() {
    let tmp = TempDir::new("address_may_repeat");
    let text = TWO_DEVICES
        .replace("subnet: 10.0.2.0/24", "subnet: 10.0.1.0/24")
        .replace("address: 10.0.2.2", "address: 10.0.1.1");
    let record = resolve(&tmp, &text);
    let devices = keyed(at(&record, "wiring/devices"), "id");
    assert_eq!(
        at(devices["ecu_b"], "interfaces/0/attachments"),
        &j(r#"[{"network": "data", "address": "10.0.1.1"}]"#)
    );

    let own = ", network: own, address: 10.0.1.1, daemon_port: 8782}";
    let message = rejected(&tmp, &TWO_DEVICES.replace(", daemon_port: 8782}", own));
    assert!(message.contains("more than once"), "{message}");
}

#[test]
fn test_fields_outside_the_resolver_pass_unchecked() {
    let tmp = TempDir::new("fields_outside");
    let text = TWO_DEVICES.replace(
        "      - {name: host, daemon_port: 8782}",
        "      - {name: host, daemon_port: 8782, cpus: 8}",
    );
    assert!(text.contains("cpus: 8"));
    let record = resolve(&tmp, &format!("{text}notes: draft\n"));
    assert_eq!(at(&record, "name").as_str(), Some("Bench"));
}

#[test]
fn test_remote_environment_needs_an_address() {
    let tmp = TempDir::new("remote_needs_address");
    let text = TWO_DEVICES
        .replace(", address: 10.0.2.2", "")
        .replace(", address: 10.0.1.2", "");
    let message = rejected(&tmp, &text);
    assert!(message.contains("no address"), "{message}");
}

#[test]
fn test_one_environment_needs_no_daemon_port_or_main() {
    let tmp = TempDir::new("one_environment");
    let text = format!(
        "{HEAD}{}",
        r#"
devices:
  - name: pc
    environments:
      - name: host

bindings:
  - {compute_unit: main_ecu, environment: pc/host}
  - {compute_unit: sub_ecu, environment: pc/host}
"#
    );
    let record = resolve(&tmp, &text);
    assert!(at(&record, "main_environment").is_null());
    assert_eq!(
        at(&record, "environments/0/compute_units"),
        &j(r#"["main_ecu", "sub_ecu"]"#)
    );
}

/// Shared memory warnings of a resolution, read off the logger of the resolver.
fn shared_memory_warnings(tmp: &TempDir, text: &str) -> Vec<String> {
    let (_, records) = capture(|| resolve(tmp, text));
    records
        .iter()
        .filter(|record| record.logger == "autoware_system_designer.builder.ee_architecture")
        .filter(|record| record.level >= Level::Warning && record.message.contains("shared memory"))
        .map(|record| record.message.clone())
        .collect()
}

#[test]
fn test_connections_cross_onboard_and_offboard_units() {
    let expected: BTreeSet<(String, String)> = [ends("main_ecu", "sub_ecu"), ends("main_ecu", "remote_ecu")].into();
    assert_eq!(cross_unit_pairs(&system(), None).expect("pairs"), expected);
}

#[test]
fn test_connection_within_a_device_without_shared_memory_warns() {
    let tmp = TempDir::new("shared_memory");
    for (main, sub, warned) in [
        ("true", "true", false),
        ("true", "false", true),
        ("false", "false", true),
    ] {
        let text = ONE_DEVICE.replace("%(main)s", main).replace("%(sub)s", sub);
        let messages = shared_memory_warnings(&tmp, &text);
        assert_eq!(!messages.is_empty(), warned, "{main} {sub}");
        if warned {
            assert!(messages[0].contains("'main_ecu' (ecu/main)") && messages[0].contains("'sub_ecu' (ecu/sub)"));
        }
    }
}

#[test]
fn test_connection_between_devices_does_not_warn() {
    let tmp = TempDir::new("between_devices");
    assert!(shared_memory_warnings(&tmp, TWO_DEVICES).is_empty());
}

/// The registry of a base architecture and one variant of it.
fn registry(tmp: &TempDir, base: &str, variant_name: &str, variant: &str) -> ConfigRegistry {
    let base_file = tmp.write("Bench.ee_architecture.yaml", base);
    let variant_file = tmp.write(&format!("{variant_name}.ee_architecture.yaml"), variant);
    ConfigRegistry::new(&[base_file, variant_file], RegistryOptions::default()).expect("registry")
}

#[test]
fn test_variant_replaces_devices_and_bindings_by_name() {
    let tmp = TempDir::new("variant_replaces");
    let registry = registry(&tmp, TWO_DEVICES, "Bench_lite", VARIANT);

    let config = registry
        .get_ee_architecture("Bench_lite.ee_architecture", None)
        .expect("variant");
    let architecture = config.as_ee_architecture().expect("architecture");
    assert_eq!(column(&architecture.devices, "name"), [Value::from("ecu_a")]);
    assert_eq!(architecture.main_environment, Value::from("ecu_a/host"));
    let (record, _) = capture(|| accepted(resolve_ee_architecture(architecture, &system(), None, None, None)));
    assert_eq!(at(&record, "name").as_str(), Some("Bench_lite"));
    let environments = keyed(at(&record, "environments"), "id");
    assert_eq!(environments.len(), 2);
    assert_eq!(at(environments["ecu_a/host"], "compute_units"), &j(r#"["main_ecu"]"#));
    assert_eq!(at(environments["ecu_a/box"], "compute_units"), &j(r#"["sub_ecu"]"#));
    // The base is left as written.
    let base = registry.get_ee_architecture("Bench", None).expect("base");
    assert_eq!(
        column(&base.as_ee_architecture().expect("architecture").devices, "name"),
        [Value::from("ecu_a"), Value::from("ecu_b")]
    );
}

fn system_requiring(tmp: &TempDir, unit: &str, capability: &str) -> SystemConfig {
    let text = system_text().replacen(
        &format!("  - name: {unit}\n"),
        &format!("  - name: {unit}\n    requires: [{capability}]\n"),
        1,
    );
    assert!(text.contains(capability));
    written_system(tmp, &text)
}

#[test]
fn test_binding_needs_an_environment_providing_what_the_unit_requires() {
    let tmp = TempDir::new("binding_requires");
    let system = system_requiring(&tmp, "sub_ecu", "gpu");
    let bench = architecture(&tmp, TWO_DEVICES).expect("architecture");
    let message = refused(resolve_ee_architecture(&bench, &system, None, None, None));
    assert!(
        message.contains("binds 'sub_ecu' to environment 'ecu_b/host', which does not provide ['gpu']"),
        "{message}"
    );

    let provided = TWO_DEVICES.replace(
        "{name: host, daemon_port: 8782}",
        "{name: host, daemon_port: 8782, provides: [gpu]}",
    );
    let bench = architecture(&tmp, &provided).expect("architecture");
    let record = accepted(resolve_ee_architecture(&bench, &system, None, None, None));
    let environments = keyed(at(&record, "environments"), "id");
    assert_eq!(environments.len(), 2);
    assert_eq!(at(environments["ecu_a/host"], "provides"), &j("[]"));
    assert_eq!(at(environments["ecu_b/host"], "provides"), &j(r#"["gpu"]"#));
}

#[test]
fn test_device_entity_expands_into_its_parts_and_internal_connections() {
    let tmp = TempDir::new("device_entity_expands");
    let record = resolve_wired(&tmp, WIRED, PERIPHERALS);
    let wiring = at(&record, "wiring");
    let devices = keyed(at(wiring, "devices"), "id");
    assert_eq!(
        devices.keys().collect::<Vec<_>>(),
        ["ecu_a", "ecu_a.switch", "ecu_b", "lidar", "vcu"]
    );
    assert_eq!(at(devices["ecu_a"], "definition").as_str(), Some("Board.device"));
    assert_eq!(at(devices["ecu_a"], "hardware").as_str(), Some("x86_64"));
    assert_eq!(at(devices["ecu_a"], "environments"), &j(r#"["ecu_a/host"]"#));
    assert_eq!(at(devices["ecu_a.switch"], "parent").as_str(), Some("ecu_a"));
    assert_eq!(at(devices["ecu_a.switch"], "role").as_str(), Some("switch"));
    assert_eq!(at(devices["ecu_b"], "role").as_str(), Some("ecu"));
    let eth0 = at(devices["ecu_a"], "interfaces/0");
    assert_eq!(at(eth0, "bitrate"), &Value::Int(1_000_000_000));
    assert_eq!(
        at(eth0, "attachments"),
        &j(r#"[{"network": "sensor", "address": "10.0.3.1"}, {"network": "control", "address": "10.0.1.1"}]"#)
    );

    let connections = at(wiring, "connections");
    assert_eq!(
        strings(&Value::List(column(connections, "id"))),
        ["c0", "c1", "c2", "c3"]
    );
    assert_eq!(at(connections, "0/internal").as_str(), Some("ecu_a"));
    assert_eq!(
        at(connections, "0/endpoints"),
        &j(r#"[{"device": "ecu_a", "interface": "eth0"}, {"device": "ecu_a.switch", "interface": "p0"}]"#)
    );
    // The slower end of a link bounds it.
    assert_eq!(at(connections, "0/bitrate"), &Value::Int(1_000_000_000));
    assert_eq!(at(connections, "3/kind").as_str(), Some("bus"));
    assert_eq!(at(connections, "3/type").as_str(), Some("can"));
    assert_eq!(at(connections, "3/bitrate"), &Value::Int(500_000));
}

#[test]
fn test_peripheral_is_reached_through_the_wiring_from_its_components_unit() {
    let tmp = TempDir::new("peripheral_reached");
    let record = resolve_wired(&tmp, WIRED, PERIPHERALS);
    let peripherals = keyed(at(&record, "peripherals"), "name");
    let lidar = peripherals["lidar_front"];
    assert_eq!(at(lidar, "device").as_str(), Some("lidar"));
    assert_eq!(
        at(lidar, "addresses"),
        &j(r#"[{"interface": "eth", "network": "sensor", "address": "10.0.3.9"}]"#)
    );
    assert_eq!(
        at(lidar, "hosts"),
        &j(r#"[{
            "compute_unit": "main_ecu",
            "environment": "ecu_a/host",
            "device": "ecu_a",
            "interface": "eth0",
            "peer_interface": "eth",
            "peer_address": "10.0.3.9",
            "network": "sensor",
            "address": "10.0.3.1",
            "data_rate": null,
            "path": ["c0", "c1"]
        }]"#)
    );
    let vcu = at(peripherals["vcu"], "hosts/0");
    assert_eq!(at(vcu, "compute_unit").as_str(), Some("sub_ecu"));
    assert_eq!(at(vcu, "interface").as_str(), Some("can0"));
    assert_eq!(at(vcu, "peer_interface").as_str(), Some("can"));
    assert!(at(vcu, "network").is_null() && at(vcu, "address").is_null());
    assert_eq!(at(vcu, "path"), &j(r#"["c3"]"#));
}

#[test]
fn test_unwired_architecture_matches_a_peripheral_by_shared_network() {
    let tmp = TempDir::new("unwired");
    let (start, end) = (
        WIRED.find("connections:").expect("connections"),
        WIRED.find("main_environment:").expect("main"),
    );
    let text = format!("{}{}", &WIRED[..start], &WIRED[end..]).replace("    device: Board.device\n", "");
    let peripherals = PERIPHERALS.split("  - {name: vcu").next().expect("peripherals");
    let record = resolve_wired(
        &tmp,
        &text.replace("  - {peripheral: vcu, device: vcu}\n", ""),
        peripherals,
    );
    let host = at(&record, "peripherals/0/hosts/0");
    assert_eq!(at(host, "interface").as_str(), Some("eth0"));
    assert_eq!(at(host, "address").as_str(), Some("10.0.3.1"));
    assert!(at(host, "path").is_null());
    assert_eq!(at(&record, "wiring/connections"), &j("[]"));
}

#[test]
fn test_time_sync_members_carry_the_path_from_the_grandmaster() {
    let tmp = TempDir::new("time_sync_members");
    let record = resolve_wired(&tmp, WIRED, PERIPHERALS);
    assert_eq!(at(&record, "time_sync").items().len(), 1);
    let domain = at(&record, "time_sync/0");
    assert_eq!(
        at(domain, "grandmaster"),
        &j(r#"{"device": "ecu_a", "interface": "eth0"}"#)
    );
    assert_eq!(
        at(domain, "members"),
        &j(r#"[
            {"device": "ecu_b", "interface": "eth0", "path": ["c0", "c2"]},
            {"device": "lidar", "interface": "eth", "path": ["c0", "c1"]}
        ]"#)
    );
    assert_eq!(at(domain, "profile").as_str(), Some("ptpv2"));
    assert_eq!(at(domain, "reference").as_str(), Some("ntp"));
    assert!(at(domain, "source").is_null());
}

#[test]
fn test_time_sync_grandmaster_on_a_switch_reaches_members_on_its_other_ports() {
    let tmp = TempDir::new("grandmaster_on_switch");
    let text = WIRED
        .replace("grandmaster: ecu_a.eth0", "grandmaster: ecu_a.switch.p1")
        .replace("members: [ecu_b.eth0, lidar.eth]", "members: [ecu_b.eth0]");
    let record = resolve_wired(&tmp, &text, PERIPHERALS);
    assert_eq!(at(&record, "time_sync").items().len(), 1);
    assert_eq!(
        at(&record, "time_sync/0/members"),
        &j(r#"[{"device": "ecu_b", "interface": "eth0", "path": ["c2"]}]"#)
    );
}

#[test]
fn test_time_sync_domain_takes_its_time_from_a_domain_its_grandmaster_is_in() {
    let tmp = TempDir::new("time_sync_chain");
    let text = WIRED.replacen("\nmain_environment:", &format!("{CHAINED}\nmain_environment:"), 1);
    let record = resolve_wired(&tmp, &text, PERIPHERALS);
    let domains = keyed(at(&record, "time_sync"), "name");
    assert_eq!(at(domains["can_side"], "source").as_str(), Some("ecus"));
    assert_eq!(
        at(domains["can_side"], "members"),
        &j(r#"[{"device": "vcu", "interface": "can", "path": ["c3"]}]"#)
    );

    let message = wired_rejected(
        &tmp,
        &text.replace("members: [ecu_b.eth0, lidar.eth]", "members: [lidar.eth]"),
        PERIPHERALS,
    );
    assert!(message.contains("has no member interface"), "{message}");
    let message = wired_rejected(&tmp, &text.replace("source: ecus", "source: ghost"), PERIPHERALS);
    assert!(message.contains("undeclared source domain"), "{message}");
}

#[test]
fn test_wiring_rules() {
    let cases = [
        ("  - {peripheral: vcu, device: vcu}\n", "", "peripheral(s) ['vcu']"),
        (
            "peripheral: vcu, device: vcu",
            "peripheral: horn, device: vcu",
            "no peripheral of system",
        ),
        (
            "peripheral: vcu, device: vcu",
            "peripheral: vcu, device: ghost",
            "undeclared device 'ghost'",
        ),
        (
            "peripheral: vcu, device: vcu",
            "peripheral: lidar_front, device: vcu",
            "bound more than once",
        ),
        (
            "  - link: [ecu_a.switch.p1, lidar.eth]\n",
            "",
            "no connection path joins",
        ),
        (
            "link: [ecu_a.switch.p1, lidar.eth]",
            "link: [ecu_a.switch.p1, vcu.can]",
            "different types",
        ),
        (
            "link: [ecu_a.switch.p2, ecu_b.eth0]",
            "link: [ecu_a.switch.p1, ecu_b.eth0]",
            "connected already",
        ),
        (
            "link: [ecu_a.switch.p2, ecu_b.eth0]",
            "link: [ecu_a.switch.p9, ecu_b.eth0]",
            "does not have",
        ),
        (
            "link: [ecu_a.switch.p2, ecu_b.eth0]",
            "link: [ecu_a.switch.p2, ecu_b]",
            "no interface of it",
        ),
        (
            "link: [ecu_a.switch.p2, ecu_b.eth0]",
            "link: [ecu_a.switch.p2, ghost.eth0]",
            "no interface of a declared device",
        ),
        (
            "    device: Board.device\n",
            "    device: Ghost.device\n",
            "Ghost.device",
        ),
        (
            "      - {name: host, daemon_port: 8781}",
            "      - {name: guest, daemon_port: 8781}",
            "does not have ['host']",
        ),
        (
            "members: [ecu_b.eth0, lidar.eth]",
            "members: [ecu_b.eth1]",
            "no connection path joins grandmaster",
        ),
        (
            "members: [ecu_b.eth0, lidar.eth]",
            "members: [ecu_a.eth0]",
            "as a member",
        ),
        (
            "reference: ntp",
            "reference: ntp\n    source: ecus",
            "takes no reference",
        ),
        (
            "    bus: [ecu_a.can0, ecu_b.can0, vcu.can]",
            "    buses: [ecu_a.can0, ecu_b.can0, vcu.can]",
            "neither or both",
        ),
        ("bitrate: 500k", "bitrate: 1Gbps", "invalid rate '1Gbps'"),
        ("bitrate: 500k", "bitrate: inf", "invalid rate 'inf'"),
        ("bitrate: 500k", "bitrate: -500k", "invalid rate '-500k'"),
        (
            "  - link: [ecu_a.switch.p1, lidar.eth]\n",
            "  - ecu_a.switch.p1\n",
            "neither or both",
        ),
        (
            "{peripheral: vcu, device: vcu}",
            "{peripheral: vcu}",
            "binding of peripheral 'vcu' has no 'device'",
        ),
        ("{name: can, type: can}", "{type: can}", "has no 'name'"),
    ];
    let tmp = TempDir::new("wiring_rules");
    for (old, new, expected) in cases {
        assert!(WIRED.contains(old), "{old}");
        let message = wired_rejected(&tmp, &WIRED.replacen(old, new, 1), PERIPHERALS);
        assert!(message.contains(expected), "{new:?}: {message}");
    }
}

#[test]
fn test_peripheral_of_an_unknown_component_is_rejected() {
    let tmp = TempDir::new("unknown_component");
    let peripherals = PERIPHERALS.replace("component: listener", "component: ghost");
    let message = wired_rejected(&tmp, WIRED, &peripherals);
    assert!(message.contains("no component of"), "{message}");
}

#[test]
fn test_unknown_role_of_a_device_entity_is_rejected() {
    let tmp = TempDir::new("unknown_role");
    let switch = SWITCH_DEVICE.replace("role: switch", "role: swich");
    let system = system_with_peripherals(&tmp, PERIPHERALS);
    let bench = architecture(&tmp, WIRED).expect("architecture");
    let devices = devices_of(&tmp, "", &[("Switch", switch.as_str()), ("Board", BOARD_DEVICE)]);
    let lookup = lookup_in(devices);
    let message = refused(resolve_ee_architecture(&bench, &system, Some(&lookup), None, None));
    assert!(message.contains("unknown role 'swich'"), "{message}");
}

#[test]
fn test_any_port_of_a_switch_may_be_left_unnamed() {
    let tmp = TempDir::new("unnamed_port");
    let text = WIRED
        .replacen("  - name: vcu\n", "  - name: hub\n    role: switch\n  - name: vcu\n", 1)
        .replace(
            "link: [ecu_a.switch.p2, ecu_b.eth0]",
            "link: [ecu_a.switch.p2, hub]\n  - link: [hub, ecu_b.eth0]",
        );
    let record = resolve_wired(&tmp, &text, PERIPHERALS);
    assert_eq!(
        at(&record, "wiring/connections/2/endpoints/1"),
        &j(r#"{"device": "hub", "interface": null}"#)
    );
    assert_eq!(at(&record, "time_sync/0/members/0/path"), &j(r#"["c0", "c2", "c3"]"#));
}

#[test]
fn test_daemons_answer_on_the_network_that_carries_daemon_traffic() {
    let tmp = TempDir::new("daemon_network");
    let record = resolve_wired(&tmp, WIRED, PERIPHERALS);
    let environments = keyed(at(&record, "environments"), "id");
    // eth0 on the sensor network comes first on both devices.
    assert_eq!(at(environments["ecu_a/host"], "address").as_str(), Some("10.0.1.1"));
    assert_eq!(at(environments["ecu_b/host"], "address").as_str(), Some("10.0.1.2"));

    let text = WIRED.replace("      - {name: eth1, network: control, address: 10.0.1.2}\n", "");
    let message = wired_rejected(&tmp, &text, PERIPHERALS);
    assert!(message.contains("has no address"), "{message}");
}

fn parameters_of(peripheral: &Value) -> Vec<(String, String)> {
    at(peripheral, "parameters")
        .items()
        .iter()
        .map(|parameter| (at(parameter, "argument").py_str(), at(parameter, "resolved").py_str()))
        .collect()
}

#[test]
fn test_peripheral_bound_by_node_gives_its_parameters() {
    let tmp = TempDir::new("bound_by_node");
    let record = resolve_wired(&tmp, WIRED, NODE_PERIPHERALS);
    let peripherals = keyed(at(&record, "peripherals"), "name");
    let lidar = peripherals["lidar_front"];
    assert_eq!(at(lidar, "component").as_str(), Some("talker"));
    assert_eq!(
        at(lidar, "nodes"),
        &j(r#"[{"node": "/talker", "component": "talker", "compute_units": ["main_ecu"]}]"#)
    );
    assert_eq!(
        parameters_of(lidar),
        [
            ends("lidar_front_sensor_ip", "10.0.3.9"),
            ends("lidar_front_host_ip", "10.0.3.1"),
            ends("lidar_front_interface", "eth0"),
        ]
    );
    assert_eq!(parameters_of(peripherals["vcu"]), [ends("vcu_can_interface", "can0")]);
}

#[test]
fn test_peripheral_parameter_rules() {
    let cases = [
        (
            "peripherals:\n  - name: vcu\n    node: /listener\n    parameters:\n      - {name: ip, value: address}\n",
            "gives parameter 'ip' its address, which device 'vcu' has none of",
        ),
        (
            "peripherals:\n  - {name: vcu, node: /nowhere/driver}\n",
            "names node '/nowhere/driver'",
        ),
    ];
    let tmp = TempDir::new("parameter_rules");
    for (peripherals, expected) in cases {
        let text = WIRED.replace("  - {peripheral: lidar_front, device: lidar}\n", "");
        let message = wired_rejected(&tmp, &text, peripherals);
        assert!(message.contains(expected), "{message}");
    }
}

fn topics_between(structure: &Value, publisher: &str, subscriber: &str) -> Vec<Value> {
    let flows = topic_flows(structure).unwrap_or_else(|error| panic!("{}", error.message()));
    flows
        .get(&(Value::from(publisher), Value::from(subscriber)))
        .cloned()
        .unwrap_or_else(|| panic!("no flow from {publisher} to {subscriber}"))
}

#[test]
fn test_topic_flows_take_the_unit_of_the_component_holding_the_port_among_components_sharing_a_path() {
    // Two camera modules under one path on different units; each port belongs to the module declaring it.
    let module = |name: &str, unit: &str, camera: &str| {
        j(&format!(
            r#"{{
                "name": "{name}",
                "path": "/sensing/camera",
                "entity_type": "module",
                "compute_unit": "{unit}",
                "out_ports": [{{
                    "unique_id": "out_{camera}",
                    "role": "publisher",
                    "port_path": "/sensing/camera/output/{camera}/image",
                    "topic": "/sensing/camera/{camera}/image"
                }}],
                "children": [
                    {{"path": "/sensing/camera/{camera}_driver", "entity_type": "node", "compute_unit": "{unit}"}}
                ]
            }}"#
        ))
    };
    let detection = j(r#"{
        "path": "/detection",
        "entity_type": "node",
        "compute_unit": "main_ecu",
        "in_ports": [{"unique_id": "in_image", "role": "subscriber", "port_path": "/detection/input/image"}]
    }"#);
    let structure = vmap! {
        "children" => Value::List(vec![
            module("camera", "perception_ecu_1", "camera0"),
            module("camera_2", "perception_ecu_2", "camera4"),
            detection,
        ]),
        "links" => j(r#"[
            {"from_port_id": "out_camera0", "to_port_id": "in_image"},
            {"from_port_id": "out_camera4", "to_port_id": "in_image"}
        ]"#),
    };
    let first = topics_between(&structure, "perception_ecu_1", "main_ecu");
    assert_eq!(
        column(&Value::List(first), "topic"),
        [Value::from("/sensing/camera/camera0/image")]
    );
    let second = topics_between(&structure, "perception_ecu_2", "main_ecu");
    assert_eq!(
        column(&Value::List(second), "topic"),
        [Value::from("/sensing/camera/camera4/image")]
    );
}

#[test]
fn test_topic_flows_name_the_publishing_nodes_behind_a_module_port() {
    // The link out of a module leaves by the module's port; the node inside publishes the topic.
    let structure = j(r#"{
        "children": [
            {
                "path": "/sensing/lidar",
                "entity_type": "module",
                "compute_unit": "sub_ecu",
                "out_ports": [{
                    "unique_id": "out_points",
                    "role": "publisher",
                    "port_path": "/sensing/lidar/output/points",
                    "topic": "/sensing/lidar/points"
                }],
                "children": [{
                    "path": "/sensing/lidar/driver",
                    "entity_type": "node",
                    "compute_unit": "sub_ecu",
                    "out_ports": [
                        {"port_path": "/sensing/lidar/driver/output/points", "topic": "/sensing/lidar/points"}
                    ]
                }]
            },
            {
                "path": "/relay",
                "entity_type": "node",
                "compute_unit": "main_ecu",
                "in_ports": [{"unique_id": "in_points", "role": "subscriber", "port_path": "/relay/input/points"}],
                "out_ports": [{"port_path": "/relay/output/points", "topic": "/sensing/lidar/points"}]
            }
        ],
        "links": [{"from_port_id": "out_points", "to_port_id": "in_points"}]
    }"#);
    let topics = topics_between(&structure, "sub_ecu", "main_ecu");
    assert_eq!(topics.len(), 1);
    // A publisher of the topic on the receiving unit sends nothing over the wiring.
    assert_eq!(at(&topics[0], "publishers"), &j(r#"["/sensing/lidar/driver"]"#));
}

#[test]
fn test_topic_flows_count_the_outputs_an_observer_input_observes() {
    // An observer input carries no link; its connected output feeds it across the units.
    let structure = j(r#"{
        "children": [
            {
                "path": "/detector",
                "entity_type": "node",
                "compute_unit": "perception_ecu",
                "out_ports": [{
                    "unique_id": "out_objects",
                    "role": "publisher",
                    "port_path": "/detector/output/objects",
                    "topic": "/perception/objects",
                    "message_type": "std_msgs/msg/String",
                    "event": {"frequency_hz": 10.0}
                }]
            },
            {
                "path": "/recorder",
                "entity_type": "node",
                "compute_unit": "logging_ecu",
                "in_ports": [{
                    "unique_id": "in_objects",
                    "role": "subscriber",
                    "port_path": "/recorder/input/observed.perception.objects",
                    "observed": true,
                    "connected_ids": ["out_objects"]
                }]
            }
        ],
        "links": []
    }"#);
    let topics = topics_between(&structure, "perception_ecu", "logging_ecu");
    assert_eq!(topics.len(), 1);
    assert_eq!(at(&topics[0], "topic").as_str(), Some("/perception/objects"));
    assert_eq!(at(&topics[0], "message_type").as_str(), Some("std_msgs/msg/String"));
    assert_eq!(at(&topics[0], "frequency"), &Value::Float(10.0));
    assert_eq!(at(&topics[0], "publishers"), &j(r#"["/detector"]"#));
}

fn analysed(tmp: &TempDir, lidar_rate: &str) -> Value {
    let text = WIRED.replace(
        "{name: eth, network: sensor, address: 10.0.3.9}",
        &format!("{{name: eth, network: sensor, address: 10.0.3.9, data_rate: {lidar_rate}}}"),
    );
    let modes = structures(&[("default", whole_structure())]);
    accepted(try_wired(tmp, &text, PERIPHERALS, Some(&modes)))
}

/// The id of the connection one of whose endpoints is the interface of the device.
fn connection_at(record: &Value, device: &str, interface: &str) -> String {
    let endpoint = vmap! {"device" => device, "interface" => interface};
    at(record, "wiring/connections")
        .items()
        .iter()
        .find(|connection| at(connection, "endpoints").items().contains(&endpoint))
        .map(|connection| at(connection, "id").py_str())
        .expect("connection")
}

#[test]
fn test_analysis_has_a_flow_per_peripheral_and_unit_pair_and_the_load_per_direction() {
    let tmp = TempDir::new("analysis_flows");
    let record = analysed(&tmp, "100M");
    let analysis = at(&record, "analysis/default");
    let flows = flows_by_ends(analysis);
    assert_eq!(
        at(flows[&ends("lidar_front", "main_ecu")], "bitrate"),
        &Value::Int(100_000_000)
    );
    let chatter = flows[&ends("main_ecu", "sub_ecu")];
    // Topic data rates come from measurement; the design gives only the topics and their frequency.
    assert_eq!(at(chatter, "kind").as_str(), Some("topics"));
    assert!(at(chatter, "bitrate").is_null());
    assert_eq!(at(chatter, "unrated"), &Value::Int(1));
    assert_eq!(at(chatter, "local"), &Value::Bool(false));
    assert_eq!(column(at(chatter, "topics"), "topic"), [Value::from("/chatter")]);
    assert_eq!(column(at(chatter, "topics"), "frequency"), [Value::Float(10.0)]);
    assert_eq!(at(chatter, "topics/0/publishers"), &j(r#"["/talker"]"#));
    // Each connection of the route is a hop with the device sending on it.
    assert_eq!(
        sorted(strings(&Value::List(column(at(chatter, "hops"), "connection")))),
        sorted(strings(at(chatter, "routes/0")))
    );
    assert_eq!(at(chatter, "hops/0/from").as_str(), Some("ecu_a"));
    // The vcu sends no declared rate; its flow is listed without load.
    assert!(at(flows[&ends("vcu", "sub_ecu")], "bitrate").is_null());

    let loads = keyed(at(analysis, "loads"), "connection");
    let lidar_link = connection_at(&record, "lidar", "eth");
    let ecu_link = connection_at(&record, "ecu_b", "eth0");
    assert_eq!(at(loads[&lidar_link], "load"), &Value::Int(100_000_000));
    assert_eq!(
        at(loads[&lidar_link], "directions"),
        &j(r#"[{"from": "lidar", "load": 100000000}]"#)
    );
    assert!(!loads.contains_key(&ecu_link));
}

#[test]
fn test_peripheral_with_several_gateway_nodes_is_reached_from_each_nodes_unit() {
    let tmp = TempDir::new("several_gateways");
    let record = resolve_wired(&tmp, WIRED, GATEWAY_PERIPHERALS);
    let peripherals = keyed(at(&record, "peripherals"), "name");
    let vcu = peripherals["vcu"];
    assert_eq!(
        column(at(vcu, "nodes"), "node"),
        [Value::from("/talker"), Value::from("/listener")]
    );
    assert_eq!(
        column(at(vcu, "nodes"), "compute_units"),
        [j(r#"["main_ecu"]"#), j(r#"["sub_ecu"]"#)]
    );
    assert_eq!(
        column(at(vcu, "hosts"), "compute_unit"),
        [Value::from("main_ecu"), Value::from("sub_ecu")]
    );
    assert_eq!(
        column(at(vcu, "hosts"), "interface"),
        [Value::from("can0"), Value::from("can0")]
    );
    assert_eq!(parameters_of(vcu), [ends("vcu_can_interface", "can0")]);
    // The gateway node's unit, not the declared component's, reaches the device.
    assert_eq!(
        column(at(peripherals["lidar_front"], "hosts"), "compute_unit"),
        [Value::from("sub_ecu")]
    );
}

#[test]
fn test_peripheral_bound_to_one_interface_is_reached_by_that_interface_only() {
    let tmp = TempDir::new("one_interface");
    // The vcu gets a second CAN channel on a bus of ecu_b only.
    let two_channels = WIRED
        .replace(
            "      - {name: can, type: can}\n",
            "      - {name: can, type: can}\n      - {name: diag, type: can}\n",
        )
        .replace(
            "      - {name: can0, type: can}\n",
            "      - {name: can0, type: can}\n      - {name: can1, type: can}\n",
        )
        .replace(
            "    bitrate: 500k\n",
            "    bitrate: 500k\n  - name: diag_can\n    bus: [ecu_b.can1, vcu.diag]\n",
        );
    let record = resolve_wired(&tmp, &two_channels, GATEWAY_PERIPHERALS);
    let whole = keyed(at(&record, "peripherals"), "name");
    assert_eq!(
        sorted(strings(&Value::List(column(
            at(whole["vcu"], "hosts"),
            "peer_interface"
        )))),
        ["can", "can", "diag"]
    );

    let text = two_channels.replace(
        "{peripheral: vcu, device: vcu}",
        "{peripheral: vcu, device: vcu, interface: can}",
    );
    let record = resolve_wired(&tmp, &text, GATEWAY_PERIPHERALS);
    let vcu = keyed(at(&record, "peripherals"), "name")["vcu"];
    assert_eq!(at(vcu, "interface").as_str(), Some("can"));
    assert_eq!(
        column(at(vcu, "hosts"), "compute_unit"),
        [Value::from("main_ecu"), Value::from("sub_ecu")]
    );
    assert_eq!(
        column(at(vcu, "hosts"), "peer_interface"),
        [Value::from("can"), Value::from("can")]
    );
    let ghost = text.replace("interface: can}", "interface: ghost}");
    let message = wired_rejected(&tmp, &ghost, GATEWAY_PERIPHERALS);
    assert!(
        message.contains("interface 'ghost', which device 'vcu' does not have"),
        "{message}"
    );

    // Each route of a flow carries the rate of the interface that sends on it.
    let rated = two_channels
        .replace("{name: can, type: can}", "{name: can, type: can, data_rate: 100k}")
        .replace("{name: diag, type: can}", "{name: diag, type: can, data_rate: 300k}");
    let modes = structures(&[("default", whole_structure())]);
    let record = accepted(try_wired(&tmp, &rated, GATEWAY_PERIPHERALS, Some(&modes)));
    let analysis = at(&record, "analysis/default");
    let flows = flows_by_ends(analysis);
    let flow = flows[&ends("vcu", "sub_ecu")];
    let names = keyed(at(&record, "wiring/connections"), "id");
    assert_eq!(at(flow, "bitrate"), &Value::Int(400_000));
    let mut rates: Vec<(Vec<String>, Value)> = at(flow, "routes")
        .items()
        .iter()
        .zip(at(flow, "route_rates").items())
        .map(|(route, rate)| {
            let route = strings(route).iter().map(|id| at(names[id], "name").py_str()).collect();
            (route, rate.clone())
        })
        .collect();
    rates.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        rates,
        [
            (vec!["diag_can".to_string()], Value::Int(300_000)),
            (vec!["vehicle_can".to_string()], Value::Int(100_000)),
        ]
    );
}

#[test]
fn test_bus_carries_the_rate_of_a_device_interface_once_for_all_its_units() {
    let tmp = TempDir::new("bus_rate_once");
    let text = WIRED.replace(
        "      - {name: can, type: can}\n",
        "      - {name: can, type: can, data_rate: 100k}\n",
    );
    assert_ne!(text, WIRED);
    let modes = structures(&[("default", whole_structure())]);
    let record = accepted(try_wired(&tmp, &text, GATEWAY_PERIPHERALS, Some(&modes)));
    let analysis = at(&record, "analysis/default");
    let flows: Vec<&Value> = at(analysis, "flows")
        .items()
        .iter()
        .filter(|flow| at(flow, "source/name").as_str() == Some("vcu"))
        .collect();
    let mut rates: Vec<(String, Value)> = flows
        .iter()
        .map(|flow| (at(flow, "target/name").py_str(), at(flow, "bitrate").clone()))
        .collect();
    rates.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        rates,
        [
            ("main_ecu".to_string(), Value::Int(100_000)),
            ("sub_ecu".to_string(), Value::Int(100_000)),
        ]
    );
    let bus = at(&record, "wiring/connections")
        .items()
        .iter()
        .find(|connection| at(connection, "kind").as_str() == Some("bus"))
        .map(|connection| at(connection, "id").py_str())
        .expect("bus");
    let loads = at(analysis, "loads").items();
    let load = loads
        .iter()
        .find(|entry| at(entry, "connection").as_str() == Some(bus.as_str()))
        .expect("load of the bus");
    assert_eq!(at(load, "load"), &Value::Int(100_000));
    assert_eq!(
        sorted(strings(at(load, "flows"))),
        sorted(flows.iter().map(|flow| at(flow, "id").py_str()).collect())
    );
}

#[test]
fn test_peripheral_naming_a_node_twice_warns() {
    let tmp = TempDir::new("node_twice");
    let peripherals = GATEWAY_PERIPHERALS.replace("[/talker, /listener]", "[/talker, /talker]");
    let messages = warned(|| resolve_wired(&tmp, WIRED, &peripherals));
    assert!(
        messages
            .iter()
            .any(|message| message.contains("names node '/talker' more than once")),
        "{messages:?}"
    );
}

#[test]
fn test_analysis_ends_peripheral_flows_at_the_gateway_nodes_of_each_mode() {
    let tmp = TempDir::new("gateway_nodes_of_modes");
    let modes = structures(&[("default", whole_structure()), ("talker_only", structure(&["/talker"]))]);
    let record = accepted(try_wired(&tmp, WIRED, GATEWAY_PERIPHERALS, Some(&modes)));
    let analysis = at(&record, "analysis");
    let flows: IndexMap<(String, String), Value> = at(analysis, "default/flows")
        .items()
        .iter()
        .filter(|flow| at(flow, "kind").as_str() == Some("peripheral"))
        .map(|flow| {
            (
                (at(flow, "source/name").py_str(), at(flow, "target/name").py_str()),
                at(flow, "nodes").clone(),
            )
        })
        .collect();
    let expected: IndexMap<(String, String), Value> = [
        (ends("lidar_front", "sub_ecu"), j(r#"["/listener"]"#)),
        (ends("vcu", "main_ecu"), j(r#"["/talker"]"#)),
        (ends("vcu", "sub_ecu"), j(r#"["/listener"]"#)),
    ]
    .into_iter()
    .collect();
    assert_eq!(flows, expected);
    assert_eq!(at(analysis, "default/disconnected"), &j("[]"));
    let only: Vec<(String, String)> = flows_by_ends(at(analysis, "talker_only")).into_keys().collect();
    assert_eq!(at(analysis, "talker_only/flows").items().len(), 1);
    assert_eq!(only, [ends("vcu", "main_ecu")]);
    assert_eq!(at(analysis, "talker_only/disconnected"), &j(r#"["lidar_front"]"#));
}

#[test]
fn test_gateway_unit_off_the_peripherals_time_base_warns() {
    let tmp = TempDir::new("off_time_base");
    let text = WIRED.replace("members: [ecu_b.eth0, lidar.eth]", "members: [lidar.eth]");
    let messages = warned(|| resolve_wired(&tmp, &text, GATEWAY_PERIPHERALS));
    let found: Vec<&String> = messages
        .iter()
        .filter(|message| message.contains("is synchronized"))
        .collect();
    assert_eq!(found.len(), 1, "{messages:?}");
    assert!(
        found[0].contains(
            "peripheral 'lidar_front' is synchronized by ['ecus'], which device 'ecu_b' of its compute unit(s) \
             ['sub_ecu'] is not"
        ),
        "{}",
        found[0]
    );
    let messages = warned(|| resolve_wired(&tmp, WIRED, GATEWAY_PERIPHERALS));
    assert!(
        !messages.iter().any(|message| message.contains("is synchronized")),
        "{messages:?}"
    );
}

#[test]
fn test_gateway_in_an_own_network_namespace_warns_of_interfaces_outside_it() {
    let tmp = TempDir::new("own_namespace_gateway");
    for (address, expected) in [("10.0.1.20", vec!["lidar_front", "vcu"]), ("10.0.3.20", vec!["vcu"])] {
        let text = WIRED.replace(
            "      - {name: host, daemon_port: 8782}",
            &format!("      - {{name: host, daemon_port: 8782, network: own, address: {address}}}"),
        );
        let messages = warned(|| resolve_wired(&tmp, &text, GATEWAY_PERIPHERALS));
        let found = sorted(
            messages
                .iter()
                .filter(|message| message.contains("own network namespace"))
                .filter_map(|message| message.split("peripheral '").nth(1))
                .filter_map(|rest| rest.split('\'').next())
                .map(str::to_string)
                .collect(),
        );
        assert_eq!(found, expected, "{address}: {messages:?}");
    }
}

#[test]
fn test_load_over_capacity_warns() {
    let tmp = TempDir::new("over_capacity");
    let (_, records) = capture(|| analysed(&tmp, "2G"));
    assert!(records
        .iter()
        .filter(|record| record.logger == "autoware_system_designer.builder.ee_architecture")
        .any(
            |record| record.level >= Level::Warning && record.message.contains("over its capacity of 1000000000 bit/s")
        ));
}

#[test]
fn test_part_takes_the_description_its_instance_gives() {
    let tmp = TempDir::new("part_description");
    let text = WIRED.replace(
        "    device: Board.device\n",
        "    device: Board.device\n    parts:\n      - {name: switch, description: backbone switch}\n",
    );
    let record = resolve_wired(&tmp, &text, PERIPHERALS);
    let devices = keyed(at(&record, "wiring/devices"), "id");
    assert_eq!(
        at(devices["ecu_a.switch"], "description").as_str(),
        Some("backbone switch")
    );
}

#[test]
fn test_peripheral_parameters_sharing_an_argument_are_rejected() {
    let peripherals = j(r#"[
        {"name": "cam", "node": "/a", "parameters": [{"name": "front_address", "value": "address"}]},
        {"name": "cam_front", "node": "/b", "parameters": [{"name": "address", "value": "address"}]}
    ]"#);
    let error = peripheral_arguments(&peripherals).expect_err("one argument for two parameters");
    assert_eq!(error.kind, ErrorKind::Validation);
    assert!(
        error.message.contains("both bound by argument 'cam_front_address'"),
        "{}",
        error.message
    );
}

#[test]
fn test_units_of_a_system_declaring_none_include_those_a_mode_adds() {
    let tmp = TempDir::new("units_of_modes");
    let text = system_text();
    let (start, end) = (
        text.find("compute_units:").expect("compute units"),
        text.find("components:").expect("components"),
    );
    let text = format!(
        "{}{}  override:\n    components:\n      - {{name: recorder, entity: Listener.node, compute_unit: logging}}\n",
        &text[..start],
        &text[end..]
    );
    let units = system_units(&written_system(&tmp, &text), None).expect("units");
    let expected: IndexMap<String, String> = ["main_ecu", "sub_ecu", "remote_ecu", "logging"]
        .into_iter()
        .map(|unit| (unit.to_string(), "onboard".to_string()))
        .collect();
    assert_eq!(units, expected);
}

#[test]
fn test_gateway_node_on_no_compute_unit_carries_no_flow() {
    let tmp = TempDir::new("gateway_on_no_unit");
    let mut structure = whole_structure();
    let talker = structure
        .as_map_mut()
        .and_then(|structure| structure.get_mut("children"))
        .and_then(Value::as_list_mut)
        .and_then(|children| children.first_mut())
        .and_then(Value::as_map_mut)
        .expect("talker");
    talker.insert("compute_unit", Value::Null);
    let modes = structures(&[("default", structure)]);
    let record = accepted(try_wired(&tmp, WIRED, GATEWAY_PERIPHERALS, Some(&modes)));
    let analysis = at(&record, "analysis/default");
    assert!(at(analysis, "flows")
        .items()
        .iter()
        .all(|flow| !at(flow, "target/name").is_null()));
    assert_eq!(at(analysis, "disconnected"), &j("[]"));
}

#[test]
fn test_time_sync_source_of_a_later_domain_is_checked_before_any_chain_is_followed() {
    let tmp = TempDir::new("later_source");
    // can_side is checked first; its chain runs through tail, whose source is undeclared.
    let text = WIRED
        .replacen("\nmain_environment:", &format!("{CHAINED}\nmain_environment:"), 1)
        .replace("    reference: ntp\n", "    source: tail\n")
        .replace(
            "\nmain_environment:",
            "  - {name: tail, source: ghost, grandmaster: lidar.eth}\n\nmain_environment:",
        )
        .replace("members: [ecu_b.eth0, lidar.eth]", "members: [ecu_b.eth0]");
    let message = wired_rejected(&tmp, &text, PERIPHERALS);
    assert!(message.contains("undeclared source domain 'ghost'"), "{message}");
    let message = wired_rejected(&tmp, &WIRED.replace("reference: ntp", "source: [ecus]"), PERIPHERALS);
    assert!(message.contains("undeclared source domain"), "{message}");
}

#[test]
fn test_peripheral_parameter_value_that_is_no_name_is_rejected() {
    let tmp = TempDir::new("value_no_name");
    let peripherals = NODE_PERIPHERALS.replace("value: address}", "value: [address]}");
    let message = wired_rejected(&tmp, WIRED, &peripherals);
    assert!(message.contains("unknown value"), "{message}");
}

#[test]
fn test_one_capability_may_be_written_without_a_list() {
    let tmp = TempDir::new("one_capability");
    for (requires, provides) in [("gpu", "gpu"), ("[gpu]", "gpu"), ("gpu", "[gpu]")] {
        let text = system_text().replacen(
            "  - name: sub_ecu\n",
            &format!("  - name: sub_ecu\n    requires: {requires}\n"),
            1,
        );
        let system = written_system(&tmp, &text);
        let provided = TWO_DEVICES.replace(
            "{name: host, daemon_port: 8782}",
            &format!("{{name: host, daemon_port: 8782, provides: {provides}}}"),
        );
        let bench = architecture(&tmp, &provided).expect("architecture");
        let record = accepted(resolve_ee_architecture(&bench, &system, None, None, None));
        let environments = keyed(at(&record, "environments"), "id");
        assert_eq!(
            at(environments["ecu_b/host"], "provides"),
            &j(r#"["gpu"]"#),
            "{requires} {provides}"
        );
    }
}

#[test]
fn test_capabilities_that_are_no_names_are_rejected() {
    let tmp = TempDir::new("capabilities_no_names");
    let text = TWO_DEVICES.replace(
        "{name: host, daemon_port: 8782}",
        "{name: host, daemon_port: 8782, provides: {a: 1}}",
    );
    let message = rejected(&tmp, &text);
    assert!(message.contains("invalid 'provides'"), "{message}");
    let system = system_requiring(&tmp, "sub_ecu", "[gpu]");
    let bench = architecture(&tmp, TWO_DEVICES).expect("architecture");
    let message = refused(resolve_ee_architecture(&bench, &system, None, None, None));
    assert!(message.contains("invalid 'requires'"), "{message}");
}

#[test]
fn test_variant_keeps_a_binding_that_is_no_mapping_for_the_resolver_to_reject() {
    let tmp = TempDir::new("binding_no_mapping");
    let variant = "autoware_system_design_format: 0.5.0\n\nname: BenchOdd.ee_architecture\n\nbase: \
                   Bench.ee_architecture\n\noverride:\n  bindings:\n    - sub_ecu\n";
    let registry = registry(&tmp, TWO_DEVICES, "BenchOdd", variant);
    let config = registry
        .get_ee_architecture("BenchOdd.ee_architecture", None)
        .expect("variant");
    let architecture = config.as_ee_architecture().expect("architecture");
    let message = refused(resolve_ee_architecture(architecture, &system(), None, None, None));
    assert!(message.contains("binds neither or both"), "{message}");
}

#[test]
fn test_peripheral_parameters_of_a_node_on_no_bound_unit_are_rejected() {
    let tmp = TempDir::new("node_on_no_bound_unit");
    let peripherals = "peripherals:\n  - name: vcu\n    node: /sim/monitor\n    parameters:\n      - {name: \
                       can_interface, value: host_interface}\n";
    let text = WIRED.replace("  - {peripheral: lidar_front, device: lidar}\n", "");
    let message = wired_rejected(&tmp, &text, peripherals);
    assert!(
        message.contains("none of its compute unit(s) ['remote_ecu'] is bound"),
        "{message}"
    );
}

#[test]
fn test_link_inside_a_device_entity_may_name_a_switch_part_without_a_port() {
    let tmp = TempDir::new("part_without_port");
    let lookup = device_lookup(&tmp);
    let board = BOARD_DEVICE.replace("  - link: [eth0, switch.p0]", "  - link: [eth0, switch]");
    let unported = lookup_in(devices_of(&tmp, "unported/", &[("Board", board.as_str())]));
    let either = |name: &Value| unported(name).or_else(|_| lookup(name));
    let bench = architecture(&tmp, WIRED).expect("architecture");
    let system = system_with_peripherals(&tmp, PERIPHERALS);
    let record = accepted(resolve_ee_architecture(&bench, &system, Some(&either), None, None));
    let internal: Vec<&Value> = at(&record, "wiring/connections")
        .items()
        .iter()
        .filter(|connection| at(connection, "internal").truthy())
        .collect();
    assert_eq!(internal.len(), 1);
    assert_eq!(
        at(internal[0], "endpoints"),
        &j(r#"[{"device": "ecu_a", "interface": "eth0"}, {"device": "ecu_a.switch", "interface": null}]"#)
    );
}

#[test]
fn test_given_mode_configurations_resolve_as_the_modes_of_the_system() {
    let tmp = TempDir::new("given_mode_configurations");
    let system = system();
    let bench = architecture(&tmp, TWO_DEVICES).expect("architecture");
    let modes = mode_configurations(&system).expect("modes");
    let modes: Vec<&SystemConfig> = modes.iter().collect();
    let given = accepted(resolve_ee_architecture(&bench, &system, None, None, Some(&modes)));
    assert_eq!(
        given,
        accepted(resolve_ee_architecture(&bench, &system, None, None, None))
    );
    assert_eq!(
        cross_unit_pairs(&system, Some(&modes)).expect("pairs"),
        cross_unit_pairs(&system, None).expect("pairs")
    );
}

#[test]
fn test_suffixed_rates_are_rounded_to_whole_bits() {
    assert_eq!(parse_bitrate(&Value::from("4.1G")).ok(), Some(Some(4_100_000_000)));
    assert_eq!(parse_bitrate(&Value::from("2.01k")).ok(), Some(Some(2010)));
}

fn try_described(tmp: &TempDir, text: &str) -> EeResult<Value> {
    let modes = structures(&[("default", whole_structure())]);
    resolve_ee_architecture(&architecture(tmp, text)?, &system(), None, Some(&modes), None)
}

fn described(tmp: &TempDir, text: &str) -> Value {
    accepted(try_described(tmp, text))
}

#[test]
fn test_devices_carry_their_computing_hardware_and_interfaces_their_frame_size() {
    let tmp = TempDir::new("computing_hardware");
    let record = described(&tmp, DESCRIBED);
    let devices = keyed(at(&record, "wiring/devices"), "id");
    assert_eq!(at(devices["ecu_a"], "compute/cores"), &Value::Int(24));
    assert!(at(devices["ecu_b"], "compute").is_null());
    let interfaces = keyed(at(devices["ecu_a"], "interfaces"), "name");
    assert_eq!(at(interfaces["eth1"], "mtu"), &Value::Int(9000));
    assert_eq!(at(interfaces["eth1"], "priority"), &Value::Int(1));
    let environments = keyed(at(&record, "environments"), "id");
    assert_eq!(at(environments["ecu_a/host"], "os").as_str(), Some("Ubuntu 24.04"));
    // A connection passes the smallest frame of its interfaces.
    let mut frames: Vec<Option<i64>> = at(&record, "wiring/connections")
        .items()
        .iter()
        .filter(|connection| column(at(connection, "endpoints"), "interface").contains(&Value::from("eth1")))
        .map(|connection| at(connection, "mtu").as_i64())
        .collect();
    frames.sort();
    assert_eq!(frames, [Some(1500), Some(9000)]);
    assert_eq!(at(&record, "networks/1/vlan"), &Value::Int(500));
}

/// The devices between the two ECUs on the first route of the topic flow.
fn route(tmp: &TempDir, text: &str) -> BTreeSet<String> {
    let record = described(tmp, text);
    let connections = keyed(at(&record, "wiring/connections"), "id");
    let flows = at(&record, "analysis/default/flows").items();
    let flow = flows
        .iter()
        .find(|flow| at(flow, "kind").as_str() == Some("topics"))
        .expect("topic flow");
    strings(at(flow, "routes/0"))
        .iter()
        .flat_map(|id| strings(&Value::List(column(at(connections[id], "endpoints"), "device"))))
        .filter(|device| device != "ecu_a" && device != "ecu_b")
        .collect()
}

#[test]
fn test_topic_flows_leave_by_the_preferred_interface() {
    let tmp = TempDir::new("preferred_interface");
    let through = |device: &str| BTreeSet::from([device.to_string()]);
    assert_eq!(route(&tmp, DESCRIBED), through("hub_fast"));
    // Without a preference the first connected interface is taken.
    let plain = DESCRIBED.replace(", priority: 0", "").replace(", priority: 1", "");
    assert_eq!(route(&tmp, &plain), through("hub_slow"));
    // The preferred interface of the sender reaching no interface of the receiver that carries topics.
    let lone = DESCRIBED.replace(
        "address: 10.0.1.2, bitrate: 10G, mtu: 1500, priority: 1",
        "address: 10.0.1.2",
    );
    assert_eq!(route(&tmp, &lone), through("hub_slow"));
}

#[test]
fn test_topic_flows_have_no_route_by_interfaces_without_a_priority_on_a_device_that_sets_one() {
    let tmp = TempDir::new("no_route_without_priority");
    // ecu_a prefers an interface that is not wired; its other interfaces carry no topics.
    let text = DESCRIBED
        .replace(", priority: 0", "")
        .replace(", priority: 1", "")
        .replace(
            "      - {name: eth1, network: fast, address: 10.0.1.1, bitrate: 10G, mtu: 9000}\n",
            "      - {name: eth1, network: fast, address: 10.0.1.1, bitrate: 10G, mtu: 9000}\n      - {name: eth2, \
         priority: 5}\n",
        );
    assert!(text.contains("eth2"));
    let record = described(&tmp, &text);
    let flows = at(&record, "analysis/default/flows").items();
    let flow = flows
        .iter()
        .find(|flow| at(flow, "kind").as_str() == Some("topics"))
        .expect("topic flow");
    assert_eq!(at(flow, "routes"), &j("[]"));
    assert_eq!(at(flow, "hops"), &j("[]"));
    assert_eq!(at(flow, "local"), &Value::Bool(false));
}

#[test]
fn test_rejected_hardware_descriptions() {
    let cases = [
        ("mtu: 9000", "mtu: big", "invalid mtu"),
        ("priority: 1}", "priority: high}", "invalid priority"),
        ("vlan: 500", "vlan: 5000", "invalid vlan"),
        ("gateway: 10.0.2.254", "gateway: 10.0.9.1", "outside"),
        (
            "subnet: 10.0.2.0/24, vlan: 500, gateway: 10.0.2.254",
            "gateway: not-an-address",
            "invalid address",
        ),
        ("cores: 24", "cores: many", "invalid cores"),
        ("gpu: RTX", "graphics: RTX", "invalid compute"),
    ];
    let tmp = TempDir::new("rejected_hardware");
    for (old, new, expected) in cases {
        assert!(DESCRIBED.contains(old), "{old}");
        let message = refused(try_described(&tmp, &DESCRIBED.replacen(old, new, 1)));
        assert!(message.contains(expected), "{new:?}: {message}");
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The architectures of a deployment in its export

const DEPLOYMENTS: &str = "units_pkg/multi.deployments.yaml";

/// The compute unit case with the architecture of two devices and a deployments table listing `architectures`.
fn stage_with_deployment(tmp: &TempDir, architectures: &str) -> PathBuf {
    let workspace = stage_case("compute_units", tmp.root());
    let package = workspace.join("units_pkg");
    write_text(&package.join("Bench.ee_architecture.yaml"), TWO_DEVICES);
    write_text(
        &package.join("multi.deployments.yaml"),
        &format!(
            "autoware_system_design_format: 0.5.0\n\nbase: Multi.system\n\n\
             ee_architectures: {architectures}\n\ndeploy_list:\n  - name: bench\n"
        ),
    );
    workspace
}

fn artifacts_of(run: &PipelineRun) -> BuildArtifacts {
    load_build_artifacts(run.out_root.to_str().expect("path"), &run.system_name).expect("artifacts of the build")
}

fn architecture_names(run: &PipelineRun) -> Vec<String> {
    let architectures = artifacts_of(run).ee_architectures;
    architectures.iter().map(|record| at(record, "name").py_str()).collect()
}

/// Messages the designer warned of in a run, from the loggers of the modules a deployment resolves its
/// architectures in.
fn build_warnings(run: &PipelineRun) -> Vec<String> {
    let names = [
        "deploy",
        "registry.config_registry",
        "builder.ee_architecture",
        "builder.instances.instance_tree",
    ];
    let listened = |record: &&Record| {
        let module = record.logger.strip_prefix("autoware_system_designer.");
        record.level >= Level::Warning && module.is_some_and(|module| names.contains(&module))
    };
    run.records
        .iter()
        .filter(listened)
        .map(|record| record.message.clone())
        .collect()
}

#[test]
fn test_export_carries_the_architectures_of_the_deployment() {
    let tmp = TempDir::new("export_carries_the_architectures_of_the_deployment");
    let workspace = stage_with_deployment(&tmp, "[Bench.ee_architecture]");
    let run = run_pipeline(&workspace, DEPLOYMENTS, tmp.root()).expect("pipeline run");

    let artifacts = artifacts_of(&run);
    assert_eq!(architecture_names(&run), ["Bench"]);
    assert_eq!(
        column(at(&artifacts.ee_architectures[0], "environments"), "compute_units"),
        [j(r#"["main_ecu"]"#), j(r#"["sub_ecu"]"#)]
    );
}

#[test]
fn test_system_only_target_exports_no_architecture() {
    let tmp = TempDir::new("system_only_target_exports_no_architecture");
    let workspace = stage_with_deployment(&tmp, "[Bench.ee_architecture]");
    let run = run_pipeline(&workspace, "units_pkg/Multi.system.yaml", tmp.root()).expect("pipeline run");
    assert!(artifacts_of(&run).ee_architectures.is_empty());
}

#[test]
fn test_architecture_failing_to_resolve_warns_and_is_left_out() {
    let tmp = TempDir::new("architecture_failing_to_resolve_warns_and_is_left_out");
    let workspace = stage_with_deployment(&tmp, "[Ghost.ee_architecture, Bench.ee_architecture]");
    let run = run_pipeline(&workspace, DEPLOYMENTS, tmp.root()).expect("pipeline run");
    let messages = build_warnings(&run);
    assert!(
        messages
            .iter()
            .any(|message| message.contains("E/E architecture 'Ghost' is left out of the build")),
        "{messages:?}"
    );
    assert_eq!(architecture_names(&run), ["Bench"]);
}

#[test]
fn test_architectures_are_looked_up_in_the_package_of_the_deployments_table_only() {
    let tmp = TempDir::new("architectures_are_looked_up_in_the_package_of_the_table_only");
    let workspace = stage_with_deployment(&tmp, "[Bench.ee_architecture, Remote.ee_architecture]");
    write_text(
        &workspace.join("other_pkg").join("Remote.ee_architecture.yaml"),
        &TWO_DEVICES.replace("name: Bench", "name: Remote"),
    );
    let run = run_pipeline(&workspace, DEPLOYMENTS, tmp.root()).expect("pipeline run");
    let messages = build_warnings(&run);
    assert!(
        messages
            .iter()
            .any(|message| message.contains("E/E architecture 'Remote' is left out of the build")),
        "{messages:?}"
    );
    assert_eq!(architecture_names(&run), ["Bench"]);
}

#[test]
fn test_broken_architecture_file_warns_and_is_skipped() {
    let tmp = TempDir::new("broken_architecture_file_warns_and_is_skipped");
    let workspace = stage_with_deployment(&tmp, "[Bench.ee_architecture]");
    write_text(
        &workspace.join("units_pkg").join("Broken.ee_architecture.yaml"),
        "name: [unclosed\n",
    );
    let run = run_pipeline(&workspace, DEPLOYMENTS, tmp.root()).expect("pipeline run");
    let messages = build_warnings(&run);
    assert!(
        messages
            .iter()
            .any(|message| message.contains("Skipping E/E design file")),
        "{messages:?}"
    );
    assert_eq!(architecture_names(&run), ["Bench"]);
}

#[test]
fn test_export_resolves_device_entities_of_the_workspace() {
    let tmp = TempDir::new("export_resolves_device_entities_of_the_workspace");
    let workspace = stage_case("compute_units", tmp.root());
    let package = workspace.join("units_pkg");
    write_text(&package.join("Switch.device.yaml"), SWITCH_DEVICE);
    write_text(&package.join("Board.device.yaml"), BOARD_DEVICE);
    write_text(&package.join("Bench.ee_architecture.yaml"), WIRED);
    let system = package.join("Multi.system.yaml");
    let text = std::fs::read_to_string(&system).expect("system file");
    write_text(
        &system,
        &text.replacen("\ncomponents:\n", &format!("{PERIPHERALS}\ncomponents:\n"), 1),
    );
    write_text(
        &package.join("multi.deployments.yaml"),
        "autoware_system_design_format: 0.5.0\n\nbase: Multi.system\n\n\
         ee_architectures: [Bench.ee_architecture]\n\ndeploy_list:\n  - name: bench\n",
    );
    let run = run_pipeline(&workspace, DEPLOYMENTS, tmp.root()).expect("pipeline run");

    let architectures = artifacts_of(&run).ee_architectures;
    assert_eq!(architectures.len(), 1);
    let record = &architectures[0];
    let devices = column(at(record, "wiring/devices"), "id");
    assert_eq!(devices[..2], [Value::from("ecu_a"), Value::from("ecu_a.switch")]);
    assert_eq!(at(record, "peripherals/0/hosts/0/path"), &j(r#"["c0", "c1"]"#));
    assert_eq!(at(record, "time_sync/0/name"), &Value::from("ecus"));
}

/// The compute unit case with a peripheral of the talker, an architecture holding its device, and a table
/// whose deploy `bench` names `deploy_architecture`.
fn stage_with_peripheral(tmp: &TempDir, deploy_architecture: &str) -> PathBuf {
    let workspace = stage_case("compute_units", tmp.root());
    let package = workspace.join("units_pkg");
    let system = package.join("Multi.system.yaml");
    let text = std::fs::read_to_string(&system).expect("system file");
    write_text(
        &system,
        &text.replacen(
            "\ncomponents:\n",
            "\nperipherals:\n  - name: lidar\n    node: /talker\n    parameters:\n      \
             - {name: sensor_ip, value: address}\n\ncomponents:\n",
            1,
        ),
    );
    let architecture = TWO_DEVICES.replace(
        "\nmain_environment:",
        "  - name: lidar\n    role: sensor\n    interfaces:\n      \
         - {name: eth, network: control, address: 10.0.1.9}\n\nmain_environment:",
    ) + "  - {peripheral: lidar, device: lidar}\n";
    write_text(&package.join("Bench.ee_architecture.yaml"), &architecture);
    write_text(
        &package.join("multi.deployments.yaml"),
        &format!(
            "autoware_system_design_format: 0.5.0\n\nbase: Multi.system\n\n\
             ee_architectures: [Bench.ee_architecture]\n\ndeploy_list:\n  \
             - name: bench\n    ee_architecture: {deploy_architecture}\n  - name: spare\n"
        ),
    );
    workspace
}

#[test]
fn test_deploy_takes_peripheral_arguments_from_its_architecture() {
    let tmp = TempDir::new("deploy_takes_peripheral_arguments_from_its_architecture");
    let workspace = stage_with_peripheral(&tmp, "Bench.ee_architecture");
    let run = run_pipeline(&workspace, DEPLOYMENTS, tmp.root()).expect("pipeline run");

    let artifacts = artifacts_of(&run);
    let deploys = keyed(&Value::List(artifacts.deploy_variants.clone()), "name")
        .into_iter()
        .map(|(name, deploy)| (name, deploy.clone()))
        .collect::<IndexMap<String, Value>>();
    assert_eq!(at(&deploys["bench"], "ee_architecture"), &Value::from("Bench"));
    assert_eq!(
        at(&deploys["bench"], "arguments"),
        &j(r#"[{"name": "lidar_sensor_ip", "value": "10.0.1.9"}]"#)
    );
    assert_eq!(at(&deploys["spare"], "arguments"), &j("[]"));
    let structure = run.structure("default");
    let children = at(&structure, "data/children");
    let talker = keyed(children, "name")["talker"];
    let parameters = at(talker, "parameters").items();
    let sensor_ip = parameters
        .iter()
        .find(|parameter| at(parameter, "name").as_str() == Some("sensor_ip"))
        .expect("parameter sensor_ip of the talker");
    assert_eq!(sensor_ip.get("name"), Some(&Value::from("sensor_ip")));
    assert_eq!(sensor_ip.get("value"), Some(&Value::from("$(var lidar_sensor_ip)")));
}

#[test]
fn test_deploy_naming_an_unlisted_architecture_warns_and_binds_by_hand() {
    let tmp = TempDir::new("deploy_naming_an_unlisted_architecture_warns_and_binds_by_hand");
    let workspace = stage_with_peripheral(&tmp, "Ghost.ee_architecture");
    let run = run_pipeline(&workspace, DEPLOYMENTS, tmp.root()).expect("pipeline run");
    let messages = build_warnings(&run);
    assert!(
        messages
            .iter()
            .any(|message| message.contains("names E/E architecture 'Ghost'")),
        "{messages:?}"
    );
    let deploys = artifacts_of(&run).deploy_variants;
    let bench = deploys
        .iter()
        .find(|deploy| at(deploy, "name").as_str() == Some("bench"))
        .expect("deploy bench");
    assert!(bench.get("ee_architecture").is_none());
    assert_eq!(at(bench, "arguments"), &j("[]"));
}

/// Python replaces the resolver by one raising `KeyError`; here the description itself is malformed, in a
/// way both builders end with a `TypeError` of the same text.
#[test]
fn test_malformed_architecture_warns_and_is_left_out() {
    let tmp = TempDir::new("malformed_architecture_warns_and_is_left_out");
    let workspace = stage_with_deployment(&tmp, "[Bench.ee_architecture]");
    let architecture = workspace.join("units_pkg").join("Bench.ee_architecture.yaml");
    replace_in_file(
        &architecture,
        "\nmain_environment:",
        "\nconnections: 5\n\nmain_environment:",
    );
    let run = run_pipeline(&workspace, DEPLOYMENTS, tmp.root()).expect("pipeline run");
    let messages = build_warnings(&run);
    let expected = "E/E architecture 'Bench' is left out of the build: malformed description \
                    (TypeError: 'int' object is not iterable)";
    assert!(messages.iter().any(|message| message == expected), "{messages:?}");
    assert!(artifacts_of(&run).ee_architectures.is_empty());
}
