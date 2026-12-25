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

//! Observations: the topics an observer node subscribes, as a parameter set selects them.
//!
//! A parameter set gives an observer node one selection; a higher-priority or later set replaces it. Once the
//! system is linked, the selection is evaluated on the frozen table of published topics, and the observer gets
//! one input per selected topic name, fed by every publisher of that name. The topics reach the node through
//! its delivery parameters, at the priority of the set holding the selection. Observation inputs take no remap
//! at launch and trigger no process.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use awsd_base::common::selectors::{
    atoms, evaluate, matches, observed_pattern, parse_selector, topics_by_name, Selector, SelectorKind, SelectorValue,
    TopicRecord, OBSERVED_TOPIC_KEYS,
};
use awsd_base::{format_source, pyfmt, Error, Logger, Map, Result, SourceLocation, Value};
use awsd_model::model::config::{Config, SystemConfig};
use awsd_model::model::domain::{ObserverDefinition, ParameterValueDefinition};
use awsd_model::model::fields;
use awsd_model::model::namespace::node_target_in_scope;
use awsd_model::model::parameters::{parameter_type_to_str, source_record, Parameter, ParameterType};
use awsd_model::model::ports::{InPort, Port};
use indexmap::IndexMap;
use regex::Captures;

use crate::builder::domain_bridges::{apply_bridge_names, far_side_name};
use crate::builder::graph::link_manager::source_from_config;
use crate::builder::instances::instances::Instance;
use crate::builder::parameters::parameter_manager::debug_pattern;
use crate::builder::parameters::substitution::split_whitespace;

static LOGGER: Logger = Logger::new("autoware_system_designer.builder.observations");

/// Selection a parameter set gives an observer node, with the priority it was applied at.
#[derive(Clone, Debug)]
pub struct ObservationRecord {
    pub selector: Selector,
    /// The `expect` of the entry: "required" unless the entry gives another value.
    pub expect: Value,
    pub priority: ParameterType,
    pub parameter_set: String,
    /// The parameter set holding the selection.
    pub config: Rc<Config>,
    pub yaml_path: String,
}

impl ObservationRecord {
    pub fn source(&self) -> SourceLocation {
        source_from_config(&self.config, Some(&self.yaml_path))
    }

    pub fn source_of(&self, path: &str) -> SourceLocation {
        source_from_config(&self.config, Some(&format!("{}/select{path}", self.yaml_path)))
    }
}

/// What an observer node subscribes and receives, as exported.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ObservationResult {
    pub node: String,
    pub mode: String,
    pub topics: Vec<Value>,
    pub parameters: Vec<Value>,
    pub parameter_set: Option<String>,
    pub priority: Option<String>,
    pub source: Option<Value>,
    pub warnings: Vec<String>,
    pub dropped: bool,
}

impl ObservationResult {
    pub fn new(node: impl Into<String>, mode: impl Into<String>) -> ObservationResult {
        ObservationResult {
            node: node.into(),
            mode: mode.into(),
            ..ObservationResult::default()
        }
    }

    pub fn record(&self) -> Value {
        let mut data = Map::new();
        data.insert("node", self.node.clone());
        data.insert("observer_mode", self.mode.clone());
        if let Some(parameter_set) = self.parameter_set.as_ref().filter(|name| !name.is_empty()) {
            data.insert("parameter_set", parameter_set.clone());
            data.insert("parameter_type", self.priority.clone());
        }
        if let Some(source) = self.source.as_ref().filter(|source| source.truthy()) {
            data.insert("source", source.clone());
        }
        data.insert("topics", Value::List(self.topics.clone()));
        data.insert("parameters", Value::List(self.parameters.clone()));
        if self.dropped {
            data.insert("dropped", true);
        }
        if !self.warnings.is_empty() {
            data.insert(
                "warnings",
                Value::List(self.warnings.iter().cloned().map(Value::Str).collect()),
            );
        }
        Value::Map(data)
    }
}

/// The observer definition of the design of a node; None for a design that holds no `${observed ...}`.
fn observer_of(node: &Instance) -> Result<Option<ObserverDefinition>> {
    match node.configuration() {
        Some(configuration) => match configuration.as_node() {
            Some(node_config) => node_config.observer(),
            None => Ok(None),
        },
        None => Ok(None),
    }
}

/// The observer definition of an observer node.
fn observer_definition(node: &Instance) -> Result<ObserverDefinition> {
    observer_of(node)?
        .ok_or_else(|| Error::unexpected_class("AttributeError", "'NoneType' object has no attribute 'mode'"))
}

// -------------------------------------------------------------------------
// Selections given by parameter sets
// -------------------------------------------------------------------------

