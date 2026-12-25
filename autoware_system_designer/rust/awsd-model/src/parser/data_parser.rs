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

//! Parser of entity configuration files: a design file becomes the configuration of its entity type.

use awsd_base::common::parameter_types::{coerce_numeric_value, normalize_type_name, NumericErrorKind};
use awsd_base::{format_source, ospath, Error, ErrorContext, Logger, Map, Result, SourceLocation, SourceMap, Value};

use crate::model::config::{
    debug_level_value, CommunicationDomain, Component, ComputeUnit, Config, ConfigCommon, ConfigSubType, ConfigType,
    DeviceConfig, DomainBridge, EeArchitectureConfig, ModuleConfig, NodeConfig, ParameterSetConfig, RemapEntry,
    SystemConfig,
};
use crate::model::domain::{ParameterFileDefinition, ParameterValueDefinition, PortDefinition};
use crate::model::fields::{self, PyError};
use crate::parser::data_validator::{entity_name_decode, entity_name_decode_value, validate_entity};
use crate::parser::yaml_parser::yaml_parser;

static LOGGER: Logger = Logger::new("autoware_system_designer.parser.data_parser");

const NULL: &Value = &Value::Null;

fn build_source_location(file_path: &str, source_map: Option<&SourceMap>, yaml_path: &str) -> SourceLocation {
    SourceLocation::of(source_map, Some(std::path::Path::new(file_path)), Some(yaml_path))
}

fn coerce_param_value(
    value: &Value,
    param_type: &Value,
    file_path: &str,
    source_map: Option<&SourceMap>,
    yaml_path: &str,
) -> Result<Value> {
    let Some(type_name) = normalize_type_name(param_type).filter(|name| !name.is_empty()) else {
        return Ok(value.clone());
    };
    coerce_numeric_value(value, Some(&type_name)).map_err(|error| {
        if error.is_value_error() {
            let src = build_source_location(file_path, source_map, yaml_path);
            Error::validation(format!("{error}{}", format_source(Some(&src))))
        } else {
            let class = match error.kind {
                NumericErrorKind::Overflow => "OverflowError",
                NumericErrorKind::InvalidOperation => "InvalidOperation",
                _ => "ValueError",
            };
            Error::unexpected_class(class, error.to_string())
        }
    })
}

fn normalize_param_list(
    parameters: Option<&mut Value>,
    file_path: &str,
    source_map: Option<&SourceMap>,
    base_path: &str,
) -> Result<()> {
    let Some(Value::List(parameters)) = parameters else {
        return Ok(());
    };

    for (idx, param) in parameters.iter_mut().enumerate() {
        let Value::Map(param) = param else {
            continue;
        };
        let Some(param_type) = param.get_some("type").cloned() else {
            continue;
        };
        for key in ["default", "value"] {
            if let Some(value) = param.get(key) {
                let coerced = coerce_param_value(
                    value,
                    &param_type,
                    file_path,
                    source_map,
                    &format!("{base_path}/{idx}/{key}"),
                )?;
                param.insert(key, coerced);
            }
        }
    }
    Ok(())
}

/// `Path(text).stem`: the last component without its last suffix.
fn path_stem(path: &str) -> &str {
    let name = ospath::basename(path);
    match name.rfind('.') {
        Some(index) if index > 0 && index < name.len() - 1 => &name[..index],
        _ => name,
    }
}

/// The value of a key of a mapping, a null when the mapping has none: `config.get(key)`.
fn section(config: &Map, key: &str) -> Value {
    config.get(key).cloned().unwrap_or(Value::Null)
}

/// The records of the entries of a list: `[from_dict(entry) for entry in entries]`.
fn records<T>(entries: &Value, from_dict: fn(&Value) -> Result<T>) -> Result<Vec<T>> {
    match entries {
        Value::List(entries) => entries.iter().map(from_dict).collect(),
        other => fields::iterate(other)?.iter().map(from_dict).collect(),
    }
}

/// The records of the entries of a list that is true, none for any other value.
fn records_if_true<T>(entries: &Value, from_dict: fn(&Value) -> Result<T>) -> Result<Vec<T>> {
    if entries.truthy() {
        records(entries, from_dict)
    } else {
        Ok(Vec::new())
    }
}

