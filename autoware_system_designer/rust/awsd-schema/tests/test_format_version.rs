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

//! Tests of the format version of a design file as the schema checks read it.

use awsd_base::{json, Value};
use awsd_schema::{get_semantic_checks, validate_against_schema, SchemaIssue};

fn node(version: &str, extra: &str) -> Value {
    let text = format!(
        r#"{{"autoware_system_design_format": {version}, "name": "Probe.node",
             "package": {{"name": "probe_pkg", "provider": "dummy"}}, "launch": {{"executable": "probe_node"}},
             "subscribers": [], "publishers": [], "param_files": [], "param_values": [], "processes": []{extra}}}"#
    );
    json::loads(&text).unwrap()
}

fn issues(config: &Value) -> Vec<SchemaIssue> {
    let mut issues = validate_against_schema(config, Some("node"), config.get("autoware_system_design_format"), None);
    for check in get_semantic_checks("node") {
        issues.extend(check(config.as_map().unwrap()).unwrap());
    }
    issues
}

#[test]
fn schema_of_a_v_prefixed_version_is_the_canonical_one() {
    assert_eq!(issues(&node(r#""v0.4.1""#, "")), []);
    assert_eq!(issues(&node(r#"" V0.5.0 ""#, "")), []);
}

#[test]
fn unknown_field_is_a_schema_error_at_any_supported_version() {
    for version in ["0.4.1", "0.4.2", "0.5.0", "0.9.0"] {
        let found = issues(&node(&format!("\"{version}\""), r#", "unknown_field": 1"#));
        assert_eq!(
            found,
            [SchemaIssue::new(
                "Additional properties are not allowed ('unknown_field' was unexpected)",
                ""
            )],
            "{version}"
        );
    }
}

#[test]
fn version_of_another_major_is_reported_by_the_schema_and_the_rule() {
    let found = issues(&node(r#""1.0.0""#, ""));
    assert_eq!(
        found,
        [
            SchemaIssue::new(
                "Schema file not found for node version 1.0.0 (resolved to 1.0.0): 1.0.0/node.json",
                ""
            ),
            SchemaIssue::new(
                "Incompatible format version: file declares 1.0.0 but this tool supports major version 0 \
                 (supported: 0.5.0).",
                "/autoware_system_design_format"
            ),
        ]
    );
}

#[test]
fn version_that_is_no_string_is_reported_by_the_schema_and_the_rule() {
    let found = issues(&node("0.5", ""));
    assert_eq!(
        found,
        [
            SchemaIssue::new(
                "Failed to load JSON Schema: unsupported operand type(s) for /: 'PosixPath' and 'float'",
                ""
            ),
            SchemaIssue::new(
                "Format version must be a string, got float: 0.5",
                "/autoware_system_design_format"
            ),
        ]
    );
}

#[test]
fn missing_version_leaves_no_schema_to_check() {
    let mut config = node("null", "");
    config.as_map_mut().unwrap().remove("autoware_system_design_format");
    let found = issues(&config);
    assert_eq!(
        found,
        [
            SchemaIssue::new("No schema provided for validation", ""),
            SchemaIssue::new(
                "Missing 'autoware_system_design_format' field. \
                 Consider adding 'autoware_system_design_format: 0.5.0'.",
                "/autoware_system_design_format"
            ),
        ]
    );
}
