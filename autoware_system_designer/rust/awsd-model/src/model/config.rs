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

//! Entity configurations: what a design file of each entity type declares, as the parser reads it and the
//! registry resolves it.
//!
//! A configuration is owned data: `Clone` is the deep copy the registry takes before it merges a variant onto
//! its base and the builder takes before it applies a mode. The registry and the instances built from it share
//! one configuration read-only, as `Rc<Config>`; `Rc::ptr_eq` tells whether two of them are one definition.
//!
//! A section a design gives as free-form data (`connections`, `instances`, `modes`, `launch`, ...) is kept as
//! the `Value` the design file holds, a null when the design has none. A section the parser reads into records
//! (`inputs`, `components`, `compute_units`, ...) is a list of them. The shapes of the free-form sections:
//!
//! - `launch`: `plugin`, `executable`, `ros2_launch_file`, `node_output`, `args`, `container_name`, `type`,
//!   `launch_state`;
//! - a process: `name`, `trigger_conditions`, `outcomes`, `reads`;
//! - an instance of a module: `name`, `entity`;
//! - an argument: `name`; a mode: `name`, `description`, `default`;
//! - a variable: `name`, `value`, `default`; a variable file: `name`, `value`;
//! - a node group: `name`, `type`, `nodes`, `external`;
//! - an entry of a parameter set: `node`, `param_values`; an observation: `node`, `description`, `select`,
//!   `expect`.

use std::ops::{Deref, DerefMut};
use std::path::PathBuf;

use awsd_base::common::selectors::{observed_mode, observed_pattern, OBSERVED_KEYS};
use awsd_base::{ospath, pyfmt, Error, Logger, Map, Result, SourceMap, Value};
use indexmap::IndexMap;

use crate::model::domain::{ObserverDefinition, ParameterFileDefinition, ParameterValueDefinition, PortDefinition};
use crate::model::execution::LaunchState;
use crate::model::fields::{self, record_repr, FieldAccess, PyError, PyRepr};
use crate::model::serde::Dump;

static LOGGER: Logger = Logger::new("autoware_system_designer.model.config");

const NULL: &Value = &Value::Null;

/// A single topic remap directive from system YAML.
#[derive(Clone, Debug, PartialEq)]
pub struct RemapEntry {
    /// `{instance}.{port_type}.{port_name}`; port_type must be `publisher` or `server`.
    pub source: String,
    /// Absolute ROS topic, e.g. `/api/autoware/get/engage`.
    pub topic: String,
}

impl RemapEntry {
    pub fn from_dict(d: &Value) -> Result<RemapEntry> {
        let source = fields::item(d, "source")?;
        let topic = fields::item(d, "topic")?;
        const RECORD: &str = "RemapEntry";
        Ok(RemapEntry {
            source: fields::string(RECORD, "source", source)?,
            topic: fields::string(RECORD, "topic", topic)?,
        })
    }
}

impl PyRepr for RemapEntry {
    fn py_repr(&self) -> String {
        record_repr(
            "RemapEntry",
            &[("source", self.source.py_repr()), ("topic", self.topic.py_repr())],
        )
    }
}

impl FieldAccess for RemapEntry {
    fn get_field(&self, field: &str) -> Value {
        match field {
            "source" => Value::from(&self.source),
            "topic" => Value::from(&self.topic),
            _ => Value::Null,
        }
    }
}

impl Dump for RemapEntry {
    fn dump(&self) -> Value {
        let mut data = Map::new();
        data.insert("source", self.source.clone());
        data.insert("topic", self.topic.clone());
        Value::Map(data)
    }
}

/// A component of a system: an instance of a module or a node, bound to a compute unit.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Component {
    /// Name of the component; None when its entry gives none.
    pub name: Option<String>,
    /// Entity reference of the component; None when its entry gives none.
    pub entity: Option<String>,
    /// Instance path as the design writes it; a null places the component at its name under the root.
    pub path: Value,
    pub compute_unit: Option<String>,
    /// Parameter set references, applied in order.
    pub parameter_sets: Vec<String>,
    /// Debug component: every node under it is a debug node.
    pub debug: bool,
}

impl Component {
    pub fn from_dict(d: &Value) -> Result<Component> {
        if fields::contains(d, "parameter_sets")? && fields::contains(d, "parameter_set")? {
            LOGGER.warning(format!(
                "Component '{}' gives both 'parameter_sets' and 'parameter_set'; 'parameter_set' is ignored",
                fields::get_or_null(d, "name")?.py_str()
            ));
        }
        let name = fields::get_or_null(d, "name")?;
        let entity = fields::get_or_null(d, "entity")?;
        let path = fields::get_or_null(d, "path")?;
        let compute_unit = fields::get_or_null(d, "compute_unit")?;
        let parameter_sets = component_parameter_sets(d)?;
        let debug = fields::get_or_null(d, "debug")?;
        const RECORD: &str = "Component";
        Ok(Component {
            name: fields::optional_string(RECORD, "name", name)?,
            entity: fields::optional_string(RECORD, "entity", entity)?,
            path: path.clone(),
            compute_unit: fields::optional_string(RECORD, "compute_unit", compute_unit)?,
            parameter_sets: fields::strings(RECORD, "parameter_sets", &parameter_sets)?,
            debug: matches!(debug, Value::Bool(true)),
        })
    }
}

impl PyRepr for Component {
    fn py_repr(&self) -> String {
        record_repr(
            "Component",
            &[
                ("name", self.name.py_repr()),
                ("entity", self.entity.py_repr()),
                ("path", self.path.py_repr()),
                ("compute_unit", self.compute_unit.py_repr()),
                ("parameter_sets", self.parameter_sets.py_repr()),
                ("debug", self.debug.py_repr()),
            ],
        )
    }
}

impl FieldAccess for Component {
    fn get_field(&self, field: &str) -> Value {
        match field {
            "name" => Value::from(self.name.as_ref()),
            "entity" => Value::from(self.entity.as_ref()),
            "path" => self.path.clone(),
            "compute_unit" => Value::from(self.compute_unit.as_ref()),
            "parameter_sets" => Value::from(self.parameter_sets.clone()),
            "debug" => Value::Bool(self.debug),
            _ => Value::Null,
        }
    }
}

