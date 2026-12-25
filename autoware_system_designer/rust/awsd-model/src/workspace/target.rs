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

//! Target of a build: what the build input designates.

use std::collections::BTreeSet;
use std::rc::Rc;

use awsd_base::{pyfmt, Error, Result, Value};

use crate::model::config::Config;
use crate::parser::data_validator::split_package_qualifier;
use crate::parser::deployment_parser::{normalize_system_name, parse_deployments_list, resolve_deployments_path};
use crate::registry::config_registry::ConfigRegistry;
use crate::subsystem::reader::{is_subsystem_file, parse_subsystem, SubsystemConfig};
use crate::subsystem::system::subsystem_system_config;

/// What a build input designates: a system, with the deploys of its table or the subsystem it is built from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BuildTarget {
    pub system_name: String,
    /// The rows of a deployments table, each a mapping.
    pub deploy_list: Vec<Value>,
    /// E/E architecture entities a deployments table declares the system for.
    pub ee_architectures: Vec<String>,
    /// Deployments table or subsystem file; None for a system-only target.
    pub file_path: Option<String>,
    pub subsystem: Option<SubsystemConfig>,
}

/// Read a build input: a deployments table ('*.deployments[.yaml]'), a subsystem file or a system reference.
pub fn parse_build_target(input_path: &str) -> Result<BuildTarget> {
    if is_subsystem_file(input_path) {
        let subsystem = parse_subsystem(input_path)?;
        return Ok(BuildTarget {
            system_name: subsystem.name.clone(),
            file_path: Some(subsystem.file_path.to_string_lossy().into_owned()),
            subsystem: Some(subsystem),
            ..Default::default()
        });
    }
    if input_path.ends_with(".deployments") || input_path.ends_with(".deployments.yaml") {
        let table_path = resolve_deployments_path(input_path)?;
        let (base_name, deploy_list, ee_architectures) = parse_deployments_list(&table_path)?;
        return Ok(BuildTarget {
            system_name: normalize_system_name(&base_name)?,
            deploy_list,
            ee_architectures,
            file_path: Some(table_path),
            subsystem: None,
        });
    }
    Ok(BuildTarget {
        system_name: normalize_system_name(input_path)?,
        ..Default::default()
    })
}

/// System a target builds: the named system, or the system of the one instance of a subsystem; the
/// configuration is a `Config::System`.
pub fn target_system_config(target: &BuildTarget, config_registry: &ConfigRegistry) -> Result<Rc<Config>> {
    if let Some(subsystem) = &target.subsystem {
        let system = subsystem_system_config(subsystem, config_registry)?;
        return Ok(Rc::new(Config::System(system)));
    }
    if target.file_path.is_some() {
        check_table_package(target, config_registry)?;
    }
    config_registry.get_system(&target.system_name, None)
}

/// A deployments table deploys a system its own package declares.
fn check_table_package(target: &BuildTarget, config_registry: &ConfigRegistry) -> Result<()> {
    let package = config_registry.deployment_package_name();
    let group = config_registry.system_group(&target.system_name);
    let (Some(package), Some(group)) = (package, group) else {
        // The lookup of the target raises the canonical not-found error.
        return Ok(());
    };
    let (qualifier, _) = split_package_qualifier(&target.system_name);
    let own_reference = qualifier.map_or(true, |qualifier| qualifier == package);
    let declared = group
        .candidates
        .iter()
        .any(|candidate| candidate.package.as_deref() == Some(package.as_str()));
    if own_reference && declared {
        return Ok(());
    }
    let declaring: BTreeSet<&str> = group
        .candidates
        .iter()
        .filter_map(|candidate| candidate.package.as_deref().filter(|package| !package.is_empty()))
        .collect();
    let declaring: Vec<&str> = declaring.into_iter().collect();
    Err(Error::validation(format!(
        "Deployments table {} deploys system '{}', which its package '{package}' does not declare (declared by \
         {}); a deployments table deploys a system of its own package",
        target.file_path.as_deref().unwrap_or("None"),
        target.system_name,
        pyfmt::str_list_repr(&declaring)
    )))
}
