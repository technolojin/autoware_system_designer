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

//! Configuration management for the autoware system.

use std::sync::OnceLock;

use awsd_base::env::{env_flag, env_or};
use awsd_base::log::{self, Level};
use awsd_base::{pyfmt, Error, Result, Value};

/// Configuration class for the autoware system deployment.
#[derive(Clone, Debug, PartialEq)]
pub struct DeploymentConfig {
    pub layer_limit: i64,
    pub log_level: String,
    pub print_level: String,
    pub cache_enabled: bool,
    /// Tolerated-in-general-workspace conditions are fatal when set.
    pub strict: bool,
    /// Export the structure after each build stage; the stage a build fails at is always exported.
    pub stage_snapshots: bool,

    // paths
    pub deployment_file: String,
    pub manifest_dir: String,
    pub output_root_dir: String,
    /// The `workspace` list of a workspace.yaml; None without one.
    pub workspace_config: Option<Vec<Value>>,
    /// Directory duplicated entity candidates are ranked by proximity to; None for bare-entity-name targets.
    pub anchor_dir: Option<String>,
    /// Package that owns the deployment; its entities rank first among duplicated names.
    pub deployment_package_name: Option<String>,
}

impl Default for DeploymentConfig {
    fn default() -> Self {
        DeploymentConfig {
            layer_limit: 50,
            log_level: "INFO".to_string(),
            print_level: "ERROR".to_string(),
            cache_enabled: true,
            strict: false,
            stage_snapshots: false,
            deployment_file: String::new(),
            manifest_dir: String::new(),
            output_root_dir: "build".to_string(),
            workspace_config: None,
            anchor_dir: None,
            deployment_package_name: None,
        }
    }
}

/// Level a name of the `logging` module stands for; `default` for any other name.
fn level_of(name: &str, default: Level) -> Level {
    match name.to_uppercase().as_str() {
        // Every record passes a level that is not set.
        "NOTSET" => Level::Debug,
        upper => Level::parse(upper).unwrap_or(default),
    }
}

impl DeploymentConfig {
    /// Create configuration from environment variables.
    pub fn from_env() -> Result<DeploymentConfig> {
        let layer_limit = env_or("AUTOWARE_SYSTEM_DESIGNER_LAYER_LIMIT", "50");
        let layer_limit = pyfmt::parse_int(&layer_limit).ok_or_else(|| {
            Error::unexpected_class(
                "ValueError",
                format!(
                    "invalid literal for int() with base 10: {}",
                    pyfmt::str_repr(&layer_limit)
                ),
            )
        })?;
        Ok(DeploymentConfig {
            layer_limit,
            log_level: env_or("AUTOWARE_SYSTEM_DESIGNER_LOG_LEVEL", "INFO"),
            print_level: env_or("AUTOWARE_SYSTEM_DESIGNER_PRINT_LEVEL", "ERROR"),
            cache_enabled: env_flag("AUTOWARE_SYSTEM_DESIGNER_CACHE_ENABLED", true),
            strict: env_flag("AUTOWARE_SYSTEM_DESIGNER_STRICT", false),
            stage_snapshots: env_flag("AUTOWARE_SYSTEM_DESIGNER_STAGE_SNAPSHOTS", false),
            ..Default::default()
        })
    }

    /// Setup logging based on configuration.
    pub fn set_logging(&self) {
        let level = level_of(&self.log_level, Level::Info);
        let stderr_level = level_of(&self.print_level, Level::Error);
        log::configure(level, stderr_level);
    }
}

/// Global configuration instance: the configuration the environment gave when it was first asked for.
///
/// A layer limit that is no integer leaves the default one in place here; `DeploymentConfig::from_env` reports
/// it to the command that reads the environment itself.
pub fn deploy_config() -> &'static DeploymentConfig {
    static CONFIG: OnceLock<DeploymentConfig> = OnceLock::new();
    CONFIG.get_or_init(|| {
        DeploymentConfig::from_env().unwrap_or_else(|_| DeploymentConfig {
            log_level: env_or("AUTOWARE_SYSTEM_DESIGNER_LOG_LEVEL", "INFO"),
            print_level: env_or("AUTOWARE_SYSTEM_DESIGNER_PRINT_LEVEL", "ERROR"),
            cache_enabled: env_flag("AUTOWARE_SYSTEM_DESIGNER_CACHE_ENABLED", true),
            strict: env_flag("AUTOWARE_SYSTEM_DESIGNER_STRICT", false),
            stage_snapshots: env_flag("AUTOWARE_SYSTEM_DESIGNER_STAGE_SNAPSHOTS", false),
            ..Default::default()
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_those_of_an_empty_environment() {
        let config = DeploymentConfig::default();
        assert_eq!(config.layer_limit, 50);
        assert_eq!(
            (config.log_level.as_str(), config.print_level.as_str()),
            ("INFO", "ERROR")
        );
        assert!(config.cache_enabled && !config.strict && !config.stage_snapshots);
        assert_eq!(config.output_root_dir, "build");
    }

    #[test]
    fn a_level_name_is_read_in_any_case() {
        assert_eq!(level_of("debug", Level::Info), Level::Debug);
        assert_eq!(level_of("Warning", Level::Info), Level::Warning);
        assert_eq!(level_of("verbose", Level::Info), Level::Info);
        assert_eq!(level_of("notset", Level::Error), Level::Debug);
    }
}
