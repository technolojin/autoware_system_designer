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

//! Design file manifests the packages of a workspace install for a deployment build.

use awsd_base::paths::{canonical_path, resolve_manifest_path, PACKAGE_MAP_FILENAME, WORKSPACE_ROOT_KEY};
use awsd_base::{format_source, ospath, Error, Logger, Result, SourceLocation, Value};
use indexmap::IndexMap;

use crate::model::fields::{self, PyError};
use crate::parser::yaml_parser::{os_error_class, os_error_text, yaml_parser};

static LOGGER: Logger = Logger::new("autoware_system_designer.workspace.manifest");

/// Design files and package locations read from a manifest directory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceManifest {
    pub design_files: Vec<String>,
    /// Install share directory of each package.
    pub package_paths: IndexMap<String, String>,
    /// Source directory of each package the manifests record one for.
    pub package_source_paths: IndexMap<String, String>,
    /// Package owning each design file.
    pub file_package_map: IndexMap<String, String>,
    /// Workspace root recorded with the package map; None when unrecorded or gone.
    pub workspace_root: Option<String>,
}

/// The path a manifest gives: a text, as the path functions take no other value.
fn path_text(path: &Value) -> Result<&str> {
    path.as_str().ok_or_else(|| {
        Error::unexpected_class(
            "TypeError",
            format!("expected str, bytes or os.PathLike object, not {}", path.py_type_name()),
        )
    })
}

/// Workspace root recorded alongside the package map; None when unrecorded or gone.
pub fn read_workspace_root(manifest_dir: &str) -> Result<Option<String>> {
    let package_map_file = ospath::join2(manifest_dir, PACKAGE_MAP_FILENAME);
    if !ospath::is_file(&package_map_file) {
        return Ok(None);
    }
    let loaded = yaml_parser().load_config(&package_map_file);
    let recorded = loaded.and_then(|config| Ok(fields::get_or_null(&config, WORKSPACE_ROOT_KEY)?.clone()));
    let recorded = match recorded {
        Ok(recorded) => recorded,
        Err(error) => {
            LOGGER.warning(format!(
                "Failed to read manifest anchor from {package_map_file}: {error}"
            ));
            return Ok(None);
        }
    };
    if !recorded.truthy() {
        return Ok(None);
    }
    let is_directory = match &recorded {
        Value::Str(recorded) => ospath::is_dir(recorded),
        // A number names an open file of the process, which is no directory of the workspace.
        Value::Int(_) | Value::Bool(_) => false,
        other => {
            return Err(Error::unexpected_class(
                "TypeError",
                format!(
                    "stat: path should be string, bytes, os.PathLike or integer, not {}",
                    other.py_type_name()
                ),
            ));
        }
    };
    if !is_directory {
        LOGGER.warning(format!(
            "Recorded workspace root '{}' does not exist; resolving relative manifest paths against {manifest_dir}",
            recorded.py_str()
        ));
        return Ok(None);
    }
    // Canonical form so the export base matches the root re-derived on load.
    Ok(Some(canonical_path(&recorded.py_str())))
}

/// The directory of each package a manifest maps, relative ones joined to the anchor.
fn package_directories(mapping: &Value, anchor: &str) -> Result<Vec<(String, String)>> {
    let Value::Map(mapping) = mapping else {
        return Err(PyError::attribute(mapping, "items").into());
    };
    mapping
        .iter()
        .map(|(name, path)| Ok((name.py_str(), resolve_manifest_path(path_text(path)?, anchor))))
        .collect()
}

/// What the manifests read so far give.
#[derive(Default)]
struct Collected {
    system_list: Vec<String>,
    package_paths: IndexMap<String, String>,
    package_source_paths: IndexMap<String, String>,
    file_package_map: IndexMap<String, String>,
}

impl Collected {
    /// Read one manifest; what it gives before a fault stays.
    fn read(&mut self, entry: &str, manifest_file: &str, anchor: &str) -> Result<()> {
        let manifest_yaml = yaml_parser().load_config(manifest_file)?;

        // Load package map if available
        if fields::contains(&manifest_yaml, "package_map")? {
            let directories = package_directories(fields::item(&manifest_yaml, "package_map")?, anchor)?;
            self.package_paths.extend(directories);
        }
        let source_map = fields::get_or_null(&manifest_yaml, "source_map")?;
        if source_map.truthy() {
            self.package_source_paths
                .extend(package_directories(source_map, anchor)?);
        }

        // Allow the field to be empty or null without raising an error
        let files = match fields::get_or_null(&manifest_yaml, "deploy_config_files")? {
            Value::List(files) if !files.is_empty() => files,
            Value::Null | Value::List(_) => {
                LOGGER.debug(format!("Manifest '{entry}' has empty deploy_config_files; skipping."));
                return Ok(());
            }
            other => {
                let manifest_src = SourceLocation::file(ospath::pathlib_str(manifest_file));
                LOGGER.warning(format!(
                    "Manifest '{entry}' has unexpected type for deploy_config_files: <class '{}'>; skipping.{}",
                    other.py_type_name(),
                    format_source(Some(&manifest_src))
                ));
                return Ok(());
            }
        };
        let package_name = fields::get(&manifest_yaml, "package_name")?;
        for file in files {
            let Some(file_path) = file.as_map().and_then(|file| file.get("path")) else {
                continue;
            };
            if !file_path.truthy() {
                continue;
            }
            let file_path = resolve_manifest_path(path_text(file_path)?, anchor);
            if file_path.is_empty() {
                continue;
            }
            if !self.system_list.contains(&file_path) {
                self.system_list.push(file_path.clone());
            }
            match package_name {
                // A manifest naming no package leaves the file without one.
                Some(Value::Null) => {
                    self.file_package_map.shift_remove(&file_path);
                }
                Some(package_name) => {
                    self.file_package_map.insert(file_path, package_name.py_str());
                }
                None => {}
            }
        }
        Ok(())
    }
}

/// Read every manifest of `manifest_dir`; relative paths resolve against the recorded workspace root.
pub fn load_workspace_manifest(manifest_dir: &str) -> Result<WorkspaceManifest> {
    if !ospath::is_dir(manifest_dir) {
        return Err(Error::validation(format!(
            "System design manifest directory not found or not a directory: {manifest_dir}"
        )));
    }

    let workspace_root = read_workspace_root(manifest_dir)?;
    let anchor = workspace_root
        .as_deref()
        .filter(|root| !root.is_empty())
        .unwrap_or(manifest_dir);

    let mut collected = Collected::default();
    let entries = ospath::sorted_listdir(manifest_dir)
        .map_err(|error| Error::unexpected_class(os_error_class(&error), os_error_text(&error, manifest_dir)))?;
    for entry in entries {
        if !entry.ends_with(".yaml") {
            continue;
        }
        let manifest_file = ospath::join2(manifest_dir, &entry);
        if let Err(error) = collected.read(&entry, &manifest_file, anchor) {
            let manifest_src = SourceLocation::file(ospath::pathlib_str(&manifest_file));
            LOGGER.warning(format!(
                "Failed to load manifest {manifest_file}: {error}{}",
                format_source(Some(&manifest_src))
            ));
        }
    }
    if collected.system_list.is_empty() {
        return Err(Error::validation("No system design configuration files collected."));
    }
    Ok(WorkspaceManifest {
        design_files: collected.system_list,
        package_paths: collected.package_paths,
        package_source_paths: collected.package_source_paths,
        file_package_map: collected.file_package_map,
        workspace_root,
    })
}