impl Dump for Component {
    fn dump(&self) -> Value {
        let mut data = Map::new();
        data.insert("name", self.name.clone());
        data.insert("entity", self.entity.clone());
        data.insert("path", self.path.clone());
        data.insert("compute_unit", self.compute_unit.clone());
        data.insert("parameter_sets", self.parameter_sets.clone());
        data.insert("debug", self.debug);
        Value::Map(data)
    }
}

pub const COMPUTE_UNIT_KINDS: [&str; 2] = ["onboard", "offboard"];

/// Debug levels of a system or mode: debug nodes and the connections into debug inputs run at "full"; at
/// "local" no domain bridge carries such a connection; at "off" debug nodes are not launched either.
pub const DEBUG_LEVELS: [&str; 3] = ["off", "local", "full"];
pub const DEFAULT_DEBUG_LEVEL: &str = "full";

/// Parameter set references of a component or subsystem instance: `parameter_sets`, else `parameter_set`.
///
/// One reference stands for a list of it. The references are the values the design holds, which are strings
/// in a design that passes its schema.
pub fn component_parameter_sets(component: &Value) -> Result<Vec<Value>> {
    let sets = if fields::contains(component, "parameter_sets")? {
        fields::item(component, "parameter_sets")?
    } else {
        fields::get_or_null(component, "parameter_set")?
    };
    parameter_set_list(sets)
}

/// The references a `parameter_sets` value stands for.
fn parameter_set_list(sets: &Value) -> Result<Vec<Value>> {
    if !sets.truthy() {
        return Ok(Vec::new());
    }
    match sets {
        Value::Str(_) => Ok(vec![sets.clone()]),
        other => Ok(fields::iterate(other)?),
    }
}

/// Entry lists that reference entities, with the field keying their entries; None keys an entry by its
/// position.
pub const REFERENCE_FIELDS: [(&str, Option<&str>); 3] = [
    ("instances", Some("name")),
    ("components", Some("name")),
    ("parameter_sets", None),
];

/// Field keying the entries of a reference list; the failure of the lookup for a field that is none.
fn reference_key_field(field_name: &str) -> Result<Option<&'static str>> {
    REFERENCE_FIELDS
        .iter()
        .find(|(name, _)| *name == field_name)
        .map(|(_, key_field)| *key_field)
        .ok_or_else(|| PyError::new("KeyError", pyfmt::str_repr(field_name)).into())
}

/// Key of an entry of a reference list.
pub fn reference_key<T: FieldAccess>(entry: &T, key_field: &str) -> Value {
    entry.get_field(key_field)
}

/// Keys of the entries of a reference list a design holds as free-form data.
pub fn entry_keys(entries: &Value, field_name: &str) -> Result<Vec<Value>> {
    let Some(key_field) = reference_key_field(field_name)? else {
        let count = parameter_set_list(entries)?.len();
        return Ok((0..count).map(Value::from).collect());
    };
    if !entries.truthy() {
        return Ok(Vec::new());
    }
    Ok(fields::iterate(entries)?
        .iter()
        .map(|entry| reference_key(entry, key_field))
        .filter(|key| !key.is_null())
        .collect())
}

/// Keys of the entries of a reference list of records.
pub fn entry_keys_of<T: FieldAccess>(entries: &[T], field_name: &str) -> Result<Vec<Value>> {
    let Some(key_field) = reference_key_field(field_name)? else {
        return Ok((0..entries.len()).map(Value::from).collect());
    };
    Ok(entries
        .iter()
        .map(|entry| reference_key(entry, key_field))
        .filter(|key| !key.is_null())
        .collect())
}

/// Package of the design declaring an entry of a config: the package its bare references resolve in.
pub fn declaring_package(config: Option<&ConfigCommon>, field_name: &str, key: &Value) -> Option<String> {
    config?.declaring_package(field_name, key)
}

/// Record the package declaring an entry of a config.
pub fn set_declaring_package(config: &mut ConfigCommon, field_name: &str, key: Value, package: Option<&str>) {
    config.set_declaring_package(field_name, key, package);
}

/// Debug level as written; YAML 1.1 reads a bare `off` as false.
pub fn debug_level_value(raw: &Value) -> Value {
    match raw {
        Value::Bool(false) => Value::from("off"),
        other => other.clone(),
    }
}

/// Unit names become launcher directory and file names and runtime selectors.
pub const COMPUTE_UNIT_NAME_PATTERN: &str = r"^[a-z][a-z0-9_]*$";

/// A communication domain declared by the system; compute units join one by name.
///
/// Units of one domain exchange topics directly; units of different domains do not. `id` is the identifier the
/// middleware knows the domain by; None leaves it to the environment. `prefix` is the name prefix the domain's
/// topics and services take in another domain, across a domain bridge.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CommunicationDomain {
    pub name: String,
    pub description: String,
    pub id: Option<i64>,
    pub prefix: Option<String>,
}

impl CommunicationDomain {
    pub fn from_dict(d: &Value) -> Result<CommunicationDomain> {
        let name = fields::item(d, "name")?;
        let description = fields::get(d, "description")?;
        let id = fields::get_or_null(d, "id")?;
        let prefix = fields::get_or_null(d, "prefix")?;
        const RECORD: &str = "CommunicationDomain";
        Ok(CommunicationDomain {
            name: fields::string(RECORD, "name", name)?,
            description: description.map_or(Ok(String::new()), |text| fields::string(RECORD, "description", text))?,
            id: fields::optional_int(RECORD, "id", id)?,
            prefix: fields::optional_string(RECORD, "prefix", prefix)?,
        })
    }
}

impl PyRepr for CommunicationDomain {
    fn py_repr(&self) -> String {
        record_repr(
            "CommunicationDomain",
            &[
                ("name", self.name.py_repr()),
                ("description", self.description.py_repr()),
                ("id", self.id.py_repr()),
                ("prefix", self.prefix.py_repr()),
            ],
        )
    }
}

