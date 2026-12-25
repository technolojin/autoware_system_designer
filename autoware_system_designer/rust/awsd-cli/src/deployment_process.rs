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

//! Build of a deployment: the command `awsd deploy`.
//!
//! The command builds a deployments table, a system, or a subsystem into its export tree. A package build
//! passes `--strict` or `--print-level`: the two then set the failure policy and what the terminal shows,
//! whatever the environment says. Without them the environment sets both and a failed build fails the command.

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

use awsd_base::env::truthy;
use awsd_base::log;
use awsd_build::deployment_process::build;

use crate::args::{Args, Spec, Stop};
use crate::python::{os_error, PyError};
use crate::system_designer_runner::{self as runner, LOG_FILE_HELP};

/// The policies `--strict` takes.
const STRICT_CHOICES: [&str; 3] = ["auto", "on", "off"];

/// Environment variable a package build sets its failure policy with.
const BUILD_DEPLOY_STRICT_ENV: &str = "AUTOWARE_SYSTEM_DESIGNER_BUILD_DEPLOY_STRICT";

fn spec() -> Spec {
    Spec {
        command: "deploy",
        about: "Build an autoware system designer deployment.",
        positionals: vec![
            (
                "deployment_file",
                "Deployment table, system file, or bare system name",
                true,
            ),
            ("manifest_dir", "Directory of per-package design manifests", true),
            ("output_root_dir", "Root directory for generated exports", true),
            ("workspace_yaml", "Optional workspace.yaml path", false),
        ],
        rest: None,
        options: vec![
            ("--package", "Package that owns the deployment", None),
            (
                "--strict",
                "Failure policy of a package build, one of auto, on, off: a failed build fails the command when \
                 on, and warns when off; auto, the default with --print-level, follows \
                 AUTOWARE_SYSTEM_DESIGNER_BUILD_DEPLOY_STRICT. With neither option \
                 AUTOWARE_SYSTEM_DESIGNER_STRICT sets the strictness and a failed build fails the command",
                None,
            ),
            (
                "--print-level",
                "Level from which the terminal shows log records in a package build; ERROR, the default with \
                 --strict. With neither option AUTOWARE_SYSTEM_DESIGNER_PRINT_LEVEL sets it",
                None,
            ),
            ("--log-file", LOG_FILE_HELP, None),
        ],
        flags: vec![
            (
                "--unit-packages-only",
                "Stop after the system structure and unit_packages.json; no launch file is generated",
            ),
            (
                "--print-stdout",
                "With --log-file, show on the terminal what is written to stdout as well",
            ),
        ],
    }
}

/// Whether a failed build of a package fails the command, for a policy of `STRICT_CHOICES`.
fn resolve_strict_mode(strict_arg: &str) -> bool {
    match strict_arg {
        "on" => true,
        "off" => false,
        _ => truthy(&std::env::var(BUILD_DEPLOY_STRICT_ENV).unwrap_or_else(|_| "0".to_string())),
    }
}

/// What a package build sets for its build, whatever the environment says.
#[derive(Debug, PartialEq, Eq)]
struct PackageBuild {
    /// A failed build fails the command.
    strict: bool,
    /// Level from which the terminal shows log records.
    print_level: String,
}

/// The settings of a package build the arguments give: None with neither `--strict` nor `--print-level`.
fn package_build(spec: &Spec, args: &Args) -> Result<Option<PackageBuild>, Stop> {
    let (strict_arg, print_level) = (args.option("--strict"), args.option("--print-level"));
    if strict_arg.is_none() && print_level.is_none() {
        return Ok(None);
    }
    let strict_arg = strict_arg.unwrap_or("auto");
    if !STRICT_CHOICES.contains(&strict_arg) {
        return Err(spec.usage_error(format!(
            "argument --strict: invalid choice: {} (choose from 'auto', 'on', 'off')",
            awsd_base::pyfmt::str_repr(strict_arg)
        )));
    }
    Ok(Some(PackageBuild {
        strict: resolve_strict_mode(strict_arg),
        print_level: print_level.unwrap_or("ERROR").to_string(),
    }))
}

