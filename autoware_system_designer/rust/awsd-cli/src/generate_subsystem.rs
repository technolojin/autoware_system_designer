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

//! Generate a subsystem launch file and its parameter files outside a package build: the command
//! `awsd subsystem`.
//!
//! Collects the workspace design manifests, builds the subsystem, and places `launch/<name>.launch.xml` and
//! `exports/<name>/config/` under the output root, by default the source directory of the package owning the
//! subsystem file. The rest of the export stays in a temporary directory unless `--exports-dir` is given.
//!
//! Design and parameter files resolve against the workspace install when one exists (built parameter files are
//! read from there), otherwise against the source packages.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use awsd_base::paths::owning_package;
use awsd_base::{log, ospath, pyfmt};
use awsd_build::deployment_process;
use awsd_export::common::export_layout::ExportLayout;
use awsd_generate::generator::subsystem_launcher::check_replaceable_launch_file;
use awsd_model::subsystem::reader::parse_subsystem;
use awsd_model::subsystem::system::subsystem_launch_file;

use crate::args::{Args, Spec, Stop};
use crate::python::{joinpath, os_error, os_error_between, path_name, path_parent, path_resolve, read_text, PyError};
use crate::system_designer_runner as runner;

fn spec() -> Spec {
    Spec {
        command: "subsystem",
        about: "Generate a subsystem launch file and its parameter files.",
        positionals: vec![("subsystem_file", "<name>.subsystem.yaml", true)],
        rest: None,
        options: vec![
            ("--output-root", "Default: source directory of the owning package", None),
            (
                "--package",
                "Package installing the output; default: owning package",
                None,
            ),
            (
                "--workspace-root",
                "Default: the directory holding the nearest 'src' above the package",
                None,
            ),
            ("--exports-dir", "Keep the build output (system structure) here", None),
        ],
        flags: vec![("--source-only", "Resolve packages from sources only")],
    }
}

/// How the command ends before its work is done.
enum Failure {
    /// A message for stderr, with exit code 1.
    Exit(String),
    /// An exception nothing catches.
    Uncaught(PyError),
    /// A failure the build reported itself.
    Reported,
}

impl From<PyError> for Failure {
    fn from(error: PyError) -> Self {
        Failure::Uncaught(error)
    }
}

impl From<Box<awsd_base::Error>> for Failure {
    fn from(error: Box<awsd_base::Error>) -> Self {
        Failure::Uncaught(PyError::new(error.class_name(), error.message.clone()))
    }
}

/// Directory holding the nearest `src` above the package; one with build outputs beside it comes first.
fn workspace_root(package_dir: &str) -> Option<String> {
    let mut roots = Vec::new();
    let mut directory = path_parent(&path_resolve(package_dir));
    loop {
        if path_name(&directory) == "src" {
            roots.push(path_parent(&directory));
        }
        let parent = path_parent(&directory);
        if parent == directory {
            break;
        }
        directory = parent;
    }
    let built = |root: &&String| {
        ["install", "build"]
            .iter()
            .any(|output| ospath::is_dir(&joinpath(root, output)))
    };
    roots.iter().find(built).or(roots.first()).cloned()
}

/// Install prefix and package map mode for the manifest collector.
fn install_args(workspace_root: &str, package: &str, source_only: bool) -> Result<Vec<String>, PyError> {
    let install = joinpath(workspace_root, "install");
    let layout_file = joinpath(&install, ".colcon_install_layout");
    let layout = if ospath::is_file(&layout_file) {
        Some(pyfmt::strip(&read_text(&layout_file)?).to_string())
    } else {
        None
    };
    let package_install = joinpath(&install, package);
    if !source_only && ospath::is_dir(&install) {
        let isolated = match layout.as_deref() {
            Some(layout) => layout == "isolated",
            None => ospath::is_dir(&package_install),
        };
        return Ok(vec![if isolated { package_install } else { install }]);
    }
    Ok(vec![
        package_install,
        "--package-map-mode".to_string(),
        "source".to_string(),
    ])
}

