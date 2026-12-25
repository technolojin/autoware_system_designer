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

//! Cached YAML data is isolated from mutation by its consumers.

mod common;

use awsd_base::{vlist, vmap, Mark, Value};
use awsd_model::parser::data_parser::ConfigParser;
use awsd_model::parser::yaml_parser::YamlParser;

use common::{fixtures_dir, text, write, TempDir};

#[test]
fn test_cache_hit_is_unaffected_by_mutation_of_earlier_result() {
    let tmp = TempDir::new("cache_hit");
    let path = tmp.join("x.yaml");
    write(&path, "a: [1, 2]\nb: {c: 3}\n");
    let parser = YamlParser::new(Some(true));
    let expected = vmap! {"a" => vlist![1i64, 2i64], "b" => vmap! {"c" => 3i64}};

    let mut first = parser.load_config(&text(&path)).unwrap();
    if let Value::Map(first) = &mut first {
        first.remove("a");
        first.insert("b", vmap! {"c" => 0i64});
    }

    assert_eq!(parser.load_config(&text(&path)).unwrap(), expected);

    let (mut with_source, _) = parser.load_config_with_source(&text(&path)).unwrap();
    if let Value::Map(with_source) = &mut with_source {
        with_source.retain(|_, _| false);
    }
    assert_eq!(parser.load_config_with_source(&text(&path)).unwrap().0, expected);
}

#[test]
fn test_cache_entry_follows_the_file_on_disk() {
    let tmp = TempDir::new("cache_entry");
    let path = tmp.join("x.yaml");
    write(&path, "a: 1\n");
    let parser = YamlParser::new(Some(true));

    assert_eq!(parser.load_config(&text(&path)).unwrap(), vmap! {"a" => 1i64});
    write(&path, "a: 22\n");

    assert_eq!(parser.load_config(&text(&path)).unwrap(), vmap! {"a" => 22i64});
    assert_eq!(
        parser.load_config_with_source(&text(&path)).unwrap().0,
        vmap! {"a" => 22i64}
    );
}

#[test]
fn test_entity_file_parses_repeatedly_with_cache() {
    let talker = fixtures_dir().join("single_node/demo_pkg/Talker.node.yaml");
    let parser = ConfigParser::new(false);

    let first = parser.parse_entity_file(&text(&talker)).unwrap();
    let second = parser.parse_entity_file(&text(&talker)).unwrap();

    let names = |config: &awsd_model::model::config::Config| -> Vec<String> {
        config.outputs().iter().map(|port| port.name.clone()).collect()
    };
    assert!(!names(&first).is_empty());
    assert_eq!(names(&second), names(&first));
}

#[test]
fn test_data_and_source_map_come_from_one_document() {
    let parser = YamlParser::new(Some(false));

    let (data, source_map) = parser
        .load_config_from_string_with_source("a:\n  - x\n  - k/1: 2\n")
        .unwrap();

    assert_eq!(data, vmap! {"a" => vlist!["x", vmap! {"k/1" => 2i64}]});
    assert_eq!(source_map["/a/0"], Mark { line: 2, column: 5 });
    assert_eq!(source_map["/a/1/k~11"], Mark { line: 3, column: 10 });
    let (data, source_map) = parser.load_config_from_string_with_source("").unwrap();
    assert_eq!(data, vmap! {});
    assert!(source_map.is_empty());
}

#[test]
fn test_syntax_error_quotes_the_offending_line() {
    let parser = YamlParser::new(Some(false));

    let error = parser.load_config_from_string("a: [1, 2\nb: 3\n").unwrap_err();

    assert!(error.is_validation());
    assert!(error.message.contains("line 2, column 2"), "{}", error.message);
    assert!(error.message.contains("b: 3"), "{}", error.message);
}

#[test]
fn test_peek_reads_a_top_level_value() {
    let tmp = TempDir::new("peek");
    let path = tmp.join("x.yaml");
    write(&path, "a: 1\n");
    let parser = YamlParser::new(Some(true));

    assert_eq!(parser.peek(&text(&path), "a").unwrap(), Value::Int(1));
    assert_eq!(parser.peek(&text(&path), "missing").unwrap(), Value::Null);

    write(&path, "- 1\n- 22\n");
    assert!(parser.peek(&text(&path), "a").unwrap_err().is_validation());
}
