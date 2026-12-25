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

//! What the front end reads besides design entities: the workspace root of a manifest directory, a node design
//! on its own, numbers in exponent notation, and the parameter sets of a component.

mod common;

use awsd_base::log::{self, Level};
use awsd_base::paths::canonical_path;
use awsd_base::{vlist, vmap, Value};
use awsd_model::model::config::{component_parameter_sets, Component, ConfigCommon, SystemConfig};
use awsd_model::parser::yaml_parser::yaml_parser;
use awsd_model::registry::node_design::{load_node_design, NodeDesignError};
use awsd_model::registry::variant_resolver::SystemVariantResolver;
use awsd_model::workspace::manifest::read_workspace_root;
use awsd_schema::{get_semantic_checks, validate_against_schema};

use common::{fixtures_dir, text, write, write_node, TempDir};

fn write_package_map(manifest_dir: &std::path::Path, workspace_root: Option<&str>) {
    let mut payload = String::from("package_map: {}\n");
    if let Some(workspace_root) = workspace_root {
        payload.push_str(&format!("workspace_root: '{workspace_root}'\n"));
    }
    write(&manifest_dir.join("_package_map.yaml"), &payload);
}

// test_path_utils.py

#[test]
fn test_read_workspace_root_returns_recorded_root() {
    let tmp = TempDir::new("recorded_root");
    let manifest_dir = tmp.join("resource");
    write_package_map(&manifest_dir, Some(&text(tmp.path())));
    assert_eq!(
        read_workspace_root(&text(&manifest_dir)).unwrap(),
        Some(canonical_path(&text(tmp.path())))
    );
}

#[test]
fn test_read_workspace_root_none_when_root_is_stale() {
    let tmp = TempDir::new("stale_root");
    let manifest_dir = tmp.join("resource");
    write_package_map(&manifest_dir, Some("/nonexistent/build/machine/ws"));
    let (root, records) = log::capture(|| read_workspace_root(&text(&manifest_dir)).unwrap());
    assert_eq!(root, None);
    let warnings: Vec<&log::Record> = records.iter().filter(|record| record.level == Level::Warning).collect();
    assert_eq!(warnings.len(), 1);
    assert_eq!(
        warnings[0].message,
        format!(
            "Recorded workspace root '/nonexistent/build/machine/ws' does not exist; resolving relative manifest \
             paths against {}",
            text(&manifest_dir)
        )
    );
}

#[test]
fn test_read_workspace_root_none_when_unrecorded() {
    let tmp = TempDir::new("unrecorded_root");
    let manifest_dir = tmp.join("resource");
    write_package_map(&manifest_dir, None);
    assert_eq!(read_workspace_root(&text(&manifest_dir)).unwrap(), None);
    assert_eq!(read_workspace_root(&text(&tmp.join("missing"))).unwrap(), None);
}

// test_design_only_node.py

#[test]
fn test_design_only_node_is_read_on_its_own() {
    let design = fixtures_dir().join("design_only/tools_pkg/PoseTool.node.yaml");
    let node = load_node_design(&text(&design), &[], None)
        .map_err(NodeDesignError::into_error)
        .unwrap();
    let node = node.as_node().unwrap();
    assert_eq!(node.common.full_name, "PoseTool.node");
    assert!(node.design_only());
}

#[test]
fn a_node_variant_read_on_its_own_is_merged_onto_the_base_of_its_package() {
    let tmp = TempDir::new("node_design_variant");
    let base = write_node(&tmp.join("pkg"), "Demo", "pkg");
    let variant = tmp.join("pkg/Demo_fast.node.yaml");
    write(
        &variant,
        "autoware_system_design_format: 0.4.0\n\nname: Demo_fast.node\nbase: Demo.node\noverride:\n  \
         param_values:\n    - name: rate\n      type: double\n      value: 20.0\n",
    );
    let no_base = load_node_design(&text(&variant), &[], None).unwrap_err();
    let NodeDesignError::BaseNotFound(error) = no_base else {
        panic!("the base of the variant is not among the searched files");
    };
    assert_eq!(error.message, "The base of Demo_fast.node is not found: Demo.node");

    let node = load_node_design(&text(&variant), &[text(&base), text(&variant)], None)
        .map_err(NodeDesignError::into_error)
        .unwrap();
    let node = node.as_node().unwrap();
    assert_eq!(node.common.full_name, "Demo_fast.node");
    assert_eq!(node.package_name.as_deref(), Some("pkg"));
    let values = node.param_values.as_ref().unwrap();
    assert_eq!(values.len(), 1);
    assert_eq!(
        (values[0].name.as_str(), &values[0].value),
        ("rate", &Value::Float(20.0))
    );

    let workspace_files = || vec![text(&base)];
    let node = load_node_design(&text(&variant), &[], Some(&workspace_files))
        .map_err(NodeDesignError::into_error)
        .unwrap();
    assert_eq!(node.as_node().unwrap().package_name.as_deref(), Some("pkg"));
}

