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

//! Binding of the compute units and peripherals of a system to the environments and devices of the description.

use std::collections::BTreeSet;
use std::rc::Rc;

use awsd_base::{pyfmt, vmap, Value};
use awsd_model::model::fields;
use indexmap::{IndexMap, IndexSet};

use super::base::{duplicates, EeResult, KIND_ONBOARD, LOGGER, NETWORK_OWN};
use super::ipaddress::ip_address_text;
use super::peripherals::{peripheral_argument, peripheral_nodes};
use super::pyops::{get, get_of, get_or, hashable, list_repr, seq_or_empty, sorted, PyResult};
use super::resolve::{Attachment, Environment, Gateway, Host, Interface, Peripheral, Resolver};
use super::routing::Path;

/// What a node parameter of a peripheral may take its value from, in order.
const DERIVED_VALUES: [&str; 6] = [
    "address",
    "device",
    "host_address",
    "host_interface",
    "interface",
    "network",
];

/// `repr(sorted(names))` of names that are strings.
fn sorted_repr<'n>(names: impl IntoIterator<Item = &'n String>) -> String {
    let mut names: Vec<&String> = names.into_iter().collect();
    names.sort();
    pyfmt::str_list_repr(&names)
}

/// The compute units of a component, by the value that names it; a component without a name is under a null.
fn units_named<'u>(units_of: &'u IndexMap<Option<String>, Vec<String>>, component: &Value) -> PyResult<&'u [String]> {
    let units = match hashable(component)? {
        Value::Null => units_of.get(&None),
        Value::Str(name) => units_of.get(&Some(name.clone())),
        _ => None,
    };
    Ok(units.map_or(&[], Vec::as_slice))
}

/// True for a value naming a component the system has.
fn is_component(units_of: &IndexMap<Option<String>, Vec<String>>, component: &Value) -> PyResult<bool> {
    Ok(match hashable(component)? {
        Value::Str(name) => units_of.contains_key(&Some(name.clone())),
        _ => false,
    })
}

/// Network two interfaces are both on, and the host interface's address on it.
fn shared_network<'i>(host: &'i Interface, peer: &Interface) -> Option<&'i Attachment> {
    host.attachments
        .iter()
        .find(|attachment| peer.attachments.iter().any(|other| other.network == attachment.network))
}

