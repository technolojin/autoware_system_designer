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

//! Paths over the wiring and the load the data flows of a system put on each connection.

use std::collections::{BTreeMap, VecDeque};

use awsd_base::{vmap, Map, Value};
use indexmap::{IndexMap, IndexSet};

use super::base::{EeResult, Node, DEFAULT_INTERFACE_TYPE, KIND_BUS, LOGGER};
use super::description::is_forwarding;
use super::pyops::{get, get_of, hashable, integer, lt, seq_or_empty, sorted_by, sum, true_divide, PyResult};
use super::resolve::{Host, Peripheral, Resolver};
use super::topic_flows::{node_paths, topic_flows_of, unit_of_port};

/// A chain of connections from a source interface to a reached one.
#[derive(Clone, Debug)]
pub(crate) struct Path {
    /// Ids of the connections, from the source.
    pub(crate) ids: Vec<String>,
    /// Per connection, its index with the device the data enters it from.
    pub(crate) hops: Vec<(usize, Value)>,
}

/// An interface a search has reached: the interface, the connection it was reached by and the hops to it.
type Reached = (Node, Option<usize>, Vec<(usize, Value)>);

/// The routes of one flow that carry data: the hops of each, the rate on it and the source that puts it out.
type Carrier<'h> = (&'h [(usize, Value)], i64, Node);

/// `a < b` of two pairs of values, as tuples compare.
fn pair_lt(a: &(Value, Value), b: &(Value, Value)) -> PyResult<bool> {
    if a.0 != b.0 {
        lt(&a.0, &b.0)
    } else if a.1 != b.1 {
        lt(&a.1, &b.1)
    } else {
        Ok(false)
    }
}

