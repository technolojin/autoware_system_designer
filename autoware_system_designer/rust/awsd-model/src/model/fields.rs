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

//! Reading a value of a design file the way Python reads it: the operations of a mapping, with the failure
//! Python has for a value that is none, and the check that a field of a record holds what the record declares.

use std::fmt;

use awsd_base::{Error, Result, Value};

/// A builtin exception Python raises for an operation on a value of the wrong type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PyError {
    /// Name of the exception class: `TypeError`, `AttributeError`, `KeyError`, `IndexError`.
    pub class: &'static str,
    /// `str(exception)`.
    pub message: String,
}

impl PyError {
    pub fn new(class: &'static str, message: impl Into<String>) -> Self {
        PyError {
            class,
            message: message.into(),
        }
    }

    /// The failure of `value.<attribute>` for a value that has no such attribute.
    pub fn attribute(value: &Value, attribute: &str) -> Self {
        PyError::new(
            "AttributeError",
            format!("'{}' object has no attribute '{attribute}'", value.py_type_name()),
        )
    }
}

impl fmt::Display for PyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// A builtin exception no caller catches is an unexpected failure carrying its text.
impl From<PyError> for Box<Error> {
    fn from(error: PyError) -> Self {
        Error::unexpected_class(error.class, error.message)
    }
}

/// `d[key]` for a string key.
pub fn item<'a>(d: &'a Value, key: &str) -> std::result::Result<&'a Value, PyError> {
    match d {
        Value::Map(map) => map
            .get(key)
            .ok_or_else(|| PyError::new("KeyError", awsd_base::pyfmt::str_repr(key))),
        Value::Str(_) => Err(PyError::new("TypeError", "string indices must be integers, not 'str'")),
        Value::List(_) => Err(PyError::new(
            "TypeError",
            "list indices must be integers or slices, not str",
        )),
        other => Err(PyError::new(
            "TypeError",
            format!("'{}' object is not subscriptable", other.py_type_name()),
        )),
    }
}

/// `d.get(key)`: None for a missing key.
pub fn get<'a>(d: &'a Value, key: &str) -> std::result::Result<Option<&'a Value>, PyError> {
    match d {
        Value::Map(map) => Ok(map.get(key)),
        other => Err(PyError::attribute(other, "get")),
    }
}

/// `d.get(key)` with a null standing for a missing key, as Python gives None for both.
pub fn get_or_null<'a>(d: &'a Value, key: &str) -> std::result::Result<&'a Value, PyError> {
    const NULL: &Value = &Value::Null;
    Ok(get(d, key)?.unwrap_or(NULL))
}

/// `key in d`: a key of a mapping, an item of a list, a part of a string.
pub fn contains(d: &Value, key: &str) -> std::result::Result<bool, PyError> {
    match d {
        Value::Map(map) => Ok(map.contains_key(key)),
        Value::List(items) => Ok(items.iter().any(|item| item.as_str() == Some(key))),
        Value::Str(text) => Ok(text.contains(key)),
        other => Err(PyError::new(
            "TypeError",
            format!("argument of type '{}' is not iterable", other.py_type_name()),
        )),
    }
}

/// `list(value)`: the items of a list, the keys of a mapping, the characters of a string.
pub fn iterate(value: &Value) -> std::result::Result<Vec<Value>, PyError> {
    match value {
        Value::List(items) => Ok(items.clone()),
        Value::Map(map) => Ok(map.keys().cloned().collect()),
        Value::Str(text) => Ok(text.chars().map(|c| Value::Str(c.to_string())).collect()),
        other => Err(PyError::new(
            "TypeError",
            format!("'{}' object is not iterable", other.py_type_name()),
        )),
    }
}

/// `len(value)`.
pub fn length(value: &Value) -> std::result::Result<usize, PyError> {
    match value {
        Value::List(items) => Ok(items.len()),
        Value::Map(map) => Ok(map.len()),
        Value::Str(text) => Ok(text.chars().count()),
        other => Err(PyError::new(
            "TypeError",
            format!("object of type '{}' has no len()", other.py_type_name()),
        )),
    }
}

/// `"prefix" + value`: the text when the value is a string.
pub fn concat(prefix: &str, value: &Value) -> std::result::Result<String, PyError> {
    match value {
        Value::Str(text) => Ok(format!("{prefix}{text}")),
        other => Err(PyError::new(
            "TypeError",
            format!("can only concatenate str (not \"{}\") to str", other.py_type_name()),
        )),
    }
}

/// Text of an optional string as an f-string prints it: `None` when absent.
pub fn text_or_none(text: &Option<String>) -> &str {
    text.as_deref().unwrap_or("None")
}

/// `repr` of an optional string: `None` when absent.
pub fn repr_or_none(text: &Option<String>) -> String {
    text.as_deref()
        .map_or_else(|| "None".to_string(), awsd_base::pyfmt::str_repr)
}

/// A value with the text of Python's `repr`, for a message that prints a record.
pub trait PyRepr {
    fn py_repr(&self) -> String;
}

impl PyRepr for Value {
    fn py_repr(&self) -> String {
        Value::py_repr(self)
    }
}

impl PyRepr for String {
    fn py_repr(&self) -> String {
        awsd_base::pyfmt::str_repr(self)
    }
}

