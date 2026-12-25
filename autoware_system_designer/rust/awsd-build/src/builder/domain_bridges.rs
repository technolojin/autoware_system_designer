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

//! Domain bridges of a system: the generated bridge processes and the connections each one carries.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use awsd_base::{pyfmt, yaml, Error, Logger, Map, Result, Value};
use awsd_model::model::config::{DomainBridge, SystemConfig};
use awsd_model::model::domain::SERVICE_ROLES;
use awsd_model::model::execution::{LaunchConfig, LaunchState};
use awsd_model::model::fields;
use awsd_model::model::ports::Port;
use awsd_schema::system_checks::domain_bridge_issues;
use indexmap::{IndexMap, IndexSet};

use crate::builder::compute_units::{declared_records, raise_first_issue};
use crate::builder::config::launch_manager::LaunchManager;
use crate::builder::instances::instances::Instance;

static LOGGER: Logger = Logger::new("autoware_system_designer.builder.domain_bridges");

/// The domain bridge types file, as a message names it.
pub const DOMAIN_BRIDGE_TYPES_FILE: &str = "config/domain_bridge_types.yaml";

const DOMAIN_BRIDGE_TYPES: &str = include_str!("../../../../autoware_system_designer/config/domain_bridge_types.yaml");

/// QoS policies a bridge needs to take a topic without its publisher, their values from the weakest on.
const QOS_POLICIES: [(&str, [&str; 2]); 2] = [
    ("reliability", ["best_effort", "reliable"]),
    ("durability", ["volatile", "transient_local"]),
];

/// History depth a bridge keeps of a topic whose qos names none.
const BRIDGE_DEPTH: i64 = 10;

/// Keys of a domain bridge type: its process and the far-side naming rule of topics and services.
const TYPE_KEYS: [&str; 4] = ["package", "executable", "topic_name", "service_name"];

/// What the declared bridges of a built tree carry: export records, and the defects of a strict build.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DomainBridgeCarriage {
    pub records: Vec<Value>,
    pub issues: Vec<String>,
}

/// Bridge process spec of each domain bridge type, as declared in the domain bridge types file.
pub fn domain_bridge_types() -> Result<&'static Map> {
    static TYPES: OnceLock<std::result::Result<Map, String>> = OnceLock::new();
    let types = TYPES.get_or_init(|| {
        let types = match yaml::load(DOMAIN_BRIDGE_TYPES, yaml::Flavor::Safe) {
            Ok(Value::Map(types)) => types,
            Ok(_) => Map::new(),
            Err(error) => return Err(error.to_string()),
        };
        for (type_name, spec) in types.iter() {
            let complete = spec.is_map() && TYPE_KEYS.iter().all(|key| spec.get(key).is_some_and(Value::truthy));
            if !complete {
                return Err(format!(
                    "Domain bridge type '{}' in {DOMAIN_BRIDGE_TYPES_FILE} needs {}",
                    type_name.py_str(),
                    TYPE_KEYS.join(", ")
                ));
            }
        }
        Ok(types)
    });
    types.as_ref().map_err(|message| Error::validation(message.clone()))
}

