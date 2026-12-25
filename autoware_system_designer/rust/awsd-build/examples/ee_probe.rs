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

//! Differential probe of the E/E architecture resolution and the modes of a system: one JSON request a line on
//! stdin, one JSON answer a line on stdout.
//!
//! A request names its operation under `op`. A configuration is given as `{"file": path}`, read by the parser,
//! or as the mapping of its fields. An answer holds `ok` with the result or `error` with the class and the text
//! of the failure, and `logs` with the records of the loggers of the builder modules probed.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;

use awsd_base::common::quantity::QuantityError;
use awsd_base::json::{self, JsonStyle};
use awsd_base::log::{self, Record};
use awsd_base::{pyfmt, vlist, vmap, Error, Map, Value};
use awsd_build::builder::ee_architecture::{
    component_units, cross_unit_pairs, node_component, parse_bitrate, peripheral_argument, peripheral_arguments,
    peripheral_nodes, registry_device_lookup, resolve_ee_architecture, system_requirements, system_units, topic_flows,
    EeError, EeResult,
};
use awsd_build::builder::modes::{apply_mode_configuration, mode_configurations, select_modes};
use awsd_model::model::config::{
    Component, ComputeUnit, Config, ConfigCommon, DeviceConfig, EeArchitectureConfig, SystemConfig,
};
use awsd_model::model::fields::PyError;
use awsd_model::parser::data_parser::ConfigParser;
use awsd_model::registry::config_registry::{ConfigRegistry, RegistryOptions};
use indexmap::IndexMap;

const LOGGERS: [&str; 2] = [
    "autoware_system_designer.builder.ee_architecture",
    "autoware_system_designer.builder.modes",
];

/// A value as JSON carries it: a float as its `repr`, a mapping with a key that is no text as its pairs.
fn encode(value: &Value) -> Value {
    match value {
        Value::Float(number) => vmap! {"$float" => pyfmt::float_repr(*number)},
        Value::List(items) => Value::List(items.iter().map(encode).collect()),
        Value::Map(map)
            if map
                .keys()
                .all(|key| key.as_str().is_some_and(|key| !key.starts_with('$'))) =>
        {
            let mut encoded = Map::new();
            for (key, item) in map.iter() {
                encoded.insert(key.clone(), encode(item));
            }
            Value::Map(encoded)
        }
        Value::Map(map) => {
            let entries = map
                .iter()
                .map(|(key, item)| vlist![encode(key), encode(item)])
                .collect();
            vmap! {"$map" => Value::List(entries)}
        }
        other => other.clone(),
    }
}

/// The value an encoded one stands for.
fn decode(value: &Value) -> Value {
    match value {
        Value::List(items) => Value::List(items.iter().map(decode).collect()),
        Value::Map(map) => {
            if let (1, Some(Value::Str(text))) = (map.len(), map.get("$float")) {
                return Value::Float(match text.as_str() {
                    "inf" => f64::INFINITY,
                    "-inf" => f64::NEG_INFINITY,
                    "nan" => f64::NAN,
                    text => text.parse().unwrap_or(f64::NAN),
                });
            }
            if let (1, Some(Value::List(entries))) = (map.len(), map.get("$map")) {
                let mut decoded = Map::new();
                for entry in entries {
                    if let Some([key, item]) = entry.as_list().map(Vec::as_slice) {
                        decoded.insert(decode(key), decode(item));
                    }
                }
                return Value::Map(decoded);
            }
            let mut decoded = Map::new();
            for (key, item) in map.iter() {
                decoded.insert(key.clone(), decode(item));
            }
            Value::Map(decoded)
        }
        other => other.clone(),
    }
}

fn field<'a>(request: &'a Value, key: &str) -> &'a Value {
    static NULL: Value = Value::Null;
    request.get(key).unwrap_or(&NULL)
}

fn text(request: &Value, key: &str) -> String {
    field(request, key).as_str().unwrap_or_default().to_string()
}

fn optional_text(request: &Value, key: &str) -> Option<String> {
    field(request, key).as_str().map(str::to_string)
}

fn decoded(request: &Value, key: &str) -> Value {
    decode(field(request, key))
}

