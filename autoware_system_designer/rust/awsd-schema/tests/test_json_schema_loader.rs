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

//! Tests of the schema loader: every schema file composes, patches name their base, versions resolve.

use std::sync::Arc;

use awsd_base::json::{self, JsonStyle};
use awsd_base::{vlist, vmap, Map, Value};
use awsd_schema::format_version::parse_format_version_str;
use awsd_schema::json_schema_loader::{
    load_schema, merge_patch, resolve_schema_version, LoadSchemaError, SchemaStore, BASE_KEY,
};
use awsd_schema::jsonschema::Validator;

fn schema_files() -> Vec<(&'static str, &'static str)> {
    let files: Vec<(&str, &str)> = SchemaStore::embedded().files().collect();
    assert!(files.len() >= 20, "schema files are embedded: {files:?}");
    files
}

fn raw(version: &str, entity_type: &str) -> Value {
    json::loads(SchemaStore::embedded().text(entity_type, version).unwrap()).unwrap()
}

fn version_key(version: &str) -> (u64, u64, u64) {
    parse_format_version_str(version).unwrap().key()
}

fn value_error(result: Result<Arc<Value>, LoadSchemaError>) -> String {
    match result {
        Err(LoadSchemaError::Value(message)) => message,
        other => panic!("expected a value error, got {other:?}"),
    }
}

#[test]
fn every_schema_file_composes_to_a_valid_schema() {
    for (version, entity_type) in schema_files() {
        let schema = load_schema(entity_type, version).unwrap_or_else(|e| panic!("{version}/{entity_type}: {e}"));

        assert!(
            !json::dumps(&schema, JsonStyle::Default).contains(BASE_KEY),
            "{version}/{entity_type}"
        );
        Validator::new(schema).unwrap_or_else(|e| panic!("{version}/{entity_type}: {e}"));
    }
}

#[test]
fn patch_files_name_an_earlier_existing_base() {
    for (version, entity_type) in schema_files() {
        let raw = raw(version, entity_type);
        let Some(base) = raw.get_str(BASE_KEY) else {
            continue;
        };

        assert!(version_key(base) < version_key(version), "{version}/{entity_type}");
        assert!(
            SchemaStore::embedded().text(entity_type, base).is_some(),
            "{version}/{entity_type}"
        );
    }
}

const SAME_INSTANCE_KEYWORDS: [&str; 7] = ["if", "then", "else", "not", "allOf", "anyOf", "oneOf"];

fn required_without_property(schema: &Value, declared: &[String], path: &str, out: &mut Vec<String>) {
    match schema {
        Value::List(items) => {
            for (index, item) in items.iter().enumerate() {
                required_without_property(item, declared, &format!("{path}[{index}]"), out);
            }
        }
        Value::Map(map) => {
            let mut known: Vec<String> = declared.to_vec();
            if let Some(Value::Map(properties)) = map.get("properties") {
                known.extend(properties.keys().map(Value::py_str));
            }
            let missing: Vec<String> = map
                .get("required")
                .map_or(&[][..], Value::items)
                .iter()
                .map(Value::py_str)
                .filter(|key| !known.contains(key))
                .collect();
            if !missing.is_empty() {
                let place = if path.is_empty() { "/" } else { path };
                out.push(format!("{place}: {}", awsd_base::pyfmt::str_list_repr(&missing)));
            }
            for (key, value) in map.str_items() {
                let passed: &[String] = if SAME_INSTANCE_KEYWORDS.contains(&key) {
                    &known
                } else {
                    &[]
                };
                required_without_property(value, passed, &format!("{path}/{key}"), out);
            }
        }
        _ => {}
    }
}

fn removals_of_absent_keys(base: Option<&Value>, patch: &Map, path: &str, out: &mut Vec<String>) {
    for (key, value) in patch.str_items() {
        let here = format!("{path}/{key}");
        let in_base = base.and_then(|base| base.get(key));
        match value {
            Value::Null => {
                if in_base.is_none() {
                    out.push(here);
                }
            }
            Value::Map(value) if in_base.map_or(false, Value::is_map) => {
                removals_of_absent_keys(in_base, value, &here, out);
            }
            _ => {}
        }
    }
}

#[test]
fn required_keys_are_declared_properties() {
    for (version, entity_type) in schema_files() {
        let schema = load_schema(entity_type, version).unwrap();

        let mut found = Vec::new();
        required_without_property(&schema, &[], "", &mut found);
        assert_eq!(found, Vec::<String>::new(), "{version}/{entity_type}");
    }
}

