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

//! Subsystem: one instance launched behind a fixed launch-file interface.
//!
//! A `*.subsystem.yaml` file is a local build input, like a deployments table: plain YAML without a format
//! declaration or schema. It describes the instance (a module or a node), the launch arguments of the generated
//! launch file, its external interface (instance ports bound to topic or service names), the launch files
//! included ahead of the instance (system launches) and node groups. An interface port carries the name of the
//! instance port it binds. Global parameters reach every node of the instance at the lowest priority. The
//! subsystem builds as a system whose boundary ports are the interface ports.

use std::path::PathBuf;
use std::sync::OnceLock;

use awsd_base::common::naming::GLOBAL_PARAMETER_LOADER_PACKAGE;
use awsd_base::paths::canonical_path;
use awsd_base::{format_source, ospath, pyfmt, Error, Logger, Map, Result, SourceLocation, SourceMap, Value};
use regex::Regex;

use crate::model::config::{debug_level_value, DEBUG_LEVELS};
use crate::parser::data_validator::{entity_name_decode, split_package_qualifier};
use crate::parser::deployment_parser::unknown_keys;
use crate::parser::yaml_parser::yaml_parser;

static LOGGER: Logger = Logger::new("autoware_system_designer.subsystem.reader");

pub const SUBSYSTEM_SUFFIX: &str = ".subsystem.yaml";

/// Kind of a built target, as the artifacts manifest records it.
pub const KIND_SYSTEM: &str = "system";
pub const KIND_SUBSYSTEM: &str = "subsystem";

/// The subsystem name becomes the launch file stem, the export directory and the compute unit name.
pub const SUBSYSTEM_NAME_PATTERN: &str = r"^[a-z][a-z0-9_]*$";
const ARGUMENT_NAME: &str = r"^[A-Za-z_][A-Za-z0-9_/]*$";
/// Instance and port names are joined into dot-separated connection endpoints.
const INSTANCE_NAME: &str = r"^[A-Za-z_][A-Za-z0-9_]*$";
const PORT_NAME: &str = ARGUMENT_NAME;

/// A name pattern as a matcher; the names matched carry no line end, so its `$` is the end of the name.
fn matcher(cell: &'static OnceLock<Regex>, pattern: &'static str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("pattern"))
}

fn subsystem_name_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    matcher(&PATTERN, SUBSYSTEM_NAME_PATTERN)
}

fn argument_name() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    matcher(&PATTERN, ARGUMENT_NAME)
}

fn instance_name() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    matcher(&PATTERN, INSTANCE_NAME)
}

const KNOWN_KEYS: [&str; 12] = [
    "name",
    "instance",
    "arguments",
    "variables",
    "global_parameters",
    "debug_level",
    "subscribers",
    "publishers",
    "servers",
    "clients",
    "system_launches",
    "node_groups",
];
const INSTANCE_KEYS: [&str; 6] = ["name", "entity", "path", "parameter_sets", "parameter_set", "debug"];
/// Interface sections by direction, each with the port role of its entries.
pub const INPUT_SECTIONS: [(&str, &str); 2] = [("subscribers", "subscriber"), ("clients", "client")];
pub const OUTPUT_SECTIONS: [(&str, &str); 2] = [("publishers", "publisher"), ("servers", "server")];
/// Lowest debug level at which a launched node outside the subsystem reads a debug output it publishes:
/// "local" for a reader in the communication domain of the publisher, "full" for readers in other domains.
pub const DEBUG_READ_LEVELS: [&str; 2] = ["local", "full"];
const SYSTEM_LAUNCH_KEYS: [&str; 4] = ["package", "file", "scoped", "arguments"];
const GLOBAL_PARAMETER_KEYS: [&str; 2] = ["param_files", "param_values"];

pub fn is_subsystem_file(path: &str) -> bool {
    path.ends_with(SUBSYSTEM_SUFFIX)
}

