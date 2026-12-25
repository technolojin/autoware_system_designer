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

//! `awsd param-files`: ROS parameter files whose values a package-provided generator script computes.
//!
//! The generator script is Python and defines
//!
//! ```text
//! def generate(args: list[str]) -> dict[str, dict]
//! ```
//!
//! returning, for each output file path relative to the output directory, the `ros__parameters` of `/**`. The
//! returned files must be exactly the declared `--outputs`.
//!
//! Usage:
//!
//! ```text
//! awsd param-files <generator_script> <output_dir> --package-dir <dir>
//!     --outputs <file>... [-- <generator arg>...]
//! ```
//!
//! The script runs in a Python interpreter that this command starts; the files are written here.

use std::collections::BTreeSet;
use std::process::ExitCode;

use awsd_base::log::print_err;
use awsd_base::yaml::{self, DumpOptions, DumperStyle};
use awsd_base::{ospath, pyfmt, Map, Value};

use crate::args::{Spec, Stop};
use crate::pyjson::{self, Json};
use crate::python::{self, PyError};
use crate::system_designer_runner::{self as runner, LOG_FILE_HELP, PYTHON_HELP};

/// Python code that calls the generator and writes what it returns to the result file as JSON: a list of
/// `[file, parameters]`, where a list is `{"l": [...]}`, a mapping `{"m": [[key, value], ...]}`, and parameters
/// the YAML writer does not take are `{"error": [kind, text]}`.
///
/// Arguments: the result file, the generator script, the count of generator arguments, these arguments, then the
/// arguments the generator sees in `sys.argv`.
const GENERATOR_DRIVER: &str = r#"
import importlib.util
import json
import sys
from pathlib import Path