fn failure(error: &EeError) -> Value {
    let source = match error {
        EeError::Designer(error) => error.source.as_ref().map(|source| {
            vlist![
                source
                    .file_path
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned()),
                source.yaml_path.clone(),
                source.line.map(i64::from),
                source.column.map(i64::from)
            ]
        }),
        EeError::Malformed(_) => None,
    };
    vmap! {"class" => error.class_name(), "message" => error.message(), "source" => source}
}

/// The failure a recorded lookup of a device had.
fn recorded_failure(error: &Value) -> EeError {
    let message = text(error, "message");
    match text(error, "class").as_str() {
        "ValidationError" => Error::validation(message).into(),
        "TypeError" => PyError::new("TypeError", message).into(),
        "AttributeError" => PyError::new("AttributeError", message).into(),
        "KeyError" => PyError::new("KeyError", message).into(),
        _ => Error::unexpected(message).into(),
    }
}

/// An answer part: the result under `ok` or the failure under `error`.
fn outcome(result: EeResult<Value>) -> Value {
    match result {
        Ok(value) => vmap! {"ok" => value},
        Err(error) => vmap! {"error" => failure(&error)},
    }
}

fn common(d: &Value, entity_type: &str) -> ConfigCommon {
    let mut common = ConfigCommon::new(
        text(d, "name"),
        text(d, "full_name"),
        entity_type,
        decoded(d, "config"),
        &text(d, "file_path"),
    );
    common.package = optional_text(d, "package");
    common
}

/// Configurations read from design files, each file once.
#[derive(Default)]
struct Files {
    parsed: HashMap<String, Result<Rc<Config>, Box<Error>>>,
}

impl Files {
    fn parse(&mut self, path: &str) -> Result<Rc<Config>, Box<Error>> {
        self.parsed
            .entry(path.to_string())
            .or_insert_with(|| ConfigParser::default().parse_entity_file(path).map(Rc::new))
            .clone()
    }

    fn architecture(&mut self, d: &Value) -> EeResult<EeArchitectureConfig> {
        if let Some(path) = d.get_str("file") {
            let config = self.parse(path)?;
            return match &*config {
                Config::EeArchitecture(architecture) => Ok(architecture.clone()),
                other => Err(Error::unexpected(format!("{} is a {}", path, other.class_name())).into()),
            };
        }
        Ok(EeArchitectureConfig {
            common: common(d, "ee_architecture"),
            base: optional_text(d, "base"),
            networks: decoded(d, "networks"),
            devices: decoded(d, "devices"),
            connections: decoded(d, "connections"),
            time_sync: decoded(d, "time_sync"),
            bindings: decoded(d, "bindings"),
            main_environment: decoded(d, "main_environment"),
        })
    }

    fn device(&mut self, d: &Value) -> EeResult<Rc<Config>> {
        if let Some(path) = d.get_str("file") {
            return Ok(self.parse(path)?);
        }
        Ok(Rc::new(Config::Device(DeviceConfig {
            common: common(d, "device"),
            role: decoded(d, "role"),
            hardware: decoded(d, "hardware"),
            interfaces: decoded(d, "interfaces"),
            environments: decoded(d, "environments"),
            parts: decoded(d, "parts"),
            connections: decoded(d, "connections"),
        })))
    }

    fn system(&mut self, d: &Value) -> EeResult<SystemConfig> {
        if let Some(path) = d.get_str("file") {
            let config = self.parse(path)?;
            return match &*config {
                Config::System(system) => Ok(system.clone()),
                other => Err(Error::unexpected(format!("{} is a {}", path, other.class_name())).into()),
            };
        }
        let compute_units = field(d, "compute_units").as_list().map(|units| {
            let unit = |unit: &Value| ComputeUnit {
                name: text(unit, "name"),
                kind: text(unit, "kind"),
                description: text(unit, "description"),
                requires: decoded(unit, "requires").as_list().cloned().unwrap_or_default(),
                communication_domain: optional_text(unit, "communication_domain"),
            };
            units.iter().map(unit).collect()
        });
        let components = field(d, "components").as_list().map(|components| {
            let component = |component: &Value| Component {
                name: optional_text(component, "name"),
                entity: optional_text(component, "entity"),
                path: decoded(component, "path"),
                compute_unit: optional_text(component, "compute_unit"),
                ..Default::default()
            };
            components.iter().map(component).collect()
        });
        Ok(SystemConfig {
            common: common(d, "system"),
            modes: decoded(d, "modes"),
            mode_configs: decoded(d, "mode_configs"),
            peripherals: decoded(d, "peripherals"),
            connections: decoded(d, "connections"),
            compute_units,
            components,
            ..Default::default()
        })
    }