/// Collect the design manifests of the workspace with the collector of this program, as a process of its own:
/// its output is shown when it fails.
fn collect_manifests(
    package_dir: &str,
    manifest_dir: &str,
    workspace_root: &str,
    package: &str,
    source_only: bool,
    output_file: &str,
) -> Result<(), Failure> {
    let program = std::env::current_exe().map_err(|error| os_error(&error, "awsd"))?;
    let output = std::fs::File::create(output_file).map_err(|error| os_error(&error, output_file))?;
    let errors = output.try_clone().map_err(|error| os_error(&error, output_file))?;
    let status = Command::new(&program)
        .arg("collect")
        .arg(package_dir)
        .arg(manifest_dir)
        .args(install_args(workspace_root, package, source_only)?)
        .args(["--anchor", workspace_root, "--workspace-root", workspace_root])
        .stdin(Stdio::inherit())
        .stdout(Stdio::from(output))
        .stderr(Stdio::from(errors))
        .status()
        .map_err(|error| os_error(&error, &program.display().to_string()))?;
    if status.success() {
        return Ok(());
    }
    let written = std::fs::read(output_file).unwrap_or_default();
    log::pipe_err(&written);
    let code = runner::return_code(status);
    Err(Failure::Exit(format!(
        "awsd subsystem: manifest collection failed ({code})"
    )))
}

/// `shutil.copy2`: the content of a file with its permissions and times.
fn copy_file(source: &Path, target: &Path) -> std::io::Result<()> {
    std::fs::copy(source, target)?;
    let metadata = std::fs::metadata(source)?;
    let mut times = std::fs::FileTimes::new();
    if let Ok(accessed) = metadata.accessed() {
        times = times.set_accessed(accessed);
    }
    if let Ok(modified) = metadata.modified() {
        times = times.set_modified(modified);
    }
    std::fs::OpenOptions::new().write(true).open(target)?.set_times(times)
}

/// `shutil.copytree`: a directory with everything below it, each with its permissions.
fn copy_tree(source: &Path, target: &Path) -> std::io::Result<()> {
    std::fs::create_dir(target)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let (from, to) = (entry.path(), target.join(entry.file_name()));
        if from.is_dir() {
            copy_tree(&from, &to)?;
        } else {
            copy_file(&from, &to)?;
        }
    }
    std::fs::set_permissions(target, std::fs::metadata(source)?.permissions())
}

/// Replace `output_root/relative` with the built one.
fn place(build_root: &str, output_root: &str, relative: &str) -> Result<String, PyError> {
    let source = joinpath(build_root, relative);
    let target = joinpath(output_root, relative);
    if ospath::is_dir(&target) {
        std::fs::remove_dir_all(&target).map_err(|error| os_error(&error, &target))?;
    } else if ospath::exists(&target) {
        std::fs::remove_file(&target).map_err(|error| os_error(&error, &target))?;
    }
    if !ospath::exists(&source) {
        return Ok(target);
    }
    let parent = path_parent(&target);
    std::fs::create_dir_all(&parent).map_err(|error| os_error(&error, &parent))?;
    let copied = if ospath::is_dir(&source) {
        copy_tree(Path::new(&source), Path::new(&target))
    } else {
        copy_file(Path::new(&source), Path::new(&target))
    };
    copied.map_err(|error| os_error_between(&error, &source, &target))?;
    Ok(target)
}

/// A directory of this run in the temporary directory, which this user alone reads; removed with this value.
struct TemporaryDirectory {
    path: PathBuf,
}

