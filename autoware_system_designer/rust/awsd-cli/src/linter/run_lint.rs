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

//! CLI entry point for linting autoware_system_design_format files: the command `awsd lint`.

use std::collections::BTreeSet;
use std::process::ExitCode;

use awsd_base::json::{dumps, JsonStyle};
use awsd_base::{log, ospath, Map, Value};

use crate::argparse::{Argument, ArgumentParser, Nargs};
use crate::args::Stop;
use crate::linter::lint_files;
use crate::linter::report::LintIssue;
use crate::python::{joinpath, os_error, path_name, PyError};
use crate::system_designer_runner::{exit_code, uncaught};

/// Extensions of the entity files a directory is searched for.
const ENTITY_EXTENSIONS: [&str; 6] = [
    ".node.yaml",
    ".module.yaml",
    ".system.yaml",
    ".parameter_set.yaml",
    ".ee_architecture.yaml",
    ".device.yaml",
];

/// Output formats of the report.
pub const FORMATS: [&str; 3] = ["human", "json", "github-actions"];

const USAGE: &str = "usage: awsd lint [-h] [--format {human,json,github-actions}] [paths ...]";

const HELP: &str = "\
usage: awsd lint [-h] [--format {human,json,github-actions}] [paths ...]

Lint autoware_system_design_format YAML files

positional arguments:
  paths                 File paths or directories to lint (default: current
                        directory)

options:
  -h, --help            show this help message and exit
  --format {human,json,github-actions}
                        Output format (default: human)";

/// What a path names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PathKind {
    Missing,
    File,
    Directory,
    Other,
}

/// What a path names, with the links on the way followed. A path that cannot be looked at for another reason
/// than that it is not there fails with the exception of Python.
fn path_kind(path: &str) -> Result<PathKind, PyError> {
    // Error numbers of a path that does not exist: ENOENT, ENOTDIR, EBADF and ELOOP.
    const MISSING: [i32; 4] = [2, 20, 9, 40];
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(PathKind::File),
        Ok(metadata) if metadata.is_dir() => Ok(PathKind::Directory),
        Ok(_) => Ok(PathKind::Other),
        Err(error) => match error.raw_os_error() {
            Some(errno) if !MISSING.contains(&errno) => Err(os_error(&error, path)),
            _ => Ok(PathKind::Missing),
        },
    }
}

/// The entries below a directory, at any depth, whose name ends with an entity extension: files, directories
/// and links alike. A directory that cannot be read is passed over, and a link to a directory is not followed.
fn rglob_entity_files(directory: &str, found: &mut Vec<String>) {
    let mut directories = vec![directory.to_string()];
    while let Some(directory) = directories.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = joinpath(&directory, &name);
            if ENTITY_EXTENSIONS.iter().any(|ext| name.ends_with(ext)) {
                found.push(path.clone());
            }
            if entry.file_type().map_or(false, |file_type| file_type.is_dir()) {
                directories.push(path);
            }
        }
    }
}

/// Order of two paths as `pathlib` compares them: part by part.
fn path_parts(path: &str) -> Vec<&str> {
    path.split('/').collect()
}

/// Find all autoware_system_design_format YAML files in given paths.
pub fn find_yaml_files(paths: &[String]) -> Result<Vec<String>, PyError> {
    let mut yaml_files = Vec::new();

    for path_str in paths {
        let path = ospath::pathlib_str(path_str);

        match path_kind(&path)? {
            PathKind::Missing => log::print_err(format!("Warning: Path does not exist: {path}")),
            PathKind::File => {
                // Check if it's a valid entity file
                let name = path_name(&path);
                if ENTITY_EXTENSIONS.iter().any(|ext| name.ends_with(ext)) {
                    yaml_files.push(path);
                } else {
                    log::print_err(format!("Warning: File does not match entity file pattern: {path}"));
                }
            }
            // Recursively find all entity YAML files
            PathKind::Directory => rglob_entity_files(&path, &mut yaml_files),
            PathKind::Other => log::print_err(format!("Warning: Path is neither file nor directory: {path}")),
        }
    }

    let unique: BTreeSet<(Vec<&str>, &str)> = yaml_files
        .iter()
        .map(|path| (path_parts(path), path.as_str()))
        .collect();
    Ok(unique.into_iter().map(|(_, path)| path.to_string()).collect())
}

fn parser() -> ArgumentParser {
    ArgumentParser::new(
        "awsd lint",
        USAGE,
        HELP,
        vec![
            Argument::positional("paths", Nargs::ZeroOrMore),
            Argument::option("--format", Nargs::One)
                .choices(&FORMATS)
                .default("human"),
        ],
    )
}

fn issue_records(issues: &[LintIssue]) -> Value {
    Value::List(issues.iter().map(LintIssue::to_value).collect())
}

/// Line of an issue for the annotations of GitHub Actions: the first line when the issue names none.
fn annotation_line(issue: &LintIssue) -> u32 {
    issue.line.unwrap_or(1)
}

