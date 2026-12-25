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

//! In-process pipeline harness for fixture design workspaces.
//!
//! A fixture case under `test/fixtures/designs/<case>/` is a tree of design packages (one directory per
//! package). The harness fabricates the manifest directory the collector would produce, runs the full
//! deployment pipeline, and exposes the export tree for golden comparison.
//!
//! A test stages a case into its own directory and runs the pipeline on it:
//!
//! ```ignore
//! let tmp = TempDir::new("my_test");
//! let workspace = stage_case("single_node", tmp.root());
//! let run = run_pipeline(&workspace, "demo_pkg/Solo.system.yaml", tmp.root()).unwrap();
//! let structure = run.structure("default");
//! ```
//!
//! `run_pipeline_with` takes the options of a run (`RunOptions`); a failed run gives the error with the log
//! records of the run (`PipelineFailure`). Nothing of a run reads or changes the environment of the process
//! beyond the defaults `DeploymentConfig::from_env` reads, so tests run side by side.

use std::path::{Path, PathBuf};

use awsd_base::json::{self, JsonStyle};
use awsd_base::log::{capture, Level, Record};
use awsd_base::{Error, Value};
use awsd_build::deployment_process::{build_configured, deployment_config};

/// The `test` directory of the Python package, which holds the fixtures and the golden files.
pub fn test_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test")
}

pub fn fixtures_dir() -> PathBuf {
    test_dir().join("fixtures").join("designs")
}

pub fn golden_dir() -> PathBuf {
    test_dir().join("golden")
}

const DESIGN_TYPE_BY_SUFFIX: [(&str, &str); 4] = [
    (".node.yaml", "node"),
    (".module.yaml", "module"),
    (".system.yaml", "system"),
    (".parameter_set.yaml", "parameter_set"),
];

/// The design type a file name stands for.
pub fn design_type(filename: &str) -> Option<&'static str> {
    DESIGN_TYPE_BY_SUFFIX
        .iter()
        .find(|(suffix, _)| filename.ends_with(suffix))
        .map(|(_, design)| *design)
}

fn text(path: &Path) -> String {
    path.to_str().expect("path of a test is text").to_string()
}

/// Handle to one completed pipeline run's export tree.
#[derive(Debug)]
pub struct PipelineRun {
    pub workspace: PathBuf,
    pub out_root: PathBuf,
    pub system_name: String,
    /// The log records of the run.
    pub records: Vec<Record>,
}

impl PipelineRun {
    pub fn exports_dir(&self) -> PathBuf {
        self.out_root.join("exports").join(&self.system_name)
    }

    /// The exported structure of a mode.
    pub fn structure(&self, mode: &str) -> Value {
        let path = self.exports_dir().join("system_structure").join(format!("{mode}.json"));
        read_json(&path)
    }

    pub fn launcher_dir(&self, mode: &str) -> PathBuf {
        self.exports_dir().join("launcher").join(mode)
    }

    pub fn parameter_set_dir(&self, mode: &str) -> PathBuf {
        self.exports_dir().join("parameter_set").join(mode)
    }

    /// Path prefixes to strip from outputs before golden comparison.
    pub fn replacements(&self) -> Vec<(String, String)> {
        vec![
            (text(&self.out_root), "<OUT>".to_string()),
            (text(&self.workspace), "<WS>".to_string()),
        ]
    }

    /// Messages of the records of a level.
    pub fn messages(&self, level: Level) -> Vec<String> {
        messages(&self.records, level)
    }
}

/// A pipeline run that failed: the error the build process returned and the log records up to it. The last
/// error record is the rendered error, with the hints of the registry.
#[derive(Debug)]
pub struct PipelineFailure {
    pub error: Box<Error>,
    pub records: Vec<Record>,
}

impl PipelineFailure {
    /// The messages of the error records, one a line: what a build shows on stderr at the default print level.
    pub fn stderr(&self) -> String {
        let mut text = String::new();
        for record in self.records.iter().filter(|record| record.level >= Level::Error) {
            text.push_str(&record.message);
            text.push('\n');
        }
        text
    }
}

/// Messages of the records of a level.
pub fn messages(records: &[Record], level: Level) -> Vec<String> {
    records
        .iter()
        .filter(|record| record.level == level)
        .map(|record| record.message.clone())
        .collect()
}