/// Instance port bound to a topic or service name.
#[derive(Clone, Debug, PartialEq)]
pub struct SubsystemPort {
    pub name: String,
    pub topic: String,
    pub role: String,
    /// Publisher of a debug output: "local" or "full" as `DEBUG_READ_LEVELS` describes, None when unread.
    pub debug_read: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SubsystemArgument {
    pub name: String,
    pub default: Option<String>,
    pub description: String,
}

/// Launch file included ahead of the instance, e.g. the global parameter loader.
#[derive(Clone, Debug, PartialEq)]
pub struct SubsystemSystemLaunch {
    pub package: String,
    pub file: String,
    pub scoped: bool,
    /// Name and value of each argument.
    pub arguments: Vec<(String, String)>,
}

/// Parsed subsystem file.
#[derive(Clone, Debug, PartialEq)]
pub struct SubsystemConfig {
    pub name: String,
    pub file_path: PathBuf,
    /// The instance as the file declares it: a mapping of `name`, `entity`, `path`, `parameter_sets` and `debug`.
    pub instance: Value,
    pub arguments: Vec<SubsystemArgument>,
    /// The variables as the file declares them, each a mapping.
    pub variables: Vec<Value>,
    /// Parameters every node receives at the lowest priority: `{"param_files": [...], "param_values": [...]}`;
    /// a null without any.
    pub global_parameters: Value,
    /// One of `DEBUG_LEVELS`; None runs at the default level.
    pub debug_level: Option<String>,
    /// Interface ports by direction: subscribers and clients, publishers and servers.
    pub inputs: Vec<SubsystemPort>,
    pub outputs: Vec<SubsystemPort>,
    pub system_launches: Vec<SubsystemSystemLaunch>,
    /// The node groups as the file declares them, each a mapping.
    pub node_groups: Vec<Value>,
    pub source_map: Option<SourceMap>,
    /// The file as it was read.
    pub raw: Value,
}

/// Field access over the subsystem YAML; every error names the file and the field.
struct Reader<'a> {
    file_path: &'a str,
    source_map: &'a SourceMap,
}

impl Reader<'_> {
    fn source(&self, yaml_path: &str) -> SourceLocation {
        SourceLocation::of(
            Some(self.source_map),
            Some(std::path::Path::new(self.file_path)),
            Some(yaml_path),
        )
    }

    fn file_name(&self) -> &str {
        ospath::basename(self.file_path)
    }

    fn error(&self, yaml_path: &str, message: impl AsRef<str>) -> Box<Error> {
        let source = self.source(yaml_path);
        Error::validation(format!(
            "Subsystem {}: {}{}",
            self.file_name(),
            message.as_ref(),
            format_source(Some(&source))
        ))
        .with_source(source)
    }

    /// The text of a key, without the white space around it; None for an absent key that is not required.
    fn string(&self, data: &Map, key: &str, yaml_path: &str, required: bool) -> Result<Option<String>> {
        let value = data.get_some(key);
        if value.is_none() && !required {
            return Ok(None);
        }
        match value {
            Some(Value::Str(text)) if !pyfmt::strip(text).is_empty() => Ok(Some(pyfmt::strip(text).to_string())),
            _ => Err(self.error(
                &format!("{yaml_path}/{key}"),
                format!("'{key}' must be a non-empty string"),
            )),
        }
    }

    /// The text of a key the file has to give.
    fn required(&self, data: &Map, key: &str, yaml_path: &str) -> Result<String> {
        Ok(self.string(data, key, yaml_path, true)?.unwrap_or_default())
    }

    /// The mappings a key lists; none for an absent key.
    fn items<'d>(&self, data: &'d Map, key: &str) -> Result<Vec<&'d Map>> {
        let items = match data.get_some(key) {
            None => return Ok(Vec::new()),
            Some(Value::List(items)) => items,
            Some(_) => return Err(self.error(&format!("/{key}"), format!("'{key}' must be a list"))),
        };
        items
            .iter()
            .enumerate()
            .map(|(idx, item)| {
                item.as_map()
                    .ok_or_else(|| self.error(&format!("/{key}/{idx}"), format!("'{key}[{idx}]' must be a mapping")))
            })
            .collect()
    }
}