impl Resolver<'_> {
    /// Interfaces a frame arriving at an interface may leave by: itself, and every port of a forwarding device.
    fn exits<'n>(&'n self, node: &'n Node) -> Vec<&'n Node> {
        let forwards = self
            .devices
            .get(&node.0)
            .is_some_and(|device| is_forwarding(&device.role));
        if !forwards {
            return vec![node];
        }
        self.connections_of.keys().filter(|other| other.0 == node.0).collect()
    }

    /// Shortest chain of connections, of Ethernet only when set, from one of the source interfaces to an
    /// interface that satisfies reached.
    pub(crate) fn path(&self, sources: &[Node], reached: impl Fn(&Node) -> bool, ethernet_only: bool) -> Option<Path> {
        let mut queue: VecDeque<Reached> = sources
            .iter()
            .map(|source| (source.clone(), None, Vec::new()))
            .collect();
        // A set in Python, tested for membership only.
        let mut seen: IndexSet<Node> = sources.iter().cloned().collect();
        while let Some((node, via, hops)) = queue.pop_front() {
            for exit_node in self.exits(&node) {
                for index in self.connections_of.get(exit_node).map_or(&[][..], Vec::as_slice) {
                    let Some(connection) = self.connections.get(*index) else {
                        continue;
                    };
                    let carries = !ethernet_only || connection.r#type.as_str() == Some(DEFAULT_INTERFACE_TYPE);
                    if Some(*index) == via || !carries {
                        continue;
                    }
                    for target in &connection.endpoints {
                        if target == exit_node || seen.contains(target) {
                            continue;
                        }
                        seen.insert(target.clone());
                        let mut step = hops.clone();
                        step.push((*index, exit_node.0.clone()));
                        if reached(target) {
                            let ids = step.iter().filter_map(|(hop, _)| self.connections.get(*hop));
                            return Some(Path {
                                ids: ids.map(|connection| connection.id.clone()).collect(),
                                hops: step,
                            });
                        }
                        queue.push_back((target.clone(), Some(*index), step));
                    }
                }
            }
        }
        None
    }

    /// An interface that ends a path: one in a single connection, unlike a port wired on through its device.
    pub(crate) fn terminal(&self, node: &Node) -> bool {
        !node.1.is_null()
            && self
                .connections_of
                .get(node)
                .is_some_and(|connections| connections.len() == 1)
    }

    /// Connected interfaces of a device that carry topics, the preferred group first: those with a priority,
    /// highest first, or every interface of a device that sets none on any interface.
    fn topic_interfaces(&self, device: &Value) -> Vec<Vec<Node>> {
        let Some(record) = self.devices.get(device) else {
            return Vec::new();
        };
        let node_of = |name: &Value| (device.clone(), name.clone());
        let connected = || {
            let interfaces = record.interfaces.iter();
            interfaces.filter(|interface| self.connections_of.contains_key(&node_of(&interface.name)))
        };
        if record.interfaces.iter().all(|interface| interface.priority.is_none()) {
            return vec![connected().map(|interface| node_of(&interface.name)).collect()];
        }
        // A set in Python, sorted before it is read.
        let mut levels: Vec<i64> = connected().filter_map(|interface| interface.priority).collect();
        levels.sort_unstable_by(|a, b| b.cmp(a));
        levels.dedup();
        levels
            .into_iter()
            .map(|level| {
                connected()
                    .filter(|interface| interface.priority == Some(level))
                    .map(|interface| node_of(&interface.name))
                    .collect()
            })
            .collect()
    }

    /// Ethernet connections topic data takes from one device to another: none within a device, None when no
    /// path joins them. The path leaves by the sender's most preferred interfaces that reach an interface of the
    /// receiver carrying topics.
    fn route(&self, first: &Value, second: &Value) -> Option<Path> {
        if first == second {
            return Some(Path {
                ids: Vec::new(),
                hops: Vec::new(),
            });
        }
        if !self.wired() {
            return None;
        }
        let ends: IndexSet<Node> = self.topic_interfaces(second).into_iter().flatten().collect();
        let port = (second.clone(), Value::Null);
        self.topic_interfaces(first)
            .iter()
            .find_map(|sources| self.path(sources, |node| ends.contains(node) || *node == port, true))
    }

    /// A connection on a route with the side sending on it; a bus has no side.
    fn hop(&self, index: usize, sender: &Value) -> Option<Value> {
        let connection = self.connections.get(index)?;
        Some(vmap! {
            "connection" => connection.id.clone(),
            "from" => if connection.kind == KIND_BUS { Value::Null } else { sender.clone() },
        })
    }

    /// Per mode, the flows into and out of the compute units, one per peripheral and compute unit of its gateway
    /// nodes in the mode and one per ordered pair of units, and the load they put on each connection.
    ///
    /// A peripheral none of whose gateway nodes is in the mode is disconnected in it and carries no flow.
    ///
    /// A link carries each direction on its own, so its load is that of its busiest direction; a bus shares its
    /// capacity among all senders. The interface of a peripheral's device sends its rate once on a connection, to
    /// every unit that takes it from there.
    pub(crate) fn analyze(&self, peripherals: &[Peripheral], structures: &IndexMap<String, Value>) -> EeResult<Value> {
        let mut analysis = Map::new();
        for (mode, structure) in structures {
            let mut flows: Vec<Value> = Vec::new();
            let mut flow_ids: Vec<String> = Vec::new();
            let mut carriers: Vec<Vec<Carrier>> = Vec::new();
            let children = seq_or_empty(get_of(structure, "children")?)?;
            let unit_of = unit_of_port(&children)?;
            let present = node_paths(structure, IndexSet::new())?;
            let mut disconnected: Vec<Value> = Vec::new();
            for peripheral in peripherals {
                let mut by_unit: IndexMap<Value, Vec<&Host>> = IndexMap::new();
                for host in &peripheral.hosts {
                    by_unit.entry(Value::from(&host.compute_unit)).or_default().push(host);
                }
                // Gateway nodes of this mode on each unit; a peripheral naming no node feeds its component's
                // units. A gateway node on no compute unit carries no flow.
                let mut gateways: IndexMap<Value, Vec<String>> = IndexMap::new();
                let mut in_mode = false;
                for gateway in &peripheral.nodes {
                    let node = Value::from(&gateway.node);
                    if !present.contains(&node) {
                        continue;
                    }
                    in_mode = true;
                    let unit = unit_of.unit_of(&node)?;
                    if !unit.is_null() {
                        hashable(&unit)?;
                        gateways.entry(unit).or_default().push(gateway.node.clone());
                    }
                }
                if !peripheral.nodes.is_empty() && !in_mode {
                    disconnected.push(peripheral.name.clone());
                    continue;
                }
                let units: Vec<&Value> = if peripheral.nodes.is_empty() {
                    by_unit.keys().collect()
                } else {
                    gateways.keys().collect()
                };
                for unit in units {
                    let hosts = by_unit.get(unit).map_or(&[][..], Vec::as_slice);
                    let rates: Vec<i64> = hosts
                        .iter()
                        .filter(|host| host.data_rate.truthy())
                        .map(|host| integer(&host.data_rate))
                        .collect();
                    let routed = || hosts.iter().filter(|host| host.path.is_some());
                    let id = format!("f{}", flows.len());
                    let bitrate = if rates.is_empty() {
                        Value::Null
                    } else {
                        Value::Int(sum(rates.iter().copied())?)
                    };
                    flows.push(vmap! {
                        "id" => id.clone(),
                        "kind" => "peripheral",
                        "source" => vmap! {"kind" => "peripheral", "name" => peripheral.name.clone()},
                        "target" => vmap! {"kind" => "compute_unit", "name" => unit.clone()},
                        "nodes" => gateways.get(unit).cloned().unwrap_or_default(),
                        "bitrate" => bitrate,
                        "unrated" => i64::from(rates.is_empty()),
                        "routes" => Value::List(routed().map(|host| Value::from(host.path.clone())).collect()),
                        "route_rates" => Value::List(routed().map(|host| host.data_rate.clone()).collect()),
                    });
                    flow_ids.push(id);
                    let carrying = hosts.iter().filter_map(|host| {
                        let hops = host.hops.as_deref().filter(|hops| !hops.is_empty())?;
                        let source = (peripheral.device.clone(), host.peer_interface.clone());
                        host.data_rate
                            .truthy()
                            .then(|| (hops, integer(&host.data_rate), source))
                    });
                    carriers.push(carrying.collect());
                }
            }
            let topics_between = topic_flows_of(structure)?;
            let pairs = sorted_by(topics_between.iter().collect(), |a, b| pair_lt(a.0, b.0))?;
            for ((first, second), topics) in pairs {
                let device_of = |unit: &Value| {
                    let key = unit.as_str().and_then(|unit| self.environment_of.get(unit))?;
                    self.environments.get(key).map(|environment| &environment.device)
                };
                let (Some(first_device), Some(second_device)) = (device_of(first), device_of(second)) else {
                    continue;
                };
                let route = self.route(first_device, second_device);
                // The rate of a topic is known only from measurement, so no topic is rated and none loads a
                // connection.
                let id = format!("f{}", flows.len());
                let by_topic = sorted_by(topics.iter().collect(), |a, b| lt(get(a, "topic"), get(b, "topic")))?;
                let hops = route.iter().flat_map(|route| &route.hops);
                flows.push(vmap! {
                    "id" => id.clone(),
                    "kind" => "topics",
                    "source" => vmap! {"kind" => "compute_unit", "name" => first.clone()},
                    "target" => vmap! {"kind" => "compute_unit", "name" => second.clone()},
                    "topics" => Value::List(by_topic.into_iter().cloned().collect()),
                    "bitrate" => Value::Null,
                    "unrated" => topics.len(),
                    "routes" => Value::List(route.iter().map(|route| Value::from(route.ids.clone())).collect()),
                    "hops" => Value::List(hops.filter_map(|(index, sender)| self.hop(*index, sender)).collect()),
                    "local" => route.as_ref().is_some_and(|route| route.ids.is_empty()),
                });
                flow_ids.push(id);
                carriers.push(Vec::new());
            }

            // A source puts its rate on a connection once, however many flows take it from there.
            let mut sources: BTreeMap<usize, IndexMap<Value, IndexMap<Node, i64>>> = BTreeMap::new();
            let mut carried: BTreeMap<usize, Vec<&String>> = BTreeMap::new();
            for (flow, routes) in flow_ids.iter().zip(&carriers) {
                for (hops, rate, source) in routes {
                    for (index, sender) in hops.iter() {
                        let Some(connection) = self.connections.get(*index) else {
                            continue;
                        };
                        let key = if connection.kind == KIND_BUS {
                            Value::Null
                        } else {
                            sender.clone()
                        };
                        let sent = sources.entry(*index).or_default().entry(key).or_default();
                        let rate_of_source = sent.entry(source.clone()).or_insert(0);
                        *rate_of_source = (*rate_of_source).max(*rate);
                        let flows_of = carried.entry(*index).or_default();
                        if !flows_of.contains(&flow) {
                            flows_of.push(flow);
                        }
                    }
                }
            }
            let mut loads = Vec::with_capacity(sources.len());
            for (index, directions) in &sources {
                let Some(connection) = self.connections.get(*index) else {
                    continue;
                };
                let mut load: Vec<(&Value, i64)> = Vec::with_capacity(directions.len());
                for (key, sent) in directions {
                    load.push((key, sum(sent.values().copied())?));
                }
                let busiest = load.iter().map(|(_, rate)| *rate).max().unwrap_or(0);
                let capacity = &connection.bitrate;
                let utilization = capacity.truthy().then(|| true_divide(busiest, integer(capacity)));
                // In the order of the text Python has for each (sender, load).
                let mut directions: Vec<(String, &Value, i64)> = load
                    .iter()
                    .map(|(sender, rate)| (format!("({}, {rate})", sender.py_repr()), *sender, *rate))
                    .collect();
                directions.sort_by(|a, b| a.0.cmp(&b.0));
                let directions = directions
                    .into_iter()
                    .map(|(_, sender, rate)| vmap! {"from" => sender.clone(), "load" => rate});
                let flows_on = carried
                    .get(index)
                    .map(|flows| flows.iter().map(|id| Value::from(*id)).collect::<Vec<_>>());
                loads.push(vmap! {
                    "connection" => connection.id.clone(),
                    "load" => busiest,
                    "capacity" => capacity.clone(),
                    "utilization" => utilization,
                    "directions" => Value::List(directions.collect()),
                    "flows" => flows_on,
                });
                if utilization.is_some_and(|utilization| utilization > 1.0) {
                    let label = if connection.name.truthy() {
                        connection.name.py_str()
                    } else {
                        connection.id.clone()
                    };
                    LOGGER.warning(format!(
                        "E/E architecture '{}', mode '{mode}': connection '{label}' carries {busiest} bit/s, over its \
                         capacity of {} bit/s{}",
                        self.architecture.name,
                        capacity.py_str(),
                        self.source
                    ));
                }
            }
            analysis.insert(
                mode.as_str(),
                vmap! {
                    "flows" => Value::List(flows),
                    "loads" => Value::List(loads),
                    "disconnected" => Value::List(disconnected),
                },
            );
        }
        Ok(Value::Map(analysis))
    }
}
