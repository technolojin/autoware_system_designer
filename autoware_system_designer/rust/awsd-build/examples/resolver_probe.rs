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

//! Differential probe of the parameter resolver, the parameter file reader, the launch parameters and the
//! compute unit rules: one JSON request a line on stdin, one JSON answer a line on stdout.

use std::io::{BufRead, Write};
use std::path::PathBuf;

use awsd_base::json::{self, JsonStyle};
use awsd_base::log::{self, Record};
use awsd_base::{pyfmt, vlist, vmap, Error, Map, Mark, Result, SourceLocation, SourceMap, Value};
use awsd_build::builder::compute_units;
use awsd_build::builder::parameters::launch_parameters::{
    has_launch_time_substitution, has_substitution, LaunchParameters,
};
use awsd_build::builder::parameters::param_file::{
    existing_parameter_file, flatten_parameters, node_parameter_sections, wildcard_parameters,
};
use awsd_build::builder::parameters::parameter_resolver::{evaluate_safe_expression, ParameterResolver};
use awsd_model::model::config::{CommunicationDomain, Component, ComputeUnit, ConfigCommon, SystemConfig};
use awsd_model::model::parameters::{Parameter, ParameterFile, ParameterType};
use awsd_model::parser::yaml_parser::yaml_parser;
use awsd_model::registry::config_registry::{ConfigRegistry, RegistryOptions};
use indexmap::IndexMap;