/// Give each observer node a set names in the scope of `target_instance` the selection of the set.
///
/// With `check_namespace` only a node path in the scope of the instance the set is applied to takes one. The
/// selection replaces the one of an earlier set of equal or lower priority.
pub fn record_observations(
    target_instance: &Instance,
    cfg_param_set: &Rc<Config>,
    param_set_name: &str,
    priority: ParameterType,
    check_namespace: bool,
) -> Result<()> {
    let Some(observations) = cfg_param_set
        .as_parameter_set()
        .map(|set| &set.observations)
        .filter(|observations| observations.truthy())
    else {
        return Ok(());
    };
    let scope = target_instance.resolved_path();
    for (idx, entry) in fields::iterate(observations)?.iter().enumerate() {
        if !entry.is_map() {
            continue;
        }
        let yaml_path = format!("/observations/{idx}");
        let node_path = entry.get("node").unwrap_or(&Value::Null);
        let source = source_from_config(cfg_param_set, Some(&format!("{yaml_path}/node")));
        if check_namespace && !node_target_in_scope(node_path, &scope) {
            continue;
        }
        let Value::Str(node_text) = node_path else {
            return Err(Error::unexpected_class(
                "TypeError",
                format!("argument of type '{}' is not iterable", node_path.py_type_name()),
            ));
        };
        let nodes = target_instance.parameter_manager().find_matching_nodes(node_text);
        let Some(node) = nodes.first() else {
            LOGGER.debug(format!(
                "Parameter set '{param_set_name}' skip observation of '{node_text}' (not in '{}' subtree)",
                target_instance.name()
            ));
            continue;
        };
        if observer_of(node)?.is_none() {
            let design = node.configuration().map(|configuration| configuration.name.clone());
            let mut error = Error::validation(format!(
                "[E_OBSERVER_NODE] Parameter set '{param_set_name}' gives node '{}' a selection; its design '{}' \
                 holds no ${{observed ...}} parameter{}",
                node.path(),
                design.unwrap_or_default(),
                format_source(Some(&source))
            ));
            error.source = Some(source);
            return Err(error);
        }
        let selector = match parse_selector(entry.get("select").unwrap_or(&Value::Null), "") {
            Ok(selector) => selector,
            Err(exc) => {
                let select_source = source_from_config(cfg_param_set, Some(&format!("{yaml_path}/select{}", exc.path)));
                let mut error = Error::validation(format!(
                    "[E_OBSERVATION_SELECTOR] {}{}",
                    exc.message,
                    format_source(Some(&select_source))
                ));
                error.source = Some(select_source);
                return Err(error);
            }
        };
        let record = ObservationRecord {
            selector,
            expect: entry.get("expect").cloned().unwrap_or_else(|| Value::from("required")),
            priority,
            parameter_set: format!("{param_set_name}.parameter_set"),
            config: Rc::clone(cfg_param_set),
            yaml_path,
        };
        let current = node.observation();
        if current
            .as_ref()
            .map_or(true, |current| priority.value() >= current.priority.value())
        {
            if let Some(current) = &current {
                LOGGER.info(format!(
                    "Selection of '{}' from '{}' is replaced by '{param_set_name}'",
                    node.path(),
                    current.parameter_set
                ));
            }
            node.set_observation(Some(Rc::new(record)));
        }
    }
    Ok(())
}

// -------------------------------------------------------------------------
// Topic table
// -------------------------------------------------------------------------

/// The reference of a component declared without a name: no text, so no glob can be matched against it.
const UNNAMED_REFERENCE: &str = "\0";

/// Dotted reference of each instance below the root: component name, then instance names.
fn references(root: &Instance) -> Vec<(String, Instance)> {
    fn collect(prefix: Option<&str>, instance: &Instance, result: &mut Vec<(String, Instance)>) {
        for (key, child) in instance.child_keys().into_iter().zip(instance.child_instances()) {
            let reference = match (prefix, key) {
                (Some(prefix), key) => format!("{prefix}.{}", key.as_deref().unwrap_or("None")),
                (None, Some(key)) => key,
                (None, None) => UNNAMED_REFERENCE.to_string(),
            };
            result.push((reference.clone(), child.clone()));
            let below = if reference == UNNAMED_REFERENCE {
                "None"
            } else {
                reference.as_str()
            };
            collect(Some(below), &child, result);
        }
    }
    let mut result = Vec::new();
    collect(None, root, &mut result);
    result
}

fn is_observer(instance: &Instance) -> Result<bool> {
    Ok(instance.is_node() && observer_of(instance)?.is_some())
}

/// Whether an atom is matched against the references of a record that holds a component without a name.
fn reads_unnamed_reference(atom: &Selector, record: &TopicRecord) -> bool {
    let SelectorValue::Fields(fields) = atom.value() else {
        return false;
    };
    if fields.first().map(|(scope, _)| scope.as_str()) != Some("instance") {
        return false;
    }
    match atom.kind() {
        SelectorKind::Within => record.within.contains(UNNAMED_REFERENCE),
        SelectorKind::OutputsOf => record.outputs_of.contains(UNNAMED_REFERENCE),
        SelectorKind::InputsOf => record.inputs_of.contains(UNNAMED_REFERENCE),
        _ => false,
    }
}

