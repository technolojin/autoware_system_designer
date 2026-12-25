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

//! Artifacts of one built deployment and their manifest.
//!
//! The manifest (`deployment.json`) makes a finished export self-describing, so the artifacts load without a
//! build.
//!
//! The manifest holds what spans the modes of a deployment: its target, modes, deploy variants and E/E
//! architectures, and per-mode indexes (launch units, debug levels, component subsystems). The system structure
//! file of a mode holds what the mode resolves: its units with their communication domains, bridges, peripherals
//! and instances. The unit list of the manifest is the index over every mode, for consumers that list or launch
//! units without loading a mode; a consumer of one mode reads the units of its structure file.

use std::collections::HashSet;
use std::rc::Rc;

use indexmap::IndexMap;

use awsd_base::json::{self, JsonStyle};
use awsd_base::paths::{
    contract_workspace_paths, derive_workspace_root, expand_workspace_paths, has_workspace_token, WORKSPACE_ROOT_ENV,
};
use awsd_base::{Error, Map, Result, Value};
use awsd_model::model::export_schema::SCHEMA_VERSION;
use awsd_model::model::fields::item;
use awsd_model::model::serde::Dump;
use awsd_model::registry::config_registry::ConfigRegistry;
use awsd_model::subsystem::reader::{SubsystemConfig, KIND_SYSTEM};
use awsd_model::subsystem::system::ComponentSubsystemFiles;

use crate::common::export_layout::ExportLayout;
use crate::common::files;

/// Everything a generator needs about one built deployment.
#[derive(Clone, Debug)]
pub struct BuildArtifacts {
    pub layout: ExportLayout,
    pub system_file: String,
    pub deployment_package_path: String,
    pub deployment_package_name: Option<String>,
    pub argument_names: Vec<String>,
    /// Deploy variants, each a mapping of `name` and `arguments`.
    pub deploy_variants: Vec<Value>,
    pub default_mode: String,
    pub mode_keys: Vec<String>,
    /// Compute units any mode declares, each as the default mode or else the first mode declaring it resolves
    /// it; empty for designs that only tag components.
    pub compute_units: Vec<Value>,
    /// Units each mode gets launchers for; the launchable set export consumers list.
    pub launch_units: IndexMap<String, Vec<String>>,
    /// Debug level each mode is built at; a launch may lower it.
    pub debug_levels: IndexMap<String, String>,
    /// E/E architectures the deployment declares the system for, resolved against its compute units.
    pub ee_architectures: Vec<Value>,
    pub file_package_map: IndexMap<String, String>,
    pub package_resolution_by_name: IndexMap<String, Option<String>>,
    pub packages_without_provider: Vec<String>,
    /// A system, or a subsystem; the subsystem record is its launch-file interface.
    pub kind: String,
    pub subsystem: Option<Map>,
    /// Parsed subsystem file; absent for a system and when artifacts are loaded from a manifest.
    pub subsystem_config: Option<SubsystemConfig>,
    /// Launch-file interface of each component of a system as a subsystem, by mode and component.
    pub component_subsystems: IndexMap<String, IndexMap<String, Value>>,
    /// Subsystem file of each component by mode; absent when artifacts are loaded from a manifest.
    pub component_subsystem_files: IndexMap<String, IndexMap<String, ComponentSubsystemFiles>>,
    /// Base for tokenized paths in the export files; kept out of the manifest and re-derived on load so
    /// exports stay machine-independent.
    pub workspace_root: Option<String>,
    /// Build-time diagnostics; absent when artifacts are loaded from a manifest.
    pub config_registry: Option<Rc<ConfigRegistry>>,
    /// Design files and system-level parameter files the build of each mode read.
    pub read_files: IndexMap<String, Vec<String>>,
    pub system_structure_snapshots: IndexMap<String, Value>,
}

