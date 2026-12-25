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

//! Names a parameter set defines resolve inside that set only.

mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;

use awsd_base::log::Level;
use awsd_base::SourceLocation;
use awsd_base::{vlist, vmap, Value};
use awsd_build::builder::instances::Instance;
use awsd_build::builder::parameters::parameter_resolver::ParameterResolver;
use awsd_build::builder::parameters::parameter_set_applier::{apply_parameter_set, ParameterSetOptions};
use awsd_build::builder::parameters::set_application::SetParameters;
use awsd_model::model::parameters::Parameter;
use awsd_model::registry::config_registry::{ConfigRegistry, RegistryOptions};
use indexmap::IndexMap;

use common::design::{replace_in_file, stderr_at, write_text, ValueExt};
use common::pipeline_harness::{run_pipeline, PipelineRun};
use common::TempDir;

/// A system root owning `resolver`, with the node `/first` below it.
fn tree(resolver: ParameterResolver) -> (Instance, Instance) {
    let owner = Instance::new::<&str>("scoped", Some(""), &[], 0).expect("owner");
    owner.set_entity_type("system");
    owner.set_parameter_resolver(Some(Rc::new(resolver)));
    let target = Instance::new::<&str>("first", Some("main_ecu"), &[], 0).expect("target");
    target.set_entity_type("node");
    target.set_parent(&owner);
    target.set_parameter_resolver(owner.parameter_resolver());
    owner.insert_child("first", target.clone());
    (owner, target)
}

fn registry(tmp: &TempDir, parameter_set: &str) -> ConfigRegistry {
    let file = tmp.write("Any.parameter_set.yaml", parameter_set);
    ConfigRegistry::new(&[file], RegistryOptions::default()).expect("registry")
}

fn parameter(node: &Instance, name: &str) -> Parameter {
    node.parameter_manager()
        .get_all_parameters()
        .into_iter()
        .find(|parameter| parameter.name == name)
        .unwrap_or_else(|| panic!("parameter {name}"))
}

#[test]
fn test_applying_a_set_leaves_its_definition_and_the_owner_scope_untouched() {
    let tmp = TempDir::new("set_scope");
    let registry = registry(
        &tmp,
        "autoware_system_design_format: 0.4.0\nname: Any.parameter_set\nlocal_variables:\n  - name: local_gain\n    \
         value: $(var prefix)_1\nparameters:\n  - node: /first\n    param_files: []\n    param_values:\n      - \
         name: shared\n        value: 5\n      - name: label\n        value: $(var local_gain)\n",
    );
    let resolver = ParameterResolver::new(&vlist![vmap! {"name" => "prefix", "value" => "p"}], &IndexMap::new())
        .expect("resolver");
    let (owner, target) = tree(resolver);

    apply_parameter_set(
        &owner,
        &target,
        &[Value::from("Any.parameter_set")],
        &registry,
        ParameterSetOptions::default(),
    )
    .expect("applied");

    assert_eq!(parameter(&target, "shared").value, Value::Int(5));
    assert_eq!(parameter(&target, "label").value, Value::from("p_1"));
    let definition = registry.get_parameter_set("Any", None).expect("parameter set");
    let definition = definition.as_parameter_set().expect("parameter set");
    assert_eq!(
        definition.local_variables,
        vlist![vmap! {"name" => "local_gain", "value" => "$(var prefix)_1"}]
    );
    let variables: Vec<(Value, String)> = owner
        .parameter_resolver()
        .expect("resolver")
        .variable_map()
        .iter()
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    assert_eq!(variables, [(Value::from("prefix"), "p".to_string())]);
}