/// The records of the entries of a section a design declares; None for a design without the section.
fn records_if_declared<T>(entries: &Value, from_dict: fn(&Value) -> Result<T>) -> Result<Option<Vec<T>>> {
    if entries.is_null() {
        Ok(None)
    } else {
        records(entries, from_dict).map(Some)
    }
}

/// Give every port of a section the role of the section, unless it states one.
fn set_port_role(ports: &mut Value, role: &str) -> Result<()> {
    let no_setdefault = |port: &Value| -> Box<Error> { PyError::attribute(port, "setdefault").into() };
    match ports {
        Value::List(ports) => {
            for port in ports {
                match port {
                    Value::Map(port) => {
                        port.entry_or_insert("port_role", role);
                    }
                    other => return Err(no_setdefault(other)),
                }
            }
            Ok(())
        }
        // The keys of a mapping and the characters of a text are no ports.
        Value::Map(ports) => ports.keys().next().map_or(Ok(()), |key| Err(no_setdefault(key))),
        Value::Str(text) if text.is_empty() => Ok(()),
        Value::Str(_) => Err(no_setdefault(ports)),
        other => Err(Error::unexpected_class(
            "TypeError",
            format!("'{}' object is not iterable", other.py_type_name()),
        )),
    }
}

/// `first + second` of two port sections.
fn concatenate(first: Value, second: Value) -> Result<Value> {
    match (first, second) {
        (Value::List(mut first), Value::List(second)) => {
            first.extend(second);
            Ok(Value::List(first))
        }
        (Value::List(_), second) => Err(Error::unexpected_class(
            "TypeError",
            format!("can only concatenate list (not \"{}\") to list", second.py_type_name()),
        )),
        (Value::Str(first), Value::Str(second)) => Ok(Value::Str(first + &second)),
        (Value::Str(_), second) => Err(Error::unexpected_class(
            "TypeError",
            format!("can only concatenate str (not \"{}\") to str", second.py_type_name()),
        )),
        (first, second) => Err(Error::unexpected_class(
            "TypeError",
            format!(
                "unsupported operand type(s) for +: '{}' and '{}'",
                first.py_type_name(),
                second.py_type_name()
            ),
        )),
    }
}

/// Parser for entity configuration files.
#[derive(Clone, Debug)]
pub struct ConfigParser {
    /// Whether a configuration named otherwise than its file is an error; a warning when unset.
    pub strict_mode: bool,
}

impl Default for ConfigParser {
    fn default() -> Self {
        ConfigParser { strict_mode: true }
    }
}

impl ConfigParser {
    pub fn new(strict_mode: bool) -> ConfigParser {
        ConfigParser { strict_mode }
    }

    /// Report a configuration named otherwise than its file.
    fn check_file_name(
        &self,
        entity_name: &str,
        file_entity_name: &str,
        file_path: &str,
        source_map: &SourceMap,
    ) -> Result<()> {
        if entity_name == file_entity_name {
            return Ok(());
        }
        let name_src = build_source_location(file_path, Some(source_map), "/name");
        let msg = format!(
            "Config name '{entity_name}' does not match file name '{file_entity_name}'.{}",
            format_source(Some(&name_src))
        );
        if self.strict_mode {
            return Err(Error::validation(msg));
        }
        LOGGER.warning(msg);
        Ok(())
    }

    /// Parse an entity configuration file.
    pub fn parse_entity_file(&self, config_yaml_path: &str) -> Result<Config> {
        let file_path = ospath::pathlib_str(config_yaml_path);
        // get entity type from file name
        // file/path/to/<entity_name>.<entity_type>.yaml
        let (file_entity_name, file_entity_type) = entity_name_decode(path_stem(&file_path))?;

        // Load configuration (+ source map for better diagnostics)
        let (config, source_map) = self.load_config_with_source(&file_path)?;

        // Parse entity name and type
        let full_name = fields::get_or_null(&config, "name")?.clone();
        let (entity_name, entity_type) = entity_name_decode_value(&full_name)?;

        self.check_file_name(&entity_name, &file_entity_name, &file_path, &source_map)?;

        // Validate configuration
        validate_entity(&config, &entity_type, &file_entity_type, &file_path)?;

        // Create appropriate data structure
        self.create_entity_data(
            &entity_name,
            &full_name.py_str(),
            &entity_type,
            config,
            &file_path,
            source_map,
        )
    }