/// Whether a record meets a selector; nothing when deciding it reads the reference of a component without a
/// name. Conditions are read in order and no further than the answer needs.
fn matches_named(selector: &Selector, record: &TopicRecord, domain: Option<&str>) -> Option<bool> {
    match selector.kind() {
        SelectorKind::All => {
            for child in selector.children() {
                if !matches_named(child, record, domain)? {
                    return Some(false);
                }
            }
            Some(true)
        }
        SelectorKind::Any => {
            for child in selector.children() {
                if matches_named(child, record, domain)? {
                    return Some(true);
                }
            }
            Some(false)
        }
        SelectorKind::Not => match selector.children().first() {
            Some(child) => matches_named(child, record, domain).map(|matched| !matched),
            None => Some(true),
        },
        _ if reads_unnamed_reference(selector, record) => None,
        _ => Some(matches(selector, record, domain)),
    }
}

/// The error of evaluating a selector over records, when it reads the reference of a component without a name.
///
/// Python reads the references of a record in the order of a set and ends at the first match, so a record
/// holding a matching reference beside the missing one fails or not by that order; here it always fails.
fn unnamed_reference_error(selector: &Selector, records: &[Rc<TopicRecord>], domain: Option<&str>) -> Result<()> {
    let error = || Error::unexpected_class("TypeError", "expected string or bytes-like object, got 'NoneType'");
    let holds_unnamed = |record: &Rc<TopicRecord>| {
        [&record.within, &record.outputs_of, &record.inputs_of]
            .iter()
            .any(|references| references.contains(UNNAMED_REFERENCE))
    };
    if !records.iter().any(holds_unnamed) {
        // No record holds a component without a name, so no condition reads its reference.
        return Ok(());
    }
    for record in records {
        if matches_named(selector, record, domain).is_none() {
            return Err(error());
        }
    }
    for (atom, negated) in atoms(selector, false) {
        if negated {
            continue;
        }
        for record in records {
            match matches_named(atom, record, domain) {
                None => return Err(error()),
                Some(true) => break,
                Some(false) => {}
            }
        }
    }
    Ok(())
}

/// The published topics of a linked system, with the port of each record.
pub struct TopicTable {
    pub records: Vec<Rc<TopicRecord>>,
    ports: HashMap<*const TopicRecord, Port>,
}

impl TopicTable {
    /// The publishing port of a record of the table.
    pub fn port(&self, record: &Rc<TopicRecord>) -> Result<&Port> {
        self.ports
            .get(&Rc::as_ptr(record))
            .ok_or_else(|| Error::unexpected_class("KeyError", "topic record"))
    }
}

/// The system configuration of the root of a tree.
fn system_config_of(root: &Instance) -> Result<Rc<Config>> {
    root.configuration()
        .filter(|configuration| configuration.as_system().is_some())
        .ok_or_else(|| Error::unexpected_class("AttributeError", "the root instance holds no system configuration"))
}

/// Communication domain of each compute unit; empty for a unit in no domain.
fn unit_domains_of(system_config: &SystemConfig) -> HashMap<String, String> {
    system_config
        .compute_units
        .iter()
        .flatten()
        .map(|unit| (unit.name.clone(), unit.communication_domain.clone().unwrap_or_default()))
        .collect()
}

fn domain_of_node(unit_domains: &HashMap<String, String>, node: &Instance) -> String {
    node.compute_unit()
        .and_then(|unit| unit_domains.get(&unit).cloned())
        .unwrap_or_default()
}