#[test]
fn test_local_variable_text_reads_back_as_its_value() {
    let tmp = TempDir::new("local_text");
    let registry = registry(
        &tmp,
        "autoware_system_design_format: 0.4.0\nname: Any.parameter_set\nlocal_variables:\n  - name: flag\n    \
         value: true\n  - name: gain\n    value: 1.0e-05\nparameters:\n  - node: /first\n    param_files: []\n    \
         param_values:\n      - name: enabled\n        value: $(var flag)\n      - name: scale\n        value: \
         $(var gain)\n      - name: enabled_text\n        type: string\n        value: $(var flag)\n      - name: \
         scale_text\n        type: string\n        value: $(var gain)\n",
    );
    let resolver = ParameterResolver::new(&Value::List(Vec::new()), &IndexMap::new()).expect("resolver");
    let (owner, target) = tree(resolver);

    apply_parameter_set(
        &owner,
        &target,
        &[Value::from("Any.parameter_set")],
        &registry,
        ParameterSetOptions::default(),
    )
    .expect("applied");

    // each variable is handed on as the text of its value, which the node reads as a boolean and a float
    assert_eq!(parameter(&target, "enabled_text").value, Value::from("true"));
    assert_eq!(parameter(&target, "scale_text").value, Value::from("0.00001"));
    assert_eq!(parameter(&target, "enabled").value, Value::Bool(true));
    assert_eq!(parameter(&target, "scale").value, Value::Float(0.00001));
}

#[test]
fn test_set_for_every_node_keeps_its_source_locations() {
    let root = Instance::new::<&str>("root", Some(""), &[], 0).expect("root");
    root.set_entity_type("module");
    let leaf = Instance::new::<&str>("leaf", None, &["root"], 0).expect("leaf");
    leaf.set_entity_type("node");
    leaf.set_parent(&root);
    root.insert_child("leaf", leaf.clone());
    let source = SourceLocation::of(
        None,
        Some(std::path::Path::new("/designs/Any.parameter_set.yaml")),
        None,
    );
    let values = [vmap! {"name" => "rate", "value" => 1i64}];
    let sources = [source.clone()];

    root.parameter_manager()
        .apply_node_parameters(
            "/",
            &SetParameters {
                parameter_sources: &sources,
                ..SetParameters::new(&[], &values)
            },
            None,
        )
        .expect("applied");

    // the set for every node reaches the leaf alone, each value with the location it was given with
    assert!(root.parameter_manager().get_all_parameters().is_empty());
    let rate = parameter(&leaf, "rate");
    assert_eq!(rate.value, Value::Int(1));
    assert_eq!(rate.source, Some(source));
}

const NODE: &str = "\
autoware_system_design_format: 0.4.0
name: Probe.node
description: Node with one parameter.
package:
  name: sc_pkg
  provider: dummy
launch:
  plugin: sc::Probe
  executable: probe_node
  node_output: screen
subscribers: []
publishers: []
param_files: []
param_values:
  - name: gain
    default: 0.0
processes: []
";

const FIRST: &str = "\
autoware_system_design_format: 0.4.0
name: First.parameter_set
description: Defines a value named like a system argument.
parameters:
  - node: /first
    param_files:
      - tuning_param_path: $(find-pkg-share sc_pkg)/config/tuning.param.yaml
    param_values:
      - name: shared
        value: 5
      - name: gain
        value: $(var shared)
";

const LOCAL: &str = "\
autoware_system_design_format: 0.4.0
name: Local.parameter_set
description: Defines a local variable named like a system argument.
local_variables:
  - name: local_gain
    value: $(var prefix)_1
parameters:
  - node: /first
    param_files: []
    param_values:
      - name: label
        value: $(var local_gain)
";

const SECOND: &str = "\
autoware_system_design_format: 0.4.0
name: Second.parameter_set
description: Refers to names another set defines.
parameters:
  - node: /second
    param_files: []
    param_values:
      - name: gain
        value: $(var shared)
      - name: label
        value: $(var local_gain)
";

const SYSTEM: &str = "\
autoware_system_design_format: 0.4.0
name: Scoped.system
description: Two probes with one parameter set each.
arguments:
  - name: shared
  - name: local_gain
variables:
  - name: prefix
    value: p
modes:
  - name: default
    description: Default mode
    default: true
components:
  - name: first
    entity: Probe.node
    compute_unit: main_ecu
    parameter_set: [First.parameter_set, Local.parameter_set]
  - name: second
    entity: Probe.node
    compute_unit: main_ecu
    parameter_set: [Second.parameter_set]
connections: []
";

const TUNING: &str = "\
/**:
  ros__parameters:
    from_file: $(var shared)
";

const TARGET: &str = "sc_pkg/Scoped.system.yaml";

