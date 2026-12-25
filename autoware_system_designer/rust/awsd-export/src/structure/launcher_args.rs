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

//! Launch arguments the launcher data of a system structure refers to.

use std::collections::BTreeSet;

use awsd_base::common::substitutions::var_pattern;
use awsd_base::Value;
use awsd_model::model::execution::LaunchState;

/// Origins of the parameters a launch-file node receives as launch arguments.
const LAUNCH_ARGUMENT_PARAMETER_TYPES: [&str; 4] = ["default", "default_file", "mode", "override"];

/// Names of the `$(var ...)` references left in the launcher data of a system structure.
pub fn launcher_var_names(value: &Value, in_launcher: bool) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    collect_var_names(value, in_launcher, &mut names);
    names
}

fn collect_var_names(value: &Value, in_launcher: bool, names: &mut BTreeSet<String>) {
    match value {
        Value::Map(map) => {
            for (key, item) in map {
                collect_var_names(item, in_launcher || key.as_str() == Some("launcher"), names);
            }
        }
        Value::List(items) => {
            for item in items {
                collect_var_names(item, in_launcher, names);
            }
        }
        Value::Str(text) if in_launcher => names.extend(var_names(text).map(str::to_string)),
        _ => {}
    }
}

/// Names of the variable references of a text.
fn var_names(text: &str) -> impl Iterator<Item = &str> {
    var_pattern()
        .captures_iter(text)
        .filter_map(|found| found.get(1).map(|name| name.as_str()))
}

fn used_system_args<'a>(value: Option<&'a Value>, available_args: &BTreeSet<&str>, required: &mut BTreeSet<&'a str>) {
    if let Some(Value::Str(text)) = value {
        required.extend(var_names(text).filter(|name| available_args.contains(name)));
    }
}

/// The list a key of a launcher record holds; nothing without the key.
fn records<'a>(node: &'a Value, key: &str) -> &'a [Value] {
    node.get(key).map_or(&[][..], Value::items)
}

/// System arguments the launcher data of `nodes` consumes, in the order the system declares them.
pub fn required_system_arguments<S: AsRef<str>>(nodes: &[&Value], system_args: &[S]) -> Vec<String> {
    if system_args.is_empty() {
        return Vec::new();
    }
    let available_args: BTreeSet<&str> = system_args.iter().map(AsRef::as_ref).collect();
    let mut required: BTreeSet<&str> = BTreeSet::new();

    for node in nodes {
        used_system_args(node.get("args"), &available_args, &mut required);

        for param_file in records(node, "param_files") {
            used_system_args(param_file.get("path"), &available_args, &mut required);
        }

        let is_launch_file = node.get_str("launch_state") == Some(LaunchState::Ros2LaunchFile.value());
        for param in records(node, "param_values") {
            let param_type_name = match param.get("parameter_type") {
                None => "{}".to_string(),
                Some(Value::Map(param_type)) => {
                    param_type.get("name").map_or_else(|| "None".to_string(), Value::py_str)
                }
                Some(other) => other.py_str(),
            };
            if let Some(Value::Str(param_name)) = param.get("name") {
                if is_launch_file
                    && LAUNCH_ARGUMENT_PARAMETER_TYPES.contains(&param_type_name.as_str())
                    && available_args.contains(param_name.as_str())
                {
                    required.insert(param_name);
                }
            }
            used_system_args(param.get("value"), &available_args, &mut required);
        }

        for param in records(node, "global_parameters") {
            used_system_args(param.get("value"), &available_args, &mut required);
        }
    }

    system_args
        .iter()
        .map(AsRef::as_ref)
        .filter(|arg| required.contains(arg))
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use awsd_base::{vlist, vmap};

    #[test]
    fn variable_names_are_read_from_launcher_data_only() {
        let structure = vmap! {
            "parameters" => vlist![vmap!{"value" => "$(var outside)"}],
            "children" => vlist![vmap!{
                "launcher" => vmap!{"args" => "$(var a) $(var b)", "ports" => vlist!["$(var c)"]},
            }],
        };
        let names: Vec<String> = launcher_var_names(&structure, false).into_iter().collect();
        assert_eq!(names, ["a", "b", "c"]);
    }

    #[test]
    fn required_arguments_keep_the_declared_order() {
        let node = vmap! {
            "args" => "$(var z) $(var unknown)",
            "launch_state" => "ros2_launch_file",
            "param_files" => vlist![vmap!{"path" => "$(var map_path)/x.yaml"}],
            "param_values" => vlist![
                vmap!{"name" => "vehicle_model", "parameter_type" => "default", "value" => 1i64},
                vmap!{"name" => "other", "parameter_type" => "global", "value" => "$(var a)"},
                vmap!{"name" => "sensor_model", "parameter_type" => "global", "value" => 1i64},
            ],
            "global_parameters" => vlist![vmap!{"value" => "$(var g)"}],
        };
        let args = ["a", "g", "map_path", "sensor_model", "vehicle_model", "z"];
        assert_eq!(
            required_system_arguments(&[&node], &args),
            ["a", "g", "map_path", "vehicle_model", "z"]
        );
        assert!(required_system_arguments::<&str>(&[&node], &[]).is_empty());
    }
}
