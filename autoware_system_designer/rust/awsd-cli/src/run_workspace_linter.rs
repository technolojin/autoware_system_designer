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

//! Linter of the design files of a workspace: the command `awsd lint-workspace`.

use std::process::ExitCode;

use crate::argparse::{Argument, ArgumentParser, Nargs};
use crate::args::Stop;
use crate::linter::run_lint::{self, FORMATS};
use crate::python::path_resolve;

const USAGE: &str = "\
usage: awsd lint-workspace [-h] [--paths [PATHS ...]]
                           [--format {human,json,github-actions}]
                           [workspace]";

const HELP: &str = "\
usage: awsd lint-workspace [-h] [--paths [PATHS ...]]
                           [--format {human,json,github-actions}]
                           [workspace]

Run autoware_system_designer linter for a workspace

positional arguments:
  workspace             Workspace root (default: current directory)

options:
  -h, --help            show this help message and exit
  --paths [PATHS ...]   Optional explicit paths to lint (files or directories)
  --format {human,json,github-actions}
                        Output format (default: human)";

/// Resolve default config search path from launch path.
fn resolve_default_paths(workspace: String) -> Vec<String> {
    vec![workspace]
}

fn parser() -> ArgumentParser {
    ArgumentParser::new(
        "awsd lint-workspace",
        USAGE,
        HELP,
        vec![
            Argument::positional("workspace", Nargs::Optional).default("."),
            Argument::option("--paths", Nargs::ZeroOrMore),
            Argument::option("--format", Nargs::One)
                .choices(&FORMATS)
                .default("human"),
        ],
    )
}

/// Lint the workspace, or the paths given instead, by their resolved paths: the exit code, or where argument
/// parsing stopped.
pub fn main(arguments: &[String]) -> Result<i32, Stop> {
    let args = parser().parse_args(arguments)?;

    let workspace_arg = args
        .value("workspace")
        .filter(|workspace| !workspace.is_empty())
        .unwrap_or(".");
    let workspace = path_resolve(workspace_arg);
    let lint_targets = match args.values("paths") {
        Some(paths) if !paths.is_empty() => paths.iter().map(|path| path_resolve(path)).collect(),
        _ => resolve_default_paths(workspace),
    };

    let mut lint_argv = vec![
        "--format".to_string(),
        args.value("format").unwrap_or("human").to_string(),
    ];
    lint_argv.extend(lint_targets);

    run_lint::main(&lint_argv)
}

pub fn run(arguments: &[String]) -> ExitCode {
    run_lint::run_main(arguments, main)
}