impl BuildArtifacts {
    /// Artifacts of a system before any mode is built: every index is empty and the default mode is `default`.
    pub fn new(
        layout: ExportLayout,
        system_file: impl Into<String>,
        deployment_package_path: impl Into<String>,
        deployment_package_name: Option<String>,
        argument_names: Vec<String>,
        deploy_variants: Vec<Value>,
    ) -> BuildArtifacts {
        BuildArtifacts {
            layout,
            system_file: system_file.into(),
            deployment_package_path: deployment_package_path.into(),
            deployment_package_name,
            argument_names,
            deploy_variants,
            default_mode: "default".to_string(),
            mode_keys: Vec::new(),
            compute_units: Vec::new(),
            launch_units: IndexMap::new(),
            debug_levels: IndexMap::new(),
            ee_architectures: Vec::new(),
            file_package_map: IndexMap::new(),
            package_resolution_by_name: IndexMap::new(),
            packages_without_provider: Vec::new(),
            kind: KIND_SYSTEM.to_string(),
            subsystem: None,
            subsystem_config: None,
            component_subsystems: IndexMap::new(),
            component_subsystem_files: IndexMap::new(),
            workspace_root: None,
            config_registry: None,
            read_files: IndexMap::new(),
            system_structure_snapshots: IndexMap::new(),
        }
    }

    pub fn name(&self) -> &str {
        self.layout.system_name()
    }
}

fn texts(items: &[String]) -> Value {
    Value::List(items.iter().map(|text| Value::from(text.as_str())).collect())
}

fn optional(text: &Option<String>) -> Value {
    text.as_deref().map_or(Value::Null, Value::from)
}

impl Dump for BuildArtifacts {
    /// The manifest fields; what only a build holds (registry, snapshots, read files, workspace root, parsed
    /// subsystem files) is working state.
    fn dump(&self) -> Value {
        let mut data = Map::new();
        let mut layout = Map::new();
        layout.insert("output_root_dir", self.layout.output_root_dir());
        layout.insert("system_name", self.layout.system_name());
        data.insert("layout", layout);
        data.insert("system_file", self.system_file.as_str());
        data.insert("deployment_package_path", self.deployment_package_path.as_str());
        data.insert("deployment_package_name", optional(&self.deployment_package_name));
        data.insert("argument_names", texts(&self.argument_names));
        data.insert("deploy_variants", self.deploy_variants.clone());
        data.insert("default_mode", self.default_mode.as_str());
        data.insert("mode_keys", texts(&self.mode_keys));
        data.insert("compute_units", self.compute_units.clone());
        let launch_units: Map = self
            .launch_units
            .iter()
            .map(|(mode, units)| (Value::from(mode.as_str()), texts(units)))
            .collect();
        data.insert("launch_units", launch_units);
        let debug_levels: Map = self
            .debug_levels
            .iter()
            .map(|(mode, level)| (Value::from(mode.as_str()), Value::from(level.as_str())))
            .collect();
        data.insert("debug_levels", debug_levels);
        data.insert("ee_architectures", self.ee_architectures.clone());
        let file_package_map: Map = self
            .file_package_map
            .iter()
            .map(|(file, package)| (Value::from(file.as_str()), Value::from(package.as_str())))
            .collect();
        data.insert("file_package_map", file_package_map);
        let resolutions: Map = self
            .package_resolution_by_name
            .iter()
            .map(|(package, resolution)| (Value::from(package.as_str()), optional(resolution)))
            .collect();
        data.insert("package_resolution_by_name", resolutions);
        data.insert("packages_without_provider", texts(&self.packages_without_provider));
        data.insert("kind", self.kind.as_str());
        data.insert("subsystem", self.subsystem.clone().map_or(Value::Null, Value::Map));
        let component_subsystems: Map = self
            .component_subsystems
            .iter()
            .map(|(mode, records)| {
                let records: Map = records
                    .iter()
                    .map(|(name, record)| (Value::from(name.as_str()), record.clone()))
                    .collect();
                (Value::from(mode.as_str()), Value::Map(records))
            })
            .collect();
        data.insert("component_subsystems", component_subsystems);
        Value::Map(data)
    }
}

/// Write the artifacts manifest that makes the export self-describing.
pub fn save_artifacts_manifest(artifacts: &BuildArtifacts) -> Result<String> {
    let path = artifacts.layout.artifacts_manifest();
    let mut payload = Map::new();
    payload.insert("schema_version", SCHEMA_VERSION);
    if let Value::Map(fields) = artifacts.dump() {
        payload.extend(fields);
    }
    let payload = contract_workspace_paths(&Value::Map(payload), artifacts.workspace_root.as_deref());
    files::make_parent_dirs(&path)?;
    files::write_text(&path, &json::dumps(&payload, JsonStyle::Indent(2)))?;
    Ok(path)
}

/// What reads the fields of a manifest into their types; a field of another shape is refused.
struct Manifest<'a> {
    path: &'a str,
    payload: &'a Value,
}

