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

//! Parameter values and parameter file paths of an instance in their resolved form.

use awsd_base::common::parameter_types::{coerce_numeric_value, normalize_type_name, NumericError, NumericErrorKind};
use awsd_base::{format_source, ospath, Error, Logger, Result, SourceLocation, Value};
use awsd_model::registry::config_registry::ConfigRegistry;

use super::parameter_manager::ParameterManager;
use super::parameter_resolver::ParameterResolver;

static LOGGER: Logger = Logger::new("autoware_system_designer.builder.parameters.parameter_paths");

/// A value of a declared numeric type that cannot be read as that type is a parameter configuration error at
/// `source`; any other failure of the conversion is passed on.
pub(crate) fn numeric_error(error: NumericError, source: Option<&SourceLocation>) -> Box<Error> {
    if error.is_value_error() {
        return Error::parameter_configuration(format!("{error}{}", format_source(source)));
    }
    let class = match error.kind {
        NumericErrorKind::Overflow => "OverflowError",
        NumericErrorKind::InvalidOperation => "InvalidOperation",
        _ => "ValueError",
    };
    Error::unexpected_class(class, error.message)
}

/// Start of the path a parameter file holds when a parameter set gives it as something other than text.
const NON_TEXT_PATH: &str = "\0path given as ";

/// The path a parameter file holds for a path that is no text: the type of the value and its text.
pub(crate) fn non_text_path(value: &Value) -> String {
    format!("{NON_TEXT_PATH}{}\0{}", value.py_type_name(), value.py_str())
}

/// The type and the text of a path that is no text.
fn non_text_parts(path: &str) -> Option<(&str, &str)> {
    path.strip_prefix(NON_TEXT_PATH)?.split_once('\0')
}

/// A parameter file path as messages show it.
pub(crate) fn path_text(path: &str) -> &str {
    non_text_parts(path).map_or(path, |(_, text)| text)
}

impl ParameterManager<'_> {
    /// Get package name from instance launch_manager.
    pub(crate) fn get_package_name(&self) -> Option<String> {
        if !self.instance.is_node() {
            return None;
        }
        self.instance
            .launch_manager()
            .map(|launch_manager| launch_manager.package_name().to_string())
    }

    pub(crate) fn normalize_parameter_value(
        &self,
        param_value: Value,
        param_type: &Value,
        source: Option<&SourceLocation>,
    ) -> Result<Value> {
        let Some(type_name) = normalize_type_name(param_type).filter(|type_name| !type_name.is_empty()) else {
            return Ok(param_value);
        };
        coerce_numeric_value(&param_value, Some(&type_name)).map_err(|error| numeric_error(error, source))
    }

    /// Resolve parameter file path with package prefix if needed.
    ///
    /// `package_name` is the ROS package name for default parameters, `is_override` is true for override
    /// parameter files and false for default ones, `config_registry` looks up package paths, and `resolver` is
    /// the substitution scope to resolve against, the resolver of the instance without one.
    pub(crate) fn resolve_parameter_file_path(
        &self,
        path: &str,
        package_name: Option<&str>,
        is_override: bool,
        config_registry: Option<&ConfigRegistry>,
        resolver: Option<&ParameterResolver>,
    ) -> Result<String> {
        match non_text_parts(path) {
            Some(("NoneType", _)) => {
                return Err(Error::parameter_configuration(format!(
                    "path is None. package_name: {}, node_path: {}, path: None",
                    package_name.unwrap_or("None"),
                    self.instance.try_path()?
                )))
            }
            Some((type_name, _)) => {
                return Err(Error::unexpected_class(
                    "AttributeError",
                    format!("'{type_name}' object has no attribute 'startswith'"),
                ))
            }
            None => {}
        }

        // Resolve any substitutions in the path first
        let instance_resolver = self.parameter_resolver();
        let active_resolver = resolver.or(instance_resolver.as_deref());
        let path = match active_resolver {
            Some(active_resolver) => active_resolver.resolve_string(path, None),
            None => path.to_string(),
        };

        // If path is now absolute, return it
        if path.starts_with('/') {
            return Ok(path);
        }

        // A leading substitution left unresolved ($(find-pkg-share ...), a launch-time $(var ...))
        // roots the path itself, so it is not relative to the node package.
        if path.starts_with("$(") {
            return Ok(path);
        }

        // Check if this is a default parameter file (not override)
        let is_default_file = !is_override;
        let package_name = package_name.filter(|package_name| !package_name.is_empty());

        // If we have config_registry and it's a parameter file, try to resolve to absolute path
        if let (true, Some(package_name), Some(config_registry)) = (is_default_file, package_name, config_registry) {
            if let Some(pkg_path) = config_registry
                .get_package_path(package_name)
                .filter(|path| !path.is_empty())
            {
                let resolved_path = ospath::join2(pkg_path, &path);
                if ospath::exists(&resolved_path) {
                    return Ok(resolved_path);
                }

                // Fallback: Check if it's a generated file in install directory
                // This handles cases where config files are generated during build (e.g. from schema)
                // and are not present in the source directory.
                // Iterate up to find a directory containing 'src' and 'install' (workspace root)
                let mut current_dir = pkg_path;
                let mut workspace_root = None;
                while current_dir.chars().count() > 1 {
                    if ospath::exists(&ospath::join2(current_dir, "src"))
                        && ospath::exists(&ospath::join2(current_dir, "install"))
                    {
                        workspace_root = Some(current_dir);
                        break;
                    }
                    current_dir = ospath::dirname(current_dir);
                }

                if let Some(workspace_root) = workspace_root {
                    // Construct install path: install/<package>/share/<package>/<path>
                    let install_path =
                        ospath::join(workspace_root, &["install", package_name, "share", package_name, &path]);
                    if ospath::exists(&install_path) {
                        LOGGER.debug(format!("Resolved generated parameter file in install: {install_path}"));
                        return Ok(install_path);
                    }
                }

                return Ok(resolved_path);
            }
        }

        // For parameter files without registry (or fallback), add package prefix for launch file
        if let (true, Some(package_name)) = (is_default_file, package_name) {
            return Ok(format!("$(find-pkg-share {package_name})/{path}"));
        }

        // For overrides or when no package name, return as-is
        Ok(path)
    }
}
