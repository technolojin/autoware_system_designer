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

//! Ports of instances: what a node publishes, subscribes, serves and calls, and the interface ports of the
//! modules around it.

use std::cell::RefCell;
use std::collections::HashSet;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use awsd_base::{pyfmt, Error, Logger, Map, Result, Value};

use crate::model::domain::{default_remap_target, PORT_ROLES, SOURCE_ROLES, TARGET_ROLES, TOPIC_ROLES};
use crate::model::events::{Event, PortEvent};
use crate::model::fields::PyError;
use crate::model::namespace::Namespace;
use crate::model::serde::Dump;

static LOGGER: Logger = Logger::new("autoware_system_designer.model.ports");

pub fn generate_port_path<S: AsRef<str>>(namespace: &[S], name: &str) -> String {
    let mut path = String::new();
    for segment in namespace {
        path.push('/');
        path.push_str(segment.as_ref());
    }
    path.push('/');
    path.push_str(name);
    path
}

/// What a port is: a port of the target side, of the source side, or of no side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PortKind {
    /// A port of no side.
    Port,
    /// A subscriber or a client: the target side of a connection.
    InPort,
    /// A publisher or a server: the source side of a connection.
    OutPort,
}

impl PortKind {
    /// Roles a port of the kind takes; the first is the role of a port created without one.
    pub fn roles(self) -> &'static [&'static str] {
        match self {
            PortKind::Port => &PORT_ROLES,
            PortKind::InPort => &TARGET_ROLES,
            PortKind::OutPort => &SOURCE_ROLES,
        }
    }

    /// Name of the class of the kind.
    pub fn class_name(self) -> &'static str {
        match self {
            PortKind::Port => "Port",
            PortKind::InPort => "InPort",
            PortKind::OutPort => "OutPort",
        }
    }
}

#[derive(Debug)]
struct PortInner {
    kind: PortKind,
    name: String,
    msg_type: Option<String>,
    namespace: Namespace,
    reference: Vec<Port>,
    reference_ids: HashSet<usize>,
    own_topic: Vec<String>,
    event: Option<Event>,
    is_global: bool,
    is_remapped: bool,
    remap_target: Option<String>,
    role: String,
    debug: Option<bool>,
    idle: bool,
    observed: bool,
    qos: Value,
    /// Ports this port is subscribed to; of an in-port.
    servers: Vec<Port>,
    server_ids: HashSet<usize>,
    /// Name of the topic in the communication domain of this port when a domain bridge renames it; of an
    /// in-port.
    bridged_topic: Vec<String>,
    /// Ports subscribed to this port; of an out-port.
    users: Vec<Port>,
    user_ids: HashSet<usize>,
}

/// A port of an instance: a shared object, as the ports connected to it and the interface ports standing for
/// it hold it.
///
/// Cloning the handle shares the port; two handles are equal when they are one object, and `id` is a key for
/// a table of ports. Connected ports refer to each other in both directions (`servers` and `users`), so the
/// ports of a graph live as long as the process.
///
/// One type stands for every kind of port: `kind` tells which one a port is (`is_in_port`, `is_out_port`),
/// and `InPort::new` and `OutPort::new` make the ports of a side.
#[derive(Clone)]
pub struct Port(Rc<RefCell<PortInner>>);

impl PartialEq for Port {
    fn eq(&self, other: &Port) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Port {}

impl Hash for Port {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id().hash(state);
    }
}

impl fmt::Debug for Port {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}({})", self.kind().class_name(), self.port_path())
    }
}

/// Makes the ports of the target side: subscribers and clients.
pub struct InPort;