    /// Parse an entity configuration from string content.
    pub fn parse_entity_from_content(&self, content: &str, config_yaml_path: &str) -> Result<Config> {
        let file_path = ospath::pathlib_str(config_yaml_path);
        // get entity type from file name
        // file/path/to/<entity_name>.<entity_type>.yaml
        let (file_entity_name, file_entity_type) = entity_name_decode(path_stem(&file_path))?;

        // Load configuration from string (+ source map for better diagnostics)
        let (config, source_map) = yaml_parser()
            .load_config_from_string_with_source(content)
            .context(|| format!("parsing content for {file_path}"), None)?;

        // Parse entity name and type
        let full_name = fields::get_or_null(&config, "name")?.clone();
        let (entity_name, entity_type) = if full_name.truthy() {
            entity_name_decode_value(&full_name)?
        } else {
            // If name is missing, we can't fully validate entity matching, but proceed with file info
            // This allows for partial validation of incomplete files
            (file_entity_name.clone(), file_entity_type.clone())
        };

        if full_name.truthy() {
            self.check_file_name(&entity_name, &file_entity_name, &file_path, &source_map)?;

            // Validate configuration
            validate_entity(&config, &entity_type, &file_entity_type, &file_path)?;
        }

        // Create appropriate data structure
        let full_name = if full_name.truthy() {
            full_name.py_str()
        } else {
            format!("{entity_name}.{entity_type}")
        };
        self.create_entity_data(&entity_name, &full_name, &entity_type, config, &file_path, source_map)
    }

    /// Load YAML configuration file and return (config, source_map).
    fn load_config_with_source(&self, file_path: &str) -> Result<(Value, SourceMap)> {
        yaml_parser()
            .load_config_with_source(file_path)
            .context(|| format!("parsing YAML file {file_path}"), None)
    }

