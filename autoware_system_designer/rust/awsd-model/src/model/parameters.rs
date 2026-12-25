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

//! Parameters and parameter files of an instance, with the priority one of them overrides another by.

use awsd_base::common::parameter_types::{canonical_type_name, float_text, read_untyped_text};
use awsd_base::{ospath, Map, SourceLocation, Value};

pub use crate::model::domain::ParameterType;
use crate::model::serde::{dump_enum_name, Dump};

/// Exported form of a source location: its file and line; a null without a file.
pub fn source_record(source: Option<&SourceLocation>) -> Value {
    let Some(source) = source else {
        return Value::Null;
    };
    let Some(file_path) = &source.file_path else {
        return Value::Null;
    };
    let mut record = Map::new();
    record.insert("file_path", ospath::pathlib_str(&file_path.to_string_lossy()));
    if let Some(line) = source.line {
        record.insert("line", i64::from(line));
    }
    Value::Map(record)
}

/// Convert a parameter type to its string for export; empty without one.
pub fn parameter_type_to_str(value: Option<ParameterType>) -> String {
    value.map_or_else(String::new, |value| value.name().to_lowercase())
}

/// Infer the most specific ROS 2 array type from a list value.
fn infer_array_type(value: &Value) -> &'static str {
    let Value::List(items) = value else {
        return "string_array";
    };
    if items.is_empty() {
        return "string_array";
    }
    if items.iter().all(Value::is_bool) {
        return "bool_array";
    }
    if items.iter().any(Value::is_bool) {
        return "string_array";
    }
    if items.iter().all(Value::is_int) {
        return "int_array";
    }
    if items.iter().all(|item| item.is_int() || item.is_float()) {
        return "double_array";
    }
    "string_array"
}

/// Canonical ROS 2 parameter type name; inferred from the value when absent.
///
/// `data_type` is the declared type, a null when the design declares none. None for a string without a
/// declared type whose type is only known at launch.
pub fn canonical_parameter_type(data_type: &Value, value: &Value) -> Option<String> {
    let declared = canonical_type_name(data_type);

    // "array" without a subtype qualifier: infer the element type from value.
    if declared.as_deref() == Some("array") {
        return Some(infer_array_type(value).to_string());
    }
    if declared.is_some() {
        return declared;
    }

    let inferred = match value {
        Value::Bool(_) => "bool",
        Value::Int(_) => "int",
        Value::Float(_) => "double",
        Value::List(_) => infer_array_type(value),
        Value::Str(text) => return read_untyped_text(text).1.map(str::to_string),
        _ => "string",
    };
    Some(inferred.to_string())
}

/// Parameter value for the JSON export; a non-finite float, which JSON lacks, as its YAML text.
fn json_value(value: &Value) -> Value {
    match value {
        Value::Float(number) if !number.is_finite() => Value::Str(float_text(*number)),
        Value::List(items) => Value::List(items.iter().map(json_value).collect()),
        other => other.clone(),
    }
}

/// A single parameter; the value keeps its native type and the type name is canonical.
#[derive(Clone, Debug, PartialEq)]
pub struct Parameter {
    pub name: String,
    pub value: Value,
    /// Canonical type name; None for a string whose type is only known at launch.
    pub data_type: Option<String>,
    /// Path to the schema file if available.
    pub schema_path: Option<String>,
    /// Whether to allow substitutions in ROS launch; exported only when false.
    pub allow_substs: bool,
    /// Parameter type with priority.
    pub parameter_type: ParameterType,
    pub source: Option<SourceLocation>,
    /// Value per debug level, up to the one of the system, of a value resolved from `${debug ...}`; a null
    /// for a value that is no debug switch.
    pub debug_switch: Value,
}

impl Parameter {
    /// A default parameter that allows substitutions; `data_type` is the declared type, a null to infer it
    /// from the value. The other fields are set on the parameter made.
    pub fn new(name: impl Into<String>, value: Value, data_type: &Value) -> Parameter {
        let mut parameter = Parameter {
            name: name.into(),
            value: Value::Null,
            data_type: None,
            schema_path: None,
            allow_substs: true,
            parameter_type: ParameterType::Default,
            source: None,
            debug_switch: Value::Null,
        };
        parameter.assign(value, data_type);
        parameter
    }

