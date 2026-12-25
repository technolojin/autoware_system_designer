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

//! Ports, connections and links of an instance: the ports a node design declares, the links a module or a
//! system makes between its children, and the boundary ports those links create.

use std::collections::{HashMap, HashSet};

use awsd_base::pyfmt;
use awsd_base::{format_source, Error, Logger, Map, Result, SourceLocation, Value};
use awsd_model::model::config::Config;
use awsd_model::model::domain::SOURCE_ROLES;
use awsd_model::model::events::Event;
use awsd_model::model::export_schema::LauncherPortData;
use awsd_model::model::fields;
use awsd_model::model::links::{Connection, ConnectionType, Link};
use awsd_model::model::ports::{InPort, OutPort, Port};
use indexmap::IndexMap;
use regex::Regex;

use super::difflib::get_close_matches;
use crate::builder::instances::instances::Instance;

static LOGGER: Logger = Logger::new("autoware_system_designer.builder.graph.link_manager");

/// Characters a connection endpoint matches any character sequence with.
pub const WILDCARDS: &str = Connection::WILDCARDS;

/// Runtime metadata for a port during connection resolution.
#[derive(Clone, Debug)]
pub struct PortInfo {
    pub port_name: String,
    /// The child owning the port; None for a boundary port.
    pub instance: Option<Instance>,
    /// The port; None for a boundary port no connection used yet.
    pub port: Option<Port>,
    pub role: String,
}

impl PortInfo {
    pub fn new(port_name: &str, instance: Option<Instance>, port: Option<Port>, role: &str) -> PortInfo {
        PortInfo {
            port_name: port_name.to_string(),
            instance,
            port,
            role: role.to_string(),
        }
    }
}

pub fn has_wildcard(text: &str) -> bool {
    text.chars().any(|c| WILDCARDS.contains(c))
}

/// Regex of a pattern, matching a whole name, and the wildcard character of each capture group, in order.
fn compile_pattern(pattern: &str) -> (Regex, Vec<char>) {
    let mut parts = String::from(r"\A(?:");
    let mut kinds = Vec::new();
    let mut literal = String::new();
    for c in pattern.chars() {
        if WILDCARDS.contains(c) {
            parts.push_str(&regex::escape(&literal));
            parts.push_str("(.*?)");
            kinds.push(c);
            literal.clear();
        } else {
            literal.push(c);
        }
    }
    parts.push_str(&regex::escape(&literal));
    parts.push_str(r")\z");
    // An escaped literal with lazy groups is always a pattern; the size limit is the only way to fail.
    let regex = Regex::new(&parts).unwrap_or_else(|_| Regex::new(r"\A\z[^\s\S]").expect("pattern"));
    (regex, kinds)
}

/// Return (source_key, target_key) pairs honoring wildcard usage.
///
/// Rules:
/// - One side has a wildcard => every match of that side pairs with the other side's port, except a match
///   naming the same instance port as the other side.
/// - Both sides have wildcards => source captures are substituted into the target pattern.
///
/// The wildcards `*`, `^` and `+` all match any character sequence; distinct characters let a target pattern
/// place each capture of the source pattern.
pub fn match_and_pair_wildcard_ports<S: AsRef<str>, T: AsRef<str>>(
    source_pattern: &str,
    target_pattern: &str,
    source_ports: &[S],
    target_ports: &[T],
) -> Vec<(String, String)> {
    let (source_regex, _) = compile_pattern(source_pattern);
    let (target_regex, _) = compile_pattern(target_pattern);
    let mut src_matches: Vec<&str> = source_ports
        .iter()
        .map(AsRef::as_ref)
        .filter(|key| source_regex.is_match(key))
        .collect();
    let mut tgt_matches: Vec<&str> = target_ports
        .iter()
        .map(AsRef::as_ref)
        .filter(|key| target_regex.is_match(key))
        .collect();
    if src_matches.is_empty() || tgt_matches.is_empty() {
        return Vec::new();
    }

    let src_wc = has_wildcard(source_pattern);
    let tgt_wc = has_wildcard(target_pattern);

    let mut pairs = Vec::new();
    if src_wc && !tgt_wc {
        src_matches.sort_unstable();
        for s in &src_matches {
            for t in &tgt_matches {
                if s != t {
                    pairs.push((s.to_string(), t.to_string()));
                }
            }
        }
        return pairs;
    }
    if tgt_wc && !src_wc {
        tgt_matches.sort_unstable();
        for s in &src_matches {
            for t in &tgt_matches {
                if s != t {
                    pairs.push((s.to_string(), t.to_string()));
                }
            }
        }
        return pairs;
    }

    let targets: HashSet<&str> = tgt_matches.iter().copied().collect();
    for s in src_matches {
        let t = apply_wildcard_substitution(source_pattern, target_pattern, s);
        if targets.contains(t.as_str()) {
            pairs.push((s.to_string(), t));
        }
    }
    pairs
}

/// Substitute wildcard captures from a matched source key into target pattern.
///
/// Each capture of the source pattern fills the next wildcard of the same character in the target pattern; a
/// target wildcard without a capture stays as written.
///
/// Example:
///   source: `input.*_^` matched against `input.pcl_upper_right`
///   target: `^.input.*`
///   result: `upper_right.input.pcl`
fn apply_wildcard_substitution(source_pattern: &str, target_pattern: &str, matched_name: &str) -> String {
    let (source_regex, kinds) = compile_pattern(source_pattern);
    let Some(captures) = source_regex.captures(matched_name) else {
        return matched_name.to_string();
    };

    let mut by_kind: HashMap<char, Vec<&str>> = HashMap::new();
    for (index, kind) in kinds.iter().enumerate() {
        let value = captures.get(index + 1).map_or("", |group| group.as_str());
        by_kind.entry(*kind).or_default().push(value);
    }

    let mut used: HashMap<char, usize> = HashMap::new();
    let mut result = String::new();
    for c in target_pattern.chars() {
        let captured = by_kind
            .get(&c)
            .and_then(|values| values.get(used.get(&c).copied().unwrap_or(0)));
        match captured {
            Some(value) if WILDCARDS.contains(c) => {
                result.push_str(value);
                *used.entry(c).or_insert(0) += 1;
            }
            _ => result.push(c),
        }
    }
    result
}

