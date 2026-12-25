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

//! Parameters and parameter files of an instance as its launcher takes them.

use awsd_base::log::{capture, Level};
use awsd_base::{vlist, Result, Value};
use awsd_build::builder::parameters::launch_parameters::{
    has_launch_time_substitution, has_substitution, LaunchParameters,
};
use awsd_build::builder::parameters::parameter_resolver::ParameterResolver;
use awsd_model::model::parameters::{Parameter, ParameterFile, ParameterType};
use indexmap::IndexMap;

/// What a parameter manager gives the launch parameters.
struct Manager {
    parameters: Vec<Parameter>,
    files: Vec<ParameterFile>,
    resolver: Option<ParameterResolver>,
}

impl LaunchParameters for Manager {
    fn parameter_list(&self) -> &[Parameter] {
        &self.parameters
    }

    fn parameter_file_list(&self) -> &[ParameterFile] {
        &self.files
    }

    fn parameter_resolver(&self) -> Option<&ParameterResolver> {
        self.resolver.as_ref()
    }

    fn get_package_name(&self) -> Option<String> {
        Some("demo_pkg".to_string())
    }

    fn resolve_parameter_file_path(&self, path: &str, _package: Option<&str>, _is_override: bool) -> Result<String> {
        Ok(match &self.resolver {
            Some(resolver) => resolver.resolve_string(path, None),
            None => path.to_string(),
        })
    }
}

fn parameter(name: &str, value: Value, parameter_type: ParameterType) -> Parameter {
    let mut parameter = Parameter::new(name, value, &Value::Null);
    parameter.parameter_type = parameter_type;
    parameter
}

fn file(name: &str, path: &str, parameter_type: ParameterType) -> ParameterFile {
    let mut file = ParameterFile::new(name, path);
    file.parameter_type = parameter_type;
    file.is_override = parameter_type != ParameterType::DefaultFile;
    file
}

fn manager(parameters: Vec<Parameter>, files: Vec<ParameterFile>) -> Manager {
    let packages: IndexMap<String, String> = [("known_pkg".to_string(), "/opt/known_pkg".to_string())].into();
    Manager {
        parameters,
        files,
        resolver: Some(ParameterResolver::new(&vlist![], &packages).expect("resolver")),
    }
}

fn reprs(entries: &[Value]) -> Vec<String> {
    entries.iter().map(Value::py_repr).collect()
}

#[test]
fn values_come_in_priority_order_with_their_types() {
    let mut text = parameter("frame", Value::from("base_link"), ParameterType::Override);
    text.allow_substs = false;
    let manager = manager(
        vec![
            text,
            parameter("rate", Value::from(10i64), ParameterType::Default),
            parameter("unset", Value::Null, ParameterType::Default),
            parameter("use_sim_time", Value::from(true), ParameterType::Global),
        ],
        Vec::new(),
    );
    assert_eq!(
        reprs(&manager.get_parameters_for_launch()),
        [
            "{'name': 'use_sim_time', 'value': True, 'type': 'bool', 'parameter_type': 'global'}",
            "{'name': 'rate', 'value': 10, 'type': 'int', 'parameter_type': 'default'}",
            "{'name': 'frame', 'value': 'base_link', 'type': 'string', 'parameter_type': 'override', \
             'allow_substs': False}",
        ]
    );
}

#[test]
fn a_name_whose_effective_value_is_an_empty_list_is_omitted() {
    let manager = manager(
        vec![
            parameter("ids", vlist![1i64, 2i64], ParameterType::Default),
            parameter("ids", vlist![], ParameterType::Override),
            parameter("names", vlist![], ParameterType::Default),
            parameter("names", vlist!["a"], ParameterType::Override),
            parameter("rate", Value::from(1.5), ParameterType::Default),
        ],
        Vec::new(),
    );
    let (values, records) = capture(|| manager.get_parameters_for_launch());
    assert_eq!(
        reprs(&values),
        [
            "{'name': 'rate', 'value': 1.5, 'type': 'double', 'parameter_type': 'default'}",
            "{'name': 'names', 'value': ['a'], 'type': 'string_array', 'parameter_type': 'override'}",
        ]
    );
    let debug: Vec<&str> = records
        .iter()
        .filter(|record| record.level == Level::Debug)
        .map(|record| record.message.as_str())
        .collect();
    assert_eq!(
        debug,
        ["Parameter 'ids' resolves to an empty list; omitted so the node default applies."]
    );
}

#[test]
fn default_files_are_listed_only_when_they_load_at_launch() {
    let manager = manager(
        Vec::new(),
        vec![
            file("mode", "$(var mode_params)", ParameterType::ModeFile),
            file("expanded", "config/default.param.yaml", ParameterType::DefaultFile),
            file(
                "late",
                "$(var vehicle_params)/vehicle.param.yaml",
                ParameterType::DefaultFile,
            ),
            file(
                "known",
                "$(find-pkg-share known_pkg)/a.param.yaml",
                ParameterType::DefaultFile,
            ),
            file(
                "unknown",
                "$(find-pkg-share other_pkg)/b.param.yaml",
                ParameterType::DefaultFile,
            ),
            file("override", "/abs/override.param.yaml", ParameterType::OverrideFile),
        ],
    );
    let ((files, launch_time), _) = capture(|| {
        (
            manager.get_parameter_files_for_launch().expect("files"),
            manager.get_launch_time_parameter_files().expect("files"),
        )
    });
    let names = |entries: &[Value]| -> Vec<String> {
        entries
            .iter()
            .map(|entry| entry.get("name").map(Value::py_str).unwrap_or_default())
            .collect()
    };
    assert_eq!(names(&files), ["mode", "late", "unknown", "override"]);
    assert_eq!(names(&launch_time), ["late", "unknown", "mode"]);
    assert_eq!(
        files[1].py_repr(),
        "{'name': 'late', 'path': '$(var vehicle_params)/vehicle.param.yaml', 'allow_substs': True, \
         'parameter_type': 'default_file'}"
    );
}

#[test]
fn a_substitution_of_a_known_package_is_expanded_at_build_time() {
    let known: IndexMap<String, String> = [("a_pkg".to_string(), "/opt/a_pkg".to_string())].into();
    assert!(!has_substitution(None));
    assert!(!has_substitution(Some("config/a.yaml")));
    assert!(has_substitution(Some("$(var x)/a.yaml")));
    assert!(!has_launch_time_substitution(None, None));
    assert!(!has_launch_time_substitution(
        Some("$(find-pkg-share any_pkg)/a.yaml"),
        None
    ));
    assert!(!has_launch_time_substitution(
        Some("$(find-pkg-share a_pkg )/a.yaml"),
        Some(&known)
    ));
    assert!(has_launch_time_substitution(
        Some("$(find-pkg-share b_pkg)/a.yaml"),
        Some(&known)
    ));
    assert!(has_launch_time_substitution(
        Some("$(find-pkg-share $(var p))/a.yaml"),
        None
    ));
    assert!(has_launch_time_substitution(Some("$(var x)/a.yaml"), Some(&known)));
}