impl Manifest<'_> {
    fn refused(&self, key: &str, expected: &str) -> Box<Error> {
        Error::unexpected(format!("{}: '{key}' is no {expected}", self.path))
    }

    fn text(&self, key: &str, value: &Value) -> Result<String> {
        value
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| self.refused(key, "string"))
    }

    fn optional_text(&self, key: &str, value: &Value) -> Result<Option<String>> {
        match value {
            Value::Null => Ok(None),
            other => self.text(key, other).map(Some),
        }
    }

    fn text_list(&self, key: &str, value: &Value) -> Result<Vec<String>> {
        match value {
            Value::List(items) => items.iter().map(|item| self.text(key, item)).collect(),
            _ => Err(self.refused(key, "list of strings")),
        }
    }

    fn list(&self, key: &str) -> Result<Vec<Value>> {
        match self.payload.get(key) {
            None => Ok(Vec::new()),
            Some(Value::List(items)) => Ok(items.clone()),
            Some(_) => Err(self.refused(key, "list")),
        }
    }

    fn texts(&self, key: &str) -> Result<Vec<String>> {
        self.payload
            .get(key)
            .map_or_else(|| Ok(Vec::new()), |value| self.text_list(key, value))
    }

    /// A mapping by string, each value read by `read`.
    fn mapping<T>(&self, key: &str, read: impl Fn(&Value) -> Result<T>) -> Result<IndexMap<String, T>> {
        match self.payload.get(key) {
            None => Ok(IndexMap::new()),
            Some(Value::Map(map)) => map
                .iter()
                .map(|(name, value)| Ok((self.text(key, name)?, read(value)?)))
                .collect(),
            Some(_) => Err(self.refused(key, "mapping")),
        }
    }
}

/// Reconstruct artifacts from an exported manifest (no registry, no snapshots).
pub fn load_build_artifacts(output_root_dir: &str, system_name: &str) -> Result<BuildArtifacts> {
    let layout = ExportLayout::new(output_root_dir, system_name)?;
    let path = layout.artifacts_manifest();
    let payload = json::loads_python(&files::read_text(&path)?)
        .map_err(|message| Error::unexpected_class("json.decoder.JSONDecodeError", message))?;
    let tokenized_dir = match payload.get("deployment_package_path") {
        None => "",
        Some(Value::Str(directory)) => directory,
        Some(_) => "",
    };
    let workspace_root = derive_workspace_root(output_root_dir, tokenized_dir);
    if workspace_root.is_none() && has_workspace_token(&payload) {
        return Err(Error::deployment(format!(
            "Cannot locate the workspace root for tokenized paths in {path}; set {WORKSPACE_ROOT_ENV} to the \
             workspace root directory."
        )));
    }
    let payload = expand_workspace_paths(&payload, workspace_root.as_deref());
    let manifest = Manifest {
        path: &path,
        payload: &payload,
    };
    let system_file = manifest.text("system_file", item(&payload, "system_file")?)?;
    let deployment_package_path =
        manifest.text("deployment_package_path", item(&payload, "deployment_package_path")?)?;
    let deployment_package_name = match payload.get("deployment_package_name") {
        None => None,
        Some(name) => manifest.optional_text("deployment_package_name", name)?,
    };
    let default_mode = match payload.get("default_mode") {
        None => "default".to_string(),
        Some(mode) => manifest.text("default_mode", mode)?,
    };
    let kind = match payload.get("kind") {
        None => KIND_SYSTEM.to_string(),
        Some(kind) => manifest.text("kind", kind)?,
    };
    let subsystem = match payload.get("subsystem") {
        None | Some(Value::Null) => None,
        Some(Value::Map(record)) => Some(record.clone()),
        Some(_) => return Err(manifest.refused("subsystem", "mapping")),
    };
    let component_subsystems = manifest.mapping("component_subsystems", |records| match records {
        Value::Map(records) => records
            .iter()
            .map(|(name, record)| Ok((manifest.text("component_subsystems", name)?, record.clone())))
            .collect::<Result<IndexMap<String, Value>>>(),
        _ => Err(manifest.refused("component_subsystems", "mapping of mappings")),
    })?;
    Ok(BuildArtifacts {
        workspace_root,
        default_mode,
        mode_keys: manifest.texts("mode_keys")?,
        compute_units: manifest.list("compute_units")?,
        launch_units: manifest.mapping("launch_units", |units| manifest.text_list("launch_units", units))?,
        debug_levels: manifest.mapping("debug_levels", |level| manifest.text("debug_levels", level))?,
        ee_architectures: manifest.list("ee_architectures")?,
        file_package_map: manifest.mapping("file_package_map", |package| manifest.text("file_package_map", package))?,
        package_resolution_by_name: manifest.mapping("package_resolution_by_name", |resolution| {
            manifest.optional_text("package_resolution_by_name", resolution)
        })?,
        packages_without_provider: manifest.texts("packages_without_provider")?,
        kind,
        subsystem,
        component_subsystems,
        ..BuildArtifacts::new(
            layout,
            system_file,
            deployment_package_path,
            deployment_package_name,
            manifest.texts("argument_names")?,
            manifest.list("deploy_variants")?,
        )
    })
}

