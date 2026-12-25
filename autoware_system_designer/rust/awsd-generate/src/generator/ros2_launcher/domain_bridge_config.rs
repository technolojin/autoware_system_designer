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

//! Configuration files of the ROS 2 `domain_bridge` process, written from the exported bridge records.

use awsd_base::paths::export_path;
use awsd_base::yaml::{self, DumpOptions};
use awsd_base::{Error, Map, Result, Value};
use awsd_export::common::files;
use awsd_model::model::fields::item;

const HEADER: &str = "# This file is auto-generated domain bridge configuration by the Autoware System Designer\n";

/// The list a key of a record holds; nothing without the key.
fn records<'a>(record: &'a Value, key: &str) -> &'a [Value] {
    record.get(key).map_or(&[][..], Value::items)
}

fn truthy(record: &Value, key: &str) -> bool {
    record.get(key).is_some_and(Value::truthy)
}

/// Configuration of one bridge: its first domain is the default origin, topics of the other way are reversed.
///
/// A topic of known QoS is bridged at startup, without waiting for a publisher in the graph. A service names
/// the domain of its server and of its client; the key is absent when the bridge carries none.
pub fn domain_bridge_config(record: &Value) -> Result<Value> {
    let domains = item(record, "domains")?.items();
    let (origin, destination) = match domains {
        [origin, destination] => (origin, destination),
        few if few.len() < 2 => {
            return Err(Error::unexpected_class(
                "ValueError",
                format!("not enough values to unpack (expected 2, got {})", few.len()),
            ))
        }
        _ => {
            return Err(Error::unexpected_class(
                "ValueError",
                "too many values to unpack (expected 2)",
            ))
        }
    };
    let mut ids = Map::new();
    for domain in domains {
        ids.insert(item(domain, "name")?.clone(), item(domain, "id")?.clone());
    }
    let id_of = |name: &Value| {
        ids.get_key(name)
            .cloned()
            .ok_or_else(|| Error::unexpected_class("KeyError", name.py_repr()))
    };

    let mut topics = Map::new();
    for entry in records(record, "topics") {
        let mut topic = Map::new();
        topic.insert("type", item(entry, "message_type")?.clone());
        if truthy(entry, "far_name") {
            topic.insert("remap", item(entry, "far_name")?.clone());
        }
        if item(entry, "from")? != item(origin, "name")? {
            topic.insert("reversed", true);
        }
        if truthy(entry, "qos") {
            topic.insert("wait_for_publisher", false);
            topic.insert("qos", item(entry, "qos")?.clone());
        }
        topics.insert(item(entry, "topic")?.clone(), topic);
    }
    let mut config = Map::new();
    config.insert("name", item(record, "name")?.clone());
    config.insert("from_domain", item(origin, "id")?.clone());
    config.insert("to_domain", item(destination, "id")?.clone());
    config.insert("topics", topics);

    let mut services = Map::new();
    for entry in records(record, "services") {
        let mut service = Map::new();
        service.insert("type", item(entry, "message_type")?.clone());
        if truthy(entry, "far_name") {
            service.insert("remap", item(entry, "far_name")?.clone());
        }
        service.insert("from_domain", id_of(item(entry, "from")?)?);
        service.insert("to_domain", id_of(item(entry, "to")?)?);
        services.insert(item(entry, "service")?.clone(), service);
    }
    if !services.is_empty() {
        config.insert("services", services);
    }
    Ok(Value::Map(config))
}

/// Write the configuration file of each bridge record into `output_dir`; returns the written paths.
pub fn write_domain_bridge_configs(records: &[Value], output_dir: &str) -> Result<Vec<String>> {
    let mut paths = Vec::new();
    for record in records {
        let config_file = item(record, "config_file")?;
        let path = match config_file {
            Value::Str(name) => export_path(output_dir, &[name])?,
            other => {
                awsd_base::paths::validate_path_segment_value(other, "name")?;
                continue;
            }
        };
        files::make_parent_dirs(&path)?;
        // The file is opened before its configuration is made: one that fails leaves the header alone.
        match domain_bridge_config(record) {
            Ok(config) => {
                let options = DumpOptions {
                    sort_keys: false,
                    ..DumpOptions::default()
                };
                files::write_text(&path, &format!("{HEADER}{}", yaml::dump(&config, &options)))?;
            }
            Err(error) => {
                files::write_text(&path, HEADER)?;
                return Err(error);
            }
        }
        paths.push(path);
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    use awsd_base::{vlist, vmap};

    fn record() -> Value {
        vmap! {
            "name" => "bridge",
            "config_file" => "bridge.yaml",
            "domains" => vlist![vmap!{"name" => "a", "id" => 1i64}, vmap!{"name" => "b", "id" => 2i64}],
            "topics" => vlist![
                vmap!{"topic" => "/x", "message_type" => "std_msgs/msg/String", "from" => "a", "to" => "b"},
                vmap!{"topic" => "/y", "message_type" => "std_msgs/msg/Bool", "from" => "b", "to" => "a",
                      "far_name" => "/far/y", "qos" => vmap!{"reliability" => "reliable", "depth" => 1i64}},
            ],
            "services" => vlist![
                vmap!{"service" => "/s", "message_type" => "std_srvs/srv/Trigger", "from" => "b", "to" => "a"},
            ],
        }
    }

    #[test]
    fn bridge_configuration_follows_the_record() {
        let config = domain_bridge_config(&record()).unwrap();
        let options = DumpOptions {
            sort_keys: false,
            ..DumpOptions::default()
        };
        assert_eq!(
            yaml::dump(&config, &options),
            "name: bridge\nfrom_domain: 1\nto_domain: 2\ntopics:\n  /x:\n    type: std_msgs/msg/String\n  /y:\n    \
             type: std_msgs/msg/Bool\n    remap: /far/y\n    reversed: true\n    wait_for_publisher: false\n    \
             qos:\n      reliability: reliable\n      depth: 1\nservices:\n  /s:\n    type: std_srvs/srv/Trigger\n    \
             from_domain: 2\n    to_domain: 1\n"
        );
    }

    #[test]
    fn malformed_records_fail_as_python_fails() {
        assert_eq!(
            domain_bridge_config(&vmap! {"name" => "b"}).unwrap_err().message,
            "'domains'"
        );
        let one = vmap! {"domains" => vlist![vmap!{"name" => "a", "id" => 1i64}]};
        assert_eq!(
            domain_bridge_config(&one).unwrap_err().message,
            "not enough values to unpack (expected 2, got 1)"
        );
    }
}