impl FieldAccess for CommunicationDomain {
    fn get_field(&self, field: &str) -> Value {
        match field {
            "name" => Value::from(&self.name),
            "description" => Value::from(&self.description),
            "id" => Value::from(self.id),
            "prefix" => Value::from(self.prefix.as_ref()),
            _ => Value::Null,
        }
    }
}

impl Dump for CommunicationDomain {
    fn dump(&self) -> Value {
        let mut data = Map::new();
        data.insert("name", self.name.clone());
        data.insert("description", self.description.clone());
        if let Some(id) = self.id {
            data.insert("id", id);
        }
        if let Some(prefix) = &self.prefix {
            data.insert("prefix", prefix.clone());
        }
        Value::Map(data)
    }
}

/// A bridge declared by the system between two of its communication domains.
///
/// The bridge carries every connection whose ends lie in its two domains, in either direction. `type` names
/// the bridge process, which runs as a member of `compute_unit`. A topic or service of `shared_names` keeps its
/// name in both domains; one of `renames` takes the declared name on the far side; every other one takes the
/// prefix of its domain on the far side.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DomainBridge {
    pub name: String,
    pub r#type: String,
    pub compute_unit: String,
    pub domains: Vec<String>,
    pub shared_names: Vec<String>,
    pub renames: Vec<BridgeRename>,
}

impl DomainBridge {
    pub fn from_dict(d: &Value) -> Result<DomainBridge> {
        // `list(value or [])`
        let listed = |value: &Value| -> Result<Vec<Value>> {
            if value.truthy() {
                Ok(fields::iterate(value)?)
            } else {
                Ok(Vec::new())
            }
        };
        let name = fields::item(d, "name")?;
        let r#type = fields::get(d, "type")?;
        let compute_unit = fields::get(d, "compute_unit")?;
        let domains = listed(fields::get_or_null(d, "domains")?)?;
        let shared_names = listed(fields::get_or_null(d, "shared_names")?)?;
        let renames = listed(fields::get_or_null(d, "renames")?)?;
        let renames = renames.iter().map(BridgeRename::read).collect::<Result<Vec<_>>>()?;
        const RECORD: &str = "DomainBridge";
        let text = |field: &str, value: Option<&Value>| -> Result<String> {
            value.map_or(Ok(String::new()), |text| fields::string(RECORD, field, text))
        };
        Ok(DomainBridge {
            name: fields::string(RECORD, "name", name)?,
            r#type: text("type", r#type)?,
            compute_unit: text("compute_unit", compute_unit)?,
            domains: fields::strings(RECORD, "domains", &domains)?,
            shared_names: fields::strings(RECORD, "shared_names", &shared_names)?,
            renames: renames
                .into_iter()
                .map(BridgeRename::typed)
                .collect::<Result<Vec<_>>>()?,
        })
    }

    /// Declared far-side name of each (origin domain, name) pair.
    pub fn far_names(&self) -> IndexMap<(String, String), String> {
        self.renames
            .iter()
            .map(|entry| ((entry.origin.clone(), entry.name.clone()), entry.far_name.clone()))
            .collect()
    }
}

impl PyRepr for DomainBridge {
    fn py_repr(&self) -> String {
        record_repr(
            "DomainBridge",
            &[
                ("name", self.name.py_repr()),
                ("type", self.r#type.py_repr()),
                ("compute_unit", self.compute_unit.py_repr()),
                ("domains", self.domains.py_repr()),
                ("shared_names", self.shared_names.py_repr()),
                ("renames", self.renames.py_repr()),
            ],
        )
    }
}

impl FieldAccess for DomainBridge {
    fn get_field(&self, field: &str) -> Value {
        match field {
            "name" => Value::from(&self.name),
            "type" => Value::from(&self.r#type),
            "compute_unit" => Value::from(&self.compute_unit),
            "domains" => Value::from(self.domains.clone()),
            "shared_names" => Value::from(self.shared_names.clone()),
            "renames" => self.renames.dump(),
            _ => Value::Null,
        }
    }
}

impl Dump for DomainBridge {
    fn dump(&self) -> Value {
        let mut data = Map::new();
        data.insert("name", self.name.clone());
        data.insert("type", self.r#type.clone());
        data.insert("compute_unit", self.compute_unit.clone());
        data.insert("domains", self.domains.clone());
        // The lists are exported when empty too: no list is the default of a field made anew per record.
        data.insert("shared_names", self.shared_names.clone());
        data.insert("renames", self.renames.dump());
        Value::Map(data)
    }
}

/// A topic or service of domain `origin` named `far_name` in the other domain of its bridge.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BridgeRename {
    /// The `from` key.
    pub origin: String,
    pub name: String,
    /// The `as` key.
    pub far_name: String,
}

impl BridgeRename {
    pub fn from_dict(d: &Value) -> Result<BridgeRename> {
        BridgeRename::typed(BridgeRename::read(d)?)
    }

    /// The values of the keys of a rename, absent ones as the empty text.
    fn read(d: &Value) -> Result<[Value; 3]> {
        let field =
            |key: &str| -> Result<Value> { Ok(fields::get(d, key)?.cloned().unwrap_or_else(|| Value::from(""))) };
        Ok([field("from")?, field("name")?, field("as")?])
    }

