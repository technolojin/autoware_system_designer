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

//! Resolution of an E/E architecture against a system into its export record.

use std::rc::Rc;

use awsd_base::{format_source, vmap, SourceLocation, Value};
use awsd_model::model::config::{EeArchitectureConfig, SystemConfig};
use indexmap::{IndexMap, IndexSet};

use super::base::{DeviceLookup, EeResult, Node, LOGGER};
use super::ipaddress::IpNetwork;
use super::pyops::{get_of, seq_or_empty};
use super::system_side::{component_units, cross_unit_pairs, node_component, system_requirements, system_units};
use super::topic_flows::held_paths;
use crate::builder::modes::mode_configurations;

/// One network an interface is on, with its address there.
#[derive(Clone, Debug)]
pub(crate) struct Attachment {
    pub(crate) network: Value,
    pub(crate) address: Option<String>,
}

impl Attachment {
    pub(crate) fn dump(&self) -> Value {
        vmap! {"network" => self.network.clone(), "address" => self.address.clone()}
    }
}

/// Resolved record of one interface of a device.
#[derive(Clone, Debug)]
pub(crate) struct Interface {
    pub(crate) name: Value,
    pub(crate) r#type: Value,
    /// A null, or the rate as an integer; a rate written as a bool stays one.
    pub(crate) bitrate: Value,
    pub(crate) data_rate: Value,
    pub(crate) mtu: Option<i64>,
    pub(crate) priority: Option<i64>,
    pub(crate) description: Value,
    pub(crate) attachments: Vec<Attachment>,
}

impl Interface {
    fn dump(&self) -> Value {
        vmap! {
            "name" => self.name.clone(),
            "type" => self.r#type.clone(),
            "bitrate" => self.bitrate.clone(),
            "data_rate" => self.data_rate.clone(),
            "mtu" => self.mtu,
            "priority" => self.priority,
            "description" => self.description.clone(),
            "attachments" => Value::List(self.attachments.iter().map(Attachment::dump).collect()),
        }
    }
}

/// Resolved record of one device instance.
#[derive(Clone, Debug)]
pub(crate) struct Device {
    pub(crate) id: Value,
    pub(crate) name: Value,
    pub(crate) parent: Value,
    pub(crate) definition: Value,
    pub(crate) role: Value,
    pub(crate) hardware: Value,
    pub(crate) compute: Value,
    pub(crate) description: Value,
    pub(crate) interfaces: Vec<Rc<Interface>>,
    /// Ids of the environments of the device.
    pub(crate) environments: Vec<String>,
}

impl Device {
    fn dump(&self) -> Value {
        vmap! {
            "id" => self.id.clone(),
            "name" => self.name.clone(),
            "parent" => self.parent.clone(),
            "definition" => self.definition.clone(),
            "role" => self.role.clone(),
            "hardware" => self.hardware.clone(),
            "compute" => self.compute.clone(),
            "description" => self.description.clone(),
            "interfaces" => Value::List(self.interfaces.iter().map(|interface| interface.dump()).collect()),
            "environments" => self.environments.clone(),
        }
    }
}

/// Resolved record of one execution environment.
#[derive(Clone, Debug)]
pub(crate) struct Environment {
    pub(crate) id: String,
    pub(crate) device: Value,
    pub(crate) name: Value,
    pub(crate) kind: Value,
    pub(crate) os: Value,
    pub(crate) network: String,
    pub(crate) network_namespace: Value,
    /// The environment's own address until the daemons are checked, then the address it answers on.
    pub(crate) address: Option<String>,
    pub(crate) shared_memory: bool,
    pub(crate) daemon_port: Option<i64>,
    pub(crate) provides: Vec<String>,
    pub(crate) compute_units: Vec<String>,
}

impl Environment {
    fn dump(&self) -> Value {
        vmap! {
            "id" => self.id.clone(),
            "device" => self.device.clone(),
            "name" => self.name.clone(),
            "kind" => self.kind.clone(),
            "os" => self.os.clone(),
            "network" => self.network.clone(),
            "network_namespace" => self.network_namespace.clone(),
            "address" => self.address.clone(),
            "shared_memory" => self.shared_memory,
            "daemon_port" => self.daemon_port,
            "provides" => self.provides.clone(),
            "compute_units" => self.compute_units.clone(),
        }
    }
}