    /// Store a value with its canonical type name; a string without a type is read as launch reads it.
    pub fn assign(&mut self, value: Value, data_type: &Value) {
        match &value {
            Value::Str(text) if canonical_type_name(data_type).is_none() => {
                let (read, read_type) = read_untyped_text(text);
                self.value = read;
                self.data_type = read_type.map(str::to_string);
            }
            _ => {
                self.data_type = canonical_parameter_type(data_type, &value);
                self.value = value;
            }
        }
    }
}

impl Dump for ParameterType {
    fn dump(&self) -> Value {
        dump_enum_name(self.name())
    }
}

impl Dump for Parameter {
    fn dump(&self) -> Value {
        let mut data = Map::new();
        data.insert("name", self.name.clone());
        data.insert("value", json_value(&self.value));
        if let Some(data_type) = &self.data_type {
            data.insert("type", data_type.clone());
        }
        if !self.allow_substs {
            data.insert("allow_substs", false);
        }
        data.insert("parameter_type", self.parameter_type.dump());
        if self.source.is_some() {
            data.insert("source", source_record(self.source.as_ref()));
        }
        if !self.debug_switch.is_null() {
            data.insert("debug_switch", self.debug_switch.clone());
        }
        Value::Map(data)
    }
}

/// Manages a list of parameters with priority-based resolution.
/// Higher priority parameters override lower priority ones.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParameterList {
    pub list: Vec<Parameter>,
}

impl ParameterList {
    pub fn new() -> ParameterList {
        ParameterList::default()
    }

    /// Get the highest priority parameter value by name; the first of them when several have it.
    ///
    /// None for a name no parameter has; a parameter holding a null gives that null.
    pub fn get_parameter(&self, parameter_name: &str) -> Option<&Value> {
        let mut highest_priority_param: Option<&Parameter> = None;
        for parameter in &self.list {
            if parameter.name == parameter_name
                && highest_priority_param.map_or(true, |highest| {
                    parameter.parameter_type.value() > highest.parameter_type.value()
                })
            {
                highest_priority_param = Some(parameter);
            }
        }
        highest_priority_param.map(|parameter| &parameter.value)
    }

    /// Set a parameter value.
    ///
    /// Higher priority parameters override lower priority ones.
    /// Lower priority parameters cannot override higher priority ones.
    ///
    /// `data_type` is the declared type of the value, a null to infer it from the value. A parameter that is
    /// updated keeps its source unless one is given.
    #[allow(clippy::too_many_arguments)]
    pub fn set_parameter(
        &mut self,
        parameter_name: &str,
        parameter_value: Value,
        data_type: &Value,
        schema_path: Option<String>,
        allow_substs: bool,
        parameter_type: ParameterType,
        source: Option<SourceLocation>,
    ) {
        // Find existing parameter
        if let Some(parameter) = self.list.iter_mut().find(|parameter| parameter.name == parameter_name) {
            // Only update if the new parameter has equal or higher priority
            if parameter_type.value() >= parameter.parameter_type.value() {
                parameter.assign(parameter_value, data_type);
                parameter.schema_path = schema_path;
                parameter.allow_substs = allow_substs;
                parameter.parameter_type = parameter_type;
                if source.is_some() {
                    parameter.source = source;
                }
            }
            // If lower priority, don't update (higher priority takes precedence)
            return;
        }

        // Not found, add new parameter
        let mut parameter = Parameter::new(parameter_name, parameter_value, data_type);
        parameter.schema_path = schema_path;
        parameter.allow_substs = allow_substs;
        parameter.parameter_type = parameter_type;
        parameter.source = source;
        self.list.push(parameter);
    }
}

/// Represents a parameter file reference.
#[derive(Clone, Debug, PartialEq)]
pub struct ParameterFile {
    pub name: String,
    pub path: String,
    /// Path to the schema file if available.
    pub schema_path: Option<String>,
    /// Whether to allow substitutions in ROS launch.
    pub allow_substs: bool,
    /// True for override parameter files, false for default.
    pub is_override: bool,
    pub parameter_type: ParameterType,
    pub source: Option<SourceLocation>,
}

impl ParameterFile {
    /// A default parameter file that allows substitutions; the other fields are set on the file made.
    pub fn new(name: impl Into<String>, path: impl Into<String>) -> ParameterFile {
        ParameterFile {
            name: name.into(),
            path: path.into(),
            schema_path: None,
            allow_substs: true,
            is_override: false,
            parameter_type: ParameterType::DefaultFile,
            source: None,
        }
    }
}