/// A value as JSON carries it: a float as its `repr`, a mapping with a key that is no text as its pairs.
fn encode(value: &Value) -> Value {
    match value {
        Value::Float(number) => vmap! {"$float" => pyfmt::float_repr(*number)},
        Value::List(items) => Value::List(items.iter().map(encode).collect()),
        Value::Map(map) if map.keys().all(Value::is_str) && !map.contains_key("$float") => {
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

fn pairs(map: &Map) -> Value {
    Value::List(
        map.iter()
            .map(|(key, item)| vlist![encode(key), encode(item)])
            .collect(),
    )
}

fn records(records: &[Record]) -> Value {
    Value::List(
        records
            .iter()
            .map(|record| vlist![record.level.name(), record.logger, record.message.clone()])
            .collect(),
    )
}

fn failure(error: &Error) -> Value {
    vlist![format!("{:?}", error.kind), error.message.clone()]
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

fn list<'a>(request: &'a Value, key: &str) -> &'a [Value] {
    field(request, key).as_list().map_or(&[], Vec::as_slice)
}

fn source(value: &Value) -> Option<SourceLocation> {
    value.as_map()?;
    Some(SourceLocation {
        file_path: optional_text(value, "file").map(PathBuf::from),
        yaml_path: optional_text(value, "path"),
        line: field(value, "line").as_i64().map(|line| line as u32),
        column: field(value, "column").as_i64().map(|column| column as u32),
    })
}

fn eval(request: &Value) -> Value {
    match evaluate_safe_expression(&text(request, "e")) {
        Ok(value) => {
            let rendered = |result: std::result::Result<String, _>| match result {
                Ok(text) => Value::Str(text),
                Err(_) => Value::Null,
            };
            vmap! {"t" => value.type_name(), "s" => rendered(value.to_str()), "r" => rendered(value.repr())}
        }
        Err(error) => vmap! {"x" => error.class, "m" => error.message},
    }
}

fn string_map(value: &Value) -> IndexMap<String, String> {
    let mut entries = IndexMap::new();
    if let Some(map) = value.as_map() {
        for (key, item) in map.iter() {
            entries.insert(key.py_str(), item.py_str());
        }
    }
    entries
}

fn text_pairs(map: &IndexMap<String, String>) -> Value {
    Value::List(
        map.iter()
            .map(|(key, item)| vlist![key.clone(), item.clone()])
            .collect(),
    )
}

fn resolver_state(resolver: &ParameterResolver) -> Value {
    let variables = resolver
        .variable_map()
        .iter()
        .map(|(key, item)| vlist![encode(key), item.clone()])
        .collect();
    let mut arguments = resolver.argument_names();
    arguments.sort();
    let undefined = resolver
        .undefined_variables()
        .iter()
        .map(|(name, locations)| vlist![name.clone(), Value::List(locations.iter().map(Value::from).collect())])
        .collect();
    vmap! {
        "variables" => Value::List(variables),
        "arguments" => Value::List(arguments.into_iter().map(Value::from).collect()),
        "undefined" => Value::List(undefined),
        "commands" => text_pairs(&resolver.command_uses()),
        "packages" => text_pairs(resolver.package_paths()),
    }
}

fn resolver_step(resolvers: &mut Vec<ParameterResolver>, step: &Value) -> Result<Value> {
    let on = field(step, "on").as_i64().unwrap_or(0) as usize;
    let location = source(field(step, "src"));
    let resolver = &resolvers[on];
    Ok(match text(step, "do").as_str() {
        "declare" => {
            let names: Vec<String> = list(step, "names").iter().map(Value::py_str).collect();
            resolver.declare_arguments(&names);
            Value::Null
        }
        "resolve_string" => Value::Str(resolver.resolve_string(&text(step, "s"), location.as_ref())),
        "resolve_path" => Value::Str(resolver.resolve_parameter_file_path(&text(step, "s"), location.as_ref())),
        "resolve_value" => encode(&resolver.resolve_parameter_value(&decode(field(step, "v")), location.as_ref())),
        "load_vars" => {
            resolver.load_system_variables(&decode(field(step, "v")))?;
            Value::Null
        }
        "load_files" => Value::List(
            resolver
                .load_system_variable_files(&decode(field(step, "v")))?
                .into_iter()
                .map(Value::from)
                .collect(),
        ),
        "set" => {
            resolver.set_variable(text(step, "name"), text(step, "value"));
            Value::Null
        }
        "copy" => {
            let copy = resolver.copy();
            resolvers.push(copy);
            Value::Null
        }
        other => Value::Str(format!("unknown step: {other}")),
    })
}

fn resolver(request: &Value) -> Value {
    let env = string_map(field(request, "env"));
    for name in list(request, "unset") {
        std::env::remove_var(name.py_str());
    }
    for (name, value) in &env {
        std::env::set_var(name, value);
    }
    let packages = string_map(field(request, "package_paths"));
    let (made, log) = log::capture(|| ParameterResolver::new(&decode(field(request, "variables")), &packages));
    let answer = match made {
        Err(error) => vmap! {"err" => failure(&error), "log" => records(&log)},
        Ok(first) => {
            let mut resolvers = vec![first];
            let mut steps = Vec::new();
            for step in list(request, "steps") {
                let (result, log) = log::capture(|| resolver_step(&mut resolvers, step));
                steps.push(match result {
                    Ok(out) => vmap! {"out" => out, "log" => records(&log)},
                    Err(error) => vmap! {"err" => failure(&error), "log" => records(&log)},
                });
            }
            vmap! {
                "log" => records(&log),
                "steps" => Value::List(steps),
                "final" => Value::List(resolvers.iter().map(resolver_state).collect()),
            }
        }
    };
    for name in env.keys() {
        std::env::remove_var(name);
    }
    answer
}

fn params(request: &Value) -> Value {
    let data = match request.get("path") {
        Some(path) => match yaml_parser().load_config(&path.py_str()) {
            Ok(data) => data,
            Err(_) => return vmap! {"load" => false},
        },
        None => decode(field(request, "data")),
    };
    let prefix = text(request, "prefix");
    let separator = optional_text(request, "separator").unwrap_or_else(|| ".".to_string());
    let wildcard = wildcard_parameters(&data);
    let sections = node_parameter_sections(&data);
    vmap! {
        "wild" => wildcard.map_or(Value::Null, |map| encode(&Value::Map(map.clone()))),
        "wild_flat" => wildcard.map_or(Value::Null, |map| pairs(&flatten_parameters(map, "", "."))),
        "sections" => Value::List(sections.iter().map(|map| pairs(&flatten_parameters(map, "", "."))).collect()),
        "prefixed" => Value::List(
            sections
                .iter()
                .map(|map| pairs(&flatten_parameters(map, &prefix, &separator)))
                .collect(),
        ),
        "whole" => data.as_map().map_or(Value::Null, |map| pairs(&flatten_parameters(map, &prefix, &separator))),
    }
}

fn existing(request: &Value) -> Value {
    let options = RegistryOptions {
        package_paths: string_map(field(request, "package_paths")),
        package_source_paths: string_map(field(request, "package_source_paths")),
        ..Default::default()
    };
    let registry = match ConfigRegistry::new(&[], options) {
        Ok(registry) => registry,
        Err(error) => return vmap! {"err" => failure(&error)},
    };
    let found = |path: Option<String>| path.map_or(Value::Null, Value::from);
    Value::List(
        list(request, "paths")
            .iter()
            .map(|path| {
                let path = path.py_str();
                vlist![
                    found(existing_parameter_file(&path, Some(&registry))),
                    found(existing_parameter_file(&path, None))
                ]
            })
            .collect(),
    )
}

fn parameter_type(name: &str) -> ParameterType {
    ParameterType::ALL
        .into_iter()
        .find(|member| member.name() == name)
        .unwrap_or(ParameterType::Default)
}

/// The reads of a parameter manager, given by the request.
struct Launch {
    parameters: Vec<Parameter>,
    files: Vec<ParameterFile>,
    resolver: Option<ParameterResolver>,
    package: Option<String>,
}

impl LaunchParameters for Launch {
    fn parameter_list(&self) -> &[Parameter] {
        &self.parameters
    }

    fn parameter_file_list(&self) -> &[ParameterFile] {
        &self.files
    }

    fn parameter_resolver(&self) -> Option<&ParameterResolver> {
        self.resolver.as_ref()
    }

    fn get_package_name(&self) -> Option<String> {
        self.package.clone()
    }

    fn resolve_parameter_file_path(&self, path: &str, package_name: Option<&str>, is_override: bool) -> Result<String> {
        if path == "!fail" {
            return Err(Error::parameter_configuration(format!(
                "path is None. package_name: {}, override: {is_override}",
                package_name.unwrap_or("None")
            )));
        }
        Ok(match &self.resolver {
            Some(resolver) => resolver.resolve_string(path, None),
            None => path.to_string(),
        })
    }
}

fn launch(request: &Value) -> Value {
    let parameters = list(request, "parameters")
        .iter()
        .map(|entry| {
            let mut parameter = Parameter::new(text(entry, "name"), Value::Null, &Value::Null);
            parameter.value = decode(field(entry, "value"));
            parameter.data_type = optional_text(entry, "type");
            parameter.allow_substs = field(entry, "allow_substs").truthy();
            parameter.parameter_type = parameter_type(&text(entry, "parameter_type"));
            parameter
        })
        .collect();
    let files = list(request, "files")
        .iter()
        .map(|entry| {
            let mut file = ParameterFile::new(text(entry, "name"), text(entry, "path"));
            file.allow_substs = field(entry, "allow_substs").truthy();
            file.is_override = field(entry, "is_override").truthy();
            file.parameter_type = parameter_type(&text(entry, "parameter_type"));
            file
        })
        .collect();
    let resolver = match request.get("package_paths") {
        Some(Value::Map(_)) => ParameterResolver::new(
            &decode(field(request, "variables")),
            &string_map(field(request, "package_paths")),
        )
        .ok(),
        _ => None,
    };
    let manager = Launch {
        parameters,
        files,
        resolver,
        package: optional_text(request, "package"),
    };
    let known = manager.resolver.as_ref().map(ParameterResolver::package_paths);
    let (answer, log) = log::capture(|| {
        let outcome = |result: Result<Vec<Value>>| match result {
            Ok(entries) => Value::List(entries.iter().map(encode).collect()),
            Err(error) => vmap! {"err" => failure(&error)},
        };
        let paths = list(request, "paths")
            .iter()
            .map(|path| {
                let path = path.as_str();
                vlist![
                    has_substitution(path),
                    has_launch_time_substitution(path, None),
                    has_launch_time_substitution(path, known),
                    manager.is_launch_time_path(path)
                ]
            })
            .collect();
        vmap! {
            "values" => outcome(Ok(manager.get_parameters_for_launch())),
            "files" => outcome(manager.get_parameter_files_for_launch()),
            "launch_time" => outcome(manager.get_launch_time_parameter_files()),
            "paths" => Value::List(paths),
        }
    });
    let mut log: Vec<Value> = records(&log).as_list().cloned().unwrap_or_default();
    // The lines of the omitted names come in the order of a Python set.
    log.sort_by_key(|record| json::dumps(record, JsonStyle::Compact));
    vmap! {"out" => answer, "log" => Value::List(log)}
}

fn system_config(request: &Value) -> Result<SystemConfig> {
    let entries = |key: &str| {
        request
            .get(key)
            .filter(|value| !value.is_null())
            .and_then(Value::as_list)
    };
    let mut common = ConfigCommon::new("probe", "probe.system", "system", Value::Null, &text(request, "file"));
    if let Some(marks) = field(request, "source_map").as_map() {
        let mut source_map = SourceMap::new();
        for (pointer, mark) in marks.iter() {
            source_map.insert(
                pointer.py_str(),
                Mark {
                    line: field(mark, "line").as_i64().unwrap_or(0) as u32,
                    column: field(mark, "column").as_i64().unwrap_or(0) as u32,
                },
            );
        }
        common.source_map = Some(source_map);
    }
    let mut config = SystemConfig {
        common,
        ..Default::default()
    };
    if let Some(domains) = entries("domains") {
        let domains: Result<Vec<_>> = domains.iter().map(CommunicationDomain::from_dict).collect();
        config.communication_domains = Some(domains?);
    }
    if let Some(units) = entries("units") {
        let units: Result<Vec<_>> = units.iter().map(ComputeUnit::from_dict).collect();
        config.compute_units = Some(units?);
    }
    if let Some(components) = entries("components") {
        let components: Result<Vec<_>> = components.iter().map(Component::from_dict).collect();
        config.components = Some(components?);
    }
    Ok(config)
}

fn check(result: Result<()>) -> Value {
    match result {
        Ok(()) => Value::Null,
        Err(error) => failure(&error),
    }
}

fn compute_unit_rules(request: &Value) -> Value {
    let mut configs = Vec::new();
    for system in list(request, "systems") {
        match system_config(system) {
            Ok(config) => configs.push(config),
            Err(_) => return vmap! {"model" => false},
        }
    }
    let mut systems = Vec::new();
    for config in &configs {
        let (answer, log) = log::capture(|| {
            let mut placed = config.clone();
            let defaulted = compute_units::apply_default_communication_domain(&mut placed);
            compute_units::warn_default_communication_domains(&defaulted);
            vmap! {
                "names" => Value::List(
                    compute_units::compute_unit_names(config).into_iter().map(Value::from).collect()
                ),
                "records" => Value::List(compute_units::compute_unit_records(config, true)),
                "plain" => Value::List(compute_units::compute_unit_records(config, false)),
                "domains" => Value::List(compute_units::communication_domain_records(config)),
                "default" => compute_units::default_communication_domain(config).map_or(Value::Null, Value::from),
                "check_domains" => check(compute_units::check_communication_domains(config)),
                "check_units" => check(compute_units::check_component_compute_units(config)),
                "defaulted" => Value::List(
                    defaulted.iter().map(|(unit, domain)| vlist![unit.clone(), domain.clone()]).collect()
                ),
                "placed" => Value::List(compute_units::declared_records(placed.compute_units.as_deref())),
                "placed_check" => check(compute_units::check_communication_domains(&placed)),
            }
        });
        systems.push(vmap! {"out" => answer, "log" => records(&log)});
    }
    vmap! {
        "systems" => Value::List(systems),
        "deployment" => Value::List(compute_units::deployment_compute_unit_records(configs.iter())),
    }
}

fn main() {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let answer = match json::loads(&line) {
            Ok(request) => match text(&request, "op").as_str() {
                "eval" => eval(&request),
                "resolver" => resolver(&request),
                "params" => params(&request),
                "existing" => existing(&request),
                "launch" => launch(&request),
                "compute_units" => compute_unit_rules(&request),
                other => vmap! {"bad" => format!("unknown op: {other}")},
            },
            Err(error) => vmap! {"bad" => error},
        };
        let _ = writeln!(out, "{}", json::dumps(&answer, JsonStyle::Compact));
    }
    let _ = out.flush();
}