impl PyRepr for bool {
    fn py_repr(&self) -> String {
        if *self { "True" } else { "False" }.to_string()
    }
}

impl PyRepr for i64 {
    fn py_repr(&self) -> String {
        self.to_string()
    }
}

impl<T: PyRepr> PyRepr for Option<T> {
    fn py_repr(&self) -> String {
        self.as_ref().map_or_else(|| "None".to_string(), PyRepr::py_repr)
    }
}

impl<T: PyRepr> PyRepr for [T] {
    fn py_repr(&self) -> String {
        format!("[{}]", self.iter().map(PyRepr::py_repr).collect::<Vec<_>>().join(", "))
    }
}

impl<T: PyRepr> PyRepr for Vec<T> {
    fn py_repr(&self) -> String {
        self.as_slice().py_repr()
    }
}

/// `repr` of a dataclass: `Name(field=value, ...)`.
pub fn record_repr(name: &str, fields: &[(&str, String)]) -> String {
    let fields: Vec<String> = fields.iter().map(|(field, value)| format!("{field}={value}")).collect();
    format!("{name}({})", fields.join(", "))
}

/// A record whose fields are read by name: `getattr(record, field, None)`, and `mapping.get(field)` for an
/// entry a design file gives as a mapping. A field the record lacks is a null.
pub trait FieldAccess {
    fn get_field(&self, field: &str) -> Value;
}

impl FieldAccess for Value {
    fn get_field(&self, field: &str) -> Value {
        self.get(field).cloned().unwrap_or(Value::Null)
    }
}

/// The fault of a field of a record holding a value the record does not declare for it.
///
/// A record holds what it declares, so the fault is stated where the record is made.
fn mistyped(record: &str, field: &str, expected: &str, value: &Value) -> Box<Error> {
    Error::validation(format!("{record}.{field} must be {expected}, got {}", value.py_repr()))
}

/// String of a field declared `str`.
pub fn string(record: &str, field: &str, value: &Value) -> Result<String> {
    match value {
        Value::Str(text) => Ok(text.clone()),
        other => Err(mistyped(record, field, "a string", other)),
    }
}

/// String of a field declared `Optional[str]`; a null is no string.
pub fn optional_string(record: &str, field: &str, value: &Value) -> Result<Option<String>> {
    match value {
        Value::Null => Ok(None),
        other => string(record, field, other).map(Some),
    }
}

/// Strings of a field declared `List[str]`, from the items `list(value)` gave.
pub fn strings(record: &str, field: &str, items: &[Value]) -> Result<Vec<String>> {
    items
        .iter()
        .map(|item| match item {
            Value::Str(text) => Ok(text.clone()),
            other => Err(Error::validation(format!(
                "{record}.{field} must be a list of strings, got the item {}",
                other.py_repr()
            ))),
        })
        .collect()
}

/// Integer of a field declared `Optional[int]`; a bool is no integer here.
pub fn optional_int(record: &str, field: &str, value: &Value) -> Result<Option<i64>> {
    match value {
        Value::Null => Ok(None),
        Value::Int(number) => Ok(Some(*number)),
        other => Err(mistyped(record, field, "an integer", other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use awsd_base::{vlist, vmap};

    #[test]
    fn mapping_operations_fail_as_python_does_for_other_values() {
        let d = vmap! {"a" => 1i64};
        assert_eq!(item(&d, "a"), Ok(&Value::Int(1)));
        assert_eq!(item(&d, "b"), Err(PyError::new("KeyError", "'b'")));
        assert_eq!(
            item(&Value::from("ab"), "a").unwrap_err().message,
            "string indices must be integers, not 'str'"
        );
        assert_eq!(
            item(&Value::Null, "a").unwrap_err().message,
            "'NoneType' object is not subscriptable"
        );
        assert_eq!(
            get(&vlist![1i64], "a").unwrap_err().message,
            "'list' object has no attribute 'get'"
        );
        assert_eq!(contains(&Value::from("names"), "name"), Ok(true));
        assert_eq!(
            contains(&Value::Int(1), "a").unwrap_err().message,
            "argument of type 'int' is not iterable"
        );
        assert_eq!(
            iterate(&Value::from("ab")),
            Ok(vec![Value::from("a"), Value::from("b")])
        );
        assert_eq!(
            iterate(&Value::Bool(true)).unwrap_err().message,
            "'bool' object is not iterable"
        );
        assert_eq!(
            length(&Value::Float(1.0)).unwrap_err().message,
            "object of type 'float' has no len()"
        );
        assert_eq!(
            concat("input_", &Value::Null).unwrap_err().message,
            "can only concatenate str (not \"NoneType\") to str"
        );
    }

    #[test]
    fn a_field_holds_what_its_record_declares() {
        assert_eq!(string("Component", "name", &Value::from("a")).unwrap(), "a");
        let error = string("Component", "name", &Value::Int(5)).unwrap_err();
        assert_eq!(error.message, "Component.name must be a string, got 5");
        assert_eq!(optional_string("Component", "name", &Value::Null).unwrap(), None);
        assert_eq!(
            optional_int("CommunicationDomain", "id", &Value::Int(3)).unwrap(),
            Some(3)
        );
        assert!(optional_int("CommunicationDomain", "id", &Value::Bool(true)).is_err());
    }
}
