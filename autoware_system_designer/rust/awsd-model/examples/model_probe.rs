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

//! Answers requests about the types of `awsd_model::model`, for comparing them with the Python builder.
//!
//! A request is one line of JSON on stdin, `{"fn": name, "args": [...]}`, and its answer one line on stdout:
//! `{"ok": value}` or `{"err": [class, message]}`, with the log records of the request under `log`. A float is written `{"$f": "<repr>"}` and a mapping
//! `{"$m": [[key, value], ...]}`, so the type of a number and of a key is the one meant.
//!
//! The request `graph` takes a list of operations on namespaces, ports, links, events and processes, which name
//! the objects they work on by their position in the table of their kind; its answer holds, for each operation,
//! its result and the state of every object after it.

use std::io::{BufRead, Write};
use std::path::PathBuf;

use awsd_base::json::{self, JsonStyle};
use awsd_base::value::{Map, Value};
use awsd_base::{log, ospath, pyfmt, vlist, vmap, Error, ErrorKind, SourceLocation};
use awsd_model::model::config::{
    self, BridgeRename, CommunicationDomain, Component, ComputeUnit, ConfigCommon, DomainBridge, NodeConfig,
    RemapEntry, SystemConfig,
};
use awsd_model::model::domain::{
    default_remap_target, ParameterFileDefinition, ParameterType, ParameterValueDefinition, PortDefinition,
};
use awsd_model::model::events::{
    resolve_event_rates, unknown_trigger_condition, Event, EventChain, EventError, EventKind, PortEvent, Process,
    QueueEvent,
};
use awsd_model::model::execution::{LaunchConfig, LaunchState};
use awsd_model::model::fields::{FieldAccess, PyRepr};
use awsd_model::model::links::{Connection, Link};
use awsd_model::model::namespace::{self, Namespace, NamespacePath};
use awsd_model::model::parameters::{
    canonical_parameter_type, parameter_type_to_str, source_record, Parameter, ParameterFile, ParameterFileList,
    ParameterList,
};
use awsd_model::model::ports::{Port, PortKind};
use awsd_model::model::serde::{dump, Dump};
use indexmap::IndexMap;

/// A failure as the comparison reads it: the class of the Python exception and its message.
type Failure = (String, String);
type Answer = Result<Value, Failure>;

fn decode(value: &Value) -> Result<Value, String> {
    match value {
        Value::List(items) => items.iter().map(decode).collect::<Result<Vec<_>, _>>().map(Value::List),
        Value::Map(map) => {
            if let Some(text) = map.get_str("$f") {
                return text.parse::<f64>().map(Value::Float).map_err(|e| e.to_string());
            }
            let pairs = map
                .get("$m")
                .and_then(Value::as_list)
                .ok_or("a mapping is written {\"$m\": [...]}")?;
            let mut out = Map::new();
            for pair in pairs {
                match pair.items() {
                    [key, value] => out.insert(decode(key)?, decode(value)?),
                    _ => return Err("a pair has a key and a value".to_string()),
                };
            }
            Ok(Value::Map(out))
        }
        other => Ok(other.clone()),
    }
}

fn encode(value: &Value) -> Value {
    match value {
        Value::Float(number) => vmap! {"$f" => pyfmt::float_repr(*number)},
        Value::List(items) => Value::List(items.iter().map(encode).collect()),
        Value::Map(map) => {
            vmap! {"$m" => Value::List(map.iter().map(|(k, v)| vlist![encode(k), encode(v)]).collect())}
        }
        other => other.clone(),
    }
}

fn usage(message: impl Into<String>) -> Failure {
    ("ProbeError".to_string(), message.into())
}

// the error of `awsd_base::Result`, as `map_err` hands it over
#[allow(clippy::boxed_local)]
fn failure(error: Box<Error>) -> Failure {
    let class = match error.kind {
        ErrorKind::SystemDesigner => "SystemDesignerError",
        ErrorKind::Validation => "ValidationError",
        ErrorKind::Deployment => "DeploymentError",
        ErrorKind::NodeConfiguration => "NodeConfigurationError",
        ErrorKind::ModuleConfiguration => "ModuleConfigurationError",
        ErrorKind::ParameterConfiguration => "ParameterConfigurationError",
        ErrorKind::FormatVersion => "FormatVersionError",
        ErrorKind::Unexpected => "Unexpected",
    };
    (class.to_string(), error.message.clone())
}

fn event_failure(error: EventError) -> Failure {
    (error.class().to_string(), error.message().to_string())
}

fn arg(args: &[Value], index: usize) -> Result<&Value, Failure> {
    args.get(index)
        .ok_or_else(|| usage(format!("argument {index} is missing")))
}