#[test]
fn patch_removes_only_keys_of_its_base() {
    for (version, entity_type) in schema_files() {
        let Value::Map(mut raw) = raw(version, entity_type) else {
            panic!("{version}/{entity_type} is no object");
        };
        let Some(Value::Str(base_version)) = raw.remove(BASE_KEY) else {
            continue;
        };

        let base = load_schema(entity_type, &base_version).unwrap();
        let mut found = Vec::new();
        removals_of_absent_keys(Some(&base), &raw, "", &mut found);
        assert_eq!(found, Vec::<String>::new(), "{version}/{entity_type}");
    }
}

#[test]
fn guards_report_inconsistent_schemas() {
    let base = load_schema("system", "0.5.0").unwrap();

    let dropped_required = merge_patch(Some(&base), &vmap! {"properties" => vmap! {"name" => Value::Null}});
    let mut found = Vec::new();
    required_without_property(&dropped_required, &[], "", &mut found);
    assert_eq!(found, ["/: ['name']"]);

    let patch = vmap! {"properties" => vmap! {"no_such_key" => Value::Null}};
    let mut found = Vec::new();
    removals_of_absent_keys(Some(&base), patch.as_map().unwrap(), "", &mut found);
    assert_eq!(found, ["/properties/no_such_key"]);
}

#[test]
fn patch_keeps_the_base_and_adds_its_own_properties() {
    let base = load_schema("system", "0.4.0").unwrap();
    let patched = load_schema("system", "0.5.0").unwrap();

    let patch = raw("0.5.0", "system");

    let base_properties = base.get("properties").and_then(Value::as_map).unwrap();
    let patched_properties = patched.get("properties").and_then(Value::as_map).unwrap();
    let patch_properties = patch.get("properties").and_then(Value::as_map).unwrap();
    assert!(base_properties.len() < patched_properties.len());
    for (key, value) in base_properties {
        assert!(patched_properties.contains(key), "{key}");
        if !patch_properties.contains(key) {
            assert_eq!(patched_properties.get_key(key), Some(value), "{key}");
        }
    }
    let patched_additional = patched.get("additionalProperties").and_then(Value::as_map).unwrap();
    for (key, value) in base.get("additionalProperties").and_then(Value::as_map).unwrap() {
        if key.as_str() != Some("properties") {
            assert_eq!(patched_additional.get_key(key), Some(value), "{key}");
        }
    }
    assert!(patched.get_str("title").unwrap().ends_with("0.5.0"));
}

#[test]
fn composed_schema_does_not_alter_the_cached_base() {
    let before = json::dumps(&load_schema("system", "0.4.0").unwrap(), JsonStyle::Default);
    load_schema("system", "0.5.0").unwrap();

    assert_eq!(
        json::dumps(&load_schema("system", "0.4.0").unwrap(), JsonStyle::Default),
        before
    );
}