    fn typed(values: [Value; 3]) -> Result<BridgeRename> {
        const RECORD: &str = "BridgeRename";
        let [origin, name, far_name] = values;
        Ok(BridgeRename {
            origin: fields::string(RECORD, "origin", &origin)?,
            name: fields::string(RECORD, "name", &name)?,
            far_name: fields::string(RECORD, "far_name", &far_name)?,
        })
    }
}

impl PyRepr for BridgeRename {
    fn py_repr(&self) -> String {
        record_repr(
            "BridgeRename",
            &[
                ("origin", self.origin.py_repr()),
                ("name", self.name.py_repr()),
                ("far_name", self.far_name.py_repr()),
            ],
        )
    }
}

impl Dump for BridgeRename {
    fn dump(&self) -> Value {
        let mut data = Map::new();
        data.insert("from", self.origin.clone());
        data.insert("name", self.name.clone());
        data.insert("as", self.far_name.clone());
        Value::Map(data)
    }
}

/// A compute unit declared by the system; components bind to one by name.
///
/// A unit is one independently launched environment (an ECU, a container or a partition) with no copy-free IPC
/// to other units. The hardware or execution environment hosting it is outside the system design.
///
/// An `onboard` unit runs on the deployed vehicle and gets a launcher. An `offboard` unit is a participant
/// outside the vehicle (infrastructure, cloud, remote operation); its components are declared for wiring only.
///
/// `requires` names the capabilities (e.g. `gpu`) the unit's execution environment has to provide, whatever
/// hardware that turns out to be; its entries are the values the design holds, and the E/E architecture
/// resolution rejects the ones that are no name.
///
/// `communication_domain` names the declared communication domain the unit's nodes run in; None takes the
/// default domain, the declared one of the lowest identifier, and without declared domains leaves it to the
/// environment.
#[derive(Clone, Debug, PartialEq)]
pub struct ComputeUnit {
    pub name: String,
    /// One of `COMPUTE_UNIT_KINDS`.
    pub kind: String,
    pub description: String,
    pub requires: Vec<Value>,
    pub communication_domain: Option<String>,
}

impl ComputeUnit {
    pub fn new(name: impl Into<String>) -> ComputeUnit {
        ComputeUnit {
            name: name.into(),
            kind: "onboard".to_string(),
            description: String::new(),
            requires: Vec::new(),
            communication_domain: None,
        }
    }

    pub fn from_dict(d: &Value) -> Result<ComputeUnit> {
        // One name or a list of names; the E/E architecture resolution rejects entries that are no name.
        let requires = match fields::get_or_null(d, "requires")? {
            Value::Null => Vec::new(),
            Value::List(items) => items.clone(),
            other => vec![other.clone()],
        };
        let name = fields::item(d, "name")?;
        let kind = fields::get(d, "kind")?;
        let description = fields::get(d, "description")?;
        let communication_domain = fields::get_or_null(d, "communication_domain")?;
        const RECORD: &str = "ComputeUnit";
        Ok(ComputeUnit {
            name: fields::string(RECORD, "name", name)?,
            kind: kind.map_or(Ok("onboard".to_string()), |kind| fields::string(RECORD, "kind", kind))?,
            description: description.map_or(Ok(String::new()), |text| fields::string(RECORD, "description", text))?,
            requires,
            communication_domain: fields::optional_string(RECORD, "communication_domain", communication_domain)?,
        })
    }
}

impl PyRepr for ComputeUnit {
    fn py_repr(&self) -> String {
        record_repr(
            "ComputeUnit",
            &[
                ("name", self.name.py_repr()),
                ("kind", self.kind.py_repr()),
                ("description", self.description.py_repr()),
                ("requires", self.requires.py_repr()),
                ("communication_domain", self.communication_domain.py_repr()),
            ],
        )
    }
}

impl FieldAccess for ComputeUnit {
    fn get_field(&self, field: &str) -> Value {
        match field {
            "name" => Value::from(&self.name),
            "kind" => Value::from(&self.kind),
            "description" => Value::from(&self.description),
            "requires" => Value::List(self.requires.clone()),
            "communication_domain" => Value::from(self.communication_domain.as_ref()),
            _ => Value::Null,
        }
    }
}

impl Dump for ComputeUnit {
    fn dump(&self) -> Value {
        let mut data = Map::new();
        data.insert("name", self.name.clone());
        data.insert("kind", self.kind.clone());
        data.insert("description", self.description.clone());
        data.insert("requires", Value::List(self.requires.clone()));
        if let Some(communication_domain) = &self.communication_domain {
            data.insert("communication_domain", communication_domain.clone());
        }
        Value::Map(data)
    }
}

pub const DEVICE_ROLES: [&str; 6] = ["ecu", "switch", "router", "sensor", "actuator", "other"];

/// Design files of the experimental E/E architecture; a failure in one warns and leaves the file out.
pub const EXPERIMENTAL_FILE_SUFFIXES: [&str; 2] = [".ee_architecture.yaml", ".device.yaml"];

/// Constants for entity types.
pub struct ConfigType;

impl ConfigType {
    pub const NODE: &'static str = "node";
    pub const MODULE: &'static str = "module";
    pub const PARAMETER_SET: &'static str = "parameter_set";
    pub const SYSTEM: &'static str = "system";
    pub const EE_ARCHITECTURE: &'static str = "ee_architecture";
    pub const DEVICE: &'static str = "device";

    /// Get all valid entity types.
    pub fn get_all_types() -> [&'static str; 6] {
        [
            ConfigType::NODE,
            ConfigType::MODULE,
            ConfigType::PARAMETER_SET,
            ConfigType::SYSTEM,
            ConfigType::EE_ARCHITECTURE,
            ConfigType::DEVICE,
        ]
    }
}

/// Constants for entity sub-types.
pub struct ConfigSubType;

impl ConfigSubType {
    // For SYSTEM
    pub const BASE: &'static str = "base";
    pub const VARIANT: &'static str = "variant";
}

/// What every entity configuration holds: the fields of the configuration of any entity type.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConfigCommon {
    pub name: String,
    pub full_name: String,
    pub entity_type: String,
    /// The design file as it was read.
    pub config: Value,
    pub file_path: PathBuf,
    pub source_map: Option<SourceMap>,
    pub package: Option<String>,
    pub sub_type: Option<String>,
    /// Package of the design declaring an entry that references an entity, by field and entry key, for entries
    /// a variant or a mode takes from another package; any other entry is declared by `package`.
    pub reference_packages: IndexMap<String, IndexMap<Value, String>>,
}

impl ConfigCommon {
    /// The common part of a configuration read from `file_path`, which is written as `Path(file_path)` is.
    pub fn new(
        name: impl Into<String>,
        full_name: impl Into<String>,
        entity_type: impl Into<String>,
        config: Value,
        file_path: &str,
    ) -> ConfigCommon {
        ConfigCommon {
            name: name.into(),
            full_name: full_name.into(),
            entity_type: entity_type.into(),
            config,
            file_path: PathBuf::from(ospath::pathlib_str(file_path)),
            ..Default::default()
        }
    }

