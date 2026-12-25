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

//! Variables of a resolver: the defaults a system gives, variable files and the values of parameters.

mod common;

use awsd_base::log::capture;
use awsd_base::{vlist, vmap, ErrorKind, SourceLocation, Value};
use awsd_build::builder::parameters::parameter_resolver::ParameterResolver;
use indexmap::IndexMap;

use common::{warnings, TempDir};

fn resolver(variables: Value) -> ParameterResolver {
    let packages: IndexMap<String, String> = [("demo_pkg".to_string(), "/opt/demo_pkg".to_string())].into();
    ParameterResolver::new(&variables, &packages).expect("resolver")
}

fn variables(resolver: &ParameterResolver) -> Vec<String> {
    resolver
        .variable_map()
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect()
}

#[test]
fn values_are_kept_as_their_text() {
    let resolver = resolver(vlist![
        vmap! {"name" => "count", "value" => 3i64},
        vmap! {"name" => "ratio", "value" => 0.5},
        vmap! {"name" => "enabled", "value" => true},
        vmap! {"name" => "ids", "value" => vlist![1i64, 2i64]},
        vmap! {"name" => "unset", "value" => Value::Null},
        vmap! {"value" => "nameless"},
        vmap! {"name" => "", "value" => "empty name"},
        vmap! {"name" => "count", "value" => 4i64}
    ]);
    assert_eq!(
        variables(&resolver),
        ["count=4", "ratio=0.5", "enabled=True", "ids=[1, 2]"]
    );
    assert_eq!(
        resolver.resolve_string("$(var count)/$(var ratio)/$(var enabled)/$(var ids)", None),
        "4/0.5/True/[1, 2]"
    );
}

#[test]
fn an_entry_that_is_no_mapping_fails_as_in_the_interpreter() {
    let error = ParameterResolver::new(&vlist!["text"], &IndexMap::new()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unexpected);
    assert_eq!(error.message, "'str' object has no attribute 'get'");
    let error = ParameterResolver::new(&Value::from(5i64), &IndexMap::new()).unwrap_err();
    assert_eq!(error.message, "'int' object is not iterable");
    let error = ParameterResolver::new(
        &vlist![vmap! {"name" => vlist![1i64], "value" => 1i64}],
        &IndexMap::new(),
    )
    .unwrap_err();
    assert_eq!(error.message, "unhashable type: 'list'");
}

#[test]
fn substitutions_nest_and_resolve_in_order() {
    std::env::set_var("ASD_RESOLVER_TEST_MODEL", "sample");
    let resolver = resolver(vlist![
        vmap! {"name" => "pkg", "value" => "demo_pkg"},
        vmap! {"name" => "model", "value" => "$(env ASD_RESOLVER_TEST_MODEL)_vehicle"},
        vmap! {"name" => "loop_a", "value" => "$(var loop_b)"},
        vmap! {"name" => "loop_b", "value" => "$(var loop_a)x"}
    ]);
    let (resolved, records) = capture(|| {
        [
            resolver.resolve_string("$(find-pkg-share $(var pkg))/config/$(var model).yaml", None),
            resolver.resolve_string("$(find-pkg-share missing_pkg)/a.yaml", None),
            resolver.resolve_string("$(eval 2 * (1 + 3))/$(eval (1 + )", None),
            resolver.resolve_string("$(var loop_a)", None),
        ]
    });
    assert_eq!(
        resolved,
        [
            "/opt/demo_pkg/config/sample_vehicle.yaml",
            "$(find-pkg-share missing_pkg)/a.yaml",
            "8/$(eval (1 + )",
            "$(var loop_a)xxxxx",
        ]
    );
    let warnings = warnings(&records);
    assert_eq!(
        warnings[0],
        "Package not found in manifest: $(find-pkg-share missing_pkg)"
    );
    assert_eq!(
        warnings[1],
        "Unbalanced parentheses in eval substitution: $(eval (1 + )"
    );
    assert_eq!(
        warnings.last().map(String::as_str),
        Some("Possible circular reference in parameter resolution: $(var loop_a)")
    );
}