    /// Create appropriate data structure based on entity type.
    fn create_entity_data(
        &self,
        entity_name: &str,
        full_name: &str,
        entity_type: &str,
        mut config: Value,
        file_path: &str,
        source_map: SourceMap,
    ) -> Result<Config> {
        ConfigParser::replace_input_output(&mut config)?;
        let Value::Map(config_map) = &mut config else {
            return Err(PyError::attribute(&config, "pop").into());
        };
        for key in ["override", "remove"] {
            if let Some(part) = config_map.get_mut(key) {
                ConfigParser::replace_input_output(part)?;
            }
        }

        let base_name = section(config_map, "base");
        let variant = base_name.truthy();
        let sub_type = if variant {
            ConfigSubType::VARIANT
        } else {
            ConfigSubType::BASE
        };
        let common = |config: Value, sub_type: Option<&str>| -> ConfigCommon {
            let mut common = ConfigCommon::new(entity_name, full_name, entity_type, config, file_path);
            common.source_map = Some(source_map.clone());
            common.sub_type = sub_type.map(str::to_string);
            common
        };

        if entity_type == ConfigType::NODE {
            const RECORD: &str = "NodeConfig";
            // requires at least one of param_files or param_values to be present. empty list is valid.
            if !variant && config_map.get_some("param_files").is_none() && config_map.get_some("param_values").is_none()
            {
                return Err(Error::validation(format!(
                    "Either param_files or param_values must be present at {file_path}"
                )));
            }

            // Initialize parameter values from defaults
            if let Some(param_values) = config_map.get_mut("param_values").filter(|values| values.truthy()) {
                initialize_parameter_values(param_values)?;
            }

            normalize_param_list(
                config_map.get_mut("param_values"),
                file_path,
                Some(&source_map),
                "/param_values",
            )?;

            // Extract top-level package info (name and provider)
            let pkg_info = config_map.get("package").filter(|info| info.is_map());
            let pkg_name = pkg_info.and_then(|info| info.get("name")).unwrap_or(NULL);
            let pkg_provider = pkg_info.and_then(|info| info.get("provider")).unwrap_or(NULL);

            let node = NodeConfig {
                base: fields::optional_string(RECORD, "base", &base_name)?,
                package_name: fields::optional_string(RECORD, "package_name", pkg_name)?,
                package_provider: fields::optional_string(RECORD, "package_provider", pkg_provider)?,
                package_resolution: None,
                launch: section(config_map, "launch"),
                inputs: records_if_true(config_map.get("inputs").unwrap_or(NULL), PortDefinition::from_dict)?,
                outputs: records_if_true(config_map.get("outputs").unwrap_or(NULL), PortDefinition::from_dict)?,
                param_files: match config_map.get("param_files").filter(|files| files.truthy()) {
                    Some(files) => Some(records(files, ParameterFileDefinition::from_dict)?),
                    None => None,
                },
                param_values: match config_map.get("param_values").filter(|values| values.truthy()) {
                    Some(values) => Some(records(values, ParameterValueDefinition::from_dict)?),
                    None => None,
                },
                processes: section(config_map, "processes"),
                debug: matches!(config_map.get("debug"), Some(Value::Bool(true))),
                common: ConfigCommon::default(),
            };
            Ok(Config::Node(NodeConfig {
                common: common(config, Some(sub_type)),
                ..node
            }))
        } else if entity_type == ConfigType::MODULE {
            let module = ModuleConfig {
                base: fields::optional_string("ModuleConfig", "base", &base_name)?,
                instances: section(config_map, "instances"),
                inputs: records_if_true(config_map.get("inputs").unwrap_or(NULL), PortDefinition::from_dict)?,
                outputs: records_if_true(config_map.get("outputs").unwrap_or(NULL), PortDefinition::from_dict)?,
                connections: section(config_map, "connections"),
                common: ConfigCommon::default(),
            };
            Ok(Config::Module(ModuleConfig {
                common: common(config, Some(sub_type)),
                ..module
            }))
        } else if entity_type == ConfigType::PARAMETER_SET {
            if let Some(Value::List(parameters)) = config_map.get_mut("parameters") {
                for (idx, node_entry) in parameters.iter_mut().enumerate() {
                    let Value::Map(node_entry) = node_entry else {
                        continue;
                    };
                    normalize_param_list(
                        node_entry.get_mut("param_values"),
                        file_path,
                        Some(&source_map),
                        &format!("/parameters/{idx}/param_values"),
                    )?;
                }
            }
            let parameters = section(config_map, "parameters");
            let parameter_set = ParameterSetConfig {
                parameters: if parameters.truthy() {
                    parameters
                } else {
                    Value::List(Vec::new())
                },
                local_variables: section(config_map, "local_variables"),
                observations: section(config_map, "observations"),
                common: ConfigCommon::default(),
            };
            Ok(Config::ParameterSet(ParameterSetConfig {
                common: common(config, None),
                ..parameter_set
            }))
        } else if entity_type == ConfigType::SYSTEM {
            // Parse mode-specific configurations: mode names are top-level keys in the YAML
            let mut mode_configs = Map::new();
            let modes = section(config_map, "modes");
            if modes.truthy() {
                let mode_names: Vec<Value> = fields::iterate(&modes)?
                    .iter()
                    .filter_map(|mode| mode.as_map().and_then(|mode| mode.get("name")).cloned())
                    .collect();
                for mode_name in mode_names {
                    if let Some(mode_config) = config_map.get_key(hashable(&mode_name)?) {
                        mode_configs.insert(mode_name.clone(), mode_config.clone());
                        LOGGER.debug(format!(
                            "Found mode-specific configuration for mode '{}'",
                            mode_name.py_str()
                        ));
                    }
                }
            }

            let raw_remaps = config_map.get("remaps").unwrap_or(NULL);
            let raw_compute_units = config_map.get("compute_units").unwrap_or(NULL);
            let raw_domains = config_map.get("communication_domains").unwrap_or(NULL);
            let raw_bridges = config_map.get("domain_bridges").unwrap_or(NULL);
            let communication_domains = records_if_declared(raw_domains, CommunicationDomain::from_dict)?;
            let compute_units = records_if_declared(raw_compute_units, ComputeUnit::from_dict)?;
            let domain_bridges = records_if_declared(raw_bridges, DomainBridge::from_dict)?;
            let components = records_if_declared(config_map.get("components").unwrap_or(NULL), Component::from_dict)?;
            let system = SystemConfig {
                base: fields::optional_string("SystemConfig", "base", &base_name)?,
                arguments: section(config_map, "arguments"),
                modes,
                mode_configs: if mode_configs.is_empty() {
                    Value::Null
                } else {
                    Value::Map(mode_configs)
                },
                parameter_sets: section(config_map, "parameter_sets"),
                communication_domains,
                compute_units,
                domain_bridges,
                peripherals: section(config_map, "peripherals"),
                components,
                connections: section(config_map, "connections"),
                variables: section(config_map, "variables"),
                variable_files: section(config_map, "variable_files"),
                node_groups: section(config_map, "node_groups"),
                remaps: Some(records_if_true(raw_remaps, RemapEntry::from_dict)?),
                inputs: None,
                outputs: None,
                global_parameters: section(config_map, "global_parameters"),
                debug_level: debug_level_value(config_map.get("debug_level").unwrap_or(NULL)),
                debug_reads: Value::Null,
                common: ConfigCommon::default(),
            };
            Ok(Config::System(SystemConfig {
                common: common(config, Some(sub_type)),
                ..system
            }))
        } else if entity_type == ConfigType::EE_ARCHITECTURE {
            let architecture = EeArchitectureConfig {
                base: fields::optional_string("EeArchitectureConfig", "base", &base_name)?,
                networks: section(config_map, "networks"),
                devices: section(config_map, "devices"),
                connections: section(config_map, "connections"),
                time_sync: section(config_map, "time_sync"),
                bindings: section(config_map, "bindings"),
                main_environment: section(config_map, "main_environment"),
                common: ConfigCommon::default(),
            };
            Ok(Config::EeArchitecture(EeArchitectureConfig {
                common: common(config, Some(sub_type)),
                ..architecture
            }))
        } else if entity_type == ConfigType::DEVICE {
            let device = DeviceConfig {
                role: config_map.get("role").cloned().unwrap_or_else(|| Value::from("other")),
                hardware: section(config_map, "hardware"),
                interfaces: section(config_map, "interfaces"),
                environments: section(config_map, "environments"),
                parts: section(config_map, "parts"),
                connections: section(config_map, "connections"),
                common: ConfigCommon::default(),
            };
            Ok(Config::Device(DeviceConfig {
                common: common(config, None),
                ..device
            }))
        } else {
            Err(Error::validation(format!("Unknown entity type: {entity_type}")))
        }
    }