fn text(args: &[Value], index: usize) -> Result<&str, Failure> {
    arg(args, index)?
        .as_str()
        .ok_or_else(|| usage(format!("argument {index} is no string")))
}

fn optional_text(args: &[Value], index: usize) -> Option<&str> {
    args.get(index).and_then(Value::as_str)
}

fn flag(args: &[Value], index: usize) -> Result<bool, Failure> {
    arg(args, index)?
        .as_bool()
        .ok_or_else(|| usage(format!("argument {index} is no bool")))
}

fn index(args: &[Value], position: usize) -> Result<usize, Failure> {
    arg(args, position)?
        .as_i64()
        .and_then(|number| usize::try_from(number).ok())
        .ok_or_else(|| usage(format!("argument {position} is no index")))
}

fn strings(value: &Value) -> Result<Vec<String>, Failure> {
    value
        .items()
        .iter()
        .map(|item| item.as_str().map(str::to_string).ok_or_else(|| usage("no string")))
        .collect()
}

fn indices(value: &Value) -> Result<Vec<usize>, Failure> {
    value
        .items()
        .iter()
        .map(|item| {
            item.as_i64()
                .and_then(|number| usize::try_from(number).ok())
                .ok_or_else(|| usage("no index"))
        })
        .collect()
}

fn texts(items: &[String]) -> Value {
    Value::List(items.iter().map(Value::from).collect())
}

fn optional_float(value: &Value) -> Result<Option<f64>, Failure> {
    match value {
        Value::Null => Ok(None),
        Value::Float(number) => Ok(Some(*number)),
        _ => Err(usage("no float")),
    }
}

/// A namespace argument: a null, a path, a list of segments, or `{"ns": segments, "domain": name}` for a
/// namespace object.
enum PathArg {
    None,
    Text(String),
    Segments(Vec<String>),
    Namespace(Namespace),
}

impl PathArg {
    fn read(value: &Value) -> Result<PathArg, Failure> {
        Ok(match value {
            Value::Null => PathArg::None,
            Value::Str(text) => PathArg::Text(text.clone()),
            Value::List(_) => PathArg::Segments(strings(value)?),
            Value::Map(map) => {
                let segments = strings(map.get("ns").ok_or_else(|| usage("a namespace has segments"))?)?;
                PathArg::Namespace(match map.get_str("domain") {
                    Some(domain) => Namespace::with_domain(segments, domain),
                    None => Namespace::of(segments),
                })
            }
            _ => return Err(usage("no namespace path")),
        })
    }

    fn path(&self) -> NamespacePath<'_> {
        match self {
            PathArg::None => NamespacePath::None,
            PathArg::Text(text) => NamespacePath::from(text),
            PathArg::Segments(segments) => NamespacePath::from(segments),
            PathArg::Namespace(namespace) => NamespacePath::from(namespace),
        }
    }
}

fn namespace_state(namespace: &Namespace) -> Value {
    vlist![
        texts(&namespace.segments()),
        namespace.domain(),
        namespace.to_string(),
        namespace.len(),
        namespace.unique_id(&["a", "", "b"])
    ]
}

fn source_arg(value: &Value) -> Result<Option<SourceLocation>, Failure> {
    let Value::List(items) = value else {
        return Ok(None);
    };
    let number = |value: Option<&Value>| {
        value
            .and_then(Value::as_i64)
            .and_then(|number| u32::try_from(number).ok())
    };
    Ok(Some(SourceLocation {
        file_path: items
            .first()
            .and_then(Value::as_str)
            .map(|path| PathBuf::from(ospath::pathlib_str(path))),
        line: number(items.get(1)),
        column: number(items.get(2)),
        yaml_path: items.get(3).and_then(Value::as_str).map(str::to_string),
    }))
}

fn parameter_type_arg(value: &Value) -> Result<ParameterType, Failure> {
    value
        .as_i64()
        .and_then(|number| ParameterType::ALL.into_iter().find(|member| member.value() == number))
        .ok_or_else(|| usage("no parameter type"))
}

fn parameter_state(parameter: &Parameter) -> Value {
    vlist![
        dump(parameter),
        parameter.value.clone(),
        parameter.data_type.clone(),
        parameter.schema_path.clone(),
        parameter.allow_substs,
        parameter.parameter_type.value(),
        source_record(parameter.source.as_ref())
    ]
}

fn parameter_file_state(file: &ParameterFile) -> Value {
    vlist![
        dump(file),
        file.name.clone(),
        file.path.clone(),
        file.schema_path.clone(),
        file.allow_substs,
        file.is_override,
        file.parameter_type.value()
    ]
}