impl Resolver<'_> {
    pub(crate) fn bind(
        &mut self,
        units: &IndexMap<String, String>,
        requirements: &IndexMap<String, Vec<Value>>,
        system_name: &str,
    ) -> EeResult<()> {
        let architecture = self.architecture;
        let entries = seq_or_empty(&architecture.bindings)?;
        for binding in entries.iter() {
            if !binding.is_map() || binding.get("compute_unit").is_some() == binding.get("peripheral").is_some() {
                return Err(self.fail(format!(
                    "binding {} binds neither or both of a 'compute_unit' and a 'peripheral'",
                    binding.py_repr()
                )));
            }
        }
        let bindings: Vec<&Value> = entries
            .iter()
            .filter(|binding| binding.get("compute_unit").is_some())
            .collect();
        let repeated = duplicates(bindings.iter().map(|binding| get(binding, "compute_unit")))?;
        if !repeated.is_empty() {
            return Err(self.fail(format!(
                "compute unit(s) {} are bound more than once",
                list_repr(&repeated)
            )));
        }
        for binding in bindings {
            let unit = get(binding, "compute_unit");
            let place = format!("binding of compute unit '{}'", unit.py_str());
            let key = self.require(binding, "environment", &place)?;
            let Some((unit, kind)) = unit.as_str().and_then(|unit| units.get_key_value(unit)) else {
                return Err(self.fail(format!(
                    "binds '{}', which is no compute unit of system '{system_name}' {}",
                    unit.py_str(),
                    sorted_repr(units.keys())
                )));
            };
            if kind != KIND_ONBOARD {
                return Err(self.fail(format!(
                    "binds '{unit}', an {kind} compute unit of system '{system_name}'"
                )));
            }
            let Some(environment) = hashable(key)?.as_str().and_then(|key| self.environments.get(key)) else {
                return Err(self.fail(format!(
                    "binds '{unit}' to undeclared environment '{}' {}",
                    key.py_str(),
                    sorted_repr(self.environments.keys())
                )));
            };
            let required = requirements
                .get(unit)
                .map_or(Value::Null, |required| Value::List(required.clone()));
            let place = format!("compute unit '{unit}' of system '{system_name}'");
            let required = self.names(&required, "requires", &place)?;
            let missing: Vec<&String> = required
                .iter()
                .filter(|name| !environment.provides.contains(name))
                .collect();
            if !missing.is_empty() {
                return Err(self.fail(format!(
                    "binds '{unit}' to environment '{}', which does not provide {} the unit requires",
                    environment.id,
                    pyfmt::str_list_repr(&missing)
                )));
            }
            let key = environment.id.clone();
            if let Some(environment) = self.environments.get_mut(&key) {
                environment.compute_units.push(unit.clone());
            }
            self.environment_of.insert(unit.clone(), key);
        }
        let unbound: Vec<&String> = units
            .iter()
            .filter(|(unit, kind)| *kind == KIND_ONBOARD && !self.environment_of.contains_key(*unit))
            .map(|(unit, _)| unit)
            .collect();
        if !unbound.is_empty() {
            return Err(self.fail(format!(
                "onboard compute unit(s) {} of system '{system_name}' are bound to no environment",
                pyfmt::str_list_repr(&unbound)
            )));
        }
        Ok(())
    }

    /// Interfaces a compute unit's device reaches a peripheral's device by, one per reached interface of the
    /// given ones of it.
    ///
    /// Of several interfaces that reach one, the one on a network the peripheral's interface is on is taken, then
    /// the one with the fewest connections on the way.
    fn hosts(
        &self,
        unit: &str,
        device: &Value,
        peripheral: &Value,
        interfaces: &[Rc<Interface>],
    ) -> EeResult<Vec<Host>> {
        let Some(environment) = self.environment_of.get(unit).and_then(|key| self.environments.get(key)) else {
            return Ok(Vec::new());
        };
        let host_device = &environment.device;
        let own = self.devices.get(host_device).map_or(&[][..], |host| &host.interfaces);
        let mut pairs: Vec<(&Rc<Interface>, &Rc<Interface>, Option<Path>)> = Vec::new();
        if self.wired() {
            for peer in interfaces {
                let target = (device.clone(), peer.name.clone());
                if !self.terminal(&target) {
                    continue;
                }
                // Routed from the peripheral, the direction its data flows in. The first of the best is taken.
                let mut best: Option<(&Rc<Interface>, Path, (bool, usize))> = None;
                for candidate in own {
                    let host_node = (host_device.clone(), candidate.name.clone());
                    let Some(path) = self.path(std::slice::from_ref(&target), |node| *node == host_node, false) else {
                        continue;
                    };
                    let rank = (shared_network(candidate, peer).is_none(), path.ids.len());
                    if best.as_ref().map_or(true, |(_, _, found)| rank < *found) {
                        best = Some((candidate, path, rank));
                    }
                }
                if let Some((candidate, path, _)) = best {
                    pairs.push((candidate, peer, Some(path)));
                }
            }
            if pairs.is_empty() {
                return Err(self.fail(format!(
                    "peripheral '{}' is device '{}', which no connection path joins to device '{}' of compute unit \
                     '{unit}'",
                    peripheral.py_str(),
                    device.py_str(),
                    host_device.py_str()
                )));
            }
        } else {
            let sharing = interfaces
                .iter()
                .flat_map(|peer| own.iter().map(move |candidate| (candidate, peer)))
                .find(|(candidate, peer)| shared_network(candidate, peer).is_some());
            pairs.extend(sharing.map(|(candidate, peer)| (candidate, peer, None)));
        }
        let mut hosts = Vec::with_capacity(pairs.len());
        for (candidate, peer, path) in pairs {
            let shared = shared_network(candidate, peer);
            let peer_address = shared.and_then(|shared| {
                let on_network = peer.attachments.iter().find(|a| a.network == shared.network);
                on_network.and_then(|attachment| attachment.address.clone())
            });
            let (ids, hops) = match path {
                Some(path) => (Some(path.ids.into_iter().rev().collect()), Some(path.hops)),
                None => (None, None),
            };
            hosts.push(Host {
                compute_unit: unit.to_string(),
                environment: environment.id.clone(),
                device: host_device.clone(),
                interface: candidate.name.clone(),
                peer_interface: peer.name.clone(),
                peer_address,
                network: shared.map_or(Value::Null, |shared| shared.network.clone()),
                address: shared.and_then(|shared| shared.address.clone()),
                data_rate: peer.data_rate.clone(),
                path: ids,
                hops,
            });
        }
        Ok(hosts)
    }

    /// Value of each node parameter of a peripheral, from the first interface each compute unit reaches it by.
    ///
    /// A value differing between the compute units of the node fails: the node takes one value per architecture.
    fn parameter_values(
        &self,
        name: &Value,
        device: &Value,
        hosts: &[Host],
        parameters: &Value,
    ) -> EeResult<Vec<Value>> {
        let mut values = Vec::new();
        let mut firsts: IndexMap<&str, &Host> = IndexMap::new();
        for host in hosts {
            firsts.entry(&host.compute_unit).or_insert(host);
        }
        let name = name.py_str();
        for parameter in seq_or_empty(parameters)?.iter() {
            // A set in Python; its members are sorted where more than one is found.
            let mut found: IndexSet<Value> = IndexSet::new();
            for host in firsts.values() {
                let value = get_of(parameter, "value")?;
                let derived = match value.as_str() {
                    Some("address") => Some(Value::from(host.peer_address.clone())),
                    Some("interface") => Some(host.peer_interface.clone()),
                    Some("network") => Some(host.network.clone()),
                    Some("host_address") => Some(Value::from(host.address.clone())),
                    Some("host_interface") => Some(host.interface.clone()),
                    Some("device") => Some(device.clone()),
                    _ => None,
                };
                let Some(derived) = derived else {
                    return Err(self.fail(format!(
                        "peripheral '{name}' gives parameter '{}' an unknown value '{}' {}",
                        get(parameter, "name").py_str(),
                        value.py_str(),
                        pyfmt::str_list_repr(&DERIVED_VALUES)
                    )));
                };
                found.insert(derived);
            }
            if found.is_empty() || found.contains(&Value::Null) {
                return Err(self.fail(format!(
                    "peripheral '{name}' gives parameter '{}' its {}, which device '{}' has none of on the way to \
                     the node's compute unit",
                    fields::item(parameter, "name")?.py_str(),
                    fields::item(parameter, "value")?.py_str(),
                    device.py_str()
                )));
            }
            if found.len() > 1 {
                return Err(self.fail(format!(
                    "peripheral '{name}' gives parameter '{}' different values {} on the compute units of its node",
                    fields::item(parameter, "name")?.py_str(),
                    list_repr(&sorted(found.into_iter().collect())?)
                )));
            }
            let parameter_name = fields::item(parameter, "name")?;
            values.push(vmap! {
                "name" => parameter_name.clone(),
                "value" => get(parameter, "value").clone(),
                "argument" => peripheral_argument(&name, &parameter_name.py_str()),
                "resolved" => found.pop().unwrap_or(Value::Null),
            });
        }
        Ok(values)
    }

    /// Warns of a gateway environment with its own network namespace that the host interface is outside of.
    ///
    /// Such an environment reaches an Ethernet peripheral only by its own address on the peripheral's network,
    /// and a CAN or other bus interface not at all.
    fn warn_namespace(&self, name: &Value, device: &Value, hosts: &[Host]) {
        for host in hosts {
            let Some(environment) = self.environments.get(&host.environment) else {
                continue;
            };
            if environment.network != NETWORK_OWN {
                continue;
            }
            let subnet = Some(&host.network)
                .filter(|network| network.truthy())
                .and_then(|network| self.networks.get(network))
                .and_then(Option::as_ref);
            let own = environment.address.as_deref().and_then(ip_address_text);
            if let (Some(subnet), Some(own)) = (subnet, own) {
                if own.version() == subnet.version() && subnet.contains(&own) {
                    continue;
                }
            }
            LOGGER.warning(format!(
                "E/E architecture '{}': peripheral '{}' (device '{}') reaches compute unit '{}' over interface '{}' of \
                 device '{}', outside the own network namespace of environment '{}'{}",
                self.architecture.name,
                name.py_str(),
                device.py_str(),
                host.compute_unit,
                host.interface.py_str(),
                host.device.py_str(),
                environment.id,
                self.source
            ));
        }
    }

    /// Device of every peripheral of the system, with its gateway nodes, the interfaces their compute units reach
    /// it by and the values the nodes take.
    ///
    /// A peripheral naming no node is reached from the compute units of its component.
    pub(crate) fn bind_peripherals(
        &self,
        peripherals: &Value,
        units_of: &IndexMap<Option<String>, Vec<String>>,
        system_name: &str,
        component_of: &dyn Fn(&str) -> EeResult<Value>,
    ) -> EeResult<Vec<Peripheral>> {
        let declared = self.named(peripherals, "peripheral", &format!("system '{system_name}'"))?;
        let entries = seq_or_empty(&self.architecture.bindings)?;
        let bindings: Vec<&Value> = entries
            .iter()
            .filter(|binding| binding.get("peripheral").is_some())
            .collect();
        let repeated = duplicates(bindings.iter().map(|binding| get(binding, "peripheral")))?;
        if !repeated.is_empty() {
            return Err(self.fail(format!(
                "peripheral(s) {} are bound more than once",
                list_repr(&repeated)
            )));
        }
        let mut records = Vec::with_capacity(bindings.len());
        for binding in &bindings {
            let name = get(binding, "peripheral");
            let place = format!("binding of peripheral '{}'", name.py_str());
            let device = self.require(binding, "device", &place)?;
            let Some(peripheral) = declared.get(name) else {
                return Err(self.fail(format!(
                    "binds '{}', which is no peripheral of system '{system_name}' {}",
                    name.py_str(),
                    list_repr(&sorted(declared.keys().cloned().collect())?)
                )));
            };
            let Some(record) = self.devices.get(hashable(device)?) else {
                return Err(self.fail(format!(
                    "binds peripheral '{}' to undeclared device '{}' {}",
                    name.py_str(),
                    device.py_str(),
                    list_repr(&sorted(self.devices.keys().cloned().collect())?)
                )));
            };
            let bound_interface = get(binding, "interface");
            let mut interfaces: Vec<Rc<Interface>> = record.interfaces.clone();
            if !bound_interface.is_null() {
                interfaces.retain(|interface| interface.name == *bound_interface);
                if interfaces.is_empty() {
                    return Err(self.fail(format!(
                        "binds peripheral '{}' to interface '{}', which device '{}' does not have",
                        name.py_str(),
                        bound_interface.py_str(),
                        device.py_str()
                    )));
                }
            }
            let mut nodes: IndexSet<String> = IndexSet::new();
            let mut repeated_nodes: IndexSet<String> = IndexSet::new();
            for path in peripheral_nodes(peripheral) {
                if nodes.contains(&path) {
                    repeated_nodes.insert(path);
                } else {
                    nodes.insert(path);
                }
            }
            for path in &repeated_nodes {
                LOGGER.warning(format!(
                    "E/E architecture '{}': peripheral '{}' names node '{path}' more than once{}",
                    self.architecture.name,
                    name.py_str(),
                    self.source
                ));
            }
            let component = get(peripheral, "component");
            if !component.is_null() && !is_component(units_of, component)? {
                return Err(self.fail(format!(
                    "peripheral '{}' names '{}', which is no component of '{system_name}'",
                    name.py_str(),
                    component.py_str()
                )));
            }
            let mut gateways = Vec::with_capacity(nodes.len());
            for path in nodes {
                let held_by = component_of(&path)?;
                if held_by.is_null() {
                    return Err(self.fail(format!(
                        "peripheral '{}' names node '{path}', which no component of '{system_name}' holds",
                        name.py_str()
                    )));
                }
                let compute_units = units_named(units_of, &held_by)?.to_vec();
                gateways.push(Gateway {
                    node: path,
                    component: held_by,
                    compute_units,
                });
            }
            let units: IndexSet<&String> = if gateways.is_empty() {
                units_named(units_of, component)?.iter().collect()
            } else {
                gateways.iter().flat_map(|gateway| &gateway.compute_units).collect()
            };
            let bound: Vec<&String> = units
                .iter()
                .copied()
                .filter(|unit| self.environment_of.contains_key(*unit))
                .collect();
            let parameters = get(peripheral, "parameters");
            if parameters.truthy() && !units.is_empty() && bound.is_empty() {
                let units: Vec<&String> = units.into_iter().collect();
                return Err(self.fail(format!(
                    "peripheral '{}' gives node parameters, and none of its compute unit(s) {} is bound to an \
                     environment",
                    name.py_str(),
                    pyfmt::str_list_repr(&units)
                )));
            }
            let mut hosts = Vec::new();
            for unit in bound {
                hosts.extend(self.hosts(unit, device, name, &interfaces)?);
            }
            self.warn_namespace(name, device, &hosts);
            let addresses = interfaces
                .iter()
                .flat_map(|interface| {
                    interface
                        .attachments
                        .iter()
                        .map(|a| (interface.name.clone(), a.clone()))
                })
                .collect();
            let parameters = self.parameter_values(name, device, &hosts, parameters)?;
            records.push(Peripheral {
                name: name.clone(),
                device: device.clone(),
                interface: bound_interface.clone(),
                component: match gateways.first() {
                    Some(gateway) if component.is_null() => gateway.component.clone(),
                    _ => component.clone(),
                },
                nodes: gateways,
                description: get_or(peripheral, "description", ""),
                addresses,
                hosts,
                parameters,
            });
        }
        // A set in Python, sorted before it is read.
        let unbound: Vec<Value> = declared
            .keys()
            .filter(|name| !bindings.iter().any(|binding| get(binding, "peripheral") == *name))
            .cloned()
            .collect();
        let unbound = sorted(unbound)?;
        if !unbound.is_empty() {
            return Err(self.fail(format!(
                "peripheral(s) {} of system '{system_name}' are bound to no device",
                list_repr(&unbound)
            )));
        }
        Ok(records)
    }

    /// Address the environment answers on: on a network that carries daemon traffic when one is declared, else
    /// preferring a network the main environment's device is on.
    fn reach_address(&self, environment: &Environment, main_device: Option<&Value>) -> Option<String> {
        if environment.network == NETWORK_OWN {
            return environment.address.clone();
        }
        let no_networks = Vec::new();
        let networks_of = |device: &Value| self.device_networks.get(device).unwrap_or(&no_networks);
        let mut attached = networks_of(&environment.device)
            .iter()
            .filter_map(|(network, address)| Some((network, address.as_ref().filter(|address| !address.is_empty())?)));
        if !self.daemon_networks.is_empty() {
            return attached
                .find(|(network, _)| self.daemon_networks.contains(*network))
                .map(|(_, address)| address.clone());
        }
        let attached: Vec<(&Value, &String)> = attached.collect();
        let shared = main_device.map_or(&no_networks, networks_of);
        let on_shared = attached
            .iter()
            .find(|(network, _)| shared.iter().any(|(other, _)| other == *network));
        on_shared.or(attached.first()).map(|(_, address)| (*address).clone())
    }

    /// Daemon reachability of the bound environments; returns the main environment.
    pub(crate) fn check_daemons(&mut self) -> EeResult<Value> {
        let main = &self.architecture.main_environment;
        let main_environment = hashable(main)?.as_str().and_then(|main| self.environments.get(main));
        if !main.is_null() && main_environment.is_none() {
            return Err(self.fail(format!(
                "main environment '{}' is not declared {}",
                main.py_str(),
                sorted_repr(self.environments.keys())
            )));
        }
        let main_device = main_environment.map(|environment| environment.device.clone());
        let addresses: Vec<Option<String>> = self
            .environments
            .values()
            .map(|environment| self.reach_address(environment, main_device.as_ref()))
            .collect();
        for (environment, address) in self.environments.values_mut().zip(addresses) {
            environment.address = address;
        }
        let bound: Vec<&Environment> = self
            .environments
            .values()
            .filter(|environment| !environment.compute_units.is_empty())
            .collect();
        if bound.len() < 2 {
            return Ok(main.clone());
        }
        let Some(main_environment) = main.as_str().and_then(|main| self.environments.get(main)) else {
            return Err(
                self.fail("compute units are bound to several environments; 'main_environment' names the serving one")
            );
        };
        let mut serving = bound.clone();
        if !bound.iter().any(|environment| environment.id == main_environment.id) {
            serving.insert(0, main_environment);
        }
        let missing: Vec<&String> = serving
            .iter()
            .filter(|environment| environment.daemon_port.is_none())
            .map(|environment| &environment.id)
            .collect();
        if !missing.is_empty() {
            return Err(self.fail(format!(
                "environment(s) {} need a 'daemon_port'",
                pyfmt::str_list_repr(&missing)
            )));
        }
        let ports: Vec<Value> = serving
            .iter()
            .map(|environment| Value::from(environment.daemon_port))
            .collect();
        let repeated = duplicates(&ports)?;
        if !repeated.is_empty() {
            return Err(self.fail(format!(
                "daemon port(s) {} are used by more than one environment",
                list_repr(&repeated)
            )));
        }
        for environment in &bound {
            if environment.network_namespace != main_environment.network_namespace && environment.address.is_none() {
                return Err(self.fail(format!(
                    "environment '{}' is outside the main environment's network and has no address",
                    environment.id
                )));
            }
        }
        Ok(main.clone())
    }

    /// Warnings for connections between environments of one device that share no memory.
    pub(crate) fn warn_shared_memory(&self, pairs: &BTreeSet<(String, String)>) -> Vec<String> {
        let environment_of = |unit: &String| self.environment_of.get(unit).and_then(|key| self.environments.get(key));
        let mut warnings = Vec::new();
        for (first, second) in pairs {
            let (Some(a), Some(b)) = (environment_of(first), environment_of(second)) else {
                continue;
            };
            if a.id == b.id || a.device != b.device || (a.shared_memory && b.shared_memory) {
                continue;
            }
            warnings.push(format!(
                "E/E architecture '{}': compute units '{first}' ({}) and '{second}' ({}) exchange topics on device \
                 '{}' without shared memory; disable the DDS shared memory transport in these environments{}",
                self.architecture.name,
                a.id,
                b.id,
                a.device.py_str(),
                self.source
            ));
        }
        warnings
    }
}
