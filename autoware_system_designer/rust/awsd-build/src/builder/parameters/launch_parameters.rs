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

//! Parameters and parameter files of an instance as its launcher takes them.

use std::sync::OnceLock;

use awsd_base::{Logger, Map, Result, Value};
use awsd_model::model::export_schema::{LauncherParamFileData, LauncherParamValueData};
use awsd_model::model::parameters::{parameter_type_to_str, Parameter, ParameterFile, ParameterType};
use indexmap::IndexMap;
use regex::{Captures, Regex};

use super::parameter_resolver::ParameterResolver;

static LOGGER: Logger = Logger::new("autoware_system_designer.builder.parameters.launch_parameters");

/// `$(find-pkg-share <name>)` with a plain package name; a nested substitution in the name is resolved at
/// launch.
fn find_pkg_share_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r"\$\(find-pkg-share[\s\x1c-\x1f]+([^()$\s\x1c-\x1f]+)[\s\x1c-\x1f]*\)").expect("pattern")
    })
}

/// Whether a resolved path still carries a substitution.
pub fn has_substitution(path: Option<&str>) -> bool {
    path.is_some_and(|path| path.contains("$("))
}

/// Whether a resolved path carries a substitution the build cannot expand.
///
/// find-pkg-share of a plain name is expandable when the package is known; without a package list every
/// plain name counts as known.
pub fn has_launch_time_substitution(path: Option<&str>, known_packages: Option<&IndexMap<String, String>>) -> bool {
    let expanded = find_pkg_share_pattern().replace_all(path.unwrap_or(""), |caps: &Captures| {
        if known_packages.map_or(true, |known| known.contains_key(&caps[1])) {
            String::new()
        } else {
            caps[0].to_string()
        }
    });
    has_substitution(Some(&expanded))
}

fn is_empty_list(value: &Value) -> bool {
    value.as_list().is_some_and(Vec::is_empty)
}

fn file_record(param_file: &ParameterFile, resolved_path: String) -> LauncherParamFileData {
    let mut entry = Map::new();
    entry.insert("name", param_file.name.clone());
    entry.insert("path", resolved_path);
    entry.insert("allow_substs", param_file.allow_substs);
    entry.insert("parameter_type", parameter_type_to_str(Some(param_file.parameter_type)));
    Value::Map(entry)
}

/// Parameters and parameter files of an instance as its launcher takes them.
///
/// The parameter manager of an instance gives what the methods read: its parameters, its parameter files,
/// its resolver, the package of its node and the resolution of a parameter file path.
pub trait LaunchParameters {
    /// The parameters of the instance, in the order they were set.
    fn parameter_list(&self) -> &[Parameter];

    /// The parameter files of the instance, in the order they were added.
    fn parameter_file_list(&self) -> &[ParameterFile];

    /// The resolver of the instance; None for an instance that has none.
    fn parameter_resolver(&self) -> Option<&ParameterResolver>;

    /// Package of the node of the instance; None for an instance that is no node.
    fn get_package_name(&self) -> Option<String>;

    /// Path of a parameter file with its substitutions resolved and, where it applies, the package prefix.
    fn resolve_parameter_file_path(&self, path: &str, package_name: Option<&str>, is_override: bool) -> Result<String>;

    /// Get all parameters for launcher generation.
    ///
    /// Returns list of parameter dicts with name, value, and parameter_type. Global parameters are returned
    /// first (applied first in launcher), followed by other parameters. Higher priority parameters will
    /// override lower priority ones.
    fn get_parameters_for_launch(&self) -> Vec<LauncherParamValueData> {
        let mut result = Vec::new();

        // Priority order: a smaller enum value is lower priority and comes earlier in the launcher.
        let mut ordered: Vec<&Parameter> = self.parameter_list().iter().collect();
        ordered.sort_by_key(|param| param.parameter_type.value());

        // ROS parameter files cannot represent empty arrays; an empty-list value crashes the rcl parser at
        // node startup. Entries with empty-list values are never emitted, and when the effective
        // (highest-priority) value of a name is empty, every entry of that name is omitted so the node's
        // declared default applies.
        let mut effective: IndexMap<&str, &Value> = IndexMap::new();
        for param in &ordered {
            if !param.value.is_null() {
                effective.insert(&param.name, &param.value);
            }
        }
        let omitted_names: Vec<&str> = effective
            .iter()
            .filter(|(_, value)| is_empty_list(value))
            .map(|(name, _)| *name)
            .collect();
        for name in &omitted_names {
            LOGGER.debug(format!(
                "Parameter '{name}' resolves to an empty list; omitted so the node default applies."
            ));
        }

        // Add regular parameters
        for param in ordered {
            if omitted_names.contains(&param.name.as_str()) || is_empty_list(&param.value) {
                continue;
            }
            if !param.value.is_null() {
                let mut entry = Map::new();
                entry.insert("name", param.name.clone());
                entry.insert("value", param.value.clone());
                entry.insert("type", param.data_type.clone());
                entry.insert("parameter_type", parameter_type_to_str(Some(param.parameter_type)));
                // Present only for a value whose substitutions are text.
                if !param.allow_substs {
                    entry.insert("allow_substs", false);
                }
                result.push(Value::Map(entry));
            }
        }

        result
    }

    /// Get all parameter files for launcher generation.
    ///
    /// Returns list of parameter file dicts with name, path, allow_substs, and parameter_type.
    fn get_parameter_files_for_launch(&self) -> Result<Vec<LauncherParamFileData>> {
        let mut result = Vec::new();
        for param_file in self.parameter_file_list() {
            let resolved_path = self.resolve_parameter_file_path(
                &param_file.path,
                self.get_package_name().as_deref(),
                param_file.is_override,
            )?;
            // Default files are expanded into individual values, except those only resolvable at launch
            // time.
            if param_file.parameter_type == ParameterType::DefaultFile
                && !self.is_launch_time_path(Some(&resolved_path))
            {
                continue;
            }
            result.push(file_record(param_file, resolved_path));
        }
        Ok(result)
    }

    /// Whether a parameter file is loaded at launch: its path keeps a substitution the build cannot expand.
    fn is_launch_time_path(&self, path: Option<&str>) -> bool {
        let known = self.parameter_resolver().map(ParameterResolver::package_paths);
        has_launch_time_substitution(path, known)
    }

    /// Get parameter files whose path keeps launch-time substitutions, in priority order.
    ///
    /// Such files cannot be expanded at build time, so the launcher loads them as files.
    fn get_launch_time_parameter_files(&self) -> Result<Vec<LauncherParamFileData>> {
        let mut result = Vec::new();
        let mut ordered: Vec<&ParameterFile> = self.parameter_file_list().iter().collect();
        ordered.sort_by_key(|param_file| param_file.parameter_type.value());
        for param_file in ordered {
            let resolved_path = self.resolve_parameter_file_path(
                &param_file.path,
                self.get_package_name().as_deref(),
                param_file.is_override,
            )?;
            if !self.is_launch_time_path(Some(&resolved_path)) {
                continue;
            }
            result.push(file_record(param_file, resolved_path));
        }
        Ok(result)
    }
}