impl TemporaryDirectory {
    fn create(prefix: &str) -> Result<Self, PyError> {
        let base = std::env::temp_dir();
        let mut attempt = 0_u32;
        loop {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            let name = format!(
                "{prefix}{}_{:x}",
                std::process::id(),
                stamp.as_nanos() + u128::from(attempt)
            );
            let path = base.join(name);
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&path) {
                Ok(()) => return Ok(TemporaryDirectory { path }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && attempt < 100 => attempt += 1,
                Err(error) => return Err(os_error(&error, &path.display().to_string())),
            }
        }
    }

    fn join(&self, part: &str) -> String {
        self.path.join(part).display().to_string()
    }
}

impl Drop for TemporaryDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn generate(args: &Args) -> Result<(), Failure> {
    let subsystem_file = path_resolve(args.positional("subsystem_file"));
    let subsystem = parse_subsystem(&subsystem_file)?;
    let option = |name: &str| args.option(name).filter(|value| !value.is_empty());

    let no_package = || Failure::Exit(format!("awsd subsystem: no package.xml above {subsystem_file}"));
    let (owner, package_dir) = owning_package(&subsystem_file).ok_or_else(no_package)?;
    let owner = owner.filter(|owner| !owner.is_empty()).ok_or_else(no_package)?;
    let package = option("--package").unwrap_or(&owner).to_string();

    let workspace_root = match option("--workspace-root") {
        Some(root) => path_resolve(root),
        None => workspace_root(&package_dir).ok_or_else(|| {
            Failure::Exit("awsd subsystem: the workspace root is unknown; pass --workspace-root".to_string())
        })?,
    };
    let output_root = option("--output-root")
        .map(path_resolve)
        .unwrap_or_else(|| package_dir.clone());

    let launch_relative = subsystem_launch_file(&subsystem.name);
    let param_relative = ExportLayout::new(".", subsystem.name.as_str())?.config_dir_in_package();
    if let Err(error) = check_replaceable_launch_file(&joinpath(&output_root, &launch_relative)) {
        if error.is_designer_error() {
            return Err(Failure::Exit(format!("awsd subsystem: {error}")));
        }
        return Err(error.into());
    }

    if std::env::var_os("AUTOWARE_SYSTEM_DESIGNER_STRICT").is_none() {
        std::env::set_var("AUTOWARE_SYSTEM_DESIGNER_STRICT", "1");
    }
    let tmp = TemporaryDirectory::create("subsystem_")?;
    let manifest_dir = tmp.join("manifests");
    let build_root = option("--exports-dir")
        .map(path_resolve)
        .unwrap_or_else(|| tmp.join("out"));
    collect_manifests(
        &package_dir,
        &manifest_dir,
        &workspace_root,
        &owner,
        args.flag("--source-only"),
        &tmp.join("collect.log"),
    )?;

    let workspace_yaml = Some(joinpath(&package_dir, "workspace.yaml")).filter(|path| ospath::is_file(path));
    let built = deployment_process::build(
        &subsystem_file,
        &manifest_dir,
        &build_root,
        workspace_yaml.as_deref(),
        Some(&package),
        false,
    );
    if let Err(error) = built {
        if error.is_designer_error() {
            return Err(Failure::Reported);
        }
        return Err(error.into());
    }
    let launch_file = place(&build_root, &output_root, &launch_relative)?;
    let param_dir = place(&build_root, &output_root, &param_relative)?;
    drop(tmp);

    log::print_out(format!("{launch_file}\n{param_dir}/"));
    Ok(())
}

/// Generate the subsystem the arguments name: the exit code, or where argument parsing stopped.
pub fn main(arguments: &[String], _log_file: bool) -> Result<i32, Stop> {
    let args = spec().parse(arguments)?;
    Ok(match generate(&args) {
        Ok(()) => 0,
        Err(Failure::Exit(message)) => {
            log::print_err(message);
            1
        }
        Err(Failure::Uncaught(error)) => runner::uncaught(&error),
        Err(Failure::Reported) => 1,
    })
}

pub fn run(arguments: &[String]) -> ExitCode {
    runner::run_command(arguments, main)
}
