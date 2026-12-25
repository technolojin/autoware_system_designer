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

//! Modes of a system: their names and the system configuration each one builds.

use awsd_base::{format_source, vmap, Error, Logger, Map, Result, SourceLocation, Value};
use awsd_model::model::config::{declaring_package, Config, SystemConfig};
use awsd_model::model::fields::{self, PyError};
use awsd_model::registry::variant_resolver::{inherit_reference_packages, SystemVariantResolver};

static LOGGER: Logger = Logger::new("autoware_system_designer.builder.modes");

/// The entries `for mode in modes or []` visits.
fn mode_entries(system_config: &SystemConfig) -> Result<Vec<Value>> {
    if system_config.modes.truthy() {
        Ok(fields::iterate(&system_config.modes)?)
    } else {
        Ok(Vec::new())
    }
}

/// Mode names declared under `modes`, regardless of whether they carry an override block.
fn declared_mode_names(system_config: &SystemConfig) -> Result<Vec<Value>> {
    Ok(mode_entries(system_config)?
        .iter()
        .filter(|mode| mode.is_map())
        .map(|mode| mode.get("name").cloned().unwrap_or(Value::Null))
        .collect())
}

/// Location of a pointer in the design file of a system.
fn source_of(system_config: &SystemConfig, yaml_path: &str) -> SourceLocation {
    SourceLocation::of(
        system_config.source_map.as_ref(),
        Some(&system_config.file_path),
        Some(yaml_path),
    )
}

/// Create a copy of base system and apply mode-specific overrides/removals.
pub fn apply_mode_configuration(base_system_config: &SystemConfig, mode_name: &Value) -> Result<SystemConfig> {
    let modified_config = base_system_config.clone();

    if *mode_name == Value::from("default") || !base_system_config.mode_configs.truthy() {
        return Ok(modified_config);
    }

    let mode_config = match &base_system_config.mode_configs {
        Value::Map(mode_configs) => match mode_name {
            Value::List(_) | Value::Map(_) => {
                let message = format!("unhashable type: '{}'", mode_name.py_type_name());
                return Err(PyError::new("TypeError", message).into());
            }
            mode_name => mode_configs.get_key(mode_name),
        },
        other => return Err(PyError::attribute(other, "get").into()),
    };
    let Some(mode_config) = mode_config.filter(|mode_config| mode_config.truthy()) else {
        // A declared mode carrying no override block is the base configuration itself.
        if !declared_mode_names(base_system_config)?.contains(mode_name) {
            let src = source_of(base_system_config, "/modes");
            LOGGER.warning(format!(
                "Mode '{}' not found in mode_configs, using base configuration{}",
                mode_name.py_str(),
                format_source(Some(&src))
            ));
        } else {
            LOGGER.debug(format!(
                "Mode '{}' has no override block; using base configuration",
                mode_name.py_str()
            ));
        }
        return Ok(modified_config);
    };

    // Launch arguments are the launch interface of the whole system, the same in every mode.
    for section in ["override", "remove"] {
        let block = fields::get_or_null(mode_config, section)?;
        if block.truthy() && fields::contains(block, "arguments")? {
            let mode_name = mode_name.py_str();
            return Err(Error::validation(format!(
                "Mode '{mode_name}' of system {} sets arguments under '{section}'; launch arguments are the same in \
                 every mode, so they are declared on the system only",
                base_system_config.full_name
            ))
            .with_source(source_of(
                base_system_config,
                &format!("/{mode_name}/{section}/arguments"),
            )));
        }
    }

    LOGGER.info(format!("Applying mode configuration for mode '{}'", mode_name.py_str()));

    let empty = Value::Map(Map::new());
    let override_config = mode_config.get("override").unwrap_or(&empty);
    let mut modified_config = modified_config;
    SystemVariantResolver.resolve(
        &mut modified_config,
        &vmap! {
            "override" => override_config.clone(),
            "remove" => mode_config.get("remove").unwrap_or(&empty).clone(),
        },
    )?;
    // Entries of the mode block are declared by the design holding the block.
    let mode_package = declaring_package(Some(&base_system_config.common), "mode_configs", mode_name);
    let mut modified_config = Config::System(modified_config);
    inherit_reference_packages(
        &mut modified_config,
        &Config::System(base_system_config.clone()),
        if override_config.truthy() {
            override_config
        } else {
            &empty
        },
        mode_package.as_deref(),
    )?;

    match modified_config {
        Config::System(modified_config) => Ok(modified_config),
        other => Err(Error::unexpected(format!(
            "the configuration of a mode is a {}",
            other.class_name()
        ))),
    }
}

/// Return (mode_names, default_mode) for a system configuration.
///
/// A name is the value the design gives; a mode without one has a null.
pub fn select_modes(system_config: &SystemConfig) -> Result<(Vec<Value>, Value)> {
    let modes_config = mode_entries(system_config)?;

    if modes_config.is_empty() {
        return Ok((vec![Value::from("default")], Value::from("default")));
    }
    let mut mode_names = Vec::with_capacity(modes_config.len());
    for mode in &modes_config {
        mode_names.push(fields::get_or_null(mode, "name")?.clone());
    }
    let mut default_mode = None;
    for mode in &modes_config {
        if fields::get_or_null(mode, "default")?.truthy() {
            default_mode = Some(fields::get_or_null(mode, "name")?.clone());
            break;
        }
    }
    let default_mode = default_mode.unwrap_or_else(|| mode_names[0].clone());
    Ok((mode_names, default_mode))
}

/// System configuration of each mode of a system, in the order the modes are built.
pub fn mode_configurations(system_config: &SystemConfig) -> Result<Vec<SystemConfig>> {
    let (mode_names, _) = select_modes(system_config)?;
    mode_names
        .iter()
        .map(|mode_name| apply_mode_configuration(system_config, mode_name))
        .collect()
}