impl Dump for ParameterFile {
    fn dump(&self) -> Value {
        let mut data = Map::new();
        data.insert("name", self.name.clone());
        data.insert("path", self.path.clone());
        data.insert("allow_substs", self.allow_substs);
        data.insert("parameter_type", self.parameter_type.dump());
        if self.source.is_some() {
            data.insert("source", source_record(self.source.as_ref()));
        }
        Value::Map(data)
    }
}

/// Manages a list of parameter files.
/// Parameter files are accumulated in the order they are added.
/// Override parameter files take precedence over default parameter files.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParameterFileList {
    pub list: Vec<ParameterFile>,
}

impl ParameterFileList {
    pub fn new() -> ParameterFileList {
        ParameterFileList::default()
    }

    /// Substitution setting of the default parameter file of a name; true for an unknown name.
    pub fn allows_substs(&self, parameter_name: &str) -> bool {
        self.list
            .iter()
            .find(|param_file| param_file.name == parameter_name && !param_file.is_override)
            .map_or(true, |param_file| param_file.allow_substs)
    }

    /// Add a parameter file.
    ///
    /// Parameter files are accumulated in the order they are added.
    /// Override parameter files take precedence over default parameter files.
    #[allow(clippy::too_many_arguments)]
    pub fn add_parameter_file(
        &mut self,
        parameter_name: &str,
        parameter_path: &str,
        schema_path: Option<String>,
        allow_substs: bool,
        is_override: bool,
        parameter_type: ParameterType,
        source: Option<SourceLocation>,
    ) {
        self.list.push(ParameterFile {
            name: parameter_name.to_string(),
            path: parameter_path.to_string(),
            schema_path,
            allow_substs,
            is_override,
            parameter_type,
            source,
        });
    }
}

#[cfg(test)]
mod tests {
    use awsd_base::vlist;

    use super::*;

    #[test]
    fn a_parameter_of_a_higher_priority_is_kept() {
        let mut parameters = ParameterList::new();
        let untyped = Value::Null;
        parameters.set_parameter(
            "rate",
            Value::Int(10),
            &untyped,
            None,
            true,
            ParameterType::Override,
            None,
        );
        parameters.set_parameter(
            "rate",
            Value::Int(20),
            &untyped,
            None,
            true,
            ParameterType::Default,
            None,
        );
        assert_eq!(parameters.get_parameter("rate"), Some(&Value::Int(10)));
        parameters.set_parameter(
            "rate",
            Value::from("30"),
            &untyped,
            None,
            false,
            ParameterType::Mode,
            None,
        );
        assert_eq!(parameters.get_parameter("rate"), Some(&Value::Int(30)));
        assert_eq!(parameters.list.len(), 1);
        assert_eq!(parameters.list[0].data_type.as_deref(), Some("int"));
        assert!(!parameters.list[0].allow_substs);
        assert_eq!(parameters.get_parameter("gain"), None);
    }

    #[test]
    fn the_type_of_a_value_is_canonical() {
        assert_eq!(
            canonical_parameter_type(&Value::from("float32"), &Value::Int(1)).as_deref(),
            Some("double")
        );
        assert_eq!(
            canonical_parameter_type(&Value::from("array"), &vlist![1i64, 2.0]).as_deref(),
            Some("double_array")
        );
        assert_eq!(
            canonical_parameter_type(&Value::Null, &Value::Bool(true)).as_deref(),
            Some("bool")
        );
        assert_eq!(canonical_parameter_type(&Value::Null, &Value::from("$(var x)")), None);
        assert_eq!(parameter_type_to_str(Some(ParameterType::DefaultFile)), "default_file");
        assert_eq!(parameter_type_to_str(None), "");
    }

    #[test]
    fn substitutions_of_a_parameter_file_follow_its_default_file() {
        let mut files = ParameterFileList::new();
        assert!(files.allows_substs("cfg"));
        files.add_parameter_file("cfg", "a.yaml", None, true, true, ParameterType::OverrideFile, None);
        files.add_parameter_file("cfg", "b.yaml", None, false, false, ParameterType::DefaultFile, None);
        assert!(!files.allows_substs("cfg"));
        assert_eq!(source_record(None), Value::Null);
    }
}