/// Segments of an absolute ROS topic; None when the topic is relative or has an empty segment.
fn topic_segments(topic: &str) -> Option<Vec<String>> {
    let rest = topic.strip_prefix('/')?;
    let segments: Vec<String> = rest.split('/').map(str::to_string).collect();
    if segments.iter().all(|segment| !segment.is_empty()) {
        Some(segments)
    } else {
        None
    }
}

/// The failure of reading a part of a topic no absolute topic was given for.
fn not_subscriptable() -> Box<Error> {
    Error::unexpected_class("TypeError", "'NoneType' object is not subscriptable")
}

/// Location of a pointer in the design file of a configuration.
pub(crate) fn source_from_config(config: &Config, yaml_path: Option<&str>) -> SourceLocation {
    SourceLocation::of(config.source_map.as_ref(), Some(&config.file_path), yaml_path)
}

/// Location of a pointer in the design file of the configuration of an instance; of the pointer alone for an
/// instance without one.
pub(crate) fn source_from_instance(configuration: Option<&Config>, yaml_path: Option<&str>) -> SourceLocation {
    match configuration {
        Some(config) => source_from_config(config, yaml_path),
        None => SourceLocation::of(None, None, yaml_path),
    }
}

/// Ports, links and exports of one instance.
#[derive(Default)]
pub struct LinkManagerState {
    pub(crate) in_ports: IndexMap<String, Port>,
    pub(crate) out_ports: IndexMap<String, Port>,
    pub(crate) links: Vec<Link>,
    /// Boundary output each publishing node port is exported through, by node port identity.
    pub(crate) exports: HashMap<usize, Port>,
}

/// Manages port, connection, and link operations for an instance.
#[derive(Clone, Copy)]
pub struct LinkManager<'a> {
    instance: &'a Instance,
}

fn end(instance: &str, kind: &str, name: &str) -> String {
    if instance.is_empty() {
        format!("{kind}.{name}")
    } else {
        format!("{instance}.{kind}.{name}")
    }
}

/// `key.split(".", 1)`: the text before the first dot and the text after it.
fn split_key(key: &str) -> (&str, Option<&str>) {
    match key.split_once('.') {
        Some((instance, port)) => (instance, Some(port)),
        None => (key, None),
    }
}

