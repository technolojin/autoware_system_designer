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

//! Report of the observations of a built system: the command `awsd selection`.
//!
//! Reads the exported system structure; `explain` prints the selection of one observer node, or lists the
//! observer nodes of the mode.

use std::process::ExitCode;

use awsd_base::json::{self, JsonStyle};
use awsd_base::{log, ospath, Map, Result, Value};
use awsd_model::model::fields;

use crate::args::{Args, Spec, Stop};
use crate::python::{joinpath, path_parent, read_text, PyError};
use crate::system_designer_runner as runner;

fn spec() -> Spec {
    Spec {
        command: "selection explain",
        about: "What an observer node subscribes, and why",
        positionals: vec![
            (
                "system",
                "Export directory of the system, or a system structure file",
                true,
            ),
            (
                "node",
                "Path of the observer node; all observer nodes without it",
                false,
            ),
        ],
        rest: None,
        options: vec![(
            "--mode",
            "Mode of the system (default: the default mode of the deployment)",
            None,
        )],
        flags: vec![],
    }
}

/// What the command prints for `--help` before a subcommand.
fn help() -> String {
    [
        "usage: awsd selection explain [--mode VALUE] <system> [node]",
        "",
        "Observations of a built system",
        "",
        "commands:",
        "  explain                  What an observer node subscribes, and why",
    ]
    .join("\n")
}

/// The JSON document of a file, read as Python reads it.
fn load_json(path: &str) -> std::result::Result<Value, PyError> {
    let text = read_text(path)?;
    json::loads_python(&text).map_err(|message| PyError::new("json.decoder.JSONDecodeError", message))
}

/// System structure of `mode`, the deployment's default mode without one, or the structure file named.
fn structure_file(system: &str, mode: Option<&str>) -> std::result::Result<String, PyError> {
    let path = ospath::pathlib_str(system);
    if ospath::is_file(&path) {
        return Ok(path);
    }
    let below = joinpath(&path, "system_structure");
    let directory = if ospath::is_dir(&below) { below } else { path };
    let deployment = joinpath(&path_parent(&directory), "deployment.json");
    let mut mode = mode.filter(|mode| !mode.is_empty()).map(str::to_string);
    if mode.is_none() && ospath::is_file(&deployment) {
        let document = load_json(&deployment)?;
        let default_mode =
            fields::get_or_null(&document, "default_mode").map_err(|error| PyError::new(error.class, error.message))?;
        mode = Some(default_mode).filter(|mode| mode.truthy()).map(Value::py_str);
    }
    if let Some(mode) = mode {
        return Ok(joinpath(&directory, &format!("{mode}.json")));
    }
    let mut files: Vec<String> = ospath::sorted_listdir(&directory)
        .unwrap_or_default()
        .into_iter()
        .filter(|name| name.ends_with(".json"))
        .collect();
    files.sort();
    let default = joinpath(&directory, "default.json");
    match files.first() {
        Some(first) if !files.iter().any(|name| name == "default.json") => Ok(joinpath(&directory, first)),
        _ => Ok(default),
    }
}

/// `entry.get(key)` read as a condition.
fn truthy(entry: &Value, key: &str) -> Result<bool> {
    Ok(fields::get_or_null(entry, key)?.truthy())
}

