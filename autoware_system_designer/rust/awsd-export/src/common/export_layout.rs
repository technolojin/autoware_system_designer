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

//! Directory contract of one exported system under `<output_root>/exports/<name>/`.

use awsd_base::ospath;
use awsd_base::paths::validate_path_segment;
use awsd_base::Result;

/// Artifacts manifest; sits beside the per-mode directories so no mode name can claim it.
pub const ARTIFACTS_FILENAME: &str = "deployment.json";
/// Packages of each compute unit per mode.
pub const UNIT_PACKAGES_FILENAME: &str = "unit_packages.json";

/// Path scheme shared by the build, the generators, and export consumers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportLayout {
    output_root_dir: String,
    system_name: String,
}

impl ExportLayout {
    /// The layout of `system_name` under `output_root_dir`; the name has to be usable as a path segment.
    pub fn new(output_root_dir: impl Into<String>, system_name: impl Into<String>) -> Result<ExportLayout> {
        let system_name = system_name.into();
        validate_path_segment(&system_name, "system name")?;
        Ok(ExportLayout {
            output_root_dir: output_root_dir.into(),
            system_name,
        })
    }

    pub fn output_root_dir(&self) -> &str {
        &self.output_root_dir
    }

    pub fn system_name(&self) -> &str {
        &self.system_name
    }

    pub fn exports_dir(&self) -> String {
        ospath::join(&self.output_root_dir, &["exports", &self.system_name])
    }

    pub fn launcher_dir(&self) -> String {
        ospath::join2(&self.exports_dir(), "launcher/")
    }

    /// Launcher tree, relative to the package share directory.
    pub fn launcher_dir_in_package(&self) -> String {
        format!("exports/{}/launcher", self.system_name)
    }

    /// Subsystem files of the system components per mode, relative to the package share directory.
    pub fn subsystem_dir_in_package(&self) -> String {
        format!("exports/{}/subsystem", self.system_name)
    }

    pub fn subsystem_dir(&self) -> String {
        ospath::join2(&self.output_root_dir, &self.subsystem_dir_in_package())
    }

    /// Reference system measurements the design is compared against.
    pub fn latency_dir(&self) -> String {
        ospath::join2(&self.exports_dir(), "latency/")
    }

    /// Parameter files of a subsystem launch file, relative to the package share directory.
    pub fn config_dir_in_package(&self) -> String {
        format!("exports/{}/config", self.system_name)
    }

    pub fn config_dir(&self) -> String {
        ospath::join2(&self.output_root_dir, &self.config_dir_in_package())
    }

    /// Generated domain bridge configurations per mode, relative to the package share directory.
    pub fn domain_bridge_dir_in_package(&self) -> String {
        format!("exports/{}/domain_bridge", self.system_name)
    }

    pub fn domain_bridge_dir(&self) -> String {
        ospath::join2(&self.output_root_dir, &self.domain_bridge_dir_in_package())
    }

    pub fn parameter_set_dir(&self) -> String {
        ospath::join2(&self.exports_dir(), "parameter_set/")
    }

    pub fn system_structure_dir(&self) -> String {
        ospath::join2(&self.exports_dir(), "system_structure/")
    }

    pub fn artifacts_manifest(&self) -> String {
        ospath::join2(&self.exports_dir(), ARTIFACTS_FILENAME)
    }

    pub fn unit_packages_file(&self) -> String {
        ospath::join2(&self.exports_dir(), UNIT_PACKAGES_FILENAME)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_follow_the_contract() {
        let layout = ExportLayout::new("/out", "Sys").unwrap();
        assert_eq!(layout.exports_dir(), "/out/exports/Sys");
        assert_eq!(layout.launcher_dir(), "/out/exports/Sys/launcher/");
        assert_eq!(layout.launcher_dir_in_package(), "exports/Sys/launcher");
        assert_eq!(layout.subsystem_dir(), "/out/exports/Sys/subsystem");
        assert_eq!(layout.latency_dir(), "/out/exports/Sys/latency/");
        assert_eq!(layout.config_dir(), "/out/exports/Sys/config");
        assert_eq!(layout.domain_bridge_dir(), "/out/exports/Sys/domain_bridge");
        assert_eq!(layout.parameter_set_dir(), "/out/exports/Sys/parameter_set/");
        assert_eq!(layout.system_structure_dir(), "/out/exports/Sys/system_structure/");
        assert_eq!(layout.artifacts_manifest(), "/out/exports/Sys/deployment.json");
        assert_eq!(layout.unit_packages_file(), "/out/exports/Sys/unit_packages.json");
    }

    #[test]
    fn export_layout_validates_system_name() {
        for bad in ["../escape", "a/b", "", ".", ".."] {
            let error = ExportLayout::new("/out", bad).unwrap_err();
            assert!(error.is_validation(), "{bad:?}");
            assert!(error
                .message
                .starts_with("system name is not usable as a path segment: "));
        }
    }
}
