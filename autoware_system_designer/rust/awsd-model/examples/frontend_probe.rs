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

//! Print what the front end of a deployment build reads, as one JSON document.
//!
//! The arguments are those of `deployment_process.py`: `<target> <manifest_dir> <output_dir> [workspace.yaml]
//! [--package <name>]`. The document holds the workspace manifest, the build target, every entry of the registry
//! in its order with every field of its configurations, the system the builder would start from, the result of
//! looking every entity up by its bare and package-qualified names, the log records and the error of a failure.
//! `--parse <design file>` prints the configuration of one design file instead, `--subsystem <file>` the one of
//! a subsystem file, `--registry <file[=package]>...` the registry of the given design files, and `--node-design
//! <node file> <design file>...` the node read on its own with the design files as those of its package, or as
//! those of the workspace after `--workspace`.

#[path = "../tests/common/front_end.rs"]
mod front_end;

use std::rc::Rc;

use awsd_base::json::{self, JsonStyle};
use awsd_base::log::{self, Level};
use awsd_base::{pyfmt, vlist, vmap, Error, ErrorKind, Map, Result, SourceMap, Value};
use awsd_model::common::deployment_config::DeploymentConfig;
use awsd_model::model::config::{
    BridgeRename, CommunicationDomain, Component, ComputeUnit, Config, ConfigCommon, DomainBridge, RemapEntry,
};
use awsd_model::model::domain::{ParameterFileDefinition, ParameterValueDefinition, PortDefinition};
use awsd_model::parser::data_parser::ConfigParser;
use awsd_model::registry::config_registry::{
    format_duplicate_report, format_mismatch_hint, ConfigRegistry, RegistryOptions,
};
use awsd_model::registry::node_design::{load_node_design, NodeDesignError};
use awsd_model::subsystem::reader::{parse_subsystem, SubsystemConfig, SubsystemPort};
use awsd_model::subsystem::system::subsystem_record;
use awsd_model::workspace::manifest::WorkspaceManifest;
use awsd_model::workspace::target::BuildTarget;
use indexmap::IndexMap;

use front_end::FrontEnd;