fn launch_state(config: &LaunchConfig) -> Value {
    vlist![
        config.package_name.clone(),
        config.ros2_launch_file.clone(),
        config.node_output.clone(),
        config.args.clone(),
        config.plugin.clone(),
        config.executable.clone(),
        config.container_target.clone(),
        config.launch_state.value(),
        config.launch_state.name(),
        config.use_intra_process_comms,
        config.launch_time_args
    ]
}

/// A record as the comparison reads it: its `repr` and its export.
fn record<T: PyRepr + Dump>(record: &T) -> Value {
    vlist![record.py_repr(), dump(record)]
}

fn stateless(name: &str, args: &[Value]) -> Answer {
    Ok(match name {
        // namespace
        "Namespace" => {
            let segments = strings(arg(args, 0)?)?;
            let namespace = match optional_text(args, 1) {
                Some(domain) => Namespace::with_domain(segments, domain),
                None => Namespace::of(segments),
            };
            let copy = namespace.copy();
            let state = namespace_state(&namespace);
            let copied = namespace_state(&copy);
            copy.set_domain("other");
            let shared = namespace.clone();
            shared.set_domain("shared");
            vlist![
                state,
                copied,
                namespace.domain(),
                copy.domain(),
                namespace == copy,
                namespace.same(&copy),
                namespace.same(&shared)
            ]
        }
        "Namespace.from_path" => namespace_state(&Namespace::from_path(PathArg::read(arg(args, 0)?)?.path())),
        "resolve_namespace" => namespace_state(&namespace::resolve_namespace(PathArg::read(arg(args, 0)?)?.path())),
        "resolve_common_namespace" => {
            let namespaces = arg(args, 0)?
                .items()
                .iter()
                .map(strings)
                .collect::<Result<Vec<_>, _>>()?;
            texts(&namespace::resolve_common_namespace(&namespaces))
        }
        "resolve_common_namespace_from_paths" => texts(&namespace::resolve_common_namespace_from_paths(&strings(
            arg(args, 0)?,
        )?)),
        "namespace_paths_equal" => {
            let (left, right) = (PathArg::read(arg(args, 0)?)?, PathArg::read(arg(args, 1)?)?);
            Value::Bool(namespace::namespace_paths_equal(left.path(), right.path()))
        }
        "namespace_path_is_descendant" => {
            let (path, parent) = (PathArg::read(arg(args, 0)?)?, PathArg::read(arg(args, 1)?)?);
            Value::Bool(namespace::namespace_path_is_descendant(
                path.path(),
                parent.path(),
                flag(args, 2)?,
            ))
        }
        "is_root_namespace" => Value::Bool(namespace::is_root_namespace(PathArg::read(arg(args, 0)?)?.path())),
        "has_path_wildcard" => Value::Bool(namespace::has_path_wildcard(text(args, 0)?)),
        "node_target_in_scope" => {
            let scope = PathArg::read(arg(args, 1)?)?;
            Value::Bool(namespace::node_target_in_scope(arg(args, 0)?, scope.path()))
        }
        "normalize_node_group_path" => Value::from(namespace::normalize_node_group_path(text(args, 0)?)),
        "node_group_pattern_matches" => {
            Value::Bool(namespace::node_group_pattern_matches(text(args, 0)?, text(args, 1)?))
        }
        "fnmatch" => Value::Bool(namespace::fnmatch(text(args, 0)?, text(args, 1)?)),

        // domain
        "default_remap_target" => Value::from(default_remap_target(text(args, 0)?, text(args, 1)?).map_err(failure)?),
        "PortDefinition.from_dict" => {
            let definition = PortDefinition::from_dict(arg(args, 0)?).map_err(failure)?;
            vlist![
                definition.py_repr(),
                definition.get_field("name"),
                definition.get_field("role")
            ]
        }
        "ParameterFileDefinition.from_dict" => Value::from(
            ParameterFileDefinition::from_dict(arg(args, 0)?)
                .map_err(failure)?
                .py_repr(),
        ),
        "ParameterValueDefinition.from_dict" => Value::from(
            ParameterValueDefinition::from_dict(arg(args, 0)?)
                .map_err(failure)?
                .py_repr(),
        ),

        // execution
        "LaunchState.from_config" => {
            let state = LaunchState::from_config(arg(args, 0)?);
            vlist![state.value(), state.name()]
        }
        "LaunchConfig.from_config" => {
            let node = NodeConfig {
                launch: arg(args, 0)?.clone(),
                package_name: optional_text(args, 1).map(str::to_string),
                ..Default::default()
            };
            vlist![launch_state(&LaunchConfig::from_config(&node)), node.design_only()]
        }

        // config
        "RemapEntry.from_dict" => record(&RemapEntry::from_dict(arg(args, 0)?).map_err(failure)?),
        "Component.from_dict" => {
            let component = Component::from_dict(arg(args, 0)?).map_err(failure)?;
            vlist![
                record(&component),
                config::reference_key(&component, "name"),
                config::reference_key(&component, "none")
            ]
        }
        "CommunicationDomain.from_dict" => record(&CommunicationDomain::from_dict(arg(args, 0)?).map_err(failure)?),
        "BridgeRename.from_dict" => record(&BridgeRename::from_dict(arg(args, 0)?).map_err(failure)?),
        "DomainBridge.from_dict" => {
            let bridge = DomainBridge::from_dict(arg(args, 0)?).map_err(failure)?;
            let far_names: Vec<Value> = bridge
                .far_names()
                .into_iter()
                .map(|((origin, name), far_name)| vlist![origin, name, far_name])
                .collect();
            vlist![record(&bridge), Value::List(far_names)]
        }
        "ComputeUnit.from_dict" => record(&ComputeUnit::from_dict(arg(args, 0)?).map_err(failure)?),
        "component_parameter_sets" => Value::List(config::component_parameter_sets(arg(args, 0)?).map_err(failure)?),
        "reference_key" => config::reference_key(arg(args, 0)?, text(args, 1)?),
        "entry_keys" => Value::List(config::entry_keys(arg(args, 0)?, text(args, 1)?).map_err(failure)?),
        "entry_keys.components" => {
            let components = arg(args, 0)?
                .items()
                .iter()
                .map(Component::from_dict)
                .collect::<Result<Vec<_>, _>>()
                .map_err(failure)?;
            let system = config::Config::from(SystemConfig {
                components: Some(components.clone()),
                ..Default::default()
            });
            let keys = config::entry_keys_of(&components, text(args, 1)?).map_err(failure)?;
            vlist![
                Value::List(keys),
                Value::List(system.entry_keys(text(args, 1)?).map_err(failure)?)
            ]
        }
        "declaring_package" => {
            let mut common = ConfigCommon {
                package: optional_text(args, 0).map(str::to_string),
                ..Default::default()
            };
            let mut results = Vec::new();
            for operation in arg(args, 1)?.items() {
                let operation = operation.items();
                let field = text(operation, 1)?;
                let key = arg(operation, 2)?;
                match text(operation, 0)? {
                    "set" => {
                        config::set_declaring_package(&mut common, field, key.clone(), optional_text(operation, 3))
                    }
                    _ => results.push(Value::from(config::declaring_package(Some(&common), field, key))),
                }
            }
            let packages: Vec<Value> = common
                .reference_packages
                .iter()
                .map(|(field, packages)| {
                    vlist![
                        field,
                        Value::List(
                            packages
                                .iter()
                                .map(|(key, package)| vlist![key.clone(), package])
                                .collect()
                        )
                    ]
                })
                .collect();
            vlist![
                Value::List(results),
                Value::List(packages),
                Value::from(config::declaring_package(None, "components", &Value::Null))
            ]
        }
        "debug_level_value" => config::debug_level_value(arg(args, 0)?),
        "effective_debug_level" => {
            let system = SystemConfig {
                debug_level: arg(args, 0)?.clone(),
                ..Default::default()
            };
            Value::from(system.effective_debug_level())
        }
        "observer" => {
            let mut node = NodeConfig::default();
            node.common.name = text(args, 0)?.to_string();
            if let Value::List(definitions) = arg(args, 1)? {
                let definitions = definitions
                    .iter()
                    .map(|definition| {
                        let definition = definition.items();
                        Ok(ParameterValueDefinition::new(
                            text(definition, 0)?,
                            arg(definition, 1)?.clone(),
                            None,
                        ))
                    })
                    .collect::<Result<Vec<_>, Failure>>()?;
                node.param_values = Some(definitions);
            }
            match node.observer().map_err(failure)? {
                None => Value::Null,
                Some(observer) => vlist![observer.mode.clone(), observer.py_repr()],
            }
        }
        "Config.file_path" => {
            let common = ConfigCommon::new("n", "n.node", "node", Value::Null, text(args, 0)?);
            dump(&common.file_path)
        }

        // parameters
        "source_record" => source_record(source_arg(arg(args, 0)?)?.as_ref()),
        "parameter_type_to_str" => {
            let member = match arg(args, 0)? {
                Value::Null => None,
                other => Some(parameter_type_arg(other)?),
            };
            Value::from(parameter_type_to_str(member))
        }
        "canonical_parameter_type" => Value::from(canonical_parameter_type(arg(args, 0)?, arg(args, 1)?)),
        "Parameter" => {
            let mut parameter = Parameter::new(text(args, 0)?, arg(args, 1)?.clone(), arg(args, 2)?);
            parameter.schema_path = optional_text(args, 3).map(str::to_string);
            parameter.allow_substs = flag(args, 4)?;
            parameter.parameter_type = parameter_type_arg(arg(args, 5)?)?;
            parameter.source = source_arg(arg(args, 6)?)?;
            parameter.debug_switch = arg(args, 7)?.clone();
            let made = parameter_state(&parameter);
            parameter.assign(arg(args, 8)?.clone(), arg(args, 9)?);
            vlist![made, parameter_state(&parameter)]
        }
        "ParameterList" => {
            let mut list = ParameterList::new();
            let mut results = Vec::new();
            for operation in arg(args, 0)?.items() {
                let operation = operation.items();
                match text(operation, 0)? {
                    "set" => list.set_parameter(
                        text(operation, 1)?,
                        arg(operation, 2)?.clone(),
                        arg(operation, 3)?,
                        optional_text(operation, 4).map(str::to_string),
                        flag(operation, 5)?,
                        parameter_type_arg(arg(operation, 6)?)?,
                        source_arg(arg(operation, 7)?)?,
                    ),
                    _ => results.push(list.get_parameter(text(operation, 1)?).cloned().unwrap_or(Value::Null)),
                }
            }
            let state: Vec<Value> = list.list.iter().map(parameter_state).collect();
            vlist![Value::List(results), Value::List(state), dump(&list.list)]
        }
        "ParameterFileList" => {
            let mut list = ParameterFileList::new();
            let mut results = Vec::new();
            for operation in arg(args, 0)?.items() {
                let operation = operation.items();
                match text(operation, 0)? {
                    "add" => list.add_parameter_file(
                        text(operation, 1)?,
                        text(operation, 2)?,
                        optional_text(operation, 3).map(str::to_string),
                        flag(operation, 4)?,
                        flag(operation, 5)?,
                        parameter_type_arg(arg(operation, 6)?)?,
                        source_arg(arg(operation, 7)?)?,
                    ),
                    _ => results.push(Value::Bool(list.allows_substs(text(operation, 1)?))),
                }
            }
            let state: Vec<Value> = list.list.iter().map(parameter_file_state).collect();
            let plain = ParameterFile::new("plain", "config/plain.yaml");
            vlist![
                Value::List(results),
                Value::List(state),
                dump(&list.list),
                parameter_file_state(&plain)
            ]
        }

        // links and events without state
        "Connection" => {
            let connection = Connection::new(arg(args, 0)?, source_arg(arg(args, 1)?)?).map_err(|error| {
                let (class, message) = failure(error.clone());
                (
                    class,
                    format!("{message}|{}", source_record(error.source.as_ref()).py_repr()),
                )
            })?;
            vlist![
                connection.r#type.value(),
                connection.r#type.name(),
                connection.from_instance.clone(),
                connection.from_port_name.clone(),
                connection.from_is_external,
                connection.from_port_type.clone(),
                connection.to_instance.clone(),
                connection.to_port_name.clone(),
                connection.to_is_external,
                connection.to_port_type.clone(),
                connection.has_wildcard,
                source_record(connection.source.as_ref())
            ]
        }
        "unknown_trigger_condition" => Value::from(unknown_trigger_condition(arg(args, 0)?)),
        "Event.as_rate" => Value::Float(Event::as_rate(text(args, 0)?, arg(args, 1)?).map_err(event_failure)?),
        "Event.determine_type" => {
            let (key, value) = Event::determine_type(arg(args, 0)?).map_err(event_failure)?;
            vlist![key, value]
        }
        "graph" => Graph::default().run(arg(args, 0)?.items())?,
        _ => return Err(usage(format!("unknown function '{name}'"))),
    })
}

