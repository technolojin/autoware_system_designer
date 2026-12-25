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

//! `awsd robot-description`: a xacro file expanded into a robot_state_publisher parameter file.
//!
//! The URDF is written as the `robot_description` parameter of `/**`. xacro is a Python package: it runs in a
//! Python interpreter that this command starts, which requires a sourced workspace so that the interpreter
//! finds xacro and xacro resolves the description packages.
//!
//! Usage:
//!
//! ```text
//! awsd robot-description <xacro_file> <output_file> --package-dir <dir> [name:=value ...]
//! ```

use std::process::ExitCode;

use awsd_base::{ospath, pyfmt, Map, Value};
use indexmap::IndexMap;

use crate::args::{Spec, Stop};
use crate::generate_param_files::{describe_source, write_param_file};
use crate::python::{self, PyError};
use crate::system_designer_runner::{self as runner, LOG_FILE_HELP, PYTHON_HELP};

/// Python code that expands a xacro file and writes the document to the result file, as xacro prints it but
/// without its banner.
///
/// Arguments: the result file, the xacro file, then the xacro arguments as `name:=value`.
const XACRO_DRIVER: &str = r#"
import sys

if sys.path and sys.path[0] == "":
    del sys.path[0]

import xacro


def main():
    result_path, xacro_file = sys.argv[1], sys.argv[2]
    mappings = {}
    for item in sys.argv[3:]:
        name, _, value = item.partition(":=")
        mappings[name] = value
    # xacro adds the defaults of undeclared arguments to the given mappings.
    doc = xacro.process_file(xacro_file, mappings=dict(mappings))
    # The xacro banner carries the host-specific source path.
    for node in list(doc.childNodes):
        if node.nodeType == node.COMMENT_NODE:
            doc.removeChild(node)
    with open(result_path, "w", encoding="utf-8", newline="") as result:
        result.write(doc.toprettyxml(indent="  "))


main()
"#;

pub fn spec() -> Spec {
    Spec {
        command: "robot-description",
        about: "Expand a xacro file into a robot_state_publisher parameter file.\n\n\
                The URDF is written as the robot_description parameter of '/**'. Requires a sourced workspace so \
                that xacro resolves the description packages.",
        positionals: vec![
            ("xacro_file", "xacro file to expand", true),
            ("output_file", "parameter file to write", true),
        ],
        rest: Some(("mappings", "xacro arguments as name:=value")),
        options: vec![
            ("--package-dir", "root of the header paths (required)", None),
            ("--python", PYTHON_HELP, Some("python3")),
            ("--log-file", LOG_FILE_HELP, None),
        ],
        flags: vec![],
    }
}