/// The text a launch argument takes for a value: `true` and `false` for a bool, the text of any other value.
fn argument_text(value: &Value) -> String {
    match value {
        Value::Bool(true) => "true".to_string(),
        Value::Bool(false) => "false".to_string(),
        other => other.py_str(),
    }
}

fn parse_instance(reader: &Reader, data: &Map) -> Result<Value> {
    let yaml_path = "/instance";
    let Some(Value::Map(item)) = data.get("instance") else {
        return Err(reader.error(
            yaml_path,
            "'instance' must be a mapping of 'name', 'entity', 'path' and 'parameter_sets'",
        ));
    };
    let unknown = unknown_keys(item, &INSTANCE_KEYS)?;
    if let Some(first) = unknown.first() {
        return Err(reader.error(
            &format!("{yaml_path}/{}", first.py_str()),
            format!("unknown instance key(s) {}", Value::List(unknown.clone()).py_repr()),
        ));
    }
    let name = reader.required(item, "name", yaml_path)?;
    if !instance_name().is_match(&name) {
        return Err(reader.error(
            &format!("{yaml_path}/name"),
            format!("instance name '{name}' must match {INSTANCE_NAME}"),
        ));
    }
    let entity = reader.required(item, "entity", yaml_path)?;
    let entity_type = match entity_name_decode(split_package_qualifier(&entity).1) {
        Ok((_, entity_type)) => entity_type,
        Err(error) if error.is_validation() => {
            return Err(reader.error(&format!("{yaml_path}/entity"), &error.message));
        }
        Err(error) => return Err(error),
    };
    if !["module", "node"].contains(&entity_type.as_str()) {
        return Err(reader.error(
            &format!("{yaml_path}/entity"),
            format!("entity '{entity}' must be a module or a node"),
        ));
    }
    if let Some(path) = reader.string(item, "path", yaml_path, false)? {
        if !path.starts_with('/') {
            return Err(reader.error(&format!("{yaml_path}/path"), format!("path '{path}' must be absolute")));
        }
    }
    let mut item = item.clone();
    if item.contains_key("parameter_sets") && item.contains_key("parameter_set") {
        let source = reader.source(&format!("{yaml_path}/parameter_set"));
        LOGGER.warning(format!(
            "Subsystem {}: 'instance' gives both 'parameter_sets' and 'parameter_set'; 'parameter_set' is \
             ignored{}",
            reader.file_name(),
            format_source(Some(&source))
        ));
        item.remove("parameter_set");
    }
    let sets_key = if item.contains_key("parameter_set") {
        "parameter_set"
    } else {
        "parameter_sets"
    };
    let listed = match item.get(sets_key) {
        None => true,
        Some(Value::List(sets)) => sets.iter().all(|set| set.as_str().is_some_and(|set| !set.is_empty())),
        Some(_) => false,
    };
    if !listed {
        return Err(reader.error(
            &format!("{yaml_path}/{sets_key}"),
            format!("'{sets_key}' must be a list of parameter set names"),
        ));
    }
    if !matches!(item.get("debug"), None | Some(Value::Bool(_))) {
        return Err(reader.error(&format!("{yaml_path}/debug"), "'debug' must be a boolean"));
    }
    Ok(Value::Map(item))
}