/// Lines explaining the selection of `node`; the observer nodes of the structure without one.
fn explain(structure: &Value, node: Option<&str>) -> Result<Vec<String>> {
    let empty = Value::Map(Map::new());
    let metadata = fields::get(structure, "metadata")?.unwrap_or(&empty);
    let mut observations = Map::new();
    let no_entries = Value::List(Vec::new());
    for entry in fields::iterate(fields::get(metadata, "observations")?.unwrap_or(&no_entries))? {
        let path = fields::item(&entry, "node")?.clone();
        observations.insert(path, entry);
    }
    let mode = fields::get(metadata, "mode")?.map(Value::py_str).unwrap_or_default();

    let Some(node) = node else {
        if observations.is_empty() {
            return Ok(vec![format!("Mode '{mode}' has no observer node.")]);
        }
        let mut lines = vec![format!("Observer nodes of mode '{mode}':")];
        for (path, entry) in observations.iter() {
            let mut line = format!(
                "  {} ({}): {} topic(s)",
                path.py_str(),
                fields::item(entry, "observer_mode")?.py_str(),
                fields::length(fields::item(entry, "topics")?)?
            );
            let parameter_set = fields::get_or_null(entry, "parameter_set")?;
            if parameter_set.truthy() {
                line.push_str(&format!(" from {}", parameter_set.py_str()));
            } else {
                line.push_str(", no selection");
            }
            if truthy(entry, "dropped")? {
                line.push_str(", dropped");
            }
            lines.push(line);
        }
        return Ok(lines);
    };

    let Some(entry) = observations.get(node) else {
        let known: Vec<String> = observations.keys().map(Value::py_str).collect();
        let known = if known.is_empty() {
            "(none)".to_string()
        } else {
            known.join(", ")
        };
        return Ok(vec![format!(
            "'{node}' is no observer node of mode '{mode}'. Observer nodes: {known}"
        )]);
    };

    let mut lines = vec![format!(
        "Observer node {node} ({}), mode '{mode}'",
        fields::item(entry, "observer_mode")?.py_str()
    )];
    let parameter_set = fields::get_or_null(entry, "parameter_set")?;
    if parameter_set.truthy() {
        lines.push(format!(
            "  selection: {} at priority {}",
            parameter_set.py_str(),
            fields::item(entry, "parameter_type")?.py_str()
        ));
        if truthy(entry, "source")? {
            let source = fields::item(entry, "source")?;
            let line = if fields::contains(source, "line")? {
                format!(":{}", fields::item(source, "line")?.py_str())
            } else {
                String::new()
            };
            lines.push(format!(
                "  source: {}{line}",
                fields::item(source, "file_path")?.py_str()
            ));
        }
    } else {
        lines.push("  selection: none".to_string());
    }
    if truthy(entry, "dropped")? {
        lines.push("  dropped: a parameter value wins over the selection".to_string());
    }
    let topics = fields::item(entry, "topics")?;
    lines.push(format!("  topics ({}):", fields::length(topics)?));
    for topic in fields::iterate(topics)? {
        lines.push(format!(
            "    {} [{}]",
            fields::item(&topic, "topic")?.py_str(),
            fields::item(&topic, "message_type")?.py_str()
        ));
        for publisher in fields::iterate(fields::item(&topic, "publishers")?)? {
            lines.push(format!("      published by {}", publisher.py_str()));
        }
    }
    if truthy(entry, "parameters")? {
        lines.push("  delivered parameters:".to_string());
        for parameter in fields::iterate(fields::item(entry, "parameters")?)? {
            let overridden = if truthy(&parameter, "overridden")? {
                " (parameter set value)"
            } else {
                ""
            };
            lines.push(format!(
                "    {}: {}{overridden}",
                fields::item(&parameter, "name")?.py_str(),
                json::dumps(fields::item(&parameter, "value")?, JsonStyle::Default)
            ));
        }
    }
    let no_warnings = Value::List(Vec::new());
    for warning in fields::iterate(fields::get(entry, "warnings")?.unwrap_or(&no_warnings))? {
        lines.push(format!("  warning: {}", warning.py_str()));
    }
    Ok(lines)
}

fn report(args: &Args) -> std::result::Result<i32, PyError> {
    let path = structure_file(args.positional("system"), args.option("--mode"))?;
    if !ospath::is_file(&path) {
        log::print_err(format!("No system structure at {path}"));
        return Ok(1);
    }
    let node = args.optional_positional("node");
    let structure = load_json(&path)?;
    let lines = explain(&structure, node).map_err(|error| PyError::new(error.class_name(), error.message.clone()))?;
    log::print_out(lines.join("\n"));
    let unknown = lines.first().is_some_and(|line| line.starts_with('\''));
    Ok(if node.map_or(true, str::is_empty) || !unknown {
        0
    } else {
        1
    })
}

/// Report the observations the arguments name: the exit code, or where argument parsing stopped.
pub fn main(arguments: &[String], _log_file: bool) -> std::result::Result<i32, Stop> {
    let spec = spec();
    match arguments.first().map(String::as_str) {
        Some("explain") => {}
        Some("-h") | Some("--help") => return Err(Stop::Help(help())),
        Some(other) => {
            return Err(Stop::Usage(format!(
                "{}\nawsd selection: error: argument command: invalid choice: {} (choose from 'explain')",
                spec.usage(),
                awsd_base::pyfmt::str_repr(other)
            )))
        }
        None => {
            return Err(Stop::Usage(format!(
                "{}\nawsd selection: error: the following arguments are required: command",
                spec.usage()
            )))
        }
    }
    let args = spec.parse(&arguments[1..])?;
    Ok(report(&args).unwrap_or_else(|error| runner::uncaught(&error)))
}

pub fn run(arguments: &[String]) -> ExitCode {
    runner::run_command(arguments, main)
}
