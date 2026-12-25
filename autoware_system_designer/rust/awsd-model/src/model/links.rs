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

//! Links between ports, and the connections of a design that ask for them.

use awsd_base::{format_source, Error, ErrorKind, Map, Result, SourceLocation, Value};

use crate::model::domain::{PORT_ROLES, SOURCE_ROLES};
use crate::model::fields::{text_or_none, PyError};
use crate::model::namespace::Namespace;
use crate::model::ports::Port;
use crate::model::serde::Dump;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConnectionType {
    ExternalToInternal = 1,
    InternalToInternal = 2,
    InternalToExternal = 3,
}

impl ConnectionType {
    pub fn value(self) -> i64 {
        self as i64
    }

    /// Name of the member, in upper case.
    pub fn name(self) -> &'static str {
        match self {
            ConnectionType::ExternalToInternal => "EXTERNAL_TO_INTERNAL",
            ConnectionType::InternalToInternal => "INTERNAL_TO_INTERNAL",
            ConnectionType::InternalToExternal => "INTERNAL_TO_EXTERNAL",
        }
    }
}

/// Link is a connection between two ports.
///
/// Making a link connects its ports: see `Link::new`. A link holds its ports and its namespace as shared
/// objects and is not changed once made, so a clone of a link stands for the link.
#[derive(Clone, Debug)]
pub struct Link {
    pub msg_type: Option<String>,
    /// From-port and to-port connection; exported boundary-relative by the serializer.
    pub from_port: Port,
    pub to_port: Port,
    /// Path of the instance holding the link: the shared object.
    pub namespace: Namespace,
}

impl Link {
    /// Link two ports and propagate what the link means to them.
    ///
    /// - From an out-port to an in-port, both of children: every port down both chains takes the ports of the
    ///   other side as users and servers, and the events of the node in-ports are triggered by those of their
    ///   publishers. The ports carry `msg_type`.
    /// - From an out-port of a child to a boundary output: the boundary port references the child port and
    ///   names the topic of the publishing node port, unless that port keeps a remapped or global topic.
    /// - From a boundary input to an in-port of a child: the boundary port references the child port, which
    ///   subscribes to the publishers of the boundary port.
    pub fn new(msg_type: Option<&str>, from_port: Port, to_port: Port, namespace: Namespace) -> Result<Link> {
        let link = Link {
            msg_type: msg_type.map(str::to_string),
            from_port,
            to_port,
            namespace,
        };
        link.check_connection()?;
        Ok(link)
    }

    pub fn unique_id(&self) -> String {
        self.namespace
            .unique_id(&["link", &self.from_port.unique_id(), &self.to_port.unique_id()])
    }

    /// A connection from a debug output or into debug inputs only.
    pub fn is_debug(&self) -> bool {
        self.from_port.is_debug() || self.to_port.is_debug()
    }

    /// Topic of the node port the from-port stands for.
    pub fn topic(&self) -> String {
        self.from_port
            .get_reference_list()
            .first()
            .map(Port::get_topic)
            .unwrap_or_default()
    }

