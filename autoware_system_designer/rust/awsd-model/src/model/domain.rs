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

//! Definitions a design file gives for the ports and parameters of an entity, and the roles and priorities
//! they are classified by.

use awsd_base::pyfmt;
use awsd_base::{Error, Result, Value};

use crate::model::fields::{self, record_repr, FieldAccess, PyRepr};

/// Parameter type with priority ordering (lower value = lower priority).
/// Used only for individual parameters, not parameter files.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ParameterType {
    /// Global parameter (lowest priority)
    Global = 0,
    /// Parameter loaded from default parameter file
    DefaultFile = 1,
    /// Default parameter
    Default = 2,
    /// Parameter loaded from override parameter file
    OverrideFile = 3,
    /// Directly set override parameter
    Override = 4,
    /// Parameter loaded from mode parameter file
    ModeFile = 5,
    /// Mode specific parameter (highest priority)
    Mode = 6,
}

impl ParameterType {
    /// Every member, in the order of its priority.
    pub const ALL: [ParameterType; 7] = [
        ParameterType::Global,
        ParameterType::DefaultFile,
        ParameterType::Default,
        ParameterType::OverrideFile,
        ParameterType::Override,
        ParameterType::ModeFile,
        ParameterType::Mode,
    ];

    /// Priority of the member.
    pub fn value(self) -> i64 {
        self as i64
    }

    /// Name of the member, in upper case.
    pub fn name(self) -> &'static str {
        match self {
            ParameterType::Global => "GLOBAL",
            ParameterType::DefaultFile => "DEFAULT_FILE",
            ParameterType::Default => "DEFAULT",
            ParameterType::OverrideFile => "OVERRIDE_FILE",
            ParameterType::Override => "OVERRIDE",
            ParameterType::ModeFile => "MODE_FILE",
            ParameterType::Mode => "MODE",
        }
    }
}

// Roles of a port. A publisher owns the name of its topic and a server the name of its service: the source
// side of a connection. A subscriber and a client take the name: the target side.
pub const SOURCE_ROLES: [&str; 2] = ["publisher", "server"];
pub const TARGET_ROLES: [&str; 2] = ["subscriber", "client"];
pub const TOPIC_ROLES: [&str; 2] = ["publisher", "subscriber"];
pub const SERVICE_ROLES: [&str; 2] = ["server", "client"];
pub const PORT_ROLES: [&str; 4] = ["publisher", "subscriber", "server", "client"];

/// Namespace of the node-local name a port is remapped from when its design names none: that of its side.
fn remap_namespace(role: &str) -> Option<&'static str> {
    match role {
        "subscriber" | "client" => Some("input"),
        "publisher" | "server" => Some("output"),
        _ => None,
    }
}

/// Node-local name a port of `role` is remapped from when its design gives no `remap_target`.
///
/// A role that is no port role is the `KeyError` of the lookup.
pub fn default_remap_target(role: &str, name: &str) -> Result<String> {
    let namespace = remap_namespace(role).ok_or_else(|| Error::unexpected_class("KeyError", pyfmt::str_repr(role)))?;
    Ok(format!("~/{namespace}/{name}"))
}

/// Typed definition for a port of a node or module.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PortDefinition {
    pub name: String,
    /// One of `PORT_ROLES`.
    pub port_role: String,
    pub message_type: Option<String>,
    pub remap_target: Option<String>,
    /// Global ROS topic override (the "global" key).
    pub global_topic: Option<String>,
    /// Topic a subsystem interface port is bound to; absent from design files.
    pub topic: Option<String>,
    /// Debug output (debug data) or debug input (reader of data for debugging).
    pub debug: bool,
    /// QoS as the design writes it; a null without one.
    pub qos: Value,
}

impl PortDefinition {
    pub fn new(name: impl Into<String>, port_role: impl Into<String>) -> Self {
        PortDefinition {
            name: name.into(),
            port_role: port_role.into(),
            ..Default::default()
        }
    }

