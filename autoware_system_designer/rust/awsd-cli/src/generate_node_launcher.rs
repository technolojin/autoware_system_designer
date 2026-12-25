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

//! `awsd node-launcher`: the standalone launch file of each node design of a package.
//!
//! Every file is attempted, so one run reports all invalid designs. The base of a variant is looked up in the
//! given files, then in the design files of the workspace holding the package, which are collected once.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Read;
use std::process::{Command, ExitCode, Stdio};

use awsd_base::log::{self, Level};
use awsd_base::{ospath, pyfmt, Error, ErrorKind, Logger};
use awsd_generate::generator::ros2_launcher::generate_node_launcher;
use awsd_model::model::config::Config;
use awsd_model::registry::node_design::{load_node_design, NodeDesignError};
use awsd_model::workspace::manifest::load_workspace_manifest;

use crate::args::{Args, Spec, Stop};
use crate::python;
use crate::system_designer_runner as runner;

static LOGGER: Logger = Logger::new("__main__");

pub fn spec() -> Spec {
    Spec {
        command: "node-launcher",
        about: "Generate ROS 2 launch XML files for node config YAMLs.",
        positionals: vec![],
        rest: Some((
            "node_yaml... output_dir",
            "Path(s) to '<Name>.node.yaml', then the directory to write '<name>.launch.xml'",
        )),
        options: vec![
            (
                "--workspace-root",
                "Colcon workspace root, searched for the base of a variant the given files do not declare",
                None,
            ),
            ("--log-file", runner::LOG_FILE_HELP, None),
        ],
        flags: vec![],
    }
}

/// `%(asctime)s - %(levelname)s - %(message)s`.
fn format_record(_logger: &str, level: Level, message: &str) -> String {
    format!("{} - {} - {message}", python::asctime(), level.name())
}

/// Directory of the package holding a design file, as written: a package linked into the workspace resolves to
/// a directory outside it.
fn package_dir(node_yaml_path: &str) -> String {
    let first = python::path_parent(&ospath::abspath(node_yaml_path));
    let mut directory = first.clone();
    loop {
        if ospath::is_file(&python::joinpath(&directory, "package.xml")) {
            return directory;
        }
        let parent = python::path_parent(&directory);
        if parent == directory {
            return first;
        }
        directory = parent;
    }
}

/// A directory of its own under the temporary directory, removed with this value.
struct ManifestDir(String);

impl ManifestDir {
    fn create() -> std::io::Result<ManifestDir> {
        let base = std::env::temp_dir();
        for attempt in 0..1000 {
            let path = base.join(format!("awsd-node-launcher-{}-{attempt}", std::process::id()));
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(ManifestDir(path.to_string_lossy().into_owned())),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "no usable temporary directory name",
        ))
    }
}

impl Drop for ManifestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Design files of the workspace holding a package: the manifests `awsd collect` writes for it, read back.
///
/// What the collection prints is dropped; its errors go where the errors of this command go.
fn collect_workspace_design_files(
    package_dir: &str,
    workspace_root: Option<&str>,
    tee: bool,
) -> awsd_base::Result<Vec<String>> {
    // An `OSError` of the temporary directory or of the start of the collection.
    let failure = |error: std::io::Error| Error::unexpected_class(python::os_error(&error, "").kind, error.to_string());
    let manifest_dir = ManifestDir::create().map_err(failure)?;
    let program = std::env::current_exe().map_err(failure)?;
    let mut arguments = vec![
        "collect",
        package_dir,
        &manifest_dir.0,
        package_dir,
        "--package-map-mode",
        "source",
    ];
    if let Some(workspace_root) = workspace_root.filter(|root| !root.is_empty()) {
        arguments.extend(["--workspace-root", workspace_root]);
    }
    let mut command = Command::new(&program);
    command.args(&arguments).stdin(Stdio::null()).stdout(Stdio::null());
    let status = if tee {
        let mut child = command.stderr(Stdio::piped()).spawn().map_err(failure)?;
        let mut errors = Vec::new();
        if let Some(mut stderr) = child.stderr.take() {
            let _ = stderr.read_to_end(&mut errors);
        }
        if !errors.is_empty() {
            log::pipe_err(&errors);
        }
        child.wait().map_err(failure)?
    } else {
        command.status().map_err(failure)?
    };
    if !status.success() {
        let mut words = vec![program.to_string_lossy().into_owned()];
        words.extend(arguments.iter().map(|argument| argument.to_string()));
        return Err(Error::unexpected_class(
            "subprocess.CalledProcessError",
            format!(
                "Command '{}' returned non-zero exit status {}.",
                pyfmt::str_list_repr(&words),
                status.code().unwrap_or(1)
            ),
        ));
    }
    Ok(load_workspace_manifest(&manifest_dir.0)?.design_files)
}

/// The workspace design files of the packages of a run; a package is collected once.
struct WorkspaceFiles<'a> {
    workspace_root: Option<&'a str>,
    tee: bool,
    collected: RefCell<HashMap<String, Vec<String>>>,
    /// Why the last collection failed; the lookup that asked for it has no way to fail.
    failure: RefCell<Option<Box<Error>>>,
}