impl<'a> LinkManager<'a> {
    pub(crate) fn new(instance: &'a Instance) -> LinkManager<'a> {
        LinkManager { instance }
    }

    /// The input ports by name, in the order they were added.
    pub fn in_ports(&self) -> IndexMap<String, Port> {
        self.instance.with(|inner| inner.link_manager.in_ports.clone())
    }

    /// The output ports by name, in the order they were added.
    pub fn out_ports(&self) -> IndexMap<String, Port> {
        self.instance.with(|inner| inner.link_manager.out_ports.clone())
    }

    pub fn in_port(&self, name: &str) -> Option<Port> {
        self.instance
            .with(|inner| inner.link_manager.in_ports.get(name).cloned())
    }

    pub fn out_port(&self, name: &str) -> Option<Port> {
        self.instance
            .with(|inner| inner.link_manager.out_ports.get(name).cloned())
    }

    /// Add an input port under `name`; a port already of that name is replaced in its place.
    pub fn insert_in_port(&self, name: &str, port: Port) {
        self.instance
            .with_mut(|inner| inner.link_manager.in_ports.insert(name.to_string(), port));
    }

    /// Add an output port under `name`; a port already of that name is replaced in its place.
    pub fn insert_out_port(&self, name: &str, port: Port) {
        self.instance
            .with_mut(|inner| inner.link_manager.out_ports.insert(name.to_string(), port));
    }

    pub fn get_in_port(&self, name: &str) -> Result<Port> {
        match self.in_port(name) {
            Some(port) => Ok(port),
            None => Err(Error::validation(self.format_missing_port_error(name, "input"))),
        }
    }

    pub fn get_out_port(&self, name: &str) -> Result<Port> {
        match self.out_port(name) {
            Some(port) => Ok(port),
            None => Err(Error::validation(self.format_missing_port_error(name, "output"))),
        }
    }

    // ------------------------------------------------------------------
    // Error formatting helpers
    // ------------------------------------------------------------------

    /// Short missing port error with suggestions.
    fn format_missing_port_error(&self, port_name: &str, direction: &str) -> String {
        let mut available: Vec<String> = if direction == "input" {
            self.in_ports().into_keys().collect()
        } else {
            self.out_ports().into_keys().collect()
        };
        available.sort_unstable();
        let suggestions = suggest(port_name, &available);
        let listed = if available.is_empty() {
            "(none)".to_string()
        } else {
            pyfmt::str_list_repr(&available)
        };
        format!(
            "[E_PORT_NOT_FOUND] {direction} '{port_name}' not found in '{}'. Available: {listed}; Suggest: \
             {suggestions}.",
            self.instance.name()
        )
    }

    fn describe(connection: &Connection) -> String {
        format!(
            "{} -> {}",
            end(
                &connection.from_instance,
                &connection.from_port_type,
                &connection.from_port_name
            ),
            end(
                &connection.to_instance,
                &connection.to_port_type,
                &connection.to_port_name
            )
        )
    }

    fn connection_error(connection: &Connection, message: &str) -> Box<Error> {
        let mut error = Error::validation(format!(
            "{message}; Connection: {}{}",
            Self::describe(connection),
            format_source(connection.source.as_ref())
        ));
        error.source = connection.source.clone();
        error
    }

    fn err_type_mismatch(port: &Port, attempted_type: Option<&str>) -> String {
        format!(
            "[E_TYPE_MISMATCH] External port '{}' type clash: existing={}, new={}",
            port.port_path(),
            port.msg_type().as_deref().unwrap_or("None"),
            attempted_type.unwrap_or("None")
        )
    }

    /// Missing endpoint of an explicit connection, with the ports the endpoint could name.
    fn err_missing_port(
        &self,
        connection: &Connection,
        is_source: bool,
        candidates: &IndexMap<String, PortInfo>,
    ) -> Result<String> {
        let kind = if is_source { "output" } else { "input" };
        let (instance_name, port_name) = if is_source {
            (&connection.from_instance, &connection.from_port_name)
        } else {
            (&connection.to_instance, &connection.to_port_name)
        };
        let mut available: Vec<String> = candidates
            .keys()
            .filter(|key| split_key(key).0 == instance_name)
            .map(|key| split_key(key).1.unwrap_or("").to_string())
            .collect();
        available.sort_unstable();
        let listed = if available.is_empty() {
            "(none)".to_string()
        } else {
            pyfmt::str_list_repr(&available)
        };
        if instance_name.is_empty() {
            return Ok(format!(
                "[E_EXT_{}_MISSING] External {kind} '{port_name}' not found. Available: {listed}; Suggest: {}",
                kind.to_uppercase(),
                suggest(port_name, &available)
            ));
        }
        let Some(child) = self.instance.child(instance_name) else {
            let keys = self.instance.child_keys();
            let mut children = Vec::new();
            for (position, key) in keys.iter().enumerate() {
                match key {
                    Some(key) => children.push(key.clone()),
                    // a child without a name is ordered with no other, and is no text to match
                    None if keys.len() == 1 => {
                        return Err(Error::unexpected_class(
                            "TypeError",
                            "object of type 'NoneType' has no len()",
                        ))
                    }
                    None => {
                        let (left, right) = if position == 0 {
                            ("str", "NoneType")
                        } else {
                            ("NoneType", "str")
                        };
                        return Err(Error::unexpected_class(
                            "TypeError",
                            format!("'<' not supported between instances of '{left}' and '{right}'"),
                        ));
                    }
                }
            }
            children.sort_unstable();
            return Ok(format!(
                "[E_INSTANCE_MISSING] Instance '{instance_name}' not found. Available: {}; Suggest: {}",
                pyfmt::str_list_repr(&children),
                suggest(instance_name, &children)
            ));
        };
        let configuration = child.configuration();
        let declared = match &configuration {
            Some(configuration) if kind == "input" => configuration.inputs(),
            Some(configuration) => configuration.outputs(),
            None => &[],
        };
        if child.is_entity_type("module") && declared.iter().any(|definition| &definition.name == port_name) {
            let source = source_from_instance(configuration.as_deref(), Some("/connections"));
            return Ok(format!(
                "[E_PORT_UNCONNECTED] {kind} port '{port_name}' is declared by '{instance_name}' but no connection \
                 inside the module reaches it{}",
                format_source(Some(&source))
            ));
        }
        Ok(format!(
            "[E_PORT_MISSING] {kind} port '{port_name}' not in '{instance_name}'. Available: {listed}; Suggest: {}",
            suggest(port_name, &available)
        ))
    }

    // ------------------------------------------------------------------
    // Connection resolution
    // ------------------------------------------------------------------

    /// Concrete port objects of a matched connection; a boundary port is created on first use.
    ///
    /// A boundary port is one object shared by every connection that names it.
    fn resolve_ports_for_connection(
        &self,
        connection: &Connection,
        from_info: &mut PortInfo,
        to_info: &mut PortInfo,
    ) -> Result<(Port, Port)> {
        let mut from_port = from_info.port.clone();
        let mut to_port = to_info.port.clone();
        let missing = |side: &str| -> Box<Error> {
            Error::unexpected_class("AttributeError", format!("'NoneType' object has no attribute '{side}'"))
        };

        match connection.r#type {
            ConnectionType::ExternalToInternal => {
                let target = to_port.clone().ok_or_else(|| missing("msg_type"))?;
                match &from_port {
                    None => {
                        from_port = Some(InPort::new(
                            &from_info.port_name,
                            target.msg_type().as_deref(),
                            self.instance.resolved_path(),
                            None,
                            Some(&connection.from_port_type),
                        )?);
                    }
                    Some(existing) => {
                        if existing.msg_type() != target.msg_type() {
                            return Err(Self::connection_error(
                                connection,
                                &Self::err_type_mismatch(existing, target.msg_type().as_deref()),
                            ));
                        }
                    }
                }
            }
            ConnectionType::InternalToExternal => {
                let origin = from_port.clone().ok_or_else(|| missing("msg_type"))?;
                match &to_port {
                    None => {
                        to_port = Some(OutPort::new(
                            &to_info.port_name,
                            origin.msg_type().as_deref(),
                            self.instance.resolved_path(),
                            None,
                            Some(&connection.to_port_type),
                        )?);
                    }
                    Some(existing) => {
                        if existing.msg_type() != origin.msg_type() {
                            return Err(Self::connection_error(
                                connection,
                                &Self::err_type_mismatch(existing, origin.msg_type().as_deref()),
                            ));
                        }
                    }
                }
            }
            _ => {}
        }

        from_info.port = from_port.clone();
        to_info.port = to_port.clone();
        match (from_port, to_port) {
            (Some(from_port), Some(to_port)) => Ok((from_port, to_port)),
            _ => Err(missing("msg_type")),
        }
    }