/// Launch arguments of a deployment: the system arguments, then those its deploys set.
pub fn deploy_argument_names(artifacts: &BuildArtifacts) -> Vec<String> {
    let mut variable_names: Vec<String> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();

    for name in &artifacts.argument_names {
        if seen.insert(name) {
            variable_names.push(name.clone());
        }
    }

    for deploy_item in &artifacts.deploy_variants {
        for argument in deploy_item.get("arguments").map_or(&[][..], Value::items) {
            let Some(name) = argument.get_str("name").filter(|name| !name.is_empty()) else {
                continue;
            };
            if seen.insert(name) {
                variable_names.push(name.to_string());
            }
        }
    }
    variable_names
}

#[cfg(test)]
mod tests {
    use super::*;
    use awsd_base::{vlist, vmap};

    fn artifacts(root: &str) -> BuildArtifacts {
        let mut artifacts = BuildArtifacts::new(
            ExportLayout::new(root, "Fleet").unwrap(),
            format!("{root}/ws/fleet_pkg/Fleet.system.yaml"),
            root,
            Some("fleet_pkg".to_string()),
            vec!["mode".to_string(), "mode".to_string()],
            vec![
                vmap! {"name" => "a", "arguments" => vlist![
                vmap!{"name" => "vehicle_id", "value" => "veh_a"}, "text", vmap!{"name" => ""},
                vmap!{"name" => 1i64}, vmap!{"name" => "mode"}]},
                vmap! {"name" => "b"},
            ],
        );
        artifacts.mode_keys = vec!["default".to_string()];
        artifacts
            .launch_units
            .insert("default".to_string(), vec!["main_ecu".to_string()]);
        artifacts.debug_levels.insert("default".to_string(), "full".to_string());
        artifacts
            .package_resolution_by_name
            .insert("fleet_pkg".to_string(), None);
        artifacts
            .component_subsystems
            .insert("default".to_string(), IndexMap::new());
        artifacts
    }

    #[test]
    fn deploy_arguments_follow_the_system_arguments() {
        assert_eq!(deploy_argument_names(&artifacts("/out")), ["mode", "vehicle_id"]);
    }

    #[test]
    fn a_manifest_is_read_back_as_it_was_written() {
        let root = std::env::temp_dir().join(format!("awsd-artifacts-{}", std::process::id()));
        let root = root.to_str().unwrap();
        let written = artifacts(root);
        let path = save_artifacts_manifest(&written).unwrap();
        assert_eq!(path, format!("{root}/exports/Fleet/deployment.json"));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("{\n  \"schema_version\": \"2.1\",\n  \"layout\": {\n    \"output_root_dir\": "));
        assert!(
            text.ends_with("\"component_subsystems\": {\n    \"default\": {}\n  }\n}"),
            "{text}"
        );

        let read = load_build_artifacts(root, "Fleet").unwrap();
        assert_eq!(read.dump(), written.dump());
        assert!(read.config_registry.is_none() && read.workspace_root.is_none());

        std::fs::write(
            &path,
            text.replace("\"mode_keys\": [\n    \"default\"\n  ]", "\"mode_keys\": 1"),
        )
        .unwrap();
        let error = load_build_artifacts(root, "Fleet").unwrap_err();
        assert_eq!(error.message, format!("{path}: 'mode_keys' is no list of strings"));
        std::fs::write(&path, "{}").unwrap();
        assert_eq!(
            load_build_artifacts(root, "Fleet").unwrap_err().message,
            "'system_file'"
        );
        std::fs::remove_dir_all(root).unwrap();
        let error = load_build_artifacts(root, "Fleet").unwrap_err();
        assert_eq!(error.message, format!("[Errno 2] No such file or directory: '{path}'"));
    }
}
