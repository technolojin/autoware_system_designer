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

//! Declared parameter types reach the launcher: a string stays a string, untyped text is read as YAML.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use awsd_base::Value;
use common::design::{find_all, read_text, replace_in_file, write_text, ValueExt};
use common::pipeline_harness::{run_pipeline, PipelineRun};
use common::TempDir;

const TARGET: &str = "ty_pkg/Typed.system.yaml";

const NODE: &str = "\
autoware_system_design_format: 0.4.0
name: Probe.node
description: Node with typed and untyped parameters.
package:
  name: ty_pkg
  provider: dummy
launch:
  plugin: ty::Probe
  executable: probe_node
  node_output: screen
subscribers: []
publishers: []
param_files:
  - name: defaults_param_path
    default: config/defaults.param.yaml
param_values:
  - name: vehicle_id
    type: string
    default: $(var vehicle_id)
  - name: serial
    type: string
    default: \"012\"
  - name: frame
    type: string
    default: base_link
  - name: untyped_rate
    default: $(var rate)
  - name: untyped_arg
    default: $(var vehicle_id)
  - name: gain
    type: double
    default: 1.0e-5
processes: []
";

const SYSTEM: &str = "\
autoware_system_design_format: 0.4.0
name: Typed.system
description: Probe node with typed and untyped parameters.
arguments:
  - name: vehicle_id
variables:
  - name: rate
    value: 2.5
modes:
  - name: default
    description: Default mode
    default: true
components:
  - name: probe
    entity: Probe.node
    compute_unit: main_ecu
connections: []
";

const DEFAULTS: &str = "\
/**:
  ros__parameters:
    file_text: \"1\"
    file_number: 1
    file_small: 1e-8
    file_small_text: \"1e-8\"
    file_arg: $(var vehicle_id)
";

const LITERAL_NODE: &str = "\
autoware_system_design_format: 0.4.0
name: Probe.node
description: Node with a parameter file whose substitutions are text.
package:
  name: ty_pkg
  provider: dummy
launch:
  plugin: ty::Probe
  executable: probe_node
  node_output: screen
subscribers: []
publishers: []
param_files:
  - name: defaults_param_path
    default: config/defaults.param.yaml
    allow_substs: {allow_substs}
  - name: vehicle_param_path
    default: $(var vehicle_id)/vehicle.param.yaml
    allow_substs: {allow_substs}
param_values: []
processes: []
";

const OVERRIDE_SET: &str = "\
autoware_system_design_format: 0.4.0
name: Tune.parameter_set
description: Launch-time file given for a name of the node.
parameters:
  - node: /probe
    param_files:
      - vehicle_param_path: $(var vehicle_id)/override.param.yaml
    param_values: []
";

fn stage(tmp: &TempDir) -> PathBuf {
    let package = tmp.root().join("ws").join("ty_pkg");
    write_text(&package.join("Probe.node.yaml"), NODE);
    write_text(&package.join("config").join("defaults.param.yaml"), DEFAULTS);
    write_text(&package.join("Typed.system.yaml"), SYSTEM);
    tmp.root().join("ws")
}

fn stage_literal(tmp: &TempDir, allow_substs: &str) -> PathBuf {
    let workspace = stage(tmp);
    let package = workspace.join("ty_pkg");
    write_text(
        &package.join("Probe.node.yaml"),
        &LITERAL_NODE.replace("{allow_substs}", allow_substs),
    );
    write_text(&package.join("Tune.parameter_set.yaml"), OVERRIDE_SET);
    replace_in_file(
        &package.join("Typed.system.yaml"),
        "    compute_unit: main_ecu\n",
        "    compute_unit: main_ecu\n    parameter_set: [Tune.parameter_set]\n",
    );
    workspace
}

/// The attributes of one parameter of the launched node.
#[derive(Debug, Default)]
struct Param {
    name: Option<String>,
    value: Option<String>,
    data_type: Option<String>,
    from: Option<String>,
    allow_substs: Option<String>,
}

/// The parameters of the node the launch file of the probe launches.
fn probe_params(run: &PipelineRun) -> Vec<Param> {
    let unit_dir = run.launcher_dir("default").join("main_ecu");
    let text = read_text(&unit_dir.join("probe").join("probe.launch.xml"));
    let document = roxmltree::Document::parse(&text).expect("launch file");
    let node = find_all(document.root_element(), "node")[0];
    find_all(node, "param")
        .iter()
        .map(|param| {
            let attribute = |name: &str| param.attribute(name).map(str::to_string);
            Param {
                name: attribute("name"),
                value: attribute("value"),
                data_type: attribute("type"),
                from: attribute("from"),
                allow_substs: attribute("allow_substs"),
            }
        })
        .collect()
}

type Written = (Option<String>, Option<String>);

