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

//! Tests of the semantic rules of design files together with the schema of format 0.5.0.

use awsd_base::{json, Map, Value};
use awsd_schema::{get_semantic_checks, validate_against_schema};

fn object(text: &str) -> Map {
    match json::loads(text) {
        Ok(Value::Map(map)) => map,
        other => panic!("{text} is no JSON object: {other:?}"),
    }
}

/// `{**base, **extra}`.
fn merged(mut base: Map, extra: Map) -> Map {
    base.extend(extra);
    base
}

/// Issues of the schema and of the semantic checks as (path, message).
fn issues(entity_type: &str, config: Map) -> Vec<(String, String)> {
    let config = merged(object(r#"{"autoware_system_design_format": "0.5.0"}"#), config);
    let data = Value::Map(config.clone());
    let mut issues = validate_against_schema(&data, Some(entity_type), Some(&Value::from("0.5.0")), None);
    for check in get_semantic_checks(entity_type) {
        issues.extend(check(&config).unwrap());
    }
    issues
        .into_iter()
        .map(|issue| (issue.yaml_path.unwrap_or_default(), issue.message))
        .collect()
}

fn paths(issues: &[(String, String)]) -> Vec<&str> {
    issues.iter().map(|(path, _)| path.as_str()).collect()
}

const NONE: [&str; 0] = [];

fn system(extra: &str) -> Map {
    merged(
        object(r#"{"name": "A.system", "modes": [{"name": "Sim"}], "components": [], "connections": []}"#),
        object(extra),
    )
}

fn node(launch: &str) -> Map {
    let mut node = object(
        r#"{"name": "A.node", "package": {"name": "a_pkg", "provider": "dummy"}, "launch": {"executable": "a_node"},
            "subscribers": [], "publishers": [], "param_files": [], "param_values": [], "processes": []}"#,
    );
    node.get_mut("launch")
        .and_then(Value::as_map_mut)
        .unwrap()
        .extend(object(launch));
    node
}

#[test]
fn section_of_a_declared_mode_is_a_root_key() {
    assert_eq!(
        issues("system", system(r#"{"Sim": {"override": {"components": []}}}"#)),
        []
    );
}

#[test]
fn root_key_outside_the_fields_and_the_declared_modes_is_reported() {
    for key in ["Other", "componets"] {
        let found = issues("system", system(&format!(r#"{{"{key}": {{"override": {{}}}}}}"#)));
        assert_eq!(paths(&found), [format!("/{key}")]);
        assert!(found[0].1.contains("no declared mode"), "{}", found[0].1);
    }
}

#[test]
fn variant_takes_no_mode_section_at_its_root() {
    let found = issues(
        "system",
        object(r#"{"name": "B.system", "base": "A.system", "Sim": {"override": {}}}"#),
    );
    assert_eq!(paths(&found), ["/Sim"]);
}

#[test]
fn node_variant_sets_its_ports_under_override() {
    for field in ["subscribers", "publishers", "servers", "clients", "debug"] {
        let value = if field == "debug" { "true" } else { "[]" };
        let found = issues(
            "node",
            object(&format!(
                r#"{{"name": "B.node", "base": "A.node", "{field}": {value}}}"#
            )),
        );
        assert_eq!(paths(&found), [format!("/{field}")]);
    }
}

#[test]
fn node_variant_sets_no_package() {
    let package = r#"{"package": {"name": "other_pkg", "provider": "dummy"}}"#;
    for section in ["", "override", "remove"] {
        let extra = if section.is_empty() {
            package.to_string()
        } else {
            format!(r#"{{"{section}": {package}}}"#)
        };
        let found = issues(
            "node",
            merged(object(r#"{"name": "B.node", "base": "A.node"}"#), object(&extra)),
        );
        let expected = if section.is_empty() {
            "/package".to_string()
        } else {
            format!("/{section}/package")
        };
        assert_eq!(paths(&found), [expected]);
        assert!(found[0].1.contains("package of its base"), "{}", found[0].1);
    }
}

#[test]
fn component_takes_parameter_sets() {
    let components = r#"{"components": [{"name": "a", "entity": "A.module",
                                         "parameter_sets": ["X.parameter_set", "Y.parameter_set"]}]}"#;
    assert_eq!(issues("system", system(components)), []);
}

#[test]
fn parameter_sets_wins_over_parameter_set() {
    let components = r#"{"components": [{"name": "a", "entity": "A.module", "parameter_sets": [],
                                         "parameter_set": ["X.parameter_set"]}]}"#;
    assert_eq!(issues("system", system(components)), []);
}

#[test]
fn launch_takes_the_declared_keys() {
    let launch = r#"{"plugin": "a::A", "node_output": "log", "args": "--x", "ros2_launch_file": "a.launch.xml"}"#;
    assert_eq!(issues("node", node(launch)), []);
}

#[test]
fn launch_rejects_other_keys_and_states() {
    for extra in [
        r#"{"type": "composable_node"}"#,
        r#"{"container_name": "c"}"#,
        r#"{"launch_state": "single_node"}"#,
    ] {
        let found = issues("node", node(extra));
        let roots: Vec<&str> = found
            .iter()
            .map(|(path, _)| path.split('/').nth(1).unwrap_or_default())
            .collect();
        assert_eq!(roots, ["launch"], "{extra}");
    }
}

#[test]
fn port_name_is_unique_on_its_side() {
    let cases = [
        (
            r#"{"subscribers": [{"name": "x", "message_type": "a/msg/A"}, {"name": "x", "message_type": "a/msg/A"}]}"#,
            "/subscribers/1/name",
        ),
        (
            r#"{"subscribers": [{"name": "x", "message_type": "a/msg/A"}],
                "clients": [{"name": "x", "message_type": "a/srv/A"}]}"#,
            "/clients/0/name",
        ),
        (
            r#"{"publishers": [{"name": "x", "message_type": "a/msg/A"}],
                "servers": [{"name": "x", "message_type": "a/srv/A"}]}"#,
            "/servers/0/name",
        ),
    ];
    for (ports, path) in cases {
        assert_eq!(paths(&issues("node", merged(node("{}"), object(ports)))), [path]);
    }
}

#[test]
fn port_name_states_the_section_that_holds_it() {
    let ports = r#"{"publishers": [{"name": "x", "message_type": "a/msg/A"}],
                    "servers": [{"name": "x", "message_type": "a/srv/A"}]}"#;
    let found = issues("node", merged(node("{}"), object(ports)));
    assert_eq!(
        found[0].1,
        "Duplicate port name 'x' in 'servers': 'publishers' holds it already; \
         publishers and servers share one name space"
    );
}

#[test]
fn port_name_is_shared_across_the_sides() {
    let ports = r#"{"subscribers": [{"name": "x", "message_type": "a/msg/A"}],
                    "publishers": [{"name": "x", "message_type": "a/msg/A"}],
                    "servers": [{"name": "y", "message_type": "a/srv/A"}],
                    "clients": [{"name": "y", "message_type": "a/srv/A"}]}"#;
    assert_eq!(issues("node", merged(node("{}"), object(ports))), []);
}

fn process(conditions: &str) -> Map {
    let processes = format!(
        r#"{{"processes": [{{"name": "run", "trigger_conditions": {conditions},
                             "outcomes": [{{"terminal": null}}]}}]}}"#
    );
    merged(node("{}"), object(&processes))
}