/// Published topics of the linked system, one record per publisher, and the port of each record.
///
/// Domain bridge processes and debug nodes the debug level turns off are left out, as publishers and as
/// readers. An observer node publishes its declared outputs and is no reader.
pub fn build_topic_table(root: &Instance) -> Result<TopicTable> {
    let configuration = system_config_of(root)?;
    let Some(system_config) = configuration.as_system() else {
        return Err(Error::unexpected("the root instance holds no system configuration"));
    };
    let nodes: Vec<Instance> = root.iter_tree().into_iter().filter(Instance::is_node).collect();
    let excluded: HashSet<usize> = nodes
        .iter()
        .filter(|node| node.domain_bridge().is_some_and(|bridge| !bridge.is_empty()) || node.debug_off())
        .map(Instance::id)
        .collect();
    let mut in_owners: HashMap<usize, Instance> = HashMap::new();
    for node in &nodes {
        if excluded.contains(&node.id()) || is_observer(node)? {
            continue;
        }
        for port in node.link_manager().get_all_in_ports() {
            in_owners.insert(port.id(), node.clone());
        }
    }

    let mut within: HashMap<usize, BTreeSet<String>> = HashMap::new();
    let mut outputs_of: HashMap<usize, BTreeSet<String>> = HashMap::new();
    let mut inputs_of: HashMap<usize, BTreeSet<String>> = HashMap::new();
    let mut ancestors: HashMap<usize, Vec<String>> = HashMap::new();
    for (reference, instance) in references(root) {
        if excluded.contains(&instance.id()) {
            continue;
        }
        let mut refs = instance
            .parent()
            .and_then(|parent| ancestors.get(&parent.id()).cloned())
            .unwrap_or_default();
        refs.push(reference.clone());
        let out_ports = instance.link_manager().get_all_out_ports();
        if instance.is_node() {
            for port in &out_ports {
                within.entry(port.id()).or_default().extend(refs.iter().cloned());
            }
        }
        ancestors.insert(instance.id(), refs);
        for port in &out_ports {
            let leaf = port
                .get_reference_list()
                .into_iter()
                .next()
                .ok_or_else(|| Error::unexpected_class("IndexError", "list index out of range"))?;
            outputs_of.entry(leaf.id()).or_default().insert(reference.clone());
        }
        for port in instance.link_manager().get_all_in_ports() {
            for server in port.servers() {
                for leaf in server.get_reference_list() {
                    inputs_of.entry(leaf.id()).or_default().insert(reference.clone());
                }
            }
        }
    }

    let unit_domains = unit_domains_of(system_config);
    let mut records = Vec::new();
    let mut ports = HashMap::new();
    for node in &nodes {
        if excluded.contains(&node.id()) {
            continue;
        }
        let domain = domain_of_node(&unit_domains, node);
        let configuration = node.configuration();
        let entity = configuration
            .as_ref()
            .map(|config| config.name.clone())
            .unwrap_or_default();
        let package = configuration
            .as_ref()
            .and_then(|config| {
                config
                    .as_node()
                    .and_then(|node_config| node_config.package_name.clone())
            })
            .unwrap_or_default();
        for port in node.link_manager().get_all_out_ports() {
            if port.role() != "publisher" {
                continue;
            }
            let topic = port.get_topic();
            let readers: BTreeSet<String> = port
                .users()
                .iter()
                .filter_map(|user| in_owners.get(&user.id()))
                .map(Instance::path)
                .collect();
            let mut names: Vec<(String, String)> = bridge_names(system_config, &domain, &topic)?.into_iter().collect();
            names.sort();
            let record = Rc::new(TopicRecord {
                topic,
                message_type: port.msg_type().unwrap_or_default(),
                node: node.path(),
                port: port.name(),
                entity: entity.clone(),
                package: package.clone(),
                domain: domain.clone(),
                compute_unit: node.compute_unit().unwrap_or_default(),
                subscribers: readers.into_iter().collect(),
                within: within.get(&port.id()).cloned().unwrap_or_default(),
                outputs_of: outputs_of.get(&port.id()).cloned().unwrap_or_default(),
                inputs_of: inputs_of.get(&port.id()).cloned().unwrap_or_default(),
                names,
            });
            ports.insert(Rc::as_ptr(&record), port);
            records.push(record);
        }
    }
    Ok(TopicTable { records, ports })
}

/// The name a topic of one domain takes in each domain a bridge joins it to.
fn bridge_names(system_config: &SystemConfig, domain: &str, topic: &str) -> Result<IndexMap<String, String>> {
    let mut result = IndexMap::new();
    for bridge in system_config.domain_bridges.iter().flatten() {
        if !bridge.domains.iter().any(|joined| joined == domain) {
            continue;
        }
        let Some(other) = bridge.domains.iter().find(|joined| *joined != domain) else {
            return Err(Error::unexpected_class("StopIteration", ""));
        };
        let name = if bridge.shared_names.iter().any(|shared| shared == topic) {
            topic.to_string()
        } else {
            let declared = bridge
                .far_names()
                .get(&(domain.to_string(), topic.to_string()))
                .filter(|name| !name.is_empty())
                .cloned();
            match declared {
                Some(name) => name,
                None => {
                    let prefix = system_config
                        .communication_domains
                        .iter()
                        .flatten()
                        .filter(|declared| declared.name == domain)
                        .last()
                        .and_then(|declared| declared.prefix.clone())
                        .unwrap_or_default();
                    far_side_name(bridge, topic, &prefix, false)?
                }
            }
        };
        result.insert(other.clone(), name);
    }
    Ok(result)
}

// -------------------------------------------------------------------------
// Wiring and delivery
// -------------------------------------------------------------------------

/// The two domains of a bridge, whatever their order.
fn domain_set<S: AsRef<str>>(domains: &[S]) -> Vec<String> {
    let mut set: Vec<String> = domains.iter().map(|domain| domain.as_ref().to_string()).collect();
    set.sort_unstable();
    set.dedup();
    set
}