#[test]
fn a_failed_expression_is_warned_with_its_source() {
    let resolver = resolver(vlist![]);
    let source = SourceLocation {
        file_path: Some("/nowhere/demo.node.yaml".into()),
        yaml_path: Some("/parameters/0/value".to_string()),
        line: Some(7),
        column: Some(3),
    };
    let (resolved, records) = capture(|| resolver.resolve_string("$(eval 1 / 0)", Some(&source)));
    assert_eq!(resolved, "$(eval 1 / 0)");
    assert_eq!(
        warnings(&records),
        ["Failed to evaluate expression '$(eval 1 / 0)': division by zero \
          (source= /nowhere/demo.node.yaml:7:3  yaml_path=/parameters/0/value)"]
    );
}

#[test]
fn strings_inside_lists_and_mappings_are_resolved() {
    let resolver = resolver(vlist![vmap! {"name" => "n", "value" => 2i64}]);
    let value = vmap! {
        "text" => "$(var n)",
        "list" => vlist!["$(eval $(var n) + 1)", 5i64, vlist!["$(var n)"]],
        "number" => 1.5,
        "flag" => true,
        "none" => Value::Null,
    };
    assert_eq!(
        resolver.resolve_parameter_value(&value, None).py_repr(),
        "{'text': '2', 'list': ['3', 5, ['2']], 'number': 1.5, 'flag': True, 'none': None}"
    );
    assert_eq!(resolver.resolve_parameter_file_path("$(var n).yaml", None), "2.yaml");
    assert_eq!(resolver.resolve_string("", None), "");
}

#[test]
fn system_variables_are_defaults_of_the_deployment() {
    let resolver = resolver(vlist![
        vmap! {"name" => "set", "value" => "deployment"},
        vmap! {"name" => "empty", "value" => ""}
    ]);
    resolver
        .load_system_variables(&vlist![
            vmap! {"name" => "set", "value" => "system"},
            vmap! {"name" => "empty", "value" => "system"},
            vmap! {"name" => "new", "value" => 1i64}
        ])
        .expect("variables");
    resolver.load_system_variables(&Value::Null).expect("no variables");
    assert_eq!(variables(&resolver), ["set=deployment", "empty=system", "new=1"]);

    let copy = resolver.copy();
    copy.set_variable("new", "2");
    assert_eq!(copy.resolve_string("$(var new)", None), "2");
    assert_eq!(resolver.resolve_string("$(var new)", None), "1");
}

#[test]
fn variable_files_give_prefixed_defaults() {
    let tmp = TempDir::new("variable_files");
    let vehicle = tmp.write(
        "vehicle.param.yaml",
        "/**:\n  ros__parameters:\n    wheel_base: 2.79\n    limits:\n      speed: 10\n    name: sample\n",
    );
    let broken = tmp.write("broken.param.yaml", "/**: [unclosed\n");
    let resolver = resolver(vlist![
        vmap! {"name" => "dir", "value" => tmp.path("").trim_end_matches('/')},
        vmap! {"name" => "vehicle.name", "value" => "deployed"}
    ]);
    let files = vlist![
        vmap! {"name" => "vehicle", "value" => "$(var dir)/vehicle.param.yaml"},
        vmap! {"name" => "missing", "value" => "$(var dir)/missing.param.yaml"},
        vmap! {"name" => "late", "value" => "$(var undeclared)/late.param.yaml"},
        vmap! {"name" => "broken", "value" => broken.clone()},
        vmap! {"name" => "", "value" => "x"}
    ];
    let (read, records) = capture(|| resolver.load_system_variable_files(&files).expect("files"));
    assert_eq!(read, [vehicle]);
    assert_eq!(
        variables(&resolver)[1..],
        [
            "vehicle.name=deployed",
            "vehicle.wheel_base=2.79",
            "vehicle.limits.speed=10"
        ]
    );
    let warnings = warnings(&records);
    assert_eq!(warnings.len(), 5, "{warnings:?}");
    assert!(warnings[0].starts_with("System variable file not found: "));
    assert!(warnings[1].starts_with("Undefined variable: $(var undeclared)"));
    assert_eq!(
        warnings[2],
        "Could not resolve path for system variable file: $(var undeclared)/late.param.yaml"
    );
    assert!(warnings[3].starts_with(&format!("Failed to load system variable file {broken}: ")));
    assert_eq!(
        warnings[4],
        "Skipping invalid system variable file entry: {'name': '', 'value': 'x'}"
    );

    let error = resolver
        .load_system_variable_files(&vlist![vmap! {"name" => "n", "value" => 5i64}])
        .unwrap_err();
    assert_eq!(error.message, "'int' object has no attribute 'startswith'");
    assert!(resolver.load_system_variable_files(&vlist![]).expect("none").is_empty());
}