#[test]
fn composed_schema_keeps_the_order_of_the_base_and_appends_new_keys() {
    let target = json::loads(r#"{"a": 1, "b": {"x": 1, "y": 2}, "c": 3}"#).unwrap();
    let patch = json::loads(r#"{"d": 4, "b": {"z": 3, "x": 9}, "a": null}"#).unwrap();

    let merged = merge_patch(Some(&target), &patch);
    assert_eq!(
        json::dumps(&merged, JsonStyle::Default),
        r#"{"b": {"x": 9, "y": 2, "z": 3}, "c": 3, "d": 4}"#
    );
}

#[test]
fn merge_patch_follows_rfc7386() {
    let target = vmap! {"a" => vmap! {"b" => 1i64, "c" => vlist![1i64, 2i64]}, "d" => "keep", "e" => 0i64};
    let patch = vmap! {"a" => vmap! {"b" => 2i64, "c" => vlist![3i64]}, "e" => Value::Null, "f" => vmap! {"g" => true}};

    assert_eq!(
        merge_patch(Some(&target), &patch),
        vmap! {"a" => vmap! {"b" => 2i64, "c" => vlist![3i64]}, "d" => "keep", "f" => vmap! {"g" => true}}
    );
    assert_eq!(
        target,
        vmap! {"a" => vmap! {"b" => 1i64, "c" => vlist![1i64, 2i64]}, "d" => "keep", "e" => 0i64}
    );
}

#[test]
fn patch_base_must_be_an_earlier_version() {
    for base in [r#""0.5.0""#, r#""0.6.0""#, r#""0.4""#, r#""not-a-version""#, "5"] {
        let store = SchemaStore::new([("0.5.0", "system", format!("{{\"{BASE_KEY}\": {base}}}"))]);

        let message = value_error(store.composed_schema("system", "0.5.0"));
        assert!(message.contains("must name an earlier version"), "{message}");
    }
    let store = SchemaStore::new([("0.5.0", "system", r#"{"$base": "0.6.0"}"#)]);
    assert_eq!(
        value_error(store.composed_schema("system", "0.5.0")),
        "0.5.0/system.json: '$base' must name an earlier version, got '0.6.0'"
    );
}

#[test]
fn schema_file_must_be_an_object() {
    let store = SchemaStore::new([("0.5.0", "system", "[]")]);

    let message = value_error(store.composed_schema("system", "0.5.0"));
    assert_eq!(message, "0.5.0/system.json: schema must be a JSON object, got list");
}

#[test]
fn schema_file_that_is_no_json_is_reported_with_its_path() {
    let store = SchemaStore::new([("0.5.0", "system", "{")]);

    match store.load_schema("system", "0.5.0") {
        Err(LoadSchemaError::JsonDecode(message)) => {
            assert!(
                message.starts_with("Invalid JSON in schema file 0.5.0/system.json: "),
                "{message}"
            );
        }
        other => panic!("expected a JSON error, got {other:?}"),
    }
}

#[test]
fn patch_base_in_another_spelling_names_the_canonical_folder() {
    let store = SchemaStore::new([
        ("0.4.0", "system", r#"{"type": "object"}"#),
        ("0.5.0", "system", r#"{"$base": "v0.4.0", "title": "patched"}"#),
    ]);

    assert_eq!(
        *store.composed_schema("system", "0.5.0").unwrap(),
        vmap! {"type" => "object", "title" => "patched"}
    );
}

#[test]
fn patch_base_must_exist() {
    let store = SchemaStore::new([("0.5.0", "system", r#"{"$base": "0.4.0"}"#)]);

    let message = value_error(store.composed_schema("system", "0.5.0"));
    assert_eq!(message, "0.5.0/system.json: base schema system 0.4.0 does not exist");
}

#[test]
fn version_resolution() {
    let cases = [
        // exact file
        ("system", "0.3.2", "0.3.2"),
        ("node", "0.4.1", "0.4.1"),
        ("node", "0.5.0", "0.5.0"),
        // no file at the declared version: closest older version
        ("node", "0.3.1", "0.3.0"),
        ("module", "0.4.1", "0.4.0"),
        ("parameter_set", "0.4.1", "0.4.0"),
        ("module", "0.5.0", "0.5.0"),
        ("parameter_set", "0.5.0", "0.5.0"),
        ("node", "0.9.0", "0.5.0"),
        // declared version older than any file: oldest available
        ("node", "0.1.0", "0.2.1"),
        // other spellings of a version resolve as its canonical form
        ("system", "v0.5.0", "0.5.0"),
        ("system", "V0.4.0", "0.4.0"),
        ("node", " v0.4.0 ", "0.4.0"),
        ("node", "0.4.1 ", "0.4.1"),
        ("module", "v0.4.1", "0.4.0"),
    ];
    for (entity, declared, resolved) in cases {
        assert_eq!(
            resolve_schema_version(entity, declared),
            resolved,
            "{entity} {declared}"
        );
    }
}

#[test]
fn version_resolution_skips_newer_versions() {
    let store = SchemaStore::new(["0.3.0", "0.4.1", "0.6.0"].map(|version| (version, "node", "{}")));
    let cases = [
        ("0.4.0", "0.3.0"),
        ("0.5.0", "0.4.1"),
        ("0.5.3", "0.4.1"),
        ("0.6.0", "0.6.0"),
        ("0.7.0", "0.6.0"),
        ("0.2.0", "0.3.0"),
        ("v0.6.0", "0.6.0"),
    ];
    for (declared, resolved) in cases {
        assert_eq!(store.resolve_schema_version("node", declared), resolved, "{declared}");
    }
}

#[test]
fn version_resolution_ignores_folders_of_another_spelling() {
    let store = SchemaStore::new(["0.3.0", "v0.4.0"].map(|version| (version, "node", "{}")));

    assert_eq!(store.resolve_schema_version("node", "0.4.0"), "0.3.0");
}

#[test]
fn version_without_a_schema_states_the_file_it_looked_for() {
    match load_schema("node", "1.0.0") {
        Err(LoadSchemaError::FileNotFound(message)) => assert_eq!(
            message,
            "Schema file not found for node version 1.0.0 (resolved to 1.0.0): 1.0.0/node.json"
        ),
        other => panic!("expected a missing file, got {other:?}"),
    }
    assert_eq!(
        *load_schema("ee_architecture", "1.0.0").unwrap(),
        vmap! {"type" => "object"}
    );
}
