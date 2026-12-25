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

//! Connections of a design that lose an entity: the ones naming a removed entity are dropped.

use awsd_base::{Result, Value};

use crate::model::fields;

/// Extract the entity name from an endpoint like "entity.port".
fn get_endpoint_entity_name(endpoint: &Value) -> Option<&str> {
    match endpoint {
        Value::Str(endpoint) if !endpoint.is_empty() => endpoint.split('.').next(),
        _ => None,
    }
}

/// Convert a connection (list of 2 or dict with 2 values) to a 2-element list.
fn connection_to_list(conn: &Value) -> Option<Vec<Value>> {
    match conn {
        Value::Map(conn) if conn.len() == 2 => Some(conn.values().cloned().collect()),
        Value::List(conn) if conn.len() == 2 => Some(conn.clone()),
        _ => None,
    }
}

/// Remove connections whose endpoints reference removed entities.
///
/// Accepts connections as list-of-lists or list-of-dicts (any two keys).
/// Returns a list of 2-element lists (key-value form is flattened to list).
pub fn filter_connections_by_removed_entities(connections: &Value, removed_entities: &[Value]) -> Result<Vec<Value>> {
    let removed_set: Vec<&str> = removed_entities
        .iter()
        .filter_map(|name| name.as_str().filter(|name| !name.is_empty()))
        .collect();
    if !connections.truthy() {
        return Ok(Vec::new());
    }
    let connections = fields::iterate(connections)?;
    let pairs = connections.iter().filter_map(connection_to_list);
    if removed_set.is_empty() {
        return Ok(pairs.map(Value::List).collect());
    }

    let removed = |endpoint: &Value| get_endpoint_entity_name(endpoint).is_some_and(|name| removed_set.contains(&name));
    Ok(pairs
        .filter(|pair| !removed(&pair[0]) && !removed(&pair[1]))
        .map(Value::List)
        .collect())
}

#[cfg(test)]
mod tests {
    use awsd_base::{vlist, vmap};

    use super::*;

    #[test]
    fn connections_of_a_removed_entity_are_dropped() {
        let connections = Value::List(vec![
            vlist!["a.publisher.x", "b.subscriber.x"],
            vmap! {"from" => "b.publisher.y", "to" => "c.subscriber.y"},
            vlist!["only_one"],
            vlist!["c.publisher.z", "d.subscriber.z"],
        ]);
        let kept = filter_connections_by_removed_entities(&connections, &[Value::from("a"), Value::Int(3)]).unwrap();
        assert_eq!(
            Value::List(kept).py_repr(),
            "[['b.publisher.y', 'c.subscriber.y'], ['c.publisher.z', 'd.subscriber.z']]"
        );
        let all = filter_connections_by_removed_entities(&connections, &[Value::from("")]).unwrap();
        assert_eq!(all.len(), 3);
        assert!(filter_connections_by_removed_entities(&Value::Null, &[])
            .unwrap()
            .is_empty());
    }
}
