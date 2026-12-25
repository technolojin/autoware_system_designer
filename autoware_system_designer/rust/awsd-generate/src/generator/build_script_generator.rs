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

//! Shell scripts that build the packages each ECU of a mode needs.

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;

use indexmap::IndexMap;

use awsd_base::paths::export_path;
use awsd_base::{ospath, Logger, Result, Value};
use awsd_export::common::files;

static LOGGER: Logger = Logger::new("autoware_system_designer.generator.build_script_generator");

fn should_include_package(
    package: &str,
    package_resolution_by_name: Option<&IndexMap<String, Option<String>>>,
    packages_without_provider: Option<&BTreeSet<String>>,
) -> bool {
    if packages_without_provider.is_some_and(|packages| packages.contains(package)) {
        return true;
    }
    match package_resolution_by_name.filter(|resolutions| !resolutions.is_empty()) {
        None => true,
        Some(resolutions) => resolutions.get(package).and_then(Option::as_deref) == Some("source"),
    }
}

/// Text of a key of an instance when it holds a text that is not empty.
fn text<'a>(data: Option<&'a Value>, key: &str) -> Option<&'a str> {
    data.and_then(|data| data.get_str(key)).filter(|text| !text.is_empty())
}

/// Collect package names by ECU from serialized system structure data.
fn collect_packages_from_data(
    instance_data: &Value,
    packages_by_ecu: &mut IndexMap<String, BTreeSet<String>>,
    package_resolution_by_name: Option<&IndexMap<String, Option<String>>>,
    packages_without_provider: Option<&BTreeSet<String>>,
) {
    let design_only = instance_data.get("design_only").is_some_and(Value::truthy);
    if instance_data.get_str("entity_type") == Some("node") && !design_only {
        let pkg = text(instance_data.get("launcher"), "package").or_else(|| text(Some(instance_data), "package"));
        let compute_unit = text(Some(instance_data), "compute_unit");
        if let (Some(pkg), Some(compute_unit)) = (pkg, compute_unit) {
            if should_include_package(pkg, package_resolution_by_name, packages_without_provider) {
                packages_by_ecu
                    .entry(compute_unit.to_string())
                    .or_default()
                    .insert(pkg.to_string());
            }
        }
    }

    for child in instance_data.get("children").map_or(&[][..], Value::items) {
        collect_packages_from_data(
            child,
            packages_by_ecu,
            package_resolution_by_name,
            packages_without_provider,
        );
    }
}

/// `shlex.quote`: a word a POSIX shell reads as the text.
fn shell_quote(text: &str) -> String {
    if text.is_empty() {
        return "''".to_string();
    }
    let safe = |c: char| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c);
    if text.chars().all(safe) {
        return text.to_string();
    }
    format!("'{}'", text.replace('\'', "'\"'\"'"))
}

/// Generate shell scripts to build necessary packages for each ECU.
///
/// `deploy_data` is the instance data of each mode; `config_yaml_dir` is the path the package map names the
/// package of the system by.
pub fn generate_build_scripts(
    deploy_data: &IndexMap<String, Value>,
    output_root_dir: &str,
    deployment_name: &str,
    config_yaml_dir: &str,
    file_package_map: &IndexMap<String, String>,
    package_resolution_by_name: Option<&IndexMap<String, Option<String>>>,
    packages_without_provider: Option<&BTreeSet<String>>,
) -> Result<()> {
    LOGGER.info("Generating build scripts...");

    // The package containing the system definition, needed for the launch files.
    let system_pkg = file_package_map
        .get(config_yaml_dir)
        .filter(|package| !package.is_empty());

    for (mode_key, instance_data) in deploy_data {
        let mut packages_by_ecu: IndexMap<String, BTreeSet<String>> = IndexMap::new();

        collect_packages_from_data(
            instance_data,
            &mut packages_by_ecu,
            package_resolution_by_name,
            packages_without_provider,
        );

        let scripts_dir = export_path(
            output_root_dir,
            &["exports", deployment_name, "build_scripts", mode_key],
        )?;
        if !ospath::exists(&scripts_dir) {
            files::makedirs(&scripts_dir)?;
        }

        for (ecu, pkgs) in &mut packages_by_ecu {
            if pkgs.is_empty() {
                continue;
            }

            // Always include the system package (for launch files).
            if let Some(system_pkg) = system_pkg {
                pkgs.insert(system_pkg.clone());
            }

            let script_path = export_path(&scripts_dir, &[&format!("build_{ecu}.sh")])?;
            let quoted: Vec<String> = pkgs.iter().map(|pkg| shell_quote(pkg)).collect();
            let script = format!(
                "#!/bin/bash\n# Auto-generated build script for ECU: {ecu}\n# Mode: {mode_key}\n\ncolcon build \
                 --symlink-install --cmake-args -DCMAKE_BUILD_TYPE=Release --packages-up-to \\\n  {}\n",
                quoted.join(" \\\n  ")
            );
            files::write_text(&script_path, &script)?;

            std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755))
                .map_err(|error| files::os_error(&error, &script_path))?;
            LOGGER.info(format!("Generated build script: {script_path}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_quoted_for_the_shell() {
        assert_eq!(shell_quote("autoware_pkg-1.0"), "autoware_pkg-1.0");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\"'\"'s'");
        assert_eq!(shell_quote("é"), "'é'");
    }

    #[test]
    fn packages_are_included_by_resolution() {
        let mut resolutions = IndexMap::new();
        resolutions.insert("a".to_string(), Some("source".to_string()));
        resolutions.insert("b".to_string(), Some("installed".to_string()));
        let without: BTreeSet<String> = ["c".to_string()].into();
        assert!(should_include_package("a", Some(&resolutions), Some(&without)));
        assert!(!should_include_package("b", Some(&resolutions), Some(&without)));
        assert!(should_include_package("c", Some(&resolutions), Some(&without)));
        assert!(!should_include_package("d", Some(&resolutions), None));
        assert!(should_include_package("d", Some(&IndexMap::new()), None));
        assert!(should_include_package("d", None, None));
    }
}