    pub fn from_dict(d: &Value) -> Result<PortDefinition> {
        let name = fields::item(d, "name")?;
        let port_role = fields::item(d, "port_role")?;
        let message_type = fields::get_or_null(d, "message_type")?;
        let remap_target = fields::get_or_null(d, "remap_target")?;
        let global_topic = fields::get_or_null(d, "global")?;
        let debug = fields::get_or_null(d, "debug")?;
        let qos = fields::get_or_null(d, "qos")?;
        const RECORD: &str = "PortDefinition";
        Ok(PortDefinition {
            name: fields::string(RECORD, "name", name)?,
            port_role: fields::string(RECORD, "port_role", port_role)?,
            message_type: fields::optional_string(RECORD, "message_type", message_type)?,
            remap_target: fields::optional_string(RECORD, "remap_target", remap_target)?,
            global_topic: fields::optional_string(RECORD, "global_topic", global_topic)?,
            topic: None,
            debug: matches!(debug, Value::Bool(true)),
            qos: if qos.truthy() { qos.clone() } else { Value::Null },
        })
    }
}

impl PyRepr for PortDefinition {
    fn py_repr(&self) -> String {
        record_repr(
            "PortDefinition",
            &[
                ("name", self.name.py_repr()),
                ("port_role", self.port_role.py_repr()),
                ("message_type", self.message_type.py_repr()),
                ("remap_target", self.remap_target.py_repr()),
                ("global_topic", self.global_topic.py_repr()),
                ("topic", self.topic.py_repr()),
                ("debug", self.debug.py_repr()),
                ("qos", self.qos.py_repr()),
            ],
        )
    }
}

impl FieldAccess for PortDefinition {
    fn get_field(&self, field: &str) -> Value {
        match field {
            "name" => Value::from(&self.name),
            "port_role" => Value::from(&self.port_role),
            "message_type" => Value::from(self.message_type.as_ref()),
            "remap_target" => Value::from(self.remap_target.as_ref()),
            "global_topic" => Value::from(self.global_topic.as_ref()),
            "topic" => Value::from(self.topic.as_ref()),
            "debug" => Value::Bool(self.debug),
            "qos" => self.qos.clone(),
            _ => Value::Null,
        }
    }
}

/// Typed definition for a parameter file reference.
#[derive(Clone, Debug, PartialEq)]
pub struct ParameterFileDefinition {
    pub name: String,
    /// File path.
    pub path: String,
    /// Whether launch substitutions in the file content are performed.
    pub allow_substs: bool,
}

impl ParameterFileDefinition {
    pub fn new(name: impl Into<String>, path: impl Into<String>) -> Self {
        ParameterFileDefinition {
            name: name.into(),
            path: path.into(),
            allow_substs: true,
        }
    }

    pub fn from_dict(d: &Value) -> Result<ParameterFileDefinition> {
        // The path is the first of `value`, `default` and the empty text that is true.
        let value = fields::get_or_null(d, "value")?;
        let path = if value.truthy() {
            value
        } else {
            fields::get_or_null(d, "default")?
        };
        let name = fields::item(d, "name")?;
        let allow_substs = fields::get(d, "allow_substs")?.map_or(true, Value::truthy);
        const RECORD: &str = "ParameterFileDefinition";
        Ok(ParameterFileDefinition {
            name: fields::string(RECORD, "name", name)?,
            path: if path.truthy() {
                fields::string(RECORD, "path", path)?
            } else {
                String::new()
            },
            allow_substs,
        })
    }
}

impl PyRepr for ParameterFileDefinition {
    fn py_repr(&self) -> String {
        record_repr(
            "ParameterFileDefinition",
            &[
                ("name", self.name.py_repr()),
                ("path", self.path.py_repr()),
                ("allow_substs", self.allow_substs.py_repr()),
            ],
        )
    }
}

impl FieldAccess for ParameterFileDefinition {
    fn get_field(&self, field: &str) -> Value {
        match field {
            "name" => Value::from(&self.name),
            "path" => Value::from(&self.path),
            "allow_substs" => Value::Bool(self.allow_substs),
            _ => Value::Null,
        }
    }
}

/// Typed definition for an inline parameter value.
#[derive(Clone, Debug, PartialEq)]
pub struct ParameterValueDefinition {
    pub name: String,
    /// Resolved value (from "value" or "default" in YAML).
    pub value: Value,
    /// Declared type; None when the design gives none.
    pub r#type: Option<String>,
}