/// Evaluate the selection of every observer node on the linked system, wire its inputs and deliver them.
///
/// Returns the export record of each observer node.
pub fn apply_observations(root: &Instance) -> Result<Vec<Value>> {
    let mut observers = Vec::new();
    for instance in root.iter_tree() {
        if is_observer(&instance)? {
            observers.push(instance);
        }
    }
    if observers.is_empty() {
        return Ok(Vec::new());
    }
    let table = build_topic_table(root)?;
    let debug_level = root.debug_level();
    let silent = if debug_level == "off" {
        silent_outputs(root)
    } else {
        HashSet::new()
    };
    let configuration = system_config_of(root)?;
    let Some(system_config) = configuration.as_system() else {
        return Err(Error::unexpected("the root instance holds no system configuration"));
    };
    let bridged: HashSet<Vec<String>> = system_config
        .domain_bridges
        .iter()
        .flatten()
        .map(|bridge| domain_set(&bridge.domains))
        .collect();
    let unit_domains = unit_domains_of(system_config);

    let mut results = Vec::new();
    for node in &observers {
        let domain = domain_of_node(&unit_domains, node);
        let mut visible = Vec::new();
        let mut hidden = Vec::new();
        // An observer never observes its own outputs.
        let node_path = node.path();
        for record in &table.records {
            if record.node == node_path {
                continue;
            }
            let seen = is_visible(record, &domain, &bridged, &debug_level, &table, &silent, node.debug())?;
            if seen {
                visible.push(Rc::clone(record));
            } else {
                hidden.push(Rc::clone(record));
            }
        }
        let result = match observe(node, &domain, &visible, &hidden, &table, &bridged) {
            Ok(result) => result,
            Err(exc) => {
                if !exc.is_validation() || !node.debug_off() {
                    return Err(exc);
                }
                // A debug observer the debug level turns off is never launched: its selection faults are warnings.
                LOGGER.warning(exc.to_string());
                let observer = observer_definition(node)?;
                let mut result = ObservationResult::new(node.path(), observer.mode.clone());
                result.warnings.push(exc.to_string());
                deliver(node, &observer, &[], None, ParameterType::Default, None, &mut result)?;
                result
            }
        };
        results.push(result.record());
    }

    if system_config
        .domain_bridges
        .as_ref()
        .is_some_and(|bridges| !bridges.is_empty())
    {
        apply_bridge_names(root)?;
    }
    Ok(results)
}

/// Debug outputs a `${debug [output ...]}` parameter of their node switches, which publish nothing at debug
/// level off.
fn silent_outputs(root: &Instance) -> HashSet<usize> {
    let mut silent = HashSet::new();
    for node in root.iter_tree() {
        if !node.is_node() {
            continue;
        }
        let outputs = node.link_manager().out_ports();
        for parameter in node.parameter_manager().get_all_parameters() {
            let Value::Str(text) = &parameter.value else {
                continue;
            };
            for captures in debug_pattern().captures_iter(text) {
                let mut names = split_whitespace(captures.get(1).map_or("", |group| group.as_str()));
                if names.is_empty() {
                    names = outputs
                        .iter()
                        .filter(|(_, port)| port.is_debug())
                        .map(|(name, _)| name.clone())
                        .collect();
                }
                silent.extend(names.iter().filter_map(|name| outputs.get(name)).map(Port::id));
            }
        }
    }
    silent
}

/// A debug output a `${debug}` parameter switches is visible above debug level off. A topic of another domain
/// is visible across a bridge; a debug output, or any to a debug observer, only at debug level full.
///
/// A topic of a domain no bridge joins stays visible, so selecting it is reported.
fn is_visible(
    record: &Rc<TopicRecord>,
    domain: &str,
    bridged: &HashSet<Vec<String>>,
    level: &str,
    table: &TopicTable,
    silent: &HashSet<usize>,
    debug: bool,
) -> Result<bool> {
    let port = table.port(record)?;
    let is_debug = port.is_debug();
    if silent.contains(&port.id()) {
        return Ok(false);
    }
    if record.domain.is_empty() || domain.is_empty() || record.domain == domain {
        return Ok(true);
    }
    if !bridged.contains(&domain_set(&[record.domain.as_str(), domain])) {
        return Ok(true);
    }
    Ok(level == "full" || !(debug || is_debug))
}

/// Why the debug level hides the topics `hidden` from `node`.
fn hidden_reason(node: &Instance, hidden: &[Rc<TopicRecord>]) -> String {
    let names: BTreeSet<&str> = hidden.iter().map(|record| record.topic.as_str()).collect();
    let names = pyfmt::str_list_repr(&names.into_iter().collect::<Vec<&str>>());
    if node.debug_level() == "off" {
        return format!("; at debug level 'off', ${{debug}} parameters turn off the debug outputs {names}");
    }
    format!("; {names} cross a domain bridge to it at debug level 'full' only")
}

/// The export record of a selected topic: its name, its message type and the ports publishing it.
fn topic_entry(name: &str, message_type: &str, publishers: &[Rc<TopicRecord>], table: &TopicTable) -> Result<Value> {
    let mut paths = Vec::new();
    for publisher in publishers {
        paths.push(table.port(publisher)?.port_path());
    }
    paths.sort_unstable();
    let mut entry = Map::new();
    entry.insert("topic", name);
    entry.insert("message_type", message_type);
    entry.insert("publishers", Value::List(paths.into_iter().map(Value::Str).collect()));
    Ok(Value::Map(entry))
}