    /// The configurations of the modes a request gives: none, the ones resolved from the system, or a list.
    fn mode_configs(&mut self, request: &Value, system: &SystemConfig) -> EeResult<Option<Vec<SystemConfig>>> {
        match field(request, "mode_configs") {
            Value::Null => Ok(None),
            Value::Str(_) => Ok(Some(mode_configurations(system)?)),
            Value::List(configs) => configs
                .iter()
                .map(|config| self.system(config))
                .collect::<EeResult<_>>()
                .map(Some),
            other => Err(Error::unexpected(format!("mode_configs: {}", other.py_repr())).into()),
        }
    }
}

fn registry(request: &Value) -> EeResult<ConfigRegistry> {
    let d = field(request, "registry");
    let files: Vec<String> = field(d, "files").items().iter().map(Value::py_str).collect();
    let texts = |key: &str| -> IndexMap<String, String> {
        let entries = field(d, key).as_map().into_iter().flat_map(Map::iter);
        entries.map(|(name, path)| (name.py_str(), path.py_str())).collect()
    };
    let options = RegistryOptions {
        package_paths: texts("package_paths"),
        file_package_map: texts("file_package_map"),
        ..Default::default()
    };
    Ok(ConfigRegistry::new(&files, options)?)
}

fn resolve(files: &mut Files, request: &Value) -> EeResult<Value> {
    let system = files.system(field(request, "system"))?;
    let mode_configs = files.mode_configs(request, &system)?;
    let mode_configs: Option<Vec<&SystemConfig>> = mode_configs.as_ref().map(|configs| configs.iter().collect());
    let structures: Option<IndexMap<String, Value>> = match decoded(request, "structures") {
        Value::Map(structures) => Some(structures.iter().map(|(mode, s)| (mode.py_str(), s.clone())).collect()),
        _ => None,
    };
    let record = if request.get("registry").is_some() {
        let registry = registry(request)?;
        let config = registry.get_ee_architecture(&text(request, "architecture"), None)?;
        let Config::EeArchitecture(architecture) = &*config else {
            return Err(Error::unexpected("the registry gave no E/E architecture").into());
        };
        let lookup = registry_device_lookup(&registry);
        resolve_ee_architecture(
            architecture,
            &system,
            Some(&lookup),
            structures.as_ref(),
            mode_configs.as_deref(),
        )?
    } else {
        let architecture = files.architecture(field(request, "architecture"))?;
        let mut devices: IndexMap<String, EeResult<Rc<Config>>> = IndexMap::new();
        let entities = field(request, "devices");
        for (name, device) in entities.as_map().into_iter().flat_map(Map::iter) {
            let found = match device.get("error") {
                Some(error) => Err(recorded_failure(error)),
                None => Ok(files.device(device)?),
            };
            devices.insert(name.py_str(), found);
        }
        let lookup = |name: &Value| -> EeResult<Rc<Config>> {
            let found = name.as_str().and_then(|name| devices.get(name));
            found
                .cloned()
                .unwrap_or_else(|| Err(Error::validation(format!("Device '{}' not found", name.py_str())).into()))
        };
        let lookup = entities
            .is_map()
            .then_some(&lookup as &dyn Fn(&Value) -> EeResult<Rc<Config>>);
        resolve_ee_architecture(
            &architecture,
            &system,
            lookup,
            structures.as_ref(),
            mode_configs.as_deref(),
        )?
    };
    Ok(vmap! {"record" => encode(&record), "json" => json::dumps(&record, JsonStyle::Default)})
}

fn text_or_null(value: &Option<String>) -> Value {
    value.as_deref().map_or(Value::Null, Value::from)
}