/// A value with what JSON cannot hold written apart: a float by its text, a mapping with a key that is no text
/// as the list of its entries.
fn encode(value: &Value) -> Value {
    match value {
        Value::Float(number) => vmap! {"$float" => pyfmt::float_repr(*number)},
        Value::List(items) => Value::List(items.iter().map(encode).collect()),
        Value::Map(map) if map.keys().all(Value::is_str) => {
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

fn text(value: &Option<String>) -> Value {
    value.as_deref().map_or(Value::Null, Value::from)
}

fn texts<T: AsRef<str>>(values: &[T]) -> Value {
    Value::List(values.iter().map(|value| Value::from(value.as_ref())).collect())
}

fn text_map(values: &IndexMap<String, String>) -> Value {
    Value::List(
        values
            .iter()
            .map(|(key, value)| vlist![key.as_str(), value.as_str()])
            .collect(),
    )
}

fn list<T>(items: &[T], dump: fn(&T) -> Value) -> Value {
    Value::List(items.iter().map(dump).collect())
}

fn optional_list<T>(items: &Option<Vec<T>>, dump: fn(&T) -> Value) -> Value {
    items.as_ref().map_or(Value::Null, |items| list(items, dump))
}

fn source_map(source_map: &Option<SourceMap>) -> Value {
    let Some(source_map) = source_map else {
        return Value::Null;
    };
    let mut entries: Vec<(&String, i64, i64)> = source_map
        .iter()
        .map(|(path, mark)| (path, i64::from(mark.line), i64::from(mark.column)))
        .collect();
    entries.sort();
    Value::List(
        entries
            .into_iter()
            .map(|(path, line, column)| vlist![path.as_str(), line, column])
            .collect(),
    )
}

fn port(port: &PortDefinition) -> Value {
    vmap! {
        "name" => port.name.as_str(),
        "port_role" => port.port_role.as_str(),
        "message_type" => text(&port.message_type),
        "remap_target" => text(&port.remap_target),
        "global_topic" => text(&port.global_topic),
        "topic" => text(&port.topic),
        "debug" => port.debug,
        "qos" => encode(&port.qos),
    }
}

fn param_file(file: &ParameterFileDefinition) -> Value {
    vmap! {"name" => file.name.as_str(), "path" => file.path.as_str(), "allow_substs" => file.allow_substs}
}

fn param_value(value: &ParameterValueDefinition) -> Value {
    vmap! {"name" => value.name.as_str(), "value" => encode(&value.value), "type" => text(&value.r#type)}
}

fn component(component: &Component) -> Value {
    vmap! {
        "name" => text(&component.name),
        "entity" => text(&component.entity),
        "path" => encode(&component.path),
        "compute_unit" => text(&component.compute_unit),
        "parameter_sets" => texts(&component.parameter_sets),
        "debug" => component.debug,
    }
}

fn compute_unit(unit: &ComputeUnit) -> Value {
    vmap! {
        "name" => unit.name.as_str(),
        "kind" => unit.kind.as_str(),
        "description" => unit.description.as_str(),
        "requires" => encode(&Value::List(unit.requires.clone())),
        "communication_domain" => text(&unit.communication_domain),
    }
}

fn communication_domain(domain: &CommunicationDomain) -> Value {
    vmap! {
        "name" => domain.name.as_str(),
        "description" => domain.description.as_str(),
        "id" => domain.id.map_or(Value::Null, Value::Int),
        "prefix" => text(&domain.prefix),
    }
}

fn bridge_rename(rename: &BridgeRename) -> Value {
    vmap! {
        "origin" => rename.origin.as_str(),
        "name" => rename.name.as_str(),
        "far_name" => rename.far_name.as_str(),
    }
}

fn domain_bridge(bridge: &DomainBridge) -> Value {
    vmap! {
        "name" => bridge.name.as_str(),
        "type" => bridge.r#type.as_str(),
        "compute_unit" => bridge.compute_unit.as_str(),
        "domains" => texts(&bridge.domains),
        "shared_names" => texts(&bridge.shared_names),
        "renames" => list(&bridge.renames, bridge_rename),
    }
}

fn remap(remap: &RemapEntry) -> Value {
    vmap! {"source" => remap.source.as_str(), "topic" => remap.topic.as_str()}
}

fn common(data: &mut Map, common: &ConfigCommon) {
    data.insert("name", common.name.as_str());
    data.insert("full_name", common.full_name.as_str());
    data.insert("entity_type", common.entity_type.as_str());
    data.insert("config", encode(&common.config));
    data.insert("file_path", common.file_path.to_string_lossy().into_owned());
    data.insert("source_map", source_map(&common.source_map));
    data.insert("package", text(&common.package));
    data.insert("sub_type", text(&common.sub_type));
    let reference_packages = common
        .reference_packages
        .iter()
        .map(|(field, packages)| {
            let packages = packages
                .iter()
                .map(|(key, package)| vlist![key.py_repr(), package.as_str()])
                .collect();
            vlist![field.as_str(), Value::List(packages)]
        })
        .collect();
    data.insert("reference_packages", Value::List(reference_packages));
}

/// Every field of a configuration, under the names of the fields of the Python class.
fn config(config: &Config) -> Value {
    let mut data = Map::new();
    data.insert("$class", config.class_name());
    common(&mut data, config);
    match config {
        Config::Node(node) => {
            data.insert("base", text(&node.base));
            data.insert("package_name", text(&node.package_name));
            data.insert("package_provider", text(&node.package_provider));
            data.insert("package_resolution", text(&node.package_resolution));
            data.insert("launch", encode(&node.launch));
            data.insert("inputs", list(&node.inputs, port));
            data.insert("outputs", list(&node.outputs, port));
            data.insert("param_files", optional_list(&node.param_files, param_file));
            data.insert("param_values", optional_list(&node.param_values, param_value));
            data.insert("processes", encode(&node.processes));
            data.insert("debug", node.debug);
        }
        Config::Module(module) => {
            data.insert("base", text(&module.base));
            data.insert("instances", encode(&module.instances));
            data.insert("inputs", list(&module.inputs, port));
            data.insert("outputs", list(&module.outputs, port));
            data.insert("connections", encode(&module.connections));
        }
        Config::ParameterSet(set) => {
            data.insert("parameters", encode(&set.parameters));
            data.insert("local_variables", encode(&set.local_variables));
            data.insert("observations", encode(&set.observations));
        }
        Config::System(system) => {
            data.insert("base", text(&system.base));
            data.insert("arguments", encode(&system.arguments));
            data.insert("modes", encode(&system.modes));
            data.insert("mode_configs", encode(&system.mode_configs));
            data.insert("parameter_sets", encode(&system.parameter_sets));
            data.insert(
                "communication_domains",
                optional_list(&system.communication_domains, communication_domain),
            );
            data.insert("compute_units", optional_list(&system.compute_units, compute_unit));
            data.insert("domain_bridges", optional_list(&system.domain_bridges, domain_bridge));
            data.insert("peripherals", encode(&system.peripherals));
            data.insert("components", optional_list(&system.components, component));
            data.insert("connections", encode(&system.connections));
            data.insert("variables", encode(&system.variables));
            data.insert("variable_files", encode(&system.variable_files));
            data.insert("node_groups", encode(&system.node_groups));
            data.insert("remaps", optional_list(&system.remaps, remap));
            data.insert("inputs", optional_list(&system.inputs, port));
            data.insert("outputs", optional_list(&system.outputs, port));
            data.insert("global_parameters", encode(&system.global_parameters));
            data.insert("debug_level", encode(&system.debug_level));
            data.insert("debug_reads", encode(&system.debug_reads));
        }
        Config::EeArchitecture(architecture) => {
            data.insert("base", text(&architecture.base));
            data.insert("networks", encode(&architecture.networks));
            data.insert("devices", encode(&architecture.devices));
            data.insert("connections", encode(&architecture.connections));
            data.insert("time_sync", encode(&architecture.time_sync));
            data.insert("bindings", encode(&architecture.bindings));
            data.insert("main_environment", encode(&architecture.main_environment));
        }
        Config::Device(device) => {
            data.insert("role", encode(&device.role));
            data.insert("hardware", encode(&device.hardware));
            data.insert("interfaces", encode(&device.interfaces));
            data.insert("environments", encode(&device.environments));
            data.insert("parts", encode(&device.parts));
            data.insert("connections", encode(&device.connections));
        }
    }
    Value::Map(data)
}

fn subsystem_port(port: &SubsystemPort) -> Value {
    vmap! {
        "name" => port.name.as_str(),
        "topic" => port.topic.as_str(),
        "role" => port.role.as_str(),
        "debug_read" => text(&port.debug_read),
    }
}

fn subsystem(subsystem: &SubsystemConfig) -> Value {
    let arguments = subsystem
        .arguments
        .iter()
        .map(|argument| {
            vmap! {
                "name" => argument.name.as_str(),
                "default" => text(&argument.default),
                "description" => argument.description.as_str(),
            }
        })
        .collect();
    let system_launches = subsystem
        .system_launches
        .iter()
        .map(|launch| {
            let arguments = launch
                .arguments
                .iter()
                .map(|(name, value)| vlist![name.as_str(), value.as_str()])
                .collect();
            vmap! {
                "package" => launch.package.as_str(),
                "file" => launch.file.as_str(),
                "scoped" => launch.scoped,
                "arguments" => Value::List(arguments),
            }
        })
        .collect();
    vmap! {
        "name" => subsystem.name.as_str(),
        "file_path" => subsystem.file_path.to_string_lossy().into_owned(),
        "instance" => encode(&subsystem.instance),
        "arguments" => Value::List(arguments),
        "variables" => encode(&Value::List(subsystem.variables.clone())),
        "global_parameters" => encode(&subsystem.global_parameters),
        "debug_level" => text(&subsystem.debug_level),
        "inputs" => list(&subsystem.inputs, subsystem_port),
        "outputs" => list(&subsystem.outputs, subsystem_port),
        "system_launches" => Value::List(system_launches),
        "node_groups" => encode(&Value::List(subsystem.node_groups.clone())),
        "source_map" => source_map(&subsystem.source_map),
        "raw" => encode(&subsystem.raw),
        "$record" => encode(&subsystem_record(subsystem)),
    }
}

fn manifest(manifest: &WorkspaceManifest) -> Value {
    vmap! {
        "design_files" => texts(&manifest.design_files),
        "package_paths" => text_map(&manifest.package_paths),
        "package_source_paths" => text_map(&manifest.package_source_paths),
        "file_package_map" => text_map(&manifest.file_package_map),
        "workspace_root" => text(&manifest.workspace_root),
    }
}

fn target(target: &BuildTarget) -> Value {
    vmap! {
        "system_name" => target.system_name.as_str(),
        "deploy_list" => encode(&Value::List(target.deploy_list.clone())),
        "ee_architectures" => texts(&target.ee_architectures),
        "file_path" => text(&target.file_path),
        "subsystem" => target.subsystem.as_ref().map_or(Value::Null, subsystem),
    }
}

/// Name of the Python class of an error; one name for every error that is no error of the designer.
fn error_class(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::Validation => "ValidationError",
        ErrorKind::FormatVersion => "FormatVersionError",
        ErrorKind::NodeConfiguration => "NodeConfigurationError",
        ErrorKind::ModuleConfiguration => "ModuleConfigurationError",
        ErrorKind::ParameterConfiguration => "ParameterConfigurationError",
        ErrorKind::Deployment => "DeploymentError",
        ErrorKind::SystemDesigner => "SystemDesignerError",
        ErrorKind::Unexpected => "Unexpected",
    }
}

fn error(error: &Error) -> Value {
    let rendered = if error.is_designer_error() {
        error.render()
    } else {
        error.message.clone()
    };
    vmap! {"class" => error_class(error.kind), "message" => error.message.as_str(), "rendered" => rendered}
}

/// The entities of a registry in its order, every candidate with every field.
fn entities(registry: &ConfigRegistry) -> Value {
    let groups = registry
        .entities
        .iter()
        .map(|(full_name, group)| {
            let candidates = group.candidates.iter().map(|candidate| config(candidate)).collect();
            vmap! {
                "key" => full_name.as_str(),
                "full_name" => group.full_name.as_str(),
                "name" => group.name.as_str(),
                "entity_type" => group.entity_type.as_str(),
                "candidates" => Value::List(candidates),
            }
        })
        .collect();
    Value::List(groups)
}

fn lookup(registry: &ConfigRegistry, kind: &str, name: &str, referrer: Option<&str>) -> Result<Rc<Config>> {
    match kind {
        "node" => registry.get_node(name, referrer),
        "module" => registry.get_module(name, referrer),
        "parameter_set" => registry.get_parameter_set(name, referrer),
        "system" => registry.get_system(name, referrer),
        "ee_architecture" => registry.get_ee_architecture(name, referrer),
        "device" => registry.get_device(name),
        other => Err(Error::unexpected(format!("no lookup of {other}"))),
    }
}

/// Look every entity up: by its bare name, by its name qualified with each package declaring it, and by its
/// bare name from each of those packages. A result that is a candidate of the registry is given by its place.
fn lookups(registry: &ConfigRegistry) -> Value {
    let mut results = Vec::new();
    let mut resolved: Vec<Rc<Config>> = Vec::new();
    let groups: Vec<_> = registry.entities.values().cloned().collect();
    for group in groups {
        let kind = group.entity_type.as_str();
        let mut packages: Vec<&str> = Vec::new();
        for candidate in &group.candidates {
            if let Some(package) = candidate.package.as_deref().filter(|package| !package.is_empty()) {
                if !packages.contains(&package) {
                    packages.push(package);
                }
            }
        }
        let mut requests: Vec<(String, Option<&str>)> = vec![(group.name.clone(), None)];
        for package in &packages {
            requests.push((format!("{package}/{}", group.name), None));
        }
        if group.is_duplicated() {
            for package in &packages {
                requests.push((group.name.clone(), Some(package)));
            }
        }
        for (name, referrer) in requests {
            let result = match lookup(registry, kind, &name, referrer) {
                Err(failure) => vmap! {"error" => error(&failure)},
                Ok(found) => {
                    if let Some(place) = group
                        .candidates
                        .iter()
                        .position(|candidate| Rc::ptr_eq(candidate, &found))
                    {
                        vmap! {"candidate" => place}
                    } else if let Some(place) = resolved.iter().position(|known| Rc::ptr_eq(known, &found)) {
                        vmap! {"resolved_again" => place}
                    } else {
                        resolved.push(Rc::clone(&found));
                        vmap! {"resolved" => config(&found)}
                    }
                }
            };
            results.push(vlist![
                kind,
                name.as_str(),
                referrer.map_or(Value::Null, Value::from),
                result
            ]);
        }
    }
    Value::List(results)
}

/// What the registry tells after the lookups.
fn registry_state(registry: &ConfigRegistry) -> Value {
    let names = |groups: Vec<Rc<awsd_model::registry::config_registry::EntityGroup>>| {
        Value::List(
            groups
                .iter()
                .map(|group| Value::from(group.full_name.as_str()))
                .collect(),
        )
    };
    let used = registry
        .iter_used_configs()
        .iter()
        .map(|used| vlist![used.full_name.as_str(), used.file_path.to_string_lossy().into_owned()])
        .collect();
    let mut hints = Vec::new();
    let duplicates = registry.used_duplicates();
    if !duplicates.is_empty() {
        hints.push(Value::from(format!(
            "Note: {} duplicated entity name(s) are used by this deployment. This may have contributed to the \
             error:\n{}",
            duplicates.len(),
            format_duplicate_report(&duplicates)
        )));
    }
    if !registry.newer_version_files.is_empty() {
        hints.push(Value::from(format_mismatch_hint(&registry.newer_version_files)));
    }
    let mut package_names: Vec<&String> = Vec::new();
    for package in registry.file_package_map.values() {
        if !package_names.contains(&package) {
            package_names.push(package);
        }
    }
    let package_sources = package_names
        .iter()
        .map(|package| {
            vlist![
                package.as_str(),
                registry.get_package_path(package).map_or(Value::Null, Value::from),
                text(&registry.get_package_source_path(package))
            ]
        })
        .collect();
    let counterparts = registry
        .file_package_map
        .keys()
        .take(200)
        .map(|path| vlist![path.as_str(), text(&registry.source_counterpart(path))])
        .collect();
    let policy = registry.selection_policy();
    vmap! {
        "deployment_package_name" => text(&registry.deployment_package_name()),
        "anchor_dir" => text(&registry.anchor_dir()),
        "policy" => vlist![text(&policy.anchor_dir), text(&policy.preferred_package)],
        "strict" => registry.strict,
        "newer_version_files" => Value::List(
            registry
                .newer_version_files
                .iter()
                .map(|(path, version, supported)| vlist![path.as_str(), version.as_str(), supported.as_str()])
                .collect(),
        ),
        "used" => Value::List(used),
        "used_duplicates" => names(registry.used_duplicates()),
        "all_duplicates" => names(registry.all_duplicates()),
        "recorded_files" => texts(&registry.recorded_files()),
        "hints" => Value::List(hints),
        "package_sources" => Value::List(package_sources),
        "source_counterparts" => Value::List(counterparts),
    }
}

/// The arguments of `deployment_process.py`.
struct Arguments {
    positional: Vec<String>,
    package: Option<String>,
    parse: Option<String>,
    subsystem: Option<String>,
    registry: bool,
    node_design: bool,
    workspace: bool,
}

fn arguments() -> Arguments {
    let mut parsed = Arguments {
        positional: Vec::new(),
        package: None,
        parse: None,
        subsystem: None,
        registry: false,
        node_design: false,
        workspace: false,
    };
    let mut given = std::env::args().skip(1);
    while let Some(argument) = given.next() {
        match argument.as_str() {
            "--package" => parsed.package = given.next(),
            "--parse" => parsed.parse = given.next(),
            "--subsystem" => parsed.subsystem = given.next(),
            "--registry" => parsed.registry = true,
            "--node-design" => parsed.node_design = true,
            "--workspace" => parsed.workspace = true,
            _ => parsed.positional.push(argument),
        }
    }
    parsed
}

fn front_end_document(arguments: &Arguments) -> Map {
    let mut document = Map::new();
    let mut front_end = FrontEnd::default();
    let run = (|| {
        let [deployment_file, manifest_dir, output_root_dir, ..] = &arguments.positional[..] else {
            return Err(Error::unexpected(
                "usage: frontend_probe <target> <manifest_dir> <output_dir> [workspace.yaml] [--package <name>]",
            ));
        };
        let mut deploy_config = DeploymentConfig::from_env()?;
        deploy_config.deployment_file = deployment_file.clone();
        deploy_config.manifest_dir = manifest_dir.clone();
        deploy_config.output_root_dir = output_root_dir.clone();
        deploy_config.workspace_config =
            front_end::load_workspace_config(arguments.positional.get(3).map(String::as_str))?;
        deploy_config.deployment_package_name = arguments.package.clone().filter(|package| !package.is_empty());
        document.insert(
            "workspace_config",
            deploy_config
                .workspace_config
                .as_ref()
                .map_or(Value::Null, |entries| encode(&Value::List(entries.clone()))),
        );
        front_end::resolve_target(&mut front_end, &deploy_config)
    })();
    document.insert(
        "error",
        run.as_ref().err().map_or(Value::Null, |failure| error(failure)),
    );
    document.insert("manifest", front_end.manifest.as_ref().map_or(Value::Null, manifest));
    document.insert("target", front_end.target.as_ref().map_or(Value::Null, target));
    document.insert("system", front_end.system_config.as_deref().map_or(Value::Null, config));
    if let Some(registry) = &front_end.registry {
        document.insert("state", registry_state(registry));
        document.insert("entities", entities(registry));
        registry.start_recording_files();
        document.insert("lookups", lookups(registry));
        document.insert("state_after_lookups", registry_state(registry));
    }
    document
}

/// The registry of design files given as `file` or `file=package`.
fn registry_document(arguments: &Arguments) -> Map {
    let mut document = Map::new();
    let mut files = Vec::new();
    let mut file_package_map = IndexMap::new();
    for argument in &arguments.positional {
        match argument.split_once('=') {
            Some((file, package)) => {
                files.push(file.to_string());
                file_package_map.insert(file.to_string(), package.to_string());
            }
            None => files.push(argument.clone()),
        }
    }
    let options = RegistryOptions {
        file_package_map,
        ..Default::default()
    };
    match ConfigRegistry::new(&files, options) {
        Err(failure) => {
            document.insert("error", error(&failure));
        }
        Ok(registry) => {
            registry.set_deployment_package_name(arguments.package.clone());
            document.insert("state", registry_state(&registry));
            document.insert("entities", entities(&registry));
            registry.start_recording_files();
            document.insert("lookups", lookups(&registry));
            document.insert("state_after_lookups", registry_state(&registry));
        }
    }
    document
}

fn main() {
    log::configure(Level::Debug, Level::Error);
    let arguments = arguments();
    let (mut document, records) = log::capture(|| {
        let mut document = Map::new();
        if let Some(path) = &arguments.parse {
            match ConfigParser::default().parse_entity_file(path) {
                Ok(parsed) => document.insert("config", config(&parsed)),
                Err(failure) => document.insert("error", error(&failure)),
            };
        } else if let Some(path) = &arguments.subsystem {
            match parse_subsystem(path) {
                Ok(parsed) => document.insert("subsystem", subsystem(&parsed)),
                Err(failure) => document.insert("error", error(&failure)),
            };
        } else if arguments.node_design {
            let files: Vec<String> = arguments.positional.iter().skip(1).cloned().collect();
            let workspace_files = || files.clone();
            let node_file = arguments.positional.first().map(String::as_str).unwrap_or_default();
            let loaded = if arguments.workspace {
                load_node_design(node_file, &[], Some(&workspace_files))
            } else {
                load_node_design(node_file, &files, None)
            };
            match loaded {
                Ok(node) => document.insert("config", config(&node)),
                Err(NodeDesignError::BaseNotFound(failure)) => {
                    document.insert("base_not_found", true);
                    let mut described = error(&failure);
                    if let Value::Map(described) = &mut described {
                        described.insert("class", "BaseNotFoundError");
                    }
                    document.insert("error", described)
                }
                Err(NodeDesignError::Other(failure)) => document.insert("error", error(&failure)),
            };
        } else if arguments.registry {
            document = registry_document(&arguments);
        } else {
            document = front_end_document(&arguments);
        }
        document
    });
    let logs = records
        .iter()
        .map(|record| vlist![record.logger, record.level.name(), record.message.as_str()])
        .collect();
    document.insert("logs", Value::List(logs));
    log::print_out(json::dumps(&Value::Map(document), JsonStyle::Compact));
}