fn observe(
    node: &Instance,
    domain: &str,
    records: &[Rc<TopicRecord>],
    hidden: &[Rc<TopicRecord>],
    table: &TopicTable,
    bridged: &HashSet<Vec<String>>,
) -> Result<ObservationResult> {
    let observer = observer_definition(node)?;
    let node_path = node.path();
    let mut result = ObservationResult::new(node_path.clone(), observer.mode.clone());
    let own_domain = Some(domain).filter(|domain| !domain.is_empty());
    let Some(record) = node.observation() else {
        let source = delivery_source(node, &observer)?;
        if given_by_values(node, &observer) {
            // A subsystem of a built system takes the values its selection resolved to.
            LOGGER.info(format!(
                "Observer node '{node_path}' has no selection; parameter sets give its delivery parameters"
            ));
            wire_values(node, &observer, domain, records, table, &mut result)?;
            return Ok(result);
        }
        if observer.mode == "single" {
            let mut error = Error::validation(format!(
                "[E_OBSERVATION_MISSING] Observer node '{node_path}' observes a single topic and no parameter set \
                 gives it a selection{}",
                format_source(Some(&source))
            ));
            error.source = Some(source);
            return Err(error);
        }
        let message = format!(
            "Observer node '{node_path}' has no selection; it observes no topic{}",
            format_source(Some(&source))
        );
        LOGGER.warning(message.clone());
        result.warnings.push(message);
        deliver(node, &observer, &[], None, ParameterType::Default, None, &mut result)?;
        return Ok(result);
    };

    let record_source = record.source();
    let fail = |message: String| -> Box<Error> {
        let mut error = Error::validation(message);
        error.source = Some(record_source.clone());
        error
    };
    result.parameter_set = Some(record.parameter_set.clone());
    result.priority = Some(parameter_type_to_str(Some(record.priority)));
    result.source = Some(source_record(Some(&record_source)));
    let all_records: Vec<Rc<TopicRecord>> = records.iter().chain(hidden).cloned().collect();
    unnamed_reference_error(&record.selector, records, own_domain)?;
    unnamed_reference_error(&record.selector, &all_records, own_domain)?;
    let selection = evaluate(&record.selector, records, own_domain);
    let whole = evaluate(&record.selector, &all_records, own_domain);
    for atom in &whole.unmatched {
        let message = format!(
            "Selection of '{node_path}' in '{}': '{}' matches no topic{}",
            record.parameter_set,
            atom.describe(),
            format_source(Some(&record.source_of(atom.path())))
        );
        LOGGER.warning(message.clone());
        result.warnings.push(message);
    }
    let shown: HashSet<*const TopicRecord> = selection.records.iter().map(Rc::as_ptr).collect();
    let hidden_matches: Vec<Rc<TopicRecord>> = whole
        .records
        .iter()
        .filter(|matched| !shown.contains(&Rc::as_ptr(matched)))
        .cloned()
        .collect();
    let reason = if hidden_matches.is_empty() {
        String::new()
    } else {
        hidden_reason(node, &hidden_matches)
    };
    if !hidden_matches.is_empty() && !selection.records.is_empty() {
        let message = format!(
            "Selection of '{node_path}' in '{}' leaves out topics{reason}",
            record.parameter_set
        );
        LOGGER.warning(message.clone());
        result.warnings.push(message);
    }

    let grouped = topics_by_name(&selection.records, own_domain);
    if grouped.is_empty() {
        let message = format!(
            "[E_OBSERVATION_EMPTY] Selection of '{node_path}' in '{}' matches no topic{reason}{}",
            record.parameter_set,
            format_source(Some(&record_source))
        );
        // A multiple observer whose topics the debug level hides runs with none.
        let optional = record.expect.as_str() == Some("optional");
        if !optional && (hidden_matches.is_empty() || observer.mode != "multiple") {
            return Err(fail(message));
        }
        LOGGER.warning(message.clone());
        result.warnings.push(message);
    }

    for matched in &selection.records {
        if !matched.domain.is_empty()
            && !domain.is_empty()
            && matched.domain != domain
            && !bridged.contains(&domain_set(&[matched.domain.as_str(), domain]))
        {
            return Err(fail(format!(
                "[E_OBSERVATION_DOMAIN] Selection of '{node_path}' in '{}' matches '{}' of the communication domain \
                 '{}'; the observer runs in '{domain}', and no domain bridge joins '{}' and '{domain}'{}",
                record.parameter_set,
                matched.topic,
                matched.domain,
                matched.domain,
                format_source(Some(&record_source))
            )));
        }
    }

    if observer.mode == "single" && grouped.len() != 1 {
        if grouped.len() > 1 {
            let names: Vec<&String> = grouped.keys().collect();
            return Err(fail(format!(
                "[E_OBSERVATION_SINGLE] Selection of '{node_path}' in '{}' matches {} topics {}; a single observer \
                 takes one{}",
                record.parameter_set,
                grouped.len(),
                pyfmt::str_list_repr(&names),
                format_source(Some(&record_source))
            )));
        }
        return Err(fail(format!(
            "[E_OBSERVATION_SINGLE] Selection of '{node_path}' in '{}' matches no topic; a single observer takes \
             one{}",
            record.parameter_set,
            format_source(Some(&record_source))
        )));
    }

    let mut topics = Vec::new();
    for (name, publishers) in &grouped {
        let types: BTreeSet<&str> = publishers.iter().map(|p| p.message_type.as_str()).collect();
        let types: Vec<&str> = types.into_iter().collect();
        if types.len() > 1 {
            return Err(fail(format!(
                "[E_OBSERVATION_TYPE] Topic '{name}' selected for '{node_path}' is published with the message types \
                 {}{}",
                pyfmt::str_list_repr(&types),
                format_source(Some(&record_source))
            )));
        }
        topics.push(topic_entry(
            name,
            types.first().copied().unwrap_or_default(),
            publishers,
            table,
        )?);
    }
    result.topics = topics.clone();

    let delivered = deliver(
        node,
        &observer,
        &topics,
        Some(&record),
        record.priority,
        Some(&record_source),
        &mut result,
    )?;
    if delivered {
        if !node.debug_off() {
            wire(node, &grouped, table)?;
        }
    } else {
        wire_values(node, &observer, domain, records, table, &mut result)?;
    }
    Ok(result)
}

