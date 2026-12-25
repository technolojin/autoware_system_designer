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

//! Tests of the JSON Schema validator against the errors python-jsonschema 4.10.3 reports.
//!
//! `fixtures/python_jsonschema_errors.jsonl` holds, per line, a schema, an instance, every error of
//! `iter_errors` in order (message, path from the root, keyword, context) and the error `best_match` picks.
//! Additional properties come in the order of the instance; python-jsonschema walks them as a set of strings,
//! in an order that changes from run to run.

use std::sync::Arc;

use awsd_base::{json, vmap, Map, Value};
use awsd_schema::jsonschema::{best_match, python_pattern, Dialect, ValidationError, Validator};

const REFERENCE: &str = include_str!("fixtures/python_jsonschema_errors.jsonl");

fn validator(schema: &str) -> Validator {
    Validator::new(Arc::new(json::loads(schema).unwrap())).unwrap()
}

fn refusal(schema: &str) -> String {
    Validator::new(Arc::new(json::loads(schema).unwrap())).unwrap_err()
}

/// An error in the form of the fixture, with its path from the root.
fn shown(error: &ValidationError, parent: &[Value]) -> Value {
    let path: Vec<Value> = parent.iter().chain(&error.path).cloned().collect();
    let context: Vec<Value> = error.context.iter().map(|inner| shown(inner, &path)).collect();
    vmap! {
        "message" => error.message.clone(),
        "path" => path.iter().map(Value::py_str).collect::<Vec<String>>(),
        "validator" => error.validator.clone(),
        "context" => Value::List(context),
    }
}

#[test]
fn errors_and_best_match_are_those_of_python_jsonschema() {
    let mut cases = 0;
    for line in REFERENCE.lines() {
        let case = json::loads(line).unwrap();
        let schema = case.get("schema").unwrap();
        let instance = case.get("instance").unwrap();
        let validator = Validator::new(Arc::new(schema.clone())).unwrap();

        let errors = validator.iter_errors(instance).unwrap();
        let found = Value::List(errors.iter().map(|error| shown(error, &[])).collect());
        assert_eq!(&found, case.get("errors").unwrap(), "errors of {line}");

        let best = best_match(&errors).map_or(Value::Null, |best| {
            vmap! {
                "message" => best.error.message.clone(),
                "path" => best.absolute_path.iter().map(Value::py_str).collect::<Vec<String>>(),
            }
        });
        assert_eq!(&best, case.get("best").unwrap(), "best match of {line}");
        assert_eq!(validator.is_valid(instance).unwrap(), errors.is_empty());
        cases += 1;
    }
    assert_eq!(cases, 15);
}