    fn check_connection(&self) -> Result<()> {
        // if the from port is an out-port, it is internal port
        let is_from_port_internal = self.from_port.is_out_port();
        // if the to port is an in-port, it is internal port
        let is_to_port_internal = self.to_port.is_in_port();

        // case 1: from internal output to internal input
        if is_from_port_internal && is_to_port_internal {
            // propagate and finish the connection
            let from_port_list = self.from_port.get_reference_list();
            let to_port_ref_list = self.to_port.get_reference_list();

            // Module interface ports are proxies: every port down the chain carries servers
            // and users like the node ports it stands for, but holds no event of the trigger
            // chain. Topics resolve from the publishing node port.
            let mut to_port_list = to_port_ref_list.clone();
            for port in self.to_port.get_chain_list() {
                if !to_port_list.contains(&port) {
                    to_port_list.push(port);
                }
            }
            let from_port_chain = self.from_port.get_chain_list();

            // check the message type is the same
            let Some(from_port_ref) = from_port_list.first() else {
                return Err(PyError::new("IndexError", "list index out of range").into());
            };
            if from_port_ref.msg_type() != self.msg_type {
                return Err(Error::validation(format!(
                    "Message type mismatch on source port:\n  Link expects : {}\n  Port provides: {}\n  \
                     Connection  : {} -> {}\nAction        : Check the 'message_type' of the output port definition.",
                    text_or_none(&self.msg_type),
                    text_or_none(&from_port_ref.msg_type()),
                    from_port_ref.name(),
                    self.to_port.name()
                )));
            }
            for to_port in &to_port_list {
                if to_port.msg_type() != self.msg_type {
                    return Err(Error::validation(format!(
                        "Message type mismatch on target port:\n  Source expects: {}\n  Target provides: {}\n  \
                         Connection     : {} -> {}\nAction          : Align the 'message_type' of the input port \
                         with the source output.",
                        text_or_none(&self.msg_type),
                        text_or_none(&to_port.msg_type()),
                        self.from_port.name(),
                        to_port.name()
                    )));
                }
            }

            // link the ports
            for from_port in &from_port_chain {
                from_port.set_users(&to_port_list)?;
            }
            for to_port_ref in &to_port_list {
                to_port_ref.set_servers(&from_port_list)?;
            }

            // set the trigger event of the node to-ports
            for to_port_ref in &to_port_ref_list {
                for server_port in to_port_ref.servers_checked()? {
                    if let (Some(event), Some(server_event)) = (to_port_ref.event(), server_port.event()) {
                        event.add_trigger_event(&server_event, true)?;
                    }
                }
            }
        }
        // case 2: from internal output to external output
        else if is_from_port_internal && !is_to_port_internal {
            // The external port references its direct child; nested module ports chain down to the node port.
            self.to_port.set_references(&[self.from_port.clone()])?;
            // The module output names the published topic in the module layer, whether it is
            // connected or not; a preset topic (remap or global) is kept.
            let Some(node_port) = self.from_port.get_reference_list().into_iter().next() else {
                return Err(PyError::new("IndexError", "list index out of range").into());
            };
            let preset_port = [&self.from_port, &node_port]
                .into_iter()
                .find(|port| (port.is_remapped() || port.is_global()) && !port.topic().is_empty());
            match preset_port {
                Some(preset_port) => {
                    if preset_port.is_remapped() {
                        self.to_port.set_is_remapped(true);
                    } else {
                        self.to_port.set_is_global(true);
                    }
                }
                None => node_port.set_topic(&self.to_port.namespace().segments(), &self.to_port.name()),
            }
        }
        // case 3: from external input to internal input; a connection never joins two boundary ports
        else {
            // The external port references its direct child; nested module ports chain down to the node ports.
            self.from_port.set_references(&[self.to_port.clone()])?;
            // A port attached after the external port is connected subscribes to the same publishers.
            let servers = self.from_port.servers_checked()?;
            if !servers.is_empty() {
                for to_port in self.to_port.get_chain_list() {
                    to_port.set_servers(&self.from_port.servers())?;
                }
                for server_port in self.from_port.servers() {
                    server_port.set_users(&self.to_port.get_chain_list())?;
                }
            }
        }
        Ok(())
    }
}

/// The record a link gives of itself; the serializer adds the ids and sides of its ports.
impl Dump for Link {
    fn dump(&self) -> Value {
        let mut data = Map::new();
        data.insert("unique_id", self.unique_id());
        Value::Map(data)
    }
}

/// Connection is a connection between two entities.
/// In other words, it is a configuration to create link(s).
#[derive(Clone, Debug, PartialEq)]
pub struct Connection {
    pub source: Option<SourceLocation>,
    pub r#type: ConnectionType,
    pub from_instance: String,
    pub from_port_name: String,
    pub from_is_external: bool,
    pub from_port_type: String,
    pub to_instance: String,
    pub to_port_name: String,
    pub to_is_external: bool,
    pub to_port_type: String,
    pub has_wildcard: bool,
}

/// Instance name (empty for a boundary port), port type and port name of one end of a connection.
type PortEnd = (String, String, String);

