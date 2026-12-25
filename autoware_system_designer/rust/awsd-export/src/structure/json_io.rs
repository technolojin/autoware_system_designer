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

//! The system structure file of a mode: written by the build, read by the generators.

use std::collections::BTreeSet;

use indexmap::IndexMap;

use awsd_base::json::{self, JsonStyle};
use awsd_base::paths::{contract_workspace_paths, expand_workspace_paths, export_path};
use awsd_base::{format_source, pyfmt, Error, Logger, Result, SourceLocation, Value};
use awsd_model::model::export_schema::{InstanceData, SystemStructureMetadata, SystemStructurePayload, SCHEMA_VERSION};

use crate::common::files;

static LOGGER: Logger = Logger::new("autoware_system_designer.structure.json_io");

/// Save system structure payload to JSON; workspace paths are stored tokenized.
pub fn save_system_structure(
    output_path: &str,
    payload: &SystemStructurePayload,
    workspace_root: Option<&str>,
) -> Result<()> {
    files::make_parent_dirs(output_path)?;
    let text = json::dumps(&contract_workspace_paths(payload, workspace_root), JsonStyle::Compact);
    match files::write_text(output_path, &text) {
        Ok(()) => {
            LOGGER.info(format!("Saved system structure JSON: {output_path}"));
            Ok(())
        }
        Err(error) => {
            let src = SourceLocation::file(output_path);
            LOGGER.error(format!(
                "Failed to save system structure JSON: {output_path}: {error}{}",
                format_source(Some(&src))
            ));
            Err(error)
        }
    }
}

/// Load system structure payload from JSON; tokenized workspace paths are expanded.
pub fn load_system_structure(input_path: &str, workspace_root: Option<&str>) -> Result<SystemStructurePayload> {
    let load = || -> Result<SystemStructurePayload> {
        let text = files::read_text(input_path)?;
        let payload = json::loads_python(&text)
            .map_err(|message| Error::unexpected_class("json.decoder.JSONDecodeError", message))?;
        check_schema_version(&payload, input_path)?;
        Ok(expand_workspace_paths(&payload, workspace_root))
    };
    load().map_err(|error| {
        let src = SourceLocation::file(input_path);
        LOGGER.error(format!(
            "Failed to load system structure JSON: {input_path}: {error}{}",
            format_source(Some(&src))
        ));
        error
    })
}

/// Return (data, metadata) of a system structure payload.
pub fn extract_system_structure_data(
    payload: &SystemStructurePayload,
) -> Result<(InstanceData, SystemStructureMetadata)> {
    let data = payload
        .get("data")
        .ok_or_else(|| Error::unexpected_class("KeyError", "'data'"))?;
    let metadata = payload
        .get("metadata")
        .cloned()
        .unwrap_or_else(|| Value::Map(Default::default()));
    Ok((data.clone(), metadata))
}

/// `str.isdigit()` of a part of a version.
fn is_digits(part: &str) -> bool {
    !part.is_empty() && part.chars().all(|c| pyfmt::decimal_digit(c).is_some())
}

/// Accept a payload of the major version this designer writes; a newer minor version warns.
///
/// `source` names the payload in the messages: its file, or `system structure`.
pub fn check_schema_version(payload: &Value, source: &str) -> Result<()> {
    let version = match payload {
        Value::Map(map) if map.contains_key("data") => map.get("schema_version").cloned().unwrap_or(Value::Null),
        _ => {
            return Err(Error::validation(format!(
                "{source} is no system structure: it has no 'schema_version' and 'data'"
            )))
        }
    };
    let text = version.py_str();
    let found: Vec<&str> = text.split('.').collect();
    let supported: Vec<&str> = SCHEMA_VERSION.split('.').collect();
    if found.len() != 2 || !found.iter().all(|part| is_digits(part)) || found[0] != supported[0] {
        return Err(Error::validation(format!(
            "{source} has schema version {}; this designer reads {SCHEMA_VERSION}. Rebuild the system.",
            version.py_repr()
        )));
    }
    let minor = |part: &str| pyfmt::parse_int(part);
    if let (Some(found_minor), Some(supported_minor)) = (minor(found[1]), minor(supported[1])) {
        if found_minor > supported_minor {
            LOGGER.warning(format!(
                "{source} has schema version {text}, newer than {SCHEMA_VERSION}"
            ));
        }
    }
    Ok(())
}

/// Node instances of the tree, parents first.
pub fn walk_nodes(data: &InstanceData) -> Vec<&InstanceData> {
    fn walk<'a>(data: &'a Value, found: &mut Vec<&'a Value>) {
        if data.get_str("entity_type") == Some("node") {
            found.push(data);
        }
        for child in data.get("children").map_or(&[][..], Value::items) {
            walk(child, found);
        }
    }
    let mut found = Vec::new();
    walk(data, &mut found);
    found
}

/// Nodes of the tree the system launches.
pub fn launched_nodes(data: &InstanceData) -> Vec<&InstanceData> {
    walk_nodes(data)
        .into_iter()
        .filter(|node| matches!(node.get("launched"), Some(Value::Bool(true))))
        .collect()
}

/// One mode of an export: its key, its instance data and its metadata.
pub type ModePayload = (String, InstanceData, SystemStructureMetadata);

/// Yield (mode_key, data, metadata) for each mode; a mode is read when the iteration reaches it.
pub fn iter_mode_payloads<'a, S: AsRef<str>>(
    mode_keys: &'a [S],
    system_structure_dir: &'a str,
    workspace_root: Option<&'a str>,
) -> impl Iterator<Item = Result<ModePayload>> + 'a {
    mode_keys.iter().map(move |mode_key| {
        let mode_key = mode_key.as_ref();
        let structure_path = export_path(system_structure_dir, &[&format!("{mode_key}.json")])?;
        let payload = load_system_structure(&structure_path, workspace_root)?;
        let (data, metadata) = extract_system_structure_data(&payload)?;
        Ok((mode_key.to_string(), data, metadata))
    })
}