/// `text.splitlines()`: the lines of a text without their ends, where a line ends as Python sees it.
fn splitlines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((index, c)) = chars.next() {
        let is_end = matches!(
            c,
            '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{1c}' | '\u{1d}' | '\u{1e}' | '\u{85}'
        ) || matches!(c, '\u{2028}' | '\u{2029}');
        if !is_end {
            continue;
        }
        lines.push(&text[start..index]);
        start = index + c.len_utf8();
        if c == '\r' {
            if let Some((_, '\n')) = chars.peek() {
                chars.next();
                start += 1;
            }
        }
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// The URDF of a document xacro printed: without blank lines and without white space at the end of a line,
/// which a literal block scalar cannot carry.
fn strip_urdf(urdf: &str) -> String {
    let lines: Vec<&str> = splitlines(urdf)
        .into_iter()
        .filter(|line| !pyfmt::strip(line).is_empty())
        .map(|line| line.trim_end_matches(pyfmt::is_space))
        .collect();
    lines.join("\n") + "\n"
}

/// The URDF a xacro file expands to with the given arguments; the exit code of this command when xacro did not
/// give one.
fn expand_urdf(python: &str, xacro_file: &str, mappings: &IndexMap<String, String>, tee: bool) -> Result<String, i32> {
    let mut arguments = vec![xacro_file.to_string()];
    arguments.extend(mappings.iter().map(|(name, value)| format!("{name}:={value}")));
    let (code, written) =
        runner::run_python(python, XACRO_DRIVER, &arguments, tee).map_err(|error| runner::uncaught(&error))?;
    if code != 0 {
        return Err(code);
    }
    Ok(strip_urdf(&written))
}

fn parse_mappings(items: &[String]) -> Result<IndexMap<String, String>, PyError> {
    let mut mappings = IndexMap::new();
    for item in items {
        match item.split_once(":=") {
            Some((name, value)) if !name.is_empty() => {
                mappings.insert(name.to_string(), value.to_string());
            }
            _ => {
                return Err(PyError::value_error(format!(
                    "xacro argument must be name:=value, got '{item}'"
                )))
            }
        }
    }
    Ok(mappings)
}

fn main(arguments: &[String], tee: bool) -> Result<i32, Stop> {
    let spec = spec();
    let args = spec.parse(arguments)?;
    let Some(package_dir) = args.option("--package-dir") else {
        return Err(spec.usage_error("the following arguments are required: --package-dir".to_string()));
    };
    let xacro_file = ospath::pathlib_str(args.positional("xacro_file"));
    let output_file = ospath::pathlib_str(args.positional("output_file"));
    let python = args.option("--python").unwrap_or("python3");

    let package_dir = python::path_resolve(package_dir);
    let mappings = match parse_mappings(args.rest()) {
        Ok(mappings) => mappings,
        Err(error) => return Ok(runner::uncaught(&error)),
    };
    let urdf = match expand_urdf(python, &xacro_file, &mappings, tee) {
        Ok(urdf) => urdf,
        Err(code) => return Ok(code),
    };
    let mut source_items = vec![xacro_file];
    source_items.extend_from_slice(args.rest());
    let source = describe_source(&source_items, &package_dir);
    let mut ros_parameters = Map::new();
    ros_parameters.insert("robot_description", Value::Str(urdf));
    match write_param_file(&output_file, &Value::Map(ros_parameters), &source) {
        Ok(()) => Ok(0),
        Err(error) => Ok(runner::uncaught(&error)),
    }
}

pub fn run(arguments: &[String]) -> ExitCode {
    runner::run_command(arguments, main)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_as_python_splits_them() {
        assert_eq!(
            splitlines("a\nb\r\nc\rd\u{b}e\u{2028}f"),
            ["a", "b", "c", "d", "e", "f"]
        );
        assert_eq!(splitlines("a\n\nb\n"), ["a", "", "b"]);
        assert_eq!(splitlines("\r\n\r"), ["", ""]);
        assert!(splitlines("").is_empty());
        assert_eq!(
            strip_urdf("<?xml version=\"1.0\" ?>\n<robot name=\"x\">  \n  \n\t\n  <link name=\"base\"/>\t\n</robot>\n"),
            "<?xml version=\"1.0\" ?>\n<robot name=\"x\">\n  <link name=\"base\"/>\n</robot>\n"
        );
        assert_eq!(strip_urdf(""), "\n");
    }

    #[test]
    fn xacro_arguments() {
        let items = |items: &[&str]| -> Vec<String> { items.iter().map(|item| item.to_string()).collect() };
        let mappings = parse_mappings(&items(&["a:=1", "b:=x:=y", "c:=", "a:=2"])).unwrap();
        let pairs: Vec<(&str, &str)> = mappings
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        assert_eq!(pairs, [("a", "2"), ("b", "x:=y"), ("c", "")]);
        for bad in ["plain", ":=value"] {
            assert_eq!(
                parse_mappings(&items(&[bad])).unwrap_err().traceback_line(),
                format!("ValueError: xacro argument must be name:=value, got '{bad}'")
            );
        }
    }
}
