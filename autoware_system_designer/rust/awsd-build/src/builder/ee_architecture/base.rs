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

//! Names, types and value readers the E/E architecture modules share.

use std::fmt;
use std::rc::Rc;

use awsd_base::common::quantity::{parse_scaled, QuantityError};
use awsd_base::{Error, Logger, Value};
use awsd_model::model::config::{Config, ConfigType};
use awsd_model::model::fields::PyError;
use awsd_model::registry::config_registry::ConfigRegistry;
use indexmap::IndexSet;

use super::pyops::{hashable, PyResult};

pub(crate) static LOGGER: Logger = Logger::new("autoware_system_designer.builder.ee_architecture");

pub const NETWORK_HOST: &str = "host";
pub const NETWORK_OWN: &str = "own";
pub const KIND_ONBOARD: &str = "onboard";
pub const CARRIES_DAEMON: &str = "daemon";
pub const MAX_VLAN: i64 = 4094;
/// Keys of a device's computing hardware.
pub const COMPUTE_KEYS: [&str; 5] = ["processor", "cores", "memory", "gpu", "gpu_memory"];
pub const DEFAULT_INTERFACE_TYPE: &str = "ethernet";
pub const FORWARDING_ROLES: [&str; 2] = ["switch", "router"];
pub const KIND_BUS: &str = "bus";

/// (device id, interface name); the interface is a null for an unspecified port of a forwarding device.
pub(crate) type Node = (Value, Value);

/// Why a resolution failed: a fault the description states, or what a malformed description runs into.
///
/// An E/E description is an experimental format no schema checks, so the resolution meets values of any type.
/// Where Python raised a builtin exception for one, the name of its class and its text are kept: the build
/// reports a description left out as `malformed description (<class>: <text>)`.
#[derive(Clone, Debug, PartialEq)]
pub enum EeError {
    /// An error of the designer: `ValidationError` for a fault of the description.
    Designer(Box<Error>),
    /// A builtin exception of Python.
    Malformed(PyError),
}

impl EeError {
    /// True for a `ValidationError`, which the build reports by its message alone.
    pub fn is_validation(&self) -> bool {
        matches!(self, EeError::Designer(error) if error.is_validation())
    }

    /// Name of the Python exception class: `type(exc).__name__`.
    ///
    /// An unexpected error that carries no class reads as `Exception`.
    pub fn class_name(&self) -> &'static str {
        match self {
            EeError::Malformed(error) => error.class,
            EeError::Designer(error) => error.class_name(),
        }
    }

    /// `str(exc)`.
    pub fn message(&self) -> &str {
        match self {
            EeError::Designer(error) => &error.message,
            EeError::Malformed(error) => &error.message,
        }
    }
}

impl fmt::Display for EeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for EeError {}

impl From<Box<Error>> for EeError {
    fn from(error: Box<Error>) -> Self {
        EeError::Designer(error)
    }
}

impl From<PyError> for EeError {
    fn from(error: PyError) -> Self {
        EeError::Malformed(error)
    }
}

impl From<EeError> for Box<Error> {
    fn from(error: EeError) -> Self {
        match error {
            EeError::Designer(error) => error,
            EeError::Malformed(error) => error.into(),
        }
    }
}

pub type EeResult<T> = std::result::Result<T, EeError>;

/// Returns the device entity of a name, for instances that are of one. The name is the value the description
/// gives, which may be no string.
pub type DeviceLookup<'a> = dyn Fn(&Value) -> EeResult<Rc<Config>> + 'a;

/// The lookup of device entities in a registry, for `resolve_ee_architecture`.
///
/// A name that is no string fails as the registry of the Python builder did for it: a list or a mapping is
/// not found, any other value cannot be searched for a type suffix.
pub fn registry_device_lookup(registry: &ConfigRegistry) -> impl Fn(&Value) -> EeResult<Rc<Config>> + '_ {
    move |name: &Value| match name {
        Value::Str(name) => Ok(registry.get_device(name)?),
        Value::List(_) | Value::Map(_) => {
            let available: Vec<&str> = registry
                .entities
                .values()
                .filter(|group| group.entity_type == ConfigType::DEVICE)
                .map(|group| group.name.as_str())
                .collect();
            Err(Error::validation(format!(
                "Device '{}' not found. Available devices: {}",
                name.py_str(),
                awsd_base::pyfmt::str_list_repr(&available)
            ))
            .into())
        }
        other => Err(PyError::new(
            "TypeError",
            format!("argument of type '{}' is not iterable", other.py_type_name()),
        )
        .into()),
    }
}

/// Rate in bit/s of an integer or a suffixed number such as 500k or 10G.
pub fn parse_bitrate(value: &Value) -> Result<Option<i64>, QuantityError> {
    parse_scaled(value)
}

/// The names given more than once, each once, in the order their repetition is met.
pub(crate) fn duplicates<'a>(names: impl IntoIterator<Item = &'a Value>) -> PyResult<Vec<Value>> {
    let mut seen: IndexSet<&Value> = IndexSet::new();
    let mut repeated: Vec<Value> = Vec::new();
    for name in names {
        if seen.contains(hashable(name)?) && !repeated.contains(name) {
            repeated.push(name.clone());
        }
        seen.insert(name);
    }
    Ok(repeated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use awsd_base::vlist;

    #[test]
    fn duplicates_are_listed_once_in_the_order_they_repeat() {
        let names = [
            Value::from("b"),
            Value::from("a"),
            Value::from("a"),
            Value::from("b"),
            Value::from("a"),
        ];
        assert_eq!(duplicates(&names).unwrap(), vec![Value::from("a"), Value::from("b")]);
        // Numbers of one value are one name, as in a Python set.
        let numbers = [Value::Int(1), Value::Bool(true), Value::Float(1.0)];
        assert_eq!(duplicates(&numbers).unwrap(), vec![Value::Bool(true)]);
        let unhashable = [vlist!["a"]];
        assert_eq!(duplicates(&unhashable).unwrap_err().message, "unhashable type: 'list'");
    }

    #[test]
    fn an_error_keeps_the_class_python_raised() {
        let validation: EeError = Error::validation("fault").into();
        assert!(validation.is_validation());
        assert_eq!(validation.class_name(), "ValidationError");
        let malformed: EeError = PyError::new("KeyError", "'name'").into();
        assert!(!malformed.is_validation());
        assert_eq!(
            (malformed.class_name(), malformed.to_string().as_str()),
            ("KeyError", "'name'")
        );
        let unexpected: EeError = Box::<Error>::from(PyError::new("TypeError", "no mapping")).into();
        assert_eq!(unexpected.class_name(), "TypeError");
        assert_eq!(EeError::from(Error::unexpected("fault")).class_name(), "Exception");
    }
}