/// Yield (mode_key, extracted_data) for each mode.
pub fn iter_mode_data<'a, S: AsRef<str>>(
    mode_keys: &'a [S],
    system_structure_dir: &'a str,
    workspace_root: Option<&'a str>,
) -> impl Iterator<Item = Result<(String, InstanceData)>> + 'a {
    iter_mode_payloads(mode_keys, system_structure_dir, workspace_root)
        .map(|mode| mode.map(|(mode_key, data, _)| (mode_key, data)))
}

/// Names of the declared `onboard` units, the ones that get launchers.
///
/// None when the export declares no units, so callers fall back to the units the components reference.
pub fn launch_target_compute_units(metadata: &SystemStructureMetadata) -> Option<Vec<String>> {
    let units = metadata
        .get("compute_units")?
        .as_list()
        .filter(|units| !units.is_empty())?;
    Some(
        units
            .iter()
            .filter(|unit| unit.is_map())
            .filter(|unit| unit.get("kind").map_or(true, |kind| kind.as_str() == Some("onboard")))
            .filter_map(|unit| unit.get("name").filter(|name| name.truthy()))
            .map(Value::py_str)
            .collect(),
    )
}

/// Identifier of the communication domain of each declared unit that has one, by unit name.
///
/// An identifier is the integer the export holds, or a bool, which Python takes for an integer.
pub fn compute_unit_domain_ids(metadata: &SystemStructureMetadata) -> IndexMap<String, Value> {
    let section = |key: &str| metadata.get(key).map_or(&[][..], Value::items);
    let mut ids: IndexMap<&Value, &Value> = IndexMap::new();
    for domain in section("communication_domains") {
        if let Some(name) = domain.get("name") {
            ids.insert(name, domain.get("id").unwrap_or(&Value::Null));
        }
    }
    let mut found = IndexMap::new();
    for unit in section("compute_units") {
        let id = unit.get("communication_domain").and_then(|domain| ids.get(domain));
        if let (Some(id @ (Value::Int(_) | Value::Bool(_))), Some(name)) = (id, unit.get("name")) {
            found.insert(name.py_str(), (*id).clone());
        }
    }
    found
}

/// Units a mode gets launchers for: the declared `onboard` units, else the units its components reference.
pub fn launcher_compute_units(data: &InstanceData, metadata: &SystemStructureMetadata) -> Vec<String> {
    if let Some(declared) = launch_target_compute_units(metadata) {
        return declared;
    }
    let referenced: BTreeSet<String> = data
        .get("children")
        .map_or(&[][..], Value::items)
        .iter()
        .filter_map(|child| child.get("compute_unit").filter(|unit| unit.truthy()))
        .map(Value::py_str)
        .collect();
    referenced.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use awsd_base::log::{capture, Level};
    use awsd_base::{vlist, vmap};

    #[test]
    fn schema_versions_are_checked() {
        let payload = |version: Value| vmap! {"schema_version" => version, "data" => vmap!{}};
        assert!(check_schema_version(&payload(SCHEMA_VERSION.into()), "f").is_ok());
        let error = check_schema_version(&payload("1.0".into()), "f.json").unwrap_err();
        assert!(error.is_validation());
        assert_eq!(
            error.message,
            format!("f.json has schema version '1.0'; this designer reads {SCHEMA_VERSION}. Rebuild the system.")
        );
        let error = check_schema_version(&payload(Value::Null), "f.json").unwrap_err();
        assert!(error.message.starts_with("f.json has schema version None; "));
        let error = check_schema_version(&vlist![1i64], "system structure").unwrap_err();
        assert_eq!(
            error.message,
            "system structure is no system structure: it has no 'schema_version' and 'data'"
        );
        let (result, records) = capture(|| check_schema_version(&payload("2.99".into()), "f.json"));
        assert!(result.is_ok());
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].level, Level::Warning);
        assert_eq!(
            records[0].message,
            format!("f.json has schema version 2.99, newer than {SCHEMA_VERSION}")
        );
    }

    #[test]
    fn units_and_domains_are_read_from_the_metadata() {
        let metadata = vmap! {
            "compute_units" => vlist![
                vmap!{"name" => "main", "communication_domain" => "a"},
                vmap!{"name" => "cloud", "kind" => "offboard", "communication_domain" => "b"},
                vmap!{"name" => "sub", "kind" => "onboard"},
            ],
            "communication_domains" => vlist![vmap!{"name" => "a", "id" => 3i64}, vmap!{"name" => "b"}],
        };
        assert_eq!(
            launch_target_compute_units(&metadata),
            Some(vec!["main".to_string(), "sub".to_string()])
        );
        assert_eq!(launch_target_compute_units(&vmap! {}), None);
        let ids = compute_unit_domain_ids(&metadata);
        assert_eq!(ids.len(), 1);
        assert_eq!(ids["main"], Value::Int(3));
        let data = vmap! {"children" => vlist![
            vmap!{"compute_unit" => "z"}, vmap!{"compute_unit" => "a"}, vmap!{"compute_unit" => ""}, vmap!{},
        ]};
        assert_eq!(launcher_compute_units(&data, &vmap! {}), ["a", "z"]);
        assert_eq!(launcher_compute_units(&data, &metadata), ["main", "sub"]);
    }
}