/// Resolved record of one connection: a link between two interfaces or a bus.
#[derive(Clone, Debug)]
pub(crate) struct Connection {
    pub(crate) id: String,
    pub(crate) kind: &'static str,
    pub(crate) name: Value,
    pub(crate) r#type: Value,
    pub(crate) bitrate: Value,
    pub(crate) mtu: Option<i64>,
    pub(crate) description: Value,
    /// Id of the device instance whose entity declares the connection; a null for one of the architecture.
    pub(crate) internal: Value,
    pub(crate) endpoints: Vec<Node>,
}

impl Connection {
    fn dump(&self) -> Value {
        let endpoints = self.endpoints.iter().map(dump_node).collect();
        vmap! {
            "id" => self.id.clone(),
            "kind" => self.kind,
            "name" => self.name.clone(),
            "type" => self.r#type.clone(),
            "bitrate" => self.bitrate.clone(),
            "mtu" => self.mtu,
            "description" => self.description.clone(),
            "internal" => self.internal.clone(),
            "endpoints" => Value::List(endpoints),
        }
    }
}

pub(crate) fn dump_node(node: &Node) -> Value {
    vmap! {"device" => node.0.clone(), "interface" => node.1.clone()}
}

/// An interface a compute unit's device reaches a peripheral's device by.
#[derive(Clone, Debug)]
pub(crate) struct Host {
    pub(crate) compute_unit: String,
    pub(crate) environment: String,
    pub(crate) device: Value,
    pub(crate) interface: Value,
    pub(crate) peer_interface: Value,
    pub(crate) peer_address: Option<String>,
    pub(crate) network: Value,
    pub(crate) address: Option<String>,
    pub(crate) data_rate: Value,
    /// Ids of the connections from the host interface to the peripheral; None without wiring.
    pub(crate) path: Option<Vec<String>>,
    /// Per connection from the peripheral to the host, its index with the device the data enters it from. The
    /// analysis reads it; the export record leaves it out.
    pub(crate) hops: Option<Vec<(usize, Value)>>,
}

impl Host {
    fn dump(&self) -> Value {
        vmap! {
            "compute_unit" => self.compute_unit.clone(),
            "environment" => self.environment.clone(),
            "device" => self.device.clone(),
            "interface" => self.interface.clone(),
            "peer_interface" => self.peer_interface.clone(),
            "peer_address" => self.peer_address.clone(),
            "network" => self.network.clone(),
            "address" => self.address.clone(),
            "data_rate" => self.data_rate.clone(),
            "path" => self.path.clone(),
        }
    }
}

/// A gateway node of a peripheral with the component holding it and the units the component runs on.
#[derive(Clone, Debug)]
pub(crate) struct Gateway {
    pub(crate) node: String,
    pub(crate) component: Value,
    pub(crate) compute_units: Vec<String>,
}

/// Resolved record of one peripheral of the system.
#[derive(Clone, Debug)]
pub(crate) struct Peripheral {
    pub(crate) name: Value,
    pub(crate) device: Value,
    pub(crate) interface: Value,
    pub(crate) component: Value,
    pub(crate) nodes: Vec<Gateway>,
    pub(crate) description: Value,
    /// (interface name, attachment) of every address of the bound interfaces.
    pub(crate) addresses: Vec<(Value, Attachment)>,
    pub(crate) hosts: Vec<Host>,
    pub(crate) parameters: Vec<Value>,
}

