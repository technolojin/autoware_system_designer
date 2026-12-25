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

//! Value of a `${debug [output ...]}` substitution: whether the named debug outputs of a node are read.
//!
//! The outputs are all debug outputs of the node when none is named. The value is false at debug level "off".
//! At "full" it is true when a node reads one of the outputs, a design-only node included; at "local" only a
//! reader of the node's own communication domain counts. In a subsystem build, a boundary output the subsystem
//! file marks `debug_read` stands for the readers outside the subsystem.

use std::collections::HashMap;
use std::rc::Rc;

use awsd_base::{format_source, pyfmt, Error, Result, SourceLocation};
use awsd_model::model::ports::Port;

use crate::builder::instances::instances::Instance;

pub fn debug_switch<S: AsRef<str>>(
    node: &Instance,
    names: &[S],
    source: Option<&SourceLocation>,
    level: Option<&str>,
) -> Result<bool> {
    let outputs = node.link_manager().out_ports();
    let ports: Vec<Port> = if !names.is_empty() {
        let unknown: Vec<&str> = names
            .iter()
            .map(AsRef::as_ref)
            .filter(|name| !outputs.get(*name).is_some_and(Port::is_debug))
            .collect();
        if !unknown.is_empty() {
            let named: Vec<&str> = names.iter().map(AsRef::as_ref).collect();
            return Err(Error::validation(format!(
                "[E_DEBUG_SUBSTITUTION] '${{debug {}}}' of node '{}' names {}, which are no debug outputs of the \
                 node{}",
                named.join(" "),
                node.path(),
                pyfmt::str_list_repr(&unknown),
                format_source(source)
            )));
        }
        names
            .iter()
            .filter_map(|name| outputs.get(name.as_ref()).cloned())
            .collect()
    } else {
        let ports: Vec<Port> = outputs.values().filter(|port| port.is_debug()).cloned().collect();
        if ports.is_empty() {
            return Err(Error::validation(format!(
                "[E_DEBUG_SUBSTITUTION] '${{debug}}' of node '{}' switches no debug output; the node has none{}",
                node.path(),
                format_source(source)
            )));
        }
        ports
    };
    let level = match level.filter(|level| !level.is_empty()) {
        Some(level) => level.to_string(),
        None => node.debug_level(),
    };
    if level == "off" {
        return Ok(false);
    }
    let owners = in_port_owners(node);
    let outside = boundary_reads(node)?;
    let domain = node.communication_domain();
    for port in &ports {
        if let Some(read) = outside.get(&port.id()) {
            if level == "full" || read == "local" {
                return Ok(true);
            }
        }
        for user in port.users() {
            let Some(reader) = owners.get(&user.id()) else {
                continue;
            };
            if level == "full" || reader.communication_domain() == domain {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Lowest debug level at which a node outside `scope` reads the output `port` of `node`.
///
/// A debug node its debug level turns off reads nothing; a design-only node reads.
///
/// "local" for a reader in the communication domain of `node`, "full" for readers in other domains only, None
/// when none reads it.
pub fn debug_read(node: &Instance, port: &Port, scope: &Instance) -> Option<&'static str> {
    let owners = in_port_owners(node);
    let prefix = format!("{}/", scope.path().trim_end_matches('/'));
    let readers: Vec<&Instance> = port
        .users()
        .iter()
        .filter_map(|user| owners.get(&user.id()))
        .filter(|reader| !reader.debug_off() && !format!("{}/", reader.path()).starts_with(&prefix))
        .collect();
    if readers.is_empty() {
        return None;
    }
    let domain = node.communication_domain();
    if readers.iter().any(|reader| reader.communication_domain() == domain) {
        Some("local")
    } else {
        Some("full")
    }
}

/// `debug_read` of each boundary output of a subsystem build, by the node port it stands for.
fn boundary_reads(node: &Instance) -> Result<HashMap<usize, String>> {
    let root = node.root();
    let mut result = HashMap::new();
    let Some(configuration) = root.configuration() else {
        return Ok(result);
    };
    let Some(reads) = configuration
        .as_system()
        .map(|system| &system.debug_reads)
        .filter(|reads| reads.truthy())
    else {
        return Ok(result);
    };
    for (name, port) in root.link_manager().out_ports() {
        let Some(read) = reads.get(&name) else {
            continue;
        };
        let node_port = port
            .get_reference_list()
            .into_iter()
            .next()
            .ok_or_else(|| Error::unexpected_class("IndexError", "list index out of range"))?;
        result.insert(node_port.id(), read.py_str());
    }
    Ok(result)
}

/// Node owning each input port of the tree, kept on the root.
fn in_port_owners(node: &Instance) -> Rc<HashMap<usize, Instance>> {
    let root = node.root();
    if let Some(owners) = root.with(|inner| inner.debug_in_port_owners.clone()) {
        return owners;
    }
    let mut owners = HashMap::new();
    for instance in root.iter_tree() {
        if !instance.is_node() {
            continue;
        }
        for port in instance.link_manager().get_all_in_ports() {
            owners.insert(port.id(), instance.clone());
        }
    }
    let owners = Rc::new(owners);
    root.with_mut(|inner| inner.debug_in_port_owners = Some(Rc::clone(&owners)));
    owners
}
