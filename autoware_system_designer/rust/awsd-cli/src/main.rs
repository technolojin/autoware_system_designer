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

//! Command line of the Autoware System Designer builder.

mod argparse;
mod args;
mod collect;
mod deployment_process;
mod generate_node_launcher;
mod generate_param_files;
mod generate_robot_description;
mod generate_subsystem;
mod linter;
mod parameter_process;
mod pyjson;
mod python;
mod run_workspace_linter;
mod selection;
mod system_designer_runner;

use std::process::ExitCode;

/// A command of `awsd`: its name, what it does, and its entry taking the arguments after the name.
struct Command {
    name: &'static str,
    about: &'static str,
    run: fn(&[String]) -> ExitCode,
}

const COMMANDS: &[Command] = &[
    Command {
        name: "collect",
        about: "Collect the design manifests of the workspace a package is built in",
        run: collect::run,
    },
    Command {
        name: "deploy",
        about: "Build a deployments table, a system or a subsystem into its export tree",
        run: deployment_process::run,
    },
    Command {
        name: "subsystem",
        about: "Write the launch file and the parameter files of a subsystem into its package",
        run: generate_subsystem::run,
    },
    Command {
        name: "parameter",
        about: "Write the parameter files of a package from the defaults of its JSON schemas",
        run: parameter_process::run,
    },
    Command {
        name: "param-files",
        about: "Write the parameter files a generator script of a package computes",
        run: generate_param_files::run,
    },
    Command {
        name: "node-launcher",
        about: "Write the standalone launch file of each node design of a package",
        run: generate_node_launcher::run,
    },
    Command {
        name: "robot-description",
        about: "Expand a xacro file into a robot_state_publisher parameter file",
        run: generate_robot_description::run,
    },
    Command {
        name: "selection",
        about: "Report what the observer nodes of a built system subscribe, and why",
        run: selection::run,
    },
    Command {
        name: "lint",
        about: "Lint design files, or those below directories, against the design format",
        run: linter::run_lint::run,
    },
    Command {
        name: "lint-workspace",
        about: "Lint the design files of a workspace by their resolved paths",
        run: run_workspace_linter::run,
    },
];

fn help() -> String {
    let mut lines = vec![
        "usage: awsd <command> [arguments]".to_string(),
        String::new(),
        "Builder of the Autoware System Designer: reads design files and writes what launches the system.".to_string(),
        String::new(),
        "commands:".to_string(),
    ];
    for command in COMMANDS {
        lines.push(format!("  {:<18} {}", command.name, command.about));
    }
    lines.push(String::new());
    lines.push("`awsd <command> --help` shows the arguments of a command.".to_string());
    lines.join("\n")
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match arguments.first().map(String::as_str) {
        None | Some("--help") | Some("-h") => {
            println!("{}", help());
            ExitCode::from(if arguments.is_empty() { 2 } else { 0 })
        }
        Some("--version") => {
            println!("awsd {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some(name) => match COMMANDS.iter().find(|command| command.name == name) {
            Some(command) => (command.run)(&arguments[1..]),
            None => {
                eprintln!("awsd: unknown command '{name}'\n\n{}", help());
                ExitCode::from(2)
            }
        },
    }
}