impl WorkspaceFiles<'_> {
    fn of(&self, package_dir: &str) -> Vec<String> {
        if let Some(files) = self.collected.borrow().get(package_dir) {
            return files.clone();
        }
        match collect_workspace_design_files(package_dir, self.workspace_root, self.tee) {
            Ok(files) => {
                self.collected
                    .borrow_mut()
                    .insert(package_dir.to_string(), files.clone());
                files
            }
            Err(error) => {
                *self.failure.borrow_mut() = Some(error);
                Vec::new()
            }
        }
    }
}

/// The launch file of one node design; None for a design-only node.
fn generate(
    node_yaml_path: &str,
    node_yaml_paths: &[String],
    launch_file_dir: &str,
    workspace: &WorkspaceFiles,
) -> Result<Option<String>, NodeDesignError> {
    let package_dir = package_dir(node_yaml_path);
    let workspace_files = || workspace.of(&package_dir);
    let loaded = load_node_design(node_yaml_path, node_yaml_paths, Some(&workspace_files));
    if let Some(failure) = workspace.failure.borrow_mut().take() {
        return Err(NodeDesignError::Other(failure));
    }
    let config = loaded?;
    let Config::Node(node) = &*config else {
        return Err(Error::unexpected(format!(
            "'{}' object has no attribute 'design_only'",
            config.entity_type
        ))
        .into());
    };
    Ok(generate_node_launcher(node, launch_file_dir)?)
}

fn run_files(node_yaml_paths: &[String], launch_file_dir: &str, workspace_root: Option<&str>, tee: bool) -> i32 {
    log::configure(Level::Info, Level::Warning);
    log::set_formatter(format_record);

    let workspace = WorkspaceFiles {
        workspace_root,
        tee,
        collected: RefCell::new(HashMap::new()),
        failure: RefCell::new(None),
    };

    // Every file is attempted, so one run reports all invalid configs.
    let mut failed = 0;
    for node_yaml_path in node_yaml_paths {
        match generate(node_yaml_path, node_yaml_paths, launch_file_dir, &workspace) {
            // The base may be installed without its sources in the workspace.
            Err(NodeDesignError::BaseNotFound(error)) => {
                LOGGER.warning(format!("No launcher for {node_yaml_path}: {error}"));
            }
            Err(NodeDesignError::Other(error)) => {
                let invalid = matches!(
                    error.kind,
                    ErrorKind::Validation | ErrorKind::FormatVersion | ErrorKind::NodeConfiguration
                );
                if invalid {
                    LOGGER.error(format!("Invalid node config: {error}"));
                } else {
                    LOGGER.error(format!("Failed to generate launcher for {node_yaml_path}: {error}"));
                }
                failed += 1;
            }
            Ok(None) => LOGGER.info(format!("No launcher for design-only node: {node_yaml_path}")),
            Ok(Some(output_path)) => LOGGER.info(format!("Saved launcher to: {output_path}")),
        }
    }

    i32::from(failed != 0)
}

/// The node design files and the output directory among the arguments.
fn paths<'a>(spec: &Spec, args: &'a Args) -> Result<(&'a [String], &'a str), Stop> {
    match args.rest() {
        [] => Err(spec.usage_error("the following arguments are required: node_yaml, output_dir".to_string())),
        [_] => Err(spec.usage_error("the following arguments are required: output_dir".to_string())),
        [node_yaml @ .., output_dir] => Ok((node_yaml, output_dir)),
    }
}

fn main(arguments: &[String], tee: bool) -> Result<i32, Stop> {
    let spec = spec();
    let args = spec.parse(arguments)?;
    let (node_yaml, output_dir) = paths(&spec, &args)?;
    Ok(run_files(node_yaml, output_dir, args.option("--workspace-root"), tee))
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
    fn the_last_path_is_the_output_directory() {
        let spec = spec();
        let args = spec
            .parse(&arguments(&[
                "a.node.yaml",
                "--workspace-root",
                "/ws",
                "b.node.yaml",
                "out",
            ]))
            .unwrap();
        let (node_yaml, output_dir) = paths(&spec, &args).unwrap();
        assert_eq!(node_yaml, ["a.node.yaml", "b.node.yaml"]);
        assert_eq!(output_dir, "out");
        assert_eq!(args.option("--workspace-root"), Some("/ws"));

        let one = spec.parse(&arguments(&["a.node.yaml"])).unwrap();
        let Err(Stop::Usage(text)) = paths(&spec, &one) else {
            panic!("one path is no usage");
        };
        assert!(text.ends_with("awsd node-launcher: error: the following arguments are required: output_dir"));
        let none = spec.parse(&[]).unwrap();
        let Err(Stop::Usage(text)) = paths(&spec, &none) else {
            panic!("no path is no usage");
        };
        assert!(text.ends_with("error: the following arguments are required: node_yaml, output_dir"));
    }

    #[test]
    fn a_design_file_belongs_to_the_nearest_package_above_it() {
        let root = std::env::temp_dir().join(format!("awsd-node-launcher-test-{}", std::process::id()));
        let design = root.join("pkg/design/node");
        std::fs::create_dir_all(&design).unwrap();
        let file = design.join("A.node.yaml");
        let file = file.to_str().unwrap();
        assert_eq!(package_dir(file), design.to_str().unwrap());
        std::fs::write(root.join("pkg/package.xml"), "<package><name>pkg</name></package>").unwrap();
        assert_eq!(package_dir(file), root.join("pkg").to_str().unwrap());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