/// Whether a parameter set gives every delivery parameter of the observer a value.
fn given_by_values(node: &Instance, observer: &ObserverDefinition) -> bool {
    let given: HashSet<String> = node
        .parameter_manager()
        .get_all_parameters()
        .into_iter()
        .filter(|p| p.parameter_type.value() > ParameterType::Default.value())
        .map(|p| p.name)
        .collect();
    observer
        .param_values
        .iter()
        .all(|definition| given.contains(&definition.name))
}

/// Location of the first delivery parameter in the node design.
fn delivery_source(node: &Instance, observer: &ObserverDefinition) -> Result<SourceLocation> {
    let Some(configuration) = node.configuration() else {
        return Err(Error::unexpected_class(
            "AttributeError",
            "'NoneType' object has no attribute 'param_values'",
        ));
    };
    let first = observer
        .param_values
        .first()
        .ok_or_else(|| Error::unexpected_class("IndexError", "list index out of range"))?;
    let idx = configuration
        .as_node()
        .and_then(|node_config| node_config.param_values.as_ref())
        .and_then(|definitions| definitions.iter().position(|d| d.name == first.name));
    let yaml_path = idx.map(|idx| format!("/param_values/{idx}"));
    Ok(source_from_config(&configuration, yaml_path.as_deref()))
}

/// One observation input per topic name, fed by every publisher of the name.
fn wire(node: &Instance, grouped: &IndexMap<String, Vec<Rc<TopicRecord>>>, table: &TopicTable) -> Result<()> {
    for (name, publishers) in grouped {
        let port_name = format!("observed{}", name.replace('/', "."));
        let first = publishers
            .first()
            .ok_or_else(|| Error::unexpected_class("IndexError", "list index out of range"))?;
        let in_port = InPort::new(
            &port_name,
            Some(first.message_type.as_str()),
            node.resolved_path(),
            None,
            Some("subscriber"),
        )?;
        in_port.set_observed(true);
        let mut out_ports = Vec::new();
        for publisher in publishers {
            out_ports.push(table.port(publisher)?.clone());
        }
        in_port.set_debug(Some(node.debug() || out_ports.iter().all(Port::is_debug)));
        in_port.set_servers(&out_ports)?;
        for out_port in &out_ports {
            for chained in out_port.get_chain_list() {
                chained.set_users(std::slice::from_ref(&in_port))?;
            }
        }
        node.link_manager().insert_in_port(&port_name, in_port);
    }
    Ok(())
}

/// Wire the topics a parameter value names in place of a selection, those the build publishes.
fn wire_values(
    node: &Instance,
    observer: &ObserverDefinition,
    domain: &str,
    records: &[Rc<TopicRecord>],
    table: &TopicTable,
    result: &mut ObservationResult,
) -> Result<()> {
    let Some(definition) = observer.param_values.iter().find(|d| delivers_topics(d)) else {
        return Ok(());
    };
    if node.debug_off() {
        return Ok(());
    }
    let current = node
        .parameter_manager()
        .get_all_parameters()
        .into_iter()
        .find(|p| p.name == definition.name);
    let names: Vec<Value> = match current.map(|current| current.value) {
        Some(Value::Str(name)) => vec![Value::Str(name)],
        Some(Value::List(names)) => names,
        _ => Vec::new(),
    };
    let published = topics_by_name(records, Some(domain).filter(|domain| !domain.is_empty()));
    let mut grouped = IndexMap::new();
    for name in &names {
        let Some(name) = name.as_str() else {
            continue;
        };
        let Some(publishers) = published.get(name).filter(|publishers| !publishers.is_empty()) else {
            continue;
        };
        let types: BTreeSet<&str> = publishers.iter().map(|p| p.message_type.as_str()).collect();
        let types: Vec<&str> = types.into_iter().collect();
        if types.len() > 1 {
            let message = format!(
                "Topic '{name}' of '{}' is published with the message types {}; it is not wired",
                node.path(),
                pyfmt::str_list_repr(&types)
            );
            LOGGER.warning(message.clone());
            result.warnings.push(message);
            continue;
        }
        grouped.insert(name.to_string(), publishers.clone());
        result.topics.push(topic_entry(
            name,
            types.first().copied().unwrap_or_default(),
            publishers,
            table,
        )?);
    }
    wire(node, &grouped, table)
}