/// Spec of the type of a bridge.
fn type_spec(bridge: &DomainBridge) -> Result<&'static Value> {
    domain_bridge_types()?
        .get(&bridge.r#type)
        .ok_or_else(|| Error::unexpected_class("KeyError", pyfmt::str_repr(&bridge.r#type)))
}

/// File name of a bridge's generated configuration, inside the mode's bridge configuration directory.
pub fn domain_bridge_config_file(bridge_name: &str) -> String {
    format!("{bridge_name}.yaml")
}

/// Communication domains of a resolved system: where each compute unit runs and which bridge joins which
/// domains.
#[derive(Clone, Debug, Default)]
pub struct DomainTopology {
    /// Communication domain of each compute unit; None for a unit in no domain.
    pub unit_domains: IndexMap<String, Option<String>>,
    pub ids: IndexMap<String, Option<i64>>,
    pub prefixes: IndexMap<String, Option<String>>,
    pub bridges: Vec<DomainBridge>,
}

impl DomainTopology {
    pub fn of(system_config: &SystemConfig) -> DomainTopology {
        let domains = system_config.communication_domains.as_deref().unwrap_or(&[]);
        DomainTopology {
            unit_domains: system_config
                .compute_units
                .iter()
                .flatten()
                .map(|unit| (unit.name.clone(), unit.communication_domain.clone()))
                .collect(),
            ids: domains.iter().map(|domain| (domain.name.clone(), domain.id)).collect(),
            prefixes: domains
                .iter()
                .map(|domain| (domain.name.clone(), domain.prefix.clone()))
                .collect(),
            bridges: system_config.domain_bridges.clone().unwrap_or_default(),
        }
    }

    /// Topology of the system an instance is the root of; an empty one for any other instance.
    fn of_instance(instance: &Instance) -> DomainTopology {
        instance
            .configuration()
            .and_then(|configuration| configuration.as_system().map(DomainTopology::of))
            .unwrap_or_default()
    }

    /// Communication domain an instance runs in, by its compute unit.
    pub fn domain_of(&self, instance: &Instance) -> Option<String> {
        domain_of_unit(&self.unit_domains, instance)
    }

    /// Bridge joining two different domains; None for one domain or an unbridged pair.
    pub fn bridge_between(&self, source: Option<&str>, target: Option<&str>) -> Option<&DomainBridge> {
        if source == target {
            return None;
        }
        let (source, target) = (source?, target?);
        self.bridges.iter().find(|bridge| {
            bridge.domains.iter().all(|domain| domain == source || domain == target)
                && bridge.domains.iter().any(|domain| domain == source)
                && bridge.domains.iter().any(|domain| domain == target)
        })
    }

    /// Name a bridge declares for a topic or service of `origin` on its far side.
    pub fn far_name(&self, bridge: &DomainBridge, origin: &str, name: &str) -> Option<String> {
        bridge.far_names().get(&(origin.to_string(), name.to_string())).cloned()
    }
}

fn domain_of_unit(unit_domains: &IndexMap<String, Option<String>>, instance: &Instance) -> Option<String> {
    instance
        .compute_unit()
        .and_then(|unit| unit_domains.get(&unit).cloned())
        .flatten()
}

/// `template.format(prefix=..., prefix_name=..., name=...)`.
fn format_name(template: &str, prefix: &str, prefix_name: &str, name: &str) -> Result<String> {
    let mut result = String::new();
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                result.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                result.push('}');
            }
            '{' => {
                let mut field = String::new();
                let mut closed = false;
                for c in chars.by_ref() {
                    if c == '}' {
                        closed = true;
                        break;
                    }
                    field.push(c);
                }
                if !closed {
                    return Err(Error::unexpected_class(
                        "ValueError",
                        "expected '}' before end of string",
                    ));
                }
                match field.as_str() {
                    "prefix" => result.push_str(prefix),
                    "prefix_name" => result.push_str(prefix_name),
                    "name" => result.push_str(name),
                    other => return Err(Error::unexpected_class("KeyError", pyfmt::str_repr(other))),
                }
            }
            '}' => {
                return Err(Error::unexpected_class(
                    "ValueError",
                    "Single '}' encountered in format string",
                ))
            }
            other => result.push(other),
        }
    }
    Ok(result)
}

/// Name a topic or service of one domain takes in another, by the naming rule of the bridge's type.
pub fn far_side_name(bridge: &DomainBridge, name: &str, origin_prefix: &str, is_service: bool) -> Result<String> {
    let spec = type_spec(bridge)?;
    let template = fields::item(spec, if is_service { "service_name" } else { "topic_name" })?;
    format_name(
        &template.py_str(),
        origin_prefix,
        origin_prefix.trim_start_matches('/'),
        name,
    )
}

/// Place every instance in the communication domain of its compute unit.
pub fn scope_instances_by_domain(instance: &Instance) {
    let topology = DomainTopology::of_instance(instance);
    for inst in instance.iter_tree() {
        inst.set_communication_domain(&topology.domain_of(&inst).unwrap_or_default());
    }
}

/// Names a bridged input is reached under: per name, one publishing port and its domain.
type Arrivals = IndexMap<usize, (Port, IndexMap<String, (Port, Option<String>)>)>;

/// Give each subscriber and client fed across a bridge the name its bridge exposes in its domain.
///
/// The stages run in order: the node inputs take their names, each is checked to be reached under one name, and
/// a module input then names what its node inputs receive, in the module's domain.
pub fn apply_bridge_names(instance: &Instance) -> Result<()> {
    let topology = DomainTopology::of_instance(instance);
    if topology.bridges.is_empty() {
        return Ok(());
    }
    let arrivals = name_bridged_node_inputs(instance, &topology)?;
    check_one_name_per_input(&arrivals)?;
    bridge_interface_inputs(instance);
    Ok(())
}

