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

//! Runs one generation step for comparison with the Python generators; `save_artifacts_manifest` and
//! `resave_system_structures` (each structure file read and written again) are steps as well.
//!
//! Reads one JSON object from standard input, `{"function": name, "artifacts": {...}}`, where the artifacts hold
//! the manifest fields (`manifest`), the output root and system name, and what only a build holds
//! (`workspace_root`, `read_files`, `component_subsystem_files`, `subsystem_config`, and `package_dirs` as the
//! share and source directory of each package in turn); with `from_manifest` they are read from the manifest of
//! the output root instead. The first argument is a directory the probe may write to. Writes
//! `{"result": value, "error": [kind, message] or null, "logs": [[logger, level, message], ...]}`.

use std::io::Read;
use std::path::PathBuf;
use std::rc::Rc;

use indexmap::IndexMap;

use awsd_base::json::{self, JsonStyle};
use awsd_base::paths::export_path;
use awsd_base::{vmap, Error, Map, Result, Value};
use awsd_export::artifacts::{load_build_artifacts, save_artifacts_manifest, BuildArtifacts};
use awsd_export::common::export_layout::ExportLayout;
use awsd_export::structure::json_io::{load_system_structure, save_system_structure};
use awsd_generate::generator::pipeline;
use awsd_model::model::export_schema::SCHEMA_VERSION;
use awsd_model::registry::config_registry::{ConfigRegistry, RegistryOptions};
use awsd_model::subsystem::reader::{SubsystemArgument, SubsystemConfig, SubsystemPort, SubsystemSystemLaunch};
use awsd_model::subsystem::system::ComponentSubsystemFiles;

fn text(record: &Value, key: &str) -> String {
    record.get_str(key).unwrap_or_default().to_string()
}

fn optional_text(record: &Value, key: &str) -> Option<String> {
    record.get_str(key).map(str::to_string)
}

fn list<'a>(record: &'a Value, key: &str) -> &'a [Value] {
    record.get(key).map_or(&[][..], Value::items)
}

fn mapping(record: &Value, key: &str) -> Map {
    record.get(key).and_then(Value::as_map).cloned().unwrap_or_default()
}

fn subsystem_ports(record: &Value, key: &str) -> Vec<SubsystemPort> {
    list(record, key)
        .iter()
        .map(|port| SubsystemPort {
            name: text(port, "name"),
            topic: text(port, "topic"),
            role: text(port, "role"),
            debug_read: optional_text(port, "debug_read"),
        })
        .collect()
}

fn subsystem_config(record: &Value) -> SubsystemConfig {
    SubsystemConfig {
        name: text(record, "name"),
        file_path: PathBuf::from(text(record, "file_path")),
        instance: record.get("instance").cloned().unwrap_or(Value::Null),
        arguments: list(record, "arguments")
            .iter()
            .map(|argument| SubsystemArgument {
                name: text(argument, "name"),
                default: optional_text(argument, "default"),
                description: text(argument, "description"),
            })
            .collect(),
        variables: list(record, "variables").to_vec(),
        global_parameters: record.get("global_parameters").cloned().unwrap_or(Value::Null),
        debug_level: optional_text(record, "debug_level"),
        inputs: subsystem_ports(record, "inputs"),
        outputs: subsystem_ports(record, "outputs"),
        system_launches: list(record, "system_launches")
            .iter()
            .map(|launch| SubsystemSystemLaunch {
                package: text(launch, "package"),
                file: text(launch, "file"),
                scoped: launch.get("scoped").is_some_and(Value::truthy),
                arguments: list(launch, "arguments")
                    .iter()
                    .map(|pair| match pair.items() {
                        [name, value] => (name.py_str(), value.py_str()),
                        _ => (String::new(), String::new()),
                    })
                    .collect(),
            })
            .collect(),
        node_groups: list(record, "node_groups").to_vec(),
        source_map: None,
        raw: record.get("raw").cloned().unwrap_or(Value::Null),
    }
}

/// A registry that knows the package directories of the record and no entity.
fn registry(package_dirs: &[Value]) -> Result<ConfigRegistry> {
    let mut options = RegistryOptions::default();
    for pair in package_dirs.chunks(2) {
        let [share, source] = pair else { continue };
        let name = share.items().get(1).map(Value::py_str).unwrap_or_default();
        let share_dir = share.items().first().map(Value::py_str).unwrap_or_default();
        options.package_paths.insert(name.clone(), share_dir);
        if let Some(Value::Str(source_dir)) = source.items().first() {
            options.package_source_paths.insert(name, source_dir.clone());
        }
    }
    ConfigRegistry::new(&[], options)
}