/// The objects a `graph` request has made, each kind in the order it made them.
#[derive(Default)]
struct Graph {
    namespaces: Vec<Namespace>,
    ports: Vec<Port>,
    links: Vec<Link>,
    events: Vec<Event>,
    processes: Vec<Process>,
    queues: IndexMap<String, Event>,
}

impl Graph {
    fn run(mut self, operations: &[Value]) -> Answer {
        let mut answers = Vec::new();
        for operation in operations {
            let operation = operation.items();
            let result = match self.apply(text(operation, 0)?, operation.get(1..).unwrap_or(&[])) {
                Ok(value) => vlist!["ok", value],
                Err((class, message)) if class == "ProbeError" => return Err((class, message)),
                Err((class, message)) => vlist!["err", class, message],
            };
            self.discover();
            answers.push(vlist![result, self.state()]);
        }
        Ok(Value::List(answers))
    }

    fn namespace(&self, args: &[Value], position: usize) -> Result<Namespace, Failure> {
        self.namespaces
            .get(index(args, position)?)
            .cloned()
            .ok_or_else(|| usage("no such namespace"))
    }

    fn port(&self, args: &[Value], position: usize) -> Result<Port, Failure> {
        self.ports
            .get(index(args, position)?)
            .cloned()
            .ok_or_else(|| usage("no such port"))
    }