impl Peripheral {
    fn dump(&self) -> Value {
        let nodes = self.nodes.iter().map(|gateway| {
            vmap! {
                "node" => gateway.node.clone(),
                "component" => gateway.component.clone(),
                "compute_units" => gateway.compute_units.clone(),
            }
        });
        let addresses = self.addresses.iter().map(|(interface, attachment)| {
            vmap! {
                "interface" => interface.clone(),
                "network" => attachment.network.clone(),
                "address" => attachment.address.clone(),
            }
        });
        vmap! {
            "name" => self.name.clone(),
            "device" => self.device.clone(),
            "interface" => self.interface.clone(),
            "component" => self.component.clone(),
            "nodes" => Value::List(nodes.collect()),
            "description" => self.description.clone(),
            "addresses" => Value::List(addresses.collect()),
            "hosts" => Value::List(self.hosts.iter().map(Host::dump).collect()),
            "parameters" => Value::List(self.parameters.clone()),
        }
    }
}

/// A member interface of a time synchronization domain with the connections from the grandmaster to it.
#[derive(Clone, Debug)]
pub(crate) struct TimeSyncMember {
    pub(crate) node: Node,
    pub(crate) path: Option<Vec<String>>,
}

/// Resolved record of one time synchronization domain.
#[derive(Clone, Debug)]
pub(crate) struct TimeSyncDomain {
    pub(crate) name: Value,
    pub(crate) description: Value,
    pub(crate) profile: Value,
    pub(crate) reference: Value,
    pub(crate) source: Value,
    pub(crate) grandmaster: Node,
    pub(crate) members: Vec<TimeSyncMember>,
}

impl TimeSyncDomain {
    fn dump(&self) -> Value {
        let members = self.members.iter().map(|member| {
            vmap! {
                "device" => member.node.0.clone(),
                "interface" => member.node.1.clone(),
                "path" => member.path.clone(),
            }
        });
        vmap! {
            "name" => self.name.clone(),
            "description" => self.description.clone(),
            "profile" => self.profile.clone(),
            "reference" => self.reference.clone(),
            "source" => self.source.clone(),
            "grandmaster" => dump_node(&self.grandmaster),
            "members" => Value::List(members.collect()),
        }
    }
}

/// State of one resolution: the description read so far and what is bound to it.
///
/// Its methods are in the modules of what they do: `description` reads the networks, devices and connections,
/// `binding` binds the system to them, `routing` finds the paths and loads, `time_sync` reads the domains.
pub(crate) struct Resolver<'a> {
    pub(crate) architecture: &'a EeArchitectureConfig,
    pub(crate) device_lookup: Option<&'a DeviceLookup<'a>>,
    /// Suffix of a message naming the design file of the architecture.
    pub(crate) source: String,
    /// Subnet of each network by its name; None for a network without one.
    pub(crate) networks: IndexMap<Value, Option<IpNetwork>>,
    /// Names of the networks that carry daemon traffic. A set in Python, tested for membership only.
    pub(crate) daemon_networks: IndexSet<Value>,
    pub(crate) devices: IndexMap<Value, Device>,
    pub(crate) environments: IndexMap<String, Environment>,
    /// (network, address) of every attachment of the interfaces of each device.
    pub(crate) device_networks: IndexMap<Value, Vec<(Value, Option<String>)>>,
    /// (network, address) of every assigned address; the network is a null for an environment's own address.
    pub(crate) addresses: Vec<(Value, String)>,
    pub(crate) connections: Vec<Connection>,
    /// Indices of the connections of each interface.
    pub(crate) connections_of: IndexMap<Node, Vec<usize>>,
    /// Id of the environment each compute unit is bound to.
    pub(crate) environment_of: IndexMap<String, String>,
}

impl<'a> Resolver<'a> {
    fn new(architecture: &'a EeArchitectureConfig, device_lookup: Option<&'a DeviceLookup<'a>>) -> Self {
        let source = SourceLocation::of(architecture.source_map.as_ref(), Some(&architecture.file_path), None);
        Resolver {
            architecture,
            device_lookup,
            source: format_source(Some(&source)),
            networks: IndexMap::new(),
            daemon_networks: IndexSet::new(),
            devices: IndexMap::new(),
            environments: IndexMap::new(),
            device_networks: IndexMap::new(),
            addresses: Vec::new(),
            connections: Vec::new(),
            connections_of: IndexMap::new(),
            environment_of: IndexMap::new(),
        }
    }
}