/// Build the deployment the arguments name: the exit code, or where argument parsing stopped.
pub fn main(arguments: &[String], log_file: bool) -> Result<i32, Stop> {
    let spec = spec();
    let args = spec.parse(arguments)?;
    let package_build = package_build(&spec, &args)?;

    if let Some(path) = args
        .option("--log-file")
        .filter(|_| log_file && args.flag("--print-stdout"))
    {
        // The log file is open since before the arguments were read, and stays as it is.
        if let Err(error) = log::set_log_file(Path::new(path), true, true) {
            return Ok(runner::uncaught(&os_error(&error, path)));
        }
    }

    // The build reads its strictness and its print level from the environment.
    if let Some(settings) = &package_build {
        std::env::set_var("AUTOWARE_SYSTEM_DESIGNER_PRINT_LEVEL", &settings.print_level);
        std::env::set_var(
            "AUTOWARE_SYSTEM_DESIGNER_STRICT",
            if settings.strict { "1" } else { "0" },
        );
    }

    let outcome = build(
        args.positional("deployment_file"),
        args.positional("manifest_dir"),
        args.positional("output_root_dir"),
        args.optional_positional("workspace_yaml"),
        args.option("--package"),
        args.flag("--unit-packages-only"),
    );
    let return_code = match outcome {
        Ok(()) => return Ok(0),
        // Already rendered by the boundary handler.
        Err(error) if error.is_designer_error() => 1,
        Err(error) => runner::uncaught(&PyError::new(error.class_name(), error.message.clone())),
    };
    if package_build.map_or(true, |settings| settings.strict) {
        return Ok(return_code);
    }

    // The warning of the policy is for the terminal: the log holds the failure itself.
    let log_note = match args.option("--log-file").filter(|_| log_file) {
        Some(log_file) => format!("See log: {log_file}"),
        None => "See the output above".to_string(),
    };
    let _ = writeln!(
        std::io::stderr(),
        "[autoware_system_designer] WARNING: deployment build failed but is non-fatal in local build (set \
         -DAUTOWARE_SYSTEM_DESIGNER_BUILD_DEPLOY_STRICT=ON in CMake, or set \
         AUTOWARE_SYSTEM_DESIGNER_BUILD_DEPLOY_STRICT=1/on/true in the environment, or pass --strict on to fail). \
         {log_note}"
    );
    Ok(0)
}

pub fn run(arguments: &[String]) -> ExitCode {
    runner::run_command(arguments, main)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| word.to_string()).collect()
    }

    #[test]
    fn settings_of_a_package_build() {
        let spec = spec();
        let parse = |words: &[&str]| spec.parse(&arguments(words)).unwrap();
        let settings = |strict: bool, print_level: &str| {
            Ok(Some(PackageBuild {
                strict,
                print_level: print_level.to_string(),
            }))
        };
        let args = parse(&["t", "m", "o"]);
        assert_eq!(package_build(&spec, &args), Ok(None));
        assert_eq!(args.optional_positional("workspace_yaml"), None);
        let args = parse(&["--strict", "on", "t", "m", "o", "ws.yaml", "--package", "pkg"]);
        assert_eq!(package_build(&spec, &args), settings(true, "ERROR"));
        assert_eq!(args.optional_positional("workspace_yaml"), Some("ws.yaml"));
        assert_eq!(args.option("--package"), Some("pkg"));
        let args = parse(&["--strict=off", "--print-level", "WARNING", "t", "m", "o"]);
        assert_eq!(package_build(&spec, &args), settings(false, "WARNING"));
        let args = parse(&["--strict", "ON", "t", "m", "o"]);
        assert!(matches!(
            package_build(&spec, &args),
            Err(Stop::Usage(text)) if text.ends_with(
                "error: argument --strict: invalid choice: 'ON' (choose from 'auto', 'on', 'off')"
            )
        ));
    }
}