impl Connection {
    pub const PORT_TYPES: [&'static str; 4] = PORT_ROLES;
    pub const WILDCARDS: &'static str = "*^+";

    /// Read a connection of a design: a list of two port references, or a mapping with two values.
    ///
    /// A port reference is `<instance>.<port type>.<port name>`, or `<port type>.<port name>` for a boundary
    /// port. A fault of the connection is stated with `source`.
    pub fn new(connection_dict: &Value, source: Option<SourceLocation>) -> Result<Connection> {
        match Connection::parse(connection_dict, source.clone()) {
            Err(error) if error.kind == ErrorKind::Deployment => {
                let message = format!("{}{}", error.message, format_source(source.as_ref()));
                let mut stated = Error::deployment(message);
                stated.source = source;
                Err(stated)
            }
            other => other,
        }
    }

    fn parse(connection_dict: &Value, source: Option<SourceLocation>) -> Result<Connection> {
        let (port0_str, port1_str) = match connection_dict {
            // Handle dictionary format: extract values regardless of keys
            Value::Map(map) => {
                let mut values = map.values();
                match (values.next(), values.next(), values.next()) {
                    (Some(port0), Some(port1), None) => (port0, port1),
                    _ => {
                        return Err(Error::deployment(format!(
                            "Connection dictionary must have exactly 2 values: {}",
                            connection_dict.py_str()
                        )));
                    }
                }
            }
            // Handle list format: [port1, port2]
            Value::List(items) => match items.as_slice() {
                [port0, port1] => (port0, port1),
                _ => {
                    return Err(Error::deployment(format!(
                        "Connection must be an array of size 2 : {}",
                        connection_dict.py_str()
                    )));
                }
            },
            _ => {
                return Err(Error::deployment(format!(
                    "Connection must be either a list of size 2 or a dictionary with exactly 2 values: {}",
                    connection_dict.py_str()
                )));
            }
        };

        // Parse both ports
        let (port0_instance, port0_type, port0_name) = Connection::parse_port_name(port0_str)?;
        let (port1_instance, port1_type, port1_name) = Connection::parse_port_name(port1_str)?;

        // Determine connection type and direction
        let r#type = Connection::determine_connection_type(
            &port0_instance,
            &port0_type,
            &port1_instance,
            &port1_type,
            connection_dict,
        )?;
        let port0_is_from =
            Connection::determine_direction(r#type, &port0_instance, &port0_type, &port1_type, connection_dict)?;

        // Assign from/to based on determined direction
        let port0 = (port0_instance, port0_type, port0_name);
        let port1 = (port1_instance, port1_type, port1_name);
        let (from_port, to_port) = if port0_is_from { (port0, port1) } else { (port1, port0) };
        let (from_instance, from_port_type, from_port_name) = from_port;
        let (to_instance, to_port_type, to_port_name) = to_port;

        let has_wildcard = [&from_instance, &from_port_name, &to_instance, &to_port_name]
            .iter()
            .any(|text| text.contains(|c| Connection::WILDCARDS.contains(c)));
        Ok(Connection {
            source,
            r#type,
            from_is_external: from_instance.is_empty(),
            from_instance,
            from_port_name,
            from_port_type,
            to_is_external: to_instance.is_empty(),
            to_instance,
            to_port_name,
            to_port_type,
            has_wildcard,
        })
    }

    /// (instance_name, port_type, port_name)
    fn parse_port_name(port_name: &Value) -> Result<PortEnd> {
        let Value::Str(port_name) = port_name else {
            return Err(PyError::attribute(port_name, "split").into());
        };
        let parts: Vec<&str> = port_name.split('.').collect();
        let (instance, port_type, name) = match parts.as_slice() {
            [port_type, name] => ("", *port_type, *name),
            [instance, port_type, name] => (*instance, *port_type, *name),
            _ => return Err(Error::deployment(format!("Invalid port name: {port_name}"))),
        };
        if !Connection::PORT_TYPES.contains(&port_type) {
            return Err(Error::deployment(format!(
                "[E_CONN_PORT_KIND] Invalid port kind '{port_type}' in '{port_name}' (expected one of {})",
                Connection::PORT_TYPES.join(", ")
            )));
        }
        Ok((instance.to_string(), port_type.to_string(), name.to_string()))
    }

    /// Check if port type is an output type (publisher or server).
    fn is_output_port_type(port_type: &str) -> bool {
        SOURCE_ROLES.contains(&port_type)
    }

    /// Determine the connection type based on instance presence and port types.
    fn determine_connection_type(
        port0_instance: &str,
        port0_type: &str,
        port1_instance: &str,
        port1_type: &str,
        connection_dict: &Value,
    ) -> Result<ConnectionType> {
        let has_port0_instance = !port0_instance.is_empty();
        let has_port1_instance = !port1_instance.is_empty();

        // Both ports have instances: internal-to-internal connection
        if has_port0_instance && has_port1_instance {
            return Ok(ConnectionType::InternalToInternal);
        }

        // Only one port has an instance: external connection; the port with the instance is internal, and
        // whether it is an output (publisher/server) or an input tells the direction
        let internal_type = if has_port0_instance {
            port0_type
        } else if has_port1_instance {
            port1_type
        } else {
            // Neither port has an instance: invalid
            return Err(Error::deployment(format!(
                "[E_CONN_SCOPE] A connection cannot join two boundary ports: {}",
                connection_dict.py_str()
            )));
        };
        if Connection::is_output_port_type(internal_type) {
            Ok(ConnectionType::InternalToExternal)
        } else {
            Ok(ConnectionType::ExternalToInternal)
        }
    }

    /// Determine if port0 is the 'from' port. Returns true if port0 is from, false if port1 is from.
    fn determine_direction(
        connection_type: ConnectionType,
        port0_instance: &str,
        port0_type: &str,
        port1_type: &str,
        connection_dict: &Value,
    ) -> Result<bool> {
        let has_port0_instance = !port0_instance.is_empty();

        // Internal-to-internal: direction determined by port type pairs
        if connection_type == ConnectionType::InternalToInternal {
            return match (port0_type, port1_type) {
                // Valid pairs: (publisher, subscriber) or (server, client) -> port0 is from
                ("publisher", "subscriber") | ("server", "client") => Ok(true),
                // Valid pairs: (subscriber, publisher) or (client, server) -> port1 is from
                ("subscriber", "publisher") | ("client", "server") => Ok(false),
                _ => Err(Error::deployment(format!(
                    "[E_CONN_KIND] A publisher connects to a subscriber and a server to a client: {}",
                    connection_dict.py_str()
                ))),
            };
        }

        // External connections: port types must match
        if port0_type != port1_type {
            return Err(Error::deployment(format!(
                "[E_CONN_KIND] A boundary port connects to a child port of its own kind: {}",
                connection_dict.py_str()
            )));
        }

        // INTERNAL_TO_EXTERNAL: the child port is the 'from' port; EXTERNAL_TO_INTERNAL: the boundary port is.
        Ok(has_port0_instance == (connection_type == ConnectionType::InternalToExternal))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use awsd_base::{vlist, vmap};

    use super::*;

    #[test]
    fn a_connection_reads_its_ends_and_its_direction() -> Result<()> {
        let connection = Connection::new(
            &vlist!["filter.subscriber.pointcloud", "lidar.publisher.pointcloud"],
            None,
        )?;
        assert_eq!(connection.r#type, ConnectionType::InternalToInternal);
        assert_eq!(
            (connection.from_instance.as_str(), connection.from_port_name.as_str()),
            ("lidar", "pointcloud")
        );
        assert_eq!(
            (connection.to_instance.as_str(), connection.to_port_type.as_str()),
            ("filter", "subscriber")
        );
        assert!(!connection.has_wildcard && !connection.from_is_external);

        let outward = Connection::new(
            &vmap! {"from" => "merger.publisher.*", "to" => "publisher.objects"},
            None,
        )?;
        assert_eq!(outward.r#type, ConnectionType::InternalToExternal);
        assert!(outward.to_is_external && outward.has_wildcard);

        let inward = Connection::new(&vlist!["filter.client.set_mode", "client.set_mode"], None)?;
        assert_eq!(inward.r#type, ConnectionType::ExternalToInternal);
        assert!(inward.from_is_external && inward.to_instance == "filter");
        Ok(())
    }

    #[test]
    fn a_fault_of_a_connection_is_stated_with_its_source() {
        let source = SourceLocation {
            file_path: Some(PathBuf::from("/designs/A.module.yaml")),
            line: Some(7),
            column: Some(5),
            yaml_path: None,
        };
        let Err(error) = Connection::new(&vlist!["publisher.a", "subscriber.a"], Some(source.clone())) else {
            panic!("two boundary ports are expected to fail");
        };
        assert_eq!(error.kind, ErrorKind::Deployment);
        assert_eq!(
            error.message,
            "[E_CONN_SCOPE] A connection cannot join two boundary ports: ['publisher.a', 'subscriber.a'] \
             (source= /designs/A.module.yaml:7:5 )"
        );
        assert_eq!(error.source, Some(source));

        let Err(error) = Connection::new(&vlist!["a.topic.x", "b.subscriber.x"], None) else {
            panic!("an unknown port kind is expected to fail");
        };
        assert_eq!(
            error.message,
            "[E_CONN_PORT_KIND] Invalid port kind 'topic' in 'a.topic.x' (expected one of publisher, subscriber, \
             server, client)"
        );
    }
}
