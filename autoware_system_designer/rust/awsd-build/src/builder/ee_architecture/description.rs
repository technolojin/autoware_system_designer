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

//! Reading of the networks, devices and connections of the description into the resolver state.

use std::rc::Rc;

use awsd_base::{pyfmt, Error, Map, Value};
use awsd_model::model::config::{Config, DEVICE_ROLES};
use awsd_model::model::fields::{self, PyError};
use indexmap::{IndexMap, IndexSet};

use super::base::{
    duplicates, parse_bitrate, EeError, EeResult, Node, CARRIES_DAEMON, COMPUTE_KEYS, DEFAULT_INTERFACE_TYPE,
    FORWARDING_ROLES, MAX_VLAN, NETWORK_HOST, NETWORK_OWN,
};
use super::ipaddress::{ip_address, ip_network, IpAddress};
use super::pyops::{get, get_or, hashable, items_or_empty, list_repr, min_number, seq_or_empty, sorted, sorted_set};
use super::resolve::{Attachment, Connection, Device, Environment, Interface, Resolver};

/// Device entities one inside the other beyond which a description is given up, as Python gives up a recursion
/// that deep.
const MAX_PART_DEPTH: usize = 200;

/// True for the role of a device that forwards frames between its ports.
pub(crate) fn is_forwarding(role: &Value) -> bool {
    role.as_str().is_some_and(|role| FORWARDING_ROLES.contains(&role))
}

/// `{**entry, **given}`: an entry of a device entity with the settings an instance gives laid over it.
fn laid_over(entry: &Value, given: Option<&Value>) -> Value {
    let mut merged = entry.as_map().cloned().unwrap_or_default();
    if let Some(Value::Map(given)) = given {
        merged.extend(given.clone());
    }
    Value::Map(merged)
}