/// `:<line>` of an issue that names a line.
fn line_info(issue: &LintIssue) -> String {
    issue.line.map(|line| format!(":{line}")).unwrap_or_default()
}

/// Lint the files the arguments name and print the report; the exit code, or the exception that ended the run.
fn lint_paths(format: &str, paths: &[String]) -> Result<i32, PyError> {
    let current_directory = [".".to_string()];
    let paths = if paths.is_empty() {
        &current_directory[..]
    } else {
        paths
    };

    // Find all YAML files
    let yaml_files = find_yaml_files(paths)?;

    if yaml_files.is_empty() {
        log::print_err("No autoware_system_design_format files found.");
        return Ok(1);
    }

    // Lint all files
    let results = lint_files(&yaml_files);
    let total_errors: usize = results.iter().map(|r| r.errors.len()).sum();

    // Print results in requested format
    match format {
        "json" => {
            let mut output = Map::new();
            output.insert("files", results.len());
            output.insert("errors", total_errors);
            output.insert("warnings", results.iter().map(|r| r.warnings.len()).sum::<usize>());
            let records: Vec<Value> = results
                .iter()
                .map(|r| {
                    let mut record = Map::new();
                    record.insert("file", r.file_path.as_str());
                    record.insert("errors", issue_records(&r.errors));
                    record.insert("warnings", issue_records(&r.warnings));
                    Value::Map(record)
                })
                .collect();
            output.insert("results", Value::List(records));
            log::print_out(dumps(&Value::Map(output), JsonStyle::Indent(2)));
        }
        "github-actions" => {
            for result in &results {
                let file_path = &result.file_path;
                for error in &result.errors {
                    let line = annotation_line(error);
                    log::print_out(format!("::error file={file_path},line={line}::{}", error.message));
                }
                for warning in &result.warnings {
                    let line = annotation_line(warning);
                    log::print_out(format!("::warning file={file_path},line={line}::{}", warning.message));
                }
            }
        }
        _ => {
            // human-readable
            for result in &results {
                if !result.errors.is_empty() || !result.warnings.is_empty() {
                    log::print_out(format!("\n{}:", result.file_path));
                    for error in &result.errors {
                        log::print_out(format!("  ERROR{}: {}", line_info(error), error.message));
                    }
                    for warning in &result.warnings {
                        log::print_out(format!("  WARNING{}: {}", line_info(warning), warning.message));
                    }
                }
            }
        }
    }

    // Exit with error code if any errors found
    if total_errors > 0 {
        return Ok(1);
    }
    if format == "human" {
        log::print_out("Lint succeeded with no errors.");
    }
    Ok(0)
}

/// Main entry point for the linter CLI: the exit code, or where argument parsing stopped.
pub fn main(argv: &[String]) -> Result<i32, Stop> {
    let args = parser().parse_args(argv)?;
    let format = args.value("format").unwrap_or("human");
    let paths = args.values("paths").unwrap_or_default();
    Ok(lint_paths(format, paths).unwrap_or_else(|error| uncaught(&error)))
}

/// Run a command whose `main` gives its exit code or where argument parsing stopped.
pub fn run_main(arguments: &[String], main: fn(&[String]) -> Result<i32, Stop>) -> ExitCode {
    match main(arguments) {
        Ok(code) => exit_code(code),
        Err(Stop::Help(text)) => {
            log::print_out(text);
            ExitCode::SUCCESS
        }
        Err(Stop::Usage(text)) => {
            log::print_err(text);
            ExitCode::from(2)
        }
    }
}

pub fn run(arguments: &[String]) -> ExitCode {
    run_main(arguments, main)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_ordered_part_by_part() {
        let mut paths = vec!["a.b/x", "a/b", "/z", "a/b/c", "a", "B"];
        paths.sort_by_key(|path| path_parts(path));
        assert_eq!(paths, ["/z", "B", "a", "a/b", "a/b/c", "a.b/x"]);
    }

    #[test]
    fn entity_files_are_found_below_a_directory_and_named_once() {
        let root = std::env::temp_dir().join(format!("awsd-run-lint-test-{}", std::process::id()));
        let nested = root.join("pkg/design");
        std::fs::create_dir_all(nested).unwrap();
        std::fs::create_dir_all(root.join("Dir.node.yaml")).unwrap();
        for name in [
            "pkg/A.node.yaml",
            "pkg/design/B.module.yaml",
            "pkg/notes.yaml",
            "pkg/design/.device.yaml",
        ] {
            std::fs::write(root.join(name), "").unwrap();
        }
        let root_text = root.to_str().unwrap().to_string();
        let file = format!("{root_text}/pkg/./A.node.yaml");
        let found = find_yaml_files(&[root_text.clone(), file, format!("{root_text}/missing")]).unwrap();
        let expected: Vec<String> = [
            "Dir.node.yaml",
            "pkg/A.node.yaml",
            "pkg/design/.device.yaml",
            "pkg/design/B.module.yaml",
        ]
        .iter()
        .map(|name| format!("{root_text}/{name}"))
        .collect();
        assert_eq!(found, expected);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