fn parse_arguments(reader: &Reader, data: &Map) -> Result<Vec<SubsystemArgument>> {
    let mut arguments: Vec<SubsystemArgument> = Vec::new();
    for (idx, item) in reader.items(data, "arguments")?.into_iter().enumerate() {
        let yaml_path = format!("/arguments/{idx}");
        let name = reader.required(item, "name", &yaml_path)?;
        if !argument_name().is_match(&name) {
            return Err(reader.error(
                &format!("{yaml_path}/name"),
                format!("argument name '{name}' is not a valid launch argument name"),
            ));
        }
        if arguments.iter().any(|argument| argument.name == name) {
            return Err(reader.error(
                &format!("{yaml_path}/name"),
                format!("argument '{name}' is declared twice"),
            ));
        }
        let default = item.get_some("default").map(argument_text);
        let description = match item.get("description") {
            None => String::new(),
            Some(Value::Str(description)) => description.clone(),
            Some(_) => {
                return Err(reader.error(&format!("{yaml_path}/description"), "'description' must be a string"));
            }
        };
        arguments.push(SubsystemArgument {
            name,
            default,
            description,
        });
    }
    Ok(arguments)
}

fn parse_variables(reader: &Reader, data: &Map, argument_names: &[&str]) -> Result<Vec<Value>> {
    let variables = reader.items(data, "variables")?;
    let mut seen: Vec<String> = Vec::new();
    for (idx, item) in variables.iter().enumerate() {
        let yaml_path = format!("/variables/{idx}");
        let name = reader.required(item, "name", &yaml_path)?;
        if seen.contains(&name) {
            return Err(reader.error(
                &format!("{yaml_path}/name"),
                format!("variable '{name}' is declared twice"),
            ));
        }
        if argument_names.contains(&name.as_str()) {
            return Err(reader.error(
                &format!("{yaml_path}/name"),
                format!("'{name}' is declared as both an argument and a variable"),
            ));
        }
        if item.get_some("value").is_none() {
            return Err(reader.error(
                &format!("{yaml_path}/value"),
                format!("variable '{name}' requires 'value'"),
            ));
        }
        seen.push(name);
    }
    Ok(variables.into_iter().map(|item| Value::Map(item.clone())).collect())
}

/// Global parameters in the shape a system declares them; values are checked when they are applied.
fn parse_global_parameters(reader: &Reader, data: &Map) -> Result<Value> {
    let Some(declared) = data.get_some("global_parameters") else {
        return Ok(Value::Null);
    };
    let yaml_path = "/global_parameters";
    let Value::Map(mapping) = declared else {
        return Err(reader.error(
            yaml_path,
            "'global_parameters' must be a mapping of 'param_files' and 'param_values'",
        ));
    };
    let unknown = unknown_keys(mapping, &GLOBAL_PARAMETER_KEYS)?;
    if let Some(first) = unknown.first() {
        return Err(reader.error(
            &format!("{yaml_path}/{}", first.py_str()),
            format!(
                "unknown global parameter key(s) {}",
                Value::List(unknown.clone()).py_repr()
            ),
        ));
    }
    // A section that is not true stands for an empty list.
    let section = |key: &str| mapping.get(key).filter(|section| section.truthy());
    let files = match section("param_files") {
        None => 0,
        Some(Value::List(files))
            if files
                .iter()
                .all(|path| path.as_str().is_some_and(|path| !path.is_empty())) =>
        {
            files.len()
        }
        Some(_) => {
            return Err(reader.error(
                &format!("{yaml_path}/param_files"),
                "'param_files' must be a list of parameter file paths",
            ));
        }
    };
    let values = match section("param_values") {
        None => 0,
        Some(Value::List(values)) if values.iter().all(Value::is_map) => values.len(),
        Some(_) => {
            return Err(reader.error(
                &format!("{yaml_path}/param_values"),
                "'param_values' must be a list of mappings",
            ));
        }
    };
    Ok(if files > 0 || values > 0 {
        declared.clone()
    } else {
        Value::Null
    })
}