/// Whether two ports are the server and the client of a service.
fn is_service_pair(out_port: &Port, in_port: &Port) -> bool {
    let roles = [out_port.role(), in_port.role()];
    SERVICE_ROLES.iter().all(|role| roles.iter().any(|held| held == role))
        && roles.iter().all(|held| SERVICE_ROLES.contains(&held.as_str()))
}

/// Name each node input by the bridge its publisher crosses, and return the names every input is reached under.
///
/// A name the bridge shares keeps the publisher's; a renamed one takes its declared name; a global port keeps
/// its own.
fn name_bridged_node_inputs(instance: &Instance, topology: &DomainTopology) -> Result<Arrivals> {
    let mut arrivals: Arrivals = IndexMap::new();
    for (out_port, publisher, in_port, subscriber) in node_connections(instance) {
        let source = topology.domain_of(&publisher);
        let target = topology.domain_of(&subscriber);
        if in_port.is_global() || !bridged_at_debug_level(instance, &out_port, &in_port) {
            continue;
        }
        let mut name = out_port.get_topic();
        if let Some(bridge) = topology.bridge_between(source.as_deref(), target.as_deref()) {
            if !bridge.shared_names.contains(&name) {
                let origin = source.as_deref().unwrap_or_default();
                name = match topology.far_name(bridge, origin, &name).filter(|far| !far.is_empty()) {
                    Some(far_name) => far_name,
                    None => {
                        let prefix = topology
                            .prefixes
                            .get(origin)
                            .ok_or_else(|| Error::unexpected_class("KeyError", pyfmt::str_repr(origin)))?
                            .as_deref()
                            .ok_or_else(|| {
                                Error::unexpected_class("AttributeError", "'NoneType' object has no attribute 'lstrip'")
                            })?;
                        far_side_name(bridge, &name, prefix, is_service_pair(&out_port, &in_port))?
                    }
                };
                in_port.set_bridged_topic(name.trim_start_matches('/').split('/').map(str::to_string).collect());
            }
        }
        arrivals
            .entry(in_port.id())
            .or_insert_with(|| (in_port.clone(), IndexMap::new()))
            .1
            .entry(name)
            .or_insert((out_port, source));
    }
    Ok(arrivals)
}

/// Every publisher of a port reaches it under one name, whichever domain it runs in.
fn check_one_name_per_input(arrivals: &Arrivals) -> Result<()> {
    for (in_port, names) in arrivals.values() {
        let domains: HashSet<&Option<String>> = names.values().map(|(_, domain)| domain).collect();
        if names.len() > 1 && domains.len() > 1 {
            let mut sorted: Vec<(&String, &(Port, Option<String>))> = names.iter().collect();
            sorted.sort_by(|left, right| left.0.cmp(right.0));
            let listed = sorted
                .iter()
                .map(|(name, (port, domain))| {
                    format!(
                        "\n  {} in '{}' as '{name}'",
                        port.port_path(),
                        domain.as_deref().unwrap_or("None")
                    )
                })
                .collect::<Vec<String>>()
                .concat();
            return Err(Error::validation(format!(
                "[E_TOPIC_CONFLICT] {} '{}' is reached under {} names across communication domains, and a port \
                 takes one topic:{listed}\nShare the name on the bridge, or connect publishers of one domain.",
                in_port.role(),
                in_port.port_path(),
                names.len()
            )));
        }
    }
    Ok(())
}

/// Give a module input the topic its node inputs receive when a bridge renames it for all of them.
fn bridge_interface_inputs(instance: &Instance) {
    for inst in instance.iter_tree() {
        if &inst == instance || inst.is_node() {
            continue;
        }
        for in_port in inst.link_manager().get_all_in_ports() {
            if !in_port.is_interface() || in_port.servers().is_empty() {
                continue;
            }
            let leaves = in_port.get_reference_list();
            if !leaves.iter().any(|leaf| !leaf.bridged_topic().is_empty()) {
                continue;
            }
            let topics: IndexSet<Vec<String>> = leaves.iter().map(Port::topic).collect();
            if topics.len() == 1 {
                if let Some(topic) = topics.into_iter().next() {
                    in_port.set_bridged_topic(topic);
                }
            }
        }
    }
}