/// The fields of a system configuration a mode changes, under the names of the fields of the Python class.
fn dump_system(system: &SystemConfig) -> Value {
    let reference_packages = system.reference_packages.iter().map(|(field, packages)| {
        let packages = packages
            .iter()
            .map(|(key, package)| vlist![encode(key), package.as_str()]);
        vlist![field.as_str(), Value::List(packages.collect())]
    });
    let component = |component: &Component| {
        vmap! {
            "name" => text_or_null(&component.name),
            "entity" => text_or_null(&component.entity),
            "path" => encode(&component.path),
            "compute_unit" => text_or_null(&component.compute_unit),
            "parameter_sets" => component.parameter_sets.clone(),
            "debug" => component.debug,
        }
    };
    let unit = |unit: &ComputeUnit| {
        vmap! {
            "name" => unit.name.as_str(),
            "kind" => unit.kind.as_str(),
            "description" => unit.description.as_str(),
            "requires" => encode(&Value::List(unit.requires.clone())),
            "communication_domain" => text_or_null(&unit.communication_domain),
        }
    };
    vmap! {
        "name" => system.name.as_str(),
        "full_name" => system.full_name.as_str(),
        "file_path" => system.file_path.to_string_lossy().into_owned(),
        "package" => text_or_null(&system.package),
        "sub_type" => text_or_null(&system.sub_type),
        "reference_packages" => Value::List(reference_packages.collect()),
        "config" => encode(&system.config),
        "base" => text_or_null(&system.base),
        "arguments" => encode(&system.arguments),
        "modes" => encode(&system.modes),
        "mode_configs" => encode(&system.mode_configs),
        "parameter_sets" => encode(&system.parameter_sets),
        "compute_units" => system.compute_units.as_ref().map(|units| units.iter().map(unit).collect::<Vec<_>>()),
        "peripherals" => encode(&system.peripherals),
        "components" => system.components.as_ref().map(|all| all.iter().map(component).collect::<Vec<_>>()),
        "connections" => encode(&system.connections),
        "variables" => encode(&system.variables),
        "variable_files" => encode(&system.variable_files),
        "node_groups" => encode(&system.node_groups),
        "remaps" => system.remaps.as_ref().map(Vec::len),
        "communication_domains" => system.communication_domains.as_ref().map(Vec::len),
        "domain_bridges" => system.domain_bridges.as_ref().map(Vec::len),
        "global_parameters" => encode(&system.global_parameters),
        "debug_level" => encode(&system.debug_level),
        "debug_reads" => encode(&system.debug_reads),
    }
}

fn modes(files: &mut Files, request: &Value) -> EeResult<Value> {
    let system = files.system(field(request, "system"))?;
    let selected = select_modes(&system).map(|(names, default)| vlist![encode(&Value::List(names)), encode(&default)]);
    let configs = mode_configurations(&system).map(|configs| Value::List(configs.iter().map(dump_system).collect()));
    let applied = field(request, "apply").items().iter().map(|name| {
        let config = apply_mode_configuration(&system, &decode(name));
        outcome(config.map(|config| dump_system(&config)).map_err(EeError::from))
    });
    Ok(vmap! {
        "select" => outcome(selected.map_err(EeError::from)),
        "configs" => outcome(configs.map_err(EeError::from)),
        "apply" => Value::List(applied.collect()),
    })
}

fn system_side(files: &mut Files, request: &Value) -> EeResult<Value> {
    let system = files.system(field(request, "system"))?;
    let given = files.mode_configs(request, &system)?;
    let given: Option<Vec<&SystemConfig>> = given.as_ref().map(|configs| configs.iter().collect());
    let given = given.as_deref();
    let units = system_units(&system, given).map(|units| {
        let units = units.iter().map(|(unit, kind)| vlist![unit.as_str(), kind.as_str()]);
        Value::List(units.collect())
    });
    let requirements = system_requirements(&system);
    let requirements = requirements
        .iter()
        .map(|(unit, required)| vlist![unit.as_str(), encode(&Value::List(required.clone()))]);
    let components = component_units(&system, given).map(|units| {
        let units = units
            .iter()
            .map(|(component, units)| vlist![text_or_null(component), units.clone()]);
        Value::List(units.collect())
    });
    let pairs = cross_unit_pairs(&system, given).map(|pairs| {
        let pairs = pairs
            .iter()
            .map(|(first, second)| vlist![first.as_str(), second.as_str()]);
        Value::List(pairs.collect())
    });
    let resolved;
    let mode_configs: Vec<&SystemConfig> = match given {
        Some(given) => given.to_vec(),
        None => {
            resolved = mode_configurations(&system)?;
            resolved.iter().collect()
        }
    };
    let holders = field(request, "nodes").items().iter().map(|node| {
        let holder = node_component(&mode_configs, node.as_str().unwrap_or_default());
        outcome(holder.map(|component| text_or_null(&component)))
    });
    Ok(vmap! {
        "system_units" => outcome(units),
        "system_requirements" => Value::List(requirements.collect()),
        "component_units" => outcome(components),
        "cross_unit_pairs" => outcome(pairs),
        "node_component" => Value::List(holders.collect()),
    })
}