/// Interface ports of one direction; a name is used once per direction, as on the instance.
fn parse_ports(reader: &Reader, data: &Map, sections: &[(&str, &str)]) -> Result<Vec<SubsystemPort>> {
    let mut ports: Vec<SubsystemPort> = Vec::new();
    let mut seen: Vec<(String, &str)> = Vec::new();
    for (key, role) in sections {
        for (idx, item) in reader.items(data, key)?.into_iter().enumerate() {
            let yaml_path = format!("/{key}/{idx}");
            let name = reader.required(item, "name", &yaml_path)?;
            let topic = reader.required(item, "topic", &yaml_path)?;
            if !argument_name().is_match(&name) {
                return Err(reader.error(
                    &format!("{yaml_path}/name"),
                    format!("port name '{name}' must match {PORT_NAME}"),
                ));
            }
            if let Some((_, section)) = seen.iter().find(|(seen_name, _)| *seen_name == name) {
                return Err(reader.error(
                    &format!("{yaml_path}/name"),
                    format!("{role} port '{name}' is already declared in {section}"),
                ));
            }
            let absolute = topic
                .strip_prefix('/')
                .is_some_and(|rest| rest.split('/').all(|part| !part.is_empty()));
            if !absolute {
                return Err(reader.error(
                    &format!("{yaml_path}/topic"),
                    format!("topic '{topic}' must be an absolute ROS name, e.g. '/foo/bar'"),
                ));
            }
            let debug_read = match item.get_some("debug_read") {
                None => None,
                Some(Value::Str(level)) if *role == "publisher" && DEBUG_READ_LEVELS.contains(&level.as_str()) => {
                    Some(level.clone())
                }
                Some(_) => {
                    return Err(reader.error(
                        &format!("{yaml_path}/debug_read"),
                        format!(
                            "'debug_read' is one of {}, on a publisher only",
                            pyfmt::str_list_repr(&DEBUG_READ_LEVELS)
                        ),
                    ));
                }
            };
            seen.push((name.clone(), key));
            ports.push(SubsystemPort {
                name,
                topic,
                role: role.to_string(),
                debug_read,
            });
        }
    }
    Ok(ports)
}

fn parse_system_launches(reader: &Reader, data: &Map) -> Result<Vec<SubsystemSystemLaunch>> {
    let mut launches: Vec<SubsystemSystemLaunch> = Vec::new();
    for (idx, item) in reader.items(data, "system_launches")?.into_iter().enumerate() {
        let yaml_path = format!("/system_launches/{idx}");
        let unknown = unknown_keys(item, &SYSTEM_LAUNCH_KEYS)?;
        if let Some(first) = unknown.first() {
            return Err(reader.error(
                &format!("{yaml_path}/{}", first.py_str()),
                format!(
                    "unknown system launch key(s) {}",
                    Value::List(unknown.clone()).py_repr()
                ),
            ));
        }
        let scoped = match item.get("scoped") {
            None => true,
            Some(Value::Bool(scoped)) => *scoped,
            Some(_) => return Err(reader.error(&format!("{yaml_path}/scoped"), "'scoped' must be a boolean")),
        };
        let mut arguments: Vec<(String, String)> = Vec::new();
        let no_arguments = Vec::new();
        let raw_arguments = match item.get("arguments") {
            None => &no_arguments,
            Some(Value::List(raw_arguments)) => raw_arguments,
            Some(_) => {
                return Err(reader.error(&format!("{yaml_path}/arguments"), "'arguments' must be a list"));
            }
        };
        for (arg_idx, argument) in raw_arguments.iter().enumerate() {
            let arg_path = format!("{yaml_path}/arguments/{arg_idx}");
            let Value::Map(argument) = argument else {
                return Err(reader.error(&arg_path, "a system launch argument is a mapping of 'name' and 'value'"));
            };
            let name = reader.required(argument, "name", &arg_path)?;
            let Some(value) = argument.get_some("value") else {
                return Err(reader.error(
                    &format!("{arg_path}/value"),
                    format!("system launch argument '{name}' requires 'value'"),
                ));
            };
            arguments.push((name, argument_text(value)));
        }
        launches.push(SubsystemSystemLaunch {
            package: reader.required(item, "package", &yaml_path)?,
            file: reader.required(item, "file", &yaml_path)?,
            scoped,
            arguments,
        });
    }
    Ok(launches)
}