    /// Package of the design declaring an entry of this config: the package its bare references resolve in.
    pub fn declaring_package(&self, field_name: &str, key: &Value) -> Option<String> {
        self.reference_packages
            .get(field_name)
            .and_then(|packages| packages.get(key))
            .cloned()
            .or_else(|| self.package.clone())
    }

    /// Record the package declaring an entry of this config.
    pub fn set_declaring_package(&mut self, field_name: &str, key: Value, package: Option<&str>) {
        let packages = self.reference_packages.entry(field_name.to_string()).or_default();
        match package {
            Some(package) if Some(package) != self.package.as_deref() => {
                packages.insert(key, package.to_string());
            }
            _ => {
                packages.shift_remove(&key);
            }
        }
    }
}

/// Gives a configuration of one entity type the fields every configuration holds.
macro_rules! config_common {
    ($config:ident) => {
        impl Deref for $config {
            type Target = ConfigCommon;

            fn deref(&self) -> &ConfigCommon {
                &self.common
            }
        }

        impl DerefMut for $config {
            fn deref_mut(&mut self) -> &mut ConfigCommon {
                &mut self.common
            }
        }
    };
}

/// Data structure for node entities.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NodeConfig {
    pub common: ConfigCommon,
    /// Parent entity name for variants.
    pub base: Option<String>,
    pub package_name: Option<String>,
    pub package_provider: Option<String>,
    /// "source" or "installed", set from workspace.yaml.
    pub package_resolution: Option<String>,
    /// The launch mapping of the design; a null without one.
    pub launch: Value,
    pub inputs: Vec<PortDefinition>,
    pub outputs: Vec<PortDefinition>,
    pub param_files: Option<Vec<ParameterFileDefinition>>,
    pub param_values: Option<Vec<ParameterValueDefinition>>,
    /// The processes of the design; a null without any.
    pub processes: Value,
    /// Debug node: removing it leaves the behavior of the system unchanged.
    pub debug: bool,
}

config_common!(NodeConfig);

impl NodeConfig {
    /// Ports only; the process serving them is started outside the design.
    pub fn design_only(&self) -> bool {
        LaunchState::from_config(&self.launch) == LaunchState::DesignOnly
    }

    /// Observer node: a parameter default holds `${observed ...}`; it subscribes the topics a parameter set
    /// selects for it.
    pub fn observer(&self) -> Result<Option<ObserverDefinition>> {
        let mut delivery = Vec::new();
        let mut keys: Vec<String> = Vec::new();
        for definition in self.param_values.iter().flatten() {
            if let Value::Str(text) = &definition.value {
                let found: Vec<String> = observed_pattern()
                    .captures_iter(text)
                    .filter_map(|captures| captures.get(1))
                    .map(|key| pyfmt::strip(key.as_str()).to_string())
                    .collect();
                if !found.is_empty() {
                    delivery.push(definition.clone());
                    keys.extend(found);
                }
            }
        }
        let known: Vec<&str> = OBSERVED_KEYS
            .iter()
            .flat_map(|(_, mode_keys)| mode_keys.iter().copied())
            .collect();
        let substitutions = |keys: &[&str]| -> String {
            keys.iter()
                .map(|key| format!("${{observed {key}}}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut unknown: Vec<&str> = keys
            .iter()
            .map(String::as_str)
            .filter(|key| !known.contains(key))
            .collect();
        unknown.sort_unstable();
        unknown.dedup();
        if !unknown.is_empty() {
            return Err(Error::validation(format!(
                "[E_OBSERVER_SUBSTITUTION] Node '{}' holds {}; one of {} is expected",
                self.name,
                substitutions(&unknown),
                substitutions(&known)
            )));
        }
        let Some(mode) = observed_mode(&keys) else {
            return Ok(None);
        };
        if mode == "mixed" {
            let keys_of = |mode: &str| -> String {
                OBSERVED_KEYS
                    .iter()
                    .find(|(name, _)| *name == mode)
                    .map(|(_, keys)| keys.join(", "))
                    .unwrap_or_default()
            };
            return Err(Error::validation(format!(
                "[E_OBSERVER_MODE] Node '{}' mixes the substitutions of a multiple observer ({}) and of a single \
                 one ({})",
                self.name,
                keys_of("multiple"),
                keys_of("single")
            )));
        }
        Ok(Some(ObserverDefinition {
            mode: mode.to_string(),
            param_values: delivery,
        }))
    }
}

/// Data structure for module entities.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModuleConfig {
    pub common: ConfigCommon,
    /// Parent entity name for variants.
    pub base: Option<String>,
    /// The instances of the module, each with its `name` and `entity`; a null without any.
    pub instances: Value,
    pub inputs: Vec<PortDefinition>,
    pub outputs: Vec<PortDefinition>,
    pub connections: Value,
}

config_common!(ModuleConfig);

/// Data structure for parameter set entities.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParameterSetConfig {
    pub common: ConfigCommon,
    pub parameters: Value,
    pub local_variables: Value,
    /// Topic selection of observer nodes.
    pub observations: Value,
}

config_common!(ParameterSetConfig);

/// Data structure for system entities.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemConfig {
    pub common: ConfigCommon,
    /// Parent entity name for variants.
    pub base: Option<String>,
    pub arguments: Value,
    pub modes: Value,
    /// Mode-specific overrides/removals, by mode name; a null without any.
    pub mode_configs: Value,
    /// System-level parameter sets.
    pub parameter_sets: Value,
    /// Declared domains; None without any.
    pub communication_domains: Option<Vec<CommunicationDomain>>,
    /// Declared units; None when the system declares none.
    pub compute_units: Option<Vec<ComputeUnit>>,
    /// Bridges between declared domains; None without any.
    pub domain_bridges: Option<Vec<DomainBridge>>,
    /// Hardware a component talks to, by logical name.
    pub peripherals: Value,
    pub components: Option<Vec<Component>>,
    pub connections: Value,
    pub variables: Value,
    pub variable_files: Value,
    pub node_groups: Value,
    pub remaps: Option<Vec<RemapEntry>>,
    /// Boundary ports of a subsystem, each bound to a topic; absent from system files.
    pub inputs: Option<Vec<PortDefinition>>,
    pub outputs: Option<Vec<PortDefinition>>,
    /// Parameters every node receives at the lowest priority: `{"param_files": [...], "param_values": [...]}`.
    pub global_parameters: Value,
    /// One of `DEBUG_LEVELS` as the design writes it; a null runs at `DEFAULT_DEBUG_LEVEL`.
    pub debug_level: Value,
    /// Subsystem boundary output -> lowest debug level at which a launched node outside the subsystem reads
    /// it: "local" for a reader in the domain of its publisher, "full" for readers in other domains.
    pub debug_reads: Value,
}