fn flows(request: &Value) -> EeResult<Value> {
    let flows = topic_flows(&decoded(request, "structure"))?;
    let flows = flows.iter().map(|((first, second), topics)| {
        vlist![
            vlist![encode(first), encode(second)],
            encode(&Value::List(topics.clone()))
        ]
    });
    Ok(Value::List(flows.collect()))
}

fn arguments(request: &Value) -> EeResult<Value> {
    let arguments = peripheral_arguments(&decoded(request, "peripherals"))?;
    let arguments = arguments.iter().map(|argument| {
        vmap! {
            "argument" => argument.argument.as_str(),
            "peripheral" => argument.peripheral.as_str(),
            "nodes" => argument.nodes.clone(),
            "parameter" => argument.parameter.as_str(),
            "value" => encode(&argument.value),
        }
    });
    Ok(Value::List(arguments.collect()))
}

fn bitrate(request: &Value) -> Value {
    match parse_bitrate(&decoded(request, "value")) {
        Ok(rate) => vmap! {"ok" => rate},
        Err(error) => {
            let class = match error {
                QuantityError::Index => "IndexError",
                QuantityError::Value(_) => "ValueError",
                QuantityError::Overflow(_) => "OverflowError",
                QuantityError::Range(_) => "outside 64 bits",
            };
            vmap! {"error" => vmap! {"class" => class, "message" => error.to_string()}}
        }
    }
}

fn records(records: &[Record]) -> Value {
    let kept = records.iter().filter(|record| LOGGERS.contains(&record.logger));
    Value::List(
        kept.map(|record| vlist![record.level.name(), record.logger, record.message.clone()])
            .collect(),
    )
}

fn answer(files: &mut Files, request: &Value) -> Value {
    let work = || match text(request, "op").as_str() {
        "resolve" => outcome(resolve(files, request)),
        "modes" => outcome(modes(files, request)),
        "system_side" => outcome(system_side(files, request)),
        "topic_flows" => outcome(flows(request)),
        "peripheral_arguments" => outcome(arguments(request)),
        "peripheral_argument" => {
            vmap! {"ok" => peripheral_argument(&text(request, "peripheral"), &text(request, "parameter"))}
        }
        "peripheral_nodes" => vmap! {"ok" => peripheral_nodes(&decoded(request, "peripheral"))},
        "parse_bitrate" => bitrate(request),
        other => vmap! {"bad" => format!("unknown op: {other}")},
    };
    let (mut answer, logged) = log::capture(work);
    if let Some(answer) = answer.as_map_mut() {
        answer.insert("logs", records(&logged));
        answer.insert("id", field(request, "id").clone());
    }
    answer
}

fn main() {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    let mut files = Files::default();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let answer = match json::loads(&line) {
            // A panic is answered as one: the probe goes on, and the driver counts it as a fault of the port.
            Ok(request) => catch_unwind(AssertUnwindSafe(|| answer(&mut files, &request))).unwrap_or_else(|panic| {
                let message = panic.downcast_ref::<String>().cloned();
                let message = message.or_else(|| panic.downcast_ref::<&str>().map(|text| text.to_string()));
                vmap! {"panic" => message.unwrap_or_default(), "id" => field(&request, "id").clone()}
            }),
            Err(error) => vmap! {"bad" => error},
        };
        let _ = writeln!(out, "{}", json::dumps(&answer, JsonStyle::Compact));
        let _ = out.flush();
    }
}
