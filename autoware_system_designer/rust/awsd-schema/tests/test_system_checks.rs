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

//! Tests of the rules of compute units, communication domains and domain bridges of a system.

use awsd_base::{json, vmap, Value};
use awsd_schema::system_checks::{communication_domain_issues, compute_unit_issues, domain_bridge_issues};
use awsd_schema::SchemaIssue;

fn value(text: &str) -> Value {
    json::loads(text).unwrap()
}

fn shown(issues: Vec<SchemaIssue>) -> Vec<(String, String)> {
    issues
        .into_iter()
        .map(|issue| (issue.message, issue.yaml_path.unwrap_or_default()))
        .collect()
}

fn expected(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(message, path)| (message.to_string(), path.to_string()))
        .collect()
}

const UNITS: &str = r#"[{"name": "main"}, {"name": "main"},
                        {"name": "cloud", "kind": "offboard", "communication_domain": "z"}]"#;

#[test]
fn component_binds_to_a_declared_compute_unit() {
    let units = value(UNITS);
    let components =
        value(r#"[{"name": "a", "compute_unit": "main"}, {"name": "b"}, {"name": "c", "compute_unit": "gone"}, "x"]"#);
    let of_mode = value(r#"[{"name": "d", "compute_unit": 1}]"#);
    let sections = [
        ("/components".to_string(), Some(&components)),
        ("/Sim/override/components".to_string(), Some(&of_mode)),
    ];

    assert_eq!(
        shown(compute_unit_issues(Some(&units), &sections)),
        expected(&[
            ("Duplicate compute unit 'main'", "/compute_units/1/name"),
            (
                "Component 'b' has no compute_unit; declared compute units: ['main', 'main', 'cloud']",
                "/components/1/compute_unit"
            ),
            (
                "Component 'c' references undeclared compute unit 'gone'; \
                 declared compute units: ['main', 'main', 'cloud']",
                "/components/2/compute_unit"
            ),
            (
                "Component 'd' references undeclared compute unit '1'; \
                 declared compute units: ['main', 'main', 'cloud']",
                "/Sim/override/components/0/compute_unit"
            ),
        ])
    );
    // A system declaring no unit has none to bind to.
    assert_eq!(compute_unit_issues(Some(&value("[]")), &sections), []);
    assert_eq!(compute_unit_issues(None, &sections), []);
}

#[test]
fn communication_domain_is_unique_in_name_identifier_and_prefix() {
    let domains = value(
        r#"[{"name": "a", "id": 1, "prefix": "/a"}, {"name": "b", "id": 1.0, "prefix": "/a"},
            {"name": "a", "id": true, "prefix": ""}, {"name": "c"}]"#,
    );
    let units = value(UNITS);

    assert_eq!(
        shown(communication_domain_issues(Some(&domains), Some(&units)).unwrap()),
        expected(&[
            ("Duplicate communication domain 'a'", "/communication_domains/2/name"),
            (
                "Communication domains 'a' and 'b' share the identifier 1.0",
                "/communication_domains/1/id"
            ),
            (
                "Communication domains 'a' and 'b' share the prefix '/a'",
                "/communication_domains/1/prefix"
            ),
            (
                "Compute unit 'cloud' references undeclared communication domain 'z'; \
                 declared communication domains: ['a', 'b', 'a', 'c']",
                "/compute_units/2/communication_domain"
            ),
        ])
    );
}

#[test]
fn identifier_that_is_no_scalar_cannot_be_looked_up() {
    let domains = value(r#"[{"name": "a", "id": [1]}]"#);
    let error = communication_domain_issues(Some(&domains), None).unwrap_err();
    assert_eq!(error.message, "unhashable type: 'list'");

    let bridges = value(r#"[{"name": "x", "domains": ["a", {"k": 1}]}]"#);
    let error = domain_bridge_issues(Some(&bridges), None, None, None).unwrap_err();
    assert_eq!(error.message, "unhashable type: 'dict'");
}

#[test]
fn name_that_is_not_a_number_differs_from_itself_unless_a_list_or_a_mapping_holds_it() {
    let nan = Value::Float(f64::NAN);
    let domains = Value::List(vec![
        vmap! {"name" => nan.clone(), "id" => 1i64},
        vmap! {"name" => Value::List(vec![nan.clone()]), "id" => 2i64},
        vmap! {"name" => vmap! {"k" => nan}, "prefix" => "/p"},
    ]);

    assert_eq!(
        shown(communication_domain_issues(Some(&domains), None).unwrap()),
        expected(&[(
            "Communication domains 'nan' and 'nan' share the identifier 1",
            "/communication_domains/0/id"
        )])
    );
}

const DOMAINS: &str = r#"[{"name": "a", "id": 1, "prefix": "/a"}, {"name": "b", "id": 2, "prefix": "/b"},
                          {"name": "c", "id": 3}, {"name": "d", "prefix": "/d"}]"#;
const BRIDGES: &str = r#"[
    {"name": "one", "type": "ros2_domain_bridge", "domains": ["a", "b"], "compute_unit": "main",
     "renames": [{"from": "a", "name": "/t"}, {"from": "a", "name": "/t"}]},
    {"name": "two", "type": "other", "domains": ["b", "a"], "compute_unit": "cloud"},
    {"name": "three", "domains": ["a", "a"]},
    {"name": "four", "domains": ["a", "zz"], "compute_unit": "gone"},
    {"name": "five", "domains": ["a", "d"]},
    {"name": "six", "domains": ["a", "c"], "shared_names": ["/s"], "renames": [{"from": "q", "name": "/s"}]},
    {"name": "seven", "type": "z", "domains": ["a", "b"], "shared_names": ["/s"],
     "renames": [{"from": "b", "name": "/s"}]},
    {"name": "one", "domains": "ab", "renames": [{"name": "/x"}]}]"#;

#[test]
fn domain_bridge_joins_two_declared_domains_alone() {
    let (bridges, domains, units) = (value(BRIDGES), value(DOMAINS), value(UNITS));

    assert_eq!(
        shown(domain_bridge_issues(Some(&bridges), Some(&domains), Some(&units), None).unwrap()),
        expected(&[
            ("Duplicate domain bridge 'one'", "/domain_bridges/7/name"),
            (
                "Domain bridge 'one' renames '/t' from 'a' twice",
                "/domain_bridges/0/renames/1"
            ),
            (
                "Domain bridge 'two' joins ['b', 'a'], which domain bridge 'one' joins already",
                "/domain_bridges/1/domains"
            ),
            (
                "Domain bridge 'two' runs on the offboard compute unit 'cloud', which gets no launcher",
                "/domain_bridges/1/compute_unit"
            ),
            (
                "Domain bridge 'three' joins ['a', 'a']; a bridge joins two different communication domains",
                "/domain_bridges/2/domains"
            ),
            (
                "Domain bridge 'four' references undeclared communication domain(s) ['zz']; \
                 declared communication domains: ['a', 'b', 'c', 'd']",
                "/domain_bridges/3/domains"
            ),
            (
                "Domain bridge 'four' references undeclared compute unit 'gone'; \
                 declared compute units: ['main', 'cloud']",
                "/domain_bridges/3/compute_unit"
            ),
            (
                "Domain bridge 'five' joins ['d'], declared without an identifier; \
                 a bridged communication domain needs an 'id'",
                "/domain_bridges/4/domains"
            ),
            (
                "Domain bridge 'six' joins ['c'], declared without a prefix; \
                 a bridged communication domain needs a 'prefix' for its names in the other domain",
                "/domain_bridges/5/domains"
            ),
            (
                "Domain bridge 'seven' joins ['a', 'b'], which domain bridge 'one' joins already",
                "/domain_bridges/6/domains"
            ),
            (
                "Domain bridge 'one' renames '/x' from '', which it does not join",
                "/domain_bridges/7/renames/0"
            ),
        ])
    );
}

#[test]
fn domain_bridge_is_of_a_supported_type() {
    let (bridges, domains, units) = (value(BRIDGES), value(DOMAINS), value(UNITS));
    let types = ["z".to_string(), "ros2_domain_bridge".to_string()];

    let found = shown(domain_bridge_issues(Some(&bridges), Some(&domains), Some(&units), Some(&types)).unwrap());
    let of_type: Vec<&(String, String)> = found.iter().filter(|(_, path)| path.ends_with("/type")).collect();
    assert_eq!(of_type.len(), 6);
    assert_eq!(
        *of_type[0],
        (
            "Domain bridge 'two' uses unsupported type 'other'. Supported types: ros2_domain_bridge, z".to_string(),
            "/domain_bridges/1/type".to_string()
        )
    );
    assert_eq!(
        of_type[1].0,
        "Domain bridge 'three' uses unsupported type 'None'. Supported types: ros2_domain_bridge, z"
    );
    // The type of a bridge is reported before the domains it joins.
    let two: Vec<&str> = found
        .iter()
        .filter(|(message, _)| message.contains("'two'"))
        .map(|(_, path)| path.as_str())
        .collect();
    assert_eq!(
        two,
        [
            "/domain_bridges/1/type",
            "/domain_bridges/1/domains",
            "/domain_bridges/1/compute_unit"
        ]
    );
}

#[test]
fn rename_that_is_also_shared_under_one_name_is_reported() {
    let bridges = value(
        r#"[{"name": "x", "domains": ["a", "b"], "shared_names": ["/s"], "renames": [{"from": "b", "name": "/s"}]}]"#,
    );
    let found = shown(domain_bridge_issues(Some(&bridges), Some(&value(DOMAINS)), None, None).unwrap());
    assert_eq!(
        found,
        expected(&[(
            "Domain bridge 'x' renames '/s', which it also shares under one name",
            "/domain_bridges/0/renames/0"
        )])
    );
}