/// Each declared bridge is of a known type, runs on an onboard unit and joins two declared domains alone.
///
/// Both domains carry an identifier: the bridge process enters them by it, whatever environment it runs in.
/// Runs on the resolved config, like the communication domain check.
pub fn check_domain_bridges(system_config: &SystemConfig) -> Result<()> {
    let Some(bridges) = system_config
        .domain_bridges
        .as_deref()
        .filter(|bridges| !bridges.is_empty())
    else {
        return Ok(());
    };
    let bridge_types: Vec<String> = domain_bridge_types()?.keys().map(Value::py_str).collect();
    let issues = domain_bridge_issues(
        Some(&Value::List(declared_records(Some(bridges)))),
        Some(&Value::List(declared_records(
            system_config.communication_domains.as_deref(),
        ))),
        Some(&Value::List(declared_records(system_config.compute_units.as_deref()))),
        Some(&bridge_types),
    )?;
    raise_first_issue(system_config, &issues)
}

/// Add the process of each declared bridge to the system as a node of the bridge's compute unit.
///
/// `config_dir` is where the launched bridge finds its generated configuration.
pub fn apply_domain_bridges(instance: &Instance, config_dir: &str) -> Result<()> {
    let topology = DomainTopology::of_instance(instance);
    for bridge in &topology.bridges {
        if instance.has_child(&bridge.name) {
            return Err(Error::validation(format!(
                "Domain bridge name '{}' conflicts with existing system component name",
                bridge.name
            )));
        }
        let spec = type_spec(bridge)?;
        let bridge_instance = Instance::new::<&str>(&bridge.name, Some(&bridge.compute_unit), &[], instance.layer())?;
        bridge_instance.set_parent(instance);
        bridge_instance.set_entity_type("node");
        bridge_instance.set_domain_bridge(Some(bridge.name.clone()));
        bridge_instance.set_launch_manager(Some(LaunchManager::new(LaunchConfig {
            package_name: fields::item(spec, "package")?.py_str(),
            node_output: Value::from("both"),
            executable: fields::item(spec, "executable")?.clone(),
            args: Value::from(format!(
                "{}/{}",
                config_dir.trim_end_matches('/'),
                domain_bridge_config_file(&bridge.name)
            )),
            launch_time_args: true,
            launch_state: LaunchState::SingleNode,
            ..LaunchConfig::default()
        })));
        instance.insert_child(&bridge.name, bridge_instance);
        LOGGER.info(format!(
            "Created domain bridge '{}' (type={}, compute_unit={}, domains={})",
            bridge.name,
            bridge.r#type,
            bridge.compute_unit,
            pyfmt::str_list_repr(&bridge.domains)
        ));
    }
    Ok(())
}

/// The two domains of a crossing, whatever its direction.
fn domain_pair(left: &str, right: &str) -> Vec<String> {
    let mut pair = vec![left.to_string(), right.to_string()];
    pair.sort_unstable();
    pair.dedup();
    pair
}