/// The options of a pipeline run; the default is a non-strict build of the workspace exported under the
/// directory of the test.
#[derive(Clone, Debug, Default)]
pub struct RunOptions {
    /// Conditions tolerated in a general workspace are fatal.
    pub strict: bool,
    /// Path of a workspace.yaml.
    pub workspace_yaml: Option<String>,
    /// Root of the export; `<tmp>/out`, inside the recorded workspace root, by default.
    pub out_root: Option<PathBuf>,
    /// The deployment package; the one holding the target by default.
    pub package: Option<String>,
    /// Export the structure after each build stage.
    pub stage_snapshots: bool,
    /// Stop after the system structure and `unit_packages.json`.
    pub unit_packages_only: bool,
}

fn copy_tree(source: &Path, destination: &Path) {
    std::fs::create_dir_all(destination).expect("directory of the copy");
    for entry in std::fs::read_dir(source).expect("fixture directory") {
        let entry = entry.expect("fixture entry");
        let target = destination.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("copy of a fixture file");
        }
    }
}

/// Copy a fixture case into a temp workspace so runs never touch the repo tree.
pub fn stage_case(case_name: &str, tmp_path: &Path) -> PathBuf {
    let source = fixtures_dir().join(case_name);
    assert!(source.is_dir(), "no fixture case {}", source.display());
    let workspace = tmp_path.join("ws");
    copy_tree(&source, &workspace);
    workspace
}

/// The entries of a directory, in the order of their names.
fn sorted_entries(directory: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(directory)
        .expect("directory")
        .map(|entry| entry.expect("entry").path())
        .collect();
    entries.sort();
    entries
}

