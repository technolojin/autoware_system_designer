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

//! Topics a system structure carries between compute units.

use std::cmp::Reverse;

use awsd_base::{Map, Value};
use awsd_model::model::fields::{self, PyError};
use indexmap::{IndexMap, IndexSet};

use super::base::EeResult;
use super::pyops::{get_of, hashable, seq_or_empty, sorted_set, star_or_empty, PyResult, NULL};

/// The input ports of an instance followed by its output ports.
fn ports_of(instance: &Value) -> PyResult<Vec<Value>> {
    let mut ports = star_or_empty(get_of(instance, "in_ports")?)?.into_owned();
    ports.extend(star_or_empty(get_of(instance, "out_ports")?)?.iter().cloned());
    Ok(ports)
}

/// Top-level component holding each node path and each of its own port paths, for components sharing a path.
pub(crate) fn held_paths(children: &[Value]) -> PyResult<IndexMap<Value, &Value>> {
    let mut held: IndexMap<Value, &Value> = IndexMap::new();
    for child in children {
        for port in ports_of(child)? {
            let port_path = get_of(&port, "port_path")?;
            if port_path.truthy() {
                held.entry(hashable(port_path)?.clone()).or_insert(child);
            }
        }
        for path in node_paths(child, IndexSet::new())? {
            held.entry(path).or_insert(child);
        }
    }
    Ok(held)
}

/// `path == prefix` or `path` below `prefix`, of values a structure holds as paths.
fn is_under(path: &Value, prefix: &Value) -> PyResult<bool> {
    if prefix.as_str() == Some("/") || path == prefix {
        return Ok(true);
    }
    let Value::Str(path) = path else {
        return Err(PyError::attribute(path, "startswith"));
    };
    let Value::Str(prefix) = prefix else {
        return Err(PyError::attribute(prefix, "rstrip"));
    };
    Ok(super::system_side::is_under(path, prefix))
}

/// Compute unit of a port or node path: the unit of the top-level component holding it, else of the deepest
/// top-level component whose path contains it.
pub(crate) struct UnitOfPort<'a> {
    held: IndexMap<Value, &'a Value>,
    /// (path, compute unit) of the top-level components, the longest path first.
    roots: Vec<(Value, Value)>,
}

pub(crate) fn unit_of_port(children: &[Value]) -> PyResult<UnitOfPort<'_>> {
    let held = held_paths(children)?;
    let mut roots = Vec::new();
    for child in children {
        let path = get_of(child, "path")?;
        if path.truthy() {
            roots.push((
                fields::length(path)?,
                path.clone(),
                get_of(child, "compute_unit")?.clone(),
            ));
        }
    }
    roots.sort_by_key(|(length, _, _)| Reverse(*length));
    Ok(UnitOfPort {
        held,
        roots: roots.into_iter().map(|(_, path, unit)| (path, unit)).collect(),
    })
}

impl UnitOfPort<'_> {
    /// The unit of a path; a null when no component holds it.
    pub(crate) fn unit_of(&self, port_path: &Value) -> PyResult<Value> {
        let mut path = port_path.clone();
        while path.truthy() && path.as_str() != Some("/") {
            if let Some(child) = self.held.get(hashable(&path)?) {
                return Ok(get_of(child, "compute_unit")?.clone());
            }
            let Value::Str(text) = &path else {
                return Err(PyError::attribute(&path, "rsplit"));
            };
            // A path without a slash has no parent: Python tries it again without end, here the walk stops.
            let Some((parent, _)) = text.rsplit_once('/') else {
                break;
            };
            path = Value::from(parent);
        }
        for (root, unit) in &self.roots {
            if is_under(port_path, root)? {
                return Ok(unit.clone());
            }
        }
        Ok(Value::Null)
    }
}

/// The instances under an instance.
fn children_of(instance: &Value) -> PyResult<std::borrow::Cow<'_, [Value]>> {
    seq_or_empty(get_of(instance, "children")?)
}

fn is_node(instance: &Value) -> PyResult<bool> {
    Ok(get_of(instance, "entity_type")?.as_str() == Some("node"))
}

/// Rate of each topic, from the output event of the node port that publishes it.
fn publish_rates(instance: &Value, rates: &mut IndexMap<Value, Value>) -> PyResult<()> {
    if is_node(instance)? {
        for port in seq_or_empty(get_of(instance, "out_ports")?)?.iter() {
            let event = get_of(port, "event")?;
            let frequency = if event.truthy() {
                get_of(event, "frequency_hz")?
            } else {
                NULL
            };
            if frequency.truthy() && get_of(port, "topic")?.truthy() {
                let topic = hashable(get_of(port, "topic")?)?;
                rates.entry(topic.clone()).or_insert_with(|| frequency.clone());
            }
        }
    }
    for child in children_of(instance)?.iter() {
        publish_rates(child, rates)?;
    }
    Ok(())
}

/// Paths of the nodes that publish each topic, from their output ports.
fn publishers(instance: &Value, nodes: &mut IndexMap<Value, Vec<Value>>) -> PyResult<()> {
    if is_node(instance)? && get_of(instance, "path")?.truthy() {
        for port in seq_or_empty(get_of(instance, "out_ports")?)?.iter() {
            let topic = get_of(port, "topic")?;
            if topic.truthy() {
                let path = get_of(instance, "path")?.clone();
                nodes.entry(hashable(topic)?.clone()).or_default().push(path);
            }
        }
    }
    for child in children_of(instance)?.iter() {
        publishers(child, nodes)?;
    }
    Ok(())
}