fn artifacts(record: &Value, scratch: &str) -> Result<BuildArtifacts> {
    let system_name = text(record, "system_name");
    if record.get("from_manifest").is_some_and(Value::truthy) {
        return load_build_artifacts(&text(record, "output_root_dir"), &system_name);
    }
    let mut manifest = Map::new();
    manifest.insert("schema_version", SCHEMA_VERSION);
    manifest.extend(mapping(record, "manifest"));
    let manifest_path = ExportLayout::new(scratch, system_name.as_str())?.artifacts_manifest();
    let written = PathBuf::from(&manifest_path);
    std::fs::create_dir_all(written.parent().unwrap_or(&written)).map_err(|e| Error::unexpected(e.to_string()))?;
    std::fs::write(&written, json::dumps(&Value::Map(manifest), JsonStyle::Compact))
        .map_err(|e| Error::unexpected(e.to_string()))?;

    let mut artifacts = load_build_artifacts(scratch, &system_name)?;
    artifacts.layout = ExportLayout::new(text(record, "output_root_dir"), system_name)?;
    artifacts.workspace_root = optional_text(record, "workspace_root");
    for (mode, files) in mapping(record, "read_files").iter() {
        artifacts
            .read_files
            .insert(mode.py_str(), files.items().iter().map(Value::py_str).collect());
    }
    for (mode, components) in mapping(record, "component_subsystem_files").iter() {
        let mut by_name = IndexMap::new();
        for (name, files) in components.as_map().cloned().unwrap_or_default().iter() {
            let parameter_sets = mapping(files, "parameter_sets")
                .iter()
                .map(|(set, data)| (set.py_str(), data.as_map().cloned().unwrap_or_default()))
                .collect();
            by_name.insert(
                name.py_str(),
                ComponentSubsystemFiles {
                    subsystem: mapping(files, "subsystem"),
                    parameter_sets,
                },
            );
        }
        artifacts.component_subsystem_files.insert(mode.py_str(), by_name);
    }
    if let Some(subsystem) = record.get_some("subsystem_config") {
        artifacts.subsystem_config = Some(subsystem_config(subsystem));
    }
    if let Some(package_dirs) = record.get_some("package_dirs") {
        artifacts.config_registry = Some(Rc::new(registry(package_dirs.items())?));
    }
    Ok(artifacts)
}

fn texts(items: Vec<String>) -> Value {
    Value::List(items.into_iter().map(Value::Str).collect())
}

fn run(function: &str, artifacts: &BuildArtifacts) -> Result<Value> {
    Ok(match function {
        "export_unit_packages" => Value::Str(pipeline::export_unit_packages(artifacts)?),
        "generate_subsystem_launch_file" => Value::Str(pipeline::generate_subsystem_launch_file(artifacts)?),
        "export_parameter_set_templates" => Value::Map(
            pipeline::export_parameter_set_templates(artifacts)?
                .into_iter()
                .map(|(mode, paths)| (Value::Str(mode), texts(paths)))
                .collect(),
        ),
        "export_reference_latency" => texts(pipeline::export_reference_latency(artifacts)?),
        "generate_launchers" => pipeline::generate_launchers(artifacts).map(|()| Value::Null)?,
        "export_component_subsystems" => texts(pipeline::export_component_subsystems(artifacts)?),
        "generate_domain_bridge_configs" => texts(pipeline::generate_domain_bridge_configs(artifacts)?),
        "generate_build_scripts" => pipeline::generate_build_scripts(artifacts).map(|()| Value::Null)?,
        "save_artifacts_manifest" => Value::Str(save_artifacts_manifest(artifacts)?),
        "resave_system_structures" => {
            let structure_dir = artifacts.layout.system_structure_dir();
            let workspace_root = artifacts.workspace_root.as_deref();
            let mut paths = Vec::new();
            for mode_key in &artifacts.mode_keys {
                let path = export_path(&structure_dir, &[&format!("{mode_key}.json")])?;
                save_system_structure(&path, &load_system_structure(&path, workspace_root)?, workspace_root)?;
                paths.push(path);
            }
            texts(paths)
        }
        other => return Err(Error::unexpected(format!("no generation step '{other}'"))),
    })
}

fn main() {
    let scratch = std::env::args().nth(1).expect("a directory to write to");
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).expect("standard input");
    let request = json::loads_python(&input).expect("a JSON request");
    let function = text(&request, "function");
    let record = request.get("artifacts").cloned().unwrap_or(Value::Null);

    let (outcome, logs) = awsd_base::log::capture(|| {
        let artifacts = artifacts(&record, &scratch)?;
        run(&function, &artifacts)
    });
    let logs: Vec<Value> = logs
        .iter()
        .map(|log| {
            Value::List(vec![
                log.logger.into(),
                log.level.name().into(),
                log.message.as_str().into(),
            ])
        })
        .collect();
    let answer = match outcome {
        Ok(result) => vmap! {"result" => result, "error" => Value::Null, "logs" => logs},
        Err(error) => vmap! {
            "result" => Value::Null,
            "error" => Value::List(vec![format!("{:?}", error.kind).into(), error.message.as_str().into()]),
            "logs" => logs,
        },
    };
    println!("{}", json::dumps(&answer, JsonStyle::Compact));
}