    /// Restrict match candidates to the connection's declared side: boundary vs child, and port kind.
    fn filter_candidates(ports: &IndexMap<String, PortInfo>, declared_kind: &str, external: bool) -> Vec<String> {
        ports
            .iter()
            .filter(|(_, info)| info.instance.is_none() == external && info.role == declared_kind)
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// Validate that a connection endpoint's declared kind matches the port's actual kind.
    fn check_port_kind(connection: &Connection, info: &PortInfo, declared_kind: &str, key: &str) -> Result<()> {
        if info.role != declared_kind {
            let mut error = Error::validation(format!(
                "[E_PORT_KIND] Connection declares '{declared_kind}' but port '{key}' is a {}{}",
                info.role,
                format_source(connection.source.as_ref())
            ));
            error.source = connection.source.clone();
            return Err(error);
        }
        Ok(())
    }

    /// Port pairs a connection selects, by their keys; an explicit endpoint or a wildcard matching nothing is
    /// an error.
    fn match_connection(
        &self,
        connection: &Connection,
        sources: &IndexMap<String, PortInfo>,
        targets: &IndexMap<String, PortInfo>,
    ) -> Result<Vec<(String, String)>> {
        let from_key = format!("{}.{}", connection.from_instance, connection.from_port_name);
        let to_key = format!("{}.{}", connection.to_instance, connection.to_port_name);

        if connection.has_wildcard {
            let pairs = match_and_pair_wildcard_ports(
                &from_key,
                &to_key,
                &Self::filter_candidates(sources, &connection.from_port_type, connection.from_is_external),
                &Self::filter_candidates(targets, &connection.to_port_type, connection.to_is_external),
            );
            if pairs.is_empty() {
                return Err(Self::connection_error(
                    connection,
                    "[E_WILDCARD_EMPTY] No ports matched wildcard patterns",
                ));
            }
            return Ok(pairs);
        }

        let Some(from_info) = sources.get(&from_key) else {
            return Err(Self::connection_error(
                connection,
                &self.err_missing_port(connection, true, sources)?,
            ));
        };
        let Some(to_info) = targets.get(&to_key) else {
            return Err(Self::connection_error(
                connection,
                &self.err_missing_port(connection, false, targets)?,
            ));
        };
        Self::check_port_kind(connection, from_info, &connection.from_port_type, &from_key)?;
        Self::check_port_kind(connection, to_info, &connection.to_port_type, &to_key)?;
        Ok(vec![(from_key, to_key)])
    }

    /// Create the links of one connection; a wildcard whose every match is a global subscriber is an error.
    fn link_connection(
        &self,
        connection: &Connection,
        sources: &mut IndexMap<String, PortInfo>,
        targets: &mut IndexMap<String, PortInfo>,
    ) -> Result<()> {
        let pairs = self.match_connection(connection, sources, targets)?;
        let mut skipped = 0;
        for (from_key, to_key) in &pairs {
            let (Some(from_info), Some(to_info)) = (sources.get_mut(from_key), targets.get_mut(to_key)) else {
                continue;
            };
            let (from_port, to_port) = self.resolve_ports_for_connection(connection, from_info, to_info)?;

            // A global subscriber keeps its topic; a connection cannot feed it.
            if to_port.is_in_port() && to_port.is_global() {
                let message = format!(
                    "Skipping connection targeting global input port '{}'; Connection: {}{}",
                    to_port.port_path(),
                    Self::describe(connection),
                    format_source(connection.source.as_ref())
                );
                if connection.has_wildcard {
                    LOGGER.debug(message);
                } else {
                    LOGGER.warning(message);
                }
                skipped += 1;
                continue;
            }

            match connection.r#type {
                ConnectionType::InternalToExternal => self.claim_export(connection, &from_port, &to_port)?,
                ConnectionType::InternalToInternal => {
                    Self::check_debug_reach(connection, &from_port, &to_port)?;
                    // A debug node its debug level turns off takes no link between components.
                    if from_port.is_idle() || to_port.is_idle() {
                        LOGGER.debug(format!(
                            "Not linking '{}' -> '{}': a debug node debug level '{}' turns off",
                            from_port.port_path(),
                            to_port.port_path(),
                            self.instance.debug_level()
                        ));
                        continue;
                    }
                }
                _ => {}
            }

            let link = Link::new(
                from_port.msg_type().as_deref(),
                from_port.clone(),
                to_port.clone(),
                self.instance.resolved_path(),
            )?;
            self.instance.with_mut(|inner| {
                let state = &mut inner.link_manager;
                state.links.push(link);
                match connection.r#type {
                    ConnectionType::ExternalToInternal => {
                        state.in_ports.entry(from_port.name()).or_insert(from_port);
                    }
                    ConnectionType::InternalToExternal => {
                        state.out_ports.entry(to_port.name()).or_insert(to_port);
                    }
                    _ => {}
                }
            });
        }