// test_parameter_types.py

#[test]
fn test_plain_exponent_notation_is_a_float_and_quoted_is_text() {
    let data = yaml_parser()
        .load_config_from_string(
            "plain: 1e-8\nno_sign: 1.5e3\nupper: -2E+3\nquoted: \"1e-8\"\nword: v1e5\nlisted: [1e-3, 2.0]\n",
        )
        .unwrap();
    assert_eq!(
        data,
        vmap! {
            "plain" => 1e-08,
            "no_sign" => 1500.0,
            "upper" => -2000.0,
            "quoted" => "1e-8",
            "word" => "v1e5",
            "listed" => vlist![0.001, 2.0],
        }
    );
}

// test_schema_semantics.py

fn issues(entity_type: &str, config: Value) -> Vec<(Option<String>, String)> {
    let Value::Map(mut config) = config else {
        panic!("a design is a mapping");
    };
    let mut design = awsd_base::Map::new();
    design.insert("autoware_system_design_format", "0.5.0");
    design.extend(config.iter().map(|(key, value)| (key.clone(), value.clone())));
    config = design;
    let version = Value::from("0.5.0");
    let mut found = validate_against_schema(&Value::Map(config.clone()), Some(entity_type), Some(&version), None);
    for check in get_semantic_checks(entity_type) {
        found.extend(check(&config).unwrap());
    }
    found
        .into_iter()
        .map(|issue| (issue.yaml_path, issue.message))
        .collect()
}

fn system(components: Value) -> Value {
    vmap! {
        "name" => "A.system",
        "modes" => vlist![vmap! {"name" => "Sim"}],
        "components" => components,
        "connections" => vlist![],
    }
}

#[test]
fn test_component_takes_parameter_sets() {
    let component = vmap! {
        "name" => "a",
        "entity" => "A.module",
        "parameter_sets" => vlist!["X.parameter_set", "Y.parameter_set"],
    };
    assert_eq!(issues("system", system(vlist![component.clone()])), []);
    assert_eq!(
        component_parameter_sets(&component).unwrap(),
        [Value::from("X.parameter_set"), Value::from("Y.parameter_set")]
    );
    assert_eq!(
        component_parameter_sets(&vmap! {"parameter_set" => "X.parameter_set"}).unwrap(),
        [Value::from("X.parameter_set")]
    );
}

#[test]
fn test_parameter_sets_wins_over_parameter_set() {
    let component = vmap! {
        "name" => "a",
        "entity" => "A.module",
        "parameter_sets" => vlist![],
        "parameter_set" => vlist!["X.parameter_set"],
    };
    assert_eq!(issues("system", system(vlist![component.clone()])), []);
    let (parsed, records) = log::capture(|| Component::from_dict(&component).unwrap());
    assert!(parsed.parameter_sets.is_empty());
    assert!(records.iter().any(|record| record
        .message
        .contains("Component 'a' gives both 'parameter_sets' and 'parameter_set'")));
}

#[test]
fn test_system_variant_overrides_and_removes_arguments() {
    let mut config = SystemConfig {
        common: ConfigCommon::new("A", "A.system", "system", vmap! {}, ""),
        arguments: vlist![vmap! {"name" => "vehicle_id"}, vmap! {"name" => "map_path"}],
        variable_files: vlist![vmap! {"name" => "info", "value" => "a.yaml"}],
        ..Default::default()
    };
    SystemVariantResolver
        .resolve(
            &mut config,
            &vmap! {
                "override" => vmap! {"arguments" => vlist![vmap! {"name" => "sensor_model"}]},
                "remove" => vmap! {
                    "arguments" => vlist![vmap! {"name" => "map_path"}],
                    "variable_files" => vlist![vmap! {"name" => "info"}],
                },
            },
        )
        .unwrap();
    assert_eq!(
        config.arguments,
        vlist![vmap! {"name" => "vehicle_id"}, vmap! {"name" => "sensor_model"}]
    );
    assert_eq!(config.variable_files, vlist![]);
}
