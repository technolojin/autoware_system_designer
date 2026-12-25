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

//! Peripherals of a system design: their gateway nodes and the system arguments binding their node parameters.

use awsd_base::{Error, Result, Value};
use indexmap::IndexMap;

/// A node parameter a peripheral takes from an E/E architecture, with the system argument that binds it.
#[derive(Clone, Debug, PartialEq)]
pub struct PeripheralArgument {
    pub argument: String,
    pub peripheral: String,
    /// Gateway nodes of the peripheral.
    pub nodes: Vec<String>,
    pub parameter: String,
    /// What of the architecture the parameter takes, as the design names it; a null when it names nothing.
    pub value: Value,
}

/// Gateway nodes of a peripheral: the nodes that talk to its device, from `node` as one path or a list.
pub fn peripheral_nodes(peripheral: &Value) -> Vec<String> {
    let paths = match peripheral.get("node") {
        Some(Value::List(paths)) => paths.as_slice(),
        Some(path) => std::slice::from_ref(path),
        None => &[],
    };
    paths
        .iter()
        .filter_map(Value::as_str)
        .filter(|path| !path.is_empty())
        .map(str::to_string)
        .collect()
}

/// System argument a node parameter of a peripheral is bound by at launch.
pub fn peripheral_argument(peripheral: &str, parameter: &str) -> String {
    format!("{peripheral}_{parameter}")
        .to_lowercase()
        .chars()
        .map(|c| match c {
            'a'..='z' | '0'..='9' | '_' => c,
            _ => '_',
        })
        .collect()
}

/// Node parameters the peripherals of a system take from an E/E architecture, each with its argument.
///
/// Two parameters whose arguments get one name fail: each argument binds one parameter.
pub fn peripheral_arguments(peripherals: &Value) -> Result<Vec<PeripheralArgument>> {
    let mut arguments = Vec::new();
    let mut owners: IndexMap<String, (String, String)> = IndexMap::new();
    for peripheral in peripherals.items() {
        let (Value::Map(_), Some(peripheral_name)) = (peripheral, peripheral.get_str("name")) else {
            continue;
        };
        for parameter in peripheral.get("parameters").map_or(&[][..], Value::items) {
            let (Value::Map(_), Some(parameter_name)) = (parameter, parameter.get_str("name")) else {
                continue;
            };
            let argument = peripheral_argument(peripheral_name, parameter_name);
            let owner = owners
                .entry(argument.clone())
                .or_insert_with(|| (peripheral_name.to_string(), parameter_name.to_string()));
            if (owner.0.as_str(), owner.1.as_str()) != (peripheral_name, parameter_name) {
                return Err(Error::validation(format!(
                    "parameter '{parameter_name}' of peripheral '{peripheral_name}' and parameter '{}' of peripheral \
                     '{}' are both bound by argument '{argument}'",
                    owner.1, owner.0
                )));
            }
            arguments.push(PeripheralArgument {
                argument,
                peripheral: peripheral_name.to_string(),
                nodes: peripheral_nodes(peripheral),
                parameter: parameter_name.to_string(),
                value: parameter.get("value").cloned().unwrap_or(Value::Null),
            });
        }
    }
    Ok(arguments)
}

#[cfg(test)]
mod tests {
    use super::*;
    use awsd_base::{vlist, vmap};

    #[test]
    fn nodes_are_one_path_or_a_list_of_paths() {
        assert_eq!(peripheral_nodes(&vmap! {"node" => "/a"}), ["/a"]);
        assert_eq!(
            peripheral_nodes(&vmap! {"node" => vlist!["/a", "", 5i64, "/b"]}),
            ["/a", "/b"]
        );
        assert!(peripheral_nodes(&vmap! {"name" => "x"}).is_empty());
        assert!(peripheral_nodes(&vmap! {"node" => Value::Null}).is_empty());
    }

    #[test]
    fn an_argument_is_lower_case_with_every_other_character_an_underscore() {
        assert_eq!(peripheral_argument("Lidar-Front", "sensor.ip"), "lidar_front_sensor_ip");
        assert_eq!(peripheral_argument("カメラ", "ip\n"), "____ip_");
    }

    #[test]
    fn entries_that_are_no_named_mappings_are_passed_over() {
        let peripherals = vlist![
            "cam",
            vmap! {"name" => 5i64},
            vmap! {"name" => "cam", "node" => "/a", "parameters" => vlist![
                "address",
                vmap! {"value" => "address"},
                vmap! {"name" => "ip", "value" => "address"},
                vmap! {"name" => "port"},
            ]},
        ];
        let arguments = peripheral_arguments(&peripherals).unwrap();
        assert_eq!(arguments.len(), 2);
        assert_eq!(arguments[0].argument, "cam_ip");
        assert_eq!(arguments[0].nodes, ["/a"]);
        assert_eq!(arguments[0].value, Value::from("address"));
        assert_eq!(arguments[1].value, Value::Null);
        assert!(peripheral_arguments(&Value::Null).unwrap().is_empty());
        assert!(peripheral_arguments(&vmap! {"name" => "cam"}).unwrap().is_empty());
    }
}