/// Value and type of each named parameter, by name.
fn written_values(params: &[Param]) -> BTreeMap<String, Written> {
    let named = params
        .iter()
        .filter(|param| param.name.as_deref().is_some_and(|name| !name.is_empty()));
    named
        .map(|param| {
            let name = param.name.clone().expect("name");
            (name, (param.value.clone(), param.data_type.clone()))
        })
        .collect()
}

fn written(value: &str, data_type: Option<&str>) -> Written {
    (Some(value.to_string()), data_type.map(str::to_string))
}

#[test]
fn types_in_the_launcher_and_the_structure() {
    let tmp = TempDir::new("types_in_the_launcher_and_the_structure");
    let run = run_pipeline(&stage(&tmp), TARGET, tmp.root()).expect("pipeline run");

    let params: BTreeMap<Option<String>, Written> = probe_params(&run)
        .into_iter()
        .map(|param| (param.name, (param.value, param.data_type)))
        .collect();
    let expected = [
        ("file_text", written("1", Some("str"))),
        ("file_number", written("1", None)),
        ("file_small", written("0.00000001", None)),
        ("file_small_text", written("1e-8", None)),
        ("file_arg", written("$(var vehicle_id)", None)),
        ("vehicle_id", written("$(var vehicle_id)", Some("str"))),
        ("serial", written("012", Some("str"))),
        ("frame", written("base_link", None)),
        ("untyped_rate", written("2.5", None)),
        ("untyped_arg", written("$(var vehicle_id)", None)),
        ("gain", written("0.00001", None)),
    ];
    let expected: BTreeMap<Option<String>, Written> = expected
        .into_iter()
        .map(|(name, value)| (Some(name.to_string()), value))
        .collect();
    assert_eq!(params, expected);

    let structure = run.structure("default");
    let probe = structure.at("data").at("children").named("probe");
    let stored: BTreeMap<&str, (&Value, Option<&Value>)> = probe
        .at("parameters")
        .list()
        .iter()
        .map(|p| (p.at("name").text(), (p.at("value"), p.get("type"))))
        .collect();
    let null = Value::Null;
    let (string, double) = (Value::from("string"), Value::from("double"));
    assert_eq!(stored["serial"], (&Value::from("012"), Some(&string)));
    assert_eq!(stored["untyped_rate"], (&Value::from(2.5), Some(&double)));
    assert!(matches!(stored["untyped_arg"].1, None | Some(Value::Null)));
    assert_eq!(stored["untyped_arg"].0, &Value::from("$(var vehicle_id)"));
    assert_eq!(stored["gain"], (&Value::from(1e-05), Some(&double)));
    assert_eq!(stored["file_text"], (&Value::from("1"), Some(&string)));
    assert_eq!(stored["file_arg"].0, &Value::from("$(var vehicle_id)"));
    assert_eq!(stored["file_arg"].1.unwrap_or(&null), &null);
}

#[test]
fn allow_substs_false_keeps_file_substitutions_as_text() {
    let tmp = TempDir::new("allow_substs_false_keeps_file_substitutions_as_text");
    let run = run_pipeline(&stage_literal(&tmp, "false"), TARGET, tmp.root()).expect("pipeline run");
    let params = probe_params(&run);
    let values = written_values(&params);
    assert_eq!(values["file_arg"], written("\\$(var vehicle_id)", Some("str")));
    assert_eq!(values["file_text"], written("1", Some("str")));
    let files: BTreeMap<&str, Option<&str>> = params
        .iter()
        .filter_map(|param| {
            Some((
                param.from.as_deref().filter(|from| !from.is_empty())?,
                param.allow_substs.as_deref(),
            ))
        })
        .collect();
    assert_eq!(
        files,
        BTreeMap::from([
            ("$(var vehicle_id)/vehicle.param.yaml", Some("false")),
            ("$(var vehicle_id)/override.param.yaml", Some("false")),
        ])
    );
}

#[test]
fn allow_substs_defaults_to_true() {
    let tmp = TempDir::new("allow_substs_defaults_to_true");
    let workspace = stage_literal(&tmp, "true");
    replace_in_file(
        &workspace.join("ty_pkg").join("Probe.node.yaml"),
        "    allow_substs: true\n",
        "",
    );
    let run = run_pipeline(&workspace, TARGET, tmp.root()).expect("pipeline run");
    let params = probe_params(&run);
    let values = written_values(&params);
    assert_eq!(values["file_arg"], written("$(var vehicle_id)", None));
    let allowed: BTreeSet<Option<&str>> = params
        .iter()
        .filter(|param| param.from.as_deref().is_some_and(|from| !from.is_empty()))
        .map(|param| param.allow_substs.as_deref())
        .collect();
    assert_eq!(allowed, BTreeSet::from([Some("true")]));
}