config_common!(SystemConfig);

impl SystemConfig {
    /// The debug level the system runs at: the one it declares, as a message prints it, or the default one.
    pub fn effective_debug_level(&self) -> String {
        if self.debug_level.truthy() {
            self.debug_level.py_str()
        } else {
            DEFAULT_DEBUG_LEVEL.to_string()
        }
    }
}

/// Data structure for E/E architecture entities.
///
/// The physical side of a deployment: networks, devices with their execution environments, the connections
/// between device interfaces, time synchronization, and the binding of each compute unit to one environment
/// and of each peripheral to one device. It names compute units and peripherals only, never components.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EeArchitectureConfig {
    pub common: ConfigCommon,
    /// Parent entity name for variants.
    pub base: Option<String>,
    pub networks: Value,
    pub devices: Value,
    pub connections: Value,
    pub time_sync: Value,
    pub bindings: Value,
    pub main_environment: Value,
}

config_common!(EeArchitectureConfig);

/// Data structure for device entities.
///
/// One kind of hardware: its interfaces, the execution environments it offers, and for a composite device its
/// parts and the connections between them. An E/E architecture instantiates it by name.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceConfig {
    pub common: ConfigCommon,
    /// One of `DEVICE_ROLES`, as the design writes it.
    pub role: Value,
    pub hardware: Value,
    pub interfaces: Value,
    pub environments: Value,
    pub parts: Value,
    pub connections: Value,
}

impl Default for DeviceConfig {
    fn default() -> Self {
        DeviceConfig {
            common: ConfigCommon::default(),
            role: Value::from("other"),
            hardware: Value::Null,
            interfaces: Value::Null,
            environments: Value::Null,
            parts: Value::Null,
            connections: Value::Null,
        }
    }
}

config_common!(DeviceConfig);

/// The configuration of an entity of any type.
///
/// The fields every configuration holds are read through the configuration itself (`config.name`,
/// `config.file_path`); the ones of an entity type through `as_node`, `as_system` and the like, which also
/// tell what the configuration is.
#[derive(Clone, Debug, PartialEq)]
pub enum Config {
    Node(NodeConfig),
    Module(ModuleConfig),
    ParameterSet(ParameterSetConfig),
    System(SystemConfig),
    EeArchitecture(EeArchitectureConfig),
    Device(DeviceConfig),
}

impl Deref for Config {
    type Target = ConfigCommon;

    fn deref(&self) -> &ConfigCommon {
        match self {
            Config::Node(config) => &config.common,
            Config::Module(config) => &config.common,
            Config::ParameterSet(config) => &config.common,
            Config::System(config) => &config.common,
            Config::EeArchitecture(config) => &config.common,
            Config::Device(config) => &config.common,
        }
    }
}

impl DerefMut for Config {
    fn deref_mut(&mut self) -> &mut ConfigCommon {
        match self {
            Config::Node(config) => &mut config.common,
            Config::Module(config) => &mut config.common,
            Config::ParameterSet(config) => &mut config.common,
            Config::System(config) => &mut config.common,
            Config::EeArchitecture(config) => &mut config.common,
            Config::Device(config) => &mut config.common,
        }
    }
}

/// Gives `Config` the conversion from, and the access to, the configuration of one entity type.
macro_rules! config_variant {
    ($variant:ident, $config:ident, $is:ident, $as_ref:ident, $as_mut:ident) => {
        impl From<$config> for Config {
            fn from(config: $config) -> Config {
                Config::$variant(config)
            }
        }

        impl Config {
            pub fn $is(&self) -> bool {
                matches!(self, Config::$variant(_))
            }

            pub fn $as_ref(&self) -> Option<&$config> {
                match self {
                    Config::$variant(config) => Some(config),
                    _ => None,
                }
            }

            pub fn $as_mut(&mut self) -> Option<&mut $config> {
                match self {
                    Config::$variant(config) => Some(config),
                    _ => None,
                }
            }
        }
    };
}

config_variant!(Node, NodeConfig, is_node, as_node, as_node_mut);
config_variant!(Module, ModuleConfig, is_module, as_module, as_module_mut);
config_variant!(
    ParameterSet,
    ParameterSetConfig,
    is_parameter_set,
    as_parameter_set,
    as_parameter_set_mut
);
config_variant!(System, SystemConfig, is_system, as_system, as_system_mut);
config_variant!(
    EeArchitecture,
    EeArchitectureConfig,
    is_ee_architecture,
    as_ee_architecture,
    as_ee_architecture_mut
);
config_variant!(Device, DeviceConfig, is_device, as_device, as_device_mut);

