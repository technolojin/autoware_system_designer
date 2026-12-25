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

use std::rc::Rc;

use awsd_base::SourceLocation;
use awsd_base::{vlist, vmap, Value};
use awsd_build::builder::instances::Instance;
use awsd_build::builder::parameters::parameter_resolver::ParameterResolver;
use awsd_build::builder::parameters::parameter_set_applier::{apply_parameter_set, ParameterSetOptions};
use awsd_build::builder::parameters::set_application::SetParameters;
use awsd_model::model::parameters::Parameter;
use awsd_model::registry::config_registry::{ConfigRegistry, RegistryOptions};
use indexmap::IndexMap;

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