    fn event(&self, args: &[Value], position: usize) -> Result<Event, Failure> {
        self.events
            .get(index(args, position)?)
            .cloned()
            .ok_or_else(|| usage("no such event"))
    }

    fn process(&self, args: &[Value], position: usize) -> Result<Process, Failure> {
        self.processes
            .get(index(args, position)?)
            .cloned()
            .ok_or_else(|| usage("no such process"))
    }

    fn port_list(&self, value: &Value) -> Result<Vec<Port>, Failure> {
        indices(value)?
            .into_iter()
            .map(|i| self.ports.get(i).cloned().ok_or_else(|| usage("no such port")))
            .collect()
    }

    fn event_list(&self, value: &Value) -> Result<Vec<Event>, Failure> {
        indices(value)?
            .into_iter()
            .map(|i| self.events.get(i).cloned().ok_or_else(|| usage("no such event")))
            .collect()
    }

    fn apply(&mut self, operation: &str, args: &[Value]) -> Answer {
        match operation {
            "ns" => {
                let segments = strings(arg(args, 0)?)?;
                self.namespaces.push(match optional_text(args, 1) {
                    Some(domain) => Namespace::with_domain(segments, domain),
                    None => Namespace::of(segments),
                });
            }
            "ns_copy" => {
                let copy = self.namespace(args, 0)?.copy();
                self.namespaces.push(copy);
            }
            "ns_domain" => self.namespace(args, 0)?.set_domain(text(args, 1)?),
            "port" => {
                let kind = match text(args, 0)? {
                    "InPort" => PortKind::InPort,
                    "OutPort" => PortKind::OutPort,
                    _ => PortKind::Port,
                };
                let port = Port::new(
                    kind,
                    text(args, 1)?,
                    optional_text(args, 2),
                    self.namespace(args, 3)?,
                    optional_text(args, 4),
                    optional_text(args, 5),
                )
                .map_err(failure)?;
                self.ports.push(port);
            }
            "pset" => {
                let port = self.port(args, 0)?;
                let value = arg(args, 2)?;
                match text(args, 1)? {
                    "is_global" => port.set_is_global(value.truthy()),
                    "is_remapped" => port.set_is_remapped(value.truthy()),
                    "remap_target" => port.set_remap_target(value.as_str().map(str::to_string)),
                    "debug" => port.set_debug(value.as_bool()),
                    "idle" => port.set_idle(value.truthy()),
                    "observed" => port.set_observed(value.truthy()),
                    "qos" => port.set_qos(value.clone()),
                    "bridged_topic" => port.set_bridged_topic(strings(value)?),
                    "own_topic" => port.set_own_topic(strings(value)?),
                    other => return Err(usage(format!("unknown port field '{other}'"))),
                }
            }
            "set_references" => self
                .port(args, 0)?
                .set_references(&self.port_list(arg(args, 1)?)?)
                .map_err(failure)?,
            "set_servers" => self
                .port(args, 0)?
                .set_servers(&self.port_list(arg(args, 1)?)?)
                .map_err(failure)?,
            "set_users" => self
                .port(args, 0)?
                .set_users(&self.port_list(arg(args, 1)?)?)
                .map_err(failure)?,
            "set_topic" => self.port(args, 0)?.set_topic(&strings(arg(args, 1)?)?, text(args, 2)?),
            "link" => {
                let link = Link::new(
                    optional_text(args, 0),
                    self.port(args, 1)?,
                    self.port(args, 2)?,
                    self.namespace(args, 3)?,
                )
                .map_err(failure)?;
                self.links.push(link);
            }
            "event" => {
                let name = arg(args, 1)?.clone();
                let namespace = self.namespace(args, 2)?;
                let event = match text(args, 0)? {
                    "QueueEvent" => QueueEvent::new(name, namespace),
                    "EventChain" => EventChain::new(name, namespace, flag(args, 3)?),
                    "PortEvent" => PortEvent::new(name, namespace, text(args, 3)?, text(args, 4)?),
                    _ => Event::new(name, namespace, flag(args, 3)?),
                };
                self.events.push(event);
            }
            "queue_put" => {
                let event = self.event(args, 1)?;
                self.queues.insert(text(args, 0)?.to_string(), event);
            }
            "eset" => {
                let event = self.event(args, 0)?;
                let value = arg(args, 2)?;
                match text(args, 1)? {
                    "frequency" => event.set_frequency(optional_float(value)?),
                    "warn_rate" => event.set_warn_rate(optional_float(value)?),
                    "error_rate" => event.set_error_rate(optional_float(value)?),
                    "timeout" => event.set_timeout(optional_float(value)?),
                    "expected_latency_ms" => event.set_expected_latency_ms(optional_float(value)?),
                    "is_set" => event.set_is_set(value.truthy()),
                    other => return Err(usage(format!("unknown event field '{other}'"))),
                }
            }
            "set_type" => self.event(args, 0)?.set_type(text(args, 1)?).map_err(event_failure)?,
            "add_trigger" => self
                .event(args, 0)?
                .add_trigger_event(&self.event(args, 1)?, flag(args, 2)?)
                .map_err(event_failure)?,
            "add_action" => self
                .event(args, 0)?
                .add_action_event(&self.event(args, 1)?, flag(args, 2)?)
                .map_err(event_failure)?,
            "add_pacing" => self
                .event(args, 0)?
                .add_pacing_event(&self.event(args, 1)?)
                .map_err(event_failure)?,
            "add_latch" => self
                .event(args, 0)?
                .add_latch_event(&self.event(args, 1)?)
                .map_err(event_failure)?,
            "add_read" => self
                .event(args, 0)?
                .add_read_event(&self.event(args, 1)?)
                .map_err(event_failure)?,
            "add_reader" => self
                .event(args, 0)?
                .add_reader_event(&self.event(args, 1)?)
                .map_err(event_failure)?,
            "set_trigger" => self
                .event(args, 0)?
                .set_trigger(
                    arg(args, 1)?,
                    &self.event_list(arg(args, 2)?)?,
                    &self.event_list(arg(args, 3)?)?,
                )
                .map_err(event_failure)?,
            "set_chain" => self
                .event(args, 0)?
                .set_chain(
                    arg(args, 1)?,
                    &self.event_list(arg(args, 2)?)?,
                    &self.event_list(arg(args, 3)?)?,
                    0,
                )
                .map_err(event_failure)?,
            "get_children" => {
                let children = self.event(args, 0)?.get_children();
                return Ok(self.event_ids(&children));
            }
            "process" => {
                let process = Process::new(arg(args, 0)?.clone(), self.namespace(args, 1)?, arg(args, 2)?.clone());
                self.events.push(process.event.clone());
                self.processes.push(process);
            }
            "set_condition" => self
                .process(args, 0)?
                .set_condition(&self.event_list(arg(args, 1)?)?, &self.event_list(arg(args, 2)?)?)
                .map_err(event_failure)?,
            "set_outcomes" => {
                let process = self.process(args, 0)?;
                let (processes, outputs) = (self.event_list(arg(args, 1)?)?, self.event_list(arg(args, 2)?)?);
                process
                    .set_outcomes(&processes, &outputs, &mut self.queues)
                    .map_err(event_failure)?
            }
            "set_reads" => self.process(args, 0)?.set_reads(&self.queues).map_err(event_failure)?,
            "get_event_list" => {
                let events = self.process(args, 0)?.get_event_list();
                return Ok(self.event_ids(&events));
            }
            "resolve_event_rates" => {
                let max_visits = usize::try_from(arg(args, 1)?.as_i64().unwrap_or(8)).map_err(|_| usage("no count"))?;
                resolve_event_rates(&self.event_list(arg(args, 0)?)?, max_visits)
            }
            other => return Err(usage(format!("unknown operation '{other}'"))),
        }
        Ok(Value::Null)
    }