impl Config {
    /// Name of the class of the configuration.
    pub fn class_name(&self) -> &'static str {
        match self {
            Config::Node(_) => "NodeConfig",
            Config::Module(_) => "ModuleConfig",
            Config::ParameterSet(_) => "ParameterSetConfig",
            Config::System(_) => "SystemConfig",
            Config::EeArchitecture(_) => "EeArchitectureConfig",
            Config::Device(_) => "DeviceConfig",
        }
    }

    /// Parent entity name of a variant; None for a configuration of a type without variants.
    pub fn base(&self) -> Option<&str> {
        match self {
            Config::Node(config) => config.base.as_deref(),
            Config::Module(config) => config.base.as_deref(),
            Config::System(config) => config.base.as_deref(),
            Config::EeArchitecture(config) => config.base.as_deref(),
            Config::ParameterSet(_) | Config::Device(_) => None,
        }
    }

    /// Declared input ports; none for a configuration that has no such field or holds none.
    pub fn inputs(&self) -> &[PortDefinition] {
        match self {
            Config::Node(config) => &config.inputs,
            Config::Module(config) => &config.inputs,
            Config::System(config) => config.inputs.as_deref().unwrap_or(&[]),
            _ => &[],
        }
    }

    /// Declared output ports; none for a configuration that has no such field or holds none.
    pub fn outputs(&self) -> &[PortDefinition] {
        match self {
            Config::Node(config) => &config.outputs,
            Config::Module(config) => &config.outputs,
            Config::System(config) => config.outputs.as_deref().unwrap_or(&[]),
            _ => &[],
        }
    }

    /// The `connections` of the design; a null for a configuration that has no such field.
    pub fn connections(&self) -> &Value {
        match self {
            Config::Module(config) => &config.connections,
            Config::System(config) => &config.connections,
            Config::EeArchitecture(config) => &config.connections,
            Config::Device(config) => &config.connections,
            Config::Node(_) | Config::ParameterSet(_) => NULL,
        }
    }

    /// Remap entries of a system; none for any other configuration.
    pub fn remaps(&self) -> &[RemapEntry] {
        match self {
            Config::System(config) => config.remaps.as_deref().unwrap_or(&[]),
            _ => &[],
        }
    }

    /// The `peripherals` of a system; a null for any other configuration.
    pub fn peripherals(&self) -> &Value {
        match self {
            Config::System(config) => &config.peripherals,
            _ => NULL,
        }
    }

    /// The `parameter_sets` of a system; a null for any other configuration.
    pub fn parameter_sets(&self) -> &Value {
        match self {
            Config::System(config) => &config.parameter_sets,
            _ => NULL,
        }
    }

    /// The `mode_configs` of a system; a null for any other configuration.
    pub fn mode_configs(&self) -> &Value {
        match self {
            Config::System(config) => &config.mode_configs,
            _ => NULL,
        }
    }

    /// The `instances` of a module; a null for any other configuration.
    pub fn instances(&self) -> &Value {
        match self {
            Config::Module(config) => &config.instances,
            _ => NULL,
        }
    }

    /// The `components` of a system; None for any other configuration and for a system without any.
    pub fn components(&self) -> Option<&[Component]> {
        match self {
            Config::System(config) => config.components.as_deref(),
            _ => None,
        }
    }

    /// Keys of the entries of a reference list of this configuration: `entry_keys` of the field `field_name`
    /// (one of `REFERENCE_FIELDS`), which is empty for a configuration without the field.
    pub fn entry_keys(&self, field_name: &str) -> Result<Vec<Value>> {
        match field_name {
            "components" => entry_keys_of(self.components().unwrap_or(&[]), field_name),
            "instances" => entry_keys(self.instances(), field_name),
            "parameter_sets" => entry_keys(self.parameter_sets(), field_name),
            _ => entry_keys(NULL, field_name),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use awsd_base::{vlist, vmap, ErrorKind};

    use super::*;

    fn node(name: &str, values: &[(&str, &str)]) -> NodeConfig {
        let mut node = NodeConfig {
            common: ConfigCommon::new(
                name,
                format!("{name}.node"),
                ConfigType::NODE,
                Value::Null,
                "/ws/src/pkg/a.node.yaml",
            ),
            ..Default::default()
        };
        let definitions: Vec<ParameterValueDefinition> = values
            .iter()
            .map(|(name, value)| ParameterValueDefinition::new(*name, Value::from(*value), None))
            .collect();
        node.param_values = Some(definitions);
        node
    }

    #[test]
    fn a_configuration_tells_its_entity_type_and_gives_the_common_fields() {
        let mut config = Config::from(node("filter", &[]));
        assert!(config.is_node() && !config.is_system());
        assert_eq!(config.class_name(), "NodeConfig");
        assert_eq!(config.name, "filter");
        assert_eq!(config.file_path, PathBuf::from("/ws/src/pkg/a.node.yaml"));
        assert!(config.as_system().is_none());
        config.package = Some("pkg".to_string());
        assert_eq!(config.as_node().and_then(|node| node.package.as_deref()), Some("pkg"));
        if let Some(node) = config.as_node_mut() {
            node.debug = true;
        }
        assert_eq!(config.as_node().map(|node| node.debug), Some(true));
        assert_eq!(config.connections(), &Value::Null);
        assert!(config.inputs().is_empty() && config.remaps().is_empty());
    }

    #[test]
    fn a_clone_is_a_deep_copy_and_a_shared_configuration_is_one_object() {
        let system = SystemConfig {
            components: Some(vec![Component {
                name: Some("a".to_string()),
                ..Default::default()
            }]),
            modes: vlist![vmap! {"name" => "default"}],
            ..Default::default()
        };
        let base = Rc::new(Config::from(system));
        let shared = Rc::clone(&base);
        assert!(Rc::ptr_eq(&base, &shared));

        let mut variant = (*base).clone();
        if let Some(system) = variant.as_system_mut() {
            system
                .components
                .get_or_insert_with(Vec::new)
                .push(Component::default());
            if let Some(modes) = system.modes.as_list_mut() {
                modes.clear();
            }
        }
        assert_eq!(base.components().map(<[Component]>::len), Some(1));
        assert_eq!(base.as_system().map(|system| system.modes.items().len()), Some(1));
        assert_eq!(variant.components().map(<[Component]>::len), Some(2));
        assert_ne!(*base, variant);
    }

    #[test]
    fn records_read_a_design_and_fail_as_the_lookup_of_a_missing_key() -> Result<()> {
        let unit = ComputeUnit::from_dict(&vmap! {"name" => "main_ecu", "requires" => "gpu"})?;
        assert_eq!(unit.kind, "onboard");
        assert_eq!(unit.requires, [Value::from("gpu")]);
        assert_eq!(
            unit.py_repr(),
            "ComputeUnit(name='main_ecu', kind='onboard', description='', requires=['gpu'], communication_domain=None)"
        );
        assert_eq!(
            unit.dump(),
            vmap! {"name" => "main_ecu", "kind" => "onboard", "description" => "", "requires" => vlist!["gpu"]}
        );

        let Err(error) = ComputeUnit::from_dict(&vmap! {"kind" => "onboard"}) else {
            panic!("a unit without a name is expected to fail");
        };
        assert_eq!((error.kind, error.message.as_str()), (ErrorKind::Unexpected, "'name'"));

        let Err(error) = ComputeUnit::from_dict(&vmap! {"name" => 5i64}) else {
            panic!("a name that is no string is expected to fail");
        };
        assert_eq!(
            (error.kind, error.message.as_str()),
            (ErrorKind::Validation, "ComputeUnit.name must be a string, got 5")
        );

        let bridge = DomainBridge::from_dict(&vmap! {
            "name" => "bridge",
            "domains" => vlist!["d1", "d2"],
            "renames" => vlist![vmap! {"from" => "d1", "name" => "/a", "as" => "/b"}],
        })?;
        assert_eq!(
            bridge
                .far_names()
                .get(&("d1".to_string(), "/a".to_string()))
                .map(String::as_str),
            Some("/b")
        );
        assert_eq!(
            bridge.dump(),
            vmap! {
                "name" => "bridge",
                "type" => "",
                "compute_unit" => "",
                "domains" => vlist!["d1", "d2"],
                "shared_names" => vlist![],
                "renames" => vlist![vmap! {"from" => "d1", "name" => "/a", "as" => "/b"}],
            }
        );
        Ok(())
    }

    #[test]
    fn parameter_sets_of_a_component_are_a_list_of_references() -> Result<()> {
        assert_eq!(
            component_parameter_sets(&vmap! {"parameter_sets" => "a"})?,
            [Value::from("a")]
        );
        assert_eq!(
            component_parameter_sets(&vmap! {"parameter_set" => vlist!["a", "b"]})?.len(),
            2
        );
        assert!(component_parameter_sets(&vmap! {"parameter_sets" => Value::Null, "parameter_set" => "a"})?.is_empty());
        let component = Component::from_dict(&vmap! {"name" => "a", "entity" => "A.module", "parameter_set" => "p"})?;
        assert_eq!(component.parameter_sets, ["p"]);
        assert_eq!(
            entry_keys(&vlist![vmap! {"name" => "x"}, vmap! {"entity" => "y"}], "instances")?,
            [Value::from("x")]
        );
        assert_eq!(
            entry_keys(&vlist!["p", "q"], "parameter_sets")?,
            [Value::Int(0), Value::Int(1)]
        );
        assert_eq!(entry_keys_of(&[component], "components")?, [Value::from("a")]);
        Ok(())
    }

    #[test]
    fn the_declaring_package_of_an_entry_is_recorded_when_it_is_another_package() {
        let mut common = ConfigCommon {
            package: Some("pkg_a".to_string()),
            ..Default::default()
        };
        let key = Value::from("lidar");
        assert_eq!(
            declaring_package(Some(&common), "components", &key).as_deref(),
            Some("pkg_a")
        );
        set_declaring_package(&mut common, "components", key.clone(), Some("pkg_b"));
        assert_eq!(
            declaring_package(Some(&common), "components", &key).as_deref(),
            Some("pkg_b")
        );
        set_declaring_package(&mut common, "components", key.clone(), Some("pkg_a"));
        assert_eq!(
            declaring_package(Some(&common), "components", &key).as_deref(),
            Some("pkg_a")
        );
        assert_eq!(common.reference_packages.get("components").map(IndexMap::len), Some(0));
        assert_eq!(declaring_package(None, "components", &key), None);
    }

    #[test]
    fn an_observer_is_a_node_with_observed_substitutions() -> Result<()> {
        assert_eq!(node("plain", &[("a", "1")]).observer()?, None);
        let observer = node(
            "monitor",
            &[
                ("topics", "${observed topic_list}"),
                ("types", "${observed  message_type_list }"),
                ("x", "1"),
            ],
        );
        let Some(definition) = observer.observer()? else {
            panic!("the node is an observer");
        };
        assert_eq!(definition.mode, "multiple");
        assert_eq!(definition.param_values.len(), 2);

        let Err(error) = node(
            "monitor",
            &[("a", "${observed zz}"), ("b", "${observed bogus} ${observed zz}")],
        )
        .observer() else {
            panic!("an unknown substitution is expected to fail");
        };
        assert_eq!(
            error.message,
            "[E_OBSERVER_SUBSTITUTION] Node 'monitor' holds ${observed bogus}, ${observed zz}; one of \
             ${observed topic_list}, ${observed message_type_list}, ${observed topic}, ${observed message_type} \
             is expected"
        );

        let Err(error) = node(
            "monitor",
            &[("a", "${observed topic_list}"), ("b", "${observed message_type}")],
        )
        .observer() else {
            panic!("the substitutions of both observer modes are expected to fail");
        };
        assert_eq!(
            error.message,
            "[E_OBSERVER_MODE] Node 'monitor' mixes the substitutions of a multiple observer (topic_list, \
             message_type_list) and of a single one (topic, message_type)"
        );
        Ok(())
    }

    #[test]
    fn debug_levels_of_a_system() {
        assert_eq!(debug_level_value(&Value::Bool(false)), Value::from("off"));
        assert_eq!(debug_level_value(&Value::from("local")), Value::from("local"));
        let mut system = SystemConfig::default();
        assert_eq!(system.effective_debug_level(), DEFAULT_DEBUG_LEVEL);
        system.debug_level = Value::from("off");
        assert_eq!(system.effective_debug_level(), "off");
        let mut design_only = node("served", &[]);
        design_only.launch = vmap! {"launch_state" => "design_only"};
        assert!(design_only.design_only());
        assert!(!node("launched", &[]).design_only());
    }
}