/// Whether a delivery parameter names the topics the node subscribes: its whole value is the topic name(s).
fn delivers_topics(definition: &ParameterValueDefinition) -> bool {
    let value = definition.value.as_str().map(pyfmt::strip).unwrap_or_default();
    OBSERVED_TOPIC_KEYS
        .iter()
        .any(|key| value == format!("${{observed {key}}}"))
}

/// Set the delivery parameters of the observer at `priority`; false when the selection is dropped.
///
/// A parameter set value at the priority of the selection or higher overrides its delivery parameter. A value
/// overriding the parameter naming the subscribed topics drops the selection: the node reads the topics the
/// value names.
fn deliver(
    node: &Instance,
    observer: &ObserverDefinition,
    topics: &[Value],
    record: Option<&ObservationRecord>,
    priority: ParameterType,
    source: Option<&SourceLocation>,
    result: &mut ObservationResult,
) -> Result<bool> {
    let manager = node.parameter_manager();
    let mut overrides: IndexMap<String, Parameter> = IndexMap::new();
    if record.is_some() {
        let parameters = manager.get_all_parameters();
        for definition in &observer.param_values {
            let current = parameters.iter().find(|p| p.name == definition.name);
            if let Some(current) = current.filter(|current| current.parameter_type.value() >= priority.value()) {
                overrides.insert(definition.name.clone(), current.clone());
            }
        }
    }
    let topic_override = observer
        .param_values
        .iter()
        .find(|d| overrides.contains_key(&d.name) && delivers_topics(d))
        .and_then(|d| overrides.get(&d.name));
    if let (Some(current), Some(record)) = (topic_override, record) {
        let message = format!(
            "Selection of '{}' in '{}' is dropped: parameter '{}' takes the value {} at priority {}{}",
            node.path(),
            record.parameter_set,
            current.name,
            current.value.py_repr(),
            current.parameter_type.name(),
            format_source(current.source.as_ref())
        );
        LOGGER.warning(message.clone());
        result.warnings.push(message);
        result.dropped = true;
        result.topics = Vec::new();
        return Ok(false);
    }

    let mut delivered = Vec::new();
    for definition in &observer.param_values {
        if let Some(current) = overrides.get(&definition.name) {
            LOGGER.info(format!(
                "Delivery parameter '{}' of '{}' takes the value {} at priority {}{}",
                definition.name,
                node.path(),
                current.value.py_repr(),
                current.parameter_type.name(),
                format_source(current.source.as_ref())
            ));
            let mut entry = Map::new();
            entry.insert("name", definition.name.clone());
            entry.insert("value", current.value.clone());
            entry.insert("overridden", true);
            result.parameters.push(Value::Map(entry));
            continue;
        }
        let value = render(&definition.value, topics);
        let data_type = match definition.r#type.as_deref().filter(|data_type| !data_type.is_empty()) {
            Some(data_type) => data_type.to_string(),
            None if value.is_list() => "string_array".to_string(),
            None => "string".to_string(),
        };
        manager.with_parameters_mut(|parameters| {
            parameters.set_parameter(
                &definition.name,
                value.clone(),
                &Value::from(data_type.as_str()),
                None,
                true,
                priority,
                source.cloned(),
            );
        });
        let mut entry = Map::new();
        entry.insert("name", definition.name.clone());
        entry.insert("value", value.clone());
        result.parameters.push(Value::Map(entry));
        let mut given = Map::new();
        given.insert("name", definition.name.clone());
        given.insert("type", data_type);
        given.insert("value", value);
        delivered.push(Value::Map(given));
    }
    if let Some(record) = record {
        let mut delivery = Map::new();
        delivery.insert("parameter_set", record.parameter_set.clone());
        delivery.insert("yaml_path", record.yaml_path.clone());
        delivery.insert("param_values", Value::List(delivered));
        node.set_observation_delivery(Some(Value::Map(delivery)));
    }
    Ok(true)
}

/// Value of a delivery parameter: `${observed topic_list|message_type_list}` the lists, `${observed
/// topic|message_type}` the one.
fn render(template: &Value, topics: &[Value]) -> Value {
    let Value::Str(template) = template else {
        return template.clone();
    };
    let listed = |key: &str| -> Value {
        Value::List(
            topics
                .iter()
                .map(|topic| topic.get(key).cloned().unwrap_or(Value::Null))
                .collect(),
        )
    };
    if pyfmt::strip(template) == "${observed topic_list}" {
        return listed("topic");
    }
    if pyfmt::strip(template) == "${observed message_type_list}" {
        return listed("message_type");
    }

    let substituted = observed_pattern().replace_all(template, |captures: &Captures| {
        let key = pyfmt::strip(captures.get(1).map_or("", |group| group.as_str()));
        let Some(first) = topics.first() else {
            return String::new();
        };
        let field = if key == "topic" { "topic" } else { "message_type" };
        first.get_str(field).unwrap_or_default().to_string()
    });
    Value::Str(substituted.into_owned())
}