    fn event_ids(&self, events: &[Event]) -> Value {
        Value::List(events.iter().map(Event::unique_id).map(Value::from).collect())
    }

    /// Append the events reachable from the objects of the tables and absent from the table of events.
    fn discover(&mut self) {
        let mut found: Vec<Event> = self.ports.iter().filter_map(Port::event).collect();
        found.extend(self.queues.values().cloned());
        found.extend(self.processes.iter().map(|process| process.event.clone()));
        for event in found {
            if !self.events.contains(&event) {
                self.events.push(event);
            }
        }
        let mut next = 0;
        while let Some(event) = self.events.get(next).cloned() {
            next += 1;
            let related = [
                event.triggers(),
                event.latches(),
                event.actions(),
                event.reads(),
                event.readers(),
                event.children(),
            ];
            for other in related.into_iter().flatten() {
                if !self.events.contains(&other) {
                    self.events.push(other);
                }
            }
        }
    }

    fn port_refs(&self, ports: &[Port]) -> Value {
        Value::List(
            ports
                .iter()
                .map(|port| Value::from(self.ports.iter().position(|known| known == port)))
                .collect(),
        )
    }

    fn event_refs(&self, events: &[Event]) -> Value {
        Value::List(
            events
                .iter()
                .map(|event| Value::from(self.events.iter().position(|known| known == event)))
                .collect(),
        )
    }