    /// Replace the four port sections of a configuration by `inputs` (subscribers and clients) and `outputs`
    /// (publishers and servers), each port with the role of its section.
    fn replace_input_output(config: &mut Value) -> Result<()> {
        let config = match config {
            Value::Map(config) => config,
            Value::List(_) => {
                return Err(Error::unexpected_class(
                    "TypeError",
                    "pop expected at most 1 argument, got 2",
                ))
            }
            other => return Err(PyError::attribute(other, "pop").into()),
        };
        let mut pop = |key: &str| config.remove(key).unwrap_or_else(|| Value::List(Vec::new()));
        let mut subs = pop("subscribers");
        let mut pubs = pop("publishers");
        let mut srvs = pop("servers");
        let mut clis = pop("clients");
        set_port_role(&mut subs, "subscriber")?;
        set_port_role(&mut clis, "client")?;
        set_port_role(&mut pubs, "publisher")?;
        set_port_role(&mut srvs, "server")?;
        config.insert("inputs", concatenate(subs, clis)?);
        config.insert("outputs", concatenate(pubs, srvs)?);
        Ok(())
    }
}

/// A value as the key of a mapping; the failure of the lookup for a list or a mapping.
pub(crate) fn hashable(key: &Value) -> Result<&Value> {
    match key {
        Value::List(_) | Value::Map(_) => Err(Error::unexpected_class(
            "TypeError",
            format!("unhashable type: '{}'", key.py_type_name()),
        )),
        key => Ok(key),
    }
}

/// Give every parameter value that has a default and no value its default as its value.
fn initialize_parameter_values(param_values: &mut Value) -> Result<()> {
    let initialize = |param: &mut Value| -> Result<()> {
        if fields::contains(param, "default")? && !fields::contains(param, "value")? {
            let default = fields::item(param, "default")?.clone();
            if let Value::Map(param) = param {
                param.insert("value", default);
            }
        }
        Ok(())
    };
    match param_values {
        Value::List(param_values) => param_values.iter_mut().try_for_each(initialize),
        other => fields::iterate(other)?.iter_mut().try_for_each(initialize),
    }
}