impl Resolver<'_> {
    pub(crate) fn fail(&self, message: impl AsRef<str>) -> EeError {
        Error::validation(format!(
            "E/E architecture '{}': {}{}",
            self.architecture.name,
            message.as_ref(),
            self.source
        ))
        .into()
    }

    /// Value of a key an entry of the description must set.
    pub(crate) fn require<'v>(&self, entry: &'v Value, key: &str, place: &str) -> EeResult<&'v Value> {
        if !entry.is_map() {
            return Err(self.fail(format!("{place} is no mapping: {}", entry.py_repr())));
        }
        entry
            .get_some(key)
            .ok_or_else(|| self.fail(format!("{place} has no '{key}'")))
    }

    /// Rate of a value: a null for none, else an integer that is not negative. A rate written as a bool is an
    /// integer to Python and stays the bool.
    fn rate(&self, value: &Value, place: &str) -> EeResult<Value> {
        match value {
            Value::Null | Value::Bool(_) => Ok(value.clone()),
            value => match parse_bitrate(value) {
                Ok(Some(rate)) if rate >= 0 => Ok(Value::Int(rate)),
                Ok(None) => Ok(Value::Null),
                _ => Err(self.fail(format!(
                    "{place} has invalid rate '{}'; an integer or a number suffixed k, M or G",
                    value.py_str()
                ))),
            },
        }
    }

    /// Integer value of an optional key, not below lowest when given.
    fn integer(&self, entry: &Value, key: &str, place: &str, lowest: Option<i64>) -> EeResult<Option<i64>> {
        let value = get(entry, key);
        match value {
            Value::Null => Ok(None),
            Value::Int(integer) if lowest.map_or(true, |lowest| *integer >= lowest) => Ok(Some(*integer)),
            value => {
                let floor = match lowest {
                    None => "an integer".to_string(),
                    Some(lowest) => format!("an integer of {lowest} or more"),
                };
                Err(self.fail(format!("{place} has invalid {key} '{}'; {floor}", value.py_str())))
            }
        }
    }

    /// Computing hardware of a device: processor, cores, memory, gpu, gpu_memory.
    fn compute(&self, value: &Value, place: &str) -> EeResult<Value> {
        if value.is_null() {
            return Ok(Value::Null);
        }
        let unknown = match value {
            Value::Map(compute) => {
                let known = |key: &&Value| key.as_str().is_some_and(|key| COMPUTE_KEYS.contains(&key));
                Some(sorted_set(compute.keys().filter(|key| !known(key)).cloned())?)
            }
            _ => None,
        };
        if unknown.map_or(true, |unknown| !unknown.is_empty()) {
            return Err(self.fail(format!(
                "{place} has invalid compute {}; a mapping of {}",
                value.py_repr(),
                pyfmt::str_list_repr(&COMPUTE_KEYS)
            )));
        }
        self.integer(value, "cores", &format!("compute of {place}"), Some(1))?;
        Ok(value.clone())
    }

    /// Capability names of a key given as one name or a list of names.
    pub(crate) fn names(&self, value: &Value, key: &str, place: &str) -> EeResult<Vec<String>> {
        let names = match value {
            Value::Null => return Ok(Vec::new()),
            Value::Str(name) => return Ok(vec![name.clone()]),
            Value::List(names) => names.iter().map(|name| name.as_str().map(str::to_string)).collect(),
            _ => None,
        };
        names.ok_or_else(|| {
            self.fail(format!(
                "{place} has invalid '{key}' {}; a name or a list of names",
                value.py_repr()
            ))
        })
    }

    fn address(&self, text: &Value, place: &str) -> EeResult<IpAddress> {
        ip_address(text).ok_or_else(|| self.fail(format!("{place} has invalid address '{}'", text.py_str())))
    }

    pub(crate) fn read_networks(&mut self) -> EeResult<()> {
        let architecture = self.architecture;
        let networks = seq_or_empty(&architecture.networks)?;
        for network in networks.iter() {
            self.require(network, "name", "a network")?;
        }
        let repeated = duplicates(networks.iter().map(|network| get(network, "name")))?;
        if !repeated.is_empty() {
            return Err(self.fail(format!("duplicate network(s) {}", list_repr(&repeated))));
        }
        for network in networks.iter() {
            let name = get(network, "name");
            let subnet = match get(network, "subnet") {
                Value::Null => None,
                subnet => Some(ip_network(subnet).ok_or_else(|| {
                    let (name, subnet) = (name.py_str(), subnet.py_str());
                    self.fail(format!("network '{name}' has invalid subnet '{subnet}'"))
                })?),
            };
            self.networks.insert(name.clone(), subnet.clone());
            let carries = get(network, "carries");
            if carries.truthy() && fields::contains(carries, CARRIES_DAEMON)? {
                self.daemon_networks.insert(name.clone());
            }
            let place = format!("network '{}'", name.py_str());
            let vlan = self.integer(network, "vlan", &place, Some(1))?;
            if let Some(vlan) = vlan.filter(|vlan| *vlan > MAX_VLAN) {
                return Err(self.fail(format!("{place} has invalid vlan '{vlan}'; at most {MAX_VLAN}")));
            }
            let gateway = get(network, "gateway");
            if !gateway.is_null() {
                let address = self.address(gateway, &place)?;
                if let Some(subnet) = subnet.filter(|subnet| !subnet.contains(&address)) {
                    let gateway = gateway.py_str();
                    return Err(self.fail(format!("{place} has gateway {gateway} outside {subnet}")));
                }
            }
        }
        Ok(())
    }

    fn definition(&self, name: &Value, place: &str, stack: &[Value]) -> EeResult<Rc<Config>> {
        if stack.contains(name) {
            return Err(self.fail(format!(
                "{place} is of device '{}', which contains itself {}",
                name.py_str(),
                list_repr(stack)
            )));
        }
        let Some(device_lookup) = self.device_lookup else {
            return Err(self.fail(format!(
                "{place} is of device '{}', and no device entities are available",
                name.py_str()
            )));
        };
        if stack.len() >= MAX_PART_DEPTH {
            return Err(PyError::new("RecursionError", "maximum recursion depth exceeded").into());
        }
        match device_lookup(name) {
            Err(error) if error.is_validation() => Err(self.fail(format!("{place}: {error}"))),
            found => found,
        }
    }

    /// The entries of a list by their names, each of which is given once.
    pub(crate) fn named(&self, entries: &Value, what: &str, place: &str) -> EeResult<IndexMap<Value, Value>> {
        let entries = seq_or_empty(entries)?;
        for entry in entries.iter() {
            self.require(entry, "name", &format!("a {what} of {place}"))?;
        }
        let repeated = duplicates(entries.iter().map(|entry| get(entry, "name")))?;
        if !repeated.is_empty() {
            return Err(self.fail(format!("{place} has duplicate {what}(s) {}", list_repr(&repeated))));
        }
        Ok(entries
            .iter()
            .map(|entry| (get(entry, "name").clone(), entry.clone()))
            .collect())
    }

    /// Entries of a device entity with the instance's settings of the same name laid over them.
    fn configured(
        &self,
        defined: &IndexMap<Value, Value>,
        given: &IndexMap<Value, Value>,
        what: &str,
        place: &str,
    ) -> EeResult<Vec<Value>> {
        let unknown = sorted_set(given.keys().filter(|name| !defined.contains_key(*name)).cloned())?;
        if !unknown.is_empty() {
            let known = sorted(defined.keys().cloned().collect())?;
            return Err(self.fail(format!(
                "{place} configures {what}(s) {} its device does not have {}",
                list_repr(&unknown),
                list_repr(&known)
            )));
        }
        Ok(defined
            .iter()
            .map(|(name, entry)| laid_over(entry, given.get(name)))
            .collect())
    }

    fn attachments(&mut self, interface: &Value, place: &str) -> EeResult<Vec<Attachment>> {
        let mut entries = items_or_empty(get(interface, "networks"))?;
        if let Some(network) = interface.get("network") {
            let mut entry = Map::new();
            entry.insert("network", network.clone());
            entry.insert("address", get(interface, "address").clone());
            entries.insert(0, Value::Map(entry));
        } else if interface.get("address").is_some() {
            return Err(self.fail(format!("{place} has an address and names no network")));
        }
        let mut attachments = Vec::new();
        for entry in &entries {
            let network = self.require(entry, "network", &format!("a network entry of {place}"))?;
            let Some(subnet) = self.networks.get(hashable(network)?) else {
                return Err(self.fail(format!("{place} is on undeclared network '{}'", network.py_str())));
            };
            let address = match get(entry, "address") {
                Value::Null => None,
                address => {
                    let address = self.address(address, place)?;
                    if let Some(subnet) = subnet.as_ref().filter(|subnet| !subnet.contains(&address)) {
                        return Err(self.fail(format!(
                            "{place} has address {address} outside {subnet} of network '{}'",
                            network.py_str()
                        )));
                    }
                    self.addresses.push((network.clone(), address.to_string()));
                    Some(address.to_string())
                }
            };
            attachments.push(Attachment {
                network: network.clone(),
                address,
            });
        }
        let repeated = duplicates(attachments.iter().map(|attachment| &attachment.network))?;
        if !repeated.is_empty() {
            return Err(self.fail(format!(
                "{place} is on network(s) {} more than once",
                list_repr(&repeated)
            )));
        }
        Ok(attachments)
    }

    /// Resolved record of one device instance and, for a composite device, of its parts.
    fn add_device(
        &mut self,
        device_id: &Value,
        instance: &Value,
        definition_name: &Value,
        parent: &Value,
        stack: &[Value],
    ) -> EeResult<()> {
        let place = format!("device '{}'", device_id.py_str());
        let given_interfaces = self.named(get(instance, "interfaces"), "interface", &place)?;
        let given_environments = self.named(get(instance, "environments"), "environment", &place)?;
        let given_parts = self.named(get(instance, "parts"), "part", &place)?;
        let definition_place = format!("device '{}'", definition_name.py_str());
        let mut definition: Option<Rc<Config>> = None;
        let (interfaces, environments, role, hardware, compute);
        if definition_name.is_null() {
            interfaces = given_interfaces.values().cloned().collect::<Vec<_>>();
            environments = given_environments.values().cloned().collect::<Vec<_>>();
            role = match get(instance, "role") {
                role if role.truthy() => role.clone(),
                _ if environments.is_empty() => Value::from("other"),
                _ => Value::from("ecu"),
            };
            hardware = get(instance, "hardware").clone();
            compute = self.compute(get(instance, "compute"), &place)?;
            if !given_parts.is_empty() {
                return Err(self.fail(format!("{place} configures parts and is of no device entity")));
            }
        } else {
            let config = self.definition(definition_name, &place, stack)?;
            let Some(device) = config.as_device() else {
                let message = format!("'{}' object has no attribute 'interfaces'", config.class_name());
                return Err(PyError::new("AttributeError", message).into());
            };
            for key in ["role", "hardware", "compute"] {
                if instance.get(key).is_some() {
                    return Err(self.fail(format!(
                        "{place} takes its {key} from device '{}'",
                        definition_name.py_str()
                    )));
                }
            }
            interfaces = self.configured(
                &self.named(&device.interfaces, "interface", &definition_place)?,
                &given_interfaces,
                "interface",
                &place,
            )?;
            environments = self.configured(
                &self.named(&device.environments, "environment", &definition_place)?,
                &given_environments,
                "environment",
                &place,
            )?;
            role = device.role.clone();
            hardware = device.hardware.clone();
            compute = self.compute(get(&device.config, "compute"), &definition_place)?;
            definition = Some(Rc::clone(&config));
        }
        if !role.as_str().is_some_and(|role| DEVICE_ROLES.contains(&role)) {
            return Err(self.fail(format!(
                "{place} has unknown role '{}' {}",
                role.py_str(),
                pyfmt::str_list_repr(&DEVICE_ROLES)
            )));
        }

        let description = match get(instance, "description") {
            description if description.truthy() => description.clone(),
            _ => match &definition {
                Some(definition) => get_or(&definition.config, "description", ""),
                None => Value::from(""),
            },
        };
        let mut record = Device {
            id: device_id.clone(),
            name: get(instance, "name").clone(),
            parent: parent.clone(),
            definition: definition_name.clone(),
            role,
            hardware,
            compute,
            description,
            interfaces: Vec::new(),
            environments: Vec::new(),
        };
        let mut attached: Vec<(Value, Option<String>)> = Vec::new();
        for interface in &interfaces {
            let name = get(interface, "name");
            let label = format!("interface '{}' of {place}", name.py_str());
            let attachments = self.attachments(interface, &label)?;
            attached.extend(attachments.iter().map(|a| (a.network.clone(), a.address.clone())));
            record.interfaces.push(Rc::new(Interface {
                name: name.clone(),
                r#type: get_or(interface, "type", DEFAULT_INTERFACE_TYPE),
                bitrate: self.rate(get(interface, "bitrate"), &label)?,
                data_rate: self.rate(get(interface, "data_rate"), &label)?,
                mtu: self.integer(interface, "mtu", &label, Some(1))?,
                priority: self.integer(interface, "priority", &label, None)?,
                description: get_or(interface, "description", ""),
                attachments,
            }));
        }
        self.device_networks.insert(device_id.clone(), attached);

        for environment in &environments {
            let name = get(environment, "name");
            let key = format!("{}/{}", device_id.py_str(), name.py_str());
            let network = match environment.get("network") {
                None => NETWORK_HOST,
                Some(network) => match network.as_str() {
                    Some(NETWORK_HOST) => NETWORK_HOST,
                    Some(NETWORK_OWN) => NETWORK_OWN,
                    _ => {
                        return Err(self.fail(format!(
                            "environment '{key}' has invalid network '{}'; '{NETWORK_HOST}' or '{NETWORK_OWN}'",
                            network.py_str()
                        )))
                    }
                },
            };
            let daemon_port = match get(environment, "daemon_port") {
                Value::Null => None,
                Value::Int(port) if (1..=65535).contains(port) => Some(*port),
                port => {
                    return Err(self.fail(format!(
                        "environment '{key}' has invalid daemon_port '{}'; a port number",
                        port.py_str()
                    )))
                }
            };
            let given_address = get(environment, "address");
            let mut address = None;
            if network == NETWORK_OWN {
                if given_address.is_null() {
                    return Err(self.fail(format!("environment '{key}' has its own network and needs an address")));
                }
                let own = self
                    .address(given_address, &format!("environment '{key}'"))?
                    .to_string();
                self.addresses.push((Value::Null, own.clone()));
                address = Some(own);
            } else if !given_address.is_null() {
                return Err(self.fail(format!(
                    "environment '{key}' shares the device's network and takes no address"
                )));
            }
            record.environments.push(key.clone());
            let record = Environment {
                id: key.clone(),
                device: device_id.clone(),
                name: name.clone(),
                kind: get_or(environment, "kind", "host"),
                os: get(environment, "os").clone(),
                network: network.to_string(),
                network_namespace: if network == NETWORK_OWN {
                    Value::from(&key)
                } else {
                    device_id.clone()
                },
                address,
                shared_memory: get(environment, "shared_memory").truthy(),
                daemon_port,
                provides: self.names(
                    get(environment, "provides"),
                    "provides",
                    &format!("environment '{key}'"),
                )?,
                compute_units: Vec::new(),
            };
            self.environments.insert(key, record);
        }
        self.devices.insert(device_id.clone(), record);

        let Some(definition) = definition else {
            return Ok(());
        };
        let Some(device) = definition.as_device() else {
            return Ok(());
        };
        let parts = self.named(&device.parts, "part", &definition_place)?;
        let unknown = sorted_set(given_parts.keys().filter(|name| !parts.contains_key(*name)).cloned())?;
        if !unknown.is_empty() {
            let known = sorted(parts.keys().cloned().collect())?;
            return Err(self.fail(format!(
                "{place} configures part(s) {} its device does not have {}",
                list_repr(&unknown),
                list_repr(&known)
            )));
        }
        let mut inner_stack = stack.to_vec();
        inner_stack.push(definition_name.clone());
        for (name, part) in &parts {
            let part_id = Value::from(format!("{}.{}", device_id.py_str(), name.py_str()));
            let mut part_instance = Map::new();
            part_instance.insert("description", get_or(part, "description", ""));
            if let Some(Value::Map(given)) = given_parts.get(name) {
                part_instance.extend(given.clone());
            }
            part_instance.insert("name", name.clone());
            let part_place = format!("part '{}' of {definition_place}", name.py_str());
            let part_device = self.require(part, "device", &part_place)?;
            self.add_device(
                &part_id,
                &Value::Map(part_instance),
                part_device,
                device_id,
                &inner_stack,
            )?;
        }
        for connection in seq_or_empty(&device.connections)?.iter() {
            self.add_connection(connection, device_id)?;
        }
        Ok(())
    }

    pub(crate) fn read_devices(&mut self) -> EeResult<()> {
        let architecture = self.architecture;
        let devices = seq_or_empty(&architecture.devices)?;
        for device in devices.iter() {
            self.require(device, "name", "a device")?;
        }
        let repeated = duplicates(devices.iter().map(|device| get(device, "name")))?;
        if !repeated.is_empty() {
            return Err(self.fail(format!("duplicate device(s) {}", list_repr(&repeated))));
        }
        for device in devices.iter() {
            self.add_device(get(device, "name"), device, get(device, "device"), &Value::Null, &[])?;
        }
        let repeated = self.repeated_addresses();
        if !repeated.is_empty() {
            return Err(self.fail(format!(
                "address(es) {} are assigned more than once",
                pyfmt::str_list_repr(&repeated)
            )));
        }
        Ok(())
    }

    /// Addresses assigned twice on one network; an environment's own address is unique over all networks.
    fn repeated_addresses(&self) -> Vec<&str> {
        let mut seen: IndexSet<&(Value, String)> = IndexSet::new();
        let mut twice: Vec<&(Value, String)> = Vec::new();
        for assigned in &self.addresses {
            if seen.contains(assigned) && !twice.contains(&assigned) {
                twice.push(assigned);
            }
            seen.insert(assigned);
        }
        let own: IndexSet<&str> = self
            .addresses
            .iter()
            .filter(|(network, _)| network.is_null())
            .map(|(_, address)| address.as_str())
            .collect();
        let shared = self
            .addresses
            .iter()
            .filter(|(network, address)| !network.is_null() && own.contains(address.as_str()));
        let repeated: IndexSet<&str> = twice
            .into_iter()
            .chain(shared)
            .map(|(_, address)| address.as_str())
            .collect();
        repeated.into_iter().collect()
    }

    pub(crate) fn interface(&self, node: &Node) -> Option<&Rc<Interface>> {
        let (device, name) = node;
        self.devices
            .get(device)?
            .interfaces
            .iter()
            .find(|interface| interface.name == *name)
    }

    /// Interface an endpoint names; inside a device entity the endpoint is relative to its instance.
    pub(crate) fn node(&self, text: &Value, place: &str, internal: &Value, port_optional: bool) -> EeResult<Node> {
        let path = if internal.truthy() {
            Value::from(format!("{}.{}", internal.py_str(), text.py_str()))
        } else {
            text.clone()
        };
        if let Some(device) = self.devices.get(hashable(&path)?) {
            if !port_optional || !is_forwarding(&device.role) {
                return Err(self.fail(format!(
                    "{place} names device '{}' and no interface of it",
                    path.py_str()
                )));
            }
            return Ok((path, Value::Null));
        }
        let Value::Str(path) = &path else {
            return Err(PyError::attribute(&path, "rpartition").into());
        };
        let (device, name) = path.rsplit_once('.').unwrap_or(("", path));
        let Some(record) = self.devices.get(device) else {
            return Err(self.fail(format!(
                "{place} names '{}', which is no interface of a declared device",
                text.py_str()
            )));
        };
        let node = (Value::from(device), Value::from(name));
        if !record.interfaces.iter().any(|interface| interface.name == node.1) {
            let known = sorted(
                record
                    .interfaces
                    .iter()
                    .map(|interface| interface.name.clone())
                    .collect(),
            )?;
            return Err(self.fail(format!(
                "{place} names interface '{name}', which device '{device}' does not have {}",
                list_repr(&known)
            )));
        }
        Ok(node)
    }

    pub(crate) fn add_connection(&mut self, connection: &Value, internal: &Value) -> EeResult<()> {
        let inside = if internal.truthy() {
            format!(" inside device '{}'", internal.py_str())
        } else {
            String::new()
        };
        let (link, bus) = (connection.get("link"), connection.get("bus"));
        let (kind, ends) = match (link, bus) {
            (Some(ends), None) => ("link", ends),
            (None, Some(ends)) => ("bus", ends),
            _ => {
                return Err(self.fail(format!(
                    "connection {}{inside} sets neither or both of 'link' and 'bus'",
                    connection.py_repr()
                )))
            }
        };
        let index = self.connections.len();
        let name = get(connection, "name");
        let label = if name.truthy() {
            name.py_str()
        } else {
            format!("{kind} {}", ends.py_str())
        };
        let place = format!("connection '{label}'{inside}");
        let Some(texts) = ends.as_list().filter(|texts| texts.iter().all(Value::is_str)) else {
            return Err(self.fail(format!("{place} lists no interfaces in its '{kind}'")));
        };
        let mut nodes = Vec::with_capacity(texts.len());
        for text in texts {
            nodes.push(self.node(text, &place, internal, true)?);
        }
        for node in nodes.iter().filter(|node| !node.1.is_null()) {
            let taken = self.connections_of.get(node).map_or(&[][..], Vec::as_slice);
            if taken.iter().any(|other| self.connections[*other].internal == *internal) {
                return Err(self.fail(format!(
                    "{place} uses interface '{}.{}', which is connected already",
                    node.0.py_str(),
                    node.1.py_str()
                )));
            }
        }
        let interfaces: Vec<&Rc<Interface>> = nodes
            .iter()
            .filter(|node| !node.1.is_null())
            .filter_map(|node| self.interface(node))
            .collect();
        let mut types = Vec::with_capacity(interfaces.len());
        for interface in &interfaces {
            types.push(hashable(&interface.r#type)?.clone());
        }
        let types = sorted_set(types)?;
        if types.len() > 1 {
            return Err(self.fail(format!(
                "{place} joins interfaces of different types {}",
                list_repr(&types)
            )));
        }
        let mut bitrate = self.rate(get(connection, "bitrate"), &place)?;
        if bitrate.is_null() {
            let rates: Vec<Value> = interfaces
                .iter()
                .filter(|interface| interface.bitrate.truthy())
                .map(|interface| interface.bitrate.clone())
                .collect();
            bitrate = min_number(&rates).unwrap_or(Value::Null);
        }
        let mtu = interfaces.iter().filter_map(|interface| interface.mtu).min();
        let record = Connection {
            id: format!("c{index}"),
            kind,
            name: name.clone(),
            r#type: types
                .into_iter()
                .next()
                .unwrap_or_else(|| Value::from(DEFAULT_INTERFACE_TYPE)),
            bitrate,
            mtu,
            description: get_or(connection, "description", ""),
            internal: internal.clone(),
            endpoints: nodes.clone(),
        };
        self.connections.push(record);
        for node in nodes {
            self.connections_of.entry(node).or_default().push(index);
        }
        Ok(())
    }

    pub(crate) fn read_connections(&mut self) -> EeResult<()> {
        let architecture = self.architecture;
        let connections = seq_or_empty(&architecture.connections)?;
        let named = connections
            .iter()
            .filter(|connection| connection.is_map() && get(connection, "name").truthy())
            .map(|connection| get(connection, "name"));
        let repeated = duplicates(named)?;
        if !repeated.is_empty() {
            return Err(self.fail(format!("duplicate connection(s) {}", list_repr(&repeated))));
        }
        for connection in connections.iter() {
            self.add_connection(connection, &Value::Null)?;
        }
        Ok(())
    }

    pub(crate) fn wired(&self) -> bool {
        !self.connections.is_empty()
    }
}