/// `value or []`: the value of a section of the description as the export record holds it.
fn or_empty_list(value: &Value) -> Value {
    if value.truthy() {
        value.clone()
    } else {
        Value::List(Vec::new())
    }
}

/// Check an E/E architecture against a system and return its export record.
///
/// Every onboard compute unit is bound to exactly one declared environment, which provides what the unit
/// requires, and no offboard unit is bound. With units in several environments, each has a distinct daemon port
/// and one reachable from the main environment. Every peripheral of the system is bound to one device. Once the
/// architecture declares connections, a path of them joins each peripheral to the devices of its component's
/// units and each time sync member to its grandmaster.
///
/// `device_lookup` returns the device entity of a name, for instances that are of one.
/// `structures` holds the built system structure of each mode, whose cross-unit topics the analysis reads.
/// `mode_configs` holds the system configuration of each mode; without it the modes are resolved from the
/// system.
pub fn resolve_ee_architecture(
    architecture: &EeArchitectureConfig,
    system_config: &SystemConfig,
    device_lookup: Option<&DeviceLookup>,
    structures: Option<&IndexMap<String, Value>>,
    mode_configs: Option<&[&SystemConfig]>,
) -> EeResult<Value> {
    let resolved_modes;
    let mode_configs: Vec<&SystemConfig> = match mode_configs {
        Some(mode_configs) => mode_configs.to_vec(),
        None => {
            resolved_modes = mode_configurations(system_config)?;
            resolved_modes.iter().collect()
        }
    };
    let mode_configs = mode_configs.as_slice();
    let no_structures = IndexMap::new();
    let structures = structures.unwrap_or(&no_structures);

    let mut resolver = Resolver::new(architecture, device_lookup);
    resolver.read_networks()?;
    resolver.read_devices()?;
    resolver.read_connections()?;
    let units = system_units(system_config, Some(mode_configs))?;
    resolver.bind(&units, &system_requirements(system_config), &system_config.name)?;
    let mut held: IndexMap<Value, Value> = IndexMap::new();
    for structure in structures.values() {
        let children = seq_or_empty(get_of(structure, "children")?)?;
        for (path, child) in held_paths(&children)? {
            let name = get_of(child, "name")?;
            if name.truthy() {
                held.entry(path).or_insert_with(|| name.clone());
            }
        }
    }
    let units_of = component_units(system_config, Some(mode_configs))?;
    let component_of = |node: &str| -> EeResult<Value> {
        match held.get(node).filter(|component| component.truthy()) {
            Some(component) => Ok(component.clone()),
            None => Ok(Value::from(node_component(mode_configs, node)?)),
        }
    };
    let mut peripherals = resolver.bind_peripherals(
        &system_config.peripherals,
        &units_of,
        &system_config.name,
        &component_of,
    )?;
    let time_sync = resolver.time_sync()?;
    resolver.warn_time_sync(&peripherals, &time_sync)?;
    let main = resolver.check_daemons()?;
    let analysis = resolver.analyze(&peripherals, structures)?;
    for peripheral in &mut peripherals {
        for host in &mut peripheral.hosts {
            host.hops = None;
        }
    }
    for warning in resolver.warn_shared_memory(&cross_unit_pairs(system_config, Some(mode_configs))?) {
        LOGGER.warning(warning);
    }
    Ok(vmap! {
        "name" => architecture.name.clone(),
        "description" => architecture.config.get("description").cloned().unwrap_or_else(|| Value::from("")),
        "main_environment" => main,
        "networks" => or_empty_list(&architecture.networks),
        "devices" => or_empty_list(&architecture.devices),
        "bindings" => or_empty_list(&architecture.bindings),
        "environments" => Value::List(resolver.environments.values().map(Environment::dump).collect()),
        "wiring" => vmap! {
            "devices" => Value::List(resolver.devices.values().map(Device::dump).collect()),
            "connections" => Value::List(resolver.connections.iter().map(Connection::dump).collect()),
        },
        "time_sync" => Value::List(time_sync.iter().map(TimeSyncDomain::dump).collect()),
        "peripherals" => Value::List(peripherals.iter().map(Peripheral::dump).collect()),
        "analysis" => analysis,
    })
}