fn stage(tmp: &TempDir) -> PathBuf {
    let package = tmp.root().join("ws").join("sc_pkg");
    write_text(&package.join("config").join("tuning.param.yaml"), TUNING);
    write_text(&package.join("Probe.node.yaml"), NODE);
    write_text(&package.join("First.parameter_set.yaml"), FIRST);
    write_text(&package.join("Local.parameter_set.yaml"), LOCAL);
    write_text(&package.join("Second.parameter_set.yaml"), SECOND);
    write_text(&package.join("Scoped.system.yaml"), SYSTEM);
    tmp.root().join("ws")
}

fn run_scoped(tmp: &TempDir) -> PipelineRun {
    run_pipeline(&stage(tmp), TARGET, tmp.root()).expect("pipeline run")
}

/// The component of a name in the default mode.
fn component(run: &PipelineRun, name: &str) -> Value {
    let structure = run.structure("default");
    structure.at("data").at("children").named(name).clone()
}

/// The override values of a component, by parameter name.
fn overrides(run: &PipelineRun, name: &str) -> BTreeMap<String, Value> {
    let node = component(run, name);
    let parameters = node.at("parameters").list();
    let overriding = parameters
        .iter()
        .filter(|p| p.at("parameter_type").text() == "override");
    overriding
        .map(|p| (p.at("name").text().to_string(), p.at("value").clone()))
        .collect()
}

fn values(entries: &[(&str, Value)]) -> BTreeMap<String, Value> {
    entries
        .iter()
        .map(|(name, value)| (name.to_string(), value.clone()))
        .collect()
}

#[test]
fn test_set_values_and_local_variables_resolve_inside_the_set() {
    let tmp = TempDir::new("set_values_and_local_variables_resolve_inside_the_set");
    let run = run_scoped(&tmp);
    assert_eq!(
        overrides(&run, "first"),
        values(&[
            ("shared", Value::Int(5)),
            ("gain", Value::Int(5)),
            ("label", Value::from("p_1"))
        ])
    );
}

#[test]
fn test_file_of_a_set_resolves_against_the_values_of_the_set() {
    let tmp = TempDir::new("file_of_a_set_resolves_against_the_values_of_the_set");
    let run = run_scoped(&tmp);
    let node = component(&run, "first");
    let from_file = node.at("parameters").named("from_file");
    assert_eq!(from_file.at("value"), &Value::Int(5));
    assert_eq!(from_file.at("type").text(), "int");
}

#[test]
fn test_names_of_one_set_are_unknown_to_another() {
    let tmp = TempDir::new("names_of_one_set_are_unknown_to_another");
    let run = run_scoped(&tmp);
    assert_eq!(
        overrides(&run, "second"),
        values(&[
            ("gain", Value::from("$(var shared)")),
            ("label", Value::from("$(var local_gain)"))
        ])
    );
}

#[test]
fn test_an_entry_without_a_node_is_reported_once_for_its_set() {
    let tmp = TempDir::new("an_entry_without_a_node_is_reported_once_for_its_set");
    let workspace = stage(&tmp);
    let mut shared = "autoware_system_design_format: 0.4.0\nname: Shared.parameter_set\nparameters:\n".to_string();
    for node in ["first", "second", "third"] {
        shared.push_str(&format!(
            "  - node: /{node}\n    param_values:\n      - name: gain\n        value: 1.0\n"
        ));
    }
    write_text(&workspace.join("sc_pkg").join("Shared.parameter_set.yaml"), &shared);
    let system = workspace.join(TARGET);
    replace_in_file(
        &system,
        "Local.parameter_set]",
        "Local.parameter_set, Shared.parameter_set]",
    );
    replace_in_file(
        &system,
        "[Second.parameter_set]",
        "[Second.parameter_set, Shared.parameter_set]",
    );
    let run = run_pipeline(&workspace, TARGET, tmp.root()).expect("pipeline run");

    // Without a configured logger, as in a test, a build prints its warnings on stderr.
    let stderr = stderr_at(&run.records, Level::Warning);
    let reported: Vec<&str> = stderr.lines().filter(|line| line.contains("no node matches")).collect();
    assert_eq!(reported.len(), 1, "{reported:?}");
    assert!(reported[0].contains("Parameter set 'Shared': no node matches '/third'"));
}