#[test]
fn valid_instance_has_no_error() {
    let validator = validator(r#"{"type": "object", "properties": {"a": {"type": ["integer", "null"]}}}"#);
    let instance = json::loads(r#"{"a": 2.0, "b": [1]}"#).unwrap();
    assert_eq!(validator.iter_errors(&instance).unwrap(), []);
    assert!(best_match(&[]).is_none());
    assert_eq!(validator.dialect(), Dialect::Draft202012);
}

#[test]
fn keyword_outside_the_supported_ones_is_refused() {
    assert_eq!(
        refusal(r#"{"properties": {"a": {"format": "uri"}}}"#),
        "#/properties/a: unsupported keyword 'format'"
    );
    assert_eq!(
        refusal(r#"{"patternProperties": {}}"#),
        "#: unsupported keyword 'patternProperties'"
    );
    assert_eq!(
        refusal(r#"{"definitions": {"d": {"items": {"minLength": 1}}}}"#),
        "#/definitions/d/items: unsupported keyword 'minLength'"
    );
    assert!(refusal(r#"{"$schema": "http://json-schema.org/draft-04/schema#"}"#).starts_with("unsupported '$schema'"));
    assert_eq!(refusal(r#"{"type": "text"}"#), "#/type: 'text' names no type");
    assert_eq!(
        refusal(r##"{"items": {"$ref": "#/definitions/missing"}}"##),
        "#/items/$ref: Unresolvable JSON pointer: 'definitions/missing'"
    );
    assert!(refusal(r##"{"$ref": "other.json#/a"}"##).contains("only references into the same schema"));
    assert_eq!(
        refusal(r#"{"properties": {"a": {"$id": "x"}}}"#),
        "#/properties/a: unsupported keyword '$id' below the root of a schema"
    );
    // Annotations are no keywords, and the siblings of a draft-07 reference are not read at all.
    validator(r#"{"title": "t", "description": "d", "default": 1, "$comment": "c", "$id": "x", "definitions": {}}"#);
    validator(
        r##"{"$schema": "http://json-schema.org/draft-07/schema#", "definitions": {"d": {}},
             "properties": {"a": {"$ref": "#/definitions/d", "format": "uri"}}}"##,
    );
}

#[test]
fn pattern_searches_as_python_does() {
    let matches = |pattern: &str, text: &str| python_pattern(pattern).unwrap().is_match(text);
    // `$` also matches before a newline that ends the text.
    assert!(matches("^[a-z]+$", "abc"));
    assert!(matches("^[a-z]+$", "abc\n"));
    assert!(!matches("^[a-z]+$", "abc\n\n"));
    assert!(!matches("^[a-z]+$", "abc\nd"));
    assert!(matches("^$", "\n"));
    // A search, not a match of the whole text.
    assert!(matches("^/", "/a/b"));
    assert!(matches("b", "abc"));
    // A negated class takes a newline, a dot does not.
    assert!(matches("^[^/]+/msg/[^/]+$", "a\nb/msg/C"));
    assert!(!matches("^a.b$", "a\nb"));
    assert!(matches(r"^\d+\.\d+$", "1.٥"));
}

#[test]
fn pattern_python_reads_in_another_sense_is_refused() {
    for pattern in [
        r"\w+",
        r"a\s",
        r"\bword",
        "a$b",
        "(?i)a",
        "(?=a)",
        "(?P<n>a)",
        r"(a)\1",
        "a++",
        "[[:alpha:]]",
        "[a&&b]",
        "a\\",
    ] {
        assert!(python_pattern(pattern).is_err(), "{pattern}");
    }
    assert!(refusal(r#"{"pattern": "\\w"}"#).starts_with(r"#/pattern: unsupported pattern '\\w'"));
}

#[test]
fn every_pattern_of_the_schema_files_is_read() {
    fn patterns(schema: &Value, out: &mut Vec<String>) {
        match schema {
            Value::Map(map) => {
                for (key, value) in map {
                    match (key.as_str(), value) {
                        (Some("pattern"), Value::Str(pattern)) => out.push(pattern.clone()),
                        _ => patterns(value, out),
                    }
                }
            }
            Value::List(items) => items.iter().for_each(|item| patterns(item, out)),
            _ => {}
        }
    }
    let store = awsd_schema::json_schema_loader::SchemaStore::embedded();
    let mut found = Vec::new();
    for (version, entity_type) in store.files() {
        patterns(&store.load_schema(entity_type, version).unwrap(), &mut found);
    }
    found.sort();
    found.dedup();
    assert_eq!(
        found,
        [
            "^(/[a-z][a-z0-9_]*)+$",
            "^/",
            "^[^/]+/(srv|action)/[^/]+$",
            "^[^/]+/msg/[^/]+$",
            "^[a-z][a-z0-9_]*$"
        ]
    );
    for pattern in found {
        python_pattern(&pattern).unwrap();
    }
}

#[test]
fn key_that_is_no_string_is_part_of_messages_and_paths() {
    let validator = validator(r#"{"additionalProperties": {"type": "string"}}"#);
    let mut instance = Map::new();
    instance.insert(1i64, 2i64);
    instance.insert(Value::Null, 3i64);
    let errors = validator.iter_errors(&Value::Map(instance.clone())).unwrap();
    let found: Vec<(&str, Vec<String>)> = errors
        .iter()
        .map(|error| (error.message.as_str(), error.path.iter().map(Value::py_str).collect()))
        .collect();
    // A null key adds nothing to the path, as in the Python validator.
    assert_eq!(
        found,
        [
            ("2 is not of type 'string'", vec!["1".to_string()]),
            ("3 is not of type 'string'", vec![])
        ]
    );

    let closed = self::validator(r#"{"additionalProperties": false}"#);
    let mut numbers = Map::new();
    numbers.insert(10i64, 0i64);
    numbers.insert(2i64, 0i64);
    numbers.insert(true, 0i64);
    let errors = closed.iter_errors(&Value::Map(numbers)).unwrap();
    assert_eq!(
        errors[0].message,
        "Additional properties are not allowed (True, 2, 10 were unexpected)"
    );

    instance.insert("a", 0i64);
    assert_eq!(
        closed.iter_errors(&Value::Map(instance)).unwrap_err(),
        "'<' not supported between instances of 'NoneType' and 'int'"
    );
}

#[test]
fn unique_items_are_told_apart_as_python_jsonschema_tells_them() {
    let validator = validator(r#"{"uniqueItems": true}"#);
    let message = |instance: &str| -> Option<String> {
        let errors = validator.iter_errors(&json::loads(instance).unwrap()).unwrap();
        errors.first().map(|error| error.message.clone())
    };

    assert_eq!(
        message(r#"["b", "a", "b"]"#).unwrap(),
        "['b', 'a', 'b'] has non-unique elements"
    );
    assert_eq!(message("[1, 1.0]").unwrap(), "[1, 1.0] has non-unique elements");
    assert_eq!(message("[true, true]").unwrap(), "[True, True] has non-unique elements");
    assert_eq!(
        message(r#"[{"a": 1}, {"a": 1.0}]"#).unwrap(),
        "[{'a': 1}, {'a': 1.0}] has non-unique elements"
    );
    assert_eq!(
        message(r#"[[1, "a"], [2], [1, "a"]]"#).unwrap(),
        "[[1, 'a'], [2], [1, 'a']] has non-unique elements"
    );
    // A bool is no number, at any depth.
    assert_eq!(message("[1, true]"), None);
    assert_eq!(message(r#"[{"a": 1}, {"a": true}]"#), None);
    assert_eq!(message("[[1], [true]]"), None);
    // The elements are sorted and compared with their neighbours: `[true]` sorts as `[1]` and can stand
    // between two equal elements, which python-jsonschema then takes for unique.
    assert_eq!(
        message("[[1], [1], [true]]").unwrap(),
        "[[1], [1], [True]] has non-unique elements"
    );
    assert_eq!(message("[[1], [true], [1]]"), None);
    assert_eq!(message("[[2], [1], [true], [1]]"), None);
}

#[test]
fn search_for_a_first_error_stops_before_a_later_failure() {
    // Keys of several kinds fail to sort, but `not` and `if` look no further than the first error.
    let schema = r#"{"not": {"required": ["z"], "additionalProperties": false},
                     "if": {"type": "array", "additionalProperties": false}, "then": false}"#;
    let mut instance = Map::new();
    instance.insert(1i64, 0i64);
    instance.insert("a", 0i64);
    assert_eq!(validator(schema).iter_errors(&Value::Map(instance)).unwrap(), []);
}

#[test]
fn reference_that_never_reaches_a_schema_fails() {
    let looping =
        validator(r##"{"definitions": {"a": {"allOf": [{"$ref": "#/definitions/a"}]}}, "$ref": "#/definitions/a"}"##);
    assert_eq!(
        looping.iter_errors(&Value::Null).unwrap_err(),
        "maximum recursion depth exceeded"
    );
}

#[test]
fn nesting_is_followed_as_deep_as_python_follows_it() {
    let schema = r##"{"$schema": "http://json-schema.org/draft-07/schema#",
                      "definitions": {"c": {"type": "object", "properties": {
                          "on": {"type": "string"}, "and": {"type": "array", "items": {"$ref": "#/definitions/c"}}}}},
                      "properties": {"v": {"$ref": "#/definitions/c"}}}"##;
    let nested = |levels: usize| {
        let mut condition = vmap! {"on" => 1i64};
        for _ in 0..levels {
            condition = vmap! {"and" => Value::List(vec![condition])};
        }
        vmap! {"v" => condition}
    };
    // The deepest recursion fits the stack of a thread half the default size.
    let check = move || {
        let validator = validator(schema);
        let errors = validator.iter_errors(&nested(100)).unwrap();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].message, "1 is not of type 'string'");
        assert_eq!(errors[0].path.len(), 202);
        assert_eq!(
            validator.iter_errors(&nested(120)).unwrap_err(),
            "maximum recursion depth exceeded"
        );
    };
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(check)
        .unwrap()
        .join()
        .unwrap();
}