        if connection.has_wildcard && skipped == pairs.len() {
            return Err(Self::connection_error(
                connection,
                "[E_WILDCARD_PRESET_INPUT] Every port the wildcard matched is a global input port",
            ));
        }
        Ok(())
    }

    /// The publishing node port a port stands for: the first of its reference list.
    fn node_port_of(port: &Port) -> Result<Port> {
        port.get_reference_list()
            .into_iter()
            .next()
            .ok_or_else(|| Error::unexpected_class("IndexError", "list index out of range"))
    }

    /// A boundary output names the topic of its node port, so a node port leaves through one.
    fn claim_export(&self, connection: &Connection, from_port: &Port, to_port: &Port) -> Result<()> {
        let node_port = Self::node_port_of(from_port)?;
        let claimed = self.instance.with_mut(|inner| {
            inner
                .link_manager
                .exports
                .entry(node_port.id())
                .or_insert_with(|| to_port.clone())
                .clone()
        });
        if &claimed != to_port {
            return Err(Self::connection_error(
                connection,
                &format!(
                    "[E_EXPORT_TWICE] '{}' is already exported as '{}'; a publisher has one topic, so it leaves '{}' \
                     through one output",
                    node_port.port_path(),
                    claimed.name(),
                    self.instance.name()
                ),
            ));
        }
        Ok(())
    }

    /// A debug output reaches debug inputs only.
    fn check_debug_reach(connection: &Connection, from_port: &Port, to_port: &Port) -> Result<()> {
        let node_port = Self::node_port_of(from_port)?;
        if !node_port.is_debug() {
            return Ok(());
        }
        let readers: Vec<String> = to_port
            .get_reference_list()
            .iter()
            .filter(|port| port.debug() == Some(false))
            .map(Port::port_path)
            .collect();
        if !readers.is_empty() {
            return Err(Self::connection_error(
                connection,
                &format!(
                    "[E_DEBUG_LINK] debug output '{}' reaches the input(s) {}, which are no debug input; mark them \
                     'debug: true' or connect a debug input",
                    node_port.port_path(),
                    pyfmt::str_list_repr(&readers)
                ),
            ));
        }
        Ok(())
    }

    /// Each pair of endpoints is connected once.
    fn check_duplicate_connections(&self, connection_list: &[Connection]) -> Result<()> {
        let mut seen = HashSet::new();
        for conn in connection_list {
            let signature = Self::describe(conn);
            if seen.contains(&signature) {
                let configuration = self.instance.configuration();
                let file_path = configuration.as_ref().map_or_else(
                    || "unknown".to_string(),
                    |config| config.file_path.display().to_string(),
                );
                let cfg_src = source_from_instance(configuration.as_deref(), Some("/connections"));
                return Err(Error::validation(format!(
                    "[E_DUPLICATE_CONNECTION] Duplicate connection found: {signature} (type={}). At {file_path}{}",
                    conn.r#type.name(),
                    format_source(Some(&cfg_src))
                )));
            }
            seen.insert(signature);
        }
        Ok(())
    }

    /// Ports a connection can name as source and as target, keyed `<instance>.<port>`.
    ///
    /// A boundary port has an empty instance name and no port object until a connection uses it.
    fn collect_candidates(&self) -> (IndexMap<String, PortInfo>, IndexMap<String, PortInfo>) {
        let mut sources = IndexMap::new();
        let mut targets = IndexMap::new();
        for (child_key, child) in self.instance.children() {
            let manager = child.link_manager();
            for (name, port) in manager.out_ports() {
                let role = port.role();
                sources.insert(
                    format!("{child_key}.{name}"),
                    PortInfo::new(&name, Some(child.clone()), Some(port), &role),
                );
            }
            for (name, port) in manager.in_ports() {
                let role = port.role();
                targets.insert(
                    format!("{child_key}.{name}"),
                    PortInfo::new(&name, Some(child.clone()), Some(port), &role),
                );
            }
        }

        if let Some(configuration) = self.instance.configuration() {
            for definition in configuration.inputs() {
                sources.insert(
                    format!(".{}", definition.name),
                    PortInfo::new(&definition.name, None, None, &definition.port_role),
                );
            }
            for definition in configuration.outputs() {
                targets.insert(
                    format!(".{}", definition.name),
                    PortInfo::new(&definition.name, None, None, &definition.port_role),
                );
            }
        }
        (sources, targets)
    }

    /// Link the children along the entity's connections and create the boundary ports they use.
    pub fn set_links(&self) -> Result<()> {
        let Some(configuration) = self.instance.configuration() else {
            return Err(Error::unexpected_class(
                "AttributeError",
                "'NoneType' object has no attribute 'connections'",
            ));
        };
        let mut connection_list = Vec::new();
        let connections = configuration.connections();
        if connections.truthy() {
            for (idx, cfg) in fields::iterate(connections)?.iter().enumerate() {
                let source = source_from_config(&configuration, Some(&format!("/connections/{idx}")));
                connection_list.push(Connection::new(cfg, Some(source))?);
            }
        }
        if connection_list.is_empty() && configuration.remaps().is_empty() {
            let cfg_src = source_from_config(&configuration, Some("/connections"));
            LOGGER.warning(format!(
                "{} '{}' has no connections configured{}",
                capitalize(&self.instance.entity_type().unwrap_or_default()),
                self.instance.name(),
                format_source(Some(&cfg_src))
            ));
        }
        self.check_duplicate_connections(&connection_list)?;

        let (mut sources, mut targets) = self.collect_candidates();

        // A remapped port keeps its topic when a link exports it.
        self.apply_remaps()?;

        for connection in &connection_list {
            self.link_connection(connection, &mut sources, &mut targets)?;
        }

        self.bind_interface_topics()
    }

    /// Set the topics of child out-ports from the system's remap entries.
    ///
    /// Only out-port types (publisher, server) may be remapped. A remap overrides a node-level global topic and
    /// reaches the publishing node port through the reference chain, so the launch remap of the node carries the
    /// topic.
    pub fn apply_remaps(&self) -> Result<()> {
        let Some(configuration) = self.instance.configuration() else {
            return Ok(());
        };
        for entry in configuration.remaps() {
            let parts: Vec<&str> = entry.source.split('.').collect();
            let [instance_name, port_type, port_name] = parts[..] else {
                return Err(Error::validation(format!(
                    "[E_REMAP_SOURCE] Invalid remap source '{}': expected format \
                     '{{instance}}.{{port_type}}.{{port_name}}'",
                    entry.source
                )));
            };

            let Some(child_instance) = self.instance.child(instance_name) else {
                let children: Vec<Value> = self.instance.child_keys().into_iter().map(Value::from).collect();
                return Err(Error::validation(format!(
                    "[E_REMAP_INSTANCE] Remap source instance '{instance_name}' not found. Available: {}",
                    Value::List(children).py_repr()
                )));
            };

            if !SOURCE_ROLES.contains(&port_type) {
                return Err(Error::validation(format!(
                    "[E_REMAP_PORT_TYPE] Invalid port type '{port_type}' in remap source '{}'. Only out-port types \
                     are allowed: publisher, server",
                    entry.source
                )));
            }
            let Some(port) = child_instance.link_manager().out_port(port_name) else {
                let available: Vec<String> = child_instance.link_manager().out_ports().into_keys().collect();
                return Err(Error::validation(format!(
                    "[E_REMAP_PORT] Port '{port_name}' not found in {port_type} ports of '{instance_name}'. \
                     Available: {}",
                    pyfmt::str_list_repr(&available)
                )));
            };

            if port.role() != port_type {
                return Err(Error::validation(format!(
                    "[E_REMAP_PORT_TYPE] Remap source '{}' declares {port_type} but port '{port_name}' is a {}",
                    entry.source,
                    port.role()
                )));
            }

            let Some(topic_parts) = topic_segments(&entry.topic) else {
                return Err(Error::validation(format!(
                    "[E_REMAP_TOPIC] Remap topic '{}' must be an absolute ROS topic without empty segments (e.g. \
                     '/foo/bar')",
                    entry.topic
                )));
            };
            Self::force_remap_port(&port, &topic_parts);
        }
        Ok(())
    }

    /// Bind the boundary ports that declare a topic; such a port is used by a connection.
    ///
    /// A bound output (publisher, server) sets the topic of the node port it exports, except a global one, which
    /// keeps its topic. A bound input (subscriber, client) sets the topic of every node port it stands for. A
    /// topic is bound by one boundary port unless it is global.
    fn bind_interface_topics(&self) -> Result<()> {
        let Some(configuration) = self.instance.configuration() else {
            return Ok(());
        };
        let mut bound: IndexMap<String, Vec<(String, bool)>> = IndexMap::new();
        let declared = [
            (configuration.inputs(), self.in_ports()),
            (configuration.outputs(), self.out_ports()),
        ];
        for (definitions, ports) in &declared {
            for definition in definitions.iter() {
                let Some(topic) = &definition.topic else {
                    continue;
                };
                let Some(port) = ports.get(&definition.name) else {
                    let source = source_from_config(&configuration, Some(&format!("/{}s", definition.port_role)));
                    let mut error = Error::validation(format!(
                        "[E_INTERFACE_UNCONNECTED] {} interface port '{}' has no connection{}",
                        definition.port_role,
                        definition.name,
                        format_source(Some(&source))
                    ));
                    error.source = Some(source);
                    return Err(error);
                };
                let topic_parts = topic_segments(topic);
                let label = format!("{} '{}'", definition.port_role, definition.name);
                let mut is_global = false;
                if port.is_out_port() {
                    let node_port = Self::node_port_of(port)?;
                    is_global = node_port.is_global();
                    if !is_global {
                        let topic_parts = topic_parts.ok_or_else(not_subscriptable)?;
                        Self::force_remap_port(port, &topic_parts);
                    } else if Some(node_port.own_topic()) != topic_parts {
                        return Err(Error::validation(format!(
                            "[E_INTERFACE_GLOBAL] {label} exports the global '{}' on '{}'; a global port keeps its \
                             topic, so the interface names '{}', not '{topic}'",
                            node_port.port_path(),
                            node_port.get_topic(),
                            node_port.get_topic()
                        )));
                    }
                } else {
                    Self::bind_input_topic(port, topic_parts.as_deref())?;
                }
                bound.entry(topic.clone()).or_default().push((label, is_global));
            }
        }

        for (topic, ports) in &bound {
            if ports.len() > 1 && !ports.iter().all(|(_, is_global)| *is_global) {
                let labels: Vec<&str> = ports.iter().map(|(label, _)| label.as_str()).collect();
                return Err(Error::validation(format!(
                    "[E_INTERFACE_TOPIC_SHARED] topic '{topic}' is bound by {}; a topic is bound by one interface \
                     port unless every port on it is global",
                    labels.join(", ")
                )));
            }
        }
        Ok(())
    }

    fn bind_input_topic(port: &Port, topic_parts: Option<&[String]>) -> Result<()> {
        for chained in port.get_chain_list() {
            let own_topic = chained.own_topic();
            if chained.is_remapped() && !own_topic.is_empty() && Some(own_topic.as_slice()) != topic_parts {
                let Some(topic_parts) = topic_parts else {
                    return Err(Error::unexpected_class("TypeError", "can only join an iterable"));
                };
                return Err(Error::validation(format!(
                    "[E_INTERFACE_TOPIC] '{}' is bound to '{}' and to '/{}' (interface port '{}'); a port takes one \
                     topic",
                    chained.port_path(),
                    chained.get_topic(),
                    topic_parts.join("/"),
                    port.name()
                )));
            }
            chained.set_is_remapped(true);
            let topic_parts = topic_parts.ok_or_else(not_subscriptable)?;
            let (name, namespace) = topic_parts.split_last().ok_or_else(not_subscriptable)?;
            chained.set_topic(namespace, name);
        }
        Ok(())
    }

    /// Force-set a remapped topic on an out port and mark its whole reference chain remapped.
    ///
    /// `set_topic` sets the topic on the publishing node port; subscribers resolve it from there.
    fn force_remap_port(port: &Port, topic_parts: &[String]) {
        port.set_is_remapped(true);
        for ref_port in port.reference() {
            Self::force_remap_port(&ref_port, topic_parts);
        }
        if let Some((name, namespace)) = topic_parts.split_last() {
            port.set_topic(namespace, name);
        }
    }

    /// Create the ports a node design declares; a global port holds its topic from the start.
    ///
    /// Every port of a debug node is a debug port, and a debug node has no global output. The ports of a debug
    /// node its debug level turns off are idle.
    pub fn initialize_node_ports(&self) -> Result<()> {
        let Some(configuration) = self.instance.configuration() else {
            return Ok(());
        };
        let instance_debug = self.instance.debug();
        for (is_output, definitions) in [(false, configuration.inputs()), (true, configuration.outputs())] {
            for definition in definitions {
                let held = if is_output {
                    self.out_port(&definition.name)
                } else {
                    self.in_port(&definition.name)
                };
                if let Some(held) = held {
                    let source = source_from_config(&configuration, Some(&format!("/{}s", definition.port_role)));
                    let mut error = Error::validation(format!(
                        "[E_PORT_DUPLICATE] node '{}' has the {} '{}' and a {} of the same name{}",
                        self.instance.path(),
                        definition.port_role,
                        definition.name,
                        held.role(),
                        format_source(Some(&source))
                    ));
                    error.source = Some(source);
                    return Err(error);
                }
                let make = if is_output { OutPort::new } else { InPort::new };
                let port = make(
                    &definition.name,
                    definition.message_type.as_deref(),
                    self.instance.resolved_path(),
                    definition.remap_target.as_deref(),
                    Some(&definition.port_role),
                )?;
                port.set_debug(Some(instance_debug || definition.debug));
                port.set_qos(definition.qos.clone());
                port.set_idle(self.instance.debug_off());
                if let Some(global_topic) = &definition.global_topic {
                    port.set_is_global(true);
                    let topic: Vec<&str> = global_topic.trim_start_matches('/').split('/').collect();
                    if let Some((name, namespace)) = topic.split_last() {
                        port.set_topic(namespace, name);
                    }
                    if instance_debug && is_output {
                        let source = source_from_config(&configuration, Some(&format!("/{}s", definition.port_role)));
                        let mut error = Error::validation(format!(
                            "[E_DEBUG_GLOBAL_OUTPUT] debug node '{}' has the global {} '{}' on '{global_topic}'; a \
                             node publishing a global topic is no debug node{}",
                            self.instance.path(),
                            definition.port_role,
                            definition.name,
                            format_source(Some(&source))
                        ));
                        error.source = Some(source);
                        return Err(error);
                    }
                }
                if is_output {
                    self.insert_out_port(&definition.name, port);
                } else {
                    self.insert_in_port(&definition.name, port);
                }
            }
        }
        Ok(())
    }

    /// Get input events from all input ports.
    pub fn get_input_events(&self) -> Vec<Event> {
        self.in_ports().values().filter_map(Port::event).collect()
    }

    /// Get output events from all output ports.
    pub fn get_output_events(&self) -> Vec<Event> {
        self.out_ports().values().filter_map(Port::event).collect()
    }

    /// A node subscriber or client takes one topic; every port connected to it resolves to that topic.
    pub fn check_ports(&self) -> Result<()> {
        if !self.instance.is_node() {
            return Ok(());
        }

        for in_port in self.in_ports().values() {
            let mut sources: IndexMap<String, Port> = IndexMap::new();
            for server_port in in_port.servers_checked()? {
                sources.entry(server_port.get_topic()).or_insert(server_port);
            }
            if LOGGER.debug_enabled() {
                let mut topics: Vec<&String> = sources.keys().collect();
                topics.sort_unstable();
                LOGGER.debug(format!(
                    "In port '{}' topic '{}' sources {}",
                    in_port.port_path(),
                    in_port.get_topic(),
                    pyfmt::str_list_repr(&topics)
                ));
            }
            let kind = in_port.role();
            let own_topic = in_port.own_topic();
            if !own_topic.is_empty() {
                // The port holds a topic of its own: a global one, or one bound by a subsystem interface.
                let fixed = format!("/{}", own_topic.join("/"));
                let others: Vec<(&String, &Port)> = sources.iter().filter(|(topic, _)| **topic != fixed).collect();
                if !others.is_empty() {
                    return Err(Error::validation(format!(
                        "[E_TOPIC_CONFLICT] {kind} '{}' is bound to topic '{fixed}' and connected to:{}",
                        in_port.port_path(),
                        list_sources(others)
                    )));
                }
                continue;
            }
            if sources.len() > 1 {
                return Err(Error::validation(format!(
                    "[E_TOPIC_CONFLICT] {kind} '{}' is connected on {} topics, and a port takes one topic:{}\n\
                     Connect one source, or give the sources one topic with 'remaps'.",
                    in_port.port_path(),
                    sources.len(),
                    list_sources(sources.iter().collect())
                )));
            }
        }
        Ok(())
    }

    /// Log module configuration details.
    pub fn log_module_configuration(&self) {
        let links = self.get_all_links();
        LOGGER.debug(format!(
            "Instance '{}' module configuration: {} links established",
            self.instance.name(),
            links.len()
        ));
        for link in &links {
            LOGGER.debug(format!(
                "  Link: {} -> {}",
                link.from_port.port_path(),
                link.to_port.port_path()
            ));
        }
        // new ports
        for in_port in self.in_ports().values() {
            LOGGER.debug(format!("  New in port: {}", in_port.port_path()));
        }
        for out_port in self.out_ports().values() {
            LOGGER.debug(format!("  New out port: {}", out_port.port_path()));
        }
    }

    /// Get all input ports.
    pub fn get_all_in_ports(&self) -> Vec<Port> {
        self.instance
            .with(|inner| inner.link_manager.in_ports.values().cloned().collect())
    }

    /// Get all output ports.
    pub fn get_all_out_ports(&self) -> Vec<Port> {
        self.instance
            .with(|inner| inner.link_manager.out_ports.values().cloned().collect())
    }

    /// Get all ports for topic remapping.
    pub fn get_all_remap_ports(&self) -> Vec<LauncherPortData> {
        let mut ports = Vec::new();
        let record = |port: &Port, topic: String| -> Value {
            let mut data = Map::new();
            data.insert("name", port.name());
            data.insert("topic", topic);
            data.insert("remap_target", port.remap_target());
            Value::Map(data)
        };

        for port in self.get_all_in_ports() {
            // An observer node receives its observed topics through its parameters.
            let topic = port.get_topic();
            if topic.is_empty() || port.observed() {
                continue;
            }
            ports.push(record(&port, topic));
        }

        for port in self.get_all_out_ports() {
            ports.push(record(&port, port.get_topic()));
        }
        ports
    }

    /// Get all links.
    pub fn get_all_links(&self) -> Vec<Link> {
        self.instance.with(|inner| inner.link_manager.links.clone())
    }
}