/// The topics and services each declared bridge carries, and their direction, once the tree is linked.
///
/// A bridge carries a connection whose two ends run in its two domains: a topic from the publisher's domain to
/// the subscriber's, a service from the server's domain to the client's. A name a bridge writes into a domain is
/// never one it carries out of that domain. The defects leave a connection or a bridge dead at runtime: a
/// connection crossing domains no bridge joins, and a bridge joining a domain where no node runs. Defects and
/// the connections a bridge cannot carry are logged.
pub fn carry_domain_bridges(instance: &Instance) -> Result<DomainBridgeCarriage> {
    let mut carriage = DomainBridgeCarriage::default();
    let topology = DomainTopology::of_instance(instance);
    let bridges = &topology.bridges;
    let unit_domains = &topology.unit_domains;
    if !unit_domains
        .values()
        .any(|domain| domain.as_deref().is_some_and(|domain| !domain.is_empty()))
    {
        return Ok(carriage);
    }
    let ids = &topology.ids;
    let mut topics: IndexMap<String, IndexMap<(String, String), Map>> = bridges
        .iter()
        .map(|bridge| (bridge.name.clone(), IndexMap::new()))
        .collect();
    let mut services: IndexMap<String, IndexMap<String, Map>> = bridges
        .iter()
        .map(|bridge| (bridge.name.clone(), IndexMap::new()))
        .collect();
    let mut issues = Vec::new();

    let mut left_local = Vec::new();
    let mut held: HashSet<(Vec<String>, String, String)> = HashSet::new();
    for (out_port, publisher, in_port, subscriber) in node_connections(instance) {
        let (Some(source), Some(target)) = (topology.domain_of(&publisher), topology.domain_of(&subscriber)) else {
            continue;
        };
        if source == target {
            continue;
        }
        let connection = format!("'{}' -> '{}'", out_port.port_path(), in_port.port_path());
        if !bridged_at_debug_level(instance, &out_port, &in_port) {
            left_local.push(connection);
            held.insert((domain_pair(&source, &target), out_port.get_topic(), source));
            continue;
        }
        let crossing = format!("crosses the communication domains '{source}' -> '{target}'");
        let Some(bridge) = topology.bridge_between(Some(&source), Some(&target)) else {
            issues.push(format!(
                "Connection {connection} {crossing}, which no domain bridge joins"
            ));
            continue;
        };
        if is_service_pair(&out_port, &in_port) {
            let service = out_port.get_topic();
            let mut entry = Map::new();
            entry.insert("service", service.clone());
            entry.insert("message_type", out_port.msg_type());
            entry.insert("from", source.clone());
            entry.insert("to", target.clone());
            if in_port.get_topic() != service {
                entry.insert("far_name", in_port.get_topic());
            }
            let known = services
                .entry(bridge.name.clone())
                .or_default()
                .entry(service.clone())
                .or_insert(entry);
            mark_debug(known, &out_port, &in_port);
            let known_from = known.get_str("from").unwrap_or_default();
            if known_from != source {
                return Err(Error::validation(format!(
                    "Service '{service}' has servers in the communication domains '{source}' and '{known_from}'; \
                     domain bridge '{}' carries a service from one domain",
                    bridge.name
                )));
            }
            continue;
        }
        let topic = out_port.get_topic();
        let shared = bridge.shared_names.contains(&topic);
        let declared = topology.far_name(bridge, &source, &topic);
        let expected = if shared { Some(topic.clone()) } else { declared };
        if in_port.is_global() && Some(in_port.get_topic()) != expected {
            LOGGER.warning(format!(
                "Connection {connection} {crossing} on a topic of the subscriber's own; domain bridge '{}' carries \
                 it only as a shared name or a rename to the subscriber's topic",
                bridge.name
            ));
            continue;
        }
        let mut entry = Map::new();
        entry.insert("topic", topic.clone());
        entry.insert("message_type", out_port.msg_type());
        entry.insert("from", source.clone());
        entry.insert("to", target.clone());
        if !shared {
            entry.insert("far_name", in_port.get_topic());
        }
        let known = topics
            .entry(bridge.name.clone())
            .or_default()
            .entry((topic, source))
            .or_insert(entry);
        mark_debug(known, &out_port, &in_port);
    }

    carry_declared_renames(
        instance,
        bridges,
        unit_domains,
        &mut topics,
        &mut services,
        &held,
        &mut issues,
    )?;
    for bridge in bridges {
        if let Some(entries) = topics.get_mut(&bridge.name) {
            apply_declared_qos(instance, bridge, unit_domains, entries)?;
        }
    }
    let carried = topics
        .values_mut()
        .flat_map(IndexMap::values_mut)
        .chain(services.values_mut().flat_map(IndexMap::values_mut));
    for entry in carried {
        if matches!(entry.get("debug"), Some(Value::Bool(false))) {
            entry.remove("debug");
        }
    }
    for bridge in bridges {
        if let Some(entries) = topics.get(&bridge.name) {
            check_one_way(bridge, entries)?;
        }
    }

    let populated = populated_domains(instance, unit_domains);
    for bridge in bridges {
        for domain in &bridge.domains {
            if !populated.contains(&Some(domain.clone())) {
                issues.push(format!(
                    "Domain bridge '{}' joins the communication domain '{domain}', where no node runs",
                    bridge.name
                ));
            }
        }
        let mut domains = Vec::new();
        for domain in &bridge.domains {
            let id = ids
                .get(domain)
                .ok_or_else(|| Error::unexpected_class("KeyError", pyfmt::str_repr(domain)))?;
            let mut record = Map::new();
            record.insert("name", domain.clone());
            record.insert("id", *id);
            domains.push(Value::Map(record));
        }
        let node = instance
            .child(&bridge.name)
            .ok_or_else(|| Error::unexpected_class("KeyError", pyfmt::str_repr(&bridge.name)))?;
        let text = |entry: &Map, key: &str| entry.get_str(key).unwrap_or_default().to_string();
        let mut bridge_topics: Vec<&Map> = topics
            .get(&bridge.name)
            .into_iter()
            .flat_map(IndexMap::values)
            .collect();
        bridge_topics.sort_by_key(|entry| (text(entry, "topic"), text(entry, "from")));
        let mut bridge_services: Vec<&Map> = services
            .get(&bridge.name)
            .into_iter()
            .flat_map(IndexMap::values)
            .collect();
        bridge_services.sort_by_key(|entry| text(entry, "service"));
        let mut record = Map::new();
        record.insert("name", bridge.name.clone());
        record.insert("type", bridge.r#type.clone());
        record.insert("compute_unit", bridge.compute_unit.clone());
        record.insert("domains", Value::List(domains));
        record.insert("node", node.path());
        record.insert("config_file", domain_bridge_config_file(&bridge.name));
        record.insert(
            "topics",
            Value::List(bridge_topics.into_iter().cloned().map(Value::Map).collect()),
        );
        record.insert(
            "services",
            Value::List(bridge_services.into_iter().cloned().map(Value::Map).collect()),
        );
        carriage.records.push(Value::Map(record));
    }
    for issue in &issues {
        LOGGER.warning(issue.clone());
    }
    carriage.issues = issues;
    if !left_local.is_empty() {
        let listed = left_local
            .iter()
            .map(|connection| format!("\n  {connection}"))
            .collect::<Vec<String>>()
            .concat();
        LOGGER.info(format!(
            "Debug level '{}': no domain bridge carries {} debug connection(s):{listed}",
            instance.debug_level(),
            left_local.len()
        ));
    }
    Ok(carriage)
}

/// A bridge entry is debug when every connection it carries is a debug connection.
fn mark_debug(entry: &mut Map, out_port: &Port, in_port: &Port) {
    let debug = entry.get("debug").map_or(true, Value::truthy) && (out_port.is_debug() || in_port.is_debug());
    entry.insert("debug", debug);
}

/// Whether a bridge may carry a connection: one into debug inputs crosses domains at debug level full only.
fn bridged_at_debug_level(instance: &Instance, out_port: &Port, in_port: &Port) -> bool {
    instance.debug_level() == "full" || !(out_port.is_debug() || in_port.is_debug())
}

/// Connected node port pairs of the tree as (publishing port, its node, subscribing port, its node).
fn node_connections(instance: &Instance) -> Vec<(Port, Instance, Port, Instance)> {
    let nodes: Vec<Instance> = instance.iter_tree().into_iter().filter(Instance::is_node).collect();
    let mut owners: HashMap<usize, Instance> = HashMap::new();
    for node in &nodes {
        for port in node.link_manager().get_all_out_ports() {
            owners.insert(port.id(), node.clone());
        }
    }
    let mut connections = Vec::new();
    for node in &nodes {
        for in_port in node.link_manager().get_all_in_ports() {
            for server in in_port.servers() {
                for out_port in server.get_reference_list() {
                    if let Some(owner) = owners.get(&out_port.id()) {
                        connections.push((out_port, owner.clone(), in_port.clone(), node.clone()));
                    }
                }
            }
        }
    }
    connections
}

/// Communication domains holding a node of the tree, the bridge processes aside.
fn populated_domains(instance: &Instance, unit_domains: &IndexMap<String, Option<String>>) -> HashSet<Option<String>> {
    instance
        .iter_tree()
        .iter()
        .filter(|node| node.is_node() && node.domain_bridge().map_or(true, |bridge| bridge.is_empty()))
        .map(|node| domain_of_unit(unit_domains, node))
        .collect()
}

/// QoS a bridge takes a topic with from the QoS its publishers declare: per policy the weakest one, which
/// receives from every publisher, and a depth that holds the history of all of them, at least the bridge's
/// default. A single latched publisher keeps its own depth, so a late subscriber gets no older message.
///
/// None unless every publisher declares a reliability and a durability a bridge knows.
pub fn bridged_qos(declared: &[Value]) -> Result<Option<Value>> {
    if declared.is_empty() {
        return Ok(None);
    }
    let policy_of = |entry: &Value, policy: &str| -> Result<Value> {
        if entry.truthy() {
            Ok(fields::get_or_null(entry, policy)?.clone())
        } else {
            Ok(Value::Null)
        }
    };
    let mut qos = Map::new();
    let mut durability = "";
    for (policy, weakest_first) in QOS_POLICIES {
        let mut weakest = weakest_first.len();
        for entry in declared {
            let value = policy_of(entry, policy)?;
            let Some(rank) = value
                .as_str()
                .and_then(|value| weakest_first.iter().position(|known| *known == value))
            else {
                return Ok(None);
            };
            weakest = weakest.min(rank);
        }
        let Some(value) = weakest_first.get(weakest) else {
            return Ok(None);
        };
        if policy == "durability" {
            durability = value;
        }
        qos.insert(policy, *value);
    }
    let depths = declared
        .iter()
        .map(|entry| policy_of(entry, "depth"))
        .collect::<Result<Vec<Value>>>()?;
    if depths.len() > 1 || depths.first().is_some_and(|depth| !depth.is_null()) {
        let mut depth: i64 = 0;
        for declared_depth in &depths {
            depth = depth.saturating_add(match declared_depth {
                Value::Null => BRIDGE_DEPTH,
                Value::Int(depth) => *depth,
                Value::Bool(depth) => i64::from(*depth),
                other => {
                    return Err(Error::unexpected_class(
                        "TypeError",
                        format!(
                            "unsupported operand type(s) for +: 'int' and '{}'",
                            other.py_type_name()
                        ),
                    ))
                }
            });
        }
        let latched = declared.len() == 1 && durability == "transient_local";
        qos.insert("depth", if latched { depth } else { depth.max(BRIDGE_DEPTH) });
    }
    Ok(Some(Value::Map(qos)))
}

/// The depth a publisher of a bridged topic declares is a positive integer, the only one a bridge process reads.
fn check_declared_depth(port: &Port) -> Result<()> {
    let qos = port.qos();
    let depth = if qos.truthy() {
        fields::get_or_null(&qos, "depth")?.clone()
    } else {
        Value::Null
    };
    let positive = matches!(depth, Value::Int(depth) if depth >= 1);
    if !depth.is_null() && !positive {
        return Err(Error::validation(format!(
            "Publisher '{}' of the bridged topic '{}' declares the qos depth {}; a depth is a positive integer",
            port.port_path(),
            port.get_topic(),
            depth.py_repr()
        )));
    }
    Ok(())
}

/// Give each bridged topic the QoS its publishers declare; the topics without one are logged.
fn apply_declared_qos(
    instance: &Instance,
    bridge: &DomainBridge,
    unit_domains: &IndexMap<String, Option<String>>,
    entries: &mut IndexMap<(String, String), Map>,
) -> Result<()> {
    let mut publishers: HashMap<(Option<String>, String), Vec<Port>> = HashMap::new();
    for node in instance.iter_tree() {
        if !node.is_node() {
            continue;
        }
        for port in node.link_manager().get_all_out_ports() {
            if port.role() == "publisher" && !port.idle() {
                publishers
                    .entry((domain_of_unit(unit_domains, &node), port.get_topic()))
                    .or_default()
                    .push(port);
            }
        }
    }
    let mut undeclared = Vec::new();
    for entry in entries.values_mut() {
        let key = (
            entry.get_str("from").map(str::to_string),
            entry.get_str("topic").unwrap_or_default().to_string(),
        );
        let ports = publishers.get(&key).map(Vec::as_slice).unwrap_or(&[]);
        for port in ports {
            check_declared_depth(port)?;
        }
        let declared: Vec<Value> = ports.iter().map(Port::qos).collect();
        match bridged_qos(&declared)? {
            Some(qos) => {
                entry.insert("qos", qos);
            }
            None => undeclared.push(key.1),
        }
    }
    if !undeclared.is_empty() {
        undeclared.sort_unstable();
        let listed = undeclared
            .iter()
            .map(|topic| format!("\n  {topic}"))
            .collect::<Vec<String>>()
            .concat();
        LOGGER.info(format!(
            "Domain bridge '{}' bridges {} topic(s) once their publisher is found; not every publisher of them \
             declares the reliability and durability of its qos:{listed}",
            bridge.name,
            undeclared.len()
        ));
    }
    Ok(())
}

/// A bridge carries a topic in one direction, writes one topic under a name, and never out of a domain what it
/// writes into it.
fn check_one_way(bridge: &DomainBridge, entries: &IndexMap<(String, String), Map>) -> Result<()> {
    let text = |entry: &Map, key: &str| entry.get_str(key).unwrap_or_default().to_string();
    let mut origins: HashMap<String, String> = HashMap::new();
    let mut written: HashMap<(String, String), String> = HashMap::new();
    for entry in entries.values() {
        let (topic, from) = (text(entry, "topic"), text(entry, "from"));
        let origin = origins.entry(topic.clone()).or_insert_with(|| from.clone()).clone();
        if origin != from {
            return Err(Error::validation(format!(
                "Topic '{topic}' crosses domain bridge '{}' from both '{origin}' and '{from}'; a bridge carries a \
                 topic one way",
                bridge.name
            )));
        }
        let far_name = match entry.get_str("far_name") {
            Some(far_name) if !far_name.is_empty() => far_name.to_string(),
            _ => topic.clone(),
        };
        let to = text(entry, "to");
        let other = written
            .entry((to.clone(), far_name.clone()))
            .or_insert_with(|| topic.clone())
            .clone();
        if other != topic {
            return Err(Error::validation(format!(
                "Domain bridge '{}' writes both '{other}' and '{topic}' into '{to}' as '{far_name}'; a name carries \
                 one topic",
                bridge.name
            )));
        }
    }
    for entry in entries.values() {
        let (topic, from) = (text(entry, "topic"), text(entry, "from"));
        if let Some(echoed) = written.get(&(from.clone(), topic.clone())) {
            return Err(Error::validation(format!(
                "Domain bridge '{}' writes '{echoed}' into '{from}' as '{topic}' and carries '{topic}' out of \
                 '{from}' again; a bridge never echoes a topic",
                bridge.name
            )));
        }
    }
    Ok(())
}

/// Carry each declared rename no connection carries: the topic of a publisher, or the service of a server, in
/// its origin domain goes to the other domain under the declared name.
///
/// `held` lists the (bridge domains, name, origin domain) of debug connections the debug level keeps in their
/// domain; a rename of one of them is not carried.
fn carry_declared_renames(
    instance: &Instance,
    bridges: &[DomainBridge],
    unit_domains: &IndexMap<String, Option<String>>,
    topics: &mut IndexMap<String, IndexMap<(String, String), Map>>,
    services: &mut IndexMap<String, IndexMap<String, Map>>,
    held: &HashSet<(Vec<String>, String, String)>,
    issues: &mut Vec<String>,
) -> Result<()> {
    let mut sources: HashMap<(Option<String>, String), Port> = HashMap::new();
    for node in instance.iter_tree() {
        if !node.is_node() {
            continue;
        }
        let domain = domain_of_unit(unit_domains, &node);
        for port in node.link_manager().get_all_out_ports() {
            sources.entry((domain.clone(), port.get_topic())).or_insert(port);
        }
    }
    for bridge in bridges {
        for rename in &bridge.renames {
            let Some(target) = bridge.domains.iter().find(|domain| **domain != rename.origin) else {
                return Err(Error::unexpected_class("StopIteration", ""));
            };
            let topic_key = (rename.name.clone(), rename.origin.clone());
            let carried = topics
                .get(&bridge.name)
                .is_some_and(|carried| carried.contains_key(&topic_key))
                || services
                    .get(&bridge.name)
                    .is_some_and(|carried| carried.contains_key(&rename.name));
            if carried {
                continue;
            }
            let mut pair = bridge.domains.clone();
            pair.sort_unstable();
            pair.dedup();
            if held.contains(&(pair, rename.name.clone(), rename.origin.clone())) {
                continue;
            }
            let Some(port) = sources.get(&(Some(rename.origin.clone()), rename.name.clone())) else {
                issues.push(format!(
                    "Domain bridge '{}' renames '{}' from '{}', where no node publishes or serves it",
                    bridge.name, rename.name, rename.origin
                ));
                continue;
            };
            if !bridged_at_debug_level(instance, port, port) {
                continue;
            }
            let is_server = port.role() == "server";
            let mut entry = Map::new();
            entry.insert(if is_server { "service" } else { "topic" }, rename.name.clone());
            entry.insert("message_type", port.msg_type());
            entry.insert("from", rename.origin.clone());
            entry.insert("to", target.clone());
            entry.insert("far_name", rename.far_name.clone());
            if port.is_debug() {
                entry.insert("debug", true);
            }
            if is_server {
                services
                    .entry(bridge.name.clone())
                    .or_default()
                    .insert(rename.name.clone(), entry);
            } else {
                topics.entry(bridge.name.clone()).or_default().insert(topic_key, entry);
            }
        }
    }
    Ok(())
}