def load_generator(script):
    spec = importlib.util.spec_from_file_location(f"_awsd_param_generator_{script.stem}", script)
    if spec is None or spec.loader is None:
        raise ImportError(f"cannot load generator script {script}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    generate = getattr(module, "generate", None)
    if not callable(generate):
        raise AttributeError(f"{script} does not define generate(args)")
    return generate


class Refused(Exception):
    pass


def encode(value, held):
    kind = type(value)
    if value is None or kind is bool or kind is int or kind is float:
        return value
    if kind is str:
        try:
            value.encode("utf-8")
        except UnicodeEncodeError:
            raise Refused("unsupported", "a string that is no Unicode text") from None
        return value
    if kind is tuple and not value:
        return {"l": []}
    if kind is list or kind is tuple or kind is dict:
        if id(value) in held:
            raise Refused("unsupported", f"a {kind.__name__} held in two places, which YAML writes as an alias")
        held[id(value)] = value
        if kind is dict:
            return {"m": [[encode(key, held), encode(item, held)] for key, item in value.items()]}
        return {"l": [encode(item, held) for item in value]}
    if kind is bytes or kind is set or (kind.__module__ == "datetime" and kind.__name__ in ("date", "datetime")):
        raise Refused("unsupported", f"a {kind.__name__}")
    raise Refused("unrepresentable", repr(value))


def main():
    result_path, script, count = sys.argv[1], Path(sys.argv[2]), int(sys.argv[3])
    generator_args = sys.argv[4 : 4 + count]
    sys.argv = ["generate_param_files.py"] + sys.argv[4 + count :]
    if sys.path and sys.path[0] == "":
        del sys.path[0]
    generate = load_generator(script.resolve())
    files = generate(list(generator_args))
    set(files)
    encoded = []
    for rel_path, ros_parameters in files.items():
        if not isinstance(rel_path, str):
            raise TypeError(f"sequence item 0: expected str instance, {type(rel_path).__name__} found")
        try:
            entry = encode(ros_parameters, {})
        except Refused as refused:
            entry = {"error": list(refused.args)}
        encoded.append([rel_path, entry])
    with open(result_path, "w") as result:
        json.dump(encoded, result)


main()
"#;

pub fn spec() -> Spec {
    Spec {
        command: "param-files",
        about: "Write ROS parameter files whose values a package-provided generator script computes.\n\n\
                The generator script defines generate(args: list[str]) -> dict[str, dict] returning, for each \
                output file path relative to the output directory, the ros__parameters of '/**'. The returned \
                files must be exactly the declared --outputs. Arguments after -- are the arguments of the \
                generator.",
        positionals: vec![
            ("generator_script", "script defining generate(args)", true),
            ("output_dir", "directory the outputs are relative to", true),
        ],
        rest: None,
        options: vec![
            ("--package-dir", "root of the header paths (required)", None),
            ("--outputs", "declared output files, one or more (required)", None),
            ("--python", PYTHON_HELP, Some("python3")),
            ("--log-file", LOG_FILE_HELP, None),
        ],
        flags: vec![],
    }
}

/// Host-independent form of a path argument: relative inside the package, file name outside.
pub fn display_path(value: &str, package_dir: &str) -> String {
    if !ospath::is_abs(value) {
        return value.to_string();
    }
    python::path_relative_to(&python::path_resolve(value), package_dir).unwrap_or_else(|| python::path_name(value))
}

pub fn describe_source<S: AsRef<str>>(items: &[S], package_dir: &str) -> String {
    let words: Vec<String> = items
        .iter()
        .map(|item| match item.as_ref().split_once(":=") {
            Some((name, value)) => format!("{name}:={}", display_path(value, package_dir)),
            None => display_path(item.as_ref(), package_dir),
        })
        .collect();
    words.join(" ")
}

/// Write a '/**' parameter file atomically, with a header naming its source.
pub fn write_param_file(path: &str, ros_parameters: &Value, source: &str) -> Result<(), PyError> {
    let header = format!("# Generated by autoware_system_designer from {source}. Do not edit.\n");
    let mut node = Map::new();
    node.insert("ros__parameters", ros_parameters.clone());
    let mut document = Map::new();
    document.insert("/**", Value::Map(node));
    // A string of several lines is written as a literal block.
    let options = DumpOptions {
        sort_keys: false,
        default_flow_style: false,
        width: 1000,
    };
    let style = DumperStyle {
        literal_multiline_strings: true,
        ..DumperStyle::default()
    };
    let body = yaml::dump_styled(&Value::Map(document), &options, &style);

    let path = ospath::pathlib_str(path);
    python::mkdir_parents(&python::path_parent(&path))?;
    let name = python::path_name(&path);
    if name.is_empty() {
        return Err(PyError::value_error(format!(
            "PosixPath({}) has an empty name",
            pyfmt::str_repr(&path)
        )));
    }
    let tmp_path = format!("{}{name}.tmp", &path[..path.len() - name.len()]);
    std::fs::write(&tmp_path, header + &body).map_err(|error| python::os_error(&error, &tmp_path))?;
    std::fs::rename(&tmp_path, &path).map_err(|error| python::os_error_between(&error, &tmp_path, &path))
}

/// Parameters of one file as the generator driver wrote them; the line of the exception that stops the command
/// for parameters the YAML writer does not take.
fn decode_parameters(encoded: &Json) -> Result<Value, String> {
    match encoded {
        Json::Null => Ok(Value::Null),
        Json::Bool(flag) => Ok(Value::Bool(*flag)),
        Json::Int(number) => Ok(Value::Int(*number)),
        Json::Float(number) => Ok(Value::Float(*number)),
        Json::Str(text) => Ok(Value::Str(text.clone())),
        Json::BigInt(digits) => Err(format!(
            "awsd param-files: cannot write an integer outside 64 bits: {digits}"
        )),
        Json::Dict(map) => {
            if let Some(Json::List(items)) = map.get("l") {
                return Ok(Value::List(
                    items.iter().map(decode_parameters).collect::<Result<_, _>>()?,
                ));
            }
            if let Some(Json::List(pairs)) = map.get("m") {
                let mut out = Map::new();
                for pair in pairs {
                    if let Json::List(pair) = pair {
                        if let [key, value] = pair.as_slice() {
                            out.insert(decode_parameters(key)?, decode_parameters(value)?);
                        }
                    }
                }
                return Ok(Value::Map(out));
            }
            let error: Vec<&str> = match map.get("error") {
                Some(Json::List(parts)) => parts.iter().filter_map(Json::as_str).collect(),
                _ => Vec::new(),
            };
            Err(match error.as_slice() {
                ["unrepresentable", repr] => {
                    format!("yaml.representer.RepresenterError: ('cannot represent an object', {repr})")
                }
                [_, what] => format!("awsd param-files: cannot write {what}"),
                _ => "awsd param-files: the generator result cannot be read".to_string(),
            })
        }
        Json::List(_) => Err("awsd param-files: the generator result cannot be read".to_string()),
    }
}

/// The files a generator returned, in its order: path and parameters.
type GeneratedFiles = Vec<(String, Result<Value, String>)>;

/// Call `generate(args)` of the generator script in a Python interpreter. The files it returns, or the exit code
/// of this command when the call did not return: the code Python ended with, and zero for a script that left
/// without an error.
fn generate(
    python: &str,
    generator_script: &str,
    generator_args: &[String],
    script_args: &[String],
    tee: bool,
) -> Result<GeneratedFiles, i32> {
    let mut arguments = vec![generator_script.to_string(), generator_args.len().to_string()];
    arguments.extend_from_slice(generator_args);
    arguments.extend_from_slice(script_args);
    let (code, written) =
        runner::run_python(python, GENERATOR_DRIVER, &arguments, tee).map_err(|error| runner::uncaught(&error))?;
    if code != 0 || written.is_empty() {
        return Err(code);
    }
    let unreadable = || {
        print_err("awsd param-files: the generator result cannot be read");
        1
    };
    let Ok(Json::List(entries)) = pyjson::loads(&written) else {
        return Err(unreadable());
    };
    let mut files = Vec::with_capacity(entries.len());
    for entry in &entries {
        match entry {
            Json::List(pair) => match pair.as_slice() {
                [Json::Str(rel_path), parameters] => files.push((rel_path.clone(), decode_parameters(parameters))),
                _ => return Err(unreadable()),
            },
            _ => return Err(unreadable()),
        }
    }
    Ok(files)
}

/// The arguments as the generator finds them in `sys.argv`: without the options this command has and the script
/// it replaces had not.
fn script_arguments(arguments: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(arguments.len());
    let mut iter = arguments.iter();
    while let Some(argument) = iter.next() {
        if argument == "--" {
            out.push(argument.clone());
            out.extend(iter.cloned());
            break;
        }
        if argument == "--python" || argument == "--log-file" {
            iter.next();
        } else if !argument.starts_with("--python=") && !argument.starts_with("--log-file=") {
            out.push(argument.clone());
        }
    }
    out
}

fn main(all_arguments: &[String], tee: bool) -> Result<i32, Stop> {
    let (arguments, generator_args) = match all_arguments.iter().position(|argument| argument == "--") {
        Some(split) => (&all_arguments[..split], &all_arguments[split + 1..]),
        None => (all_arguments, &all_arguments[..0]),
    };

    let spec = spec();
    let args = spec.parse_lists(arguments, &["--outputs"])?;
    let required = [
        ("--package-dir", args.option("--package-dir").is_some()),
        ("--outputs", args.list("--outputs").is_some()),
    ];
    let missing: Vec<&str> = required
        .iter()
        .filter(|(_, given)| !given)
        .map(|(name, _)| *name)
        .collect();
    if !missing.is_empty() {
        return Err(spec.usage_error(format!("the following arguments are required: {}", missing.join(", "))));
    }
    let generator_script = ospath::pathlib_str(args.positional("generator_script"));
    let output_dir = ospath::pathlib_str(args.positional("output_dir"));
    let outputs = args.list("--outputs").unwrap_or_default();
    let python = args.option("--python").unwrap_or("python3");

    let package_dir = python::path_resolve(args.option("--package-dir").unwrap_or_default());
    let script_args = script_arguments(all_arguments);
    let files = match generate(python, &generator_script, generator_args, &script_args, tee) {
        Ok(files) => files,
        Err(code) => return Ok(code),
    };

    let declared: BTreeSet<&str> = outputs.iter().map(String::as_str).collect();
    let returned: BTreeSet<&str> = files.iter().map(|(rel_path, _)| rel_path.as_str()).collect();
    if returned != declared {
        let names = |names: Vec<&str>| {
            if names.is_empty() {
                "-".to_string()
            } else {
                names.join(", ")
            }
        };
        let missing = names(declared.difference(&returned).copied().collect());
        let extra = names(returned.difference(&declared).copied().collect());
        print_err(format!(
            "{generator_script}: generated files differ from the declared outputs (missing: {missing}; undeclared: \
             {extra})"
        ));
        return Ok(1);
    }

    let mut source_items = vec![generator_script.clone()];
    source_items.extend_from_slice(generator_args);
    let source = describe_source(&source_items, &package_dir);
    for (rel_path, ros_parameters) in &files {
        let ros_parameters = match ros_parameters {
            Ok(ros_parameters) => ros_parameters,
            Err(line) => {
                print_err(line);
                return Ok(1);
            }
        };
        if let Err(error) = write_param_file(&python::joinpath(&output_dir, rel_path), ros_parameters, &source) {
            return Ok(runner::uncaught(&error));
        }
    }
    Ok(0)
}

pub fn run(arguments: &[String]) -> ExitCode {
    runner::run_command(arguments, main)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_of_a_file_is_host_independent() {
        let package_dir = python::path_resolve("/nonexistent-root/pkg");
        assert_eq!(display_path("scripts/gen.py", &package_dir), "scripts/gen.py");
        assert_eq!(
            display_path("/nonexistent-root/pkg/config/a.yaml", &package_dir),
            "config/a.yaml"
        );
        assert_eq!(
            display_path("/nonexistent-root/pkg/config/../b.yaml", &package_dir),
            "b.yaml"
        );
        assert_eq!(display_path("/nonexistent-root/pkg", &package_dir), ".");
        assert_eq!(
            display_path("/elsewhere/share/vehicle_info.param.yaml", &package_dir),
            "vehicle_info.param.yaml"
        );
        assert_eq!(display_path("/", &package_dir), "");
        let items = [
            "/nonexistent-root/pkg/urdf/v.xacro",
            "config_dir:=/opt/params/x1",
            "plain",
            "--flag",
        ];
        assert_eq!(
            describe_source(&items, &package_dir),
            "urdf/v.xacro config_dir:=x1 plain --flag"
        );
    }

    #[test]
    fn arguments_the_generator_sees() {
        let arguments = |items: &[&str]| -> Vec<String> { items.iter().map(|item| item.to_string()).collect() };
        let given = [
            "g.py",
            "--python",
            "/usr/bin/python3",
            "out",
            "--log-file=x.log",
            "--outputs",
            "a",
            "--",
            "--python",
            "x",
        ];
        assert_eq!(
            script_arguments(&arguments(&given)),
            arguments(&["g.py", "out", "--outputs", "a", "--", "--python", "x"])
        );
    }

    #[test]
    fn parameters_of_the_generator_driver() {
        let encoded = pyjson::loads(concat!(
            r#"{"m": [["a", 1], ["b", 2.5], ["c", {"l": [true, null, "x", NaN]}], [3, {"m": []}], "#,
            r#"[{"l": [1, 2]}, "t"]]}"#
        ))
        .unwrap();
        let value = decode_parameters(&encoded).unwrap();
        let options = DumpOptions {
            sort_keys: false,
            default_flow_style: true,
            width: 1000,
        };
        assert_eq!(
            yaml::dump(&value, &options),
            "{a: 1, b: 2.5, c: [true, null, x, .nan], 3: {}, ? [1, 2] : t}\n"
        );
        let refused = |text: &str| decode_parameters(&pyjson::loads(text).unwrap()).unwrap_err();
        assert_eq!(
            refused(r#"{"m": [["a", {"error": ["unrepresentable", "PosixPath('x')"]}]]}"#),
            "yaml.representer.RepresenterError: ('cannot represent an object', PosixPath('x'))"
        );
        assert_eq!(
            refused(r#"{"error": ["unsupported", "a bytes"]}"#),
            "awsd param-files: cannot write a bytes"
        );
        assert_eq!(
            refused("{\"l\": [18446744073709551616]}"),
            "awsd param-files: cannot write an integer outside 64 bits: 18446744073709551616"
        );
    }
}