#[test]
fn trigger_conditions_take_the_declared_shapes() {
    let cases = [
        r#"[]"#,
        r#"[{"on_input": "a"}, {"periodic": 10.0}]"#,
        r#"[{"periodic": "${parameter rate}", "warn_rate": 5, "error_rate": 1.0, "timeout": 1.0}]"#,
        r#"[{"once": null}]"#,
        r#"[{"or": [{"and": [{"on_trigger": "p"}, {"once": "a"}]}, {"periodic": 10}]}]"#,
        r#"[{"on_timer": true}]"#,
    ];
    for conditions in cases {
        assert_eq!(paths(&issues("node", process(conditions))), NONE, "{conditions}");
    }
}

#[test]
fn trigger_condition_of_another_shape_is_reported() {
    let cases = [
        r#""on_input""#,
        r#"{}"#,
        r#"{"on_input": ["a"]}"#,
        r#"{"on_trigger": 1}"#,
        r#"{"periodic": true}"#,
        r#"{"periodic": 10.0, "timeout": [1.0]}"#,
        r#"{"and": []}"#,
        r#"{"or": {"on_input": "a"}}"#,
        r#"{"and": [{"on_input": null}]}"#,
    ];
    for condition in cases {
        let found = issues("node", process(&format!("[{condition}]")));
        assert!(!found.is_empty(), "{condition}");
        for path in paths(&found) {
            assert!(
                path.starts_with("/processes/0/trigger_conditions/0"),
                "{condition}: {path}"
            );
        }
    }
}

#[test]
fn check_that_cannot_read_its_data_fails_with_the_reason() {
    let config = merged(node("{}"), object(r#"{"debug": true, "publishers": 5}"#));
    let failures: Vec<String> = get_semantic_checks("node")
        .iter()
        .filter_map(|check| check(&config).err())
        .map(|e| e.message.clone())
        .collect();
    assert_eq!(failures, ["'int' object is not iterable"]);
}

#[test]
fn entity_type_without_rules_checks_the_format_version() {
    let found = get_semantic_checks("device")[0](&object(r#"{"name": "A.device"}"#)).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].yaml_path.as_deref(), Some("/autoware_system_design_format"));
    assert_eq!(get_semantic_checks("device").len(), 1);
    assert_eq!(get_semantic_checks("system").len(), 6);
}
