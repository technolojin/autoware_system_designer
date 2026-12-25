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

//! One node design read on its own, a variant merged onto its base.

use std::rc::Rc;

use awsd_base::paths::{canonical_path, owning_package};
use awsd_base::{ospath, Error, Result};
use indexmap::IndexMap;

use crate::model::config::{Config, ConfigSubType, NodeConfig};
use crate::parser::data_parser::ConfigParser;
use crate::parser::data_validator::split_package_qualifier;
use crate::registry::config_registry::{ConfigRegistry, RegistryOptions};

/// Why a node design could not be read.
#[derive(Debug)]
pub enum NodeDesignError {
    /// No searched design file declares the base of a variant; a validation error.
    BaseNotFound(Box<Error>),
    /// Any other failure.
    Other(Box<Error>),
}

impl NodeDesignError {
    /// The error, whichever kind it is.
    pub fn into_error(self) -> Box<Error> {
        match self {
            NodeDesignError::BaseNotFound(error) | NodeDesignError::Other(error) => error,
        }
    }
}

impl From<Box<Error>> for NodeDesignError {
    fn from(error: Box<Error>) -> Self {
        NodeDesignError::Other(error)
    }
}

/// Name of the package owning a file; None without a package or a name.
fn package_of(path: &str) -> Option<String> {
    owning_package(path).and_then(|(name, _)| name)
}

/// Files among `design_files` that declare the base of `variant`.
fn base_candidates(variant: &NodeConfig, design_files: &[String]) -> Vec<String> {
    let (package, name) = split_package_qualifier(variant.base.as_deref().unwrap_or_default());
    let file_name = format!("{}.node.yaml", name.strip_suffix(".node").unwrap_or(name));
    let own_path = canonical_path(&variant.file_path.to_string_lossy());
    design_files
        .iter()
        .filter(|path| {
            ospath::basename(&ospath::pathlib_str(path)) == file_name
                && canonical_path(path) != own_path
                && package.map_or(true, |package| package_of(path).as_deref() == Some(package))
        })
        .cloned()
        .collect()
}

fn merged_onto_base(variant: &NodeConfig, base_files: &[String]) -> Result<Rc<Config>> {
    let own_path = variant.file_path.to_string_lossy().into_owned();
    let mut packages: IndexMap<String, Option<String>> = IndexMap::new();
    for path in std::iter::once(&own_path).chain(base_files) {
        packages.insert(path.clone(), package_of(path));
    }
    let files: Vec<String> = packages.keys().cloned().collect();
    let registry = ConfigRegistry::new(
        &files,
        RegistryOptions {
            file_package_map: packages
                .iter()
                .filter_map(|(path, package)| {
                    let package = package.as_deref().filter(|package| !package.is_empty())?;
                    Some((path.clone(), package.to_string()))
                })
                .collect(),
            anchor_dir: Some(ospath::dirname(&own_path).to_string()),
            ..Default::default()
        },
    )?;
    match packages.get(&own_path).and_then(|package| package.as_deref()) {
        Some(package) if !package.is_empty() => registry.get_node(&format!("{package}/{}", variant.name), None),
        _ => registry.get_node(&variant.name, None),
    }
}

/// Read a node design file; the configuration is a `Config::Node`.
///
/// The base of a variant is looked up in `package_files`, the designs of its package, then in the files
/// `workspace_files` returns; `NodeDesignError::BaseNotFound` when neither declares it.
pub fn load_node_design(
    node_yaml_path: &str,
    package_files: &[String],
    workspace_files: Option<&dyn Fn() -> Vec<String>>,
) -> std::result::Result<Rc<Config>, NodeDesignError> {
    let config = ConfigParser::default().parse_entity_file(node_yaml_path)?;
    let Config::Node(node) = &config else {
        return Err(Error::validation(format!(
            "Expected a node config file, got '{}': {node_yaml_path}",
            config.entity_type
        ))
        .into());
    };
    if node.sub_type.as_deref() != Some(ConfigSubType::VARIANT) {
        return Ok(Rc::new(config));
    }
    let mut base_files = base_candidates(node, package_files);
    if base_files.is_empty() {
        if let Some(workspace_files) = workspace_files {
            base_files = base_candidates(node, &workspace_files());
        }
    }
    if base_files.is_empty() {
        return Err(NodeDesignError::BaseNotFound(Error::validation(format!(
            "The base of {} is not found: {}",
            node.full_name,
            node.base.as_deref().unwrap_or("None")
        ))));
    }
    Ok(merged_onto_base(node, &base_files)?)
}
