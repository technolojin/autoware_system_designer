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

//! Serde and model-record behavior: the record declarations are the schema.

use std::path::PathBuf;

use awsd_base::{vlist, vmap, Result, SourceLocation, Value};
use awsd_model::model::namespace::Namespace;
use awsd_model::model::parameters::{Parameter, ParameterFile, ParameterType};
use awsd_model::model::ports::{InPort, OutPort};
use awsd_model::model::serde::dump;

fn data_type_of(value: Value, data_type: &Value) -> Option<String> {
    Parameter::new("p", value, data_type).data_type
}

#[test]
fn test_parameter_record_keeps_native_value() {
    let mut param = Parameter::new("gain", Value::Float(1e-05), &Value::from("float32"));
    assert_eq!(param.value, Value::Float(1e-05));
    assert_eq!(param.data_type.as_deref(), Some("double"));

    param.assign(Value::from("2e-3"), &Value::from("string"));
    assert_eq!(param.value, Value::from("2e-3"));
}

#[test]
fn test_array_type_is_inferred_from_every_element() {
    let untyped = Value::Null;
    assert_eq!(data_type_of(vlist![1i64, 2i64], &untyped).as_deref(), Some("int_array"));
    assert_eq!(
        data_type_of(vlist![1i64, 2.5], &untyped).as_deref(),
        Some("double_array")
    );
    assert_eq!(
        data_type_of(vlist![true, false], &untyped).as_deref(),
        Some("bool_array")
    );
    assert_eq!(
        data_type_of(vlist![true, 1i64], &untyped).as_deref(),
        Some("string_array")
    );
    assert_eq!(
        data_type_of(vlist!["a", 1i64], &untyped).as_deref(),
        Some("string_array")
    );
    assert_eq!(data_type_of(vlist![], &untyped).as_deref(), Some("string_array"));
    assert_eq!(
        data_type_of(vlist![1i64, 2i64], &Value::from("array")).as_deref(),
        Some("int_array")
    );
}

#[test]
fn test_parameter_dump_non_finite_float_as_yaml_text() {
    let limit = Parameter::new("limit", Value::Float(f64::INFINITY), &Value::from("double"));
    assert_eq!(dump(&limit).get("value"), Some(&Value::from(".inf")));
    let limits = Parameter::new("limits", vlist![0.0, f64::NEG_INFINITY], &Value::from("double_array"));
    assert_eq!(dump(&limits).get("value"), Some(&vlist![0.0, "-.inf"]));
}

#[test]
fn test_parameter_dump_shape() {
    let source = SourceLocation {
        file_path: Some(PathBuf::from("/ws/A.node.yaml")),
        line: Some(3),
        column: Some(5),
        yaml_path: None,
    };
    let mut param = Parameter::new("gain", Value::Float(0.5), &Value::from("float"));
    param.parameter_type = ParameterType::Default;
    param.source = Some(source);
    let data = dump(&param);
    assert_eq!(
        data,
        vmap! {
            "name" => "gain",
            "value" => 0.5,
            "type" => "double",
            "parameter_type" => "default",
            "source" => vmap! {"file_path" => "/ws/A.node.yaml", "line" => 3i64},
        }
    );
    let keys: Vec<String> = data
        .as_map()
        .map(|map| map.keys().map(Value::py_str).collect())
        .unwrap_or_default();
    assert_eq!(keys, ["name", "value", "type", "parameter_type", "source"]);
}

#[test]
fn test_parameter_dump_marks_only_values_without_substitutions() {
    assert_eq!(
        dump(&Parameter::new("p", Value::from("$(var x)"), &Value::Null)).get("allow_substs"),
        None
    );
    let mut param = Parameter::new("p", Value::from("$(var x)"), &Value::from("string"));
    param.allow_substs = false;
    assert_eq!(dump(&param).get("allow_substs"), Some(&Value::Bool(false)));
}

#[test]
fn test_parameter_file_dump_excludes_working_fields() {
    let mut file = ParameterFile::new("cfg", "config/a.yaml");
    file.schema_path = Some("schema/a.json".to_string());
    file.is_override = true;
    let data = dump(&file);
    assert_eq!(data.get("schema_path"), None);
    assert_eq!(data.get("is_override"), None);
    assert_eq!(data.get("parameter_type"), Some(&Value::from("default_file")));
}

#[test]
fn test_port_dump_refs_and_computed() -> Result<()> {
    let out_port = OutPort::new(
        "objects",
        Some("pkg/msg/Objects"),
        Namespace::of(["perception"]),
        None,
        None,
    )?;
    let in_port = InPort::new(
        "objects",
        Some("pkg/msg/Objects"),
        Namespace::of(["planning"]),
        None,
        None,
    )?;
    out_port.set_users(&[in_port.clone()])?;
    in_port.set_servers(&[out_port.clone()])?;

    let data = dump(&out_port);
    assert_eq!(data.get("unique_id"), Some(&Value::from(out_port.unique_id())));
    assert_eq!(data.get("port_path"), Some(&Value::from("/perception/output/objects")));
    assert_eq!(data.get("connected_ids"), Some(&vlist![in_port.unique_id()]));
    assert_eq!(data.get("reference"), None);
    let event = data.get("event").cloned().unwrap_or_default();
    assert_eq!(event.get("type"), Some(&Value::from("to_output")));
    assert_eq!(event.get("trigger_ids"), Some(&vlist![]));
    Ok(())
}