impl InPort {
    /// Roles a port of the class takes; the first is the role of a port created without one.
    pub const ROLES: [&'static str; 2] = TARGET_ROLES;

    /// See `Port::new`.
    // one type stands for the classes, so the constructor of a class makes that type
    #[allow(clippy::new_ret_no_self)]
    pub fn new(
        name: &str,
        msg_type: Option<&str>,
        namespace: Namespace,
        remap_target: Option<&str>,
        role: Option<&str>,
    ) -> Result<Port> {
        Port::new(PortKind::InPort, name, msg_type, namespace, remap_target, role)
    }
}

/// Makes the ports of the source side: publishers and servers.
pub struct OutPort;

impl OutPort {
    /// Roles a port of the class takes; the first is the role of a port created without one.
    pub const ROLES: [&'static str; 2] = SOURCE_ROLES;

    /// See `Port::new`.
    // one type stands for the classes, so the constructor of a class makes that type
    #[allow(clippy::new_ret_no_self)]
    pub fn new(
        name: &str,
        msg_type: Option<&str>,
        namespace: Namespace,
        remap_target: Option<&str>,
        role: Option<&str>,
    ) -> Result<Port> {
        Port::new(PortKind::OutPort, name, msg_type, namespace, remap_target, role)
    }
}

/// Append the candidates absent from the list, by object identity; returns the ports added.
fn append_new(ports: &mut Vec<Port>, seen: &mut HashSet<usize>, candidates: &[Port]) -> Vec<Port> {
    let mut added = Vec::new();
    for port in candidates {
        if seen.insert(port.id()) {
            ports.push(port.clone());
            added.push(port.clone());
        }
    }
    added
}

fn path_list(ports: &[Port]) -> String {
    let paths: Vec<String> = ports.iter().map(Port::port_path).collect();
    pyfmt::str_list_repr(&paths)
}

impl Port {
    /// Roles a port of the class takes; the first is the role of a port created without one.
    pub const ROLES: [&'static str; 4] = PORT_ROLES;

    /// A port named `name` of the instance on the path `namespace`, carrying `msg_type`.
    ///
    /// The namespace is held, not copied: the port and its event share it with the instance. Without a
    /// `remap_target` the port is remapped from the default name of its side, and without a `role` it takes
    /// the first role of its kind. A topic port of a side carries the event of its side.
    pub fn new(
        kind: PortKind,
        name: &str,
        msg_type: Option<&str>,
        namespace: Namespace,
        remap_target: Option<&str>,
        role: Option<&str>,
    ) -> Result<Port> {
        let roles = kind.roles();
        let role = role.filter(|role| !role.is_empty()).unwrap_or(roles[0]);
        if !roles.contains(&role) {
            return Err(Error::validation(format!(
                "Port '{name}' of role '{role}' is no {}: {}",
                kind.class_name(),
                pyfmt::str_tuple_repr(roles)
            )));
        }
        let remap_target = match remap_target.filter(|target| !target.is_empty()) {
            Some(target) => target.to_string(),
            None => default_remap_target(role, name)?,
        };
        let is_topic = TOPIC_ROLES.contains(&role);
        let mut event = None;
        let mut own_topic = Vec::new();
        match kind {
            PortKind::Port => {}
            PortKind::InPort => {
                if is_topic {
                    let port_event = PortEvent::new(format!("input_{name}"), namespace.clone(), "input", name);
                    port_event.set_type("on_input")?;
                    event = Some(port_event);
                }
            }
            PortKind::OutPort => {
                if is_topic {
                    let port_event = PortEvent::new(format!("output_{name}"), namespace.clone(), "output", name);
                    port_event.set_type("to_output")?;
                    event = Some(port_event);
                }
                // node-local default; a module output exposing the port renames it
                own_topic = namespace.joined(&[name]);
            }
        }
        Ok(Port(Rc::new(RefCell::new(PortInner {
            kind,
            name: name.to_string(),
            msg_type: msg_type.map(str::to_string),
            namespace,
            reference: Vec::new(),
            reference_ids: HashSet::new(),
            own_topic,
            event,
            is_global: false,
            is_remapped: false,
            remap_target: Some(remap_target),
            role: role.to_string(),
            debug: None,
            idle: false,
            observed: false,
            qos: Value::Null,
            servers: Vec::new(),
            server_ids: HashSet::new(),
            bridged_topic: Vec::new(),
            users: Vec::new(),
            user_ids: HashSet::new(),
        }))))
    }

    /// Identity of the object, for a table keyed by port.
    pub fn id(&self) -> usize {
        Rc::as_ptr(&self.0) as *const () as usize
    }

    pub fn kind(&self) -> PortKind {
        self.0.borrow().kind
    }

    /// True for a port of the target side.
    pub fn is_in_port(&self) -> bool {
        self.kind() == PortKind::InPort
    }

    /// True for a port of the source side.
    pub fn is_out_port(&self) -> bool {
        self.kind() == PortKind::OutPort
    }

    pub fn name(&self) -> String {
        self.0.borrow().name.clone()
    }

    /// Message type of the port; None when its design gives none.
    pub fn msg_type(&self) -> Option<String> {
        self.0.borrow().msg_type.clone()
    }

    /// Path segments of the owning instance; the port path carries them. The shared object, not a copy.
    pub fn namespace(&self) -> Namespace {
        self.0.borrow().namespace.clone()
    }

    /// Reference list: ports that this port points to (for hierarchical port connections).
    /// An out-port (publisher) can have at most 1 reference (one topic published by one node).
    /// An in-port (subscriber) can have multiple references (one topic subscribed by multiple nodes).
    pub fn reference(&self) -> Vec<Port> {
        self.0.borrow().reference.clone()
    }

    /// Topic owned by a node port; interface ports of modules hold none and resolve theirs from the
    /// publishing node port.
    pub fn own_topic(&self) -> Vec<String> {
        self.0.borrow().own_topic.clone()
    }

    pub fn set_own_topic(&self, own_topic: Vec<String>) {
        self.0.borrow_mut().own_topic = own_topic;
    }

    /// Event of a topic port of a side; a service port and a port of no side carry none.
    pub fn event(&self) -> Option<Event> {
        self.0.borrow().event.clone()
    }

    pub fn set_event(&self, event: Option<Event>) {
        self.0.borrow_mut().event = event;
    }

    pub fn is_global(&self) -> bool {
        self.0.borrow().is_global
    }

    pub fn set_is_global(&self, is_global: bool) {
        self.0.borrow_mut().is_global = is_global;
    }

    /// True when topic is set by a system remap entry.
    pub fn is_remapped(&self) -> bool {
        self.0.borrow().is_remapped
    }

    pub fn set_is_remapped(&self, is_remapped: bool) {
        self.0.borrow_mut().is_remapped = is_remapped;
    }

    pub fn remap_target(&self) -> Option<String> {
        self.0.borrow().remap_target.clone()
    }

    pub fn set_remap_target(&self, remap_target: Option<String>) {
        self.0.borrow_mut().remap_target = remap_target;
    }

    /// One of `PORT_ROLES`; the kind of the port holds the roles of its side.
    pub fn role(&self) -> String {
        self.0.borrow().role.clone()
    }

    /// Debug flag of a node port; None on an interface port, which takes it from its node ports.
    pub fn debug(&self) -> Option<bool> {
        self.0.borrow().debug
    }

    pub fn set_debug(&self, debug: Option<bool>) {
        self.0.borrow_mut().debug = debug;
    }

    /// Node port of a debug node its debug level turns off; no connection links it.
    pub fn idle(&self) -> bool {
        self.0.borrow().idle
    }

    pub fn set_idle(&self, idle: bool) {
        self.0.borrow_mut().idle = idle;
    }

    /// Input of an observer node subscribing a topic its selection matches; no connection links it.
    pub fn observed(&self) -> bool {
        self.0.borrow().observed
    }

    pub fn set_observed(&self, observed: bool) {
        self.0.borrow_mut().observed = observed;
    }

    /// QoS a node port declares, as its design writes it; a null without one.
    pub fn qos(&self) -> Value {
        self.0.borrow().qos.clone()
    }

    pub fn set_qos(&self, qos: Value) {
        self.0.borrow_mut().qos = qos;
    }

    /// The failure of reading an attribute only the ports of another kind have.
    fn lacks(&self, attribute: &str) -> Box<Error> {
        PyError::new(
            "AttributeError",
            format!("'{}' object has no attribute '{attribute}'", self.kind().class_name()),
        )
        .into()
    }

    /// Servers list: ports that this port is subscribed to (for hierarchical port connections).
    /// An in-port (subscriber) can have multiple servers (one topic subscribed by multiple nodes).
    ///
    /// Empty for a port that is no in-port; `servers_checked` fails for one.
    pub fn servers(&self) -> Vec<Port> {
        self.0.borrow().servers.clone()
    }

    /// The servers of an in-port; the failure of the attribute lookup for any other port.
    pub fn servers_checked(&self) -> Result<Vec<Port>> {
        if !self.is_in_port() {
            return Err(self.lacks("servers"));
        }
        Ok(self.servers())
    }

    /// Users list: ports subscribed to this port (for hierarchical port connections).
    /// An out-port (publisher) can have multiple users (one topic subscribed by multiple nodes).
    ///
    /// Empty for a port that is no out-port.
    pub fn users(&self) -> Vec<Port> {
        self.0.borrow().users.clone()
    }

    /// Name of the topic in this port's communication domain when a domain bridge renames it; empty for a
    /// port that is no in-port or is fed by no bridge.
    pub fn bridged_topic(&self) -> Vec<String> {
        self.0.borrow().bridged_topic.clone()
    }

    pub fn set_bridged_topic(&self, bridged_topic: Vec<String>) {
        self.0.borrow_mut().bridged_topic = bridged_topic;
    }

    pub fn unique_id(&self) -> String {
        let inner = self.0.borrow();
        match inner.kind {
            PortKind::Port => inner.namespace.unique_id(&["port", &inner.name]),
            PortKind::InPort => inner.namespace.unique_id(&["port", "input", &inner.name]),
            PortKind::OutPort => inner.namespace.unique_id(&["port", "output", &inner.name]),
        }
    }

    /// A publisher or a subscriber; a server or a client is a service port and carries no event.
    pub fn is_topic(&self) -> bool {
        TOPIC_ROLES.contains(&self.0.borrow().role.as_str())
    }

    /// A debug node port, or an interface port standing for debug node ports only.
    pub fn is_debug(&self) -> bool {
        if let Some(debug) = self.debug() {
            return debug;
        }
        let node_ports: Vec<Port> = self
            .get_reference_list()
            .into_iter()
            .filter(|port| port.debug().is_some())
            .collect();
        !node_ports.is_empty() && node_ports.iter().all(Port::is_debug)
    }

    /// An idle node port, or an interface port standing for idle node ports only.
    pub fn is_idle(&self) -> bool {
        self.get_reference_list().iter().all(Port::idle)
    }

    pub fn port_path(&self) -> String {
        let inner = self.0.borrow();
        let name = match inner.kind {
            PortKind::Port => inner.name.clone(),
            PortKind::InPort => format!("input/{}", inner.name),
            PortKind::OutPort => format!("output/{}", inner.name),
        };
        inner.namespace.with(|segments, _| generate_port_path(segments, &name))
    }

    /// Add the ports this port stands for. An out-port stands for one port: one topic is published by one
    /// node (pub/sub system constraint).
    pub fn set_references(&self, port_list: &[Port]) -> Result<()> {
        let added = {
            let mut inner = self.0.borrow_mut();
            let inner = &mut *inner;
            let added = append_new(&mut inner.reference, &mut inner.reference_ids, port_list);
            // an interface port holds no topic of its own
            inner.own_topic = Vec::new();
            added
        };
        if !added.is_empty() && LOGGER.debug_enabled() {
            LOGGER.debug(format!(
                "Port '{}' added references: {}",
                self.port_path(),
                path_list(&added)
            ));
        }
        if self.is_out_port() {
            let reference = self.reference();
            if reference.len() > 1 {
                return Err(Error::validation(format!(
                    "OutPort '{}' cannot have more than one reference. \
                     This violates the pub/sub rule: one topic must be published by one node. \
                     References: {}",
                    self.port_path(),
                    path_list(&reference)
                )));
            }
        }
        Ok(())
    }

    /// This port and every port below it in the reference chain.
    pub fn get_chain_list(&self) -> Vec<Port> {
        let mut ports = vec![self.clone()];
        for port in self.reference() {
            ports.extend(port.get_chain_list());
        }
        ports
    }

    /// Node ports at the bottom of the reference chain; a node port stands for itself.
    pub fn get_reference_list(&self) -> Vec<Port> {
        let reference = self.reference();
        if reference.is_empty() {
            return vec![self.clone()];
        }
        let mut leaves = Vec::new();
        for port in reference {
            leaves.extend(port.get_reference_list());
        }
        leaves
    }

    /// True for a module interface port, which stands for the node ports it references.
    pub fn is_interface(&self) -> bool {
        !self.0.borrow().reference.is_empty()
    }

    /// Segments of the topic of the port.
    ///
    /// An in-port has the publisher's topic; a global node subscriber keeps its own, an unconnected interface
    /// port has none, and a port fed across a domain bridge holds the name the bridge gives the topic in its
    /// domain. An out-port has the topic of the publishing node port.
    pub fn topic(&self) -> Vec<String> {
        let next = {
            let inner = self.0.borrow();
            match inner.kind {
                PortKind::Port => None,
                PortKind::InPort => {
                    if !inner.bridged_topic.is_empty() {
                        return inner.bridged_topic.clone();
                    }
                    if inner.is_global && !inner.own_topic.is_empty() {
                        None
                    } else {
                        inner.servers.first().cloned()
                    }
                }
                PortKind::OutPort => inner.reference.first().cloned(),
            }
        };
        match next {
            Some(port) => port.topic(),
            None => self.own_topic(),
        }
    }

    /// Set the topic of the port. On an out-port the topic is set on the publishing node port; subscribers
    /// and interface ports resolve it from there.
    pub fn set_topic<S: AsRef<str>>(&self, topic_namespace: &[S], topic_name: &str) {
        if self.is_out_port() {
            if let Some(reference) = self.reference().first() {
                reference.set_topic(topic_namespace, topic_name);
                return;
            }
        }
        let mut own_topic: Vec<String> = topic_namespace
            .iter()
            .map(|segment| segment.as_ref().to_string())
            .collect();
        own_topic.push(topic_name.to_string());
        self.0.borrow_mut().own_topic = own_topic;
    }

    /// Topic of the port as a name: empty without one.
    pub fn get_topic(&self) -> String {
        let topic = self.topic();
        if topic.is_empty() {
            return String::new();
        }
        format!("/{}", topic.join("/"))
    }

    /// Add the ports an in-port is subscribed to; only an in-port has servers.
    pub fn set_servers(&self, port_list: &[Port]) -> Result<()> {
        if !self.is_in_port() {
            return Err(self.lacks("set_servers"));
        }
        let added = {
            let mut inner = self.0.borrow_mut();
            let inner = &mut *inner;
            append_new(&mut inner.servers, &mut inner.server_ids, port_list)
        };
        if !added.is_empty() && LOGGER.debug_enabled() {
            LOGGER.debug(format!(
                "InPort '{}' added servers: {}",
                self.port_path(),
                path_list(&added)
            ));
        }
        Ok(())
    }

    /// Add the ports subscribed to an out-port; only an out-port has users.
    pub fn set_users(&self, port_list: &[Port]) -> Result<()> {
        if !self.is_out_port() {
            return Err(self.lacks("set_users"));
        }
        let added = {
            let mut inner = self.0.borrow_mut();
            let inner = &mut *inner;
            append_new(&mut inner.users, &mut inner.user_ids, port_list)
        };
        if !added.is_empty() && LOGGER.debug_enabled() {
            LOGGER.debug(format!(
                "OutPort '{}' added users: {}",
                self.port_path(),
                path_list(&added)
            ));
        }
        Ok(())
    }
}

fn ids_of(ports: &[Port]) -> Value {
    Value::List(ports.iter().map(|port| Value::Str(port.unique_id())).collect())
}

impl Dump for Port {
    fn dump(&self) -> Value {
        let mut data = Map::new();
        {
            let inner = self.0.borrow();
            data.insert("name", inner.name.clone());
            data.insert("message_type", inner.msg_type.clone());
            if let Some(event) = &inner.event {
                data.insert("event", event.dump());
            }
            data.insert("is_global", inner.is_global);
            data.insert("is_remapped", inner.is_remapped);
            if let Some(remap_target) = &inner.remap_target {
                data.insert("remap_target", remap_target.clone());
            }
            data.insert("role", inner.role.clone());
            if inner.observed {
                data.insert("observed", true);
            }
            if !inner.qos.is_null() {
                data.insert("qos", inner.qos.clone());
            }
            match inner.kind {
                PortKind::Port => {}
                PortKind::InPort => {
                    data.insert("connected_ids", ids_of(&inner.servers));
                }
                PortKind::OutPort => {
                    data.insert("connected_ids", ids_of(&inner.users));
                }
            }
        }
        data.insert("topic", self.get_topic());
        data.insert("unique_id", self.unique_id());
        data.insert("port_path", self.port_path());
        Value::Map(data)
    }
}