impl ParameterValueDefinition {
    pub fn new(name: impl Into<String>, value: Value, r#type: Option<String>) -> Self {
        ParameterValueDefinition {
            name: name.into(),
            value,
            r#type,
        }
    }

    pub fn from_dict(d: &Value) -> Result<ParameterValueDefinition> {
        let value = if fields::contains(d, "value")? {
            fields::item(d, "value")?
        } else {
            fields::get_or_null(d, "default")?
        };
        let name = fields::item(d, "name")?;
        let r#type = fields::get_or_null(d, "type")?;
        const RECORD: &str = "ParameterValueDefinition";
        Ok(ParameterValueDefinition {
            name: fields::string(RECORD, "name", name)?,
            value: value.clone(),
            r#type: fields::optional_string(RECORD, "type", r#type)?,
        })
    }
}

impl PyRepr for ParameterValueDefinition {
    fn py_repr(&self) -> String {
        record_repr(
            "ParameterValueDefinition",
            &[
                ("name", self.name.py_repr()),
                ("value", self.value.py_repr()),
                ("type", self.r#type.py_repr()),
            ],
        )
    }
}

impl FieldAccess for ParameterValueDefinition {
    fn get_field(&self, field: &str) -> Value {
        match field {
            "name" => Value::from(&self.name),
            "value" => self.value.clone(),
            "type" => Value::from(self.r#type.as_ref()),
            _ => Value::Null,
        }
    }
}

/// Observer of a node design: its parameters holding `${observed ...}` substitutions.
///
/// `mode` "multiple" takes zero or more topics, "single" exactly one. `param_values` are the delivery
/// parameters, the node parameters whose default holds a substitution.
#[derive(Clone, Debug, PartialEq)]
pub struct ObserverDefinition {
    pub mode: String,
    pub param_values: Vec<ParameterValueDefinition>,
}

impl PyRepr for ObserverDefinition {
    fn py_repr(&self) -> String {
        record_repr(
            "ObserverDefinition",
            &[
                ("mode", self.mode.py_repr()),
                ("param_values", self.param_values.py_repr()),
            ],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use awsd_base::vmap;

    #[test]
    fn port_definition_reads_the_keys_of_a_design() {
        let d = vmap! {"name" => "points", "port_role" => "publisher", "global" => "/points", "debug" => "yes",
        "qos" => vmap! {}};
        let port = PortDefinition::from_dict(&d).unwrap();
        assert_eq!(port.global_topic.as_deref(), Some("/points"));
        assert!(!port.debug);
        assert!(port.qos.is_null());
        assert_eq!(
            port.py_repr(),
            "PortDefinition(name='points', port_role='publisher', message_type=None, remap_target=None, \
             global_topic='/points', topic=None, debug=False, qos=None)"
        );
        assert_eq!(
            PortDefinition::from_dict(&vmap! {"name" => "a"}).unwrap_err().message,
            "'port_role'"
        );
    }

    #[test]
    fn parameter_definitions_take_value_before_default() {
        let file = ParameterFileDefinition::from_dict(&vmap! {"name" => "f", "value" => "", "default" => "a.yaml"});
        assert_eq!(file.unwrap(), ParameterFileDefinition::new("f", "a.yaml"));
        let value =
            ParameterValueDefinition::from_dict(&vmap! {"name" => "p", "value" => Value::Null, "default" => 1i64});
        assert_eq!(value.unwrap().value, Value::Null);
        let value = ParameterValueDefinition::from_dict(&vmap! {"name" => "p", "default" => 1i64}).unwrap();
        assert_eq!(
            value.py_repr(),
            "ParameterValueDefinition(name='p', value=1, type=None)"
        );
    }

    #[test]
    fn remap_target_is_in_the_namespace_of_the_side() {
        assert_eq!(default_remap_target("client", "a").unwrap(), "~/input/a");
        assert_eq!(default_remap_target("server", "a").unwrap(), "~/output/a");
        assert_eq!(default_remap_target("x", "a").unwrap_err().message, "'x'");
        assert_eq!(ParameterType::ModeFile.name(), "MODE_FILE");
        assert!(ParameterType::Mode.value() > ParameterType::Override.value());
    }
}