    fn state(&self) -> Value {
        let namespaces: Vec<Value> = self.namespaces.iter().map(namespace_state).collect();
        let ports: Vec<Value> = self
            .ports
            .iter()
            .map(|port| {
                vlist![
                    port.kind().class_name(),
                    dump(port),
                    port.name(),
                    port.msg_type(),
                    texts(&port.namespace().segments()),
                    self.port_refs(&port.reference()),
                    texts(&port.own_topic()),
                    self.event_refs(&port.event().into_iter().collect::<Vec<_>>()),
                    port.is_global(),
                    port.is_remapped(),
                    port.remap_target(),
                    port.role(),
                    port.debug(),
                    port.idle(),
                    port.observed(),
                    port.qos(),
                    self.port_refs(&port.servers()),
                    self.port_refs(&port.users()),
                    texts(&port.bridged_topic()),
                    port.unique_id(),
                    port.is_topic(),
                    port.is_debug(),
                    port.is_idle(),
                    port.port_path(),
                    self.port_refs(&port.get_chain_list()),
                    self.port_refs(&port.get_reference_list()),
                    port.is_interface(),
                    texts(&port.topic()),
                    port.get_topic(),
                    port.is_in_port(),
                    port.is_out_port()
                ]
            })
            .collect();
        let links: Vec<Value> = self
            .links
            .iter()
            .map(|link| {
                vlist![
                    dump(link),
                    link.unique_id(),
                    link.is_debug(),
                    link.topic(),
                    link.msg_type.clone(),
                    self.port_refs(&[link.from_port.clone(), link.to_port.clone()]),
                    texts(&link.namespace.segments())
                ]
            })
            .collect();
        let events: Vec<Value> = self
            .events
            .iter()
            .map(|event| {
                vlist![
                    event.class_name(),
                    dump(event),
                    event.name_value(),
                    event.r#type(),
                    event.process_event(),
                    self.event_refs(&event.triggers()),
                    self.event_refs(&event.latches()),
                    self.event_refs(&event.actions()),
                    self.event_refs(&event.reads()),
                    self.event_refs(&event.readers()),
                    self.event_refs(&event.children()),
                    event.frequency(),
                    event.warn_rate(),
                    event.error_rate(),
                    event.timeout(),
                    event.expected_latency_ms(),
                    event.is_set(),
                    event.unique_id(),
                    event.is_clock(),
                    self.event_refs(&event.pacing_triggers()),
                    texts(&event.namespace().segments()),
                    event.kind() == EventKind::PortEvent,
                    event.direction(),
                    event.port_name()
                ]
            })
            .collect();
        let processes: Vec<Value> = self
            .processes
            .iter()
            .map(|process| {
                vlist![
                    process.name.clone(),
                    process.unique_id(),
                    self.event_refs(&[process.event.clone()])
                ]
            })
            .collect();
        let queues: Vec<Value> = self
            .queues
            .iter()
            .map(|(name, queue)| vlist![name, self.event_refs(&[queue.clone()])])
            .collect();
        vlist![
            Value::List(namespaces),
            Value::List(ports),
            Value::List(links),
            Value::List(events),
            Value::List(processes),
            Value::List(queues)
        ]
    }
}

fn answer(line: &str) -> Value {
    let request = match json::loads(line) {
        Ok(request) => request,
        Err(error) => return vmap! {"err" => vlist!["ProbeError", error]},
    };
    let name = request.get_str("fn").unwrap_or_default();
    let args = match request.get("args").map(decode) {
        Some(Ok(args)) => args,
        Some(Err(error)) => return vmap! {"err" => vlist!["ProbeError", error]},
        None => Value::List(Vec::new()),
    };
    let (result, records) = log::capture(|| stateless(name, args.items()));
    let records: Vec<Value> = records
        .into_iter()
        .map(|record| vlist![record.logger, record.level.name(), record.message])
        .collect();
    match result {
        Ok(value) => vmap! {"ok" => encode(&value), "log" => Value::List(records)},
        Err((class, message)) => vmap! {"err" => vlist![class, message], "log" => Value::List(records)},
    }
}

fn main() {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    for line in stdin.lock().lines() {
        let Ok(line) = line else {
            break;
        };
        if line.trim().is_empty() {
            continue;
        }
        let text = json::dumps(&answer(&line), JsonStyle::Compact);
        if writeln!(out, "{text}").and_then(|()| out.flush()).is_err() {
            break;
        }
    }
}