/// Paths of the nodes in one mode's system structure, added to `paths`.
///
/// Python holds them in a set: they are tested for membership, and where they are visited the order does not
/// show.
pub(crate) fn node_paths(instance: &Value, mut paths: IndexSet<Value>) -> PyResult<IndexSet<Value>> {
    if is_node(instance)? {
        let path = get_of(instance, "path")?;
        if path.truthy() {
            paths.insert(hashable(path)?.clone());
        }
    }
    for child in children_of(instance)?.iter() {
        paths = node_paths(child, paths)?;
    }
    Ok(paths)
}

/// Every port of one mode's system structure by its unique id.
fn ports_by_id(instance: &Value, ports: &mut IndexMap<Value, Value>) -> PyResult<()> {
    for port in ports_of(instance)? {
        let unique_id = get_of(&port, "unique_id")?;
        if unique_id.truthy() {
            let unique_id = hashable(unique_id)?.clone();
            ports.entry(unique_id).or_insert(port);
        }
    }
    for child in children_of(instance)?.iter() {
        ports_by_id(child, ports)?;
    }
    Ok(())
}

/// (publisher port, observer input) of each observed output; an observer input carries no link.
fn observations(instance: &Value, ports: &IndexMap<Value, Value>, pairs: &mut Vec<(Value, Value)>) -> PyResult<()> {
    for port in seq_or_empty(get_of(instance, "in_ports")?)?.iter() {
        if !get_of(port, "observed")?.truthy() {
            continue;
        }
        for source_id in seq_or_empty(get_of(port, "connected_ids")?)?.iter() {
            if let Some(source) = ports.get(hashable(source_id)?) {
                pairs.push((source.clone(), port.clone()));
            }
        }
    }
    for child in children_of(instance)?.iter() {
        observations(child, ports, pairs)?;
    }
    Ok(())
}

/// Topics of one mode's system structure published on one compute unit and subscribed on another.
///
/// Keyed by (publishing unit, subscribing unit); a topic counts once per pair however many nodes subscribe,
/// with `publishers`, the nodes of the publishing unit that publish it. An observer input subscribes the
/// outputs it observes.
pub fn topic_flows(structure: &Value) -> EeResult<IndexMap<(Value, Value), Vec<Value>>> {
    Ok(topic_flows_of(structure)?)
}

pub(crate) fn topic_flows_of(structure: &Value) -> PyResult<IndexMap<(Value, Value), Vec<Value>>> {
    let children = children_of(structure)?;
    let unit_of = unit_of_port(&children)?;
    let mut rates = IndexMap::new();
    publish_rates(structure, &mut rates)?;
    let mut publishing = IndexMap::new();
    publishers(structure, &mut publishing)?;
    let mut flows: IndexMap<(Value, Value), IndexMap<Value, Value>> = IndexMap::new();
    let mut ports = IndexMap::new();
    ports_by_id(structure, &mut ports)?;
    let empty = Value::Map(Map::new());
    let port_of = |link: &Value, end: &str| -> PyResult<Value> {
        let port = ports.get(hashable(get_of(link, end)?)?);
        Ok(port.filter(|port| port.truthy()).unwrap_or(&empty).clone())
    };
    let mut pairs = Vec::new();
    for link in seq_or_empty(get_of(structure, "links")?)?.iter() {
        pairs.push((port_of(link, "from_port_id")?, port_of(link, "to_port_id")?));
    }
    observations(structure, &ports, &mut pairs)?;
    for (source, target) in &pairs {
        let topic = Some(get_of(source, "topic")?).filter(|topic| topic.truthy());
        let topic = topic.cloned().unwrap_or_else(|| Value::from(""));
        let message_type = get_of(source, "message_type")?;
        if get_of(source, "role")?.as_str() != Some("publisher") {
            continue;
        }
        let empty_path = Value::from("");
        let pair = (
            unit_of.unit_of(source.get("port_path").unwrap_or(&empty_path))?,
            unit_of.unit_of(fields::get(target, "port_path")?.unwrap_or(&empty_path))?,
        );
        if pair.0.is_null() || pair.1.is_null() || pair.0 == pair.1 {
            continue;
        }
        let mut frequency = rates.get(hashable(&topic)?).filter(|rate| rate.truthy());
        if frequency.is_none() {
            let event = get_of(source, "event")?;
            frequency = if event.truthy() {
                Some(get_of(event, "frequency_hz")?)
            } else {
                None
            };
        }
        let frequency = frequency.filter(|rate| rate.truthy()).cloned().unwrap_or(Value::Null);
        hashable(&pair.0)?;
        hashable(&pair.1)?;
        let mut publishing_nodes = Vec::new();
        for node in publishing.get(&topic).map_or(&[][..], Vec::as_slice) {
            if unit_of.unit_of(node)? == pair.0 {
                publishing_nodes.push(hashable(node)?.clone());
            }
        }
        let record = awsd_base::vmap! {
            "topic" => topic.clone(),
            "message_type" => message_type.clone(),
            "frequency" => frequency,
            // known only from measurement
            "bitrate" => Value::Null,
            "publishers" => Value::List(sorted_set(publishing_nodes)?),
        };
        flows.entry(pair).or_default().entry(topic).or_insert(record);
    }
    Ok(flows
        .into_iter()
        .map(|(pair, topics)| (pair, topics.into_values().collect()))
        .collect())
}