/// Parse and validate a subsystem file; interface ports are checked against the entity when the system is
/// linked.
pub fn parse_subsystem(subsystem_path: &str) -> Result<SubsystemConfig> {
    let file_path = ospath::pathlib_str(&canonical_path(subsystem_path));
    if !ospath::is_file(&file_path) {
        return Err(Error::validation(format!("Subsystem file not found: {subsystem_path}")));
    }
    let (raw, source_map) = yaml_parser().load_config_with_source(&file_path)?;
    let reader = Reader {
        file_path: &file_path,
        source_map: &source_map,
    };
    let Value::Map(data) = &raw else {
        return Err(reader.error("", "top level must be a mapping"));
    };

    let unknown = unknown_keys(data, &KNOWN_KEYS)?;
    if let Some(first) = unknown.first() {
        return Err(reader.error(
            &format!("/{}", first.py_str()),
            format!(
                "unknown key(s) {}; supported: {}",
                Value::List(unknown.clone()).py_repr(),
                pyfmt::str_list_repr(&KNOWN_KEYS)
            ),
        ));
    }

    let name = reader.required(data, "name", "")?;
    if !subsystem_name_pattern().is_match(&name) {
        return Err(reader.error("/name", format!("name '{name}' must match {SUBSYSTEM_NAME_PATTERN}")));
    }
    let file_name: Vec<char> = reader.file_name().chars().collect();
    let expected_stem: String = file_name[..file_name.len().saturating_sub(SUBSYSTEM_SUFFIX.len())]
        .iter()
        .collect();
    if name != expected_stem {
        return Err(reader.error(
            "/name",
            format!("name '{name}' differs from the file name '{expected_stem}{SUBSYSTEM_SUFFIX}'"),
        ));
    }

    let arguments = parse_arguments(&reader, data)?;
    let global_parameters = parse_global_parameters(&reader, data)?;
    let debug_level = match debug_level_value(data.get("debug_level").unwrap_or(&Value::Null)) {
        Value::Null => None,
        Value::Str(level) if DEBUG_LEVELS.contains(&level.as_str()) => Some(level),
        other => {
            return Err(reader.error(
                "/debug_level",
                format!(
                    "debug_level '{}' must be one of {}",
                    other.py_str(),
                    pyfmt::str_list_repr(&DEBUG_LEVELS)
                ),
            ));
        }
    };
    let system_launches = parse_system_launches(&reader, data)?;
    let loader = system_launches
        .iter()
        .position(|launch| launch.package == GLOBAL_PARAMETER_LOADER_PACKAGE);
    if let Some(loader) = loader.filter(|_| global_parameters.truthy()) {
        return Err(reader.error(
            &format!("/system_launches/{loader}/package"),
            format!("a subsystem declaring global_parameters must not launch {GLOBAL_PARAMETER_LOADER_PACKAGE}"),
        ));
    }
    let instance = parse_instance(&reader, data)?;
    let argument_names: Vec<&str> = arguments.iter().map(|argument| argument.name.as_str()).collect();
    let variables = parse_variables(&reader, data, &argument_names)?;
    let inputs = parse_ports(&reader, data, &INPUT_SECTIONS)?;
    let outputs = parse_ports(&reader, data, &OUTPUT_SECTIONS)?;
    let node_groups = reader
        .items(data, "node_groups")?
        .into_iter()
        .map(|group| Value::Map(group.clone()))
        .collect();
    Ok(SubsystemConfig {
        name,
        file_path: PathBuf::from(&file_path),
        instance,
        arguments,
        variables,
        global_parameters,
        debug_level,
        inputs,
        outputs,
        system_launches,
        node_groups,
        source_map: Some(source_map.clone()),
        raw: raw.clone(),
    })
}
