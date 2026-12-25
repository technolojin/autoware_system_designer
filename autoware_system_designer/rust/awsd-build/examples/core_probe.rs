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

//! Differential probe of the mode builds of a deployment: builds every mode of a target as the deployment
//! process does, up to the system structure files and stage snapshots, and reports the log records and the
//! error of the build as JSON.
//!
//! Usage: `core_probe <deployment_file> <manifest_dir> <output_root_dir> [workspace_yaml] [--package NAME]
//! --report FILE`

use awsd_base::json::{self, JsonStyle};
use awsd_base::log;
use awsd_base::{Error, Map, Result, Value};
use awsd_build::builder::parameters::parameter_set_applier::warn_unmatched_entries;
use awsd_build::deploy::DeploymentBuilder;
use awsd_build::deployment_process::deployment_config;

struct Arguments {
    positional: Vec<String>,
    package: Option<String>,
    report: Option<String>,
}

fn parse_arguments() -> Arguments {
    let mut arguments = Arguments {
        positional: Vec::new(),
        package: None,
        report: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--package" => arguments.package = args.next(),
            "--report" => arguments.report = args.next(),
            _ => arguments.positional.push(arg),
        }
    }
    arguments
}

fn build(arguments: &Arguments) -> Result<()> {
    let [deployment_file, manifest_dir, output_root_dir, rest @ ..] = arguments.positional.as_slice() else {
        return Err(Error::unexpected(
            "usage: core_probe <deployment_file> <manifest_dir> <output_root_dir> [workspace_yaml]",
        ));
    };
    let deploy_config = deployment_config(
        deployment_file,
        manifest_dir,
        output_root_dir,
        rest.first().map(String::as_str),
        arguments.package.as_deref(),
    )?;
    let mut builder = DeploymentBuilder::new(deploy_config);
    builder.build_mode_instances()?;
    warn_unmatched_entries(&builder.parameter_set_entries);
    Ok(())
}

fn main() {
    let arguments = parse_arguments();
    let (outcome, records) = log::capture(|| build(&arguments));
    let mut report = Map::new();
    let logs: Vec<Value> = records
        .iter()
        .map(|record| {
            Value::List(vec![
                Value::from(record.logger),
                Value::from(record.level.name()),
                Value::from(record.message.as_str()),
            ])
        })
        .collect();
    report.insert("logs", Value::List(logs));
    match &outcome {
        Ok(()) => {
            report.insert("error", Value::Null);
        }
        Err(error) => {
            let mut record = Map::new();
            record.insert("class", error.class_name());
            record.insert("message", error.to_string());
            record.insert("render", error.render());
            report.insert("error", Value::Map(record));
        }
    }
    let text = json::dumps(&Value::Map(report), JsonStyle::Indent(1));
    match &arguments.report {
        Some(path) => {
            if let Err(error) = std::fs::write(path, text) {
                eprintln!("core_probe: cannot write {path}: {error}");
                std::process::exit(2);
            }
        }
        None => println!("{text}"),
    }
}