/// Every file below a directory, in the order of the paths.
pub fn files_below(directory: &Path) -> Vec<PathBuf> {
    fn collect(directory: &Path, found: &mut Vec<PathBuf>) {
        for path in sorted_entries(directory) {
            if path.is_dir() {
                collect(&path, found);
            } else {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    if directory.is_dir() {
        collect(directory, &mut found);
    }
    found.sort();
    found
}

/// Fabricate the manifest tree the collector produces.
///
/// Every immediate subdirectory of `workspace` is one design package. Paths are written absolute; the recorded
/// workspace root is the temp root covering both the design tree and the export output.
pub fn write_manifests(workspace: &Path, manifest_dir: &Path) {
    std::fs::create_dir_all(manifest_dir).expect("manifest directory");
    let mut package_map = String::new();
    for package_dir in sorted_entries(workspace).into_iter().filter(|path| path.is_dir()) {
        let name = text(Path::new(package_dir.file_name().expect("package name")));
        package_map.push_str(&format!(
            "  {}: {}\n",
            json::quote(&name),
            json::quote(&text(&package_dir))
        ));
        let mut entries = String::new();
        for design_file in files_below(&package_dir) {
            let file_name = text(Path::new(design_file.file_name().expect("file name")));
            if let Some(design) = design_type(&file_name) {
                entries.push_str(&format!(
                    "- path: {}\n  type: {design}\n",
                    json::quote(&text(&design_file))
                ));
            }
        }
        let entries = if entries.is_empty() {
            " []\n".to_string()
        } else {
            format!("\n{entries}")
        };
        let manifest = format!("deploy_config_files:{entries}package_name: {}\n", json::quote(&name));
        std::fs::write(manifest_dir.join(format!("{name}.yaml")), manifest).expect("manifest");
    }
    let package_map = if package_map.is_empty() {
        " {}\n".to_string()
    } else {
        format!("\n{package_map}")
    };
    let root = text(workspace.parent().expect("workspace below the directory of the test"));
    let document = format!("package_map:{package_map}workspace_root: {}\n", json::quote(&root));
    std::fs::write(manifest_dir.join("_package_map.yaml"), document).expect("package map");
}

/// Run the full pipeline (build, export, generate) in-process, non-strict and with the default options.
pub fn run_pipeline(workspace: &Path, target: &str, tmp_path: &Path) -> Result<PipelineRun, PipelineFailure> {
    run_pipeline_with(workspace, target, tmp_path, &RunOptions::default())
}

/// Run the full pipeline (build, export, generate) in-process.
///
/// `target` is a path relative to `workspace` (deployment/system/deployments file) or an absolute path / bare
/// entity name passed through unchanged. The manifests are written to `<tmp_path>/manifests`.
pub fn run_pipeline_with(
    workspace: &Path,
    target: &str,
    tmp_path: &Path,
    options: &RunOptions,
) -> Result<PipelineRun, PipelineFailure> {
    let manifest_dir = tmp_path.join("manifests");
    let out_root = options.out_root.clone().unwrap_or_else(|| tmp_path.join("out"));
    write_manifests(workspace, &manifest_dir);
    // A test may rewrite a design file to the same size within one timestamp tick and build again.
    awsd_model::parser::yaml_parser::yaml_parser().clear_cache();

    let target_path = workspace.join(target);
    let target_arg = if target_path.exists() {
        text(&target_path)
    } else {
        target.to_string()
    };

    let (outcome, records) = capture(|| {
        let mut config = deployment_config(
            &target_arg,
            &text(&manifest_dir),
            &text(&out_root),
            options.workspace_yaml.as_deref(),
            options.package.as_deref(),
        )?;
        config.strict = options.strict;
        config.stage_snapshots = options.stage_snapshots;
        build_configured(config, options.unit_packages_only)
    });
    if let Err(error) = outcome {
        return Err(PipelineFailure { error, records });
    }

    let exports = out_root.join("exports");
    let system_names: Vec<String> = if exports.is_dir() {
        sorted_entries(&exports)
            .iter()
            .map(|path| text(Path::new(path.file_name().expect("system name"))))
            .collect()
    } else {
        Vec::new()
    };
    assert_eq!(
        system_names.len(),
        1,
        "expected one exported system, got {system_names:?}"
    );
    Ok(PipelineRun {
        workspace: workspace.to_path_buf(),
        out_root,
        system_name: system_names[0].clone(),
        records,
    })
}

/// The JSON document of a file.
pub fn read_json(path: &Path) -> Value {
    let content = std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    json::loads(&content).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Make a payload run-independent: tokenize path prefixes.
pub fn normalize(value: &Value, replacements: &[(String, String)]) -> Value {
    match value {
        Value::Map(map) => Value::Map(
            map.iter()
                .map(|(key, item)| (key.clone(), normalize(item, replacements)))
                .collect(),
        ),
        Value::List(items) => Value::List(items.iter().map(|item| normalize(item, replacements)).collect()),
        Value::Str(text) => Value::Str(normalize_text(text, replacements)),
        other => other.clone(),
    }
}

pub fn normalize_text(text: &str, replacements: &[(String, String)]) -> String {
    let mut text = text.to_string();
    for (prefix, token) in replacements {
        text = text.replace(prefix, token);
    }
    text
}

/// A payload as text with sorted keys, as the golden files hold it.
pub fn dump_canonical(payload: &Value) -> String {
    json::dumps_sorted(payload, JsonStyle::Indent(2)) + "\n"
}

/// Compare text against a golden file, or rewrite the file when `AWSD_UPDATE_GOLDEN` is set.
pub fn golden_check(golden_path: &Path, actual_text: &str) {
    if std::env::var_os("AWSD_UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(golden_path.parent().expect("golden directory")).expect("golden directory");
        std::fs::write(golden_path, actual_text).expect("golden file");
        return;
    }
    assert!(
        golden_path.is_file(),
        "Missing golden file {}; run the tests with AWSD_UPDATE_GOLDEN=1 to create it",
        golden_path.display()
    );
    let expected = std::fs::read_to_string(golden_path).expect("golden file");
    assert!(
        actual_text == expected,
        "Output differs from golden {}; rerun with AWSD_UPDATE_GOLDEN=1 if the change is intended",
        golden_path.display()
    );
}

pub const NODE_TEMPLATE: &str = "\
autoware_system_design_format: 0.3.0
name: {name}.node
package:
  name: {package}
  provider: dummy
launch:
  plugin: dummy::{name}
subscribers: []
publishers: []
param_files: []
param_values: []
processes: []
";

pub const SYSTEM_TEMPLATE: &str = "\
autoware_system_design_format: 0.3.0
name: {name}.system
modes:
  - name: default
    description: Default mode
    default: true
components:
  - name: demo
    entity: {node}.node
    compute_unit: main_ecu
connections: []
";

/// Write a node of `NODE_TEMPLATE` into a package directory.
pub fn write_node(package_dir: &Path, name: &str, package: &str) -> PathBuf {
    std::fs::create_dir_all(package_dir).expect("package directory");
    let path = package_dir.join(format!("{name}.node.yaml"));
    let content = NODE_TEMPLATE.replace("{name}", name).replace("{package}", package);
    std::fs::write(&path, content).expect("node file");
    path
}

/// Write a system of `SYSTEM_TEMPLATE` into a package directory.
pub fn write_system(package_dir: &Path, name: &str, node: &str) -> PathBuf {
    std::fs::create_dir_all(package_dir).expect("package directory");
    let path = package_dir.join(format!("{name}.system.yaml"));
    let content = SYSTEM_TEMPLATE.replace("{name}", name).replace("{node}", node);
    std::fs::write(&path, content).expect("system file");
    path
}