/// Return comma list of close matches or a clear placeholder if none.
fn suggest<S: AsRef<str>>(target: &str, pool: &[S]) -> String {
    let matches = get_close_matches(target, pool, 5, 0.6);
    if matches.is_empty() {
        "(no close matches)".to_string()
    } else {
        matches.join(", ")
    }
}

fn list_sources(mut sources: Vec<(&String, &Port)>) -> String {
    sources.sort_by(|left, right| left.0.cmp(right.0));
    sources
        .iter()
        .map(|(topic, port)| format!("\n  {} on '{topic}'", port.port_path()))
        .collect::<Vec<String>>()
        .concat()
}

/// `str.capitalize()`: the first character in upper case, the rest in lower case.
fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars.flat_map(char::to_lowercase)).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &str, role: &str, external: bool) -> PortInfo {
        let instance = if external {
            None
        } else {
            Some(Instance::new::<&str>("owner", None, &[], 0).expect("instance"))
        };
        PortInfo::new(name, instance, None, role)
    }

    fn ports(entries: &[(&str, PortInfo)]) -> IndexMap<String, PortInfo> {
        entries
            .iter()
            .map(|(key, info)| (key.to_string(), info.clone()))
            .collect()
    }

    fn pairs(found: Vec<(String, String)>) -> Vec<(String, String)> {
        found
    }

    fn pair(source: &str, target: &str) -> (String, String) {
        (source.to_string(), target.to_string())
    }

    #[test]
    fn test_connection_stores_declared_kinds() {
        let connection = |from: &str, to: &str| {
            Connection::new(&Value::List(vec![Value::from(from), Value::from(to)]), None).expect("connection")
        };
        let conn = connection("a.publisher.foo", "b.subscriber.foo");
        assert_eq!(
            (conn.from_port_type.as_str(), conn.to_port_type.as_str()),
            ("publisher", "subscriber")
        );

        let conn = connection("b.client.bar", "a.server.bar");
        assert_eq!(
            (conn.from_instance.as_str(), conn.from_port_type.as_str()),
            ("a", "server")
        );
        assert_eq!((conn.to_instance.as_str(), conn.to_port_type.as_str()), ("b", "client"));

        // boundary export
        let conn = connection("a.server.baz", "server.baz");
        assert!(conn.to_is_external);
        assert_eq!(
            (conn.from_port_type.as_str(), conn.to_port_type.as_str()),
            ("server", "server")
        );
    }

    #[test]
    fn test_connection_rejects_invalid_kind_token() {
        let raw = Value::List(vec![Value::from("a.output.foo"), Value::from("b.subscriber.foo")]);
        let error = Connection::new(&raw, None).expect_err("invalid kind");
        assert!(error.to_string().contains("E_CONN_PORT_KIND"));
    }

    #[test]
    fn test_filter_candidates_by_role() {
        let ports = ports(&[
            ("a.status", info("status", "publisher", false)),
            ("a.set_mode", info("set_mode", "server", false)),
        ]);
        assert_eq!(LinkManager::filter_candidates(&ports, "publisher", false), ["a.status"]);
        assert_eq!(LinkManager::filter_candidates(&ports, "server", false), ["a.set_mode"]);
    }

    #[test]
    fn test_filter_candidates_by_side() {
        let ports = ports(&[
            ("a.status", info("status", "publisher", false)),
            (".status", info("status", "subscriber", true)),
        ]);
        assert_eq!(LinkManager::filter_candidates(&ports, "publisher", false), ["a.status"]);
        assert_eq!(LinkManager::filter_candidates(&ports, "subscriber", true), [".status"]);
        // boundary entries never match an internal-side pattern even when kind-compatible
        assert!(LinkManager::filter_candidates(&ports, "subscriber", false).is_empty());
    }

    #[test]
    fn test_wildcard_substitution_across_slashes() {
        let found = match_and_pair_wildcard_ports(
            "localization.^",
            ".api/localization/^",
            &["localization.state"],
            &[".api/localization/state"],
        );
        assert_eq!(pairs(found), [pair("localization.state", ".api/localization/state")]);
    }

    #[test]
    fn test_one_sided_wildcard_skips_the_port_of_the_other_side() {
        let found = match_and_pair_wildcard_ports(
            "*.diag",
            "aggregator.diag",
            &["a.diag", "aggregator.diag"],
            &["aggregator.diag"],
        );
        assert_eq!(pairs(found), [pair("a.diag", "aggregator.diag")]);
    }

    #[test]
    fn test_wildcard_pairing_per_kind() {
        let sources = ports(&[
            ("provider.status", info("status", "publisher", false)),
            ("provider.set_mode", info("set_mode", "server", false)),
        ]);
        let targets = ports(&[
            (".status", info("status", "publisher", true)),
            (".set_mode", info("set_mode", "server", true)),
        ]);
        let pub_pairs = match_and_pair_wildcard_ports(
            "provider.^",
            ".^",
            &LinkManager::filter_candidates(&sources, "publisher", false),
            &LinkManager::filter_candidates(&targets, "publisher", true),
        );
        assert_eq!(pub_pairs, [pair("provider.status", ".status")]);
        let srv_pairs = match_and_pair_wildcard_ports(
            "provider.^",
            ".^",
            &LinkManager::filter_candidates(&sources, "server", false),
            &LinkManager::filter_candidates(&targets, "server", true),
        );
        assert_eq!(srv_pairs, [pair("provider.set_mode", ".set_mode")]);
    }

    #[test]
    fn captures_fill_the_wildcards_of_their_character() {
        assert_eq!(
            apply_wildcard_substitution("input.*_^", "^.input.*", "input.pcl_upper_right"),
            "upper_right.input.pcl"
        );
        assert_eq!(apply_wildcard_substitution("a.*", "b.*.*", "a.x"), "b.x.*");
        assert_eq!(apply_wildcard_substitution("a.*", "b.*", "c.x"), "c.x");
    }

    #[test]
    fn an_absolute_topic_has_no_empty_segment() {
        assert_eq!(topic_segments("/a/b"), Some(vec!["a".to_string(), "b".to_string()]));
        assert_eq!(topic_segments("a/b"), None);
        assert_eq!(topic_segments("/a//b"), None);
        assert_eq!(topic_segments("/"), None);
    }

    #[test]
    fn a_pattern_matches_the_whole_key() {
        let (regex, kinds) = compile_pattern("a.*_^");
        assert_eq!(kinds, ['*', '^']);
        assert!(regex.is_match("a.x_y"));
        assert!(!regex.is_match("ba.x_y"));
        assert!(!regex.is_match("a.x\n_y"));
        assert_eq!(capitalize("module"), "Module");
    }
}
